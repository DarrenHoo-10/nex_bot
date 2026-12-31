//! D06. Lifecycle changes lock the affected
//! bot row. A lifecycle ticket is checked under that same row lock.
mod directory;
#[cfg(feature = "test-support")]
pub mod fixture;
mod lifecycle;
mod lifecycle_ops;
#[cfg(feature = "test-support")]
pub const CLEANUP_REMAINS: &str = lifecycle::CLEANUP_REMAINS;
pub use lifecycle::{Cleaners, PreviewHistory, Work};
pub use lifecycle_ops::DomainCleaner;
mod objects;
#[cfg(feature = "test-support")]
pub const DISCARD_OLD_PREVIEWS: &str = objects::DISCARD_OLD_PREVIEWS;
mod profile;
pub use profile::PreparedAvatar;
mod skill;
use crate::{
    ReadTx, WriteTx,
    events::{Change, Effect},
    postgres::{Attempt, Outcome, PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    access::EffectKey,
    domains::{bots::*, models::Bot},
    legacy_crypto::WorkspaceCipher,
    legacy_digest::{canonical, hash},
};
pub use objects::{ObjectClaim, ObjectResult};
use serde_json::{Value, json};
use uuid::Uuid;
type Ports = dyn Links<PgWrite>;
pub const SWEEP: &str = "bots.lifecycle";

pub struct Profile {
    pub id: String,
    pub name: String,
    pub version: i64,
    pub status: String,
    pub connection: Option<String>,
}
impl<M: Send> PgTx<M> {
    async fn scoped_profile(&mut self, id: &str, lock: bool) -> Result<Profile> {
        let suffix = if lock { " FOR UPDATE" } else { "" };
        let (name,version,status,connection)=sqlx::query_as::<_,(String,i64,String,Option<String>)>(&format!(
            "SELECT name,version,status,model_connection_id FROM app.bots
            WHERE wid=app.current_wid() AND id=$1 AND workspace_id='personal' AND owner_user_id='local-owner' AND status<>'deleted'
             AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE r.wid=app.current_wid() AND r.bot_id=$1 AND r.role='finance_assistant'){suffix}"))
            .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(missing)?;
        Ok(Profile {
            id: id.to_owned(),
            name,
            version,
            status,
            connection,
        })
    }
}

impl crate::postgres::PgRead {
    pub async fn bot_profile(&mut self, id: &str) -> Result<Profile> {
        self.scoped_profile(id, false).await
    }
}
impl PgWrite {
    pub async fn lock_bot(&mut self, id: &str) -> Result<Profile> {
        self.scoped_profile(id, true).await
    }
    async fn bot_change(
        &mut self,
        links: &Ports,
        id: &str,
        action: &str,
        detail: Value,
    ) -> Result<()> {
        links
            .update(self, id, Update::Audit { action, detail })
            .await?;
        self.append_event(Change {
            kind: "state".into(),
            created_ms: now(),
        })
        .await
    }
    pub async fn bootstrap_bots(&mut self, links: &Ports) -> Result<()> {
        let n=sqlx::query("INSERT INTO app.agent_bootstrap(wid,id,completed_at) VALUES(app.current_wid(),1,$1) ON CONFLICT DO NOTHING")
            .bind(now()).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n > 0 {
            // The adapter anchors an inbox for one real bot. An empty
            // workspace is already initialized. Future creates anchor their
            // own inbox in the creation transaction.
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT b.id FROM app.bots b
                 WHERE b.wid=app.current_wid() AND b.status='active'
                   AND b.workspace_id='personal' AND b.owner_user_id='local-owner'
                   AND NOT EXISTS (SELECT FROM app.inbox i WHERE (i.wid,i.bot_id)=(b.wid,b.id))
                 ORDER BY b.id FOR SHARE OF b",
            )
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for id in ids {
                links.update(self, &id, Update::Bootstrap).await?;
            }
        }
        Ok(())
    }
    /// D15 Links::reassign. External ids come from D22 inside this transaction.
    pub async fn reassign_models(
        &mut self,
        old: Option<&str>,
        new: Option<&str>,
        external: &[String],
    ) -> Result<()> {
        sqlx::query("UPDATE app.bots SET model_connection_id=$2 WHERE wid=app.current_wid() AND workspace_id='personal' AND owner_user_id='local-owner' AND
           (model_connection_id=$1 OR ($1 IS NULL AND model_connection_id IS NULL AND status='active' AND NOT(id=ANY($3))))")
            .bind(old).bind(new).bind(external).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
