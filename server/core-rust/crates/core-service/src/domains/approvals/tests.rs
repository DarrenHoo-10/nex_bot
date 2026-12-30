use super::*;
use crate::{
    domains::todos::tests::{Auth, job_context},
    http::{Config, RequestAuth},
    router,
};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use core_domain::domains::vault::{Identity, SessionInfo, Sessions};
use core_store::{
    domains::vault::Audit,
    postgres::fixture::{Database, call, isolated},
};
use core_wire::public::RouteId;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::SystemTime,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const SETTINGS: &str = "/api/cli-agents/auto-approval";
const SEED: &str = include_str!("../../../../../fixtures/D09/approval-parents.sql");
#[derive(Clone, Default)]
struct Fixture(Arc<AtomicUsize>, Option<Arc<Hold>>);
#[derive(Default)]
struct Hold {
    requested: tokio::sync::Notify,
    locked: tokio::sync::Notify,
}

impl Sessions for Fixture {
    fn verify<'a>(&'a self, ctx: &'a WorkspaceContext) -> Pending<'a, SessionInfo> {
        Box::pin(async move {
            Ok(SessionInfo {
                finance: ctx.session().is_some_and(|s| s.id == "finance"),
                device: Some("fixture".into()),
            })
        })
    }
}
impl Runtime<PgWrite> for Fixture {
    fn lock_call<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> Pending<'a, Call> {
        Box::pin(async {
            Ok(Call {
                bot: "b".into(),
                tool: "device.exec".into(),
                args: json!({"action":"device.exec","deviceId":"dev"}),
                argument_hash: "a".repeat(64),
                policy: 1,
                resource: 4,
                live: true,
                device: true,
                local_snapshot: Some(4),
                local_active: Some(4),
                mismatch: false,
                remember_disabled: false,
            })
        })
    }
    fn apply<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, d: &'a Decision<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(!d.allow);
            Ok(())
        })
    }
    fn expired<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
fn model() -> Model {
    Model {
        connection_id: "c".into(),
        model: "local".into(),
        version: 1,
        context_window: 4096,
        max_output: 256,
    }
}
fn review(id: &str) -> Review {
    Review {
        id: id.into(),
        source: "claude".into(),
        tool: "Read".into(),
        summary: if id == "secret" {
            "fixture-value".into()
        } else {
            "cat sec_fetch_site.ts".into()
        },
        detail: Some("read file".into()),
        expires: 9007199254740991,
        origin: Origin::Cli(Box::new(Cli {
            key: "dev:claude:s".into(),
            kind: "permission".into(),
            online: true,
            stopped: false,
            questions: false,
            secret: false,
            options: None,
            link_generation: uuid::Uuid::from_u128(1),
            live_generation: uuid::Uuid::from_u128(1),
            terminal: "term".into(),
            permissions: "standard".into(),
            cwd: ".".into(),
            account_id: None,
            last_message: None,
        })),
        context: json!({"title":if id=="long"{"x".repeat(20000)}else{"test".into()},"worker":{"task":"fixture-value"},"messages":[{"text":"fixture-value"},{"text":"keep me"}],"recent":[{"text":"fixture-value"}]}),
    }
}
impl Availability for Fixture {
    fn check<'a>(&'a self, _: &'a mut PgRead, selection: &'a Value) -> Pending<'a, bool> {
        Box::pin(async move { Ok(model().matches(selection)) })
    }
}
impl Reviewer<PgWrite> for Fixture {
    fn resolve<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> Pending<'a, Option<Model>> {
        Box::pin(async { Ok(Some(model())) })
    }
    fn current<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Review>> {
        Box::pin(async move { Ok(Some(review(id))) })
    }
    fn authorized<'a>(
        &'a self,
        _ctx: &'a WorkspaceContext,
        _review: &'a Review,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn apply_cli<'a>(
        &'a self,
        _: &'a mut PgWrite,
        request: &'a Review,
        result: &'a Verdict,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert_eq!(request.id, "clean");
            assert_eq!(result.decision, "allow");
            Ok(())
        })
    }
}
impl CompletionPort for Fixture {
    fn complete<'a>(&'a self, prompt: &'a Prompt) -> Pending<'a, Completion> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            if let Some(hold) = &self.1 {
                hold.requested.notify_one();
                hold.locked.notified().await;
            }
            assert!(prompt.instruction.contains("单次审批"));
            assert!(!prompt.content.contains("fixture-value"));
            assert_eq!(prompt.content.matches("[敏感内容已省略]").count(), 3);
            assert!(prompt.content.contains("keep me"));
            Ok(Completion {
                output: json!({"decision":"allow","reason":"只读"}).to_string(),
                input: 120,
                output_tokens: 10,
                cache_read: 0,
                cache_write: 0,
            })
        })
    }
}

