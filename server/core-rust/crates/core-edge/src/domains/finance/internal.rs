use super::*;
use axum::http::Uri;
use core_domain::{
    access::{Principal, WorkspaceContext},
    domains::finance::internal as wire,
};

pub(super) async fn command(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    uri: Uri,
    input: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    let gateway = state.service::<Arc<Gateway>>()?;
    let wid = gateway.primary_workspace();
    if ctx.wid() != wid || ctx.principal() != &Principal::Callback(format!("finance:{wid}")) {
        return Err(CoreError::Forbidden.into());
    }
    wire::check_body(&ctx, &input.raw)?;
    let v = &input.value;
    let body = match uri.path() {
        wire::ACTIVE => {
            let session = if v["session"].is_null() {
                None
            } else {
                Some(field(&v["session"], 250)?)
            };
            gateway
                .read()
                .await?
                .finance_active(
                    wid,
                    session,
                    field(&v["issuer"], 2048)?,
                    field(&v["subject"], 250)?,
                )
                .await?;
            json!({"ok":true})
        }
        wire::REVOKE => {
            gateway
                .revoke_finance(field(&v["session"], 250)?, &call)
                .await?;
            json!({"ok":true})
        }
        wire::OWNERSHIP => {
            state
                .service::<FinanceEdge>()?
                .managed_channel(field(&v["appId"], 250)?)
                .await?
        }
        wire::TRANSFER => {
            state
                .service::<FinanceEdge>()?
                .change_channel(
                    field(&v["appId"], 250)?,
                    number(&v["expectedVersion"]).ok_or(CoreError::Invalid)?,
                    field(&v["owner"], 6)?,
                )
                .await?
        }
        _ => return Err(CoreError::Forbidden.into()),
    };
    Ok(legacy(LegacyResponse { status: 200, body }))
}
