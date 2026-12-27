use super::*;
use core_domain::{
    access::Principal,
    domains::{
        attachments as files, bots, models,
        sync_push::{self as sync, Pending},
    },
};
use core_store::{
    ReadTx, Store,
    postgres::{PgRead, PgWrite},
};
use serde_json::{Value, json};

#[derive(Clone)]
pub(super) struct Links {
    pub auth: Arc<WorkspaceAuth>,
    origin: String,
    host: String,
    cipher: Arc<WorkspaceCipher>,
    store: PgStore,
    workspace_core: Arc<std::sync::OnceLock<String>>,
    live: Arc<std::sync::OnceLock<sync_state::Live>>,
    pub runtime:
        Arc<std::sync::OnceLock<std::sync::Weak<core_store::domains::runtime::bridge::Workspace>>>,
    pub model_channels: super::models::ChannelChecks,
    allowed_private_model_hosts: Vec<String>,
}
pub(super) fn owner(ctx: &WorkspaceContext) -> Result<&str> {
    if !matches!(ctx.principal(),Principal::User(id) if id=="local-owner") {
        return Err(CoreError::Forbidden);
    }
    sync::session(ctx)
}
impl Links {
    pub fn new(
        auth: Arc<WorkspaceAuth>,
        origin: String,
        cipher: Arc<WorkspaceCipher>,
        store: PgStore,
    ) -> Result<Self> {
        let url = reqwest::Url::parse(&origin).map_err(|_| CoreError::Invalid)?;
        if !matches!(url.scheme(), "http" | "https") || url.origin().ascii_serialization() != origin
        {
            return Err(CoreError::Invalid);
        }
        let host = origin
            .split_once("://")
            .ok_or(CoreError::Invalid)?
            .1
            .to_owned();
        Ok(Self {
            auth,
            origin,
            host,
            cipher,
            store,
            workspace_core: Arc::new(std::sync::OnceLock::new()),
            live: Default::default(),
            runtime: Default::default(),
            model_channels: Default::default(),
            allowed_private_model_hosts: Vec::new(),
        })
    }
    pub fn with_allowed_private_model_hosts(mut self, hosts: Vec<String>) -> Self {
        self.allowed_private_model_hosts = hosts;
        self
    }
    pub fn sync(self: &Arc<Self>, workspace_core_id: String) -> domains::sync_push::Sync {
        let _ = self.workspace_core.set(workspace_core_id.clone());
        domains::sync_push::Sync {
            workspace_core_id,
            access: self.clone(),
            projection: self.clone(),
            streams: Default::default(),
            push: None,
        }
    }
    pub fn models(
        self: &Arc<Self>,
        files: Arc<domains::attachments::Files>,
    ) -> domains::models::Models {
        let links = core_store::domains::identity::ModelLinks {
            auth: Arc::new(super::models::session_check(
                self.auth.clone(),
                self.store.clone(),
                self.model_channels.clone(),
            )),
            events: super::models::events(files),
            network: models::network::Network::Public {
                exceptions: self.allowed_private_model_hosts.clone(),
            },
        };
        domains::models::Models::new(self.cipher.clone(), Arc::new(links), true)
    }
    pub fn bots(
        self: &Arc<Self>,
        protection: core_store::domains::identity::protection::ProtectionLog,
    ) -> Result<domains::bots::Bots> {
        let cleaners = super::bot_lifecycle::cleaners(self.clone())?;
        let objects = super::bot_lifecycle::objects(self.workspace_core.get().map(String::as_str))?;
        Ok(domains::bots::Bots {
            protection,
            cipher: self.cipher.clone(),
            links: self.clone(),
            reads: self.clone(),
            objects,
            cleaners,
        })
    }
    pub fn files(self: &Arc<Self>, key: WorkspaceCipher) -> domains::attachments::Files {
        domains::attachments::Files {
            key,
            objects: None,
            root: None,
            auth: self.clone(),
            references: self.clone(),
        }
    }
}
impl domains::approvals::Availability for Links {
    fn check<'a>(&'a self, tx: &'a mut PgRead, selection: &'a Value) -> Pending<'a, bool> {
        Box::pin(async move {
            // Old auto-approval calls modelConfig(undefined, selection ?? {}).
            // Use the owner default, never a bot's saved model or reasoning.
            let owner = models::Bot {
                id: "",
                connection: None,
                external: false,
            };
            let default = json!({});
            let input = if selection.is_null() {
                &default
            } else {
                selection
            };
            match tx.task_model(&self.cipher, &owner, None, Some(input)).await {
                Ok(m) => Ok(selection.is_null()
                    || (selection["connectionId"] == m.selection.connection_id
                        && selection["model"] == m.selection.model)),
                Err(CoreError::Legacy { status: 400, .. }) => Ok(false),
                Err(e) => Err(e),
            }
        })
    }
}
impl sync::Access for Links {
    fn verify<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        bot: &'a str,
        conversation: &'a str,
        call: &'a Call,
    ) -> Pending<'a, sync::Client> {
        Box::pin(async move {
            let session = owner(ctx)?;
            self.auth.recheck(ctx, call).await?;
            if !bot.is_empty() || !conversation.is_empty() {
                let mut read = self.store.read(ctx).await?;
                if !read.attachment_bot(bot, true).await? {
                    return Err(CoreError::Forbidden);
                }
                if !conversation.is_empty()
                    && !read.topics(bot, true, Some(conversation)).await?["topics"]
                        .as_array()
                        .is_some_and(|rows| {
                            rows.iter().any(|v| v["conversationId"] == conversation)
                        })
                {
                    return Err(CoreError::Forbidden);
                }
            }
            let device_id = if ctx.capabilities().contains("native-bearer") {
                let login = self
                    .store
                    .read(ctx)
                    .await?
                    .verified_login(false, None)
                    .await?;
                login
                    .client
                    .filter(|name| !name.is_empty())
                    .map(|_| login.machine.unwrap_or_else(|| session.to_owned()))
            } else {
                None
            };
            Ok(sync::Client {
                owner: true,
                user_id: "local-owner".into(),
                workspace_id: "personal".into(),
                device_id,
            })
        })
    }
}
#[path = "sync_state.rs"]
pub(super) mod sync_state;

