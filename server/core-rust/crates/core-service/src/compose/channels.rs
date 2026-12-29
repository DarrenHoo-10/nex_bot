//! Only a workspace with the current writer lease may receive private events.
//! The signed W→G link remains available for private QR registration.
use super::*;
use crate::composition::feishu::WorkspaceFeishu;
use core_domain::{
    domains::{finance::Reply, shared_feishu::Link},
    legacy_digest::hash,
};
use core_store::{Store, domains::runtime::bridge::Workspace};
use core_wire::domains::shared_feishu::{REGISTER_SCAN, ScanRoute};
use domains::feishu::Channels;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shared {
    app: String,
    #[serde(rename = "bot")]
    _bot: Option<String>,
    #[serde(rename = "open_id")]
    _open_id: Option<String>,
}

impl From<core_domain::site::config::Shared> for Shared {
    fn from(s: core_domain::site::config::Shared) -> Self {
        Self {
            app: s.app,
            _bot: Some(s.bot),
            _open_id: Some(s.open_id),
        }
    }
}
#[cfg(unix)]
impl Shared {
    pub(super) fn reservation(
        binding: Option<core_domain::site::config::Shared>,
        id: Option<String>,
    ) -> Result<Option<Self>> {
        if let Some(binding) = binding {
            if id.as_ref().is_some_and(|old| old != &binding.app) {
                return Err(CoreError::Invalid);
            }
            return Ok(Some(binding.into()));
        }
        Ok(id.map(|app| Self {
            app,
            _bot: None,
            _open_id: None,
        }))
    }
}
pub struct ChannelKeys {
    pub(super) cli_images: Arc<domains::attachments::oss::ImageTickets>,
    feishu: WorkspaceCipher,
    vault: VaultKey,
    wecom: WorkspaceCipher,
    wecom_vault: VaultKey,
}
impl ChannelKeys {
    pub fn from_root(root: &[u8]) -> Result<Self> {
        Ok(Self {
            cli_images: Arc::new(domains::attachments::oss::ImageTickets::new(root)?),
            feishu: WorkspaceCipher::from_root(root, None)?,
            vault: VaultKey::from_root(root, None)?,
            wecom: WorkspaceCipher::from_root(root, None)?,
            wecom_vault: VaultKey::from_root(root, None)?,
        })
    }
}

struct Ports {
    retired_app: Option<String>,
    workspace: Arc<Workspace>,
    store: PgStore,
    job: WorkspaceContext,
    link: Link,
    interaction: feishu_interaction::FeishuInteraction,
}

impl Channels for Ports {
    fn retired_app(&self) -> Option<&str> {
        self.retired_app.as_deref()
    }
    fn private(&self, app: &str) -> Result<CancellationToken> {
        let token = self.store.revoked();
        if token.is_cancelled() || app.trim().is_empty() || self.retired_app() == Some(app) {
            return Err(CoreError::StaleFence);
        }
        Ok(token.child_token())
    }
    fn scan<'a>(&'a self, token: &'a str, expires: i64) -> Reply<'a, ()> {
        Box::pin(async move {
            let reply: Value = self
                .link
                .post(
                    REGISTER_SCAN,
                    &ScanRoute {
                        digest: hash(token),
                        expires,
                    },
                )
                .await?;
            if reply["ok"] != true {
                return Err(CoreError::Busy);
            }
            Ok(())
        })
    }
    fn profile<'a>(&'a self, bot: &'a str) -> Reply<'a, String> {
        Box::pin(async move {
            self.workspace
                .channel_profile(&mut self.store.read(&self.job).await?, bot)
                .await
        })
    }
    fn profile_asset<'a>(&'a self, bot: &'a str) -> Reply<'a, Option<Vec<u8>>> {
        // Custom images are handled by D19 before this optional bundle lookup.
        Box::pin(async move {
            self.profile(bot).await?;
            Ok(None)
        })
    }
    fn configured(&self) -> bool {
        self.interaction.configured()
    }
    fn judge<'a>(&'a self, input: &'a Value) -> Reply<'a, Value> {
        self.interaction.judge(input)
    }
}
pub(super) fn install(
    state: http::AppState,
    auth: Arc<WorkspaceAuth>,
    keys: ChannelKeys,
    shared: Option<Shared>,
) -> Result<http::AppState> {
    let address = match &auth.endpoint {
        EdgeEndpoint::Loopback(addr) => addr.to_string(),
        #[cfg(unix)]
        EdgeEndpoint::Unix(path) => path.to_str().ok_or(CoreError::Invalid)?.to_owned(),
    };
    let wid = auth.wid;
    let link = || {
        Link::new(
            RouteTarget {
                wid,
                target: Target::Workspace,
            },
            auth.epoch,
            auth.outgoing.clone(),
            auth.incoming.clone(),
            &address,
        )
    };
    let workspace = state.service::<Arc<Workspace>>()?.as_ref().clone();
    let interaction = feishu_interaction::FeishuInteraction::from_env(
        &workspace.public_core,
        &workspace.workspace_core,
    );
    let ports = Arc::new(Ports {
        // Accept old config for exclusion only. Never construct a shared receiver.
        retired_app: shared.map(|s| s.app),
        store: state.store()?.clone(),
        job: state.service::<http::jobs::Authorization>()?.0.clone(),
        workspace: workspace.clone(),
        link: link()?,
        interaction,
    });
    let state = state.with_feishu(WorkspaceFeishu {
        wid,
        auth: auth.clone(),
        cipher: keys.feishu,
        vault: keys.vault,
        hooks: workspace.clone(),
        channels: ports,
        shared: None,
    })?;
    let state = super::wecom::install(state, auth.clone(), keys.wecom, keys.wecom_vault)?;
    Ok(state)
}
