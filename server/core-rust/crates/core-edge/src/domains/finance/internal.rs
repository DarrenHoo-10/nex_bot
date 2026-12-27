use super::*;
use axum::http::Uri;
use core_domain::{
    access::{Principal, WorkspaceContext},
    domains::finance::internal as wire,
};

// This private protocol signs exact bytes. Object-only decoding must also
// reject duplicate names (including escaped equivalents) before they can
// collapse into a map. An explicitly null session is an ordinary owner check.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Active {
    session: Value,
    issuer: Value,
    subject: Value,
    #[serde(default, deserialize_with = "explicit_delegation")]
    delegated: bool,
}
fn explicit_delegation<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<bool, D::Error> {
    if <bool as serde::Deserialize>::deserialize(d)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("expected true"))
    }
}
fn active_request(raw: &[u8]) -> Result<Active> {
    let text = std::str::from_utf8(raw).map_err(|_| CoreError::Forbidden)?;
    if !text.trim_start().starts_with('{') {
        return Err(CoreError::Forbidden);
    }
    let req: Active = serde_json::from_str(text).map_err(|_| CoreError::Forbidden)?;
    let valid = |v: &Value, max| field(v, max).is_ok_and(|s| !s.trim().is_empty());
    if !valid(&req.issuer, 2048)
        || !valid(&req.subject, 250)
        || ((req.delegated || !req.session.is_null()) && !valid(&req.session, 250))
    {
        return Err(CoreError::Forbidden);
    }
    Ok(req)
}
pub(super) async fn active(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    input: crate::http::BoundedBody,
) -> std::result::Result<Response, ApiError> {
    let gateway = state.service::<Arc<Gateway>>()?;
    let wid = gateway.primary_workspace();
    if ctx.principal() != &Principal::Callback(format!("finance:{wid}")) {
        return Err(CoreError::Forbidden.into());
    }
    let raw = input.read().await?;
    wire::check_body(&ctx, &raw)?;
    let req = active_request(&raw)?;
    call.check()?;
    let body = if req.delegated {
        let version = gateway
            .active_finance_delegation(s(&req.session), s(&req.issuer), s(&req.subject))
            .await?;
        json!({"ok":true,"delegated":true,"version":version})
    } else {
        gateway
            .read()
            .await?
            .finance_active(wid, req.session.as_str(), s(&req.issuer), s(&req.subject))
            .await?;
        json!({"ok":true})
    };
    Ok(legacy(LegacyResponse { status: 200, body }))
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
    assert!(active_request(signed(r#""delegated":true"#).as_bytes()).is_ok());
    for fields in [
        r#""delegated":false"#,
        r#""delegated":null"#,
        r#""delegated":true,"ok":true"#,
        r#""delegated":true,"session":"s""#,
        r#""delegated":false,"delegated":true"#,
        r#""delegated":"true""#,
    ] {
        assert!(active_request(signed(fields).as_bytes()).is_err());
    }
}
