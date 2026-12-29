use crate::http::Required;
use crate::{
    http::{self, AppState, Config, RequestAuth, Route, Timeout, jobs},
    router,
};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, request::Parts},
    routing::post,
};
use core_domain::{
    CoreError, Result,
    access::{
        Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification, WorkspaceContext,
        WriteFence,
    },
    ports::{Authorize, Call},
};
use core_store::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) struct Auth(pub(crate) Uuid);

impl GrantVerifier for Auth {
    async fn verify(&self, request: Verification<'_>, _: &Call) -> Result<Grant> {
        if request.signed.signature != b"fixture" {
            return Err(CoreError::Unauthorized);
        }
        if request.envelope.route == "JOB /recovery" {
            return Ok(request.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("example".into()),
                Default::default(),
                1,
                None,
            ));
        }
        let session_id = request
            .envelope
            .session_id
            .as_deref()
            .ok_or(CoreError::Unauthorized)?;
        let id = match session_id {
            "owner" | "finance" => "local-owner",
            "member" => "member",
            _ => return Err(CoreError::Unauthorized),
        };
        Ok(request.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::User(id.into()),
            Default::default(),
            1,
            Some(Session {
                id: session_id.into(),
                version: 1,
            }),
        ))
    }
}
impl RequestAuth for Auth {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        parts: &'a Parts,
        call: &'a Call,
    ) -> BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async move {
            let session_id = parts
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .ok_or(CoreError::Unauthorized)?;
            let raw = serde_json::to_vec(&RouteEnvelope {
                version: ROUTE_VERSION,
                wid: self.0,
                target: Target::Workspace,
                route: format!("{} {}", parts.method, route.0),
                session_id: Some(session_id.into()),
                session_version: Some(1),
                cut_epoch: 1,
                request_id: Uuid::from_u128(42),
                deadline: i64::MAX,
                nonce: "fixture".into(),
            })
            .map_err(|_| CoreError::Internal)?;
            self.check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                parts.method.as_str(),
                route,
                call,
            )
            .await
        })
    }
}

const SEED:&str="
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'c','b','local-owner','open');
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,result_summary,created_at,deadline_at,ended_at)
VALUES(app.current_wid(),'t','b','local-owner','c','failed','private fixture',1,100,2);
INSERT INTO app.memory_forgotten_tasks VALUES(app.current_wid(),'t');
INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,priority,status,task_id,created_at,updated_at,deleted_at)
VALUES(app.current_wid(),'a','personal','local-owner','待办','普通','todo','t',5,6,NULL),
      (app.current_wid(),'b','personal','local-owner','删除','普通','todo',NULL,6,6,7);
INSERT INTO app.todo_events(wid,todo_id,label,created_at) VALUES(app.current_wid(),'a','first',1),(app.current_wid(),'a','last',2);
INSERT INTO app.chat_attachments VALUES(app.current_wid(),'p','image','image/png',42);
INSERT INTO app.todo_attachments VALUES(app.current_wid(),'a','p',0,1);";

#[tokio::test]
async fn authorized_list_projects_legacy_fields() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let auth = Arc::new(Auth(db.wid));
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "public".into(),
                now: || SystemTime::UNIX_EPOCH + Duration::from_secs(17 * 3600),
            },
            store.clone(),
            auth.clone(),
        );
        let app = router(state.clone());
        let request = |id: &str| {
            Request::get("/api/todos")
                .header("authorization", id)
                .header("x-request-id", "spoofed")
                .body(Body::empty())
                .expect("fixture")
        };
        let ctx = auth
            .authorize(
                RouteId("/api/todos"),
                &request("owner").into_parts().0,
                &call(),
            )
            .await
            .expect("verified");
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        for (user, status) in [("", 401), ("member", 403), ("owner", 200)] {
            let reply = app.clone().oneshot(request(user)).await.expect("reply");
            assert_eq!(reply.status().as_u16(), status);
            let id = &reply.headers()["x-request-id"];
            assert_ne!(id, "spoofed");
            assert_eq!(
                id == Uuid::from_u128(42).to_string().as_str(),
                status != 401
            );
            let bytes = to_bytes(reply.into_body(), 8192).await.expect("bounded");
            let body: Value = serde_json::from_slice(&bytes).expect("JSON");
            if status == 403 {
                assert_eq!(body, json!({"error":"此账号没有管理待办的权限"}));
            }
            if status == 200 {
                assert_eq!(
                    body,
                    json!({"items":[{"id":"a","title":"待办","description":"","owner":"me","date":"1970-01-02",
                    "priority":"普通","status":"todo","version":1,"steps":[],"taskId":"t","taskStatus":"failed","result":"",
                    "createdAt":5,"updatedAt":6,"log":["last","first"],"attachments":[{"id":"p","name":"image",
                    "mime":"image/png","size":42,"url":"/api/attachments/p","previewUrl":"/api/attachments/p?preview=1&compact=1"}]}]})
                );
            }
        }
        let writes = http::router(
            &[&[Route::new("/write", Timeout::Normal, || {
                post(
                    |Required(fence): Required<WriteFence>,
                     Required(id): Required<http::RequestId>| async move {
                        assert_eq!(id.0, Uuid::from_u128(42));
                        assert_eq!(fence.epoch(), 1);
                        StatusCode::NO_CONTENT
                    },
                )
            })]],
            state.clone(),
        );
        let post = || {
            Request::post("/write")
                .header("authorization", "owner")
                .body(Body::empty())
                .expect("fixture")
        };
        assert_eq!(
            writes
                .clone()
                .oneshot(post())
                .await
                .expect("write")
                .status(),
            StatusCode::NO_CONTENT
        );
        let mut notices = store.subscribe();
        let mut workers = jobs::start(&state, &ctx, JOBS).expect("registry");
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut phases = Vec::new();
            while phases.len() < 2 {
                let notice = notices.recv().await.expect("committed wake");
                if notice.topic != "state" {
                    phases.push(notice.topic);
                }
            }
            assert_eq!(phases, ["recover", "tick"]);
        })
        .await
        .expect("running");
        db.permit.revoked.cancel();
        assert!(matches!(
            workers.join_next().await,
            Some(Ok(Err(CoreError::StaleFence)))
        ));
        assert_eq!(
            writes.oneshot(post()).await.expect("stopped").status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    isolated(scenario).await;
}

