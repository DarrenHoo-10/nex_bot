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

struct Mock(AtomicUsize);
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
            if r.url == "https://github.com/login/device/code"
                && self.0.fetch_add(1, Ordering::SeqCst) > 0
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
            port: Box::new(Mock(AtomicUsize::new(0))),
            transport: Box::new(Mock(AtomicUsize::new(0))),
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
