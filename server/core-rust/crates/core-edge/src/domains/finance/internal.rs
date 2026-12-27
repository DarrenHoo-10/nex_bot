use super::*;
use axum::http::Uri;
use core_domain::{
    access::{Principal, WorkspaceContext},
    domains::finance::internal as wire,
};

// Decode the signed bytes for this variant. A Value alone has already
// collapsed duplicate keys, including conflicting session ids or flags.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Delegated {
    session: String,
    issuer: String,
    subject: String,
    delegated: bool,
}
fn delegated_request(raw: &[u8]) -> Result<Delegated> {
    let req: Delegated = serde_json::from_slice(raw).map_err(|_| CoreError::Forbidden)?;
    if !req.delegated
        || [&req.session, &req.issuer, &req.subject]
            .iter()
            .any(|s| s.trim().is_empty())
    {
        return Err(CoreError::Forbidden);
    }
    Ok(req)
}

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
                    let req = delegated_request(&input.raw)?;
                    let version = gateway
                        .active_finance_delegation(&req.session, &req.issuer, &req.subject)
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

#[cfg(test)]
#[test]
fn delegated_active_refuses_ambiguous_or_untrusted_fields() {
    let signed =
        |fields: &str| format!(r#"{{"session":"s","issuer":"iss","subject":"one",{fields}}}"#);
    assert!(delegated_request(signed(r#""delegated":true"#).as_bytes()).is_ok());
    for fields in [
        r#""delegated":false"#,
        r#""delegated":null"#,
        r#""delegated":true,"ok":true"#,
        r#""delegated":true,"session":"s""#,
        r#""delegated":false,"delegated":true"#,
        r#""delegated":"true""#,
    ] {
        assert!(delegated_request(signed(fields).as_bytes()).is_err());
    }
}
