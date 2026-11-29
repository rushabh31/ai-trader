-- Order service support tables (spec 7, 27, 28).

-- Broker stream inbox: one row per delivered broker event key. A duplicate delivery bumps the
-- transport counter and changes nothing else.
CREATE TABLE broker_inbox (
  tenant_id   text NOT NULL,
  broker      text NOT NULL,
  mode        text NOT NULL,
  account_id  text NOT NULL,
  event_key   text NOT NULL,
  deliveries  int NOT NULL DEFAULT 1,
  first_seen  timestamptz NOT NULL DEFAULT now(),
  last_seen   timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, broker, mode, account_id, event_key)
);
ALTER TABLE broker_inbox ENABLE ROW LEVEL SECURITY;
ALTER TABLE broker_inbox FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON broker_inbox USING (tenant_id = current_setting('app.tenant_id', true))
  WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

-- The simulated broker's own book (paper venue for tests, demos and fault injection). It plays
-- the part of an external system: the harness only reaches it through the broker adapter.
CREATE TABLE sim_order (
  venue_account   text NOT NULL,          -- tenant/account/mode as the venue sees it
  broker_order_id text NOT NULL,
  client_order_id text NOT NULL,
  request         jsonb NOT NULL,
  status          text NOT NULL,          -- accepted | partially_filled | filled | pending_cancel | canceled | expired | rejected
  cum_qty         numeric(20,6) NOT NULL DEFAULT 0,
  executions      jsonb NOT NULL DEFAULT '[]',
  events          jsonb NOT NULL DEFAULT '[]',
  session_day     date,
  created_at      timestamptz NOT NULL,
  updated_at      timestamptz NOT NULL,
  PRIMARY KEY (venue_account, broker_order_id),
  UNIQUE (venue_account, client_order_id)
);

CREATE TABLE sim_external (
  venue_account text NOT NULL,
  seq           bigserial,
  symbol        text NOT NULL,
  qty           numeric(20,6) NOT NULL,   -- signed: an out-of-band trade at the venue
  created_at    timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (venue_account, seq)
);
