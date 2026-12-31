//! D07 W endpoints. Other domains inject scoped operations at composition.
use crate::http::{
    self, ApiError, AppState, LegacyJson, LegacyQuery, Required, Route, Timeout, jobs, legacy,
};
use axum::{
    extract::State,
    http::Uri,
    response::Response,
    routing::{get, post},
};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    domains::conversations::*,
};
use core_store::{
    Store, WriteTx,
    domains::conversations::{DUE, Services, Submission},
    postgres::PgWrite,
};
use core_wire::{
    domains::conversations::{History, Topic},
    public::LegacyResponse,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub struct Links(pub Arc<Services>);
pub const ROUTES: &[Route] = &[
    Route::new("/api/agents/context", Timeout::Normal, || get(read)),
    Route::new("/api/agents/messages", Timeout::Normal, || get(read)),
    Route::new("/api/agents/messages/destinations", Timeout::Normal, || {
        get(read)
    }),
    Route::new("/api/agents/search", Timeout::Normal, || get(read)),
    Route::new("/api/agents/tasks", Timeout::Normal, || get(read)),
    Route::new("/api/agents/topics", Timeout::Normal, || get(read)),
    Route::new("/api/messages", Timeout::Normal, || get(read)),
    Route::new("/api/agents/cancel", Timeout::Normal, || post(write)),
    Route::new("/api/agents/delete-topic", Timeout::Normal, || post(write)),
    Route::new("/api/agents/edit", Timeout::Normal, || post(write)),
    Route::new("/api/agents/input", Timeout::Normal, || post(write)),
    Route::new("/api/agents/messages/delete", Timeout::Normal, || {
        post(write)
    }),
    Route::new("/api/agents/messages/export", Timeout::Normal, || {
        post(export)
    })
    .authenticate_only(),
    Route::new("/api/agents/messages/forward", Timeout::Normal, || {
        post(write)
    }),
    Route::new("/api/agents/messages/image/delete", Timeout::Normal, || {
        post(write)
    }),
    Route::new("/api/agents/read", Timeout::Normal, || post(write)),
    Route::new("/api/agents/client-timing", Timeout::Normal, || post(write)),
    Route::new("/api/agents/retry", Timeout::Normal, || post(write)),
    Route::new("/api/agents/stop-all", Timeout::Normal, || post(write)),
    Route::new("/api/agents/topic", Timeout::Normal, || post(write)),
    Route::new("/api/conversations", Timeout::Normal, || post(write)),
    Route::new("/api/input", Timeout::Normal, || post(write))
        .errors(http::errors::conversation_input),
    Route::new("/api/history/search", Timeout::Normal, || post(history)).authenticate_only(),
];

fn required<'a>(body: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    text(body[key].as_str().unwrap_or_default(), max)
}
fn owner_only(ctx: &WorkspaceContext, why: &'static str) -> Result<()> {
    if user(ctx)? != "local-owner" {
        return Err(error(403, why));
    }
    Ok(())
}
fn apply_live_revision(body: &mut Value, live: i64) {
    if let Some(rev) = body
        .get_mut("sync")
        .and_then(|sync| sync.get_mut("revision"))
        && let Some(base) = rev.as_i64()
    {
        *rev = json!(base.saturating_add(live));
    }
}
async fn read(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    uri: Uri,
    LegacyQuery(q): LegacyQuery<History>,
) -> std::result::Result<Response, ApiError> {
    user(&ctx)?;
    // Capture the workspace live revision before opening the REPEATABLE READ
    // snapshot (matching `/api/state` and `/api/events`), so a later in-memory
    // bump cannot tag an older database snapshot with a newer revision.
    let live = match uri.path() {
        "/api/agents/messages" | "/api/agents/search" => state
            .optional_service::<crate::domains::sync_push::Sync>()
            .map(|sync| sync.streams.live_revision(ctx.wid()))
            .unwrap_or(0),
        _ => 0,
    };
    let mut tx = state.store()?.read(&ctx).await?;
    let bot = || text(&q.bot, 100);
    let topic = q
        .conversation_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|v| text(v, 100))
        .transpose()?;
    let body = match uri.path() {
        "/api/messages" => {
            let conv = text(&q.conversation, 100)?;
            if state
                .service::<Links>()?
                .0
                .group_execution(&mut tx, conv)
                .await?
            {
                return Err(error(404, "会话不存在").into());
            }
            tx.transcript(conv).await?
        }
        "/api/agents/messages" => {
            let mut page = tx.chat_messages(q, &*state.service::<Links>()?.0).await?;
            apply_live_revision(&mut page, live);
            page
        }
        "/api/agents/topics" => {
            tx.topics(bot()?, q.view.as_deref() == Some("compact"), topic)
                .await?
        }
        "/api/agents/tasks" => {
            tx.topic_tasks(bot()?, text(topic.unwrap_or_default(), 100)?)
                .await?
        }
        "/api/agents/context" => {
            tx.context_usage(bot()?, topic, &*state.service::<Links>()?.0)
                .await?
        }
        "/api/agents/search" => {
            owner_only(&ctx, "此账号没有搜索会话的权限")?;
            let mut page = tx
                .search_chat(&q.q, q.before.as_deref(), &*state.service::<Links>()?.0)
                .await?;
            apply_live_revision(&mut page, live);
            page
        }
        "/api/agents/messages/destinations" => {
            owner_only(&ctx, "无权转发聊天记录")?;
            tx.destinations(&*state.service::<Links>()?.0).await?
        }
        _ => return Err(CoreError::NotFound.into()),
    };
    Ok(legacy(LegacyResponse { status: 200, body }))
}

