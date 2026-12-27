//! Only a workspace with the current writer lease may receive private events.
//! Shared events and Stock ownership go through the signed edge connection.
use super::*;
use crate::composition::{SummaryModel, WorkspaceFinance, feishu::WorkspaceFeishu};
use core_domain::{
    domains::{finance::Reply, shared_feishu::Link},
    legacy_digest::hash,
};
use core_store::{Store, domains::runtime::bridge::Workspace};
use core_wire::domains::shared_feishu::{REGISTER_SCAN, ScanRoute};
use domains::feishu::{Channels, SharedApp};
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shared {
    app: String,
    bot: String,
    open_id: String,
}

pub struct ChannelKeys {
    feishu: WorkspaceCipher,
    vault: VaultKey,
    finance: WorkspaceCipher,
    wecom: WorkspaceCipher,
    wecom_vault: VaultKey,
}
impl ChannelKeys {
    pub fn from_root(root: &[u8]) -> Result<Self> {
        Ok(Self {
            feishu: WorkspaceCipher::from_root(root, None)?,
            vault: VaultKey::from_root(root, None)?,
            finance: WorkspaceCipher::from_root(root, None)?,
            wecom: WorkspaceCipher::from_root(root, None)?,
            wecom_vault: VaultKey::from_root(root, None)?,
        })
    }
}

struct Ports {
    workspace: Arc<Workspace>,
    store: PgStore,
    job: WorkspaceContext,
    link: Link,
    interaction: feishu_interaction::FeishuInteraction,
}

impl Channels for Ports {
    fn private(&self, app: &str) -> Result<CancellationToken> {
        let token = self.store.revoked();
        if token.is_cancelled() || app.trim().is_empty() {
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
struct Summary(summary::Summary);
impl SummaryModel for Summary {
    fn complete<'a>(
        &'a self,
        wid: Uuid,
        conversation: &'a str,
        instruction: &'a str,
        source: Value,
        max_output: i64,
    ) -> Reply<'a, String> {
        self.0
            .complete(wid, conversation, instruction, source, max_output)
    }
}

pub(super) fn install(
    state: http::AppState,
    auth: Arc<WorkspaceAuth>,
    keys: ChannelKeys,
    shared: Option<Shared>,
    stock: Option<core_domain::domains::finance::Stock>,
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
        store: state.store()?.clone(),
        job: state.service::<http::jobs::Authorization>()?.0.clone(),
        workspace: workspace.clone(),
        link: link()?,
        interaction,
    });
    let shared = match shared {
        Some(Shared { app, bot, open_id }) => {
            if stock.as_ref().and_then(|s| s.managed.as_ref()) == Some(&app) {
                return Err(CoreError::Conflict);
            }
            Some(SharedApp {
                app,
                bot,
                open_id,
                link: link()?,
            })
        }
        None => None,
    };
    let state = state.with_feishu(WorkspaceFeishu {
        wid,
        auth: auth.clone(),
        cipher: keys.feishu,
        vault: keys.vault,
        hooks: workspace.clone(),
        channels: ports,
        shared,
    })?;
    let state = super::wecom::install(state, auth.clone(), keys.wecom, keys.wecom_vault)?;
    let state = if let Some(stock) = stock {
        let chat = state.service::<domains::conversations::Links>()?.0.clone();
        let summary = Summary(summary::Summary::new(
            state.store()?.clone(),
            state.service::<http::jobs::Authorization>()?.0.clone(),
            state.service()?,
            core_domain::domains::models::network::Network::Public {
                exceptions: workspace.allowed_private_model_hosts.clone(),
            },
        ));
        state.with_finance(WorkspaceFinance {
            wid,
            edge: auth,
            stock,
            key: keys.finance,
            chat,
            model: Arc::new(summary),
        })?
    } else {
        state
    };
    if let Some(checks) = state.optional_service::<super::models::ChannelChecks>() {
        if let Ok(feishu) = state.service::<domains::feishu::Feishu>() {
            checks.bind_feishu(&feishu);
        }
        if let Some(finance) = state.optional_service::<domains::finance::Finance>() {
            checks.bind_finance(&finance);
        }
    }
    Ok(state)
}
