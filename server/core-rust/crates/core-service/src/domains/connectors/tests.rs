use super::*;
use core_domain::access::Principal;
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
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

#[derive(Default, Clone)]
struct Mock(Arc<AtomicUsize>, Arc<Checks>);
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
            self.1.probes.fetch_add(1, Ordering::SeqCst);
            match self.1.outage.swap(0, Ordering::SeqCst) {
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
            self.0.fetch_add(1, Ordering::SeqCst);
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
            self.1.requests.fetch_add(1, Ordering::SeqCst);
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
        _: &'a str,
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
    }
    isolated(scenario).await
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
            let before = mock.1.requests.load(SeqCst);
            for outage in [1, 2] {
                mock.1.outage.store(outage, SeqCst);
                tick(1).await;
                assert_eq!(mock.1.requests.load(SeqCst), before);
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
            let probes = mock.1.probes.load(SeqCst);
            tick(1).await;
            assert_eq!(mock.1.requests.load(SeqCst) - before, external);
            // One initial check, one before each additional request, one before publication.
            assert_eq!(mock.1.probes.load(SeqCst) - probes, external + 1);
        };
        assert!(matches!(begin("github").await, Answer::Pending(_)));
        assert_eq!(mock.1.probes.load(SeqCst), 0);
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
        mock.1.outage.store(2, SeqCst);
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
