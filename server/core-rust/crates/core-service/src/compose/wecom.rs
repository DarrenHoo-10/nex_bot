//! Local control-plane paths remain usable while delivery, registry and
//! D07/D08 dependencies of the live WeCom supervisor are absent.
use super::{
    WorkspaceAuth,
    adapters::owner,
    http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, legacy},
    wecom_live,
};
use axum::{
    extract::State,
    response::Response,
    routing::{get, post},
};
use core_domain::{
    Result as CoreResult,
    access::{WorkspaceContext, WriteFence},
    domains::{vault::VaultKey, wecom::text},
    legacy_crypto::WorkspaceCipher,
};
use core_store::{Store, WriteTx};
use core_wire::public::LegacyResponse;
use serde_json::Value;
use std::sync::Arc;

pub(super) fn install(
    state: AppState,
    auth: Arc<WorkspaceAuth>,
    key: WorkspaceCipher,
    vault: VaultKey,
) -> CoreResult<AppState> {
    wecom_live::install(state, auth, key, vault)
}

pub(super) fn local(route: Route) -> Route {
    match route.path() {
        "/api/wecom" => Route::new(route.path(), Timeout::Normal, || get(list)),
        "/api/wecom/toggle" => Route::new(route.path(), Timeout::Normal, || post(toggle)),
        _ => route,
    }
}
async fn list(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
) -> Result<Response, ApiError> {
    owner(&ctx)?;
    let key = state.service::<WorkspaceCipher>()?;
    let mut body = state.store()?.read(&ctx).await?.wecom_state(&key).await?;
    // This composition has no receiver. A prior process's socket state is
    // not a live connection. Do not overwrite the stored configuration.
    if let Some(apps) = body["apps"].as_array_mut() {
        for app in apps {
            if app["enabled"] == true {
                app["connection"] = Value::from("idle");
            }
        }
    }
    Ok(legacy(LegacyResponse { status: 200, body }))
}
async fn toggle(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    input: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    owner(&ctx)?;
    let data = input.value;
    let id = text(&data["id"], 100)?;
    let store = state.store()?;
    store
        .read(&ctx)
        .await?
        .wecom_app_at_version(id, &data["version"])
        .await?;
    if data["enabled"] == true {
        let body = wecom_live::enable(&state, &ctx, &fence, id, &data).await?;
        return Ok(legacy(LegacyResponse { status: 200, body }));
    }
    let key = state.service::<WorkspaceCipher>()?;
    let mut tx = store.write(&ctx, &fence).await?;
    let body = tx.wecom_disable(id, &data, &key).await?;
    tx.commit().await?;
    wecom_live::notify_disabled(&state);
    Ok(legacy(LegacyResponse { status: 200, body }))
}
