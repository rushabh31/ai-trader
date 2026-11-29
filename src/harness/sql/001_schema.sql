-- AI trading harness: one cell, PostgreSQL 16. Applied by `harness migrate` as the schema owner.
-- Account-plane tables carry tenant_id and are protected by row-level security (spec 29).
-- Shared research-plane tables (instruments, bars, evidence, strategies, prompts) carry no
-- account data and are read by every tenant.

CREATE EXTENSION IF NOT EXISTS pgcrypto;

-- ============================================================== identity, accounts, mandates
CREATE TABLE tenant (
  tenant_id   text PRIMARY KEY,
  name        text NOT NULL,
  created_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE principal (
  tenant_id    text NOT NULL REFERENCES tenant,
  principal_id text NOT NULL,
  display      text NOT NULL,
  roles        text[] NOT NULL,           -- researcher | paper_operator | live_operator | risk_admin
  token_hash   text,                      -- sha256 of the API bearer token
  PRIMARY KEY (tenant_id, principal_id),
  CHECK (roles <@ ARRAY['researcher','paper_operator','live_operator','risk_admin']::text[])
);

CREATE TABLE account (
  tenant_id     text NOT NULL REFERENCES tenant,
  account_id    text NOT NULL,            -- opaque alias; never a raw broker account number
  mode          text NOT NULL CHECK (mode IN ('paper','live')),
  broker        text NOT NULL CHECK (broker IN ('alpaca','ibkr','robinhood','sim')),
  base_url      text NOT NULL,
  cell_id       text NOT NULL DEFAULT 'cell-1',
  epoch         bigint NOT NULL DEFAULT 1, -- routing epoch; a stale writer epoch rejects writes
  status        text NOT NULL DEFAULT 'active' CHECK (status IN ('active','paused','disabled')),
  paused_reason text,
  armed         boolean NOT NULL DEFAULT false,  -- unattended execution armed (startup checks passed)
  created_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, account_id, mode),
  CHECK (mode = 'paper' OR broker <> 'sim')
);

CREATE TABLE mandate (
  tenant_id    text NOT NULL,
  mandate_id   text NOT NULL,
  account_id   text NOT NULL,
  mode         text NOT NULL,
  version      int  NOT NULL,
  limits       jsonb NOT NULL,
  limits_hash  text NOT NULL,
  status       text NOT NULL CHECK (status IN ('draft','active','retired')),
  unattended   boolean NOT NULL DEFAULT false,  -- within limits the desk may submit without approval
  strategies   text[] NOT NULL,                 -- strategy versions this mandate arms
  activated_by text,
  activated_at timestamptz,
  signature    text,
  created_at   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, mandate_id),
  UNIQUE (tenant_id, account_id, mode, version),
  FOREIGN KEY (tenant_id, account_id, mode) REFERENCES account
);
CREATE UNIQUE INDEX mandate_one_active ON mandate (tenant_id, account_id, mode) WHERE status = 'active';

CREATE TABLE kill_switch (
  tenant_id   text NOT NULL,
  scope_kind  text NOT NULL CHECK (scope_kind IN ('desk','account','broker','strategy','model')),
  scope_value text NOT NULL,
  active      boolean NOT NULL,
  reason      text,
  set_by      text NOT NULL,
  set_at      timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, scope_kind, scope_value)
);

CREATE TABLE idempotency (
  tenant_id    text NOT NULL,
  actor        text NOT NULL,
  account_id   text NOT NULL,
  mode         text NOT NULL,
  operation    text NOT NULL,
  key          text NOT NULL,
  request_hash text NOT NULL,
  response     jsonb NOT NULL,
  created_at   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, actor, account_id, mode, operation, key)
);

-- ============================================================== shared research plane
CREATE TABLE instrument (
  instrument_id text PRIMARY KEY,         -- permanent id, survives ticker changes
  symbol        text NOT NULL,
  name          text NOT NULL,
  asset_class   text NOT NULL CHECK (asset_class IN ('equity','etf')),
  exchange      text NOT NULL,
  sector        text NOT NULL DEFAULT 'UNKNOWN',
  currency      text NOT NULL DEFAULT 'USD',
  listed_on     date NOT NULL,
  delisted_on   date,
  synthetic     boolean NOT NULL DEFAULT false
);

