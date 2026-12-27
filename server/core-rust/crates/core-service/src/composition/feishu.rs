//! W installs the private socket supervisor and delivery workers through
//! domains::JOBS. Pass the completed state to the normal HTTP supervisor
//! exactly once so shutdown drains receipts before releasing the writer.
use crate::{
    WorkspaceState,
    domains::{
        attachments::Files,
        conversations::Links,
        feishu::{Channels, Feishu, SharedApp},
        identity::WorkspaceAuth,
    },
    http::jobs,
};
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceId},
    domains::vault::VaultKey,
    legacy_crypto::WorkspaceCipher,
};
use core_store::{ReadTx, domains::feishu::Services, postgres::PgRead};
use core_wire::internal::Target;
use std::sync::Arc;

pub use core_store::domains::feishu::FeishuCleanup;

pub struct WorkspaceFeishu {
    pub wid: WorkspaceId,
    pub auth: Arc<WorkspaceAuth>,
    pub vault: VaultKey,
    pub cipher: WorkspaceCipher,
    pub hooks: Arc<Services>,
    pub channels: Arc<dyn Channels>,
    pub shared: Option<SharedApp>,
}

impl WorkspaceState {
    pub fn with_feishu(self, c: WorkspaceFeishu) -> Result<Self> {
        let job = self.service::<jobs::Authorization>()?;
        self.store()?;
        self.service::<Links>()?;
        self.service::<Files>()?;
        if c.wid.is_nil()
            || job.0.wid() != c.wid
            || c.auth.wid != c.wid
            || job.0.cut_epoch() != c.auth.epoch
            || !matches!(job.0.principal(), Principal::Job(_))
        {
            return Err(CoreError::Forbidden);
        }
        if let Some(shared) = &c.shared {
            let link = &shared.link;
            if [
                shared.app.as_str(),
                shared.bot.as_str(),
                shared.open_id.as_str(),
            ]
            .iter()
            .any(|s| s.trim().is_empty())
                || link.target.wid != c.wid
                || link.target.target != Target::Workspace
                || link.epoch != c.auth.epoch
            {
                return Err(CoreError::Invalid);
            }
        }
        Ok(self.with_service(Feishu {
            auth: c.auth,
            channels: c.channels,
            hooks: c.hooks,
            shared: c.shared,
            cipher: c.cipher,
            vault: c.vault,
        }))
    }

    /// D01 calls inside its existing owner read transaction. D06 installs
    /// FeishuCleanup::registration() in its cleanup registry.
    pub async fn feishu_state(&self, tx: &mut PgRead) -> Result<serde_json::Value> {
        let cfg = self.service::<Feishu>()?;
        if tx.context().wid() != cfg.auth.wid {
            return Err(CoreError::Forbidden);
        }
        cfg.state(tx).await
    }
}
#[cfg(test)]
mod tests;
