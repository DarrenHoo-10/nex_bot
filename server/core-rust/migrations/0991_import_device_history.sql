-- A pre-cutover unknown is evidence for the original operation only. Native
-- interruptions retain the default and continue to fence conflicting calls.
ALTER TABLE app.device_calls ADD COLUMN legacy_unknown boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT device_history_never_live
    CHECK (NOT legacy_unknown OR status NOT IN ('queued','delivered','running'));
CREATE INDEX device_calls_native_unknown ON app.device_calls(wid, device_id)
    WHERE status = 'unknown' AND NOT legacy_unknown;
CREATE STATISTICS device_calls_unknown_mcv (mcv) ON status, legacy_unknown
    FROM app.device_calls;