CREATE TABLE instrument_alias (
  symbol        text NOT NULL,
  instrument_id text NOT NULL REFERENCES instrument,
  valid_from    date NOT NULL,
  valid_to      date,
  PRIMARY KEY (symbol, valid_from)
);

CREATE TABLE bar (
  feed          text NOT NULL,
  instrument_id text NOT NULL REFERENCES instrument,
  interval      text NOT NULL CHECK (interval IN ('1d','1m','5m','15m','1h')),
  ts            timestamptz NOT NULL,     -- bar start
  revision      int NOT NULL DEFAULT 1,
  o numeric(18,6) NOT NULL, h numeric(18,6) NOT NULL, l numeric(18,6) NOT NULL, c numeric(18,6) NOT NULL,
  v numeric(20,2) NOT NULL,
  complete      boolean NOT NULL DEFAULT true,
  first_seen_at timestamptz NOT NULL,     -- when the desk first observed this revision
  split_factor  numeric(18,8) NOT NULL DEFAULT 1, -- adjustment known for this bar (raw prices stored)
  PRIMARY KEY (feed, instrument_id, interval, ts, revision),
  CHECK (h >= l AND h >= o AND h >= c AND l <= o AND l <= c AND v >= 0)
);

CREATE TABLE corporate_action (
  instrument_id text NOT NULL REFERENCES instrument,
  ex_date       date NOT NULL,
  kind          text NOT NULL CHECK (kind IN ('split','dividend')),
  ratio         numeric(18,8),
  amount        numeric(18,6),
  announced_at  timestamptz NOT NULL,     -- adjustments apply only when known as of the decision
  PRIMARY KEY (instrument_id, ex_date, kind)
);

CREATE TABLE universe (
  universe_ref text NOT NULL,
  version      int NOT NULL,
  valid_from   date NOT NULL,
  members      text[] NOT NULL,           -- instrument ids, including names delisted later
  PRIMARY KEY (universe_ref, version)
);

