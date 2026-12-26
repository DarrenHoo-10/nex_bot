-- Exchange recovery distinguishes a crashed G from an in-flight request.
ALTER TABLE control.finance_exchange ADD COLUMN claim_epoch bigint;
ALTER TABLE app.finance_receipts
  ADD COLUMN checks integer NOT NULL DEFAULT 0,
  ADD COLUMN check_after bigint NOT NULL DEFAULT 0;
ALTER TABLE app.finance_closed DROP CONSTRAINT finance_closed_reason_check,
  ADD CHECK(reason IN ('removed','restarted','cancelled','renewable','unsent','not_applied'));
CREATE INDEX finance_repeatable ON app.finance_receipts(wid,created_at)
 WHERE (operation LIKE 'renew:%' OR operation LIKE 'compact:%') AND state IN ('sending','unknown');
-- A retired proxy session must remain restricted, even when no longer
-- eligible as the authorization source for scheduled history imports.
ALTER TABLE app.stock_finance_sessions ADD COLUMN history_active boolean NOT NULL DEFAULT true;
CREATE INDEX finance_history_active ON app.stock_finance_sessions(wid,instance_id,grant_id,session_id)
 WHERE history_active;
