-- Mobile notifications v3: per-device notification rules, push-to-start tokens,
-- feature negotiation, Live Activity pacing/keepalive/remote-start state, and
-- 7-day push delivery + coalesced silent withdraw tables.
-- Defaults preserve existing behavior for older clients that omit new fields.

ALTER TABLE app.apns_devices
  ADD COLUMN IF NOT EXISTS start_token text,
  ADD COLUMN IF NOT EXISTS start_hash text,
  ADD COLUMN IF NOT EXISTS rules_json jsonb,
  ADD COLUMN IF NOT EXISTS features text[] NOT NULL DEFAULT '{}',
  ADD COLUMN IF NOT EXISTS activity_last_sent_at bigint NOT NULL DEFAULT 0,
  ADD COLUMN IF NOT EXISTS activity_token_at bigint NOT NULL DEFAULT 0,
  ADD COLUMN IF NOT EXISTS activity_waiting_sig text NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS activity_had_active boolean NOT NULL DEFAULT false,
  ADD COLUMN IF NOT EXISTS activity_start_at bigint NOT NULL DEFAULT 0,
  ADD COLUMN IF NOT EXISTS activity_start_retry_at bigint NOT NULL DEFAULT 0,
  ADD COLUMN IF NOT EXISTS activity_start_round boolean NOT NULL DEFAULT false,
  ADD COLUMN IF NOT EXISTS activity_dismissed_round boolean NOT NULL DEFAULT false,
  ADD COLUMN IF NOT EXISTS withdraw_last_sent_at bigint NOT NULL DEFAULT 0,
  ADD COLUMN IF NOT EXISTS withdraw_retry_at bigint NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS apns_devices_start_hash
  ON app.apns_devices(wid, start_hash)
  WHERE start_hash IS NOT NULL;

CREATE TABLE IF NOT EXISTS app.push_deliveries (
  wid uuid NOT NULL REFERENCES control.workspace,
  token_hash text NOT NULL,
  kind text NOT NULL CHECK (kind IN ('request', 'session', 'bot')),
  target_id text NOT NULL CHECK (target_id <> ''),
  delivered_at bigint NOT NULL,
  expires_at bigint NOT NULL,
  PRIMARY KEY (wid, token_hash, kind, target_id),
  FOREIGN KEY (wid, token_hash) REFERENCES app.apns_devices(wid, token_hash) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS push_deliveries_target
  ON app.push_deliveries(wid, kind, target_id);
CREATE INDEX IF NOT EXISTS push_deliveries_expires
  ON app.push_deliveries(wid, expires_at);
SELECT control.protect('app.push_deliveries'), control.guard('app.push_deliveries');

CREATE TABLE IF NOT EXISTS app.push_withdraw_queue (
  wid uuid NOT NULL REFERENCES control.workspace,
  token_hash text NOT NULL,
  kind text NOT NULL CHECK (kind IN ('request', 'session', 'bot')),
  target_id text NOT NULL CHECK (target_id <> ''),
  queued_at bigint NOT NULL,
  due_at bigint NOT NULL,
  batch_id uuid,
  batched_at bigint,
  PRIMARY KEY (wid, token_hash, kind, target_id),
  FOREIGN KEY (wid, token_hash) REFERENCES app.apns_devices(wid, token_hash) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS push_withdraw_due
  ON app.push_withdraw_queue(wid, due_at, token_hash)
  WHERE batch_id IS NULL;
CREATE INDEX IF NOT EXISTS push_withdraw_batch
  ON app.push_withdraw_queue(wid, batch_id)
  WHERE batch_id IS NOT NULL;
SELECT control.protect('app.push_withdraw_queue'), control.guard('app.push_withdraw_queue');

DO $$
DECLARE runtime_role name;
BEGIN
  FOR runtime_role IN
    SELECT p.login FROM control.principal p JOIN pg_roles r
      ON r.oid=p.role_oid AND r.rolname=p.login WHERE p.purpose='runtime'
    UNION
    SELECT p.login FROM control.shared_principal p JOIN pg_roles r
      ON r.oid=p.role_oid AND r.rolname=p.login WHERE p.purpose='runtime'
  LOOP
    EXECUTE format(
      'GRANT SELECT, INSERT, UPDATE, DELETE ON app.push_deliveries, app.push_withdraw_queue TO %I',
      runtime_role
    );
  END LOOP;
END $$;
