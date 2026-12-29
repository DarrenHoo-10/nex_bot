//! G scope only. Serialize short binding and inbox mutations on the app row.
//! Neither identity verification nor delivery holds that lock over I/O.
use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::{identity::now, shared_feishu::*},
    legacy_digest::hash,
};
use core_wire::{domains::shared_feishu::*, internal::RouteTarget};
use serde_json::{Value, json};
use uuid::Uuid;
mod inbox;
mod registration;
mod sends;
pub use registration::*;
pub use sends::Reservation;
#[cfg(all(test, feature = "test-support"))]
mod tests;

pub const ROUTER: &str = "feishu.router";
pub const CARDS: &str = "feishu.cards";
pub const LEGACY: &str = "feishu.legacy";
#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    pub issuer: String,
    pub subject: String,
    pub wid: Uuid,
    pub version: i64,
}
pub fn bad(message: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 400,
        message: message.into(),
        code: None,
    }
}
impl<M: Send> PgTx<M> {
    pub async fn feishu_account(&mut self, target: Uuid) -> Result<Account> {
        let rows=sqlx::query_as::<_,(String,String,i64)>("SELECT i.issuer,i.subject,i.version FROM control.identity i WHERE wid=$1 AND target_wid=$2 AND revoked_at IS NULL AND NOT EXISTS(SELECT FROM control.feishu_cleanup q WHERE q.wid=i.wid AND q.issuer=i.issuer AND q.subject=i.subject) AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE d.wid=i.wid AND d.issuer=i.issuer AND d.subject=i.subject) LIMIT 2")
 .bind(self.context().wid()).bind(target).fetch_all(self.connection()).await.map_err(db_error)?;
        if rows.len() != 1 {
            return Err(CoreError::Unauthorized);
        }
        let (issuer, subject, version) = rows.into_iter().next().ok_or(CoreError::Unauthorized)?;
        Ok(Account {
            issuer,
            subject,
            wid: target,
            version,
        })
    }
    pub async fn feishu_apps(&mut self, a: &Account, managed: bool) -> Result<Value> {
        let rows=sqlx::query_scalar::<_,Value>("SELECT jsonb_strip_nulls(jsonb_build_object('appId',f.app_id,'brand',f.brand,'status',f.connection,'canManageChannel',$4::boolean,'bound',b.open_id IS NOT NULL,'tenantKey',b.tenant_key,
 'handoff',CASE WHEN $4 THEN (SELECT jsonb_build_object('authenticatedAt',authenticated_at,'disconnectedAt',disconnected_at,'closedAt',closed_at,
 'unprocessed',unprocessed_count,'skipCounts',skip_counts,'missingBindingVersion',missing_version_count,'pending',pending_count,'sending',sending_count,'unknown',unknown_count)
 FROM control.feishu_handoffs WHERE wid=f.wid AND app_id=f.app_id ORDER BY authenticated_at DESC LIMIT 1) END,
 'legacySkipCounts',CASE WHEN $4 THEN (SELECT coalesce(jsonb_object_agg(skip_reason,n),'{}') FROM (SELECT skip_reason,count(*) n FROM control.feishu_router_inbox WHERE wid=f.wid AND app_id=f.app_id AND skip_reason IS NOT NULL GROUP BY skip_reason) reasons) END,
 'legacyUnprocessed',CASE WHEN $4 THEN (SELECT count(*) FROM control.feishu_router_inbox WHERE wid=f.wid AND app_id=f.app_id AND skip_reason IS NOT NULL) END))
 FROM control.shared_feishu_apps f LEFT JOIN control.feishu_account_bindings b ON b.wid=f.wid AND b.app_id=f.app_id AND b.issuer=$2 AND b.subject=$3 AND b.enabled WHERE f.wid=$1 ORDER BY f.app_id,b.tenant_key")
 .bind(self.context().wid()).bind(&a.issuer).bind(&a.subject).bind(managed).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(Value::Array(rows))
    }
    pub async fn feishu_live(&mut self, target: Uuid, s: &Scope) -> Result<()> {
        let ok=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.identity i JOIN control.shared_feishu_apps f ON f.wid=i.wid AND f.app_id=$3
 WHERE i.wid=$1 AND i.target_wid=$2 AND i.version=$8 AND i.revoked_at IS NULL AND f.connection<>'disabled'
 AND NOT EXISTS(SELECT FROM control.feishu_cleanup q WHERE q.wid=i.wid AND q.issuer=i.issuer AND q.subject=i.subject) AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE d.wid=i.wid AND d.issuer=i.issuer AND d.subject=i.subject)
 AND CASE WHEN $9 THEN EXISTS(SELECT FROM control.feishu_group_claims c WHERE c.wid=i.wid AND c.app_id=$3 AND c.tenant_key=$4 AND c.chat_id=$5 AND c.enabled AND c.version=$7 AND c.issuer=i.issuer AND c.subject=i.subject AND c.actor_open_id=$6)
 ELSE EXISTS(SELECT FROM control.feishu_account_bindings b JOIN control.feishu_private_chats p USING(wid,app_id,tenant_key,open_id,version)
 WHERE b.wid=i.wid AND b.app_id=$3 AND b.tenant_key=$4 AND p.chat_id=$5 AND b.open_id=$6 AND b.version=$7 AND b.enabled AND b.issuer=i.issuer AND b.subject=i.subject) END)")
 .bind(self.context().wid()).bind(target).bind(&s.app_id).bind(&s.tenant_key).bind(&s.chat_id).bind(&s.actor_open_id).bind(s.binding_version).bind(s.identity_version).bind(s.group).fetch_one(self.connection()).await.map_err(db_error)?;
        ok.then_some(()).ok_or(CoreError::Forbidden)
    }
}
impl PgWrite {
    async fn lock_channel(&mut self, app: &str) -> Result<(Option<String>, Option<String>)> {
        sqlx::query_as("SELECT bot_open_id,owner_open_id FROM control.shared_feishu_apps WHERE wid=$1 AND app_id=$2 AND connection<>'disabled' FOR UPDATE")
 .bind(self.context().wid()).bind(app).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(bad("channel_not_transferred"))
    }
    pub async fn feishu_change(
        &mut self,
        a: &Account,
        action: &str,
        app: &str,
        chat: &str,
    ) -> Result<Value> {
        let w = self.context().wid();
        self.lock_channel(app).await?;
        if self.feishu_account(a.wid).await? != *a {
            return Err(CoreError::Unauthorized);
        }
        if action == "bind" {
            let code = code()?;
            let expires = now() + 600_000;
            sqlx::query("INSERT INTO control.feishu_account_codes(wid,code_hash,app_id,issuer,subject,expires_at) VALUES($1,$2,$3,$4,$5,$6)")
 .bind(w).bind(hash(&code)).bind(app).bind(&a.issuer).bind(&a.subject).bind(expires).execute(self.connection()).await.map_err(db_error)?;
            return Ok(json!({"code":code,"expiresAt":expires}));
        }
        let (tenant,actor):(String,String)=sqlx::query_as("SELECT tenant_key,open_id FROM control.feishu_account_bindings WHERE wid=$1 AND app_id=$2 AND issuer=$3 AND subject=$4 AND enabled FOR UPDATE")
 .bind(w).bind(app).bind(&a.issuer).bind(&a.subject).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(bad(if action=="claim"{"binding_required"}else{"binding_not_found"}))?;
        match action {
            "unbind" => {
                sqlx::query("UPDATE control.feishu_account_bindings SET enabled=false,version=version+1 WHERE wid=$1 AND app_id=$2 AND tenant_key=$3 AND open_id=$4")
 .bind(w).bind(app).bind(&tenant).bind(&actor).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("UPDATE control.feishu_account_codes SET consumed_at=$5 WHERE wid=$1 AND app_id=$2 AND issuer=$3 AND subject=$4 AND consumed_at IS NULL")
 .bind(w).bind(app).bind(&a.issuer).bind(&a.subject).bind(now()).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("UPDATE control.feishu_router_inbox SET payload='{}',state='ignored' WHERE wid=$1 AND state='pending' AND ((target_issuer=$2 AND target_subject=$3) OR (target_issuer IS NULL AND app_id=$4 AND tenant_key=$5 AND actor_open_id=$6))")
 .bind(w).bind(&a.issuer).bind(&a.subject).bind(app).bind(tenant).bind(actor).execute(self.connection()).await.map_err(db_error)?;
            }
            "claim" => {
                let proof=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.feishu_group_members WHERE wid=$1 AND app_id=$2 AND tenant_key=$3 AND chat_id=$4 AND open_id=$5)")
 .bind(w).bind(app).bind(&tenant).bind(chat).bind(&actor).fetch_one(self.connection()).await.map_err(db_error)?;
                if !proof {
                    return Err(bad("verified_group_membership_required"));
                }
                let version:i64=sqlx::query_scalar("INSERT INTO control.feishu_group_claims AS c(wid,app_id,tenant_key,chat_id,issuer,subject,actor_open_id) VALUES($1,$2,$3,$4,$5,$6,$7)
 ON CONFLICT(wid,app_id,tenant_key,chat_id) DO UPDATE SET enabled=true,actor_open_id=excluded.actor_open_id,
 version=c.version+CASE WHEN c.enabled AND c.actor_open_id=excluded.actor_open_id THEN 0 ELSE 1 END
 WHERE c.issuer=excluded.issuer AND c.subject=excluded.subject RETURNING version")
 .bind(w).bind(app).bind(&tenant).bind(chat).bind(&a.issuer).bind(&a.subject).bind(&actor).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(bad("group_already_claimed"))?;
                sqlx::query("INSERT INTO control.feishu_router_inbox(wid,app_id,tenant_key,chat_id,message_id,kind,payload,state,target_issuer,target_subject,target_wid,identity_version,binding_version,actor_open_id)
 VALUES($1,$2,$3,$4,$5,'claim','{}','pending',$6,$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING")
 .bind(w).bind(app).bind(&tenant).bind(chat).bind(format!("claim:{}:{version}",a.wid)).bind(&a.issuer).bind(&a.subject).bind(a.wid).bind(a.version).bind(version).bind(actor).execute(self.connection()).await.map_err(db_error)?;
                self.wake_feishu();
                return Ok(json!({"ok":true,"version":version}));
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(json!({"ok":true}))
    }
    fn wake_feishu(&mut self) {
        self.notify_on_commit(ROUTER);
        self.notify_on_commit(LEGACY);
        self.notify_on_commit(CARDS)
    }
    pub async fn purge_feishu(&mut self, issuer: &str, subject: &str) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("INSERT INTO control.feishu_cleanup VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(w)
            .bind(issuer)
            .bind(subject)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.notify_on_commit(ROUTER);
        Ok(())
    }
    // One batch per transaction. Keep the fence until the dependent rows
    // are gone, deleting the membership proofs before their owner rows.
    pub async fn clean_feishu_account(&mut self) -> Result<bool> {
        let w = self.context().wid();
        let Some((issuer,subject))=sqlx::query_as::<_,(String,String)>("SELECT issuer,subject FROM control.feishu_cleanup WHERE wid=$1 ORDER BY issuer,subject LIMIT 1 FOR UPDATE SKIP LOCKED")
            .bind(w).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(false)};
        let issuer = issuer.as_str();
        let subject = subject.as_str();
        for sql in [
            "DELETE FROM control.feishu_group_members m WHERE ctid IN (SELECT ctid FROM control.feishu_group_members m WHERE (wid,app_id,tenant_key,open_id) IN (SELECT wid,app_id,tenant_key,open_id FROM control.feishu_account_bindings WHERE wid=$1 AND issuer=$2 AND subject=$3 UNION SELECT wid,app_id,tenant_key,actor_open_id FROM control.feishu_group_claims WHERE wid=$1 AND issuer=$2 AND subject=$3) AND NOT EXISTS (SELECT FROM control.feishu_account_bindings b WHERE b.wid=m.wid AND b.app_id=m.app_id AND b.tenant_key=m.tenant_key AND b.open_id=m.open_id AND b.enabled AND (b.issuer,b.subject)<>($2,$3)) LIMIT 128 FOR UPDATE)",
            "DELETE FROM control.feishu_private_chats WHERE ctid IN (SELECT ctid FROM control.feishu_private_chats WHERE (wid,app_id,tenant_key,open_id) IN (SELECT wid,app_id,tenant_key,open_id FROM control.feishu_account_bindings WHERE wid=$1 AND issuer=$2 AND subject=$3) LIMIT 128 FOR UPDATE)",
            "UPDATE control.feishu_router_inbox SET state=CASE WHEN state='pending' THEN 'ignored' ELSE state END,payload='{}',target_wid=NULL,target_issuer=NULL,target_subject=NULL,card_response=NULL,actor_open_id=NULL,binding_version=NULL WHERE ctid IN (SELECT ctid FROM control.feishu_router_inbox WHERE wid=$1 AND target_issuer=$2 AND target_subject=$3 LIMIT 128 FOR UPDATE)",
            "DELETE FROM control.feishu_account_codes WHERE ctid IN (SELECT ctid FROM control.feishu_account_codes WHERE wid=$1 AND issuer=$2 AND subject=$3 LIMIT 128 FOR UPDATE)",
            "DELETE FROM control.feishu_group_claims WHERE ctid IN (SELECT ctid FROM control.feishu_group_claims WHERE wid=$1 AND issuer=$2 AND subject=$3 LIMIT 128 FOR UPDATE)",
            "DELETE FROM control.feishu_account_bindings WHERE ctid IN (SELECT ctid FROM control.feishu_account_bindings WHERE wid=$1 AND issuer=$2 AND subject=$3 LIMIT 128 FOR UPDATE)",
        ] {
            let n = sqlx::query(sql)
                .bind(w)
                .bind(issuer)
                .bind(subject)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected();
            if n == 128 {
                return Ok(true);
            }
        }
        sqlx::query("DELETE FROM control.feishu_cleanup WHERE wid=$1 AND issuer=$2 AND subject=$3")
            .bind(w)
            .bind(issuer)
            .bind(subject)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(true)
    }
}
impl<M: Send> PgTx<M> {
    pub async fn channel_credentials(
        &mut self,
        app: &str,
        cipher: &core_domain::legacy_crypto::WorkspaceCipher,
    ) -> Result<transport::Credentials> {
        let (brand,secret):(String,String)=sqlx::query_as("SELECT brand,app_secret FROM control.shared_feishu_apps WHERE wid=$1 AND app_id=$2 AND connection<>'disabled'")
 .bind(self.context().wid()).bind(app).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)?;
        Ok(transport::Credentials {
            app: app.into(),
            brand,
            secret: cipher.decrypt(&secret)?,
        })
    }
    pub async fn feishu_due(&mut self, target: Uuid) -> Result<Option<i64>> {
        self.feishu_lane_due(target, false).await
    }
    pub async fn feishu_lane_due(&mut self, target: Uuid, card: bool) -> Result<Option<i64>> {
        sqlx::query_scalar("SELECT next_at FROM control.feishu_router_inbox WHERE wid=$1 AND target_wid=$2 AND state='pending' AND dispatch_count<12 AND (kind='card')=$3 ORDER BY next_at LIMIT 1")
 .bind(self.context().wid()).bind(target).bind(card).fetch_optional(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    /// Reserve before dialing, independently of how many W/N workers exist.
    /// The D02 write fence and the provider's online count must both agree.
    pub async fn claim_feishu_socket(&mut self, app: &str, generation: Uuid) -> Result<()> {
        let n=sqlx::query("UPDATE control.shared_feishu_apps SET ws_generation=$3,ws_epoch=$4,connection='busy' WHERE wid=$1 AND app_id=$2 AND connection<>'disabled' AND (ws_generation IS NULL OR ws_epoch<$4)")
            .bind(self.context().wid()).bind(app).bind(generation).bind(self.fence().epoch() as i64)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        (n == 1).then_some(()).ok_or(CoreError::Busy)
    }
    pub async fn activate_feishu_socket(&mut self, app: &str, generation: Uuid) -> Result<()> {
        let n=sqlx::query("UPDATE control.shared_feishu_apps SET connection='connected' WHERE wid=$1 AND app_id=$2 AND ws_generation=$3 AND ws_epoch=$4 AND connection='busy'")
            .bind(self.context().wid()).bind(app).bind(generation).bind(self.fence().epoch() as i64)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        (n == 1).then_some(()).ok_or(CoreError::StaleFence)
    }
    pub async fn feishu_disconnect(&mut self, app: &str, generation: Uuid) -> Result<()> {
        sqlx::query("UPDATE control.shared_feishu_apps SET ws_generation=NULL,ws_epoch=NULL,connection=CASE WHEN connection='disabled' THEN connection ELSE 'idle' END WHERE wid=$1 AND app_id=$2 AND ws_generation=$3 AND ws_epoch=$4")
            .bind(self.context().wid()).bind(app).bind(generation).bind(self.fence().epoch() as i64)
            .execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("UPDATE control.feishu_handoffs SET closed_at=$4 WHERE wid=$1 AND app_id=$2 AND generation=$3 AND closed_at IS NULL")
 .bind(self.context().wid()).bind(app).bind(generation).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}

/// G-side facts for the one authorized primary shared application. Never send
/// the credential or its encrypted representation to the workspace.
#[derive(Clone, PartialEq, Eq)]
pub struct ChannelSource {
    pub connector: String,
    pub bot: String,
    pub open_id: String,
    pub credential_stamp: String,
    pub generation: Option<Uuid>,
    pub epoch: Option<i64>,
    pub connected: bool,
}
impl<M: Send> PgTx<M> {
    pub async fn feishu_channel_source(&mut self, app: &str) -> Result<ChannelSource> {
        let (connector,bot,open_id,brand,secret,generation,epoch,connected):(String,String,String,String,String,Option<Uuid>,Option<i64>,bool)=sqlx::query_as(
            "SELECT connector_id,bot_id,bot_open_id,brand,app_secret,ws_generation,ws_epoch,connection='connected'
             FROM control.shared_feishu_apps WHERE wid=$1 AND app_id=$2 AND connection<>'disabled'
               AND btrim(connector_id)<>'' AND btrim(bot_id)<>'' AND btrim(bot_open_id)<>'' AND btrim(app_secret)<>''")
            .bind(self.context().wid()).bind(app).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)?;
        Ok(ChannelSource {
            connector,
            bot,
            open_id,
            credential_stamp: hash(&json!([brand, secret]).to_string()),
            generation,
            epoch,
            connected,
        })
    }

    pub async fn feishu_channel_closed(&mut self, app: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.shared_feishu_apps a WHERE a.wid=$1 AND a.app_id=$2
           AND a.ws_generation IS NULL AND a.ws_epoch IS NULL AND a.connection NOT IN ('busy','connected')
           AND NOT EXISTS(SELECT FROM control.feishu_handoffs h WHERE (h.wid,h.app_id)=(a.wid,a.app_id) AND h.closed_at IS NULL)
           AND NOT EXISTS(SELECT FROM control.feishu_sends s WHERE (s.wid,s.app_id)=(a.wid,a.app_id) AND s.state='sending'))")
           .bind(self.context().wid()).bind(app).fetch_one(self.connection()).await.map_err(db_error)
    }
}

impl PgWrite {
    /// Called only after the current writer observed an explicit provider
    /// zero. A crash may have left the old writer no chance to send its
    /// SocketClosed receipt. Never infer closure for the current generation.
    pub async fn retire_fenced_feishu_socket(
        &mut self,
        app: &str,
        previous: Uuid,
        epoch: i64,
    ) -> Result<()> {
        if epoch >= self.fence().epoch() as i64 {
            return Err(CoreError::StaleFence);
        }
        let w = self.context().wid();
        let changed=sqlx::query("UPDATE control.shared_feishu_apps SET ws_generation=NULL,ws_epoch=NULL,connection='idle'
           WHERE wid=$1 AND app_id=$2 AND ws_generation=$3 AND ws_epoch=$4 AND connection<>'disabled'")
            .bind(w).bind(app).bind(previous).bind(epoch).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if changed != 1 {
            return Err(CoreError::StaleFence);
        }
        sqlx::query("UPDATE control.feishu_handoffs SET closed_at=$4 WHERE wid=$1 AND app_id=$2 AND generation=$3 AND closed_at IS NULL")
            .bind(w).bind(app).bind(previous).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
