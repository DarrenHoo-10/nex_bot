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
mod inbound;
mod media;
pub use media::*;
mod publication;
mod registration;
pub use registration::*;
mod settings;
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
    pub async fn feishu_app(&mut self, connector: &str) -> Result<Value> {
        let w = self.context().wid();
        opt!(self,"SELECT to_jsonb(a)-ARRAY['wid','app_secret','bind_code','user_token','refresh_receipt','profile_receipt','socket_attempt','socket_epoch','socket_receipt'] FROM app.personal_feishu_apps a WHERE wid=$1 AND connector_id=$2",w,connector).ok_or(error("应用不存在"))
    }
    pub async fn private_credentials(
        &mut self,
        app: &str,
        cipher: &WorkspaceCipher,
    ) -> Result<transport::Credentials> {
        let w = self.context().wid();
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
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.bots b JOIN (
            SELECT wid,bot_id FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND connection<>'disabled' AND $3::text IS NULL
            UNION ALL SELECT wid,bot_id FROM app.feishu_shared_apps WHERE wid=$1 AND app_id=$2 AND bot_id=$3
        ) x ON (b.wid,b.id)=(x.wid,x.bot_id) WHERE b.status='active'
        AND NOT EXISTS(SELECT FROM app.feishu_cleanup WHERE wid=$1 AND app_id=$2))",w,app,shared_bot))
    }
    pub async fn feishu_binding(&mut self, app: &str, chat: &str) -> Result<Option<Scope>> {
        let w = self.context().wid();
        let binding:Option<Value>=opt!(self,"SELECT binding FROM app.feishu_destinations WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND enabled=1",w,app,chat).flatten();
        binding
            .map(|v| serde_json::from_value(v).map_err(|_| CoreError::Invalid))
            .transpose()
    }
}
