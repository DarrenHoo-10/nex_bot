use crate::http::{
    self, ApiError, AppState, LegacyJson, Required, Route, StreamContext, Timeout, jobs, legacy,
};
use axum::{
    extract::{
        State,
        ws::{Message, WebSocketUpgrade},
    },
    response::Response,
    routing::{get, post},
};
use core_domain::access::{RequestHash, WorkspaceContext, WriteFence};
use core_store::{ReadTx, Store, WriteTx};
use core_wire::public::LegacyResponse;
use std::time::Duration;

pub struct Source(pub &'static str);

pub const ROUTES: &[Route] = &[
    Route::new("/api/example/cursor", Timeout::Normal, || get(cursor)),
    Route::new("/api/example/receipt", Timeout::Normal, || post(receive)).body_limit(4096),
    Route::new("/api/example/stream", Timeout::Stream, || get(stream)),
];

async fn cursor(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
) -> Result<Response, ApiError> {
    let cursor = state.store()?.read(&ctx).await?.cursor().await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: serde_json::json!({"cursor":cursor.0}),
    }))
}

#[derive(serde::Deserialize)]
struct Delivery {
    event: String,
    receipt: String,
}

async fn receive(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Delivery>,
) -> Result<Response, ApiError> {
    let source = state.service::<Source>()?;
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    let delivery = input.value;
    let old = tx
        .accept_delivery(
            source.0,
            &delivery.event,
            RequestHash::of(&input.raw),
            &delivery.receipt,
        )
        .await?;
    tx.commit().await?;
    Ok(legacy(LegacyResponse {
        status: 200,
        body: serde_json::json!({"receipt":old.unwrap_or(delivery.receipt)}),
    }))
}

async fn stream(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(connection): Required<StreamContext>,
    upgrade: WebSocketUpgrade,
) -> Response {
    http::websocket(upgrade, connection.clone(), move |socket| {
        Box::pin(async move {
            while let Some(Ok(message)) = socket.recv().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
                if !matches!(message, Message::Text(_)) {
                    continue;
                }
                let call = connection.operation();
                let read = async { state.store()?.read(&ctx).await?.cursor().await };
                let Ok(Ok(cursor)) = tokio::time::timeout_at(call.deadline, read).await else {
                    break;
                };
                let reply = Message::Text(cursor.0.to_string().into());
                if !matches!(
                    tokio::time::timeout_at(call.deadline, socket.send(reply)).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        })
    })
}

pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "example.recover_effects",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Every(Duration::from_secs(30)),
    stop: jobs::Stop::Cancel,
    wake_topics: &[],
    run: |run| {
        Box::pin(async move {
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            tx.recover_effects().await?;
            tx.notify_on_commit(match run.phase {
                jobs::Phase::Recover => "recovered",
                jobs::Phase::Tick => "scanned",
            });
            tx.commit().await?;
            Ok(None)
        })
    },
}];