async fn send(
    app: &axum::Router,
    method: &str,
    path: &str,
    user: &str,
    body: Value,
    expected: u16,
) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", user)
        .header("content-type", "application/json")
        .body(if method == "GET" {
            Body::empty()
        } else {
            Body::from(body.to_string())
        })
        .expect("request");
    let res = app.clone().oneshot(req).await.expect("response");
    assert_eq!(res.status().as_u16(), expected, "{method} {path} {user}");
    serde_json::from_slice(&to_bytes(res.into_body(), 65536).await.expect("body")).expect("JSON")
}
async fn setup(db: &Database, mock: &Fixture) -> (AppState, WorkspaceContext, WriteFence) {
    let store = db.store().await;
    let auth = Arc::new(Auth(db.wid));
    let state = AppState::new(
        CancellationToken::new(),
        Config {
            core_id: "fixture".into(),
            now: SystemTime::now,
        },
        store.clone(),
        auth.clone(),
    )
    .with_service(VaultKey::from_root(&[13; 32], None).expect("key"))
    .with_service(Identity(Box::new(mock.clone())))
    .with_service(Execution(Box::new(mock.clone())))
    .with_service(SettingsModel(Box::new(mock.clone())))
    .with_service(Reviews {
        reviewer: Box::new(mock.clone()),
        model: Box::new(mock.clone()),
    });
    let req = Request::get(SETTINGS)
        .header("authorization", "owner")
        .body(Body::empty())
        .expect("request");
    let ctx = auth
        .authorize(RouteId(SETTINGS), &req.into_parts().0, &call())
        .await
        .expect("auth");
    let f = ctx.claim(&store, &call()).await.expect("claim");
    db.seed(&store, &ctx, &f, SEED).await;
    (state, ctx, f)
}

