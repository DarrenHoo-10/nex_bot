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
async fn read(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    uri: Uri,
    LegacyQuery(q): LegacyQuery<History>,
) -> std::result::Result<Response, ApiError> {
    user(&ctx)?;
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
        "/api/agents/messages" => tx.chat_messages(q, &*state.service::<Links>()?.0).await?,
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
            tx.search_chat(&q.q, q.before.as_deref(), &*state.service::<Links>()?.0)
                .await?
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
    if uri.path() == "/api/agents/messages/forward" && data["groupId"].is_null() {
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
    tx.lock_workflow().await?;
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
            tx.lock_inbox(bot()?).await?;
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
    tx.lock_inbox(bot).await?;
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
            tx.lock_workflow().await?;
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
