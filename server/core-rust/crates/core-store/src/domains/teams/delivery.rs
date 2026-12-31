use super::*;

impl PgWrite {
    /// A recovered worktree can first report the parent directory. While
    /// action=baseline still fences claims, refresh both durable copies.
    pub(super) async fn team_refresh_baseline(
        &mut self,
        cipher: &WorkspaceCipher,
        worker: &V,
        version: &V,
    ) -> Result<()> {
        let cwd = version["cwd"].as_str().unwrap_or_else(|| s(worker, "cwd"));
        let base = version["head"].as_str().or(worker["base_ref"].as_str());
        let row=one!(self,"UPDATE app.cli_team_mail m SET payload_json=(coalesce(payload_json::jsonb,'{}') ||
            jsonb_build_object('cwd',$3::text,'baseRef',$4::text))::text
            WHERE wid=app.current_wid() AND id=(SELECT id FROM app.cli_team_mail WHERE wid=app.current_wid()
            AND run_id=$1 AND recipient=$2 AND type='task' AND status='pending' ORDER BY seq DESC LIMIT 1)
            RETURNING to_jsonb(m.id)",s(worker,"run_id"),format!("worker:{}",s(worker,"id")),cwd,base);
        let Some(mid) = row.as_str() else {
            return Ok(());
        };
        let effect = one!(
            self,
            "SELECT to_jsonb(e) FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
            WHERE e.wid=app.current_wid() AND e.mail_id=$1 AND e.operation='send'
            AND NOT e.lookup_only AND o.state='ready' LIMIT 1",
            mid
        );
        if let Some(payload) = effect["payload"].as_str() {
            let mut op: V = cipher.decrypt_json(payload)?;
            for field in ["payload", "card"] {
                if !op[field].is_null() && !op[field].is_object() {
                    return Err(CoreError::Invalid);
                }
                op[field]["cwd"] = cwd.into();
                op[field]["baseRef"] = json!(base);
            }
            exec!(
                self,
                "UPDATE app.cli_team_effects SET payload=$2 WHERE wid=app.current_wid() AND effect_key=$1",
                s(&effect, "effect_key"),
                cipher.encrypt_json(&op)?
            );
        }
        Ok(())
    }
    /// Only a definite refusal *before* enqueue can reach this path. Do not
    /// use the outbox's finite transport retries for offline team members.
    pub(super) async fn team_defer_mail(
        &mut self,
        attempt: &Attempt,
        op: &V,
        wait_online: bool,
        now: i64,
    ) -> Result<bool> {
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Invalid)?;
        let delay: Option<i64> = sqlx::query_scalar(
            "UPDATE app.outbox o SET state='ready',claim_until=NULL,claim_epoch=NULL,
             attempt_id=NULL,due_at=clock_timestamp()
             WHERE o.wid=app.current_wid() AND o.effect_key=$1 AND o.attempt_id=$2
             AND o.claim_epoch=$3 AND o.state='sending' AND EXISTS (
                SELECT FROM app.cli_team_mail m WHERE m.wid=o.wid AND m.id=$4
                AND m.status='pending' AND m.hold_reason IS NULL AND m.read_at IS NULL
                AND m.outbox_id IS NULL AND m.delivered_at IS NULL)
             RETURNING 1000::bigint << least(attempts-1,6)",
        )
        .bind(attempt.key.as_str())
        .bind(attempt.attempt_id)
        .bind(epoch)
        .bind(s(op, "mailId"))
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(delay) = delay else { return Ok(false) };
        let device = s(op, "sessionKey")
            .split_once(':')
            .map(|p| p.0)
            .filter(|_| wait_online);
        exec!(
            self,
            "UPDATE app.cli_team_effects SET due_ms=$2,retry_device=$3
            WHERE wid=app.current_wid() AND effect_key=$1",
            attempt.key.as_str(),
            now + delay,
            device
        );
        self.notify_on_commit(TOPIC);
        Ok(true)
    }

    /// D25 may call this after installing a synced device generation. Only
    /// unsent envelopes are woken, never an unknown receipt or direct steer.
    pub async fn team_device_ready(&mut self, device: &str) -> Result<bool> {
        match self.context().principal() {
            Principal::Job(_) => (),
            Principal::Device(id) if id == device => (),
            _ => return Err(CoreError::Forbidden),
        }
        Ok(self.team_wake_mail(&[device], true).await? > 0)
    }

    pub(super) async fn team_wake_mail(&mut self, devices: &[&str], synced: bool) -> Result<u64> {
        if devices.is_empty() {
            return Ok(0);
        }
        // The normal online sweep also runs on recovery, including after the
        // owning team is finished. Only parked, never-submitted stops wake.
        let n=sqlx::query_scalar::<_,i64>("WITH parked AS (
            SELECT e.wid,e.effect_key FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
            WHERE e.wid=app.current_wid() AND e.operation='stop' AND e.retry_device=ANY($1::text[])
            AND o.state='ready' AND NOT e.lookup_only ORDER BY e.due_ms,e.effect_key LIMIT 50), resumed AS (
            UPDATE app.cli_team_effects e SET due_ms=0,retry_device=NULL FROM parked
            WHERE (e.wid,e.effect_key)=(parked.wid,parked.effect_key) AND e.retry_device=ANY($1::text[])
            RETURNING e.effect_key), due AS (
            SELECT e.wid,e.effect_key FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
            JOIN app.cli_team_runs r ON (r.wid,r.id)=(e.wid,e.run_id)
            LEFT JOIN app.cli_team_workers w ON (w.wid,w.id)=(e.wid,e.worker_id)
            WHERE e.wid=app.current_wid() AND e.operation='send' AND NOT e.lookup_only
            AND o.state='ready' AND o.attempts>0 AND e.due_ms>0
            AND (e.retry_device=ANY($1::text[]) OR ($2 AND coalesce(w.device_id,r.device_id)=ANY($1)))
            ORDER BY e.due_ms,e.effect_key LIMIT 50 FOR UPDATE OF e SKIP LOCKED), mail AS (
            UPDATE app.cli_team_effects e SET due_ms=0,retry_device=NULL FROM due
            WHERE (e.wid,e.effect_key)=(due.wid,due.effect_key) RETURNING e.effect_key)
            SELECT greatest((SELECT count(*) FROM resumed),(SELECT count(*) FROM mail))")
            .bind(devices).bind(synced).fetch_one(self.connection()).await.map_err(db_error)?;
        if n > 0 {
            self.notify_on_commit(TOPIC)
        }
        Ok(n as u64)
    }

    // Legacy hold_reason normally carries the actual error code. A bare
    // 'denied' is not proof of non-execution, nor is a user-written message.
    pub(super) async fn team_restore_mail(
        &mut self,
        run: &str,
        recipient: Option<&str>,
    ) -> Result<()> {
        exec!(self,"WITH held AS (
            SELECT m.wid,m.id FROM app.cli_team_mail m WHERE m.wid=app.current_wid() AND m.run_id=$1
            AND ($2::text IS NULL OR m.recipient=$2)
            AND m.status='held' AND m.read_at IS NULL AND m.delivered_at IS NULL AND m.outbox_id IS NULL
            AND m.hold_reason IN ('device_offline','syncing','busy','denied')
            AND (m.hold_reason<>'denied' OR (m.payload_json::jsonb->'notExecuted'='true'::jsonb
                AND m.payload_json::jsonb->>'errorCode' IN ('device_offline','syncing','busy')))
            AND coalesce(m.delivery_request_id,'') NOT LIKE 'team-steer:%'
            AND coalesce(m.payload_json::jsonb->>'deliveryMode','')<>'steer'
            AND NOT EXISTS (SELECT FROM app.cli_team_effects e WHERE e.wid=m.wid AND e.mail_id=m.id)
            ORDER BY m.seq LIMIT 20)
            UPDATE app.cli_team_mail m SET status='pending',hold_reason=NULL,delivery_request_id=NULL
            FROM held WHERE (m.wid,m.id)=(held.wid,held.id)",run,recipient);
        Ok(())
    }
}
