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
        })
    }
    pub fn sync(self: &Arc<Self>, workspace_core_id: String) -> domains::sync_push::Sync {
        domains::sync_push::Sync {
            workspace_core_id,
            access: self.clone(),
            projection: self.clone(),
            streams: Default::default(),
            push: None,
        }
    }
    pub fn models(self: &Arc<Self>) -> domains::models::Models {
        let links = core_store::domains::identity::ModelLinks {
            events: ModelEvents,
            network: models::network::Network::Public { exceptions: vec![] },
        };
        domains::models::Models::new(self.cipher.clone(), Arc::new(links), true)
    }
    pub fn bots(
        self: &Arc<Self>,
        protection: core_store::domains::identity::protection::ProtectionLog,
    ) -> Result<domains::bots::Bots> {
        // Lifecycle writes and workers are disabled in this composition.
        // A missing domain must never report that cleanup completed.
        let mut owners = std::collections::BTreeSet::new();
        let mut phase = bots::Phase::References;
        loop {
            owners.extend(phase.owners().iter().copied());
            if phase == bots::Phase::Finish {
                break;
            }
            phase = bots::Phase::parse(phase.next())?;
        }
        let cleaners = core_store::domains::bots::Cleaners::new(owners.into_iter().map(|owner| {
            let cleaner: Arc<dyn bots::Cleaner<PgWrite>> = if owner == bots::CleanupOwner::D14 {
                Arc::new(AttachmentCleaner(AttachmentLifecycle::new(self.clone())))
            } else {
                self.clone()
            };
            (owner, cleaner)
        }))?;
        Ok(domains::bots::Bots {
            protection,
            cipher: self.cipher.clone(),
            links: self.clone(),
            reads: self.clone(),
            objects: self.clone(),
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
pub(super) struct VaultSessions {
    pub links: Arc<Links>,
    pub shutdown: CancellationToken,
}
impl core_domain::domains::vault::Sessions for VaultSessions {
    fn verify<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
    ) -> Pending<'a, core_domain::domains::vault::SessionInfo> {
        Box::pin(async move {
            let session = owner(ctx)?;
            let call = Call {
                deadline: tokio::time::Instant::now() + Duration::from_secs(5),
                cancel: self.shutdown.child_token(),
            };
            self.links.auth.recheck(ctx, &call).await?;
            let mut read = self.links.store.read(ctx).await?;
            let login = read.verified_login(false, None).await?;
            let finance = read.is_finance_session(session).await?;
            call.check()?;
            Ok(core_domain::domains::vault::SessionInfo {
                finance,
                device: login
                    .client
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty()),
            })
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
        _: &'a sync::Selection,
        _: &'a sync::Client,
        section: sync::Section,
    ) -> Pending<'a, Value> {
        use sync::Section::*;
        Box::pin(async move {
            Ok(match section {
                Approvals => json!({"approvals":tx.pending_approvals().await?}),
                Work => {
                    json!({"routines":tx.routines().await?,"occurrences":tx.recent_occurrences().await?})
                }
                Roster => return Err(missing("D03 state / D06 D07 D22 roster")),
                Models => return Err(missing("D03 state / D15 model status")),
                Overview => return Err(missing("D03 state / D19 D20 D25 overview")),
                Owner => return Err(missing("D03 state / D02 owner")),
                Conversations | History => return Err(missing("D03 state / D07 history")),
                Tasks | Journal => return Err(missing("D03 state / D08 tasks")),
                Chat => return Err(missing("D03 state / D27 memory")),
                Settings => return Err(missing("D03 state / D17 connectors")),
            })
        })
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
        Box::pin(async move {
            let session = owner(tx.context())?.to_owned();
            if bot.is_some_and(|id| id != row.file.bot_id)
                || !tx.attachment_bot(&row.file.bot_id, false).await?
            {
                return Ok(false);
            }
            if let Some(message) = &row.message {
                let rows = tx
                    .message_attachments(&row.file.bot_id, std::slice::from_ref(message), true)
                    .await?;
                return Ok(rows.iter().any(|v| v.file.id == row.file.id));
            }
            if row.session == session {
                return Ok(true);
            }
            Err(missing("D14 references / D10 D25 D27"))
        })
    }
    fn retained<'a>(&'a self, _: &'a mut PgWrite, _: &'a files::Record) -> Pending<'a, bool> {
        Box::pin(async { Err(missing("D14 references / D10 D25 D27")) })
    }
    fn cli_bytes<'a>(&'a self, _: &'a mut PgWrite) -> Pending<'a, i64> {
        Box::pin(async { Err(missing("D14 attachments / D25 quota")) })
    }
    fn cli_object<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Err(missing("D14 objects / D25 quota")) })
    }
    fn tool<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<files::Tool>> {
        Box::pin(async { Err(missing("D14 tools / D08 runtime")) })
    }
    fn snapshot<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: Option<&'a str>,
        _: &'a str,
    ) -> Pending<'a, Option<files::Snapshot>> {
        Box::pin(async { Err(missing("D14 preview / D08 runtime")) })
    }
}
// D02 authorizes projected sessions and D06 owns model reassignment.
// Image operations use ModelEvents' fail-closed defaults until D08 is wired.
struct ModelEvents;
impl core_store::domains::identity::ModelEvents for ModelEvents {
    fn running<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Err(missing("D08 runtime / model usage")) })
    }
    fn changed<'a>(&'a self, _: &'a mut PgWrite, change: models::Change<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            if change.audit.is_some() {
                return Err(missing("D08 audit"));
            }
            if change.summary.is_some() {
                return Err(missing("D25 summaries"));
            }
            // D15 itself emits state in the same transaction.
            Ok(())
        })
    }
}
pub(super) fn not_connected<'a, T: Send + 'a>() -> Pending<'a, T> {
    Box::pin(async { Err(CoreError::MissingService) })
}