impl sync::Projection<PgRead> for Links {
    fn origin_for(&self, host: &str) -> Option<String> {
        (host == self.host).then(|| self.origin.clone())
    }
    fn deleted<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a str,
        alias: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            for id in [bot, alias].into_iter().filter(|s| !s.is_empty()) {
                match tx.check_selected_bot(id).await {
                    Err(CoreError::Legacy { status: 404, .. }) => return Ok(true),
                    other => other?,
                }
            }
            Ok(false)
        })
    }
    fn read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        selection: &'a sync::Selection,
        client: &'a sync::Client,
        section: sync::Section,
    ) -> Pending<'a, Value> {
        sync_state::project(self, tx, selection, client, section)
    }
}
impl domains::identity::CustomAvatars for Links {
    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()
    }
}
impl files::Authorization for Links {
    fn recheck<'a>(&'a self, ctx: &'a WorkspaceContext, call: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            owner(ctx)?;
            self.auth.recheck(ctx, call).await
        })
    }
}
impl files::References<PgRead, PgWrite> for Links {
    fn visible<'a>(
        &'a self,
        tx: &'a mut PgRead,
        row: &'a files::Record,
        bot: Option<&'a str>,
    ) -> Pending<'a, bool> {
        Box::pin(super::attachments::visible(tx, row, bot))
    }
    fn retained<'a>(&'a self, tx: &'a mut PgWrite, row: &'a files::Record) -> Pending<'a, bool> {
        Box::pin(super::bot_lifecycle::retained(tx, row))
    }
    fn cli_bytes<'a>(&'a self, tx: &'a mut PgWrite) -> Pending<'a, i64> {
        Box::pin(tx.cli_bytes())
    }
    fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str) -> Pending<'a, bool> {
        Box::pin(tx.cli_object(key))
    }
    fn tool<'a>(&'a self, tx: &'a mut PgRead, id: &'a str) -> Pending<'a, Option<files::Tool>> {
        Box::pin(super::attachments::tool(tx, id))
    }
    fn snapshot<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: Option<&'a str>,
        path: &'a str,
    ) -> Pending<'a, Option<files::Snapshot>> {
        Box::pin(super::attachments::snapshot(tx, bot, path))
    }
}
pub(super) fn not_connected<'a, T: Send + 'a>() -> Pending<'a, T> {
    Box::pin(async { Err(CoreError::MissingService) })
}

use core_store::{
    domains::attachments::{AttachmentLifecycle, AttachmentProgress},
    postgres::PgTx,
};
impl<M: Send> bots::AttachmentStatus<PgTx<M>> for Links {
    fn attachment_status<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        operation: &'a str,
        bot: &'a str,
    ) -> Pending<'a, bots::AttachmentState> {
        Box::pin(async move {
            Ok(match tx.attachment_progress(operation, bot).await? {
                AttachmentProgress::Complete => bots::AttachmentState::Complete,
                AttachmentProgress::NeedsRetry => bots::AttachmentState::NeedsRetry,
                AttachmentProgress::Pending => bots::AttachmentState::Pending,
            })
        })
    }
}
async fn bot_session<M: Send>(tx: &mut PgTx<M>, lock: bool) -> Result<Option<String>> {
    use core_domain::domains::{finance, identity::finance_capability_scope};
    owner(tx.context())?;
    let session = tx.context().session().ok_or(CoreError::Forbidden)?.clone();
    if let Some(scope) = finance_capability_scope(tx.context()).map(str::to_owned) {
        // Stock grants have no native projection. Recheck the delegation and
        // the role on the same transaction as the operation, including writes.
        let row = tx.finance_session(&session.id).await?;
        if finance::number(&row["expires_at"]).unwrap_or_default() <= finance::now() {
            return Err(CoreError::Unauthorized);
        }
        let bot = tx.finance_bot().await?.unwrap_or_default();
        if !bot.is_empty() && scope != finance::proxy_scope(tx.context().wid(), &session, &bot) {
            return Err(CoreError::Forbidden);
        }
        return Ok(Some(bot));
    }
    if !tx
        .check_projection(&session.id, session.version as i64, lock)
        .await?
    {
        return Err(CoreError::Busy);
    }
    tx.session_finance_bot(&session.id).await
}

