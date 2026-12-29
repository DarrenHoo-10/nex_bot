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
    #[serde(deserialize_with = "required_session")]
    session: Option<String>,
    issuer: String,
    subject: String,
    #[serde(default, deserialize_with = "explicit_delegation")]
    delegated: bool,
}
// No serde default here. Missing is malformed, explicit null is ordinary.
fn required_session<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    serde::Deserialize::deserialize(d)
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
    let valid = |s: &str, max| {
        !s.trim().is_empty() && s.encode_utf16().count() <= max && !s.chars().any(|c| c < ' ')
    };
    if !valid(&req.issuer, 2048)
        || !valid(&req.subject, 250)
        || req
            .session
            .as_deref()
            .map_or(req.delegated, |s| !valid(s, 250))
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
            .active_finance_delegation(
                req.session.as_deref().ok_or(CoreError::Forbidden)?,
                &req.issuer,
                &req.subject,
            )
            .await?;
        json!({"ok":true,"delegated":true,"version":version})
    } else {
        gateway
            .read()
            .await?
            .finance_active(wid, req.session.as_deref(), &req.issuer, &req.subject)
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
        wire::OWNERSHIP | wire::TRANSFER => {
            let app = field(&v["appId"], 250)?;
            let gate = crate::domains::shared_feishu::gate::configured(&state, app)?;
            let finance = state.service::<FinanceEdge>()?;
            if uri.path() == wire::OWNERSHIP {
                match gate {
                    Some(gate) => gate.ownership(app, &call).await?,
                    None => finance.managed_channel(app).await?,
                }
            } else {
                let version = number(&v["expectedVersion"]).ok_or(CoreError::Invalid)?;
                let owner = field(&v["owner"], 6)?;
                match gate {
                    Some(gate) => gate.transfer(app, version, owner, &call).await?,
                    None => finance.change_channel(app, version, owner).await?,
                }
            }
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