CREATE TABLE snapshot (
  snapshot_id   text PRIMARY KEY,
  as_of         timestamptz NOT NULL,
  feed          text NOT NULL,
  universe_ref  text NOT NULL,
  manifest      jsonb NOT NULL,
  manifest_hash text NOT NULL,
  sealed_at     timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE evidence_source (
  source_id       text PRIMARY KEY,
  publisher       text NOT NULL,
  kind            text NOT NULL,          -- filing | release | news
  license         text NOT NULL,          -- public | licensed:<vendor> | synthetic
  canonical_url   text,
  instrument_ids  text[] NOT NULL,
  title           text NOT NULL,
  event_time      timestamptz,
  published_at    timestamptz NOT NULL,   -- public release time
  first_seen_at   timestamptz NOT NULL,   -- when the desk first had it
  revision        int NOT NULL DEFAULT 1,
  syndication_key text NOT NULL,          -- syndicated copies share a key and count as one source
  content_hash    text NOT NULL,
  quarantined     boolean NOT NULL DEFAULT false
);

CREATE TABLE evidence_passage (
  passage_id   text PRIMARY KEY,
  source_id    text NOT NULL REFERENCES evidence_source,
  locator      text NOT NULL,             -- section / char offsets
  body         text NOT NULL,
  tsv          tsvector GENERATED ALWAYS AS (to_tsvector('english', body)) STORED,
  content_hash text NOT NULL
);
CREATE INDEX evidence_passage_tsv ON evidence_passage USING gin (tsv);

CREATE TABLE artifact (
  artifact_id    text PRIMARY KEY,        -- sha256 content hash
  kind           text NOT NULL,
  tenant_id      text,                    -- NULL = shared research artifact
  classification text NOT NULL DEFAULT 'internal',
  body           jsonb,
  object_ref     text,                    -- large payloads live in the object store
  created_at     timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE strategy_version (
  strategy_version text PRIMARY KEY,      -- e.g. trend@1
  name             text NOT NULL,
  status           text NOT NULL CHECK (status IN ('research','approved','retired','disabled')),
  spec             jsonb NOT NULL,
  spec_hash        text NOT NULL,
  registered_at    timestamptz NOT NULL DEFAULT now(),
  retired_at       timestamptz
);

CREATE TABLE experiment_trial (
  trial_id         text PRIMARY KEY,
  strategy_version text NOT NULL,
  kind             text NOT NULL,         -- backtest | calibration | arms | fresh_replay
  dataset_hash     text NOT NULL,
  config           jsonb NOT NULL,
  results          jsonb NOT NULL,
  created_at       timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE prompt_bundle (
  digest      text PRIMARY KEY,
  role_id     text NOT NULL,
  version     text NOT NULL,
  body        jsonb NOT NULL,
  signature   text NOT NULL,
  status      text NOT NULL DEFAULT 'released' CHECK (status IN ('released','revoked')),
  released_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (role_id, version)
);

CREATE TABLE prompt_alias (
  role_id text NOT NULL,
  alias   text NOT NULL,
  digest  text NOT NULL REFERENCES prompt_bundle,
  PRIMARY KEY (role_id, alias)
);

CREATE TABLE shared_analysis (
  analysis_key     text PRIMARY KEY,      -- hash(feed cohort, instrument, strategy, snapshot, config)
  instrument_id    text NOT NULL,
  strategy_version text NOT NULL,
  snapshot_id      text NOT NULL,
  feed_cohort      text NOT NULL,
  payload          jsonb NOT NULL,
  computed_at      timestamptz NOT NULL DEFAULT now(),
  hits             bigint NOT NULL DEFAULT 0
);

-- ============================================================== workflow (account plane)
CREATE TABLE run (
  tenant_id       text NOT NULL,
  run_id          text NOT NULL,
  account_id      text NOT NULL,
  mode            text NOT NULL,
  idempotency_key text NOT NULL,
  request_hash    text NOT NULL,
  runspec         jsonb NOT NULL,
  runspec_hash    text NOT NULL,
  state           text NOT NULL,          -- Scheduled, Screened, Researched, Reviewed, Proposed, NoTrade, ...
  status          text NOT NULL CHECK (status IN ('queued','running','waiting','done','failed','canceled','expired')),
  cancel_rev      int NOT NULL DEFAULT 0,
  spent           jsonb NOT NULL DEFAULT '{}',
  error           text,
  lease_owner     text,
  lease_token     bigint,
  lease_expires_at timestamptz,
  created_at      timestamptz NOT NULL DEFAULT now(),
  updated_at      timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, run_id),
  UNIQUE (tenant_id, account_id, mode, idempotency_key),
  FOREIGN KEY (tenant_id, account_id, mode) REFERENCES account
);

CREATE SEQUENCE fencing_token_seq;

CREATE TABLE node_attempt (
  tenant_id      text NOT NULL,
  run_id         text NOT NULL,
  node_id        text NOT NULL,
  input_revision text NOT NULL,
  attempt        int NOT NULL,
  fencing_token  bigint NOT NULL,
  worker_id      text NOT NULL,
  status         text NOT NULL CHECK (status IN ('running','accepted','failed','superseded')),
  result_ref     text,
  started_at     timestamptz NOT NULL DEFAULT now(),
  finished_at    timestamptz,
  PRIMARY KEY (tenant_id, run_id, node_id, input_revision, attempt)
);
CREATE UNIQUE INDEX node_attempt_one_accepted ON node_attempt (tenant_id, run_id, node_id, input_revision)
  WHERE status = 'accepted';

CREATE TABLE screen_row (
  tenant_id     text NOT NULL,
  run_id        text NOT NULL,
  instrument_id text NOT NULL,
  symbol        text NOT NULL,
  eligible      boolean NOT NULL,
  signal        boolean NOT NULL,
  reason        text,
  components    jsonb NOT NULL,
  PRIMARY KEY (tenant_id, run_id, instrument_id)
);

CREATE TABLE candidate (
  tenant_id        text NOT NULL,
  candidate_id     text NOT NULL,
  run_id           text NOT NULL,
  instrument_id    text NOT NULL,
  symbol           text NOT NULL,
  strategy_version text NOT NULL,
  signal_id        text NOT NULL,
  state            text NOT NULL,         -- Screened | Researched | Reviewed | Proposed | Watch | Rejected | Abstain | Expired | Authorized | Held | Tracked | Evaluated | NoTrade
  rank             int,
  score            jsonb NOT NULL,
  forecast         jsonb,
  frame            jsonb,
  artifacts        jsonb NOT NULL DEFAULT '{}',
  decision         text,
  veto_reason      text,
  expires_at       timestamptz NOT NULL,
  revision         int NOT NULL DEFAULT 1,
  created_at       timestamptz NOT NULL DEFAULT now(),
  updated_at       timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, candidate_id),
  UNIQUE (tenant_id, run_id, signal_id)
);

CREATE TABLE model_receipt (
  tenant_id        text NOT NULL,
  receipt_id       text NOT NULL,
  run_id           text NOT NULL,
  node_id          text NOT NULL,
  role             text NOT NULL,
  route            text NOT NULL,
  resolved_model   text,
  provider         text,
  request_id       text,
  finish_reason    text NOT NULL,
  outcome          text NOT NULL,
  usage            jsonb NOT NULL,
  cost_usd         numeric(14,6) NOT NULL DEFAULT 0,
  latency_ms       int NOT NULL,
  prompt_digest    text NOT NULL,
  context_manifest text NOT NULL,
  request_hash     text NOT NULL,
  response         jsonb,                 -- recorded turn for audit replay (redacted)
  fallback_of      text,
  created_at       timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, receipt_id)
);
CREATE INDEX model_receipt_replay ON model_receipt (tenant_id, run_id, node_id, request_hash);

