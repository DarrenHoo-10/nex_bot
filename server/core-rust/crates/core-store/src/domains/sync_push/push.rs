use super::results::{PriorBindings, REVOKED, session_key};
use crate::{
    ReadTx, WriteTx,
    events::{Effect, EffectKey},
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::sync_push::{
        Client, PUSH_DELIVERY_RETENTION_MS, ProviderResult, Registration, WITHDRAW_COALESCE_MS,
        WITHDRAW_MIN_INTERVAL_MS, fit_withdraw_batch, now_ms,
    },
    legacy_crypto::WorkspaceCipher,
    legacy_digest::{JsValue, hash, json_stringify},
};
use core_wire::domains::sync_push::{Binding, Channel, PushRef};
use sqlx::Row;
use uuid::Uuid;

pub struct Address {
    pub session: String,
    pub sandbox: bool,
    pub ciphertext: String,
}
pub enum Audience<'a> {
    Cli,
    Approval,
    Reply(&'a str),
    Activity,
}
impl<M: Send> PgTx<M> {
    pub async fn push_delay(&mut self) -> Result<u64> {
        let w = self.context().wid();
        let now = now_ms();
        let outbox_ms = sqlx::query_scalar::<_, i64>(
            "SELECT coalesce(ceil(extract(epoch FROM (min(due_at)-clock_timestamp()))*1000)::bigint,15000)
             FROM app.outbox WHERE wid=$1 AND state='ready' AND kind='push'",
        )
        .bind(w)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let withdraw_due: Option<i64> = sqlx::query_scalar(
            "SELECT min(GREATEST(q.due_at, d.withdraw_last_sent_at + $2))
             FROM app.push_withdraw_queue q
             JOIN app.apns_devices d ON (d.wid, d.token_hash) = (q.wid, q.token_hash)
             WHERE q.wid=$1 AND q.batch_id IS NULL
               AND 'withdraw' = ANY(d.features) AND d.retry_after <= $3",
        )
        .bind(w)
        .bind(WITHDRAW_MIN_INTERVAL_MS)
        .bind(now)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let withdraw_ms = withdraw_due.map_or(15000, |due| due.saturating_sub(now).max(1));
        Ok(outbox_ms.min(withdraw_ms).clamp(1, 15000) as u64)
    }
    pub async fn push_status(
        &mut self,
        session: &str,
        topic: &str,
        at: i64,
    ) -> Result<Option<bool>> {
        let w = self.context().wid();
        sqlx::query_scalar(
            "SELECT last_error IS NOT NULL OR retry_after>$4 FROM app.apns_devices
 WHERE wid=$1 AND session_id=$2 AND bundle_id=$3 LIMIT 1",
        )
        .bind(w)
        .bind(session)
        .bind(topic)
        .bind(at)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn push_address(&mut self, p: &PushRef) -> Result<Option<Address>> {
        let wid = self.context().wid();
        let live = p.channel == Channel::Activity;
        let is_withdraw = p.channel == Channel::Apns && p.event.starts_with("withdraw:");
        let seq = if live && p.event.starts_with("live:") {
            Some(live_seq(&p.event)?)
        } else {
            None
        };
        let row = sqlx::query_as::<_, (String, bool, String)>(
            "SELECT session_id,environment='sandbox',
 CASE WHEN $4 THEN activity_token ELSE token_ciphertext END FROM app.apns_devices
 WHERE wid=$1 AND binding=$2 AND (CASE WHEN $4 THEN activity_hash=$3 AND activity_token IS NOT NULL AND ($6::bigint IS NULL OR activity_seq=$6)
 WHEN $7 THEN token_hash=$3 AND retry_after<=$5 AND 'withdraw'=ANY(features)
 ELSE token_hash=$3 AND retry_after<=$5 AND alerts_enabled END)",
        )
        .bind(wid)
        .bind(p.version)
        .bind(&p.digest)
        .bind(live)
        .bind(now_ms())
        .bind(seq)
        .bind(is_withdraw)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.map(|(session, sandbox, ciphertext)| Address {
            session,
            sandbox,
            ciphertext,
        }))
    }

