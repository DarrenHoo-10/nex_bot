-- Draft and review requests use the same chapter ticket. A review candidate
-- is encrypted and removed with its source-dependent draft.
ALTER TABLE app.library_drafts
  ADD COLUMN inflight jsonb NOT NULL DEFAULT '{}',
  ADD COLUMN review_cipher text NOT NULL DEFAULT '';
CREATE INDEX library_draft_inflight ON app.library_drafts(wid,(inflight->>'key'))
  WHERE inflight <> '{}';

-- Keep waiting regroup batches separate from the workspace scan cursor.
-- The flight has IDs, digests and counters only. No body or model output.
CREATE TABLE app.library_sort_wait (
  wid uuid NOT NULL REFERENCES control.workspace,
  range_key text NOT NULL CHECK(length(range_key)=64),
  inflight jsonb NOT NULL,
  next_at bigint NOT NULL,
  PRIMARY KEY(wid, range_key)
);
CREATE INDEX library_sort_due ON app.library_sort_wait(wid,next_at,range_key);
CREATE UNIQUE INDEX library_sort_request ON app.library_sort_wait(wid,(inflight->>'key'));

-- Closing an uncertain request withdraws its right to apply a late result.
-- Keep an immutable owner decision without retaining document or prompt data.
CREATE TABLE app.library_closed (
  wid uuid NOT NULL REFERENCES control.workspace,
  request_key text NOT NULL CHECK(length(request_key)=64),
  kind text NOT NULL CHECK(kind IN ('matters','regroup','compose','review')),
  actor_digest text NOT NULL,
  closed_at bigint NOT NULL,
  PRIMARY KEY(wid,request_key)
);
SELECT control.protect('app.library_sort_wait');
SELECT control.guard('app.library_sort_wait');
SELECT control.protect('app.library_closed');
SELECT control.guard('app.library_closed');
CREATE TRIGGER library_closed_immutable BEFORE UPDATE OR DELETE ON app.library_closed
  FOR EACH ROW EXECUTE FUNCTION app.immutable();