CREATE TABLE tool_receipt (
  tenant_id  text NOT NULL,
  receipt_id text NOT NULL,
  run_id     text NOT NULL,
  node_id    text NOT NULL,
  call_id    text NOT NULL,
  tool       text NOT NULL,
  version    text NOT NULL,
  args_hash  text NOT NULL,
  result_ref text,
  result     jsonb,
  outcome    text NOT NULL,
  latency_ms int NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, receipt_id)
);
CREATE INDEX tool_receipt_replay ON tool_receipt (tenant_id, run_id, node_id, tool, args_hash);

-- ============================================================== ledger, risk, orders (account plane)
CREATE TABLE account_state (
  tenant_id        text NOT NULL,
  account_id       text NOT NULL,
  mode             text NOT NULL,
  version          bigint NOT NULL DEFAULT 1,     -- increments on every economic mutation
  cash             numeric(20,6) NOT NULL,
  start_equity     numeric(20,6) NOT NULL,
  day_start_equity numeric(20,6) NOT NULL,
  peak_equity      numeric(20,6) NOT NULL,
  realized_pnl     numeric(20,6) NOT NULL DEFAULT 0,
  fees             numeric(20,6) NOT NULL DEFAULT 0,
  broker_cash      numeric(20,6),
  broker_equity    numeric(20,6),
  broker_buying_power numeric(20,6),
  broker_synced_at timestamptz,
  divergent        boolean NOT NULL DEFAULT false,
  updated_at       timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, account_id, mode),
  FOREIGN KEY (tenant_id, account_id, mode) REFERENCES account
);

CREATE TABLE position_lot (
  tenant_id     text NOT NULL,
  account_id    text NOT NULL,
  mode          text NOT NULL,
  sleeve        text NOT NULL,            -- strategy version sleeve ('external' for unattributed)
  instrument_id text NOT NULL,
  symbol        text NOT NULL,
  qty           numeric(20,6) NOT NULL,
  cost          numeric(20,6) NOT NULL,   -- total cost basis
  opened_at     timestamptz NOT NULL,
  PRIMARY KEY (tenant_id, account_id, mode, sleeve, instrument_id),
  CHECK (qty >= 0)
);

CREATE TABLE posting (
  tenant_id     text NOT NULL,
  posting_id    bigserial,
  journal_id    text NOT NULL,
  account_id    text NOT NULL,
  mode          text NOT NULL,
  kind          text NOT NULL CHECK (kind IN ('cash','position','fee','realized')),
  sleeve        text NOT NULL,
  instrument_id text,
  qty           numeric(20,6) NOT NULL DEFAULT 0,
  amount        numeric(20,6) NOT NULL,
  created_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, posting_id)
);
CREATE INDEX posting_journal ON posting (tenant_id, journal_id);

