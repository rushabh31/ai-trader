-- Provider route qualification per role (spec 4, milestone 2) and broker conformance results.
CREATE TABLE route_qualification (
  route         text NOT NULL,
  role          text NOT NULL,
  prompt_digest text NOT NULL,
  status        text NOT NULL CHECK (status IN ('pass','fail')),
  report        jsonb NOT NULL,
  tested_at     timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (route, role, prompt_digest)
);

CREATE TABLE broker_conformance (
  broker     text NOT NULL,
  mode       text NOT NULL,
  capability text NOT NULL,
  status     text NOT NULL CHECK (status IN ('pass','fail','disabled')),
  report     jsonb NOT NULL,
  tested_at  timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (broker, mode, capability)
);

-- Per-run inference budget reservations (reserve before fan-out, return unused).
CREATE TABLE budget_ledger (
  tenant_id  text NOT NULL,
  entry_id   bigserial,
  run_id     text NOT NULL,
  kind       text NOT NULL CHECK (kind IN ('reserve','spend','release')),
  tokens     bigint NOT NULL,
  usd        numeric(14,6) NOT NULL,
  ref        text,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, entry_id)
);
ALTER TABLE budget_ledger ENABLE ROW LEVEL SECURITY;
ALTER TABLE budget_ledger FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON budget_ledger
  USING (tenant_id = current_setting('app.tenant_id', true))
  WITH CHECK (tenant_id = current_setting('app.tenant_id', true));
