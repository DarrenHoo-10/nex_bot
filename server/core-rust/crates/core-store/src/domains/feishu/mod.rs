//! W-only query surface. Every statement is further restricted by forced RLS.
use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::{
        feishu::*,
        identity::{now, text},
        shared_feishu::{Incoming, digest, source, transport},
        vault::VaultKey,
    },
    legacy_crypto::WorkspaceCipher,
    legacy_digest::hash,
};
use core_wire::domains::{feishu::*, shared_feishu::*};
use serde_json::{Value, json};
use uuid::Uuid;
pub const IMAGES: &str = "feishu.images";
pub const SEND: &str = "feishu.send";
pub const RECEIVE_JOB: &str = "feishu.inbound";
pub const PUBLISH: &str = "feishu.publications";
pub const AUTHORIZE: &str = "feishu.authorization";
pub const PRIVATE: &str = "feishu.private";
pub const PROFILE: &str = "feishu.profile";
pub type Services = dyn Hooks<PgWrite, crate::postgres::PgRead>;

macro_rules! exec {($tx:expr,$sql:expr $(,$p:expr)* $(,)?)=>{sqlx::query($sql)$(.bind($p))*.execute($tx.connection()).await.map_err(db_error)?.rows_affected()};}
macro_rules! row {($tx:expr,$sql:expr $(,$p:expr)* $(,)?)=>{sqlx::query_as($sql)$(.bind($p))*.fetch_optional($tx.connection()).await.map_err(db_error)?};}
macro_rules! val {($tx:expr,$sql:expr $(,$p:expr)* $(,)?)=>{sqlx::query_scalar($sql)$(.bind($p))*.fetch_one($tx.connection()).await.map_err(db_error)?};}
macro_rules! opt {($tx:expr,$sql:expr $(,$p:expr)* $(,)?)=>{sqlx::query_scalar($sql)$(.bind($p))*.fetch_optional($tx.connection()).await.map_err(db_error)?};}
macro_rules! list {($tx:expr,$sql:expr $(,$p:expr)* $(,)?)=>{sqlx::query_scalar::<_,Value>($sql)$(.bind($p))*.fetch_all($tx.connection()).await.map_err(db_error)?};}

mod apps;
mod lifecycle;
pub use apps::Access;
pub use lifecycle::FeishuCleanup;
mod delivery;
mod history;
mod images;
mod inbound;
pub use images::*;
mod media;
pub use media::*;
mod publication;
mod registration;
pub use registration::*;
mod settings;
pub use settings::PreparedSticker;
mod tools;
pub use delivery::*;
pub use tools::Management;
#[cfg(all(test, feature = "test-support"))]
mod tests;

fn id() -> String {
    Uuid::new_v4().to_string()
}
fn parse(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}
impl<M: Send> PgTx<M> {
    /// A historical receiver remains reserved even after its credentials
    /// and the Stock configuration have disappeared.
    pub async fn require_private_feishu(&mut self, app: &str) -> Result<()> {
        let w = self.context().wid();
        let reserved:bool=val!(self,"SELECT EXISTS(SELECT FROM app.feishu_shared_apps WHERE wid=$1 AND app_id=$2)
          OR EXISTS(SELECT FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND binding IS NOT NULL)
          OR EXISTS(SELECT FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 AND binding IS NOT NULL)
          OR EXISTS(SELECT FROM app.personal_feishu_messages WHERE wid=$1 AND app_id=$2 AND (binding IS NOT NULL OR shared_receiver_pin IS NOT NULL))
          OR EXISTS(SELECT FROM app.personal_feishu_apps a JOIN app.agent_roles r ON (r.wid,r.bot_id)=(a.wid,a.bot_id)
              WHERE a.wid=$1 AND a.app_id=$2 AND r.role='finance_assistant')",w,app);
        if reserved || app.trim().is_empty() {
            return Err(CoreError::Forbidden);
        }
        self.admit_private_channel(app, false).await
    }

    pub async fn feishu_app(&mut self, connector: &str) -> Result<Value> {
        let w = self.context().wid();
        let row:Value=opt!(self,"SELECT to_jsonb(a)-ARRAY['wid','app_secret','bind_code','user_token','refresh_receipt','profile_receipt','socket_attempt','socket_epoch','socket_receipt'] FROM app.personal_feishu_apps a WHERE wid=$1 AND connector_id=$2",w,connector).ok_or(error("应用不存在"))?;
        self.require_private_feishu(value(&row["app_id"])).await?;
        Ok(row)
    }
    pub async fn private_credentials(
        &mut self,
        app: &str,
        cipher: &WorkspaceCipher,
    ) -> Result<transport::Credentials> {
        let w = self.context().wid();
        self.require_private_feishu(app).await?;
        let (brand,secret):(String,String)=row!(self,"SELECT brand,app_secret FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND connection<>'disabled'",w,app).ok_or(CoreError::Forbidden)?;
        Ok(transport::Credentials {
            app: app.into(),
            brand,
            secret: cipher.decrypt(&secret)?,
        })
    }
    /// Check the live binding even when a signed packet or an open socket
    /// predates bot retirement. Never recreate a destination during cleanup.
    pub async fn feishu_bound(&mut self, app: &str, shared_bot: Option<&str>) -> Result<bool> {
        let w = self.context().wid();
        if shared_bot.is_some() {
            return Ok(false);
        }
        self.require_private_feishu(app).await?;
        Ok(val!(
            self,
            "SELECT EXISTS(SELECT FROM app.personal_feishu_apps a
           JOIN app.bots b ON (a.wid,a.bot_id)=(b.wid,b.id)
           WHERE a.wid=$1 AND a.app_id=$2 AND a.connection<>'disabled' AND b.status='active'
           AND NOT EXISTS(SELECT FROM app.feishu_cleanup WHERE wid=$1 AND app_id=$2))",
            w,
            app
        ))
    }
    pub async fn feishu_binding(&mut self, app: &str, chat: &str) -> Result<Option<Scope>> {
        let w = self.context().wid();
        let binding:Option<Value>=opt!(self,"SELECT binding FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND enabled=1",w,app,chat).flatten();
        binding
            .map(|v| serde_json::from_value(v).map_err(|_| CoreError::Invalid))
            .transpose()
    }
}

