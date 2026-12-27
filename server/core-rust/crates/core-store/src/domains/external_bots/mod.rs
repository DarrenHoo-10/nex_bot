use crate::{
    ReadTx, WriteTx,
    events::{Effect, EffectKey},
    postgres::{Attempt, Outcome, PgRead, PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    access::Principal,
    domains::{
        external_bots::{mcp::Request, net::Payload, *},
        jobs::{get, num},
        routines::{integer, trusted},
        todos::{invalid, optional, text},
        vault::VaultKey,
    },
};
use serde_json::{Value, json};
use uuid::Uuid;
mod api;
mod chat;
mod delegate;
mod desk;
mod devices;
mod fetch;
mod holds;
mod pairing;
mod registration;
pub use registration::ExternalResult;
mod wake;
pub use wake::Dispatch;
type Port = dyn Runtime<PgWrite>;
impl organizer::Writer for PgWrite {
    type Reader = PgRead;
}
pub use desk::TaskView;
pub struct Services<'a> {
    pub port: &'a Port,
    pub key: &'a VaultKey,
    pub origin: &'a str,
    pub groups: Option<&'a (dyn core_domain::domains::groups::Runtime<PgWrite> + 'static)>,
}
impl Services<'_> {
    fn group(&self) -> Result<crate::domains::groups::Services<'_>> {
        Ok(crate::domains::groups::Services {
            port: self.groups.ok_or(CoreError::MissingService)?,
            key: self.key,
        })
    }
}
fn id() -> String {
    Uuid::new_v4().to_string()
}
fn owner<M: Send>(tx: &PgTx<M>, msg: &'static str) -> Result<()> {
    match tx.context().principal() {
        Principal::User(s) if s == "local-owner" && tx.context().session().is_some() => Ok(()),
        _ => Err(error(403, msg)),
    }
}
fn actor(row: &Value) -> Result<Bot> {
    Ok(Bot {
        id: get(row, "bot_id")?.into(),
        name: get(row, "bot_name")?.into(),
        platform: get(row, "platform")?.into(),
    })
}
impl<M: Send> PgTx<M> {
    async fn external_now(&mut self) -> Result<i64> {
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}
impl PgWrite {
    async fn ext_lock(&mut self) -> Result<i64> {
        self.lock_workflow().await?;
        self.external_now().await
    }
    async fn ext_row(&mut self, bot: &str) -> Result<Option<Value>> {
        sqlx::query_scalar("SELECT to_jsonb(e)||jsonb_build_object('bot_name',to_jsonb(b)->>'name','status',b.status) FROM app.external_bots e
 JOIN app.bots b ON b.wid=e.wid AND b.id=e.bot_id WHERE e.wid=$1 AND e.bot_id=$2 AND b.owner_user_id='local-owner' FOR UPDATE OF e FOR SHARE OF b")
 .bind(self.context().wid()).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)
    }
    async fn credentials(&mut self, hash: &str, signal: bool, again: bool) -> Result<Value> {
        self.lock_workflow().await?;
        let row = self.verify_external(hash, signal, again).await?;
        let bot = get(&row, "bot_id")?;
        let now = self.external_now().await?;
        if !again
            && signal
            && row["signal_last_seen_at"]
                .as_i64()
                .is_none_or(|t| now - t >= 45000)
        {
            sqlx::query("UPDATE app.external_bots SET signal_last_seen_at=$3,last_seen_at=greatest(last_seen_at,$3) WHERE wid=$1 AND bot_id=$2").bind(self.context().wid()).bind(bot).bind(now).execute(self.connection()).await.map_err(db_error)?;
        } else if !again
            && !signal
            && now - row["last_seen_at"].as_i64().unwrap_or_default() >= 60000
        {
            sqlx::query("UPDATE app.external_bots SET last_seen_at=$3 WHERE wid=$1 AND bot_id=$2")
                .bind(self.context().wid())
                .bind(bot)
                .bind(now)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        Ok(row)
    }
}
impl<M: Send> PgTx<M> {
    async fn external_snapshot(&mut self, bot: &str) -> Result<Option<Value>> {
        sqlx::query_scalar("SELECT to_jsonb(e)||jsonb_build_object('bot_name',b.name,'status',b.status)
            FROM app.external_bots e JOIN app.bots b ON (b.wid,b.id)=(e.wid,e.bot_id) WHERE e.wid=$1 AND e.bot_id=$2 AND b.owner_user_id='local-owner'")
            .bind(self.context().wid()).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)
    }
    async fn verify_external(&mut self, hash: &str, signal: bool, again: bool) -> Result<Value> {
        let bot = match self.context().principal() {
            Principal::ExternalBot(b) => b.clone(),
            _ => return Err(CoreError::Forbidden),
        };
        let bad = || {
            error(
                401,
                match (signal, again) {
                    (true, true) => "信号密钥已失效",
                    (true, false) => INVALID_SIGNAL,
                    (false, true) => "外部 Bot 令牌已失效",
                    _ => INVALID_TOKEN,
                },
            )
        };
        let row = self.external_snapshot(&bot).await?.ok_or_else(bad)?;
        if row[if signal {
            "signal_key_hash"
        } else {
            "token_hash"
        }] != hash
        {
            return Err(bad());
        }
        if row["status"] != "active" {
            return Err(error(
                401,
                if signal {
                    "信号密钥已失效"
                } else {
                    "外部 Bot 令牌已失效"
                },
            ));
        }
        Ok(row)
    }
    pub async fn external_list(&mut self) -> Result<Vec<Value>> {
        trusted(self.context())?;
        sqlx::query_scalar("SELECT jsonb_build_object('botId',e.bot_id,'platform',e.platform,'linkedDeviceId',e.linked_device_id,'wakeStatus',e.wake_status,
 'wakeError',nullif(e.wake_error,''),'lastWakeAt',e.last_wake_at,'checkinEveryMinutes',e.checkin_every_minutes,'lastSeenAt',e.last_seen_at,'signalLastSeenAt',e.signal_last_seen_at)
 FROM app.external_bots e JOIN app.bots b ON b.wid=e.wid AND b.id=e.bot_id WHERE e.wid=$1 AND b.status<>'deleted' ORDER BY e.created_at,e.bot_id")
 .bind(self.context().wid()).fetch_all(self.connection()).await.map_err(db_error)
    }