CREATE TABLE intent (
  tenant_id        text NOT NULL,
  intent_id        text NOT NULL,
  account_id       text NOT NULL,
  mode             text NOT NULL,
  purpose          text NOT NULL CHECK (purpose IN ('entry','exit')),
  candidate_id     text,
  run_id           text,
  parent_intent_id text,                  -- exit -> entry
  strategy_version text NOT NULL,
  instrument_id    text NOT NULL,
  symbol           text NOT NULL,
  side             text NOT NULL CHECK (side IN ('buy','sell')),
  quantity         numeric(20,6) NOT NULL CHECK (quantity > 0),
  order_type       text NOT NULL CHECK (order_type IN ('limit','market','stop','stop_limit')),
  limit_price      numeric(18,6),
  stop_price       numeric(18,6),
  tif              text NOT NULL CHECK (tif IN ('day','gtc','ioc','opg','cls')),
  exit_policy_id   text,
  exit_policy      jsonb,
  entry_window_end timestamptz,
  expires_at       timestamptz NOT NULL,
  intent_hash      text NOT NULL,
  command_key      text NOT NULL,
  state            text NOT NULL,         -- Proposed | Held | Authorized | Vetoed | Expired | Dispatched | Closed
  revision         int NOT NULL DEFAULT 1,
  created_at       timestamptz NOT NULL DEFAULT now(),
  updated_at       timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, intent_id),
  UNIQUE (tenant_id, account_id, mode, command_key)
);

CREATE TABLE risk_decision (
  tenant_id        text NOT NULL,
  decision_id      text NOT NULL,
  intent_id        text NOT NULL,
  intent_hash      text NOT NULL,
  account_version  bigint NOT NULL,
  limits_version   text NOT NULL,
  mandate_id       text,
  decision         text NOT NULL CHECK (decision IN ('approve','veto','hold')),
  reasons          jsonb NOT NULL,
  checks           jsonb NOT NULL,
  reservation_id   text,
  authorized_until timestamptz,
  signature        text NOT NULL,
  decided_by       text NOT NULL,
  created_at       timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, decision_id)
);

CREATE TABLE reservation (
  tenant_id      text NOT NULL,
  reservation_id text NOT NULL,
  account_id     text NOT NULL,
  mode           text NOT NULL,
  intent_id      text NOT NULL,
  cash           numeric(20,6) NOT NULL,
  qty            numeric(20,6) NOT NULL,
  status         text NOT NULL CHECK (status IN ('held','released')),
  created_at     timestamptz NOT NULL DEFAULT now(),
  released_at    timestamptz,
  PRIMARY KEY (tenant_id, reservation_id),
  UNIQUE (tenant_id, intent_id)
);

CREATE TABLE outbox (
  tenant_id        text NOT NULL,
  outbox_id        bigserial,
  account_id       text NOT NULL,
  mode             text NOT NULL,
  lane             text NOT NULL CHECK (lane IN ('recovery','execution','cancel')),
  kind             text NOT NULL,
  ref              text NOT NULL,
  payload          jsonb NOT NULL,
  available_at     timestamptz NOT NULL DEFAULT now(),
  lease_owner      text,
  lease_token      bigint,
  lease_expires_at timestamptz,
  attempts         int NOT NULL DEFAULT 0,
  done_at          timestamptz,
  result           jsonb,
  created_at       timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, outbox_id),
  UNIQUE (tenant_id, lane, kind, ref)
);
CREATE INDEX outbox_pending ON outbox (lane, available_at) WHERE done_at IS NULL;

CREATE TABLE broker_order (
  tenant_id          text NOT NULL,
  order_id           text NOT NULL,
  intent_id          text NOT NULL,
  account_id         text NOT NULL,
  mode               text NOT NULL,
  broker             text NOT NULL,
  client_order_id    text NOT NULL,
  broker_order_id    text,
  state              text NOT NULL,       -- New | DispatchStarted | Submitted | Acknowledged | PartiallyFilled | Filled | CancelPending | Canceled | Rejected | Expired | Unknown
  quantity           numeric(20,6) NOT NULL,
  cum_qty            numeric(20,6) NOT NULL DEFAULT 0,
  avg_price          numeric(18,6),
  dispatch_token     bigint,
  dispatch_started_at timestamptz,
  acknowledged_at    timestamptz,
  cancel_requested_at timestamptz,
  unknown_since      timestamptz,
  last_broker_status text,
  replaces_order_id  text,
  aggregate_seq      int NOT NULL DEFAULT 0,
  revision           int NOT NULL DEFAULT 1,
  updated_at         timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, order_id),
  UNIQUE (tenant_id, intent_id),
  UNIQUE (tenant_id, broker, mode, account_id, client_order_id),
  CHECK (cum_qty >= 0 AND cum_qty <= quantity)
);