impl PgWrite {
    /// Only replay protection mutates the database. This must never acquire
    /// Finance::channel, invoke G or wait on the shared receiver's drain.
    pub async fn feishu_channel_probe(
        &mut self,
        env: &core_wire::internal::RouteEnvelope,
        q: &ChannelReady,
    ) -> Result<Option<String>> {
        let wid = self.context().wid();
        if env.wid != wid
            || env.cut_epoch != self.context().cut_epoch()
            || env.deadline <= now()
            || exec!(
                self,
                "INSERT INTO app.feishu_nonce VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
                wid,
                &env.nonce,
                env.deadline
            ) != 1
        {
            return Err(CoreError::Unauthorized);
        }
        self.feishu_channel_binding(q).await
    }
}
impl<M: Send> PgTx<M> {
    pub async fn feishu_channel_binding(&mut self, q: &ChannelReady) -> Result<Option<String>> {
        if self
            .finance_pending(&format!("channel:{}", q.app))
            .await?
            .is_some()
            || !self.feishu_bound(&q.app, Some(&q.bot)).await?
            || self.finance_bot().await?.as_deref() != Some(q.bot.as_str())
        {
            return Ok(None);
        }
        let Some(binding) = self.finance_binding(&q.instance).await? else {
            return Ok(None);
        };
        if binding["expires_at"].as_i64().is_none_or(|t| t <= now())
            || ["issuer", "subject", "grant_id", "lease"]
                .iter()
                .any(|k| binding[*k].as_str().is_none_or(|v| v.trim().is_empty()))
            || hash(&json!([binding["issuer"], binding["subject"]]).to_string()) != q.identity
        {
            return Ok(None);
        }
        let live:Option<(i64,i64)>=row!(self,
            "SELECT b.version,c.version FROM app.feishu_shared_apps f
             JOIN app.bots b ON (b.wid,b.id)=(f.wid,f.bot_id)
             JOIN app.memberships m ON (m.wid,m.workspace_id,m.user_id)=(b.wid,b.workspace_id,b.owner_user_id)
             JOIN app.users u ON (u.wid,u.id)=(m.wid,m.user_id)
             JOIN app.personal_connectors c ON c.wid=f.wid AND c.id=$6
             WHERE f.wid=$1 AND f.app_id=$2 AND f.bot_id=$3 AND f.bot_open_id=$4 AND f.connector_id=$5
               AND u.status='active' AND m.status='active' AND b.status='active'
               AND b.workspace_id='personal' AND b.owner_user_id='local-owner'
               AND c.kind='stock-finance' AND c.enabled=1 AND c.workspace_id=b.workspace_id AND c.owner_user_id=b.owner_user_id
               AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id))
               AND NOT EXISTS(SELECT FROM app.personal_feishu_apps p WHERE (p.wid,p.app_id)=(f.wid,f.app_id))",
            self.context().wid(),&q.app,&q.bot,&q.open_id,&q.connector,binding["connector_id"].as_str());
        Ok(live.map(|versions| {
            hash(
                &json!([
                    versions,
                    q.bot,
                    q.connector,
                    q.open_id,
                    binding["connector_id"],
                    binding["grant_id"],
                    q.identity
                ])
                .to_string(),
            )
        }))
    }
}
