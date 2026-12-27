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
    if ctx.principal() != &Principal::Callback(format!("finance:{wid}")) {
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
            let issuer = field(&v["issuer"], 2048)?;
            let subject = field(&v["subject"], 250)?;
            match v.get("delegated") {
                Some(Value::Bool(true)) => {
                    let id = session.ok_or(CoreError::Unauthorized)?;
                    let version = gateway
                        .active_finance_delegation(id, issuer, subject)
                        .await?;
                    json!({"ok":true,"delegated":true,"version":version})
                }
                None => {
                    gateway
                        .read()
                        .await?
                        .finance_active(wid, session, issuer, subject)
                        .await?;
                    json!({"ok":true})
                }
                _ => return Err(CoreError::Forbidden.into()),
            }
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
