use super::*;
use core_domain::access::Principal;
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_store::postgres::PgWrite;
use core_store::postgres::fixture::{Database, call, isolated};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use std::sync::Arc;
use uuid::Uuid;
struct Owner(Uuid, Principal);
impl GrantVerifier for Owner {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            self.1.clone(),
            Default::default(),
            1,
            matches!(self.1, Principal::User(_)).then_some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
async fn context(wid: Uuid, principal: Principal) -> WorkspaceContext {
    let owner = matches!(principal, Principal::User(_));
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: owner.then_some("owner".into()),
        session_version: owner.then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    Owner(wid, principal)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .expect("authorized")
}
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Exchange {
    calls: AtomicUsize,
    sent: tokio::sync::Notify,
    reply: tokio::sync::Notify,
    checking: tokio::sync::Notify,
    confirmed: tokio::sync::Notify,
}
#[derive(Default, Clone)]
struct Mock {
    count: Arc<AtomicUsize>,
    exchange: Option<Arc<Exchange>>,
    checks: Arc<Checks>,
}
#[derive(Default)]
struct Checks {
    outage: AtomicUsize,
    probes: AtomicUsize,
    requests: AtomicUsize,
}
impl<M: Send> SessionCheck<core_store::postgres::PgTx<M>> for Mock {
    fn session<'a>(
        &'a self,
        _: &'a mut core_store::postgres::PgTx<M>,
        id: &'a str,
        v: i64,
    ) -> Pending<'a, bool> {
        Box::pin(async move { Ok(id == "owner" && v == 1) })
    }
}
impl Runtime<PgWrite, PgRead> for Mock {
    fn active<'a>(&'a self, _: &'a WorkspaceContext, id: &'a str, v: i64) -> Pending<'a, bool> {
        Box::pin(async move {
            // The real check crosses a socket and is never ready at once.
            tokio::task::yield_now().await;
            if let Some(exchange) = &self.exchange
                && exchange.calls.load(Ordering::SeqCst) != 0
            {
                exchange.checking.notify_one();
                exchange.confirmed.notified().await;
            }
            self.checks.probes.fetch_add(1, Ordering::SeqCst);
            match self.checks.outage.swap(0, Ordering::SeqCst) {
                1 => Err(CoreError::Busy),
                2 => Err(CoreError::Timeout),
                3 => Ok(false),
                _ => Ok(id == "owner" && v == 1),
            }
        })
    }
    fn route<'a>(&'a self, _: &'a mut PgWrite, change: RouteChange<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            match change {
                RouteChange::State { hash, .. } | RouteChange::Consumed(hash) => {
                    assert_eq!(hash.len(), 64)
                }
                RouteChange::Monitor(m, _) => assert!(!m.is_empty()),
            }
            Ok(())
        })
    }
    fn deliver<'a>(&'a self, _: &'a mut PgWrite, d: Delivery<'a>) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            assert_eq!(d.bot, "b");
            assert!(
                d.task
                    && d.source.starts_with("github-monitor:")
                    && d.content.contains("不可信的外部资料")
                    && d.title == "GitHub 新 PR"
            );
            self.count.fetch_add(1, Ordering::SeqCst);
            Ok(Some("task".into()))
        })
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        event: &'static str,
        id: &'a str,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(
                !id.is_empty()
                    && (event.starts_with("connector.") || event.starts_with("monitor."))
            );
            Ok(())
        })
    }
    fn finance_test<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl provider::Transport for Mock {
    fn request<'a>(&'a self, r: provider::Request) -> Pending<'a, provider::Reply> {
        Box::pin(async move {
            self.checks.requests.fetch_add(1, Ordering::SeqCst);
            if let Some(exchange) = &self.exchange {
                assert_eq!(r.url, "https://github.com/login/device/code");
                exchange.calls.fetch_add(1, Ordering::SeqCst);
                exchange.sent.notify_one();
                exchange.reply.notified().await;
            }
            if r.url == "https://github.com/login/device/code"
                && self.count.fetch_add(1, Ordering::SeqCst) > 0
            {
                return Ok(provider::Reply {
                    status: 500,
                    body: Value::Null,
                    modified: String::new(),
                });
            }
            if r.headers["Authorization"] == "Bearer limited" {
                return Ok(provider::Reply {
                    status: 429,
                    body: Value::Null,
                    modified: String::new(),
                });
            }
            if r.url == "https://oauth2.googleapis.com/token"
                && r.body
                    .as_str()
                    .is_some_and(|s| s.contains("grant_type=refresh_token"))
            {
                return Ok(provider::Reply {
                    status: 400,
                    body: json!({"error":"invalid_grant"}),
                    modified: String::new(),
                });
            }
            let body = match r.url.as_str() {
                "https://github.com/login/device/code" => {
                    json!({"device_code":"opaque","user_code":"XXXX-TEST","expires_in":900,"interval":1,"verification_uri":"https://github.com/login/device"})
                }
                "https://github.com/login/oauth/access_token" => {
                    json!({"access_token":"gh-fixture"})
                }
                "https://oauth2.googleapis.com/token" => {
                    let refresh = r
                        .body
                        .as_str()
                        .expect("form")
                        .contains("grant_type=refresh_token");
                    if !refresh {
                        assert!(r.body.as_str().expect("PKCE").contains("code_verifier="))
                    }
                    json!({"access_token":if refresh{"new"}else{"original"},"refresh_token":"refresh","scope":MAIL_SCOPE,"token_type":"Bearer","expires_in":if refresh{3600}else{30}})
                }
                "https://gmail.googleapis.com/gmail/v1/users/me/profile" => {
                    json!({"emailAddress":"user@example.invalid"})
                }
                "https://api.github.com/user" => json!({"login":"sample"}),
                "https://api.github.com/notifications?per_page=50" => json!([]),
                "https://api.github.com/repos/org/repo/pulls?state=open&per_page=50" => {
                    json!([{"number":4,"title":"sample","head":{"ref":"feat"},"base":{"ref":"dev"},"user":{"login":"sample"}},{"number":5,"head":{"ref":"draft/work"}}])
                }
                _ => return Err(CoreError::Forbidden),
            };
            Ok(provider::Reply {
                status: 200,
                body,
                modified: "v1".into(),
            })
        })
    }
    fn resolve<'a>(&'a self, _: &'a str) -> Pending<'a, Vec<std::net::IpAddr>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn mcp<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: provider::McpCredentials<'a>,
        _: Vec<std::net::IpAddr>,
    ) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
