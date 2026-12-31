use super::results::{PriorBindings, REVOKED, session_key};
use crate::{
    ReadTx, WriteTx,
    events::{Effect, EffectKey},
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::sync_push::{Client, Registration, now_ms},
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
        let ms=sqlx::query_scalar::<_,i64>("SELECT coalesce(ceil(extract(epoch FROM (min(due_at)-clock_timestamp()))*1000)::bigint,15000) FROM app.outbox WHERE wid=$1 AND state='ready' AND kind='push'").bind(w).fetch_one(self.connection()).await.map_err(db_error)?;
        Ok(ms.clamp(1, 15000) as u64)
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
        let seq = if live && p.event.starts_with("live:") {
            Some(live_seq(&p.event)?)
        } else {
            None
        };
        let row = sqlx::query_as::<_, (String, bool, String)>(
            "SELECT session_id,environment='sandbox',
 CASE WHEN $4 THEN activity_token ELSE token_ciphertext END FROM app.apns_devices
 WHERE wid=$1 AND binding=$2 AND (CASE WHEN $4 THEN activity_hash=$3 AND activity_token IS NOT NULL AND ($6::bigint IS NULL OR activity_seq=$6)
 ELSE token_hash=$3 AND retry_after<=$5 AND alerts_enabled END)",
        )
        .bind(wid)
        .bind(p.version)
        .bind(&p.digest)
        .bind(live)
        .bind(now_ms()).bind(seq)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.map(|(session, sandbox, ciphertext)| Address {
            session,
            sandbox,
            ciphertext,
        }))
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
    pub async fn push_result(&mut self, p: &PushRef, status: u16) -> Result<()> {
        let w = self.context().wid();
        if p.channel == Channel::Activity && status == 200 && p.event.starts_with("live:end:") {
            sqlx::query("UPDATE app.apns_devices SET activity_token=NULL,activity_hash=NULL WHERE wid=$1 AND binding=$2 AND activity_hash=$3 AND activity_seq=$4")
 .bind(w).bind(p.version).bind(&p.digest).bind(live_seq(&p.event)?).execute(self.connection()).await.map_err(db_error)?;
            return Ok(());
        }
        if status == 410 {
            return self.remove_transferred(p).await;
        }
        match p.channel {
            Channel::Apns => {
                let err = (status != 200).then(|| format!("HTTP {status}"));
                let retry = if status == 200 {
                    0
                } else {
                    now_ms() + if status >= 500 { 900000 } else { 60000 }
                };
                sqlx::query("UPDATE app.apns_devices SET last_error=$4,retry_after=$5 WHERE wid=$1 AND binding=$2 AND token_hash=$3 AND (last_error IS DISTINCT FROM $4 OR retry_after<>$5)")
 .bind(w).bind(p.version).bind(&p.digest).bind(err).bind(retry).execute(self.connection()).await.map_err(db_error)?;
                Ok(())
            }
            _ => Ok(()),
        }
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