CREATE TABLE execution (
  tenant_id    text NOT NULL,
  broker       text NOT NULL,
  mode         text NOT NULL,
  account_id   text NOT NULL,
  execution_id text NOT NULL,
  order_id     text NOT NULL,
  qty          numeric(20,6) NOT NULL,
  price        numeric(18,6) NOT NULL,
  fee          numeric(14,6) NOT NULL DEFAULT 0,
  executed_at  timestamptz NOT NULL,
  received_at  timestamptz NOT NULL DEFAULT now(),
  busted       boolean NOT NULL DEFAULT false,
  correction_of text,
  PRIMARY KEY (tenant_id, broker, mode, account_id, execution_id)
);

CREATE TABLE allocation (
  tenant_id    text NOT NULL,
  execution_key text NOT NULL,            -- broker/mode/account/execution_id
  sleeve       text NOT NULL,
  qty          numeric(20,6) NOT NULL,
  rule         text NOT NULL,             -- declared allocation rule
  PRIMARY KEY (tenant_id, execution_key, sleeve)
);

CREATE TABLE exit_plan (
  tenant_id       text NOT NULL,
  plan_id         text NOT NULL,
  account_id      text NOT NULL,
  mode            text NOT NULL,
  entry_intent_id text NOT NULL,
  instrument_id   text NOT NULL,
  symbol          text NOT NULL,
  sleeve          text NOT NULL,
  policy          jsonb NOT NULL,
  entered_on      date NOT NULL,
  entry_price     numeric(18,6) NOT NULL,
  protect_qty     numeric(20,6) NOT NULL,
  highest_close   numeric(18,6) NOT NULL,
  state           text NOT NULL CHECK (state IN ('armed','exiting','closed','operator')),
  exit_reason     text,
  heartbeat_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, plan_id),
  UNIQUE (tenant_id, entry_intent_id)
);

CREATE TABLE alert (
  tenant_id   text NOT NULL,
  alert_id    text NOT NULL,
  account_id  text,
  mode        text,
  severity    text NOT NULL CHECK (severity IN ('info','warning','critical')),
  kind        text NOT NULL,
  message     text NOT NULL,
  ref         text,
  created_at  timestamptz NOT NULL DEFAULT now(),
  resolved_at timestamptz,
  PRIMARY KEY (tenant_id, alert_id)
);
CREATE UNIQUE INDEX alert_open_once ON alert (tenant_id, kind, coalesce(ref, '')) WHERE resolved_at IS NULL;

CREATE TABLE worker_fence (
  lane         text PRIMARY KEY,          -- e.g. order-writer:cell-1
  epoch        bigint NOT NULL,
  owner        text NOT NULL,
  heartbeat_at timestamptz NOT NULL
);

-- ============================================================== events (outbox for projections + UI cursor)
CREATE TABLE event (
  tenant_id     text NOT NULL,
  seq           bigserial,
  stream        text NOT NULL,            -- run:<id> | account:<id>:<mode>
  schema        text NOT NULL,            -- e.g. desk.order.fill.v1
  aggregate_id  text NOT NULL,
  aggregate_seq int NOT NULL DEFAULT 0,
  correlation_id text,
  mode          text,
  payload       jsonb NOT NULL,
  occurred_at   timestamptz NOT NULL,
  created_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, seq)
);
CREATE INDEX event_stream ON event (tenant_id, stream, seq);

CREATE OR REPLACE FUNCTION event_notify() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('harness_events', NEW.tenant_id || '|' || NEW.stream || '|' || NEW.seq);
  RETURN NULL;
