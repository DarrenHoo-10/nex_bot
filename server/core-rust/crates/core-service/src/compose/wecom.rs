//! Local control-plane paths remain usable while delivery, registry and
//! D07/D08 dependencies of the live WeCom supervisor are absent.
use super::{
    adapters::owner,
    http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, legacy},
    missing,
};
use axum::{
    extract::State,
    response::Response,
    routing::{get, post},
};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::wecom::text,
    legacy_crypto::WorkspaceCipher,
};
use core_store::{Store, WriteTx};
use core_wire::public::LegacyResponse;
use serde_json::Value;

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
        return Err(missing("D20 wecom / D02 registry / D07 D08").into());
    }
    let key = state.service::<WorkspaceCipher>()?;
    let mut tx = store.write(&ctx, &fence).await?;
    let body = tx.wecom_disable(id, &data, &key).await?;
    tx.commit().await?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}