async fn history(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    data: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    let body = state
        .store()?
        .read(&ctx)
        .await?
        .search_history(
            required(&data.value, "botId", 100)?,
            required(&data.value, "query", 200)?,
            &*state.service::<Links>()?.0,
        )
        .await?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}

async fn export(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    data: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    owner_only(&ctx, "无权操作聊天记录")?;
    let selection =
        serde_json::from_value(data.value).map_err(|_| invalid("请选择 1 至 500 条消息"))?;
    let body = state
        .store()?
        .read(&ctx)
        .await?
        .export_messages(selection, &*state.service::<Links>()?.0)
        .await?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}

async fn write(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(call): Required<core_domain::ports::Call>,
    uri: Uri,
    data: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    user(&ctx)?;
    let session = &ctx.session().ok_or(CoreError::Unauthorized)?.id;
    let data = data.value;
    let mut remote = Vec::new();
    let mut snapshot = None;
    if uri.path() == "/api/agents/messages/forward" {
        owner_only(&ctx, "无权操作聊天记录")?;
        let selection =
            serde_json::from_value(data.clone()).map_err(|_| invalid("请选择 1 至 500 条消息"))?;
        let descriptors = state
            .store()?
            .read(&ctx)
            .await?
            .forward_objects(selection)
            .await?;
        if let Some(mut batch) = descriptors {
            let files = state.service::<crate::domains::attachments::Files>()?;
            for (id, key, digest, size) in std::mem::take(&mut batch.objects) {
                call.check()?;
                let limit = crate::domains::attachments::ciphertext_bound(size);
                let ciphertext = tokio::select! {
                    _=call.cancel.cancelled()=>return Err(CoreError::Busy.into()),
                    _=tokio::time::sleep_until(call.deadline)=>return Err(CoreError::Timeout.into()),
                    result=files.read_object_limited(&id,&key,&digest,limit)=>result?,
                };
                remote.push((id, key, digest, ciphertext));
            }
            files.auth.recheck(&ctx, &call).await?;
            snapshot = Some(batch);
        }
    }
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    if let Some(batch) = snapshot {
        tx.recheck_forward(batch).await?;
    }
    for (id, key, digest, ciphertext) in remote {
        tx.stage_forward_object(id, key, digest, ciphertext)?;
    }
    let bot = || required(&data, "botId", 100);
    let conv = || required(&data, "conversationId", 100);
    let client = || required(&data, "clientId", 200);
    let hooks = state.service::<Links>()?;
    let hooks = &*hooks.0;
    let (status, body) = match uri.path() {
        "/api/conversations" => (
            200,
            json!({"id":tx.open_conversation(bot()?,"新对话").await?}),
        ),
        "/api/input" => {
            let client_id = data["clientId"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let task = tx
                .accept_chat(
                    conv()?,
                    required(&data, "text", 32000)?,
                    &client_id,
                    session,
                    None,
                    hooks,
                )
                .await?;
            (202, json!({"taskId":task}))
        }
        "/api/agents/input" => (202, input(&mut tx, &data, session, hooks).await?),
        "/api/agents/read" => {
            let seq = data["seq"]
                .as_i64()
                .or_else(|| data["seq"].as_str()?.parse().ok())
                .ok_or_else(|| invalid("读取位置无效"))?;
            tx.mark_read(
                bot()?,
                data["conversationId"]
                    .as_str()
                    .map(|s| text(s, 100))
                    .transpose()?,
                seq,
            )
            .await?;
            (200, json!({"ok":true}))
        }
        "/api/agents/client-timing" => {
            let first_visible_ms = data["firstVisibleMs"]
                .as_i64()
                .or_else(|| data["firstVisibleMs"].as_f64().filter(|v| v.is_finite()).map(|v| v.round() as i64))
                .ok_or_else(|| invalid("客户端耗时样本无效"))?;
            let platform = data["platform"].as_str().unwrap_or("web");
            let recorded = tx
                .record_client_first_visible(
                    bot()?,
                    required(&data, "taskId", 100)?,
                    first_visible_ms,
                    platform,
                )
                .await?;
            (200, json!({"ok": true, "recorded": recorded}))
        }
        "/api/agents/retry" => (
            202,
            json!(
                tx.retry_topic(
                    bot()?,
                    conv()?,
                    required(&data, "taskId", 100)?,
                    client()?,
                    session,
                    hooks
                )
                .await?
            ),
        ),
        "/api/agents/edit" => {
            let s = Submission {
                bot: bot()?,
                client: client()?,
                session,
                content: required(&data, "text", 32000)?,
                options: Topic::default(),
                queued_model: None,
            };
            (
                202,
                json!(
                    tx.edit_queued(conv()?, required(&data, "messageId", 100)?, s, hooks)
                        .await?
                ),
            )
        }
        "/api/agents/cancel" => (
            200,
            tx.stop_chat(
                bot()?,
                Some(conv()?),
                data["messageId"]
                    .as_str()
                    .map(|s| text(s, 100))
                    .transpose()?,
                hooks,
            )
            .await?,
        ),
        "/api/agents/stop-all" => (200, tx.stop_chat(bot()?, None, None, hooks).await?),
        "/api/agents/topic" => (200, json!({"marked":tx.new_episode(bot()?,hooks).await?})),
        "/api/agents/delete-topic" => (200, tx.delete_topic(bot()?, conv()?, hooks).await?),
        "/api/agents/messages/image/delete" => {
            tx.authorize_inbox(bot()?).await?;
            (
                200,
                hooks
                    .remove_image(
                        &mut tx,
                        bot()?,
                        required(&data, "messageId", 100)?,
                        required(&data, "attachmentId", 100)?,
                    )
                    .await?,
            )
        }
        path if path.starts_with("/api/agents/messages/") => {
            owner_only(&ctx, "无权操作聊天记录")?;
            let action = path.rsplit('/').next().ok_or(CoreError::Invalid)?;
            let s = serde_json::from_value(data).map_err(|_| invalid("请选择 1 至 500 条消息"))?;
            (
                if action == "delete" { 202 } else { 200 },
                tx.message_action(action, s, hooks).await?,
            )
        }
        _ => return Err(CoreError::NotFound.into()),
    };
    tx.commit().await?;
    Ok(legacy(LegacyResponse { status, body }))
}

async fn input(tx: &mut PgWrite, data: &Value, session: &str, hooks: &Services) -> Result<Value> {
    let bot = required(data, "botId", 100)?;
    let client = required(data, "clientId", 200)?;
    if data.get("newConversation").is_some_and(|v| !v.is_boolean())
        || data.get("conversationId").is_some_and(|v| !v.is_string())
        || data.get("sourceContext").is_some_and(|v| !v.is_object())
    {
        return Err(invalid("话题参数无效"));
    }
    let files: Vec<String> = if data["attachments"].is_null() {
        Vec::new()
    } else {
        serde_json::from_value(data["attachments"].clone()).map_err(|_| invalid("附件无效"))?
    };
    if data.get("askAction").is_some() || data.get("askId").is_some() {
        let action = data["askAction"].as_str().unwrap_or_default();
        if !matches!(action, "discuss" | "skip")
            || data["newConversation"] == true
            || data.get("conversationId").is_some()
            || !files.is_empty()
        {
            return Err(invalid("提问选项无效"));
        }
        return tx
            .answer_ask(
                bot,
                required(data, "askId", 100)?,
                action,
                client,
                session,
                hooks,
            )
            .await;
    }
    if !files.is_empty() {
        tx.authorize_inbox(bot).await?;
    }
    let links = hooks.references(tx, bot, &files).await?;
    let mut content = data["text"].as_str().unwrap_or_default().trim().to_owned();
    if !links.is_empty() {
        content.push_str("\n\n");
        content.push_str(&links)
    }
    let options = Topic {
        new_conversation: data["newConversation"] == true,
        conversation_id: data["conversationId"].as_str().map(String::from),
        source_context: data["sourceContext"].as_object().cloned(),
        audience: data["audience"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from),
        model_selection: None,
    };
    let sent = tx
        .send_chat(
            Submission {
                bot,
                client,
                session,
                content: &content,
                options,
                queued_model: None,
            },
            hooks,
        )
        .await?;
    if !files.is_empty() {
        hooks
            .change(
                tx,
                Change::BindFiles {
                    bot,
                    client,
                    ids: &files,
                },
            )
            .await?;
    }
    Ok(json!(sent))
}

pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: DUE,
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Cancel,
    wake_topics: &[DUE],
    run: |run| {
        Box::pin(async move {
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            let moved = tx.drain_chat(&*run.state.service::<Links>()?.0).await?;
            tx.commit().await?;
            // Keep cleanup on a separate short lease from message admission.
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            let cleaned = tx.drain_erasure().await?;
            tx.commit().await?;
            Ok(Some(
                tokio::time::Instant::now()
                    + if moved || cleaned {
                        Duration::ZERO
                    } else {
                        Duration::from_secs(30)
                    },
            ))
        })
    },
}];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::sync_push::{ROUTES as SYNC_ROUTES, Streams, Sync as SyncService};
    use axum::{
        body::{Body, to_bytes},
        http::{Request as HttpRequest, StatusCode},
    };
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
        domains::{
            conversations::{BotModel, Change, Hooks, Pending as ChatPending},
            sync_push::{
                Access, Client, Pending as SyncPending, Projection, Section,
                Selection as SyncSelection,
            },
        },
        ports::{Authorize, Call},
    };
    use core_store::{
        domains::conversations::fixture::Local,
        postgres::{
            PgRead,
            fixture::{Database, call, isolated},
        },
    };
    use core_wire::{
        domains::conversations::{Selection, Sent},
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;
    use tower::ServiceExt;

    struct OwnerVerifier(Uuid);
    impl GrantVerifier for OwnerVerifier {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::User("local-owner".into()),
                Default::default(),
                1,
                Some(Session {
                    id: "owner-session".into(),
                    version: 1,
                }),
            ))
        }
    }

    struct FixedAuth(WorkspaceContext);
    impl http::RequestAuth for FixedAuth {
        fn authorize<'a>(
            &'a self,
            _: RouteId,
            _: &'a axum::http::request::Parts,
            _: &'a Call,
        ) -> SyncPending<'a, WorkspaceContext> {
            let ctx = self.0.clone();
            Box::pin(async move { Ok(ctx) })
        }
    }

    struct DummySync;
    impl Access for DummySync {
        fn verify<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> SyncPending<'a, Client> {
            Box::pin(async {
                Ok(Client {
                    owner: true,
                    user_id: "local-owner".into(),
                    workspace_id: "personal".into(),
                    device_id: None,
                })
            })
        }
    }

    impl Projection<PgRead> for DummySync {
        fn origin_for(&self, _: &str) -> Option<String> {
            Some("http://127.0.0.1".into())
        }
        fn deleted<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: &'a str,
            _: &'a str,
        ) -> SyncPending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn read<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: &'a SyncSelection,
            _: &'a Client,
            section: Section,
        ) -> SyncPending<'a, Value> {
            Box::pin(async move {
                let mut map = serde_json::Map::new();
                for &name in section.fields() {
                    let value = match name {
                        "hostDeviceId" | "dataDir" => json!(""),
                        "workspaceAdmin" | "lanEnabled" => json!(false),
                        "historySeq" => json!(0_u64),
                        "cliAgents"
                        | "config"
                        | "modelStatus"
                        | "modelStatusDefault"
                        | "modelVisibility"
                        | "imageModelSelection"
                        | "feishu"
                        | "wecom"
                        | "node"
                        | "todoSummary"
                        | "userAvatar" => json!({}),
                        _ => json!([]),
                    };
                    map.insert(name.into(), value);
                }
                Ok(Value::Object(map))
            })
        }
    }

    struct SyncTestHooks {
        local: Local,
        pause_sync: AtomicBool,
        sync_entered: Notify,
        sync_release: Notify,
    }

    impl SyncTestHooks {
        fn new() -> Self {
            Self {
                local: Local,
                pause_sync: AtomicBool::new(false),
                sync_entered: Notify::new(),
                sync_release: Notify::new(),
            }
        }
    }

    impl Hooks<PgRead, PgWrite> for SyncTestHooks {
        fn selection<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> ChatPending<'a, Value> {
            self.local.selection(tx, bot)
        }
        fn model<'a>(
            &'a self,
            tx: &'a mut PgRead,
            bot: &'a str,
        ) -> ChatPending<'a, Option<BotModel>> {
            self.local.model(tx, bot)
        }
        fn sync<'a>(&'a self, tx: &'a mut PgRead) -> ChatPending<'a, Value> {
            Box::pin(async move {
                if self.pause_sync.swap(false, Ordering::SeqCst) {
                    self.sync_entered.notify_one();
                    self.sync_release.notified().await;
                }
                Ok(json!(
                    tx.sync_head("public", "personal", now()).await?.snapshot
                ))
            })
        }
        fn references<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            bot: &'a str,
            ids: &'a [String],
        ) -> ChatPending<'a, String> {
            self.local.references(tx, bot, ids)
        }
        fn change<'a>(&'a self, tx: &'a mut PgWrite, change: Change<'a>) -> ChatPending<'a, ()> {
            self.local.change(tx, change)
        }
        fn destinations<'a>(&'a self, tx: &'a mut PgRead) -> ChatPending<'a, Vec<Value>> {
            self.local.destinations(tx)
        }
        fn episode<'a>(
            &'a self,
            tx: &'a mut PgRead,
            bot: &'a str,
            id: &'a str,
        ) -> ChatPending<'a, Option<Value>> {
            self.local.episode(tx, bot, id)
        }
        fn mark_topic<'a>(&'a self, tx: &'a mut PgWrite, conv: &'a str) -> ChatPending<'a, bool> {
            self.local.mark_topic(tx, conv)
        }
        fn remove_topic<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            bot: &'a str,
            conv: &'a str,
        ) -> ChatPending<'a, Value> {
            self.local.remove_topic(tx, bot, conv)
        }
        fn remove_image<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            bot: &'a str,
            message: &'a str,
            attachment: &'a str,
        ) -> ChatPending<'a, Value> {
            self.local.remove_image(tx, bot, message, attachment)
        }
        fn group_execution<'a>(
            &'a self,
            tx: &'a mut PgRead,
            conv: &'a str,
        ) -> ChatPending<'a, bool> {
            self.local.group_execution(tx, conv)
        }
        fn external<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> ChatPending<'a, bool> {
            self.local.external(tx, bot)
        }
        fn external_input<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            bot: &'a str,
            content: &'a str,
            client: &'a str,
        ) -> ChatPending<'a, Sent> {
            self.local.external_input(tx, bot, content, client)
        }
        fn export_group<'a>(
            &'a self,
            tx: &'a mut PgRead,
            selection: &'a Selection,
        ) -> ChatPending<'a, Value> {
            self.local.export_group(tx, selection)
        }
        fn groups<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            action: &'a str,
            selection: &'a Selection,
        ) -> ChatPending<'a, Value> {
            self.local.groups(tx, action, selection)
        }
        fn copy_files<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            target: &'a str,
            entries: &'a mut [(String, String)],
        ) -> ChatPending<'a, ()> {
            self.local.copy_files(tx, target, entries)
        }
    }

    async fn owner_ctx(wid: Uuid) -> WorkspaceContext {
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid,
            target: Target::Workspace,
            route: "GET /api/agents/messages".into(),
            session_id: Some("owner-session".into()),
            session_version: Some(1),
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "chat-sync-test".into(),
        })
        .unwrap();
        OwnerVerifier(wid)
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"test",
                },
                "GET",
                RouteId("/api/agents/messages"),
                &call(),
            )
            .await
            .unwrap()
    }

    async fn fetch_json(app: &axum::Router, uri: &str) -> Value {
        let req = HttpRequest::builder()
            .method("GET")
            .uri(uri)
            .header("host", "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "GET {uri}");
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn live_revision_applies_saturating_addition_and_workspace_isolation() {
        let streams = Streams::default();
        let wid_a = Uuid::new_v4();
        let wid_b = Uuid::new_v4();
        assert_eq!(streams.live_revision(wid_a), 0);
        streams.notify_change(wid_b);
        assert_eq!(streams.live_revision(wid_a), 0);
        assert_eq!(streams.live_revision(wid_b), 1);
        streams.notify_change(wid_a);
        streams.notify_change(wid_a);
        assert_eq!(streams.live_revision(wid_a), 2);
        assert_eq!(streams.live_revision(wid_b), 1);

        let mut body = json!({"sync":{"revision":10}});
        apply_live_revision(&mut body, streams.live_revision(wid_a));
        assert_eq!(body["sync"]["revision"], 12);

        let mut max_body = json!({"sync":{"revision":i64::MAX - 1}});
        apply_live_revision(&mut max_body, 5);
        assert_eq!(max_body["sync"]["revision"], i64::MAX);
    }

    #[tokio::test]
    async fn messages_and_search_sync_revision_matches_state_live_and_preserves_snapshot_order() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let owner = owner_ctx(db.wid).await;
            let fence = owner.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &owner,
                &fence,
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,created_at)
                   VALUES(app.current_wid(),'c','b','local-owner','open',1);
                 INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id)
                   VALUES(app.current_wid(),'b','local-owner','personal');
                 INSERT INTO app.message(wid,id,bot_id,workspace_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
                   VALUES(app.current_wid(),'m1','b','personal','local-owner',1,'user','message','m1','hello needle',100,'c');",
            )
            .await;

            let hooks = Arc::new(SyncTestHooks::new());
            let sync = Arc::new(SyncService {
                workspace_core_id: "personal".into(),
                access: Arc::new(DummySync),
                projection: Arc::new(DummySync),
                streams: Streams::default(),
                push: None,
            });
            let state = AppState::new(
                Default::default(),
                http::Config {
                    core_id: "public".into(),
                    now: std::time::SystemTime::now,
                },
                store.clone(),
                Arc::new(FixedAuth(owner.clone())),
            )
            .with_service_arc(sync.clone())
            .with_service(Links(hooks.clone()));
            let app = http::router(&[ROUTES, SYNC_ROUTES], state);

            // Unrelated workspace notifications must not alter this workspace's revision.
            let base_state = fetch_json(&app, "/api/state?view=summary").await;
            let base_rev = base_state["sync"]["revision"].as_i64().unwrap();
            sync.streams.notify_change(Uuid::new_v4());
            assert_eq!(
                fetch_json(&app, "/api/agents/messages?bot=b").await["sync"]["revision"],
                base_rev
            );
            assert_eq!(
                fetch_json(&app, "/api/agents/search?q=needle").await["sync"]["revision"],
                base_rev
            );

            // Advance live revision for this workspace and verify parity across state, messages, and search.
            for _ in 0..3 {
                sync.streams.notify_change(db.wid);
            }
            let state_live = fetch_json(&app, "/api/state?view=summary").await;
            let messages_live = fetch_json(
                &app,
                &format!(
                    "/api/agents/messages?bot=b&view=window&before={MAX_SEQ}&at=1000"
                ),
            )
            .await;
            let search_live = fetch_json(&app, "/api/agents/search?q=needle").await;

            let expected_rev = base_rev + 3;
            assert_eq!(state_live["sync"]["revision"], expected_rev);
            assert_eq!(messages_live["sync"]["revision"], expected_rev);
            assert_eq!(search_live["sync"]["revision"], expected_rev);
            assert_eq!(messages_live["sync"]["cursor"], state_live["sync"]["cursor"]);
            assert_eq!(messages_live["sync"]["bootId"], state_live["sync"]["bootId"]);
            assert_eq!(search_live["sync"]["cursor"], state_live["sync"]["cursor"]);
            assert_eq!(search_live["sync"]["bootId"], state_live["sync"]["bootId"]);
            assert_eq!(messages_live["messages"].as_array().unwrap().len(), 1);
            assert_eq!(search_live["results"].as_array().unwrap().len(), 1);

            // Snapshot ordering: a live bump + DB write that happen AFTER the read
            // transaction starts must NOT tag the earlier snapshot with a newer revision.
            hooks.pause_sync.store(true, Ordering::SeqCst);
            let paused_app = app.clone();
            let paused_req = tokio::spawn(async move {
                fetch_json(&paused_app, "/api/agents/messages?bot=b").await
            });
            tokio::time::timeout(Duration::from_secs(5), hooks.sync_entered.notified())
                .await
                .expect("messages read entered hooks.sync");

            db.seed(
                &store,
                &owner,
                &fence,
                "INSERT INTO app.message(wid,id,bot_id,workspace_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id)
                   VALUES(app.current_wid(),'m2','b','personal','local-owner',2,'user','message','m2','second needle',200,'c');
                 UPDATE app.sync_head SET cursor_value=cursor_value+1,revision=revision+1 WHERE wid=app.current_wid();",
            )
            .await;
            sync.streams.notify_change(db.wid);
            sync.streams.notify_change(db.wid);
            hooks.sync_release.notify_one();

            let paused_page = tokio::time::timeout(Duration::from_secs(5), paused_req)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                paused_page["messages"].as_array().unwrap().len(),
                1,
                "paused snapshot must still see only m1"
            );
            assert_eq!(
                paused_page["sync"]["revision"], expected_rev,
                "paused snapshot must keep pre-snapshot live revision, not the newer live bump"
            );
            assert_eq!(paused_page["sync"]["cursor"], state_live["sync"]["cursor"]);

            // Subsequent reads see both m2 and the latest combined revision.
            let fresh_state = fetch_json(&app, "/api/state?view=summary").await;
            let fresh_messages = fetch_json(&app, "/api/agents/messages?bot=b").await;
            let fresh_search = fetch_json(&app, "/api/agents/search?q=needle").await;
            let fresh_rev = fresh_state["sync"]["revision"].as_i64().unwrap();
            assert!(fresh_rev > expected_rev);
            assert_eq!(fresh_messages["sync"]["revision"], fresh_rev);
            assert_eq!(fresh_search["sync"]["revision"], fresh_rev);
            assert_eq!(fresh_messages["messages"].as_array().unwrap().len(), 2);
            assert_eq!(fresh_search["results"].as_array().unwrap().len(), 2);
        })
        .await;
    }
}
