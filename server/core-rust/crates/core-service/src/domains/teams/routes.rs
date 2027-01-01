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
fn valid_team_params(run: &str, name: &str) -> bool {
    !run.is_empty()
        && run.len() <= 128
        && name.len() <= 64
        && run
            .bytes()
            .chain(name.bytes())
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !name.bytes().any(|b| b.is_ascii_uppercase())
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
    if !valid_team_params(run, name) {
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
    let run = params.get("run").ok_or(CoreError::NotFound)?;
    let name = params.get("name").ok_or(CoreError::NotFound)?;
    if name.is_empty() || !valid_team_params(run, name) {
        return Err(CoreError::NotFound.into());
    }
    let target = {
        let mut tx = state.store()?.read(&ctx).await?;
        authorize(&state, &ctx, path.as_str(), &mut tx).await?;
        tx.team_handoff_target(run, name).await?
    };
    let sessions = state.service::<Teams>()?;
    let mut facts = sessions.0.snapshot(&ctx)?;
    if let Some((worker_id, session_key)) = target
        && let Some((probe_key, info)) =
            super::git::probe_handoff_worker(&*sessions.0, &ctx, &facts, run, &worker_id, &session_key)
                .await
    {
        facts.probes.insert(probe_key, info);
    }
    let cipher = state.service::<WorkspaceCipher>()?;
    let mut tx = state.store()?.read(&ctx).await?;
    authorize(&state, &ctx, path.as_str(), &mut tx).await?;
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
    use super::*;
    use crate::http::{AppState, Config, RequestAuth, router};
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode, request::Parts},
    };
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
        domains::teams::{Login, LoginSource, Reply, Sessions, Snapshot},
        ports::{Authorize, Call},
    };
    use core_store::postgres::fixture::{Database, call, isolated};
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use serde_json::json;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    struct FakeAuth(uuid::Uuid);
    impl GrantVerifier for FakeAuth {
        async fn verify(&self, r: Verification<'_>, _: &Call) -> core_domain::Result<Grant> {
            Ok(r.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::User("local-owner".into()),
                Default::default(),
                1,
                Some(Session {
                    id: "owner".into(),
                    version: 1,
                }),
            ))
        }
    }
    impl FakeAuth {
        async fn owner_ctx(&self, route: RouteId, method: &str, c: &Call) -> core_domain::Result<WorkspaceContext> {
            let env = RouteEnvelope {
                version: ROUTE_VERSION,
                wid: self.0,
                target: Target::Workspace,
                route: format!("{method} {}", route.0),
                session_id: Some("owner".into()),
                session_version: Some(1),
                cut_epoch: 1,
                request_id: uuid::Uuid::new_v4(),
                deadline: i64::MAX,
                nonce: "http-handoff".into(),
            };
            self.check(
                SignedEnvelope {
                    raw: &serde_json::to_vec(&env).unwrap(),
                    signature: b"test",
                },
                method,
                route,
                c,
            )
            .await
        }
    }
    impl RequestAuth for FakeAuth {
        fn authorize<'a>(
            &'a self,
            route: RouteId,
            parts: &'a Parts,
            c: &'a Call,
        ) -> futures_util::future::BoxFuture<'a, core_domain::Result<WorkspaceContext>> {
            Box::pin(self.owner_ctx(route, parts.method.as_str(), c))
        }
    }
    struct AlwaysOwner;
    impl LoginSource for AlwaysOwner {
        fn classify(&self, _: &WorkspaceContext) -> core_domain::Result<Login> {
            Ok(Login::Owner)
        }
    }
    struct FakeSessions(Snapshot);
    impl Sessions for FakeSessions {
        fn snapshot(&self, _: &WorkspaceContext) -> core_domain::Result<Snapshot> {
            Ok(self.0.clone())
        }
        fn publish(&self, _: &WorkspaceContext, _: &Value) -> core_domain::Result<()> {
            Ok(())
        }
        fn git<'a>(&'a self, _: &'a WorkspaceContext, r: &'a Value) -> Reply<'a> {
            let key = r["key"].as_str().unwrap_or_default().to_owned();
            Box::pin(async move {
                assert_eq!(key, "dev:agy:http1");
                Ok(json!({
                    "source": "worktree",
                    "fileCount": 1,
                    "files": ["src/main.rs"],
                    "fileStatuses": [{"status": "M", "path": "src/main.rs"}]
                }))
            })
        }
        fn perform<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a WriteFence,
            _: &'a Value,
        ) -> Reply<'a> {
            unreachable!()
        }
        fn perform_device<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a WriteFence,
            _: uuid::Uuid,
            _: &'a Value,
        ) -> Reply<'a> {
            unreachable!()
        }
        fn reconcile<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Value) -> Reply<'a> {
            unreachable!()
        }
    }

    #[test]
    fn route_inventory() {
        assert_eq!(super::ROUTES.len(), 15)
    }

    #[tokio::test]
    async fn http_handoff_routes_return_200_400_409_and_404_with_chinese_errors() {
        async fn scenario(db: Database) {
            let store = db.store().await;
            let auth = Arc::new(FakeAuth(db.wid));
            let ctx = auth.owner_ctx(RouteId("/fixture"), "POST", &call()).await.unwrap();
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let cipher = WorkspaceCipher::from_workspace_key(&[21; 32]).unwrap();
            let spec = cipher.encrypt("HTTP 测试任务正文").unwrap();
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                     VALUES(app.current_wid(),'run_http','dev:pi:lead','dev','HTTP测试','/repo','{{}}','active',1,1);
                     INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,role,title,permissions,status,created_at,updated_at)
                     VALUES(app.current_wid(),'w_old','run_http','agy-1','agy','dev','dev:agy:http1','/repo','实现','实现接口','full','failed',1,1);
                     INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,role,title,spec,launch_json,after_json,status,rounds,created_at,updated_at)
                     VALUES(app.current_wid(),'t_old','run_http','w_old','实现','实现接口','{}','{{}}','[]','running',1,1,1);",
                    spec.replace('\'', "''")
                ),
            )
            .await;

            let mut snap = Snapshot {
                synced: true,
                devices: vec![json!({
                    "id": "dev",
                    "online": true,
                    "syncing": false,
                    "engines": ["agy", "codex"]
                })],
                ..Default::default()
            };
            snap.sessions.insert(
                "dev:agy:http1".into(),
                json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
            );
            let state = AppState::new(
                CancellationToken::new(),
                Config {
                    core_id: "fixture".into(),
                    now: std::time::SystemTime::now,
                },
                store.clone(),
                auth,
            )
            .with_service(cipher)
            .with_service(TeamLogins(Box::new(AlwaysOwner)))
            .with_service(Teams(Box::new(FakeSessions(snap))));
            let app = router(&[ROUTES], state);

            // Invalid uppercase worker name -> 404.
            let bad_param = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri("/api/cli-agents/teams/run_http/workers/BAD/handoff")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(bad_param.status(), StatusCode::NOT_FOUND);

            // GET preview -> 200 with live git files count & suggestions (old engine last).
            let get_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri("/api/cli-agents/teams/run_http/workers/agy-1/handoff")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(get_resp.status(), StatusCode::OK);
            let get_body: Value =
                serde_json::from_slice(&to_bytes(get_resp.into_body(), 65536).await.unwrap())
                    .unwrap();
            assert_eq!(get_body["files"], 1);
            assert!(get_body["brief"].as_str().unwrap().contains("- M src/main.rs"));
            assert_eq!(get_body["suggestions"][0]["engine"], "codex");
            assert_eq!(get_body["suggestions"][1]["engine"], "agy");

            // POST with unavailable engine -> HTTP 400 with Chinese error.
            let post_400 = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/cli-agents/teams/run_http/workers/agy-1/handoff")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"requestId": "http-400", "engine": "claude"}).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(post_400.status(), StatusCode::BAD_REQUEST);
            let body_400: Value =
                serde_json::from_slice(&to_bytes(post_400.into_body(), 65536).await.unwrap())
                    .unwrap();
            assert!(body_400["error"].as_str().unwrap().contains("未安装"));

            // POST valid -> HTTP 200 { worker: "codex-1", run: ... }.
            let post_200 = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/cli-agents/teams/run_http/workers/agy-1/handoff")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"requestId": "http-ok", "engine": "codex"}).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(post_200.status(), StatusCode::OK);
            let body_200: Value =
                serde_json::from_slice(&to_bytes(post_200.into_body(), 65536).await.unwrap())
                    .unwrap();
            assert_eq!(body_200["worker"], "codex-1");

            // Second distinct request on already handed-off worker -> HTTP 409 with Chinese error.
            let post_409 = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/cli-agents/teams/run_http/workers/agy-1/handoff")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"requestId": "http-dup", "engine": "codex"}).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(post_409.status(), StatusCode::CONFLICT);
            let body_409: Value =
                serde_json::from_slice(&to_bytes(post_409.into_body(), 65536).await.unwrap())
                    .unwrap();
            assert!(body_409["error"].as_str().unwrap().contains("已经换人接手"));
        }
        isolated(scenario).await;
    }
}
