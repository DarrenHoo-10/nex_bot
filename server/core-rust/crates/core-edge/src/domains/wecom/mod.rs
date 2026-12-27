//! Internal only. The verified service principal names the target workspace.
use crate::http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy};
use axum::{extract::State, response::Response, routing::post};
use core_domain::{
    CoreError,
    access::{Principal, WorkspaceContext},
    domains::wecom::{Inventory, text},
    ports::Call,
};
use core_store::{Store, WriteTx};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
/// Supplied by the trusted cutover coordinator, never by an HTTP caller.
/// expected comes from the directory, independently of the snapshot files.
pub struct Cutover {
    pub expected: std::collections::BTreeSet<uuid::Uuid>,
    pub inventory: Inventory,
}

pub const ROUTES: &[Route] = &[];
pub(crate) const REGISTRY: &str = "/internal/wecom/registry";
pub const INTERNAL_ROUTES: &[Route] =
    &[Route::new(REGISTRY, Timeout::Normal, || post(registry)).authenticate_only()];
async fn registry(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    super::identity::check_service_body(&ctx, &input.raw)?;
    let Principal::Callback(peer) = ctx.principal() else {
        return Err(CoreError::Forbidden.into());
    };
    let target = peer
        .strip_prefix("wecom:")
        .and_then(|v| uuid::Uuid::parse_str(v).ok())
        .ok_or(CoreError::Forbidden)?;
    let v = &input.value;
    let op = text(&v["action"], 12)?;
    if op == "verified" {
        let after = core_domain::domains::wecom::optional(&v["after"], 128)?;
        let rows = state
            .store()?
            .read(&ctx)
            .await?
            .wecom_verified(target, after)
            .await?;
        return Ok(legacy(LegacyResponse {
            status: 200,
            body: json!({"items":rows}),
        }));
    }
    let bot = text(&v["botId"], 128)?;
    let connector = text(&v["connectorId"], 100)?;
    let db = state.store()?;
    if matches!(op, "held" | "dial" | "available") {
        db.read(&ctx)
            .await?
            .wecom_check_registry(target, op, bot, connector)
            .await?;
    } else if matches!(op, "claim" | "verify" | "cancel" | "release") {
        let fence = ctx.claim(db, &call).await?;
        let mut tx = db.write(&ctx, &fence).await?;
        tx.wecom_registry(target, op, bot, connector).await?;
        tx.commit().await?;
    } else {
        return Err(CoreError::Invalid.into());
    }
    Ok(legacy(LegacyResponse {
        status: 200,
        body: json!({"ok":true}),
    }))
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "wecom.registry",
    owner: jobs::Owner::Edge,
    schedule: jobs::Schedule::Every(std::time::Duration::from_secs(15)),
    stop: jobs::Stop::Cancel,
    run: |run| {
        Box::pin(async move {
            let store = run.state.store()?;
            if matches!(run.phase, jobs::Phase::Recover)
                && !store
                    .read(&run.context)
                    .await?
                    .wecom_inventory_ready(run.fence.cut_id(), run.fence.cut_epoch())
                    .await?
            {
                let bootstrap = run.state.service::<Cutover>()?;
                store
                    .write(&run.context, &run.fence)
                    .await?
                    .install_wecom_inventory(&bootstrap.expected, &bootstrap.inventory)
                    .await?;
            }
            loop {
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                let more = tx.wecom_expire().await?;
                tx.commit().await?;
                if !more {
                    break;
                }
            }
            Ok(None)
        })
    },
}];

#[cfg(test)]
mod tests;