use core_store::{
    domains::attachments::{AttachmentLifecycle, AttachmentProgress},
    postgres::PgTx,
};
struct AttachmentCleaner(AttachmentLifecycle);
impl bots::Cleaner<PgWrite> for AttachmentCleaner {
    fn clean<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        page: bots::Cleanup<'a>,
    ) -> Pending<'a, bots::Page> {
        Box::pin(async move {
            Ok(bots::Page {
                next: self.0.clean(tx, page).await?,
            })
        })
    }
    fn verify<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        operation: &'a str,
        bot: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(self.0.verify(tx, operation, bot))
    }
}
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
impl bots::ReadLinks<PgRead> for Links {
    fn authorize_read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        _: bots::Action,
        _: Option<&'a str>,
    ) -> Pending<'a, bots::Access> {
        Box::pin(async move {
            owner(tx.context())?;
            let session = tx.context().session().ok_or(CoreError::Forbidden)?.clone();
            if !tx
                .check_projection(&session.id, session.version as i64, false)
                .await?
            {
                return Err(CoreError::Busy);
            }
            Ok(bots::Access {
                owner: true,
                platform: None,
                finance_bot: tx.session_finance_bot(&session.id).await?,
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
            owner(tx.context())?;
            let session = tx.context().session().ok_or(CoreError::Forbidden)?.clone();
            if !tx
                .check_projection(&session.id, session.version as i64, true)
                .await?
            {
                return Err(CoreError::Busy);
            }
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
                finance_bot: tx.session_finance_bot(&session.id).await?,
            })
        })
    }
    fn update<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        change: bots::Update<'a>,
    ) -> Pending<'a, ()> {
        // Reject inside the transaction. No profile or avatar can commit
        // without its mandatory audit and downstream updates.
        let dependency = match change {
            bots::Update::Audit { .. } => "D06 bots / D08 audit",
            bots::Update::Approval { .. } => "D06 bots / D09 approval and D08 audit",
            bots::Update::ProfileChanged
            | bots::Update::Created { .. }
            | bots::Update::Bootstrap => "D06 bots / D07 conversations and D08 audit",
            bots::Update::Archive | bots::Update::Retire { .. } => "D06 lifecycle / D08 D14",
        };
        Box::pin(async move { Err(missing(dependency)) })
    }
    fn approval_version<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, i64> {
        Box::pin(async move { Ok(tx.approval_mode(bot).await?.map_or(0, |(_, v)| v)) })
    }
    fn inspect<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bots::Impact> {
        not_connected()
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