const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "test",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Every(Duration::from_secs(60)),
    stop: jobs::Stop::Cancel,
    wake_topics: &[],
    run: |run| {
        Box::pin(async move {
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            tx.notify_on_commit(match run.phase {
                jobs::Phase::Recover => "recover",
                jobs::Phase::Tick => "tick",
            });
            tx.commit().await?;
            Ok(None)
        })
    },
}];

#[tokio::test]
async fn sleeping_owner_revokes_streams_and_drains_before_error_exit() {
    check_stream_close(true).await;
}

#[tokio::test]
async fn revocation_closes_streams_without_a_shutdown_signal() {
    check_stream_close(false).await;
}

async fn check_stream_close(sleep: bool) {
    use axum::{extract::ws::WebSocketUpgrade, http::header, routing::get};
    use futures_util::{StreamExt, stream};
    use std::sync::atomic::{AtomicBool, Ordering};
    static SLEPT: AtomicBool = AtomicBool::new(false);
    isolated(move |db| async move {
        let stop = CancellationToken::new();
        let state = AppState::new(
            stop.clone(),
            Config {
                core_id: "public".into(),
                now: || {
                    SystemTime::UNIX_EPOCH
                        + Duration::from_secs(if SLEPT.load(Ordering::SeqCst) { 16 } else { 0 })
                },
            },
            db.store().await,
            Arc::new(Auth(db.wid)),
        );
        let state = state.with_service(jobs::Authorization(job_context(db.wid).await));
        let app = http::router(
            &[&[
                Route::new("/events", Timeout::Stream, || {
                    get(|| async {
                        (
                            [(header::CONTENT_TYPE, "text/event-stream")],
                            Body::from_stream(stream::pending::<
                                std::result::Result<String, std::io::Error>,
                            >()),
                        )
                    })
                })
                .public(),
                Route::new("/ws", Timeout::Stream, || {
                    get(
                        |upgrade: WebSocketUpgrade,
                         Required(ctx): Required<http::StreamContext>| async move {
                            http::websocket(upgrade, ctx, |_| Box::pin(std::future::pending()))
                        },
                    )
                })
                .public(),
            ]],
            state.clone(),
        );
        let response = app
            .clone()
            .oneshot(
                Request::get("/events")
                    .body(Body::empty())
                    .expect("fixture"),
            )
            .await
            .expect("events");
        let mut events = response.into_body().into_data_stream();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let addr = listener.local_addr().expect("addr");
        let shutdown = stop.clone();
        let server = tokio::spawn(async move {
            let server = http::serve(listener, app, stop);
            if sleep {
                http::supervise(&state, server).await
            } else {
                server.await
            }
        });
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
            .await
            .expect("upgrade");
        if sleep {
            SLEPT.store(true, Ordering::SeqCst);
        } else {
            db.permit.revoked.cancel();
        }
        tokio::time::timeout(Duration::from_secs(3), async {
            assert!(events.next().await.is_none());
            assert!(matches!(
                ws.next().await,
                Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
            ));
        })
        .await
        .expect("close streams");
        if !sleep {
            assert!(!shutdown.is_cancelled());
            shutdown.cancel();
        }
        let result = tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .expect("drain")
            .expect("join");
        assert_eq!(result.is_err(), sleep);
        assert!(db.permit.revoked.is_cancelled());
    })
    .await;
}