    pub async fn push_withdraw_batch_items(
        &mut self,
        token_hash: &str,
        batch_id: Uuid,
    ) -> Result<Vec<(String, String)>> {
        let wid = self.context().wid();
        sqlx::query_as(
            "SELECT kind, target_id
             FROM app.push_withdraw_queue
             WHERE wid=$1 AND token_hash=$2 AND batch_id=$3
             ORDER BY queued_at ASC, kind ASC, target_id ASC",
        )
        .bind(wid)
        .bind(token_hash)
        .bind(batch_id)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
}
impl PgWrite {
    pub async fn push_binding(&mut self, b: &Binding, take: bool) -> Result<bool> {
        let w = self.context().wid();
        if b.hashes.is_empty() || b.hashes.len() > 3 || b.target.is_nil() || b.version.is_nil() {
            return Err(CoreError::Invalid);
        }
        let mut hashes = b.hashes.clone();
        hashes.sort();
        for digest in hashes {
            if !sqlx::query_scalar::<_, bool>("SELECT control.push_binding($1,$2,$3,$4,$5)")
                .bind(w)
                .bind(digest)
                .bind(b.target)
                .bind(b.version)
                .bind(take)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub async fn unregister_push(&mut self, session: &str) -> Result<()> {
        self.invalidate_push(session, false).await
    }

    pub async fn revoke_push(&mut self, session: &str) -> Result<()> {
        self.invalidate_push(session, true).await
    }

    async fn invalidate_push(&mut self, session: &str, revoked: bool) -> Result<()> {
        let w = self.context().wid();
        // Advance even for an empty session. If registration committed while
        // this write waited, the following READ COMMITTED delete sees it.
        sqlx::query(
            "INSERT INTO app.capacity_revisions AS r(wid,budget,revision)
                     VALUES($1,$2,$3) ON CONFLICT (wid,budget) DO UPDATE
                     SET revision=CASE WHEN excluded.revision=$4 THEN $4 ELSE r.revision+1 END
                     WHERE r.revision<>$4",
        )
        .bind(w)
        .bind(session_key(session))
        .bind(if revoked { REVOKED } else { 1_i64 })
        .bind(REVOKED)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query("DELETE FROM app.apns_devices WHERE wid=$1 AND session_id=$2")
            .bind(w)
            .bind(session)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    #[cfg(any(test, feature = "test-support"))]
    pub async fn register_push(
        &mut self,
        session: &str,
        c: &Client,
        r: &Registration,
        cipher: &WorkspaceCipher,
        version: Uuid,
    ) -> Result<()> {
        let prior = PriorBindings::read(self, session, c, r).await?;
        self.apply_push(session, c, r, cipher, version, &prior)
            .await
    }

    pub(super) async fn apply_push(
        &mut self,
        session: &str,
        c: &Client,
        r: &Registration,
        cipher: &WorkspaceCipher,
        version: Uuid,
        prior: &PriorBindings,
    ) -> Result<()> {
        let w = self.context().wid();
        let now = now_ms();
        let digest = hash(&r.token);
        let activity = r.activity.as_deref().map(hash);
        let start_hash = r.start_token.as_deref().map(hash);
        let rules_json = r
            .rules
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| CoreError::Invalid)?;
        let device = c
            .device_id
            .as_deref()
            .filter(|_| c.owner)
            .ok_or(CoreError::Forbidden)?;
        prior.advance(self).await?;
        if !prior.replaced.is_empty() {
            let count = sqlx::query(
                "DELETE FROM app.apns_devices WHERE wid=$1 AND device_id=$2
                AND bundle_id=$3 AND environment=$4 AND token_hash<>$5 AND binding=ANY($6)",
            )
            .bind(w)
            .bind(device)
            .bind(&r.topic)
            .bind(&r.environment)
            .bind(&digest)
            .bind(&prior.replaced)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if count != prior.replaced.len() as u64 {
                return Err(CoreError::Conflict);
            }
        }
        if !prior.detached.is_empty() {
            let count = sqlx::query(
                "UPDATE app.apns_devices SET activity_hash=NULL,activity_token=NULL,activity_token_at=0
                WHERE wid=$1 AND activity_hash=$2 AND token_hash<>$3 AND binding=ANY($4)",
            )
            .bind(w)
            .bind(&activity)
            .bind(&digest)
            .bind(&prior.detached)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if count != prior.detached.len() as u64 {
                return Err(CoreError::Conflict);
            }
        }
        if !prior.detached_start.is_empty() {
            let count = sqlx::query(
                "UPDATE app.apns_devices SET start_hash=NULL,start_token=NULL
                WHERE wid=$1 AND start_hash=$2 AND token_hash<>$3 AND binding=ANY($4)",
            )
            .bind(w)
            .bind(&start_hash)
            .bind(&digest)
            .bind(&prior.detached_start)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if count != prior.detached_start.len() as u64 {
                return Err(CoreError::Conflict);
            }
        }
        // Never fall back to INSERT for a missing prior token. The primary
        // and device keys turn racing first registrations into conflicts.
        let sql = if prior.token.is_some() {
            "UPDATE app.apns_devices AS d SET token_ciphertext=$3,session_id=$6,device_id=$7,environment=$8,bundle_id=$9,
             cli_enabled=$10,reply_bot_ids=$11,updated_at=greatest(d.updated_at+1,$12),activity_token=$13,activity_hash=$14,
             activity_bot_enabled=$15,activity_cli_enabled=$16,alerts_enabled=$17,reply_all_bots=$18,muted_bot_ids=$19,appearance=$20,binding=$21,activity_seq=0,activity_fingerprint='',
             start_token=$22,start_hash=$23,rules_json=$24,features=$25,
             activity_token_at=CASE WHEN $14 IS NULL THEN 0 WHEN d.activity_hash IS DISTINCT FROM $14 THEN $12 ELSE d.activity_token_at END,
             activity_dismissed_round=CASE WHEN $14 IS NOT NULL THEN false WHEN d.activity_hash IS NOT NULL AND $14 IS NULL AND d.activity_had_active THEN true ELSE d.activity_dismissed_round END,
             last_error=CASE WHEN d.session_id=$6 AND d.environment=$8 THEN d.last_error END,
             retry_after=CASE WHEN d.session_id=$6 AND d.environment=$8 THEN d.retry_after ELSE 0 END
             WHERE wid=$1 AND token_hash=$2 AND workspace_id=$4 AND owner_user_id=$5 AND binding=$26"
        } else {
            "INSERT INTO app.apns_devices(wid,token_hash,token_ciphertext,workspace_id,owner_user_id,session_id,device_id,platform,environment,bundle_id,cli_enabled,reply_bot_ids,created_at,updated_at,activity_token,activity_hash,activity_bot_enabled,activity_cli_enabled,alerts_enabled,reply_all_bots,muted_bot_ids,appearance,binding,start_token,start_hash,rules_json,features,activity_token_at)
             VALUES($1,$2,$3,$4,$5,$6,$7,'ios',$8,$9,$10,$11,$12,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,CASE WHEN $14 IS NOT NULL THEN $12 ELSE 0 END)"
        };
        let mut query = sqlx::query(sql)
            .bind(w)
            .bind(digest)
            .bind(cipher.encrypt(&r.token)?)
            .bind(&c.workspace_id)
            .bind(&c.user_id)
            .bind(session)
            .bind(device)
            .bind(&r.environment)
            .bind(&r.topic)
            .bind(r.cli)
            .bind(&r.reply)
            .bind(now)
            .bind(
                r.activity
                    .as_deref()
                    .map(|a| cipher.encrypt(a))
                    .transpose()?,
            )
            .bind(activity)
            .bind(r.live_bot)
            .bind(r.live_cli)
            .bind(r.alerts)
            .bind(r.all)
            .bind(&r.muted)
            .bind(&r.appearance)
            .bind(version)
            .bind(
                r.start_token
                    .as_deref()
                    .map(|t| cipher.encrypt(t))
                    .transpose()?,
            )
            .bind(start_hash)
            .bind(rules_json)
            .bind(&r.features);
        if let Some(expected) = prior.token {
            query = query.bind(expected);
        }
        if query
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected()
            != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn push_result(&mut self, p: &PushRef, result: ProviderResult) -> Result<()> {
        let w = self.context().wid();
        let now = now_ms();
        if p.channel == Channel::Apns
            && let Some(batch_str) = p.event.strip_prefix("withdraw:")
        {
            let batch_id = Uuid::parse_str(batch_str).map_err(|_| CoreError::Invalid)?;
            match result {
                // Unknown MUST be treated as sent so we never double-send or spin.
                ProviderResult::Accepted | ProviderResult::Unknown => {
                    sqlx::query(
                        "DELETE FROM app.push_withdraw_queue
                         WHERE wid=$1 AND token_hash=$2 AND batch_id=$3",
                    )
                    .bind(w)
                    .bind(&p.digest)
                    .bind(batch_id)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query(
                        "UPDATE app.apns_devices
                         SET withdraw_last_sent_at=GREATEST(withdraw_last_sent_at, $4)
                         WHERE wid=$1 AND binding=$2 AND token_hash=$3",
                    )
                    .bind(w)
                    .bind(p.version)
                    .bind(&p.digest)
                    .bind(now)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query(
                        "UPDATE app.push_withdraw_queue
                         SET due_at=GREATEST(due_at, $3)
                         WHERE wid=$1 AND token_hash=$2 AND batch_id IS NULL",
                    )
                    .bind(w)
                    .bind(&p.digest)
                    .bind(now + WITHDRAW_MIN_INTERVAL_MS)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    return Ok(());
                }
                ProviderResult::NotExecuted => {
                    sqlx::query(
                        "UPDATE app.push_withdraw_queue SET batch_id=NULL
                         WHERE wid=$1 AND token_hash=$2 AND batch_id=$3",
                    )
                    .bind(w)
                    .bind(&p.digest)
                    .bind(batch_id)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    return Ok(());
                }
                ProviderResult::Gone => {
                    return self.remove_transferred(p).await;
                }
                ProviderResult::Rejected(code) => {
                    sqlx::query(
                        "DELETE FROM app.push_withdraw_queue
                         WHERE wid=$1 AND token_hash=$2 AND batch_id=$3",
                    )
                    .bind(w)
                    .bind(&p.digest)
                    .bind(batch_id)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    let retry = now + if code >= 500 { 900000 } else { 60000 };
                    sqlx::query(
                        "UPDATE app.apns_devices
                         SET withdraw_last_sent_at=GREATEST(withdraw_last_sent_at, $4),
                             retry_after=GREATEST(retry_after, $5)
                         WHERE wid=$1 AND binding=$2 AND token_hash=$3",
                    )
                    .bind(w)
                    .bind(p.version)
                    .bind(&p.digest)
                    .bind(now)
                    .bind(retry)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    return Ok(());
                }
            }
        }

        let status = match result {
            ProviderResult::Accepted => Some(200),
            ProviderResult::Gone => Some(410),
            ProviderResult::Rejected(code) => Some(code),
            ProviderResult::NotExecuted => return Ok(()),
            ProviderResult::Unknown => None,
        };
        if p.channel == Channel::Activity
            && matches!(result, ProviderResult::Accepted | ProviderResult::Unknown)
            && p.event.starts_with("live:end:")
        {
            sqlx::query("UPDATE app.apns_devices SET activity_token=NULL,activity_hash=NULL,activity_token_at=0 WHERE wid=$1 AND binding=$2 AND activity_hash=$3 AND activity_seq=$4")
 .bind(w).bind(p.version).bind(&p.digest).bind(live_seq(&p.event)?).execute(self.connection()).await.map_err(db_error)?;
            return Ok(());
        }
        if status == Some(410) {
            return self.remove_transferred(p).await;
        }
        match p.channel {
            Channel::Apns => {
                if matches!(result, ProviderResult::Accepted | ProviderResult::Unknown) {
                    self.record_push_delivery(p, now).await?;
                }
                if let Some(status) = status {
                    let err = (status != 200).then(|| format!("HTTP {status}"));
                    let retry = if status == 200 {
                        0
                    } else {
                        now + if status >= 500 { 900000 } else { 60000 }
                    };
                    sqlx::query("UPDATE app.apns_devices SET last_error=$4,retry_after=$5 WHERE wid=$1 AND binding=$2 AND token_hash=$3 AND (last_error IS DISTINCT FROM $4 OR retry_after<>$5)")
 .bind(w).bind(p.version).bind(&p.digest).bind(err).bind(retry).execute(self.connection()).await.map_err(db_error)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn record_push_delivery(&mut self, p: &PushRef, at: i64) -> Result<()> {
        let w = self.context().wid();
        let target: Option<(&'static str, String)> =
            if let Some(id) = p.event.strip_prefix("approval:") {
                (!id.is_empty()).then(|| ("request", id.to_owned()))
            } else if let Some(id) = p.event.strip_prefix("card:") {
                (!id.is_empty()).then(|| ("request", id.to_owned()))
            } else if let Some(msg_id) = p.event.strip_prefix("reply:") {
                let bot_id: Option<String> = sqlx::query_scalar(
                    "SELECT bot_id FROM app.message WHERE wid=$1 AND id=$2 LIMIT 1",
                )
                .bind(w)
                .bind(msg_id)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?;
                bot_id.filter(|s| !s.is_empty()).map(|b| ("bot", b))
            } else {
                let parts: Vec<&str> = p.event.split(':').collect();
                if parts.len() >= 5
                    && !parts[0].is_empty()
                    && !parts[1].is_empty()
                    && !parts[2].is_empty()
                {
                    Some(("session", format!("{}:{}:{}", parts[0], parts[1], parts[2])))
                } else {
                    None
                }
            };
        let Some((kind, target_id)) = target else {
            return Ok(());
        };
        sqlx::query(
            "INSERT INTO app.push_deliveries(wid,token_hash,kind,target_id,delivered_at,expires_at)
             SELECT $1, d.token_hash, $3, $4, $5, $6
             FROM app.apns_devices d
             WHERE d.wid=$1 AND d.binding=$2 AND d.token_hash=$7
             ON CONFLICT (wid,token_hash,kind,target_id) DO UPDATE
             SET delivered_at=GREATEST(app.push_deliveries.delivered_at, excluded.delivered_at),
                 expires_at=GREATEST(app.push_deliveries.expires_at, excluded.expires_at)",
        )
        .bind(w)
        .bind(p.version)
        .bind(kind)
        .bind(target_id)
        .bind(at)
        .bind(at + PUSH_DELIVERY_RETENTION_MS)
        .bind(&p.digest)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub async fn queue_withdraw(&mut self, kind: &str, target_id: &str, at: i64) -> Result<()> {
        if target_id.is_empty() || !matches!(kind, "request" | "session" | "bot") {
            return Ok(());
        }
        let w = self.context().wid();
        let targets: Vec<(String, i64, Option<i64>)> = sqlx::query_as(
            "WITH matched AS (
               DELETE FROM app.push_deliveries
               WHERE wid=$1 AND kind=$2 AND target_id=$3 AND expires_at>$4
               RETURNING token_hash
             )
             SELECT d.token_hash, d.withdraw_last_sent_at,
                    (SELECT min(q.due_at) FROM app.push_withdraw_queue q
                     WHERE q.wid=d.wid AND q.token_hash=d.token_hash AND q.batch_id IS NULL)
             FROM matched m
             JOIN app.apns_devices d ON (d.wid, d.token_hash) = ($1, m.token_hash)
             WHERE 'withdraw' = ANY(d.features)",
        )
        .bind(w)
        .bind(kind)
        .bind(target_id)
        .bind(at)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if targets.is_empty() {
            return Ok(());
        }
        for (token_hash, last_sent, existing_due) in targets {
            let floor = last_sent.saturating_add(WITHDRAW_MIN_INTERVAL_MS);
            let due_at = existing_due
                .unwrap_or_else(|| at.saturating_add(WITHDRAW_COALESCE_MS))
                .max(floor);
            sqlx::query(
                "INSERT INTO app.push_withdraw_queue(wid,token_hash,kind,target_id,queued_at,due_at,batch_id)
                 VALUES($1,$2,$3,$4,$5,$6,NULL)
                 ON CONFLICT (wid,token_hash,kind,target_id) DO UPDATE
                 SET queued_at=excluded.queued_at,
                     due_at=LEAST(app.push_withdraw_queue.due_at, excluded.due_at),
                     batch_id=NULL",
            )
            .bind(w)
            .bind(&token_hash)
            .bind(kind)
            .bind(target_id)
            .bind(at)
            .bind(due_at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        self.notify_on_commit("push.send");
        Ok(())
    }

    pub async fn queue_withdraw_all_sessions(&mut self, at: i64) -> Result<()> {
        let w = self.context().wid();
        let keys: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT target_id FROM app.push_deliveries
             WHERE wid=$1 AND kind='session' AND expires_at>$2",
        )
        .bind(w)
        .bind(at)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for key in keys {
            self.queue_withdraw("session", &key, at).await?;
        }
        Ok(())
    }

    pub async fn schedule_due_withdraws(&mut self, topic: &str, at: i64) -> Result<()> {
        let w = self.context().wid();
        let devices: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT DISTINCT d.token_hash, d.binding
             FROM app.push_withdraw_queue q
             JOIN app.apns_devices d ON (d.wid, d.token_hash) = (q.wid, q.token_hash)
             WHERE q.wid=$1 AND q.batch_id IS NULL AND q.due_at<=$2
               AND d.bundle_id=$3 AND d.retry_after<=$2
               AND 'withdraw' = ANY(d.features)
               AND d.withdraw_last_sent_at + $4 <= $2
               AND NOT EXISTS (
                 SELECT 1 FROM app.push_withdraw_queue inflight
                 WHERE inflight.wid=q.wid AND inflight.token_hash=q.token_hash
                   AND inflight.batch_id IS NOT NULL
               )
             ORDER BY d.token_hash
             LIMIT 64",
        )
        .bind(w)
        .bind(at)
        .bind(topic)
        .bind(WITHDRAW_MIN_INTERVAL_MS)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (token_hash, binding) in devices {
            let items: Vec<(String, String)> = sqlx::query_as(
                "SELECT kind, target_id
                 FROM app.push_withdraw_queue
                 WHERE wid=$1 AND token_hash=$2 AND batch_id IS NULL
                 ORDER BY queued_at ASC, kind ASC, target_id ASC
                 LIMIT 40",
            )
            .bind(w)
            .bind(&token_hash)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            let (selected, _) = fit_withdraw_batch(&items);
            if selected.is_empty() {
                continue;
            }
            let batch_id = Uuid::new_v4();
            let mut kinds = Vec::with_capacity(selected.len());
            let mut ids = Vec::with_capacity(selected.len());
            for idx in selected {
                kinds.push(items[idx].0.clone());
                ids.push(items[idx].1.clone());
            }
            sqlx::query(
                "UPDATE app.push_withdraw_queue q
                 SET batch_id=$3
                 FROM unnest($4::text[], $5::text[]) AS s(kind, target_id)
                 WHERE q.wid=$1 AND q.token_hash=$2 AND q.batch_id IS NULL
                   AND q.kind=s.kind AND q.target_id=s.target_id",
            )
            .bind(w)
            .bind(&token_hash)
            .bind(batch_id)
            .bind(&kinds)
            .bind(&ids)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            let send_due = at.min(now_ms());
            self.queue_notification(
                PushRef {
                    channel: Channel::Apns,
                    version: binding,
                    digest: token_hash,
                    event: format!("withdraw:{batch_id}"),
                    expires_ms: at.max(now_ms()) + 300_000,
                },
                send_due,
            )
            .await?;
        }
        Ok(())
    }
    pub async fn remove_transferred(&mut self, p: &PushRef) -> Result<()> {
        let w = self.context().wid();
        let sql = match p.channel {
            Channel::Activity => {
                "UPDATE app.apns_devices SET activity_token=NULL,activity_hash=NULL WHERE wid=$1 AND binding=$2 AND activity_hash=$3"
            }
            Channel::Apns => {
                "DELETE FROM app.apns_devices WHERE wid=$1 AND binding=$2 AND token_hash=$3"
            }
            _ => return Ok(()),
        };
        sqlx::query(sql)
            .bind(w)
            .bind(p.version)
            .bind(&p.digest)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub fn notify_push_activity(&mut self) {
        if self.apns_topic().is_some() {
            self.notify_on_commit("push.send");
        }
    }
    pub async fn queue_apple_if_enabled(
        &mut self,
        event: &str,
        audience: Audience<'_>,
        at: i64,
    ) -> Result<()> {
        let Some(topic) = self.apns_topic().map(str::to_owned) else {
            return Ok(());
        };
        self.queue_apple(&topic, event, audience, at).await
    }
    pub async fn queue_apple(
        &mut self,
        topic: &str,
        event: &str,
        audience: Audience<'_>,
        at: i64,
    ) -> Result<()> {
        let wid = self.context().wid();
        let (kind, bot) = match audience {
            Audience::Activity => ("activity", ""),
            Audience::Cli => ("cli", ""),
            Audience::Reply(b) => ("reply", b),
            Audience::Approval => ("approval", ""),
        };
        let live = kind == "activity";
        let mut after = String::new();
        loop {
            let rows=sqlx::query("SELECT token_hash,binding,CASE WHEN $3='activity' THEN activity_hash ELSE token_hash END AS digest
 FROM app.apns_devices WHERE wid=$1 AND bundle_id=$2 AND CASE WHEN $3='activity' THEN activity_token IS NOT NULL AND activity_hash IS NOT NULL AND (activity_bot_enabled OR activity_cli_enabled)
 ELSE retry_after<=$4 AND alerts_enabled AND CASE $3 WHEN 'cli' THEN cli_enabled WHEN 'reply' THEN
 CASE WHEN reply_all_bots THEN NOT ($5=ANY(muted_bot_ids)) ELSE $5=ANY(reply_bot_ids) END ELSE true END END AND token_hash>$6 ORDER BY token_hash LIMIT 128")
 .bind(wid).bind(topic).bind(kind).bind(at).bind(bot).bind(&after).fetch_all(self.connection()).await.map_err(db_error)?;
            let more = rows.len() == 128;
            for row in rows {
                after = row.try_get("token_hash").map_err(db_error)?;
                self.queue_notification(
                    PushRef {
                        channel: if live {
                            Channel::Activity
                        } else {
                            Channel::Apns
                        },
                        version: row.try_get("binding").map_err(db_error)?,
                        digest: row.try_get("digest").map_err(db_error)?,
                        event: event.into(),
                        expires_ms: at + if live { 120000 } else { 3600000 },
                    },
                    at,
                )
                .await?;
            }
            if !more {
                break;
            }
        }
        Ok(())
    }
    /// Store only the versioned event reference, never a rendered body or raw address.
    pub async fn queue_notification(&mut self, p: PushRef, at: i64) -> Result<EffectKey> {
        let dest = format!("{}:{}:{}", p.channel as u8, p.version, p.digest);
        let key = EffectKey::new("push", &hash(&p.event), &dest, 0)?;
        let key = self
            .enqueue(Effect {
                wid: self.context().wid(),
                kind: "push".into(),
                key,
                payload_ref: serde_json::to_string(&p).map_err(|_| CoreError::Invalid)?,
                due_ms: at,
            })
            .await?;
        self.notify_on_commit("push.send");
        Ok(key)
    }
}

fn live_seq(event: &str) -> Result<i64> {
    event
        .rsplit_once(':')
        .and_then(|(_, n)| n.parse().ok())
        .ok_or(CoreError::Invalid)
}
pub struct ActivityDevice {
    pub version: Uuid,
    pub digest: String,
    pub session: String,
    pub bots: bool,
    pub cli: bool,
    pub theme: String,
}
impl<M: Send> PgTx<M> {
    pub async fn activity_devices(&mut self, topic: &str) -> Result<Vec<ActivityDevice>> {
        let w = self.context().wid();
        let mut after = String::new();
        let mut devices = Vec::new();
        loop {
            let rows=sqlx::query_as::<_,(String,Uuid,String,String,bool,bool,String)>("SELECT token_hash,binding,activity_hash,session_id,activity_bot_enabled,activity_cli_enabled,appearance FROM app.apns_devices
              WHERE wid=$1 AND bundle_id=$2 AND activity_hash IS NOT NULL AND activity_token IS NOT NULL AND (activity_bot_enabled OR activity_cli_enabled)
              AND token_hash>$3 ORDER BY token_hash LIMIT 128")
              .bind(w).bind(topic).bind(&after).fetch_all(self.connection()).await.map_err(db_error)?;
            let more = rows.len() == 128;
            for (cursor, version, digest, session, bots, cli, theme) in rows {
                after = cursor;
                devices.push(ActivityDevice {
                    version,
                    digest,
                    session,
                    bots,
                    cli,
                    theme,
                });
            }
            if !more {
                break;
            }
        }
        Ok(devices)
    }
}
impl PgWrite {
    /// Call in the publication/CLI transition transaction with the device's masked
    /// activity state. A later sequence supersedes both pending updates and ends.
    pub async fn schedule_activity(
        &mut self,
        device: &ActivityDevice,
        state: &serde_json::Value,
        at: i64,
    ) -> Result<()> {
        let w = self.context().wid();
        let ordered =
            serde_json::from_str::<JsValue>(&state.to_string()).map_err(|_| CoreError::Invalid)?;
        let fingerprint = hash(&json_stringify(&ordered).ok_or(CoreError::Invalid)?);
        let seq:Option<i64>=sqlx::query_scalar("UPDATE app.apns_devices SET activity_fingerprint=$4,activity_seq=activity_seq+1
 WHERE wid=$1 AND binding=$2 AND activity_hash=$3 AND activity_fingerprint<>$4 RETURNING activity_seq")
 .bind(w).bind(device.version).bind(&device.digest).bind(&fingerprint).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(seq) = seq else { return Ok(()) };
        let count = |field: &str| state[field].as_u64().ok_or(CoreError::Invalid);
        let end = count("waiting")? == 0 && count("working")? == 0;
        let delay = if count("unread")? > 0 { 180000 } else { 60000 };
        for (action, due) in [("update", at + 1500), ("end", at + 1500 + delay)] {
            if action == "end" && !end {
                continue;
            }
            self.queue_notification(
                PushRef {
                    channel: Channel::Activity,
                    version: device.version,
                    digest: device.digest.clone(),
                    event: format!("live:{action}:{seq}"),
                    expires_ms: due + 120000,
                },
                due,
            )
            .await?;
        }
        Ok(())
    }
}

impl PgWrite {
    /// APNs has no delivery-status lookup. Retire the event only after its
    /// Core-defined delivery window ends. Never label it sent or retriable.
    pub async fn retire_expired_pushes(&mut self, at: i64) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("SELECT control.reconcile_effect(effect_key,attempt_id,'push-expired','delivery-window-ended','cancelled',NULL)
          FROM (SELECT effect_key,attempt_id FROM app.outbox WHERE wid=$1 AND kind='push' AND state='unknown'
            AND CASE WHEN payload_ref IS JSON OBJECT THEN CASE WHEN payload_ref::jsonb->>'expires_ms' ~ '^-?[0-9]{1,19}$'
              THEN (payload_ref::jsonb->>'expires_ms')::numeric<=$2::bigint ELSE false END ELSE false END
            ORDER BY due_at,effect_key LIMIT 32 FOR UPDATE SKIP LOCKED) expired")
          .bind(w).bind(at).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("DELETE FROM app.push_deliveries WHERE wid=$1 AND expires_at<=$2")
            .bind(w)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn end_preflight(&mut self, a: &crate::postgres::Attempt, retry: bool) -> Result<()> {
        let w = self.context().wid();
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Invalid)?;
        // Age is derived from the Core-issued delivery window. Traffic that
        // cannot yet be authorized backs off without counting a send.
        let delay = serde_json::from_str::<PushRef>(&a.payload_ref).map_or(5000, |p| {
            let lifetime = if p.channel == Channel::Activity {
                120000
            } else {
                3600000
            };
            now_ms()
                .saturating_sub(p.expires_ms.saturating_sub(lifetime))
                .saturating_add(5000)
                .clamp(5000, 60000)
        });
        let count=sqlx::query("UPDATE app.outbox SET state=CASE WHEN $5 THEN 'ready' ELSE 'cancelled' END,
            claim_epoch=CASE WHEN NOT $5 THEN claim_epoch END, attempt_id=CASE WHEN NOT $5 THEN attempt_id END,
            claim_until=NULL, due_at=clock_timestamp()+$6::bigint*interval '1 millisecond'
            WHERE wid=$1 AND kind='push' AND effect_key=$2 AND attempt_id=$3 AND claim_epoch=$4 AND state='claimed'")
            .bind(w).bind(a.key.as_str()).bind(a.attempt_id).bind(epoch).bind(retry).bind(delay)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if count != 1 {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }
}