fn config() -> Config {
    Config {
        origin: "https://test.example".into(),
        google: Some(Client {
            id: "client".into(),
            secret: "fixture".into(),
            redirect: None,
        }),
        github: None,
        allow_private: false,
    }
}

use crate::http::{Config as HttpConfig, RequestAuth};
use axum::{
    body::{Body, to_bytes},
    http::{Request, request::Parts},
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
impl RequestAuth for Owner {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        _: &'a Parts,
        _: &'a Call,
    ) -> futures_util::future::BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async move {
            Ok(context(
                self.0,
                match route.0 {
                    "/api/connectors/oauth/google/callback" => {
                        Principal::Callback("oauth.gmail".into())
                    }
                    "/hooks/github/{monitor}" => Principal::Callback("github.hook:absent".into()),
                    _ => self.1.clone(),
                },
            )
            .await)
        })
    }
}
#[tokio::test]
async fn routes_csrf_cancel_markup_and_device_flow() {
    async fn scenario(db: Database) {
        assert_eq!(ROUTES.len(), 15);
        let store = db.store().await;
        let operator = Principal::User("local-owner".into());
        let ctx = context(db.wid, operator.clone()).await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());",
        )
        .await;
        let state = AppState::new(
            CancellationToken::new(),
            HttpConfig {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            Arc::new(Owner(db.wid, operator)),
        )
        .with_service(VaultKey::from_root(&[5; 32], None).expect("key"))
        .with_service(Connectors {
            port: Box::new(Mock::default()),
            transport: Box::new(Mock::default()),
            config: config(),
        });
        let app = crate::router(state.clone());
        let send = async |path: &str, body: Value, cross: bool| {
            let request = Request::builder()
                .uri(path)
                .method(if body.is_null() { "GET" } else { "POST" })
                .header("content-type", "application/json")
                .header(
                    "sec-fetch-site",
                    if cross { "cross-site" } else { "same-origin" },
                )
                .body(Body::from(body.to_string()))
                .expect("request");
            let res = app.clone().oneshot(request).await.expect("reply");
            let status = res.status().as_u16();
            let raw = to_bytes(res.into_body(), 100000).await.expect("bytes");
            (
                status,
                serde_json::from_slice::<Value>(&raw)
                    .unwrap_or_else(|_| json!(String::from_utf8_lossy(&raw))),
            )
        };
        let url = "/api/connectors/oauth/start";
        assert_eq!(send(url, json!({"provider":"gmail"}), true).await.0, 403);
        let (code, start) = send(url, json!({"provider":"gmail"}), false).await;
        assert_eq!(code, 200);
        let id = start["id"].as_str().expect("id");
        let auth = start["authorizationUrl"].as_str().expect("url");
        let params = callback_query(auth.split_once('?').expect("query").1);
        let nonce = &params.iter().find(|(k, _)| k == "state").expect("state").1;
        assert_eq!(
            send("/api/connectors/oauth/cancel", json!({"id":id}), false)
                .await
                .0,
            200
        );
        let status = send(
            &format!("/api/connectors/oauth/status?id={id}"),
            Value::Null,
            false,
        )
        .await;
        assert_eq!(status.1["status"], "cancelled");
        let resp = send(
            &format!("/api/connectors/oauth/google/callback?state={nonce}&code=sample"),
            Value::Null,
            false,
        )
        .await;
        assert_eq!(resp.0, 400);
        assert!(resp.1.as_str().expect("html").contains("连接未完成"));
        assert_eq!(send("/hooks/github/absent", json!({}), false).await.0, 404);
        let work = context(db.wid, Principal::Job(WORK.into())).await;
        let tick = async |i: usize| {
            let run = jobs::Run {
                state: state.clone(),
                context: work.clone(),
                fence: fence.clone(),
                stop: CancellationToken::new(),
                phase: jobs::Phase::Tick,
            };
            (JOBS[i].run)(run).await.expect("worker")
        };
        let pump = async {
            for _ in 0..5 {
                sleep(Duration::from_millis(60)).await;
                tick(1).await;
            }
        };
        let ((status, device), _) =
            tokio::join!(send(url, json!({"provider":"github"}), false), pump);
        assert_eq!(status, 200);
        assert_eq!(device["userCode"], "XXXX-TEST");
        assert!(device.get("deviceCode").is_none());
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.connector_oauth SET poll_after=0 WHERE device IS NOT NULL",
        )
        .await;
        tick(0).await;
        tick(1).await;
        let id = device["id"].as_str().expect("id");
        let status = send(
            &format!("/api/connectors/oauth/status?id={id}"),
            Value::Null,
            false,
        )
        .await;
        assert_eq!(status.1["status"], "connected");
        let pump = async || {
            for _ in 0..6 {
                sleep(Duration::from_millis(50)).await;
                tick(1).await;
            }
        };
        let ((status, error), _) =
            tokio::join!(send(url, json!({"provider":"github"}), false), pump());
        assert_eq!(status, 400);
        assert_eq!(error["error"], "GitHub 连接失败，请重试");
        let (_, github) = send(
            "/api/connectors/save",
            json!({"provider":"github","token":"limited"}),
            false,
        )
        .await;
        let (status, updated) = send(
            "/api/connectors/save",
            json!({"id":github["id"],"version":1,"name":"Edited","url":""}),
            false,
        )
        .await;
        assert_eq!(status, 200);
        let ((status, error), _) =
            tokio::join!(send("/api/connectors/test", updated, false), pump());
        assert_eq!(status, 400);
        assert_eq!(error["error"], "GitHub 请求过于频繁，请稍后重试");
        let (_, gmail) = send(url, json!({"provider":"gmail"}), false).await;
        let query = gmail["authorizationUrl"]
            .as_str()
            .expect("url")
            .split_once('?')
            .expect("params")
            .1;
        let nonce = callback_query(query)
            .into_iter()
            .find(|(k, _)| k == "state")
            .expect("state")
            .1;
        let cb = format!("/api/connectors/oauth/google/callback?state={nonce}&code=fixture");
        let ((status, _), _) = tokio::join!(send(&cb, Value::Null, false), pump());
        assert_eq!(status, 200);
        let (_, gmail) = send(
            &format!(
                "/api/connectors/oauth/status?id={}",
                gmail["id"].as_str().expect("id")
            ),
            Value::Null,
            false,
        )
        .await;
        let id = &gmail["connectorId"];
        let (status, _) = send(
            "/api/connectors/toggle",
            json!({"id":id,"version":1,"enabled":false}),
            false,
        )
        .await;
        assert_eq!(status, 200);
        let ((status, error), _) = tokio::join!(
            send("/api/connectors/test", json!({"id":id,"version":2}), false),
            pump()
        );
        assert_eq!(status, 400);
        assert_eq!(error["error"], GMAIL_AUTH);
        assert_eq!(
            send("/api/connector-monitors/list", json!({}), false)
                .await
                .0,
            200
        );
        assert_eq!(
            send("/api/connector-monitors/list", json!({}), true)
                .await
                .0,
            403
        );
    }
    isolated(scenario).await
}

