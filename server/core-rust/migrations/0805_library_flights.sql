-- Each committed cursor owns at most one D22 or D15 request. The JSON
-- contains only cursor bounds, IDs, versions, hashes and progress, no body.
ALTER TABLE app.matter_state ADD COLUMN inflight jsonb NOT NULL DEFAULT '{}';
ALTER TABLE app.matter_sorting ADD COLUMN inflight jsonb NOT NULL DEFAULT '{}';
CREATE INDEX matter_state_inflight ON app.matter_state(wid,(inflight->>'key'))
  WHERE inflight <> '{}';
