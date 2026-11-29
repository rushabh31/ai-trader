-- API, projection and gateway support (spec 19, 24, 27).

-- Which accounts a principal may see or act on. The gateway derives the effective account from
-- this binding and rejects a request whose route names any other account.
CREATE TABLE principal_account (
  tenant_id    text NOT NULL,
  principal_id text NOT NULL,
  account_id   text NOT NULL,
  mode         text NOT NULL,
  PRIMARY KEY (tenant_id, principal_id, account_id, mode),
  FOREIGN KEY (tenant_id, principal_id) REFERENCES principal ON DELETE CASCADE
);

-- Last applied event offset per projection consumer (shown as projection age in the UI).
CREATE TABLE projection_offset (
  tenant_id  text NOT NULL,
  projection text NOT NULL,
  seq        bigint NOT NULL DEFAULT 0,
  applied_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (tenant_id, projection)
);

DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['principal_account','projection_offset'] LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    EXECUTE format($p$CREATE POLICY tenant_isolation ON %I
                     USING (tenant_id = current_setting('app.tenant_id', true))
                     WITH CHECK (tenant_id = current_setting('app.tenant_id', true))$p$, t);
  END LOOP;
END $$;

CREATE INDEX IF NOT EXISTS candidate_run ON candidate (tenant_id, run_id, rank);
CREATE INDEX IF NOT EXISTS shared_analysis_lookup ON shared_analysis (instrument_id, strategy_version, snapshot_id);