    pub async fn external_reachable(&mut self, bot: &str) -> Result<bool> {
        trusted(self.context())?;
        let row:Option<(Value,i64)> = sqlx::query_as("SELECT jsonb_build_object(
            'status',b.status,'wake_url',e.wake_url,'wake_status',e.wake_status,
            'wake_failures',e.wake_failures,'last_wake_at',e.last_wake_at,
            'signal_key_hash',e.signal_key_hash IS NOT NULL,'checkin_every_minutes',e.checkin_every_minutes,
            'last_seen_at',e.last_seen_at,'signal_last_seen_at',e.signal_last_seen_at),
            floor(extract(epoch FROM clock_timestamp())*1000)::bigint
            FROM app.external_bots e JOIN app.bots b ON (b.wid,b.id)=(e.wid,e.bot_id)
            WHERE e.wid=$1 AND e.bot_id=$2 AND b.owner_user_id='local-owner'")
            .bind(self.context().wid()).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((r, now)) = row else {
            return Ok(false);
        };
        Ok(r["status"] == "active"
            && ((r["wake_url"].is_string() && r["wake_status"] == "active" && wake::due(&r, now))
                || ((r["signal_key_hash"] == true || !r["checkin_every_minutes"].is_null())
                    && now
                        - r["last_seen_at"]
                            .as_i64()
                            .unwrap_or_default()
                            .max(r["signal_last_seen_at"].as_i64().unwrap_or_default())
                        < 600000)))
    }
}

impl PgWrite {
    /// Quiesce admissions and drain before this snapshot, then fence the issuing boot.
    pub async fn external_cutover(&mut self) -> Result<ReturnLedger> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        self.lock_workflow().await?;
        let wid = self.context().wid();
        let now = self.external_now().await?;
        // Retain the outbox evidence. A hold ceases to have any authority
        // after 660s, even if its original sender died before saving a reply.
        let mut uncertain:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.outbox o
            LEFT JOIN app.external_wakes w ON w.wid=o.wid AND w.id=o.payload_ref
            WHERE o.wid=$1 AND o.kind IN ('external.wake','groups.external') AND o.state NOT IN ('sent','failed')
            AND NOT (o.kind='external.wake' AND o.state='unknown' AND (coalesce(w.kind='hold' AND (w.created_at<=$2 OR w.result->>'acknowledged'='true'),false)
                OR (w.id IS NOT NULL AND NOT EXISTS(SELECT FROM app.external_bots b WHERE b.wid=w.wid AND b.bot_id=w.bot_id)))))")
            .bind(wid).bind(now-660000).fetch_one(self.connection()).await.map_err(db_error)?;
        let mut devices = vec![];
        let holds: Vec<(String, Value)> =
            sqlx::query_as("SELECT device_id,state FROM app.external_holds WHERE wid=$1")
                .bind(wid)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
        for (device, mut state) in holds {
            holds::expire(&mut state, now);
            uncertain |= state["unknown"] == true
                || state["release"] == true
                || state["pending"].is_object();
            if state["current"].is_object() {
                devices.push(device);
            }
        }
        let bots=sqlx::query_scalar("SELECT to_jsonb(e)-'wid' FROM app.external_bots e JOIN app.bots b ON (b.wid,b.id)=(e.wid,e.bot_id) WHERE e.wid=$1 AND b.status='active'").bind(wid).fetch_all(self.connection()).await.map_err(db_error)?;
        let codes = sqlx::query_scalar(
            "SELECT to_jsonb(c)-'wid' FROM app.external_bot_pairing_codes c WHERE wid=$1",
        )
        .bind(wid)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let cursors = sqlx::query_scalar(
            "SELECT to_jsonb(c)-'wid' FROM app.external_bot_group_cursors c WHERE wid=$1",
        )
        .bind(wid)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let calls=sqlx::query_scalar("SELECT to_jsonb(c)-'wid'-'wait_until' FROM app.external_bot_delegations c WHERE wid=$1").bind(wid).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(ReturnLedger {
            wid,
            cut_epoch: self.context().cut_epoch(),
            uncertain,
            bots,
            codes,
            cursors,
            calls,
            devices,
        })
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
