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
fn unavailable<'a, T: Send + 'a>(reason: &'static str) -> Pending<'a, T> {
    Box::pin(async move { Err(missing(reason)) })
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
        domains::models::Models::new(self.cipher.clone(), self.clone(), true)
    }
    pub fn bots(self: &Arc<Self>) -> domains::bots::Bots {
        domains::bots::Bots {
            cipher: self.cipher.clone(),
            links: self.clone(),
            objects: self.clone(),
        }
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
impl sync::Access for Links {
    fn verify<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        bot: &'a str,
        conversation: &'a str,
        call: &'a Call,
    ) -> Pending<'a, sync::Client> {
        Box::pin(async move {
            owner(ctx)?;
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
            Ok(sync::Client {
                owner: true,
                user_id: "local-owner".into(),
                workspace_id: "personal".into(),
                device_id: None,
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
    fn dimensions<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
    ) -> Pending<'a, Option<(u32, u32)>> {
        Box::pin(async move {
            tx.check_avatar(id).await?;
            let (_, bytes) = tx.avatar_bytes(&self.cipher, id).await?;
            let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .map_err(|_| CoreError::Invalid)?;
            reader
                .into_dimensions()
                .map(Some)
                .map_err(|_| CoreError::Invalid)
        })
    }
    fn remove_unused<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, ()> {
        Box::pin(async move { tx.drop_avatar(id, None).await })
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
            Err(missing("D14 attachments / D10 D27 references"))
        })
    }
    fn retained<'a>(&'a self, _: &'a mut PgWrite, _: &'a files::Record) -> Pending<'a, bool> {
        unavailable("D14 / D10 D27 retention")
    }
    fn cli_bytes<'a>(&'a self, _: &'a mut PgWrite) -> Pending<'a, i64> {
        unavailable("D14 / D25 quota")
    }
    fn cli_object<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        unavailable("D14 / D25 objects")
    }
    fn tool<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<files::Tool>> {
        unavailable("D14 / D08 tools")
    }
    fn snapshot<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: Option<&'a str>,
        _: &'a str,
    ) -> Pending<'a, Option<files::Snapshot>> {
        unavailable("D14 / D08 snapshots")
    }
}
impl models::Links<PgWrite, PgRead> for Links {
    fn authorize_read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: Option<&'a str>,
    ) -> Pending<'a, models::Account> {
        Box::pin(async move {
            owner(tx.context())?;
            if let Some(id) = bot {
                tx.check_selected_bot(id).await?;
            }
            Ok(models::Account {
                owner: true,
                network: models::network::Network::Public { exceptions: vec![] },
            })
        })
    }
    fn authorize<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: Option<&'a str>,
    ) -> Pending<'a, models::Account> {
        unavailable("D15 / D02 authorization")
    }
    fn running<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        unavailable("D08 runtime")
    }
    fn reassign<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: Option<&'a str>,
        _: Option<&'a str>,
    ) -> Pending<'a, ()> {
        unavailable("D06 reassign")
    }
    fn changed<'a>(&'a self, _: &'a mut PgWrite, _: models::Change<'a>) -> Pending<'a, ()> {
        unavailable("D08 audit")
    }
}
impl bots::Links<PgWrite> for Links {
    fn authorize<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: bots::Action,
        _: Option<&'a str>,
    ) -> Pending<'a, bots::Access> {
        unavailable("D06 / D02 authorization")
    }
    fn update<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: bots::Update<'a>,
    ) -> Pending<'a, ()> {
        unavailable("D06 / D08 audit")
    }
    fn approval_version<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, i64> {
        Box::pin(async move { Ok(tx.approval_mode(bot).await?.map_or(0, |(_, v)| v)) })
    }
    fn inspect<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bots::Impact> {
        unavailable("D06 lifecycle")
    }
    fn clean<'a>(&'a self, _: &'a mut PgWrite, _: bots::Cleanup<'a>) -> Pending<'a, bots::Page> {
        unavailable("D06 lifecycle")
    }
    fn reserve_object<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, bool> {
        unavailable("D14 object reservation")
    }
}
impl bots::Objects for Links {
    fn delete<'a>(&'a self, _: &'a str, _: &'a str) -> Pending<'a, bots::Deleted> {
        unavailable("D14 object deletion")
    }
}