impl bots::ReadLinks<PgRead> for Links {
    fn authorize_read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        _: bots::Action,
        _: Option<&'a str>,
    ) -> Pending<'a, bots::Access> {
        Box::pin(async move {
            let finance_bot = bot_session(tx, false).await?;
            Ok(bots::Access {
                owner: true,
                platform: None,
                finance_bot,
            })
        })
    }
}
impl bots::Links<PgWrite> for Links {
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: bots::Action,
        target: Option<&'a str>,
    ) -> Pending<'a, bots::Access> {
        Box::pin(async move {
            let finance_bot = bot_session(tx, true).await?;
            let platform = if let Some(id) =
                target.filter(|_| action.local_only() || action == bots::Action::Appearance)
            {
                tx.external_list()
                    .await?
                    .into_iter()
                    .find(|row| row["botId"] == id)
                    .map(|row| {
                        row["platform"]
                            .as_str()
                            .map(str::to_owned)
                            .ok_or(CoreError::Internal)
                    })
                    .transpose()?
            } else {
                None
            };
            Ok(bots::Access {
                owner: true,
                platform,
                finance_bot,
            })
        })
    }
    fn update<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        change: bots::Update<'a>,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let (action, detail) = match change {
                bots::Update::Audit { action, detail } => (action, detail),
                bots::Update::Approval { mode, version } => {
                    let version = version.as_i64().ok_or(CoreError::Invalid)?;
                    tx.set_approval_mode(bot, mode, version).await?;
                    ("bot.approval", json!({"mode":mode}))
                }
                bots::Update::Created { external } => {
                    tx.lock_inbox(bot).await?;
                    ("bot.create", json!({"external":external}))
                }
                bots::Update::Bootstrap => {
                    tx.lock_inbox(bot).await?;
                    ("bot.bootstrap", json!({}))
                }
                bots::Update::ProfileChanged => ("bot.profile", json!({})),
                bots::Update::Archive => {
                    self.runtime
                        .get()
                        .and_then(std::sync::Weak::upgrade)
                        .ok_or(CoreError::MissingService)?
                        .archive_peer(tx, bot)
                        .await?;
                    return Ok(());
                }
                bots::Update::Retire {
                    operation,
                    replacement,
                } => {
                    super::bot_lifecycle::retire(tx, bot, operation, replacement).await?;
                    (
                        "bot.retire",
                        json!({"operation":operation,"replacement":replacement}),
                    )
                }
            };
            tx.audit_run(action, "bot", bot, detail).await
        })
    }
    fn approval_version<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, i64> {
        Box::pin(async move { Ok(tx.approval_mode(bot).await?.map_or(0, |(_, v)| v)) })
    }
    fn inspect<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, bots::Impact> {
        Box::pin(super::bot_lifecycle::inspect(tx, bot))
    }
    fn reserve_object<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        token: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            AttachmentLifecycle::new(Arc::new(self.clone()))
                .reserve_object(tx, key, token)
                .await
        })
    }
}
impl bots::Cleaner<PgWrite> for Links {
    fn clean<'a>(&'a self, _: &'a mut PgWrite, _: bots::Cleanup<'a>) -> Pending<'a, bots::Page> {
        not_connected()
    }
    fn verify<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, bool> {
        not_connected()
    }
}
impl bots::Objects for Links {
    fn delete<'a>(&'a self, _: &'a str, _: &'a str, _: Uuid) -> Pending<'a, bots::Deleted> {
        not_connected()
    }
    fn check_delete<'a>(&'a self, _: &'a str, _: &'a str, _: Uuid) -> Pending<'a, bots::Deleted> {
        not_connected()
    }
}

pub(super) struct TeamOwner;
impl core_domain::domains::teams::LoginSource for TeamOwner {
    fn classify(&self, ctx: &WorkspaceContext) -> Result<core_domain::domains::teams::Login> {
        use core_domain::domains::teams::Login;
        // D02 identifies the owner. Team routes also verify the D21 session
        // binding inside the transaction that reads or changes the team.
        Ok(
            if matches!(ctx.principal(),Principal::User(id) if id=="local-owner")
                && ctx.session().is_some()
            {
                Login::Owner
            } else {
                Login::Other
            },
        )
    }
}

impl core_domain::domains::dictation::Access for Links {
    fn session<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        call: &'a Call,
    ) -> Pending<'a, core_domain::domains::dictation::Login> {
        Box::pin(async move {
            owner(ctx)?;
            let expires_at = self
                .auth
                .recheck_request(ctx, "GET", core_wire::domains::dictation::PATH, call)
                .await?;
            // D02 revocation also cancels the W stream permit directly.
            Ok(core_domain::domains::dictation::Login {
                expires_at,
                revoked: call.cancel.child_token(),
            })
        })
    }
}