#[tokio::test]
async fn vault_and_approval_routes_check_owner_and_consume_once() {
    async fn scenario(db: Database) {
        let (state, ctx, f) = setup(&db, &Fixture::default()).await;
        let app = router(state.clone());
        for (user, status) in [("", 401), ("member", 403), ("finance", 403), ("owner", 200)] {
            send(&app, "GET", "/api/secrets", user, Value::Null, status).await;
        }
        let mut tx = state
            .store()
            .expect("store")
            .write(&ctx, &f)
            .await
            .expect("write");
        let card=tx.vault_issue("bot:b",false,&json!({"scene":"test","form":{"fields":[{"key":"p","type":"password","label":"PIN"}]}})).await.expect("issue");
        let id = tx
            .propose_approval("request", &"a".repeat(64), 1)
            .await
            .expect("card");
        tx.commit().await.expect("commit");
        let fill = format!(
            "/api/secret-requests/{}/submit",
            card["requestId"].as_str().expect("id")
        );
        let values = json!({"values":{"p":"fixture-value"}});
        send(&app, "POST", &fill, "finance", values.clone(), 403).await;
        let saved = send(&app, "POST", &fill, "owner", values, 200).await;
        assert!(!saved.to_string().contains("fixture-value"));
        let detail = format!("/api/secrets/{}", saved["itemId"].as_str().expect("id"));
        let metadata = send(&app, "GET", &detail, "owner", Value::Null, 200).await;
        assert!(!metadata.to_string().contains("fixture-value"));
        let ticket = send(
            &app,
            "POST",
            &format!("{detail}/reveal-ticket"),
            "owner",
            json!({}),
            200,
        )
        .await;
        let reveal = format!(
            "/api/secret-requests/{}/reveal",
            ticket["requestId"].as_str().expect("ticket")
        );
        send(&app, "POST", &reveal, "member", json!({}), 403).await;
        let value = send(&app, "POST", &reveal, "owner", json!({}), 200).await;
        assert_eq!(value["ttlMs"], 30000);
        assert_eq!(value["values"]["p"], "fixture-value");
        let replay = send(&app, "POST", &reveal, "owner", json!({}), 409).await;
        assert!(!replay.to_string().contains("fixture-value"));
        let cross = Request::builder()
            .method("PATCH")
            .uri(&detail)
            .header("authorization", "owner")
            .header("sec-fetch-site", "cross-site")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .expect("request");
        assert_eq!(
            app.clone().oneshot(cross).await.expect("reply").status(),
            403
        );
        send(
            &app,
            "PATCH",
            &detail,
            "owner",
            json!({"expectedVersion":1,"scene":"new"}),
            200,
        )
        .await;
        send(
            &app,
            "DELETE",
            &detail,
            "owner",
            json!({"expectedVersion":1}),
            409,
        )
        .await;
        send(
            &app,
            "DELETE",
            &detail,
            "owner",
            json!({"expectedVersion":2}),
            200,
        )
        .await;
        db.seed(
            state.store().expect("store"), &ctx, &f,
            "INSERT INTO app.agent_approval_rules VALUES(app.current_wid(),'rule','b','action','target','operation',1,1,1)",
        ).await;
        for (user, status) in [("member", 403), ("owner", 200), ("owner", 400)] {
            send(
                &app,
                "POST",
                "/api/approvals/revoke",
                user,
                json!({"id":"rule","botId":"b"}),
                status,
            )
            .await;
        }
        let choice = json!({"id":id,"hash":"a".repeat(64),"allow":false});
        for (user, status) in [("member", 403), ("owner", 200), ("owner", 400)] {
            send(&app, "POST", "/api/approvals", user, choice.clone(), status).await;
        }
    }
    isolated(scenario).await
}