END $$;
CREATE TRIGGER event_notify AFTER INSERT ON event FOR EACH ROW EXECUTE FUNCTION event_notify();

CREATE TABLE audit_log (
  tenant_id  text NOT NULL,
  seq        bigserial,
  actor      text NOT NULL,
  action     text NOT NULL,
  ref        text,
  payload    jsonb NOT NULL,
  prev_hash  text NOT NULL,
  hash       text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, seq)
);

CREATE TABLE private_overlay (
  tenant_id    text NOT NULL,
  account_id   text NOT NULL,
  mode         text NOT NULL,
  candidate_id text NOT NULL,
  snapshot_id  text NOT NULL,
  payload      jsonb NOT NULL,
  updated_at   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, account_id, mode, candidate_id)
);

-- ============================================================== memory (spec 21, 34)
CREATE TABLE memory_revision (
  tenant_id       text NOT NULL,
  subject_id      text NOT NULL,
  scope_id        text NOT NULL,          -- 'user' | 'account:<id>:<mode>' (normalised, never NULL)
  memory_key      text NOT NULL,
  rev             bigint NOT NULL CHECK (rev > 0),
  kind            text NOT NULL CHECK (kind IN ('session','semantic','episodic','procedural')),
  source_event_id text NOT NULL,
  source_hash     text NOT NULL,
  trust_class     text NOT NULL CHECK (trust_class IN ('user_confirmed','user_asserted','computed','model_proposed')),
  observed_at     timestamptz NOT NULL,
  effective_at    timestamptz NOT NULL,
  expires_at      timestamptz,
  matured_at      timestamptz,            -- episodic: when the outcome became known
  disposition     text NOT NULL CHECK (disposition IN ('proposed','confirmed','superseded','forgotten','conflict')),
  value           jsonb,                  -- small values inline; NULL after forget
  purpose         text NOT NULL DEFAULT 'personalization',
  consent_epoch   bigint NOT NULL,
  supersedes      bigint,
  PRIMARY KEY (tenant_id, subject_id, scope_id, memory_key, rev),
  UNIQUE (tenant_id, subject_id, scope_id, memory_key, source_event_id),
  CHECK (expires_at IS NULL OR expires_at > effective_at)
);
CREATE INDEX memory_as_known ON memory_revision (tenant_id, subject_id, scope_id, memory_key, observed_at DESC);

CREATE TABLE memory_head (
  tenant_id  text NOT NULL,
  subject_id text NOT NULL,
  scope_id   text NOT NULL,
  memory_key text NOT NULL,
  rev        bigint NOT NULL,
  PRIMARY KEY (tenant_id, subject_id, scope_id, memory_key),
  FOREIGN KEY (tenant_id, subject_id, scope_id, memory_key, rev)
    REFERENCES memory_revision (tenant_id, subject_id, scope_id, memory_key, rev)
);

CREATE TABLE memory_epoch (
  tenant_id  text NOT NULL,
  subject_id text NOT NULL,
  epoch      bigint NOT NULL,
  PRIMARY KEY (tenant_id, subject_id)
);

CREATE TABLE memory_tombstone (
  tenant_id  text NOT NULL,
  subject_id text NOT NULL,
  scope_id   text NOT NULL,
  memory_key text NOT NULL,
  forgotten_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, subject_id, scope_id, memory_key)
);

CREATE TABLE memory_command (
  tenant_id    text NOT NULL,
  command_id   text NOT NULL,
  request_hash text NOT NULL,
  result       jsonb NOT NULL,
  PRIMARY KEY (tenant_id, command_id)
);

-- ============================================================== row-level security + grants
DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['principal','account','mandate','kill_switch','idempotency','run','node_attempt',
    'screen_row','candidate','model_receipt','tool_receipt','account_state','position_lot','posting','intent',
    'risk_decision','reservation','outbox','broker_order','execution','allocation','exit_plan','alert','event',
    'audit_log','private_overlay','memory_revision','memory_head','memory_epoch','memory_tombstone','memory_command']
  LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format($p$CREATE POLICY tenant_isolation ON %I
                     USING (tenant_id = current_setting('app.tenant_id', true))
                     WITH CHECK (tenant_id = current_setting('app.tenant_id', true))$p$, t);
  END LOOP;
END $$;