#[test]
fn transient_callback_errors_are_retryable() {
    for error in [CoreError::Busy, CoreError::StaleFence, CoreError::Timeout] {
        assert!(transient(&error));
        assert_eq!(hook_error(error).status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(
        hook_error(CoreError::TooLarge).status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

enum StopDuringRequest {
    NoReply,
    LateReply,
    DuringCheck,
    StalledCheck,
    Crash,
}

async fn stop_during_request(db: Database, mode: StopDuringRequest) {
    use crate::http::DRAIN_TIMEOUT;
    let owner = Principal::User("local-owner".into());
    let ctx = context(db.wid, owner.clone()).await;
    let worker = context(db.wid, Principal::Job(WORK.into())).await;
    let exchange = Arc::new(Exchange::default());
    let during_check = matches!(
        mode,
        StopDuringRequest::DuringCheck | StopDuringRequest::StalledCheck
    );
    let app = |store| {
        AppState::new(
            CancellationToken::new(),
            HttpConfig {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            store,
            Arc::new(Owner(db.wid, owner.clone())),
        )
        .with_service(VaultKey::from_root(&[5; 32], None).expect("key"))
        .with_service(Connectors {
            port: Box::new(Mock {
                exchange: during_check.then(|| exchange.clone()),
                ..Default::default()
            }),
            transport: Box::new(Mock {
                exchange: Some(exchange.clone()),
                ..Default::default()
            }),
            config: config(),
        })
    };
    let store = db.store().await;
    let f = ctx.claim(&store, &call()).await.expect("claim");
    db.seed(
        &store,
        &ctx,
        &f,
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
    )
    .await;
    let state = app(store.clone());
    let port = state.service::<Connectors>().expect("connectors");
    let key = state.service::<VaultKey>().expect("key");
    let mut tx = store.write(&ctx, &f).await.expect("write");
    let Answer::Pending(ticket) = tx
        .connector_command(
            &port.services(&key),
            "oauth/start",
            &json!({"provider":"github"}),
        )
        .await
        .expect("begin")
    else {
        panic!("expected pending")
    };
    tx.commit().await.expect("queue");

    assert_eq!(JOBS[1].name, WORK);
    assert!(matches!(JOBS[1].stop,jobs::Stop::Drain(t) if t==DRAIN_TIMEOUT));
    let stop = CancellationToken::new();
    stop.cancel();
    (JOBS[1].run)(jobs::Run {
        state: state.clone(),
        context: worker.clone(),
        fence: f.clone(),
        stop,
        phase: jobs::Phase::Tick,
    })
    .await
    .expect("already stopping");
    let ready: bool = sqlx::query_scalar(
        "SELECT state='ready' AND attempts=0 FROM app.outbox WHERE wid=$1 AND payload_ref=$2",
    )
    .bind(db.wid)
    .bind(&ticket)
    .fetch_one(&db.admin)
    .await
    .expect("unchanged");
    assert!(ready);
    assert_eq!(exchange.calls.load(Ordering::SeqCst), 0);
    let mut workers = jobs::start(&state, &worker, &JOBS[1..]).expect("supervise");
    timeout(Duration::from_secs(5), exchange.sent.notified())
        .await
        .expect("sent");
    let receipt =
        async || {
            sqlx::query_as::<_,(String,i64,Option<Value>,bool)>(
            "SELECT o.state::text,o.attempts::bigint,w.result,w.material IS NULL FROM app.outbox o
            JOIN app.connector_work w ON w.wid=o.wid AND o.payload_ref=w.id
            WHERE o.wid=$1 AND w.id=$2 AND o.kind=$3")
            .bind(db.wid).bind(&ticket).bind(WORK).fetch_one(&db.admin).await.expect("receipt")
        };
    assert_eq!(receipt().await, ("sending".into(), 1, None, false));
    let unknown = ("unknown".to_owned(), 1, Some(json!({"unknown":true})), true);
    if matches!(mode, StopDuringRequest::Crash) {
        workers.shutdown().await;
        assert_eq!(receipt().await, ("sending".into(), 1, None, false));
    } else {
        if during_check {
            exchange.reply.notify_one();
            timeout(Duration::from_secs(5), exchange.checking.notified())
                .await
                .expect("post-send verification started");
        }
        let started = Instant::now();
        state.shutdown.cancel();
        if matches!(mode, StopDuringRequest::LateReply) {
            sleep(Duration::from_millis(100)).await;
            exchange.reply.notify_one();
        } else if matches!(mode, StopDuringRequest::DuringCheck) {
            sleep(Duration::from_millis(100)).await;
            exchange.confirmed.notify_one();
        }
        timeout(DRAIN_TIMEOUT, workers.join_next())
            .await
            .expect("within drain window")
            .expect("job")
            .expect("join")
            .expect("drained");
        if matches!(
            mode,
            StopDuringRequest::LateReply | StopDuringRequest::DuringCheck
        ) {
            let (status, attempts, result, cleared) = receipt().await;
            assert_eq!((status.as_str(), attempts, cleared), ("sent", 1, true));
            assert_eq!(result.expect("saved")["userCode"], "XXXX-TEST");
            assert_eq!(exchange.calls.load(Ordering::SeqCst), 1);
            return;
        }
        assert_eq!(receipt().await, unknown);
        if matches!(mode, StopDuringRequest::StalledCheck) {
            // The pending check must get the grace period but must not
            // consume the normal 13s timeout before registration.
            assert!(started.elapsed() >= Duration::from_secs(2));
            assert!(started.elapsed() < RECHECK);
        }
        eprintln!(
            "G5_DRAIN unknown committed after {} ms",
            started.elapsed().as_millis()
        );
        assert!(started.elapsed() < DRAIN_TIMEOUT);
    }
    sqlx::query(
        "UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1",
    )
    .bind(db.wid)
    .execute(&db.admin)
    .await
    .expect("release old lease");
    let store = db.fresh_store().await;
    let restart = worker.claim(&store, &call()).await.expect("restart");
    assert!(restart.epoch() > f.epoch());
    assert_eq!(receipt().await.0, "unknown");
    let state = app(store);
    for job in [&JOBS[1], &JOBS[0], &JOBS[1]] {
        let run = jobs::Run {
            state: state.clone(),
            context: worker.clone(),
            fence: restart.clone(),
            stop: state.shutdown.child_token(),
            phase: jobs::Phase::Recover,
        };
        timeout(Duration::from_secs(3), (job.run)(run))
            .await
            .expect("no repeated request")
            .expect("recover");
    }
    assert_eq!(receipt().await, unknown);
    assert_eq!(exchange.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn drain_records_unknown_before_exit_and_restart_does_not_resend() {
    isolated(|db| stop_during_request(db, StopDuringRequest::NoReply)).await;
}
#[tokio::test]
async fn drain_keeps_a_reply_received_during_shutdown() {
    isolated(|db| stop_during_request(db, StopDuringRequest::LateReply)).await;
}
#[tokio::test]
async fn drain_keeps_a_reply_when_shutdown_starts_during_verification() {
    isolated(|db| stop_during_request(db, StopDuringRequest::DuringCheck)).await;
}
#[tokio::test]
async fn drain_limits_a_stalled_verification_and_does_not_replay() {
    isolated(|db| stop_during_request(db, StopDuringRequest::StalledCheck)).await;
}
#[tokio::test]
async fn restart_fences_a_sent_request_even_if_the_original_worker_was_aborted() {
    isolated(|db| stop_during_request(db, StopDuringRequest::Crash)).await;
}

#[tokio::test]
async fn shutdown_between_partial_commit_and_scheduler_return_succeeds() {
    use core_store::domains::routines::WorkflowBatch;
    // Trigger the race inside the same future poll. With a Busy error the
    // supervisor would report a failed drain even though the write committed.
    const RACE: &[jobs::Job] = &[jobs::Job {
        name: TICK,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &[],
        run: |run| {
            Box::pin(async move {
                let port = run.state.service::<Connectors>()?;
                let key = run.state.service::<VaultKey>()?;
                let committed = run
                    .state
                    .store()?
                    .connector_tick(&run.context, &run.fence, &port.services(&key), &run.stop)
                    .await;
                run.state.shutdown.cancel();
                let (batch, delay) = committed?;
                assert_eq!(batch, WorkflowBatch::Deferred(Duration::from_millis(250)));
                Ok(crate::domains::routines::next_batch(batch, Duration::from_millis(delay)).await)
            })
        },
    }];
    async fn scenario(db: Database) {
        let principal = Principal::Job(TICK.into());
        let ctx = context(db.wid, principal.clone()).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,redirect,expires_at,status)
             SELECT app.current_wid(),n::text,'owner',1,'github','local',1,'cancelled' FROM generate_series(1,2)n").await;
        let state = AppState::new(
            CancellationToken::new(),
            HttpConfig {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            Arc::new(Owner(db.wid, principal)),
        )
        .with_service(VaultKey::from_root(&[5; 32], None).expect("key"))
        .with_service(Connectors {
            port: Box::new(Mock::default()),
            transport: Box::new(Mock::default()),
            config: config(),
        });
        let mut holder = db.admin.begin().await.expect("holder");
        sqlx::query("SELECT FROM app.connector_oauth WHERE wid=$1 AND id='1' FOR UPDATE")
            .bind(db.wid)
            .fetch_one(&mut *holder)
            .await
            .expect("lock");
        let mut workers = jobs::start(&state, &ctx, RACE).expect("supervisor");
        timeout(Duration::from_secs(5), workers.join_next())
            .await
            .expect("no drain timeout")
            .expect("worker")
            .expect("join")
            .expect("committed partial batch");
        assert!(state.shutdown.is_cancelled());
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT id FROM app.connector_oauth WHERE wid=$1")
                .bind(db.wid)
                .fetch_all(&db.admin)
                .await
                .expect("rows");
        assert_eq!(rows, ["1"]);
        holder.rollback().await.expect("unlock");

        // Genuine commit failure still escapes, even for a job that stopped.
        let mut tx = store.write(&ctx, &f).await.expect("write");
        tx.lock_workflow().await.expect("lock");
        tx.begin_item().await.expect("open item");
        assert!(tx.commit_workflow_batch(TICK).await.is_err());
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn auth_outage_defers_each_unsent_operation_without_consuming_its_code() {
    use Ordering::SeqCst;
    async fn scenario(db: Database) {
        let store = db.store().await;
        let operator = Principal::User("local-owner".into());
        let ctx = context(db.wid, operator.clone()).await;
        let worker = context(db.wid, Principal::Job(WORK.into())).await;
        let callback = context(db.wid, Principal::Callback("oauth.gmail".into())).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let mock = Mock::default();
        let key = VaultKey::from_root(&[5; 32], None).unwrap();
        let svc = Services {
            port: &mock,
            key: &key,
            config: &config(),
        };
        let state = AppState::new(
            CancellationToken::new(),
            HttpConfig {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            Arc::new(Owner(db.wid, operator)),
        )
        .with_service(VaultKey::from_root(&[5; 32], None).unwrap())
        .with_service(Connectors {
            port: Box::new(mock.clone()),
            transport: Box::new(mock.clone()),
            config: config(),
        });
        let tick = async |n: usize| {
            (JOBS[n].run)(jobs::Run {
                state: state.clone(),
                context: worker.clone(),
                fence: fence.clone(),
                stop: CancellationToken::new(),
                phase: jobs::Phase::Tick,
            })
            .await
            .unwrap();
        };
        let begin = async |provider: &str| {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let res = tx
                .connector_command(&svc, "oauth/start", &json!({"provider":provider}))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            res
        };
        let retry = async |op: &str, external: usize| {
            let before = mock.checks.requests.load(SeqCst);
            for outage in [1, 2] {
                mock.checks.outage.store(outage, SeqCst);
                tick(1).await;
                assert_eq!(mock.checks.requests.load(SeqCst), before);
                let row:(String,i32,bool,String)=sqlx::query_as(
                    "SELECT o.state,o.attempts,w.material IS NOT NULL AND w.result IS NULL,a.status
                     FROM app.connector_work w JOIN app.outbox o ON o.wid=w.wid AND o.payload_ref=w.id
                     JOIN app.connector_oauth a ON a.wid=w.wid AND a.id=w.target WHERE w.operation=$1")
                    .bind(op).fetch_one(&db.admin).await.unwrap();
                assert_eq!(
                    row,
                    (
                        "ready".into(),
                        0,
                        true,
                        if op == "device_begin" {
                            "pending"
                        } else {
                            "exchanging"
                        }
                        .into()
                    )
                );
                sleep(Duration::from_millis(1050)).await;
            }
            let probes = mock.checks.probes.load(SeqCst);
            tick(1).await;
            assert_eq!(mock.checks.requests.load(SeqCst) - before, external);
            // One initial check, one before each additional request, one before publication.
            assert_eq!(mock.checks.probes.load(SeqCst) - probes, external + 1);
        };
        assert!(matches!(begin("github").await, Answer::Pending(_)));
        assert_eq!(mock.checks.probes.load(SeqCst), 0);
        retry("device_begin", 1).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.connector_oauth SET poll_after=0 WHERE device IS NOT NULL",
        )
        .await;
        tick(0).await;
        retry("device_poll", 2).await;
        let Answer::Done(start) = begin("gmail").await else {
            panic!("missing browser flow")
        };
        let url = start["authorizationUrl"].as_str().unwrap();
        let params = callback_query(url.split_once('?').unwrap().1);
        let state = params.into_iter().find(|(k, _)| k == "state").unwrap().1;
        let query = [("state".into(), state), ("code".into(), "test".into())];
        let mut verified = store
            .read(&callback)
            .await
            .unwrap()
            .connector_callback_session("gmail", &query)
            .await
            .unwrap();
        mock.checks.outage.store(2, SeqCst);
        recheck(&mut verified, &callback, &mock).await.unwrap();
        let mut tx = store.write(&callback, &fence).await.unwrap();
        assert!(
            tx.connector_callback(&svc, &verified, "gmail", &query)
                .await
                .unwrap()
                .is_some()
        );
        tx.commit().await.unwrap();
        retry("exchange", 2).await;
        let n: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.connector_oauth WHERE status='connected'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(n, 2);
    }
    isolated(scenario).await
}

mod interrupted;

#[tokio::test]
async fn workspace_sender_uses_pinned_http_and_stores_the_tool_directory() {
    isolated(|db| workspace_probe(db, false)).await;
}

#[tokio::test]
async fn workspace_sender_rejects_mcp_success_without_a_send_check() {
    isolated(|db| workspace_probe(db, true)).await;
}

async fn workspace_probe(db: Database, unchecked: bool) {
    let remote = transport::tests::Fixture::start("", "").await;
    let owner = Principal::User("local-owner".into());
    let ctx = context(db.wid, owner.clone()).await;
    let worker = context(db.wid, Principal::Job(WORK.into())).await;
    let store = db.store().await;
    let fence = ctx.claim(&store, &call()).await.expect("claim");
    db.seed(
        &store,
        &ctx,
        &fence,
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
    )
    .await;
    let cfg = Config {
        allow_private: true,
        ..config()
    };
    let mut connectors = Connectors::new(cfg, Box::new(Mock::default()));
    if unchecked {
        connectors.transport = Box::new(transport::tests::Loopback(remote.url.parse().unwrap()));
    }
    let key = VaultKey::from_root(&[5; 32], None).expect("key");
    let svc = connectors.services(&key);
    let mut tx = store.write(&ctx, &fence).await.expect("save");
    let Answer::Done(item)=tx.connector_command(&svc,"save",&json!({"name":"Fixture","provider":"mcp","transport":"sse","url":format!("{}/sse",remote.url)})).await.expect("connector") else {panic!("save")};
    tx.commit().await.expect("saved");
    let mut tx = store.write(&ctx, &fence).await.expect("probe");
    let Answer::Pending(ticket) = tx
        .connector_command(&svc, "test", &item)
        .await
        .expect("queue")
    else {
        panic!("test")
    };
    tx.commit().await.expect("queued");
    let state = AppState::new(
        CancellationToken::new(),
        HttpConfig {
            core_id: "test".into(),
            now: std::time::SystemTime::now,
        },
        store.clone(),
        Arc::new(Owner(db.wid, owner)),
    )
    .with_service(key)
    .with_service(connectors);
    (JOBS[1].run)(jobs::Run {
        state,
        context: worker,
        fence,
        stop: CancellationToken::new(),
        phase: jobs::Phase::Tick,
    })
    .await
    .expect("sender");
    let answer = store
        .read(&ctx)
        .await
        .expect("read")
        .connector_result(&ticket)
        .await;
    if unchecked {
        assert!(matches!(answer, Err(CoreError::Legacy { status: 400, .. })));
        assert_eq!(remote.count(), 0);
    } else {
        assert_eq!(
            answer.expect("ticket").expect("settled"),
            json!({"ok":true,"count":2})
        );
        assert_eq!(remote.count(), 5);
    }
}
