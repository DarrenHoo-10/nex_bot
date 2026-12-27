//! Stock delegation is a property of the verified session, including old
//! sessions which do not carry a signed Stock capability.
use super::{AppState, Body};
use axum::http::request::Parts;
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
    domains::{
        finance::{self, Restriction},
        identity::finance_capability_scope,
    },
};
use core_store::Store;
use serde_json::Value;

pub(super) async fn admit(
    state: &AppState,
    ctx: &WorkspaceContext,
    parts: &Parts,
    body: Body,
    limit: usize,
) -> Result<Body> {
    let Some(session) = ctx.session() else {
        // Independent service/device grants do not carry a login.
        if matches!(ctx.principal(), Principal::User(_)) {
            return Err(CoreError::Unauthorized);
        }
        return Ok(body);
    };
    let binding = state
        .store()?
        .read(ctx)
        .await?
        .session_finance_bot(&session.id)
        .await?;
    let Some(bot) = binding else {
        // A disappearing binding must never promote an explicit delegation.
        if finance_capability_scope(ctx).is_some() {
            return Err(CoreError::Forbidden);
        }
        return Ok(body);
    };
    check(parts, body, limit, &bot).await
}

async fn check(parts: &Parts, body: Body, limit: usize, bot: &str) -> Result<Body> {
    let method = parts.method.as_str();
    let path = parts.uri.path();
    let query = parts.uri.query().unwrap_or_default();
    // Inspect only the seven target-bearing requests. Reject all other paths
    // without buffering a stream, attachment, or an untrusted request body.
    if !bot.is_empty() && matches!(finance::restriction(method, path)?, Restriction::Body(_)) {
        let raw = axum::body::to_bytes(body, limit)
            .await
            .map_err(|_| CoreError::Forbidden)?;
        let value = serde_json::from_str(&String::from_utf8_lossy(&raw)).unwrap_or(Value::Null);
        finance::allowed(method, path, query, &value, bot)?;
        return Ok(Body::from(raw));
    }
    finance::allowed(method, path, query, &Value::Null, bot)?;
    Ok(body)
}
