-- "closed" means the caller ended this attempt without claiming that the
-- remote mutation failed. The original id, kind and reference remain auditable.
ALTER TABLE control.identity_effect
  DROP CONSTRAINT identity_effect_state_check,
  ADD CHECK(state IN ('ready','sending','done','failed','unknown','closed')),
  ADD COLUMN resolution text,
  ADD COLUMN paused boolean NOT NULL DEFAULT false;
CREATE INDEX identity_reconciliation ON control.identity_effect(wid,kind,ref)
  WHERE state='unknown';
CREATE INDEX identity_ready ON control.identity_effect(wid,due_ms,updated_at)
  WHERE state='ready' AND NOT paused;
CREATE INDEX delete_probes ON control.identity_effect(wid,due_ms)
  WHERE kind='delete' AND state='unknown' AND NOT paused;

-- A single bad publication must not starve unrelated OAuth states/monitors.
ALTER TABLE app.identity_callbacks
  ADD COLUMN failures integer NOT NULL DEFAULT 0 CHECK(failures>=0),
  ADD COLUMN due_ms bigint NOT NULL DEFAULT 0;
DROP INDEX app.identity_pending;
CREATE INDEX identity_pending ON app.identity_callbacks(wid,due_ms,kind,digest)
  WHERE pending AND failures<10;