#[tokio::test]
async fn review_keeps_one_model_answer_after_two_seconds_of_usage_row_contention() {
    async fn scenario(db: Database) {
        let hold = Arc::new(Hold::default());
        let port = Fixture(Arc::default(), Some(hold.clone()));
        let (state, ctx, fence) = setup(&db, &port).await;
        let key = state.service::<VaultKey>().expect("key");
        let auto = Auto {
            key: &key,
            runtime: &port,
            reviewer: &port,
        };
        let store = state.store().expect("store");
        let mut tx = store.write(&ctx, &fence).await.expect("write");
        tx.save_approval_config(
            &auto,
            &json!({"version":0,"enabled":true,"script":"","selection":null}),
        )
        .await
        .expect("config");
        let body = json!({"scene":"test","form":{"fields":[{"key":"p","type":"password","label":"PIN"}]},"values":{"p":"fixture-value"}});
        tx.vault_create(&key, &body, "user", &Audit::app("user", None))
            .await
            .expect("mask");
        assert_eq!(
            tx.queue_review(&auto, &review("clean"))
                .await
                .expect("enqueue"),
            Gate::Review
        );
        tx.commit().await.expect("save");
        // Use the fixture administrator for the blocking transaction. Ordinary
        // runtime transactions themselves expire after two seconds.
        let blocker = async {
            hold.requested.notified().await;
            let mut lock = db.admin.begin().await.expect("tx");
            sqlx::query(
                "SELECT 1 FROM app.auto_approval_usage WHERE wid=$1 AND status='running' FOR UPDATE",
            )
            .bind(db.wid)
            .execute(&mut *lock)
            .await
            .expect("lock");
            hold.locked.notify_one();
            tokio::time::sleep(Duration::from_secs(2)).await;
            lock.commit().await.expect("release");
        };
        let run = jobs::Run {
            state: state.clone(),
            context: job_context(db.wid).await,
            fence,
            stop: CancellationToken::new(),
            phase: jobs::Phase::Tick,
        };
        tokio::time::timeout(Duration::from_secs(12), async {
            tokio::join!(blocker, async {
                run_reviews(run).await.expect("register result");
            });
        })
        .await
        .expect("no deadlock");
        let history = store
            .read(&ctx)
            .await
            .expect("read")
            .approval_history(&key)
            .await
            .expect("recorded");
        assert_eq!(port.0.load(Ordering::SeqCst), 1);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0]["decision"], "allow");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn background_review_omits_history_and_recovers_without_replay() {
    async fn scenario(db: Database) {
        let port = Fixture::default();
        let (state, ctx, f) = setup(&db, &port).await;
        let app = router(state.clone());
        let config = send(&app, "GET", SETTINGS, "owner", Value::Null, 200).await;
        assert_eq!(config["available"], true);
        let input = json!({"version":0,"script":"","enabled":true,"selection":null});
        send(&app, "PUT", SETTINGS, "member", input.clone(), 403).await;
        send(&app, "PUT", SETTINGS, "owner", input.clone(), 200).await;
        send(&app, "PUT", SETTINGS, "owner", input, 409).await;
        let key = state.service::<VaultKey>().expect("key");
        let auto = Auto {
            key: &key,
            runtime: &port,
            reviewer: &port,
        };
        let store = state.store().expect("store");
        let mut tx = store.write(&ctx, &f).await.expect("write");
        let body = json!({"scene":"test","form":{"fields":[{"key":"p","type":"password","label":"PIN"},{"key":"q","type":"text","label":"label"},{"key":"r","type":"text","label":"area"}]},"values":{"p":"fixture-value","q":"单次审批","r":"的"}});
        tx.vault_create(&key, &body, "user", &Audit::app("user", None))
            .await
            .expect("vault");
        for id in ["clean", "long", "secret"] {
            assert_eq!(
                tx.queue_review(&auto, &review(id)).await.expect("queued"),
                Gate::Review
            )
        }
        tx.commit().await.expect("saved");
        let job = job_context(db.wid).await;
        let run = |phase| jobs::Run {
            state: state.clone(),
            context: job.clone(),
            fence: f.clone(),
            phase,
            stop: CancellationToken::new(),
        };
        let worker = JOBS.iter().find(|j| j.name == REVIEW).expect("job");
        let stopped = run(jobs::Phase::Tick);
        stopped.stop.cancel();
        assert!((worker.run)(stopped).await.expect("stop").is_none());
        assert_eq!(port.0.load(Ordering::SeqCst), 0);
        (worker.run)(run(jobs::Phase::Tick)).await.expect("tick");
        let history = send(
            &app,
            "GET",
            &format!("{SETTINGS}/history"),
            "owner",
            Value::Null,
            200,
        )
        .await;
        assert_eq!(history.as_array().expect("log").len(), 3);
        let log = history.to_string();
        assert!(
            log.contains("审批上下文过长") && log.contains("包含敏感信息") && log.contains("只读")
        );
        assert!(!log.contains("fixture-value"));
        let mut tx = store.write(&ctx, &f).await.expect("write");
        tx.queue_review(&auto, &review("restart"))
            .await
            .expect("queue");
        tx.commit().await.expect("commit");
        for phase in [jobs::Phase::Recover, jobs::Phase::Tick] {
            (worker.run)(run(phase)).await.expect("resume");
        }
        assert_eq!(port.0.load(Ordering::SeqCst), 1);
    }
    isolated(scenario).await
}