#[tokio::test]
async fn readme_example_oneshot_and_registered_jobs() {
    use crate::registration_example::{JOBS, ROUTES, Source};
    isolated(|db| async move {
        let store = db.store().await;
        let auth = Arc::new(Auth(db.wid));
        let ctx = job_context(db.wid).await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let stop = CancellationToken::new();
        let state = AppState::new(
            stop.clone(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            store.clone(),
            auth,
        )
        .with_service(Source("example"));
        assert!(jobs::run_registered(&state, &[JOBS], async { Ok(()) }).is_err());
        let state = state.with_service(jobs::Authorization(ctx));
        let app = http::router(&[ROUTES], state.clone());
        for (req, expected) in [
            (
                Request::get("/api/example/cursor")
                    .header("authorization", "owner")
                    .body(Body::empty()),
                json!({"cursor":0}),
            ),
            (
                Request::post("/api/example/receipt")
                    .header("authorization", "owner")
                    .body(Body::from(r#"{"event":"one","receipt":"ack"}"#)),
                json!({"receipt":"ack"}),
            ),
        ] {
            let reply = app
                .clone()
                .oneshot(req.expect("request"))
                .await
                .expect("reply");
            assert_eq!(reply.status(), 200);
            assert_eq!(
                serde_json::from_slice::<Value>(
                    &to_bytes(reply.into_body(), 1024).await.expect("body")
                )
                .expect("json"),
                expected
            );
        }
        // Tower oneshot has no upgraded transport. Axum should only reject
        // the handshake, never a missing context or server drain extension.
        let request = Request::get("/api/example/stream")
            .header("authorization", "owner")
            .header("connection", "upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .body(Body::empty())
            .expect("request");
        let reply = app.clone().oneshot(request).await.expect("reply");
        assert_eq!(reply.status(), StatusCode::UPGRADE_REQUIRED);
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("socket");
        let endpoint = format!(
            "ws://{}/api/example/stream",
            listener.local_addr().expect("addr")
        );
        let mut upgrade = endpoint.into_client_request().expect("upgrade");
        upgrade.headers_mut().insert(
            "authorization",
            axum::http::HeaderValue::from_static("owner"),
        );
        let running = tokio::spawn(http::serve(listener, app, stop.clone()));
        let (mut socket, _) = tokio_tungstenite::connect_async(upgrade)
            .await
            .expect("actual upgrade");
        socket
            .send(Message::Text("cursor".into()))
            .await
            .expect("query");
        let reply = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("reply");
        assert!(matches!(reply,Some(Ok(Message::Text(s))) if s=="0"));
        socket.close(None).await.expect("close");
        let mut notices = store.subscribe();
        let server = async move {
            let mut phases = Vec::new();
            while phases.len() < 2 {
                let topic = notices.recv().await.expect("notice").topic;
                if topic != "state" {
                    phases.push(topic);
                }
            }
            assert_eq!(phases, ["recovered", "scanned"]);
            stop.cancel();
            Ok(())
        };
        tokio::time::timeout(
            Duration::from_secs(5),
            jobs::run_registered(&state, &[&[], JOBS], server).expect("valid job registry"),
        )
        .await
        .expect("bounded")
        .expect("drain");
        running.await.expect("join").expect("shutdown");
    })
    .await;
}

#[tokio::test]
async fn due_job_only_wakes_on_committed_topic() {
    use tokio::sync::mpsc;
    const DUE: &[jobs::Job] = &[jobs::Job {
        name: "example.due",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &[],
        run: |run| {
            Box::pin(async move {
                if matches!(run.phase, jobs::Phase::Tick) {
                    run.state
                        .service::<mpsc::UnboundedSender<()>>()?
                        .send(())
                        .expect("tick");
                }
                Ok(Some(
                    tokio::time::Instant::now() + Duration::from_secs(3600),
                ))
            })
        },
    }];
    isolated(|db| async move {
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("lease");
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let (send, mut ticks) = mpsc::unbounded_channel::<()>();
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            store.clone(),
            Arc::new(Auth(db.wid)),
        )
        .with_service(send);
        let mut tasks = jobs::start(&state, &ctx, DUE).expect("jobs");
        let limit = Duration::from_secs(3);
        assert_eq!(
            tokio::time::timeout(limit, ticks.recv())
                .await
                .expect("initial"),
            Some(())
        );
        let mut write = store.write(&ctx, &fence).await.expect("begin");
        write.notify_on_commit("example.due");
        assert!(
            tokio::time::timeout(Duration::from_millis(25), ticks.recv())
                .await
                .is_err()
        );
        write.commit().await.expect("commit");
        assert_eq!(
            tokio::time::timeout(limit, ticks.recv())
                .await
                .expect("woken"),
            Some(())
        );
        state.shutdown.cancel();
        assert!(matches!(tasks.join_next().await, Some(Ok(Ok(())))));
    })
    .await;
}
pub(crate) async fn job_context(wid: Uuid) -> WorkspaceContext {
    let auth = Auth(wid);
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "JOB /recovery".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "fixture".into(),
    })
    .expect("fixture envelope");
    auth.check(
        SignedEnvelope {
            raw: &raw,
            signature: b"fixture",
        },
        "JOB",
        RouteId("/recovery"),
        &call(),
    )
    .await
    .expect("job")
}
#[path = "commands_test.rs"]
mod commands_test;
