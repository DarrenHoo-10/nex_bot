pub mod apns;
mod events;
mod push;
use crate::http::{self, ApiError, AppState, LegacyQuery, Required, Route, Timeout, jobs, legacy};
use axum::{
    extract::State,
    response::Response,
    routing::{get, post},
};
use core_domain::{
    CoreError, access::WorkspaceContext, domains::sync_push::*, legacy_crypto::WorkspaceCipher,
    legacy_digest::hash, ports::Call,
};
use core_store::{Store, WriteTx, postgres::PgRead};
use core_wire::{domains::sync_push::Query, public::LegacyResponse};
pub use events::Streams;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub struct Sync {
    pub workspace_core_id: String,
    pub access: Arc<dyn Access>,
    pub projection: Arc<dyn Projection<PgRead>>,
    pub streams: Streams,
    pub push: Option<Push>,
}
pub struct Push {
    pub topic: Option<String>,
    pub cipher: WorkspaceCipher,
    pub directory: Arc<dyn Directory>,
    pub provider: Arc<dyn Notifications>,
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/state", Timeout::Normal, || get(state)),
    Route::new("/api/events", Timeout::Stream, || get(events::open)),
    Route::new("/api/client/push/register", Timeout::Normal, || {
        post(push::register)
    })
    .csrf(http::Csrf::Json("仅限本人登录的客户端")),
    Route::new("/api/client/push/unregister", Timeout::Normal, || {
        post(push::register)
    })
    .csrf(http::Csrf::Json("仅限本人登录的客户端")),
];
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: "sync.prune",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &["sync.prune"],
        run: |run| {
            Box::pin(async move {
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                tx.lock_workflow().await?;
                let more = tx.prune_sync().await?;
                tx.commit().await?;
                Ok(Some(
                    tokio::time::Instant::now()
                        + if more {
                            Duration::ZERO
                        } else {
                            Duration::from_secs(15)
                        },
                ))
            })
        },
    },
    jobs::Job {
        name: "push.send",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[
            "push.send",
            core_store::postgres::topics::PUSH,
            core_store::postgres::topics::OUTBOX,
        ],
        run: |run| Box::pin(push::dispatch(run)),
    },
];

async fn bootstrap(sync: &Sync, tx: &mut PgRead, q: &mut Query) -> core_domain::Result<()> {
    if (!q.bot.is_empty() || !q.bot_id.is_empty())
        && sync.projection.deleted(tx, &q.bot, &q.bot_id).await?
    {
        q.bot.clear();
        q.bot_id.clear();
        q.conversation_id.clear()
    }
    Ok(())
}
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}
async fn state(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    LegacyQuery(mut q): LegacyQuery<Query>,
    headers: axum::http::HeaderMap,
) -> Result<Response, ApiError> {
    let id = session(&ctx)?;
    let sync = app.service::<Sync>()?;
    let origin = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .and_then(|host| sync.projection.origin_for(host))
        .ok_or(CoreError::Forbidden)?;
    let client = sync.access.verify(&ctx, "", "", &call).await?;
    // Capture before reading projections, so a racing memory update always
    // yields a later revision than any data that might predate it.
    let live = *sync.streams.changes(ctx.wid()).borrow();
    let mut tx = app.store()?.read(&ctx).await?;
    bootstrap(&sync, &mut tx, &mut q).await?;
    let selection = Selection::new(&q)?;
    let mut out = serde_json::Map::new();
    for section in selection.sections(client.owner) {
        let fields = sync
            .projection
            .read(&mut tx, &selection, &client, section)
            .await?;
        section.merge(&mut out, fields)?;
    }
    out.insert("address".into(), json!(origin));
    let mut body = Value::Object(out);
    selection.filter(&mut body);
    if selection.view == View::Workspace {
        body["view"] = json!("workspace");
        body["conversations"] = json!([]);
        if !selection.settings {
            body["devices"] = json!([])
        }
        if !selection.tasks {
            body["tasks"] = json!([])
        }
        if !selection.approvals {
            body["approvals"] = json!([])
        }
        if !selection.work {
            body["routines"] = json!([]);
            body["occurrences"] = json!([])
        }
        if !selection.chat {
            for key in [
                "memories",
                "delegations",
                "plans",
                "jobHistoryBotIds",
                "jobs",
            ] {
                body[key] = json!([])
            }
        }
    } else if selection.view == View::Summary {
        body["view"] = json!("summary")
    }
    if selection.view != View::Full {
        if let Some(rows) = body["memories"].as_array_mut() {
            for row in rows {
                if let Some(obj) = row.as_object_mut() {
                    obj.remove("content");
                }
            }
        }
        if let Some(obj) = body.as_object_mut() {
            obj.remove("journal");
        }
    }
    let at = now_ms();
    if client.owner
        && client.device_id.is_some()
        && let Some(topic) = sync.push.as_ref().and_then(|p| p.topic.as_ref())
    {
        let status = tx.push_status(id, topic, at).await?;
        body["apnsTopic"] = json!(topic);
        body["apnsRegistered"] = json!(status.is_some());
        if status == Some(true) {
            body["apnsDeliveryIssue"] = json!(true)
        }
    }
    let mut snapshot = tx
        .sync_head(&app.config()?.core_id, &sync.workspace_core_id, at)
        .await?
        .snapshot;
    snapshot.revision = snapshot.revision.saturating_add(live);
    body["sync"] = json!(snapshot);
    body["memoryEngine"] =
        json!({"provider":"native","status":"not_installed","revision":"native"});
    body["runtime"] = json!("Pi 1.0.4");
    Ok(ok(body))
}
#[cfg(test)]
pub(crate) mod tests;
