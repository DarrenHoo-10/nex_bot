//! D24 workspace routes. Register Services alongside D25 and route authenticated
//! cli.accounts, cli.auth and nex RPCs to dcp::receive on its supervised worker.
pub mod dcp;
mod dispatch;
mod quotas;
pub mod stats;
use crate::http::{ApiError, AppState, LegacyJson, LegacyQuery, Required, Route, Timeout, legacy};
use axum::{
    extract::{MatchedPath, State},
    response::Response,
    routing::{get, post},
};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    domains::cli_environment::{
        sessions::{Executor, Sessions},
        *,
    },
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    postgres::{PgRead, PgWrite},
};
use core_wire::public::{CliErrorCode as Code, LegacyResponse};
pub use dispatch::{Flows, JOBS};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub struct Services {
    pub executor: Arc<dyn Executor>,
    pub sessions: Arc<dyn Sessions<PgRead, PgWrite>>,
    pub flows: Flows,
    pub stats: Option<Arc<stats::Client>>,
    pub identity: Arc<dyn stats::Identity>,
    pub audit: Arc<dyn Audit>,
}
pub use core_store::domains::cli_environment::Audit;
macro_rules! route {
    ($path:literal,$method:ident,$handler:ident,$limit:ident) => {
        Route::new(concat!("/api/cli-agents/", $path), Timeout::$limit, || {
            $method($handler)
        })
        .errors(crate::http::errors::cli)
    };
    ($path:literal,get) => {
        route!($path, get, read, Normal)
    };
    ($path:literal,post) => {
        route!($path, post, write, Normal)
    };
}
pub const ROUTES: &[Route] = &[
    route!("accounts", get),
    route!("accounts/default", post),
    route!("accounts/pool-scan", post, read_post, Normal).authenticate_only(),
    route!("accounts/probe", post),
    route!("accounts/remove", post),
    route!("accounts/shell-import", post),
    route!("accounts/shell-scan", post, read_post, Normal).authenticate_only(),
    route!("accounts/upsert", post),
    route!("auth/cancel", post),
    route!("auth/flow", get),
    route!("auth/start", post),
    route!("auth/submit", post),
    route!("branches", get),
    route!("dirs", get),
    route!("harnesses/install", post, write, Long),
    route!("harnesses/close", post),
    route!("harnesses/status", post, read_post, Normal).authenticate_only(),
    route!("harnesses/upgrade", post, write, Long),
    route!("models", get),
    route!("sessions/branch", post),
    route!("sessions/git", get),
    route!("sessions/materialize-handoff", post, write, Long),
    route!("sessions/switch-account", post, write, Long),
    route!("skills", get),
    route!("stats/activity", get),
    route!("stats/models", get),
    route!("stats/overview", get),
    route!("stats/quotas", get),
    route!("stats/skills", get),
    Route::new("/api/cli-agents/worktrees", Timeout::Normal, || {
        get(read).post(write)
    })
    .errors(crate::http::errors::cli),
    route!("worktrees/delete", post),
    route!("worktrees/rename", post),
];
struct Request<'a> {
    state: &'a AppState,
    ctx: &'a WorkspaceContext,
    fence: Option<&'a WriteFence>,
    call: &'a Call,
    svc: Arc<Services>,
    actor: &'a str,
}
async fn read(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    path: MatchedPath,
    LegacyQuery(v): LegacyQuery<Value>,
) -> std::result::Result<Response, ApiError> {
    handle(&state, &ctx, None, &call, &path, &v, false).await
}
async fn read_post(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    path: MatchedPath,
    v: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    handle(&state, &ctx, None, &call, &path, &v.value, true).await
}
async fn write(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(call): Required<Call>,
    path: MatchedPath,
    v: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    handle(&state, &ctx, Some(&fence), &call, &path, &v.value, true).await
}
async fn handle(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: Option<&WriteFence>,
    call: &Call,
    path: &MatchedPath,
    v: &Value,
    post: bool,
) -> std::result::Result<Response, ApiError> {
    let actor = owner(ctx)?;
    let req = Request {
        state,
        ctx,
        fence,
        call,
        svc: state.service::<Services>()?,
        actor,
    };
    let route = path.as_str().trim_start_matches("/api/cli-agents/");
    let body = match route {
        "accounts" => req.accounts(device(&v["deviceId"])?).await?,
        "harnesses/status" => {
            let dev = device(&v["deviceId"])?;
            let status = req.send(route, v).await;
            let pending = state
                .store()?
                .read(ctx)
                .await?
                .cli_pending_harnesses(dev)
                .await?;
            let mut body = match status {
                Ok(body) => body,
                Err(CoreError::Cli {
                    code: Code::DeviceOffline | Code::Busy | Code::Unknown | Code::CliMissing,
                    ..
                }) if !pending.is_empty() => json!({"harnesses":[],"unavailable":true}),
                Err(e) => return Err(e.into()),
            };
            if !pending.is_empty() {
                body["pendingOperations"] = Value::Array(pending);
            }
            body
        }
        "harnesses/close" => {
            check(v["confirm"] == true)?;
            let dev = device(&v["deviceId"])?;
            let engine = engine(&v["engine"])?;
            let source = Uuid::parse_str(text(&v["opId"], 36)?).map_err(|_| invalid())?;
            let mut tx = state.store()?.write(ctx, req.write_fence()?).await?;
            tx.cli_close_harness(dev, engine, source, actor, req.svc.audit.as_ref())
                .await?;
            tx.commit().await?;
            json!({"ok":true,"opId":source,"state":"closed_unknown"})
        }
        "auth/flow" => {
            req.flow(device(&v["deviceId"])?, text(&v["flowId"], 128)?)
                .await?
        }
        "worktrees" if !post => {
            let dev = v.get("deviceId").map(device).transpose()?;
            let repo = v.get("repoRoot").map(absolute).transpose()?;
            check(repo.is_none() || dev.is_some())?;
            json!({"worktrees":state.store()?.read(ctx).await?.cli_worktrees(dev,repo).await?})
        }
        "worktrees" | "worktrees/rename" | "worktrees/delete" => req.edit_tree(route, v).await?,
        "sessions/branch" | "sessions/switch-account" | "sessions/materialize-handoff" => {
            req.session(route, v).await?
        }
        r if r.starts_with("stats/") => req.stats(&r[6..], v).await?,
        _ => req.send(route, v).await?,
    };
    Ok(legacy(LegacyResponse { status: 200, body }))
}
impl Request<'_> {
    fn write_fence(&self) -> Result<&WriteFence> {
        self.fence.ok_or(CoreError::Forbidden)
    }
    fn link(&self, dev: &str) -> Option<sessions::Link> {
        self.svc.executor.link(self.ctx.wid(), dev)
    }
    async fn accounts(&self, dev: &str) -> Result<Value> {
        let a = self
            .state
            .store()?
            .read(self.ctx)
            .await?
            .cli_accounts(dev)
            .await?;
        let l = self.link(dev);
        Ok(
            json!({"accounts":a,"api":l.as_ref().is_some_and(|l|l.has("accountApi")),"shell":l.as_ref().is_some_and(|l|l.has("accountShell")),"pool":l.as_ref().is_some_and(|l|l.has("agyPool"))}),
        )
    }
    async fn edit_tree(&self, route: &str, v: &Value) -> Result<Value> {
        let mut tx = self
            .state
            .store()?
            .write(self.ctx, self.write_fence()?)
            .await?;
        let dev = v.get("deviceId").map(device).transpose()?;
        let name = || {
            v["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains('\0') && s.encode_utf16().count() <= 60)
                .ok_or_else(|| cli(Code::Invalid, "工作树名称不能为空且不能超过 60 个字"))
        };
        let result = if route == "worktrees" {
            let d = dev.ok_or_else(invalid)?;
            let (repo, path) = (absolute(&v["repoRoot"])?, absolute(&v["path"])?);
            let row = tx.cli_save_alias(d, repo, path, name()?).await?;
            self.svc
                .audit
                .record(
                    &mut tx,
                    "cli.worktree_save",
                    "device",
                    d,
                    json!({"sessionId":self.actor,"repoRoot":repo,"path":path}),
                )
                .await?;
            json!({"worktree":row})
        } else {
            let id = text(&v["id"], 128)?;
            let rename = route == "worktrees/rename";
            let row = tx
                .cli_change_alias(id, dev, if rename { Some(name()?) } else { None })
                .await?;
            self.svc
                .audit
                .record(
                    &mut tx,
                    if rename {
                        "cli.worktree_rename"
                    } else {
                        "cli.worktree_delete"
                    },
                    "cli_worktree_alias",
                    id,
                    json!({"sessionId":self.actor}),
                )
                .await?;
            if rename {
                json!({"worktree":row})
            } else {
                json!({"ok":true})
            }
        };
        tx.commit().await?;
        Ok(result)
    }
    async fn session(&self, route: &str, v: &Value) -> Result<Value> {
        let sessions = &self.svc.sessions;
        let store = self.state.store()?;
        if route == "sessions/branch" {
            let req = sessions::branch(v)?;
            let mut tx = store.write(self.ctx, self.write_fence()?).await?;
            self.svc
                .audit
                .record(
                    &mut tx,
                    "cli.branch",
                    "cli_session",
                    req.parent,
                    json!({"sessionId":self.actor,"requestId":req.request}),
                )
                .await?;
            let parent = sessions.parent(&mut tx, req.parent).await?;
            if v.get("deviceId").is_some_and(|d| d != &parent.device) {
                return Err(invalid());
            }
            let fingerprint = req.fingerprint(&parent)?;
            let row = sessions.branch(&mut tx, parent, req, fingerprint).await?;
            tx.commit().await?;
            return Ok(fields(&row, &["id", "parentId", "version"]));
        }
        let key = text(&v["key"], 344)?;
        let (dev, e, _) = parse_key(key)?;
        if v.get("deviceId").is_some_and(|x| x != dev) {
            return Err(invalid());
        }
        if route == "sessions/materialize-handoff" {
            let request = sessions::TerminalRequest {
                key,
                actor: self.actor,
                socket: self.link(dev).map(|l| l.socket),
                options: sessions::launch(e, v)?,
            };
            let reply = sessions
                .materialize(self.ctx, request, self.call)
                .await
                .map_err(|e| match e {
                    CoreError::UnknownEffect
                    | CoreError::Cli {
                        code: Code::Unknown | Code::HcUnavailable,
                        ..
                    } => cli(Code::Busy, "无法确认待交接终端状态，请稍后重试"),
                    other => other,
                })?;
            let (d, engine, _) = parse_key(text(&reply["key"], 344)?)?;
            check(dev == d && engine == e)?;
            return Ok(fields(&reply, &["key", "permissions", "applied"]));
        }
        let target = accounts::id(&v["accountId"])?;
        let link = self.link(dev).ok_or_else(|| cli(Code::DeviceOffline, ""))?;
        link.ready()?;
        // Reject a known mutation before stopping a session. The binding
        // trigger also checks at commit after any device I/O.
        store
            .read(self.ctx)
            .await?
            .cli_check_account_available(dev, target)
            .await?;
        let request = sessions::SwitchRequest {
            key,
            actor: self.actor,
            socket: link.socket,
            args: v,
        };
        sessions
            .apply(self.ctx, request, self.call)
            .await
            .map(sessions::Switched::response)
    }
}

#[cfg(test)]
mod tests;
