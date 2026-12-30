use super::Teams;
use crate::http::{
    ApiError, AppState, LegacyJson, LegacyPath, LegacyQuery, Required, Route, Timeout, legacy,
};
use axum::{
    extract::{MatchedPath, State},
    response::Response,
    routing::{get, post},
};
use core_domain::{
    CoreError,
    access::{WorkspaceContext, WriteFence},
    domains::teams::BotInputs,
    legacy_crypto::WorkspaceCipher,
};
use core_store::{Store, WriteTx, postgres::PgWrite};
use core_wire::public::LegacyResponse;
use serde_json::Value;
use std::collections::HashMap;

pub struct TeamLogins(pub Box<dyn core_domain::domains::teams::LoginSource>);
async fn authorize<M: Send>(
    state: &AppState,
    ctx: &WorkspaceContext,
    path: &str,
    tx: &mut core_store::postgres::PgTx<M>,
) -> core_domain::Result<()> {
    use core_domain::domains::teams::Login;
    let session = ctx.session().ok_or(CoreError::Unauthorized)?;
    let mut login = state.service::<TeamLogins>()?.0.classify(ctx)?;
    if login == Login::Owner
        && let Some(bot) = tx.session_finance_bot(&session.id).await?
    {
        login = Login::Finance {
            connected: !bot.is_empty(),
        };
    }
    core_domain::domains::teams::authorize(login, path)
}
pub struct BotTeams(pub Box<dyn BotInputs<PgWrite>>);
pub const ROUTES: &[Route] = &[
    Route::new("/api/cli-agents/teams", Timeout::Normal, || get(panel)),
    Route::new("/api/cli-agents/board", Timeout::Normal, || get(panel)),
    Route::new("/api/cli-agents/team-settings", Timeout::Normal, || {
        get(panel).put(configure)
    }),
    Route::new("/api/cli-agents/dispatch-defaults", Timeout::Normal, || {
        get(panel).put(configure)
    }),
    Route::new("/api/cli-agents/teams/{run}/pause", Timeout::Normal, || {
        post(control)
    }),
    Route::new(
        "/api/cli-agents/teams/{run}/resume",
        Timeout::Normal,
        || post(control),
    ),
    Route::new(
        "/api/cli-agents/teams/{run}/cancel",
        Timeout::Normal,
        || post(control),
    ),
    Route::new(
        "/api/cli-agents/teams/{run}/workers/{name}/stop",
        Timeout::Normal,
        || post(control),
    ),
    Route::new(
        "/api/cli-agents/teams/{run}/workers/{name}/retry",
        Timeout::Normal,
        || post(control),
    ),
    Route::new(
        "/api/cli-agents/teams/{run}/workers/{name}/handoff",
        Timeout::Normal,
        || get(handoff_brief).post(control),
    ),
    Route::new("/api/bots/collaborations", Timeout::Normal, || get(panel)),
    Route::new("/api/bots/collaborations/decide", Timeout::Normal, || {
        post(bot)
    }),
    Route::new("/api/bots/collaborations/stop", Timeout::Normal, || {
        post(bot)
    }),
    Route::new("/api/bots/dispatches/accept", Timeout::Normal, || post(bot)),
    Route::new("/api/bots/dispatches/cancel", Timeout::Normal, || post(bot)),
];
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}
async fn panel(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    path: MatchedPath,
    LegacyQuery(q): LegacyQuery<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let mut tx = state.store()?.read(&ctx).await?;
    authorize(&state, &ctx, path.as_str(), &mut tx).await?;
    if path.as_str().ends_with("/dispatch-defaults") {
        return Ok(ok(tx.dispatch_defaults().await?));
    }
    let cipher = state.service::<WorkspaceCipher>()?;
    let facts = state.service::<Teams>()?.0.snapshot(&ctx)?;
    Ok(ok(tx
        .team_panel(&cipher, &facts, path.as_str(), &serde_json::json!(q))
        .await?))
}
async fn configure(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    path: MatchedPath,
    a: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    authorize(&state, &ctx, path.as_str(), &mut tx).await?;
    // Dispatch defaults are stored preferences. Only the team settings
    // view requires a live D25 snapshot of installed engines.
    let facts = if path.as_str().ends_with("/team-settings") {
        Some(state.service::<Teams>()?.0.snapshot(&ctx)?)
    } else {
        None
    };
    let result = match facts {
        Some(facts) => tx.team_configure(&facts, true, &a.value).await?,
        None => tx.save_dispatch_defaults(&a.value).await?,
    };
    tx.commit().await?;
    Ok(ok(result))
}
async fn control(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    path: MatchedPath,
    LegacyPath(params): LegacyPath<HashMap<String, String>>,
    a: LegacyJson<Value, true>,
) -> Result<Response, ApiError> {
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    authorize(&state, &ctx, path.as_str(), &mut tx).await?;
    let run = params.get("run").ok_or(CoreError::NotFound)?;
    let name = params.get("name").map_or("", String::as_str);
    if run.len() > 128
        || name.len() > 64
        || !run
            .bytes()
            .chain(name.bytes())
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || name.bytes().any(|b| b.is_ascii_uppercase())
    {
        return Err(CoreError::NotFound.into());
    }
    let action = path
        .as_str()
        .rsplit('/')
        .next()
        .ok_or(CoreError::NotFound)?;
    let facts = state.service::<Teams>()?.0.snapshot(&ctx)?;
    let cipher = state.service::<WorkspaceCipher>()?;
    let body = tx
        .team_control(&cipher, &facts, run, name, action, &a.value)
        .await?;
    tx.commit().await?;
    Ok(ok(body))
}
async fn handoff_brief(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    path: MatchedPath,
    LegacyPath(params): LegacyPath<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let mut tx = state.store()?.read(&ctx).await?;
    authorize(&state, &ctx, path.as_str(), &mut tx).await?;
    let run = params.get("run").ok_or(CoreError::NotFound)?;
    let name = params.get("name").ok_or(CoreError::NotFound)?;
    let cipher = state.service::<WorkspaceCipher>()?;
    let facts = state.service::<Teams>()?.0.snapshot(&ctx)?;
    Ok(ok(tx.team_handoff_brief(&cipher, &facts, run, name).await?))
}
async fn bot(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    path: MatchedPath,
    a: LegacyJson<Value>,
) -> Result<Response, ApiError> {
    let mut tx = state.store()?.write(&ctx, &fence).await?;
    authorize(&state, &ctx, path.as_str(), &mut tx).await?;
    let op = path
        .as_str()
        .rsplit('/')
        .next()
        .ok_or(CoreError::NotFound)?;
    let cipher = state.service::<WorkspaceCipher>()?;
    let port = if op == "decide" {
        Some(state.service::<BotTeams>()?)
    } else {
        None
    };
    let body = tx
        .team_bot_command(&cipher, port.as_ref().map(|p| &*p.0), op, &a.value)
        .await?;
    tx.commit().await?;
    Ok(ok(body))
}
#[cfg(test)]
mod tests {
    #[test]
    fn route_inventory() {
        assert_eq!(super::ROUTES.len(), 15)
    }
}
