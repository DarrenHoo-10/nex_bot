use super::*;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request as HttpRequest},
};
use core_domain::access::{Principal, Session};
use core_service::{
    domains::identity::{EdgeEndpoint, WorkspaceAuth},
    http as wh,
};
use core_store::postgres::fixture::{Database, call, isolated};
use core_wire::domains::identity::{Client, ENVELOPE, SIGNATURE};
use std::net::SocketAddr;
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

mod canary_login;
mod contention;
mod csp;
mod delivery;
mod feishu;
mod finance_proxy;
mod login_recovery;
mod resolution;
mod route_inventory;
mod service_auth;
mod speech;
mod unified_cutover;
mod unified_delete;
mod unified_edge;
mod unified_public_assets;
#[cfg(feature = "site")]
mod unified_signup;
struct Dependencies;
impl Devices for Dependencies {
    fn list<'a>(&'a self, _: &'a [Client], _: &'a str, _: &'a Call) -> Pending<'a, Value> {
        Box::pin(async { Ok(json!([])) })
    }
    fn login<'a>(&'a self, _: Option<&'a str>, _: &'a Call) -> Pending<'a, DeviceSnapshot> {
        Box::pin(async {
            Ok(DeviceSnapshot {
                online: Default::default(),
                name: None,
            })
        })
    }
}
struct AccountDevices(Uuid);
impl Devices for AccountDevices {
    fn list<'a>(
        &'a self,
        clients: &'a [Client],
        current: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            let mut cards = vec![
                json!({"deviceId":self.0, "online":false, "isCurrent":false}),
                json!({"deviceId":"host", "online":false, "isCurrent":false, "isHost":true}),
                json!({"deviceId":"sleeping", "online":false, "isCurrent":false, "wakeable":true}),
            ];
            cards.extend(clients.iter().map(|c| {
                json!({
                    "sessionId":c.session_id, "online":false, "isCurrent":c.session_id == current
                })
            }));
            Ok(Value::Array(cards))
        })
    }
    fn login<'a>(
        &'a self,
        instance: Option<&'a str>,
        call: &'a Call,
    ) -> Pending<'a, DeviceSnapshot> {
        Dependencies.login(instance, call)
    }
}
impl LegacyAccounts for Dependencies {
    fn prepare_refresh<'a>(
        &'a self,
        _: Uuid,
        s: &'a Session,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Login> {
        Box::pin(async move {
            Ok(Login {
                needs_nickname: false,
                session_id: s.id.clone(),
                token: "legacy-next".into(),
                version: 1,
                expires_at: now() + MONTH,
                core_id: "core".into(),
                protocol: "native-v1".into(),
            })
        })
    }
    fn confirm_refresh<'a>(
        &'a self,
        _: Uuid,
        _: &'a Session,
        next: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert_eq!(next, hash("legacy-next"));
            Ok(())
        })
    }
    fn logout<'a>(&'a self, _: Uuid, _: &'a Session, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Busy) })
    }
    fn quarantine<'a>(&'a self, _: Uuid, _: Uuid, _: bool, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn enroll<'a>(&'a self, _: Uuid, _: &'a str, _: &'a str, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn accept<'a>(&'a self, g: LegacyGrant<'a>, _: &'a Call) -> Pending<'a, Login> {
        Box::pin(async move {
            if g.upstream.subject != "new" {
                return Err(CoreError::Forbidden);
            }
            if g.name == "Auto device" {
                assert_eq!(g.new_account, Some(""));
                assert_eq!(
                    g.instance,
                    Some(hash("f9876543-1234-4123-8123-123456789abc").as_str())
                );
                assert_eq!(g.upstream.email.as_deref(), Some("new@example.org"));
            } else {
                assert!(g.new_account.is_none());
            }
            Ok(Login {
                needs_nickname: g.new_account.is_some(),
                token: "enrolled".into(),
                session_id: "new-client".into(),
                version: 1,
                protocol: "native-v1".into(),
                core_id: "core".into(),
                expires_at: now() + MONTH,
            })
        })
    }
    fn prepare_revoke<'a>(
        &'a self,
        _: Uuid,
        _: &'a Session,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn prepare_delete<'a>(
        &'a self,
        _: Uuid,
        _: Uuid,
        _: &'a Session,
        t: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Upstream> {
        Box::pin(async move {
            Ok(Upstream {
                cookie: if t == "unscoped" {
                    "a".repeat(64)
                } else {
                    format!("nexbot_{}", "3".repeat(64))
                },
                subject: "old".into(),
                csrf: "csrf".into(),
                expires_at: now() + MONTH,
                display_name: "Old".into(),
                email: None,
                is_internal: false,
            })
        })
    }
}
async fn socket() -> (TcpListener, SocketAddr) {
    let s = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = s.local_addr().unwrap();
    (s, addr)
}
fn serve(listener: TcpListener, router: Router) -> JoinHandle<()> {
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}
fn key(b: u8) -> Key {
    Key::new(&[b; 32]).unwrap()
}
fn signed_quarantine_hold(h: &HeaderMap, deletion_id: &str) -> Value {
    let proof = Proof::decode(
        h[ENVELOPE].to_str().unwrap(),
        h[SIGNATURE].to_str().unwrap(),
    )
    .unwrap();
    let env: core_wire::internal::RouteEnvelope =
        serde_json::from_slice(proof.signed().raw).unwrap();
    let body = json!({
        "ok": true,
        "wid": env.wid.to_string(),
        "deletionId": deletion_id,
        "held": true,
        "isolated": true,
        "wecomStopped": true,
    })
    .to_string();
    let sig = core_domain::domains::wecom::sign_legacy_reply(&key(2), &env, &body);
    json!({"proof": sig, "body": body})
}
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
#[derive(Default)]
struct Counters {
    public_account: std::sync::atomic::AtomicBool,
    resume: tokio::sync::Notify,
    status: AtomicUsize,
    slow_status: std::sync::atomic::AtomicBool,
    slow_started: tokio::sync::Notify,
    session_response: AtomicUsize,
    password_exchanges: AtomicUsize,
    apple_enabled: std::sync::atomic::AtomicBool,
    apple_exchanges: AtomicUsize,
    logout: AtomicUsize,
    hold_logout: std::sync::atomic::AtomicBool,
    logout_started: tokio::sync::Notify,
    logout_response: AtomicUsize,
    registrations: AtomicUsize,
    email_continue: AtomicUsize,
    register_code: AtomicUsize,
    email_continue_error: Mutex<Option<(u16, String)>>,
    email_continue_response: Mutex<Option<(u16, Value)>>,
    email_continue_404: std::sync::atomic::AtomicBool,
    seen_email_continue_nonces: Mutex<std::collections::HashSet<String>>,
    email_continue_attestations: Mutex<Vec<(String, String)>>,
    sms: AtomicUsize,
    exchange: AtomicUsize,
    code: AtomicUsize,
    choice: AtomicUsize,
    delete: AtomicUsize,
    delete_sent: AtomicUsize,
    hold_delete: std::sync::atomic::AtomicBool,
    delete_started: tokio::sync::Notify,
    links: AtomicUsize,
}
struct Fixture {
    auth: Arc<WorkspaceAuth>,
    counts: Arc<Counters>,
    g: Arc<Gateway>,
    public: Router,
    private: Router,
    workspace: Router,
    servers: Vec<JoinHandle<()>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for h in &self.servers {
            h.abort()
        }
    }
}
fn registration_reply(data: Value, code: bool) -> (axum::http::StatusCode, Json<Value>) {
    use axum::http::StatusCode;
    let email = data["email"].as_str().unwrap_or_default();
    let error = match email {
        "closed@example.org" => Some((503, "registration_unavailable")),
        "invited@example.org" => Some((403, "invalid_invite")),
        "taken@example.org" if !code => Some((409, "exists")),
        "busy@example.org" => Some((429, "busy")),
        "broken@example.org" => Some((500, "other")),
        _ => None,
    };
    if let Some((status, code)) = error {
        return (
            StatusCode::from_u16(status).unwrap(),
            Json(json!({"error":code})),
        );
    }
    let mut expected = json!({"email":email});
    if !code {
        expected["displayName"] = if email == "dev@example.org" {
            json!("Dev")
        } else {
            json!(default_name("", email))
        };
        expected["code"] = json!("123456");
        expected["password"] = json!("synthetic");
    }
    if data != expected {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid_request"})),
        );
    }
    (
        if code {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        Json(json!({"status":if code{"accepted"}else{"registered"}})),
    )
}
async fn fixture(db: &Database) -> Fixture {
    fixture_with_receivers(db, Arc::new(Dependencies), None).await
}
async fn unattested_fixture(db: &Database) -> Fixture {
    fixture_full(
        db,
        Arc::new(Dependencies),
        None,
        false,
        None,
        &[("GET", "/api/thing/{id}")],
        None,
        false,
    )
    .await
}
async fn fixture_with_receivers(
    db: &Database,
    receiver: Arc<dyn IdentityChanges>,
    node_router: Option<Router>,
) -> Fixture {
    fixture_settings(db, receiver, node_router, false, None).await
}
async fn sms_fixture(db: &Database) -> Fixture {
    fixture_settings(db, Arc::new(Dependencies), None, true, None).await
}
async fn fixture_settings(
    db: &Database,
    receiver: Arc<dyn IdentityChanges>,
    node_router: Option<Router>,
    phone_enabled: bool,
    workspace_router: Option<Router>,
) -> Fixture {
    fixture_routes(
        db,
        receiver,
        node_router,
        phone_enabled,
        workspace_router,
        &[("GET", "/api/thing/{id}")],
    )
    .await
}
async fn fixture_routes(
    db: &Database,
    receiver: Arc<dyn IdentityChanges>,
    node_router: Option<Router>,
    phone_enabled: bool,
    workspace_router: Option<Router>,
    templates: &[(&'static str, &'static str)],
) -> Fixture {
    fixture_full(
        db,
        receiver,
        node_router,
        phone_enabled,
        workspace_router,
        templates,
        Some(&[9; 32]),
        false,
    )
    .await
}
#[allow(clippy::too_many_arguments)]
async fn fixture_full(
    db: &Database,
    receiver: Arc<dyn IdentityChanges>,
    node_router: Option<Router>,
    phone_enabled: bool,
    workspace_router: Option<Router>,
    templates: &[(&'static str, &'static str)],
    provider_secret: Option<&[u8]>,
    unified: bool,
) -> Fixture {
    fixture_with_signup(
        db,
        receiver,
        node_router,
        phone_enabled,
        workspace_router,
        templates,
        provider_secret,
        unified,
        None,
    )
    .await
}
#[allow(clippy::too_many_arguments)]
async fn fixture_with_signup(
    db: &Database,
    receiver: Arc<dyn IdentityChanges>,
    node_router: Option<Router>,
    phone_enabled: bool,
    workspace_router: Option<Router>,
    templates: &[(&'static str, &'static str)],
    provider_secret: Option<&[u8]>,
    unified: bool,
    signup: Option<(Backend, String)>,
) -> Fixture {
    let (issuer, addr) = socket().await;
    let (edge, internal) = socket().await;
    let (w, workspace_addr) = socket().await;
    let (n, node) = socket().await;
    let primary: Uuid =
        sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'")
            .fetch_one(&db.admin)
            .await
            .unwrap();
    let w_ctx = core_store::test_support::workspace(primary, 1).0;
    let w_fence = w_ctx.claim(&db.other, &call()).await.unwrap();
    db.seed(
        &db.other,
        &w_ctx,
        &w_fence,
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
    )
    .await;
    let legacy = Uuid::new_v4();
    sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,'legacy','legacy','core')").bind(legacy).execute(&db.admin).await.unwrap();

    let mut provider = ProviderClient::new(provider_secret).unwrap();
    provider.base = format!("http://{addr}");
    let counts = Arc::new(Counters::default());
    let counters = counts.clone();
    let signup_enabled = signup.is_some();
    let login = |who: &str, n: &str| {
        (
            [(
                "set-cookie",
                format!(
                    "nexbot_session=nexbot_{}; HttpOnly; Max-Age=6000000",
                    n.repeat(64)
                ),
            )],
            Json(
                json!({"user":{"userId":who,"displayName":"Login name","isInternal":true},"csrfToken":"csrf"}),
            ),
        )
    };
    use axum::{Extension, http::StatusCode, response::IntoResponse};
    type Stats = Extension<Arc<Counters>>;
    let server=Router::new()
        .route(provider::PASSWORD,post(move |Extension(stats):Stats,Json(v):Json<Value>|async move{
            stats.password_exchanges.fetch_add(1,SeqCst);
            match v["email"].as_str() {
                Some("badpassword@example.org")=>return StatusCode::UNAUTHORIZED.into_response(),
                Some("new@example.org")=>login("new","4"),
                Some("mismatch@example.org")=>login("other","1"),
                Some("refused@example.org")=>login("old","3"),
                _=>login("one","1"),
            }.into_response()
        }))
        .route("/v1/nexbot/session",get(move |h:HeaderMap,Extension(stats):Stats|async move{
            let cookie=h["cookie"].to_str().unwrap();
            assert!(cookie.starts_with("nexbot_session="));
            let id=if cookie.ends_with('3'){"old"}else if cookie.ends_with('4'){"new"}else{"one"};
            stats.status.fetch_add(1,SeqCst);
            if stats.slow_status.swap(false,SeqCst) {
                stats.slow_started.notify_one();
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let status=stats.session_response.swap(0,SeqCst);
            if status>=400 {return StatusCode::from_u16(status as u16).unwrap().into_response();}
            let id=if status==1 {"different"}else{id};
            Json(json!({"user":{"userId":id,"displayName":"Login name","isInternal":!stats.public_account.load(SeqCst)}})).into_response()
        }))
        .route("/v1/nexbot/logout",post(|Extension(c):Stats|async move{
            c.logout.fetch_add(1,SeqCst);
            if c.hold_logout.load(SeqCst) {
                c.logout_started.notify_one();
                c.resume.notified().await;
            }
            (StatusCode::from_u16(c.logout_response.load(SeqCst) as u16).unwrap_or(StatusCode::OK),Json(json!({})))
        }))
        .route(provider::DELETE,post(|Extension(c):Stats|async move{
            c.delete_sent.fetch_add(1,SeqCst);
            if c.hold_delete.load(SeqCst) {
                c.delete_started.notify_one();
                c.resume.notified().await;
            }
            let status=c.delete.load(SeqCst) as u16;
            (StatusCode::from_u16(status).unwrap(),Json(json!({"error":"admin_cannot_delete"})))
        }))
        .route(provider::APPLE,post(move|Extension(c):Stats|async move{
            c.apple_exchanges.fetch_add(1,SeqCst);
            login("one","1")
        }))
        .route(provider::SMS,post(|Extension(c):Stats|async move{c.sms.fetch_add(1,SeqCst);Json(json!({}))}))
        .route(provider::SMS_LOGIN,post(|Extension(c):Stats|async move{
            c.code.fetch_add(1,SeqCst);
            c.resume.notified().await;
            (StatusCode::ACCEPTED,Json(json!({"status":"choose_account","provider":"phone","ticket":"a".repeat(43),"expiresAt":now()+60000})))
        }))
        .route(provider::CHOICE,post(move |Extension(c):Stats,Json(body):Json<Value>|async move{
            c.choice.fetch_add(1,SeqCst);
            c.resume.notified().await;
            if signup_enabled && body["choice"]=="register" { login("new","4") } else { login("one","1") }
        }))
        .route(provider::EXCHANGE,post(move |Extension(c):Stats,Json(v):Json<Value>|async move{
            c.exchange.fetch_add(1,SeqCst);
            match v["code"].as_str() {
                Some("provider-error-503")=>return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                Some("provider-error-502")=>return StatusCode::BAD_GATEWAY.into_response(),
                Some("provider-error-429")=>return StatusCode::TOO_MANY_REQUESTS.into_response(),
                Some("provider-timeout")=>return std::future::pending().await,
                _=>{}
            }
            if v["code"]=="old-account-12345" {return login("old","3").into_response();}
            if v["code"]=="choose-account-1234" {
                return (StatusCode::ACCEPTED,Json(json!({"status":"choose_account","provider":"google","ticket":"g".repeat(43),"expiresAt":now()+60000}))).into_response();
            }
            if v["code"]!="zyxwvutsrqponmlk" {return StatusCode::NOT_FOUND.into_response()}
            tokio::time::sleep(std::time::Duration::from_millis(70)).await;
            login("one","1").into_response()
        }))
        .route("/v1/nexbot/account/link/start",post(|Extension(c):Stats,Json(v):Json<Value>|async move{
            if v["password"]=="unavailable" {return StatusCode::SERVICE_UNAVAILABLE.into_response();}
            let ticket=if c.links.fetch_add(1,SeqCst)==0 {"t"} else {"u"};
            Json(json!({"ticket":ticket.repeat(43),"expiresAt":now()+60000})).into_response()
        }))
        .route("/v1/nexbot/account/link/confirm",post(|Json(v):Json<Value>|async move{
            if v["ticket"]=="t".repeat(43) {return StatusCode::SERVICE_UNAVAILABLE.into_response();}
            Json(json!({"status":"linked"})).into_response()
        }))
        .layer(Extension(counters))
        .route(
            "/v1/nexbot/providers",
            get(|Extension(c):Stats| async move { ([("connection","close")],Json(json!({"google":true,"phone":true,"appleNative":c.apple_enabled.load(SeqCst)}))) }).layer(Extension(counts.clone())),
        )
        .route(
            provider::EMAIL_CONTINUE,
            post(|Extension(c): Stats, h: HeaderMap, body: axum::body::Bytes| async move {
                use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
                c.email_continue.fetch_add(1, SeqCst);
                if c.email_continue_404.load(SeqCst) {
                    return StatusCode::NOT_FOUND.into_response();
                }
                let secret = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &[9; 32]);
                let header = |name: &str| h.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
                let ip = header("x-nexbot-client-ip");
                let stamp = header("x-nexbot-client-timestamp");
                let sig = header("x-nexbot-client-signature");
                let nonce = header("x-nexbot-client-nonce");
                let body_sig = header("x-nexbot-client-body-signature");
                let stamp_ok = stamp
                    .parse::<i64>()
                    .ok()
                    .is_some_and(|ts| (now() / 1000 - ts).abs() <= 300);
                let client_msg = format!(
                    "nexbot-client-v1\nPOST\n{}\n{ip}\n{stamp}",
                    provider::EMAIL_CONTINUE
                );
                let base_ok = !ip.is_empty()
                    && stamp_ok
                    && sig
                        == URL_SAFE_NO_PAD
                            .encode(ring::hmac::sign(&secret, client_msg.as_bytes()));
                let nonce_ok = nonce.len() == 32
                    && nonce
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'));
                let body_hash = hex(&sha(&body));
                let body_msg = format!(
                    "nexbot-body-v1\nPOST\n{}\n{ip}\n{stamp}\n{nonce}\n{body_hash}",
                    provider::EMAIL_CONTINUE
                );
                let body_ok = body_sig
                    == URL_SAFE_NO_PAD.encode(ring::hmac::sign(&secret, body_msg.as_bytes()));
                let unique_nonce = nonce_ok
                    && c.seen_email_continue_nonces
                        .lock()
                        .await
                        .insert(nonce.to_owned());
                if !(base_ok && body_ok && unique_nonce) {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({"error":"client_attestation_required"})),
                    )
                        .into_response();
                }
                c.email_continue_attestations
                    .lock()
                    .await
                    .push((provider::EMAIL_CONTINUE.into(), ip.to_owned()));
                if let Some((status, value)) = c.email_continue_response.lock().await.clone() {
                    return (StatusCode::from_u16(status).unwrap(), Json(value)).into_response();
                }
                if let Some((status, code)) = c.email_continue_error.lock().await.clone() {
                    return (
                        StatusCode::from_u16(status).unwrap(),
                        Json(json!({"error":code})),
                    )
                        .into_response();
                }
                let Ok(data) = serde_json::from_slice::<Value>(&body) else {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error":"invalid_request"})),
                    )
                        .into_response();
                };
                let Some(obj) = data.as_object() else {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error":"invalid_request"})),
                    )
                        .into_response();
                };
                let mail = obj.get("email").and_then(Value::as_str).unwrap_or_default();
                if obj.len() != 1 || !email(mail) {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error":"invalid_request"})),
                    )
                        .into_response();
                }
                match mail {
                    "taken@example.org" | "owner@example.org" | "other@example.org" => {
                        (StatusCode::OK, Json(json!({"status":"login"}))).into_response()
                    }
                    "closed@example.org" => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"error":"registration_unavailable"})),
                    )
                        .into_response(),
                    "invited@example.org" => (
                        StatusCode::FORBIDDEN,
                        Json(json!({"error":"invalid_invite"})),
                    )
                        .into_response(),
                    "busy@example.org" => (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({"error":"rate_limited"})),
                    )
                        .into_response(),
                    "broken@example.org" => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error":"internal_error"})),
                    )
                        .into_response(),
                    _ => (
                        StatusCode::ACCEPTED,
                        Json(json!({"status":"register","resendAfterSeconds":60})),
                    )
                        .into_response(),
                }
            })
            .layer(Extension(counts.clone())),
        )
        .route(
            "/v1/nexbot/register/code",
            post(|Extension(c): Stats, h: HeaderMap, Json(data): Json<Value>| async move {
                c.register_code.fetch_add(1, SeqCst);
                assert!(!h.contains_key("x-nexbot-client-nonce"));
                assert!(!h.contains_key("x-nexbot-client-body-signature"));
                registration_reply(data, true)
            })
            .layer(Extension(counts.clone())),
        )
        .route(
            "/v1/nexbot/register",
            post(|Extension(c):Stats,Json(data): Json<Value>| async move {
                c.registrations.fetch_add(1,SeqCst);
                if data["email"]=="lost@example.org" {
                    // The provider accepted the request, but the response
                    // stream breaks before the registration receipt arrives.
                    let broken=futures_util::stream::iter([
                        Ok("{"),
                        Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
                    ]);
                    return ([(header::CONTENT_TYPE,"application/json")],Body::from_stream(broken)).into_response();
                }
                registration_reply(data, false).into_response()
            }).layer(Extension(counts.clone())),
        )
        .route(
            "/v1/nexbot/account/methods",
            post(|| async { Json(json!({"canBind":true,"available":["apple","invalid"]})) }),
        ).route("/v1/nexbot/account/link/poll",post(||async{Json(json!({"status":"pending"}))}));
    let vault = Vault::new(&[4; 32], None).unwrap();
    let s = Upstream {
        cookie: format!("nexbot_{}", "2".repeat(64)),
        subject: "one".into(),
        expires_at: now() + MONTH * 2,
        csrf: "csrf".into(),
        display_name: "test".into(),
        email: None,
        is_internal: false,
    };
    let store = db.edge_store().await;
    let ctx = job_context(db.wid, 1, &call()).await.unwrap();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    let digest = hash("synthetic");
    let base = &provider.base;
    let cipher = vault.seal(&s).unwrap();
    db.seed(&store,&ctx,&fence,&format!("
 INSERT INTO control.users VALUES('{0}','local-owner','owner','active',1,1,NULL,'name@example.org');
 INSERT INTO control.workspaces VALUES('{0}','personal','old-core',1,'local-owner','test','active',1,1);
 INSERT INTO control.memberships VALUES('{0}','personal','local-owner','active',1,1);
 INSERT INTO control.external_identities VALUES('{0}','ext','local-owner','native-v1','{base}','one','active',1,NULL);
 INSERT INTO control.identity_provider VALUES('{0}',1,'nex-user','{base}','Test','ext',TRUE,1);
 INSERT INTO control.identity_secrets VALUES('{0}','identity-session:s','{cipher}');
 INSERT INTO control.user_sessions VALUES('{0}','s','personal','local-owner','{digest}','native-v1','ext','identity-session:s','native_status',5,2,{1},NULL,9);
 INSERT INTO control.identity VALUES('{0}','{base}','old','{legacy}',clock_timestamp(),NULL,1);
 ",db.wid,now()+MONTH)).await;
    let network = Network::new(
        primary,
        1,
        if unified {
            Default::default()
        } else {
            [legacy].into()
        },
        Backend::new(Endpoint::Loopback(workspace_addr), key(1), 10).unwrap(),
        Backend::new(Endpoint::Loopback(node), key(2), 10).unwrap(),
        key(3),
        templates,
    )
    .unwrap();

    let events: Arc<dyn IdentityChanges> = if unified {
        receiver.clone()
    } else {
        Arc::new(network.changes(Arc::new(Dependencies)))
    };
    let legacy_accounts: Arc<dyn LegacyAccounts> = if node_router.is_some() {
        Arc::new(network.accounts())
    } else {
        Arc::new(Dependencies)
    };
    let mut g = Gateway::new(
        store,
        ctx,
        network,
        provider,
        vault,
        ("core", "https://example.org"),
        Bindings {
            events,
            legacy: legacy_accounts,
            devices: Arc::new(Dependencies),
            protection: ProtectionLog::memory(db.cut, db.wid),
            index_key: key(5),
        },
    )
    .unwrap()
    .ingress(&["localhost:8800".into()], None, None)
    .unwrap();
    if unified {
        g = g
            .with_unified(
                node_router
                    .as_ref()
                    .map(|_| PassthroughBackend::new(node).unwrap()),
            )
            .unwrap()
            .with_signup_admin(signup)
            .with_account_bridge(|wid| Ok(Arc::new(AccountDevices(wid))));
    }
    g.phone_enabled = phone_enabled;
    let g = Arc::new(g);
    let (a, b) = g.clone().install(CancellationToken::new());
    #[cfg(feature = "site")]
    let a = if unified {
        a.with_service(
            crate::compose::speech::gate(
                &g.origin,
                Endpoint::Loopback(workspace_addr),
                key(1),
                primary,
                1,
                g.clone(),
            )
            .unwrap(),
        )
    } else {
        a
    };
    let assets = crate::domains::public_assets::Assets::new(
        None,
        "https://example.org",
        true,
        true,
        crate::domains::public_assets::Downloads::new(None).unwrap(),
    )
    .unwrap();
    let public = crate::router(a.with_service(assets));
    let private = crate::internal_router(b);
    db.seed(&db.other,&w_ctx,&w_fence,"INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active'); INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active')").await;
    let auth = WorkspaceAuth {
        store: db.other.clone(),
        wid: primary,
        epoch: 1,
        incoming: key(1),
        outgoing: key(3),
        endpoint: EdgeEndpoint::Loopback(internal),
    };
    let auth = Arc::new(auth);
    let ws = wh::AppState::new(
        CancellationToken::new(),
        wh::Config {
            core_id: "primary".into(),
            now: std::time::SystemTime::now,
        },
        db.other.clone(),
        auth.clone(),
    )
    .with_service(core_service::domains::identity::ChangeReceiver(receiver))
    .with_service(auth.clone());
    let workspace = wh::router(
        &[
            core_service::domains::identity::ROUTES,
            &[
                wh::Route::new("/api/devices/claim", wh::Timeout::Normal, || {
                    post(
                        |wh::Required(ctx): wh::Required<WorkspaceContext>,
                         body: axum::body::Bytes| async move {
                            assert!(
                                matches!(ctx.principal(),Principal::Callback(id) if id=="fixture")
                            );
                            body
                        },
                    )
                }),
                wh::Route::new("/api/ext/v1/inbox", wh::Timeout::Normal, || {
                    get(
                        |wh::Required(ctx): wh::Required<WorkspaceContext>, h: HeaderMap| async move {
                            assert!(
                                matches!(ctx.principal(),Principal::ExternalBot(id) if id=="bot")
                            );
                            assert!(!h.contains_key("cookie"));
                            Json(json!({"ok":true}))
                        },
                    )
                }),
                wh::Route::new("/api/attachments", wh::Timeout::Upload, || {
                    post(|body: axum::body::Bytes| async move { Json(json!({"size":body.len()})) })
                })
                .body_limit(36_000_000),
                wh::Route::new("/api/download", wh::Timeout::Normal, || {
                    get(|h: HeaderMap| async move {
                        assert_eq!(h["range"], "bytes=1-3");
                        assert_eq!(h["if-range"], "tag");
                        (
                            axum::http::StatusCode::PARTIAL_CONTENT,
                            [
                                ("etag", "tag"),
                                ("content-range", "bytes 1-3/5"),
                                ("content-length", "3"),
                            ],
                            vec![1u8, 2, 3],
                        )
                    })
                }),
                wh::Route::new("/api/events", wh::Timeout::Stream, || {
                    get(|| async {
                        let stream = futures_util::stream::unfold(false, |sent| async move {
                            if sent {
                                std::future::pending::<()>().await
                            }
                            Some((Ok::<_, std::convert::Infallible>("data: ready\n\n"), true))
                        });
                        (
                            [("content-type", "text/event-stream")],
                            Body::from_stream(stream),
                        )
                    })
                }),
                wh::Route::new("/api/computer/stream", wh::Timeout::Stream, || {
                    get(|upgrade: axum::extract::ws::WebSocketUpgrade| async move {
                        upgrade.on_upgrade(|mut socket| async move {
                            while let Some(Ok(message)) = socket.recv().await {
                                if socket.send(message).await.is_err() {
                                    break;
                                }
                            }
                        })
                    })
                }),
            ],
            &[wh::Route::new(
                "/api/thing/{id}",
                wh::Timeout::Normal,
                || {
                    get(
                        |wh::Required(ctx): wh::Required<WorkspaceContext>, h: HeaderMap| async move {
                            assert!(
                                matches!(ctx.principal(),Principal::User(s) if s=="local-owner")
                            );
                            for name in [
                                "cookie",
                                "authorization",
                                "native-bearer",
                                "x-native-bearer",
                                "x-nex-native-bearer",
                                "x-nexbot-native-bearer",
                            ] {
                                assert!(!h.contains_key(name), "{name}");
                            }
                            Json(
                                json!({"version":ctx.session().unwrap().version,"requestId":ctx.request_id(),"native":ctx.capabilities().contains("native-bearer")}),
                            )
                        },
                    )
                },
            )],
        ],
        ws,
    );
    let old = Router::new().route(
        "/api/thing/{id}",
        get(move |h: HeaderMap| async move {
            let proof = Proof::decode(
                h[ENVELOPE].to_str().unwrap(),
                h[SIGNATURE].to_str().unwrap(),
            )
            .unwrap();
            let env: core_wire::internal::RouteEnvelope =
                serde_json::from_slice(proof.signed().raw).unwrap();
            key(2)
                .verify(
                    proof.signed(),
                    &env,
                    core_wire::internal::RouteTarget {
                        target: core_wire::internal::Target::Legacy,
                        wid: legacy,
                    },
                    1,
                    "/api/thing/42",
                )
                .unwrap();
            assert_eq!(h["authorization"], "Bearer old-session");
            assert_eq!(h["host"], "example.org");
            assert!(!h.contains_key("x-forwarded-for"));
            assert_ne!(
                h.get("x-nex-client-ip").and_then(|s| s.to_str().ok()),
                Some("192.0.2.111")
            );
            assert!(!h.contains_key("cookie"));
            Json(json!({"node":true}))
        }),
    );
    let mut servers = vec![
        serve(issuer, server),
        serve(edge, private.clone()),
        serve(w, workspace_router.unwrap_or_else(|| workspace.clone())),
    ];
    if !unified || node_router.is_some() {
        servers.push(serve(
            n,
            node_router.unwrap_or_else(|| old.fallback(csp::content)),
        ));
    }
    Fixture {
        auth,
        counts,
        g,
        public,
        private,
        workspace,
        servers,
    }
}
async fn run(router: &Router, request: Request, status: u16) -> (HeaderMap, Value) {
    let r = router.clone().oneshot(request).await.unwrap();
    let (p, b) = r.into_parts();
    let body = to_bytes(b, 64000).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    assert_eq!(p.status, status, "error={:?}", json["error"]);
    (p.headers, json)
}
fn req(path: &str, token: &str, body: Option<Value>) -> Request {
    HttpRequest::builder()
        .uri(path)
        .method(if body.is_some() { "POST" } else { "GET" })
        .header("cookie", format!("nex={token}"))
        .header("content-type", "application/json")
        .header("host", "example.org")
        .body(body.map(|v| Body::from(v.to_string())).unwrap_or_default())
        .unwrap()
}
#[tokio::test]
async fn old_cookie_proxy_envelope_nonce_and_revocation() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let path = "/api/thing/42?view=all";
        let mut request = req(path, "synthetic", None);
        request
            .headers_mut()
            .insert(ENVELOPE, "forged".parse().unwrap());
        for name in [
            "native-bearer",
            "x-native-bearer",
            "x-nex-native-bearer",
            "x-nexbot-native-bearer",
        ] {
            request.headers_mut().append(name, "true".parse().unwrap());
            request.headers_mut().append(name, "1".parse().unwrap());
        }
        let (headers, v) = run(&f.public, request, 200).await;
        assert_eq!(v["version"], 9);
        assert_eq!(v["requestId"], headers["x-request-id"].to_str().unwrap());
        assert_eq!(v["native"], false);
        let mut native = req(path, "wrong", None);
        native
            .headers_mut()
            .insert("authorization", "Bearer synthetic".parse().unwrap());
        let (_, v) = run(&f.public, native, 200).await;
        assert_eq!(v["native"], true);
        let mut fake = req(path, "synthetic", None);
        fake.headers_mut()
            .insert("authorization", "Bearer forged".parse().unwrap());
        run(&f.public, fake, 401).await;
        run(&f.private, req(CHECK, "synthetic", Some(json!({}))), 503).await;
        let session = Session {
            id: "s".into(),
            version: 9,
        };
        let mut env = envelope(
            f.g.network.main(),
            1,
            Uuid::new_v4(),
            Some(&session),
            "GET /api/thing/{id}".into(),
            path,
        )
        .unwrap();
        let build = |env: &core_wire::internal::RouteEnvelope, key: &Key| {
            let (a, b) = key.sign(env).unwrap().encode();
            HttpRequest::get(path)
                .header(ENVELOPE, a)
                .header(SIGNATURE, b)
                .body(Body::empty())
                .unwrap()
        };
        run(&f.workspace, build(&env, &key(2)), 503).await;
        let deadline = env.deadline;
        env.deadline = now() - 1;
        run(&f.workspace, build(&env, &key(1)), 503).await;
        env.deadline = deadline;
        let original = env.wid;
        env.wid = db.wid;
        run(&f.workspace, build(&env, &key(1)), 503).await;
        env.wid = original;
        env.cut_epoch = 2;
        run(&f.workspace, build(&env, &key(1)), 503).await;
        env.cut_epoch = 1;
        env.session_version = Some(8);
        run(&f.workspace, build(&env, &key(1)), 503).await;
        env.session_version = Some(9);
        let mut swapped = build(&env, &key(1));
        *swapped.uri_mut() = "/api/thing/43".parse().unwrap();
        run(&f.workspace, swapped, 503).await;
        run(&f.workspace, build(&env, &key(1)), 200).await;
        run(&f.workspace, build(&env, &key(1)), 503).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.revoke_session("s", false, None, &f.g.vault)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        run(&f.public, req(path, "synthetic", None), 401).await;
        env.nonce = format!("{}.{}", token().unwrap(), hash(path));
        run(&f.workspace, build(&env, &key(1)), 401).await;
    })
    .await
}
#[tokio::test]
async fn login_register_profile_refresh_logout_and_replay() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let f = fixture(&db).await;
        let r = &f.public;
        let (_, profile) = run(r, req("/api/user/profile", "synthetic", None), 200).await;
        assert_eq!(profile["nickname"], "name");
        for (name, code) in [("A", 200), ("A", 200), ("B", 200), ("C", 200), ("D", 429)] {
            run(
                r,
                req(
                    "/api/user/nickname",
                    "synthetic",
                    Some(json!({"nickname":name})),
                ),
                code,
            )
            .await;
        }
        let (_, info) = run(r, req("/api/client/identity", "", None), 200).await;
        assert_eq!(info["loginMethods"], json!(["password", "browser:google"]));
        let data = json!({"email":"dev@example.org","displayName":"Dev","code":"123456","password":"synthetic"});
        run(
            r,
            req("/api/auth/register/code", "", Some(data.clone())),
            202,
        )
        .await;
        run(r, req("/api/auth/register", "", Some(data)), 201).await;
        let (_, mut challenge) = run(
            r,
            req(
                "/api/auth/start",
                "unrelated",
                Some(json!({"account":"dev@example.org"})),
            ),
            200,
        )
        .await;
        challenge["password"] = json!("synthetic");
        let mut wrong = challenge.clone();
        wrong["bindingToken"] = json!("bogus");
        run(r, req("/api/auth/respond", "", Some(wrong)), 401).await;
        let (headers, login) = run(
            r,
            req("/api/auth/respond", "", Some(challenge.clone())),
            200,
        )
        .await;
        assert!(
            headers["set-cookie"]
                .to_str()
                .unwrap()
                .ends_with("; Secure")
        );
        run(r, req("/api/auth/respond", "", Some(challenge)), 401).await;
        let first = login["token"].as_str().unwrap();
        run(
            r,
            req("/api/session", "", Some(json!({"token":first}))),
            200,
        )
        .await;
        let (_, methods) = run(r, req("/api/account/methods", first, Some(json!({}))), 200).await;
        assert_eq!(methods["available"], json!(["apple"]));
        let (_, next) = run(r, req("/api/auth/refresh", first, Some(json!({}))), 200).await;
        let second = next["token"].as_str().unwrap();
        run(r, req("/api/clients", second, None), 200).await;
        run(r, req("/api/clients", first, None), 401).await;
        run(
            r,
            req(
                "/api/account/delete",
                second,
                Some(json!({"confirm":"DELETE"})),
            ),
            403,
        )
        .await;
        run(r, req("/api/client/logout", second, Some(json!({}))), 200).await;
        run(r, req("/api/clients", second, None), 401).await;
    }
    isolated(scenario).await
}
#[tokio::test]
async fn concurrent_rotation_only_one_wins() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let g = &f.g;
        let s = g
            .read()
            .await
            .unwrap()
            .primary(Some(&hash("synthetic")), None)
            .await
            .unwrap()
            .unwrap();
        let rotate = |value: &'static str| {
            let s = &s;
            async move {
                let mut tx = g.write(&call()).await?;
                tx.rotate(s, &hash(value), now() + MONTH).await?;
                tx.commit().await?;
                Ok::<_, CoreError>(())
            }
        };
        let (a, b) = tokio::join!(rotate("first"), rotate("second"));
        assert!(matches!(
            (a, b),
            (Ok(()), Err(CoreError::Identity { status: 409, .. }))
                | (Err(CoreError::Identity { status: 409, .. }), Ok(()))
        ));
    })
    .await
}

#[tokio::test]
async fn node_and_workspace_have_disjoint_credentials_and_failure_boundaries() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let legacy = *f.g.network.legacy.iter().next().unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        let l = Locator {
            wid: legacy,
            issuer: f.g.provider.base.clone(),
            subject: "old".into(),
            session: Session {
                id: "old".into(),
                version: 1,
            },
        };
        tx.record_legacy(&l, &sha(b"old-session"), now() + MONTH)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let path = "/api/thing/42";
        let bearer = || {
            HttpRequest::get(path)
                .header("host", "example.org")
                .header("authorization", "Bearer old-session")
                .header("connection", "Host, x-forwarded-for")
                .header("x-forwarded-for", "192.0.2.111")
                .header("x-nex-client-ip", "192.0.2.111")
                .header("cookie", "other=private")
                .body(Body::empty())
                .unwrap()
        };
        let mut conflict = bearer();
        conflict
            .headers_mut()
            .insert("cookie", "nex=synthetic".parse().unwrap());
        let (_, selected) = run(&f.public, conflict, 200).await;
        assert_eq!(selected["node"], true);
        run(&f.public, req(path, "unknown", None), 401).await;
        let (_, r) = run(&f.public, bearer(), 200).await;
        assert_eq!(r["node"], true);
        let permit = f.g.network.node.limit_for_test().await;
        run(&f.public, bearer(), 503).await;
        run(&f.public, req(path, "synthetic", None), 200).await;
        drop(permit);
        let _permit = f.g.network.workspace.limit_for_test().await;
        run(&f.public, req(path, "synthetic", None), 503).await;
        run(&f.public, bearer(), 200).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.block_subject(&l).await.unwrap();
        tx.commit().await.unwrap();
        run(&f.public, bearer(), 401).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.tombstone(&l).await.unwrap();
        tx.commit().await.unwrap();
        let feishu: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.feishu_cleanup WHERE issuer=$1 AND subject=$2)",
        )
        .bind(&l.issuer)
        .bind(&l.subject)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(feishu, "a deleted account releases its Feishu bindings");
        assert!(matches!(
            f.g.read()
                .await
                .unwrap()
                .session_owner(&l.issuer, "old", f.g.network.primary)
                .await,
            Err(CoreError::Identity { status: 410, .. })
        ));
    })
    .await
}
#[tokio::test]
async fn browser_state_binding_replay_and_recovery() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let start = json!({"method":"browser","provider":"google"});
        let (_, p) = run(&f.public, req("/api/auth/start", "", Some(start)), 200).await;
        let url = url::Url::parse(p["authorizeUrl"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1;
        run(&f.public, req("/api/auth/poll", "", Some(p.clone())), 202).await;
        let uri = format!("/api/auth/callback?state={state}&error=cancelled");
        run(&f.public, req(&uri, "", None), 200).await;
        run(
            &f.public,
            req(
                &format!("/api/auth/callback?state={state}&code=abcdefghijklmnop"),
                "",
                None,
            ),
            200,
        )
        .await;
        run(&f.public, req("/api/auth/poll", "", Some(p)), 401).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.start_identity_effect("lost", "delete", "id")
            .await
            .unwrap();
        tx.consume_nonce("once", now() + TTL).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.maintain_identity(true).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        assert!(matches!(
            tx.consume_nonce("once", now() + TTL).await,
            Err(CoreError::Busy)
        ));
        assert!(matches!(
            tx.finish_identity_effect("lost", "done").await,
            Err(CoreError::Conflict)
        ));
    })
    .await
}

impl IdentityChanges for Dependencies {
    fn deliver<'a>(
        &'a self,
        c: &'a core_domain::domains::identity::Change,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if c.id.is_empty() {
                Err(CoreError::Invalid)
            } else {
                Ok(())
            }
        })
    }
}
#[tokio::test]
async fn logout_needs_no_provider_and_records_a_durable_revoke() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        f.servers[0].abort();
        let (h, _) = run(
            &f.public,
            req("/api/auth/logout", "synthetic", Some(json!({}))),
            200,
        )
        .await;
        assert!(h["set-cookie"].to_str().unwrap().ends_with("Max-Age=0"));
        assert_eq!(
            f.g.bindings.protection.check(&hash("synthetic")),
            Err(CoreError::Unauthorized)
        );
        let mut tx = f.g.write(&call()).await.unwrap();
        let event = tx.claim_identity_change().await.unwrap().unwrap();
        assert_eq!(event.kind, "revoked");
        assert_eq!(event.session_version, Some(10));
        tx.commit().await.unwrap();
        run(&f.public, req("/api/user/profile", "synthetic", None), 401).await;
    })
    .await
}

#[tokio::test]
async fn owner_link_requires_a_local_bootstrap_on_both_steps() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let f = fixture(&db).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(&f.g.store,&f.g.ctx,&fence,&format!("
 DELETE FROM control.user_sessions;
 UPDATE control.identity_provider SET connected=false,external_identity_id=NULL;
 DELETE FROM control.external_identities;
 INSERT INTO control.user_sessions(wid,id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
 VALUES('{}','desktop-owner','personal','local-owner','{}','local','local',1,{});
 ",db.wid,hash("bootstrap"),now()+MONTH)).await;
        let local = |path: &str, body: Option<Value>| {
            let mut r = req(path, "", body);
            r.headers_mut()
                .insert("cookie", "nex-bootstrap=bootstrap".parse().unwrap());
            r.extensions_mut().insert(Peer {
                loopback: true,
                ..Default::default()
            });
            r
        };
        let (_, status) = run(&f.public, local("/api/auth/status", None), 200).await;
        assert_eq!(status["canInitialize"], true);
        let (_, branch) = run(
            &f.public,
            req(
                "/api/auth/email/continue",
                "",
                Some(json!({"email":" DEV@example.org "})),
            ),
            200,
        )
        .await;
        assert_eq!(branch, json!({"status":"login","email":"dev@example.org"}));
        assert_eq!(f.counts.email_continue.load(SeqCst), 0);
        assert_eq!(f.counts.register_code.load(SeqCst), 0);
        let account = json!({"account":"dev@example.org"});
        run(
            &f.public,
            req("/api/auth/start", "", Some(account.clone())),
            403,
        )
        .await;
        let (_, mut p) = run(&f.public, local("/api/auth/start", Some(account)), 200).await;
        p["password"] = json!("synthetic");
        run(
            &f.public,
            req("/api/auth/respond", "", Some(p.clone())),
            403,
        )
        .await;
        run(&f.public, local("/api/auth/respond", Some(p)), 200).await;
        assert!(f.g.configuration().await.unwrap().connected);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn avatar_version_and_owner_context_across_private_socket() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let path = "/api/user/avatar";
        let change = |version| {
            req(
                path,
                "synthetic",
                Some(json!({
                    "appearance":{"kind":"preset","id":"shades"},
                    "animated":false,
                    "version":version
                })),
            )
        };
        run(&f.workspace, change(0), 503).await;
        let (_, v) = run(&f.public, change(0), 200).await;
        assert_eq!(v["animated"], true);
        assert_eq!(v["version"], 1);
        let (_, conflict) = run(&f.public, change(0), 400).await;
        assert_eq!(conflict["error"], "头像已在其他设备更改，请重新打开后再试");
        run(&f.public, change(1), 200).await;
        let wid: Uuid =
            sqlx::query_scalar("SELECT wid FROM app.user_preferences WHERE key='user.avatar'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(wid, f.g.network.primary);
        assert_ne!(wid, db.wid);
    })
    .await
}

#[test]
fn node_header_selection() {
    for (authorization, cookie, expected) in [
        (None, "a=x; nex=first ; nex=second", Some("first")),
        (None, "NEX=a; neX=b", None),
        (None, "nex=; nex=second", None),
        (None, " nex=  spaces  ;nex=b", Some("  spaces")),
        (Some(""), "nex=a", None),
        (Some("Bearer old"), "nex=new", Some("old")),
        (Some("bearer lower"), "nex=a", Some("bearer lower")),
        (Some("Bearer  two"), "nex=a", Some(" two")),
        (Some(" Bearer abc  "), "nex=b", Some("abc")),
        (Some("raw"), "nex=b", Some("raw")),
        (Some("Bearer "), "nex=b", Some("Bearer")),
        (Some("Bearer\tabc"), "nex=b", Some("Bearer\tabc")),
    ] {
        let mut h = HeaderMap::new();
        if let Some(value) = authorization {
            h.append("authorization", value.parse().unwrap());
            h.append("authorization", "Bearer second".parse().unwrap());
        }
        h.append("cookie", cookie.parse().unwrap());
        assert_eq!(auth::credential(&h).ok(), expected);
    }
    let mut h = HeaderMap::new();
    h.append("cookie", "other=x".parse().unwrap());
    h.append("cookie", "nex=a;nex=b".parse().unwrap());
    assert_eq!(auth::credential(&h), Ok("a"));
}

#[tokio::test]
async fn invalid_credentials_and_route_specific_errors() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        let r = &f.public;
        let empty = || Some(json!({}));
        for (path, body, status, message) in [
            ("/api/client/identity", None, 200, ""),
            ("/api/auth/status", None, 200, ""),
            (
                "/api/auth/start",
                Some(json!({"account":"a@example.org"})),
                200,
                "",
            ),
            (
                "/api/auth/respond",
                Some(json!({"transactionId":"invalid","bindingToken":"x","stepId":"x"})),
                401,
                "登录事务无效或已过期，请重新登录",
            ),
            (
                "/api/auth/poll",
                Some(json!({"transactionId":"invalid","bindingToken":"x"})),
                401,
                "登录事务无效或已过期，请重新登录",
            ),
            ("/api/auth/callback", None, 200, ""),
            ("/api/auth/refresh", empty(), 401, "登录已失效，请重新登录"),
            ("/api/auth/logout", empty(), 200, ""),
            ("/api/client/logout", empty(), 200, ""),
            ("/api/client/login", empty(), 410, "请使用 NexorAI 账号登录"),
            ("/api/auth/register", empty(), 400, "请输入有效的邮箱地址"),
            (
                "/api/auth/register/code",
                empty(),
                400,
                "请输入有效的邮箱地址",
            ),
            (
                "/api/session",
                Some(json!({"token":"unknown"})),
                401,
                "登录已过期，请重新登录",
            ),
            ("/api/account/delete", empty(), 400, "请确认注销"),
            (
                "/api/account/delete",
                Some(json!({"confirm":"DELETE"})),
                401,
                "登录已失效，请重新登录",
            ),
            (
                "/api/account/link/start",
                empty(),
                401,
                "登录已失效，请重新登录",
            ),
            (
                "/api/account/link/poll",
                empty(),
                401,
                "登录已失效，请重新登录",
            ),
            (
                "/api/account/link/confirm",
                empty(),
                401,
                "登录已失效，请重新登录",
            ),
            (
                "/api/account/methods",
                empty(),
                401,
                "登录已失效，请重新登录",
            ),
            ("/api/clients", None, 401, "登录已过期，请重新登录"),
            (
                "/api/clients/invite",
                empty(),
                401,
                "登录已过期，请重新登录",
            ),
            (
                "/api/clients/revoke",
                empty(),
                401,
                "登录已过期，请重新登录",
            ),
            ("/api/user/avatar", empty(), 401, "登录已过期，请重新登录"),
            ("/api/user/nickname", empty(), 401, "登录已过期，请重新登录"),
            ("/api/user/profile", None, 401, "登录已过期，请重新登录"),
            ("/api/thing/42", None, 401, "登录已过期，请重新登录"),
        ] {
            let mut request = req(path, "synthetic", body);
            request
                .headers_mut()
                .insert("authorization", "Bearer invalid".parse().unwrap());
            let (h, v) = run(r, request, status).await;
            if status >= 400 {
                assert_eq!(v["error"], message, "{path}")
            }
            if path.ends_with("/status") {
                assert_eq!(v["authenticated"], false)
            }
            if path.ends_with("/logout") {
                assert!(h["set-cookie"].to_str().unwrap().ends_with("Max-Age=0"))
            }
        }
        let mut request = req("/api/user/profile", "expired", None);
        request
            .headers_mut()
            .insert("authorization", "Bearer synthetic".parse().unwrap());
        run(r, request, 200).await;
        let mut request = req("/api/user/profile", "synthetic", None);
        request
            .headers_mut()
            .insert("authorization", "".parse().unwrap());
        run(r, request, 401).await;
        let mut request = req("/api/user/profile", "synthetic", None);
        request
            .headers_mut()
            .append("cookie", "nex=stale".parse().unwrap());
        run(r, request, 200).await;
    }
    isolated(scenario).await
}
#[tokio::test]
async fn denied_browser_poll_is_terminal_and_only_visible_with_binding() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (_, mut p) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"browser","provider":"google"})),
            ),
            200,
        )
        .await;
        let url = url::Url::parse(p["authorizeUrl"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1;
        let uri = format!("/api/auth/callback?state={state}&code=abcdefghijklmnop");
        run(&f.public, req(&uri, "", None), 200).await;
        for _ in 0..2 {
            let (_, v) = run(&f.public, req("/api/auth/poll", "", Some(p.clone())), 401).await;
            assert_eq!(v["error"], "该登录方式暂未开放，请重新登录");
        }
        p["bindingToken"] = json!("bad");
        let (_, v) = run(&f.public, req("/api/auth/poll", "", Some(p)), 401).await;
        assert_eq!(v["error"], "登录事务无效或已过期，请重新登录");
    })
    .await
}

#[tokio::test]
async fn special_routes_ignore_old_cookie_and_preserve_pairing_bytes() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let g = &f.g;
        let mut tx = g.write(&call()).await.unwrap();
        for (kind, token, id) in [
            ("device_pair", "test-key", "fixture"),
            ("ext", "external", "bot"),
        ] {
            let resource = Resource {
                destination: g.network.main(),
                version: 1,
                principal: id.into(),
            };
            tx.register_resource(
                kind,
                &g.resource_digest(kind, token).unwrap(),
                &resource,
                now() + MONTH,
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let mut request = req("/api/ext/v1/inbox", "synthetic", None);
        request
            .headers_mut()
            .insert("authorization", "Bearer external".parse().unwrap());
        run(&f.public, request, 200).await;
        run(&f.public, req("/api/ext/v1/inbox", "synthetic", None), 401).await;
        let body = r#"{ "code":"TEST KEY", "name":"example" }"#;
        let mut request = req("/api/devices/claim", "synthetic", Some(json!({})));
        *request.body_mut() = Body::from(body);
        let reply = f.public.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), 200);
        assert_eq!(to_bytes(reply.into_body(), 1024).await.unwrap(), body);
        for (path, status) in [
            ("/api/connectors/oauth/google/callback?state=unknown", 400),
            ("/api/connectors/oauth/github/callback?state=unknown", 400),
            ("/api/cli-agents/site/missing/index.html", 404),
            ("/api/devices/hold-status", 401),
            ("/dcp/v1/connect", 401),
        ] {
            run(&f.public, req(path, "synthetic", None), status).await;
        }
        for path in [
            "/feishu/s/0123456789012345678901",
            "/feishu/s/bad",
            "/feishu/s/",
        ] {
            let r = f
                .public
                .clone()
                .oneshot(req(path, "synthetic", None))
                .await
                .unwrap();
            assert_eq!(r.status(), 410);
            assert_eq!(r.headers()["content-type"], "text/plain; charset=utf-8");
            assert_eq!(
                to_bytes(r.into_body(), 2048).await.unwrap().as_ref(),
                "二维码已失效，请回到 NexBot 重新生成。".as_bytes()
            );
            let (h, _) = run(&f.public, req(path, "", Some(json!({}))), 405).await;
            assert_eq!(h["allow"], "GET, HEAD");
        }
        let hook = "/hooks/github/11111111-1111-1111-1111-111111111111";
        let (_, r) = run(&f.public, req(hook, "synthetic", Some(json!({}))), 404).await;
        assert_eq!(r, json!({"accepted":false,"reason":"unknown monitor"}));
        let (_, r) = run(
            &f.public,
            req(hook, "", Some(json!({"data":"x".repeat(256001)}))),
            413,
        )
        .await;
        assert_eq!(r, json!({"accepted":false,"reason":"payload too large"}));
        let (_, r) = run(
            &f.public,
            req(
                "/api/ext/v1/pair",
                "synthetic",
                Some(json!({"code":"test-key"})),
            ),
            404,
        )
        .await;
        assert_eq!(r["error"], "配对码无效或已过期，请在 NexBot 中重新生成");
        for _ in 0..21 {
            let mut cross = req("/api/devices/claim", "", Some(json!({})));
            cross
                .headers_mut()
                .insert("sec-fetch-site", "cross-site".parse().unwrap());
            run(&f.public, cross, 403).await;
        }
        let mut tx = g.write(&call()).await.unwrap();
        tx.revoke_resource(
            "device_pair",
            &g.resource_digest("device_pair", "test-key").unwrap(),
            g.network.primary,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let (_, r) = run(
            &f.public,
            req(
                "/api/devices/claim",
                "synthetic",
                Some(json!({"code":"test-key"})),
            ),
            404,
        )
        .await;
        assert_eq!(
            r["error"],
            "配对码无效或已过期，请在 NexBot「设备」里重新生成"
        );
    })
    .await
}
#[tokio::test]
async fn upload_sse_and_websocket_cross_gateway() {
    use futures_util::{SinkExt, StreamExt};
    use http_body_util::BodyExt;
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    isolated(|db| async move {
        let mut f = fixture(&db).await;
        let mut big = req("/api/attachments", "synthetic", Some(json!({})));
        *big.body_mut() = Body::from(vec![42u8; 512000]);
        let (_, value) = run(&f.public, big, 200).await;
        assert_eq!(value["size"], 512000);
        let mut range = req("/api/download", "synthetic", None);
        range
            .headers_mut()
            .insert("range", "bytes=1-3".parse().unwrap());
        range
            .headers_mut()
            .insert("if-range", "tag".parse().unwrap());
        let partial = f.public.clone().oneshot(range).await.unwrap();
        assert_eq!(partial.status(), 206);
        assert_eq!(partial.headers()["etag"], "tag");
        assert_eq!(partial.headers()["content-range"], "bytes 1-3/5");
        assert_eq!(
            to_bytes(partial.into_body(), 3).await.unwrap().as_ref(),
            [1, 2, 3]
        );
        let response = f
            .public
            .clone()
            .oneshot(req("/api/events", "synthetic", None))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["x-accel-buffering"], "no");
        let mut body = response.into_body();
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame.into_data().unwrap(), "data: ready\n\n");
        drop(body);
        let (listener, addr) = socket().await;
        f.servers.push(serve(listener, f.public.clone()));
        let mut request = format!("ws://{addr}/api/computer/stream?x=1")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("host", "example.org".parse().unwrap());
        request
            .headers_mut()
            .insert("cookie", "nex=synthetic".parse().unwrap());
        let (mut ws, r) = tokio_tungstenite::connect_async(request).await.unwrap();
        assert_eq!(r.status(), 101);
        let packet = Message::Binary(vec![0u8, 1, 2, 3, 255].into());
        ws.send(packet.clone()).await.unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(reply, packet);
        drop(ws);
        let _permit = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            f.g.network.workspace.limit_for_test(),
        )
        .await
        .unwrap();
    })
    .await
}

#[tokio::test]
async fn validation_order_and_terminal_state_messages() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        for (path, data, status, expected) in [
            (
                "/api/auth/respond",
                json!({"transactionId":"bad","bindingToken":"bad"}),
                400,
                "请输入有效内容（长度超出限制或为空）",
            ),
            (
                "/api/clients/invite",
                json!({}),
                410,
                "请在其他设备使用同一账号登录",
            ),
            (
                "/api/clients/revoke",
                json!({"sessionId":"bad"}),
                404,
                "客户端会话不存在",
            ),
            (
                "/api/user/nickname",
                json!({"nickname":" "}),
                400,
                "昵称不能为空",
            ),
            ("/api/user/avatar", json!({}), 400, "请选择有效的头像"),
            (
                "/api/account/link/start",
                json!({"provider":"bad"}),
                400,
                "请选择绑定方式",
            ),
            (
                "/api/account/link/confirm",
                json!({}),
                410,
                "验证已失效，请重试",
            ),
            (
                "/api/account/link/poll",
                json!({}),
                410,
                "验证已失效，请重试",
            ),
        ] {
            let (_, v) = run(&f.public, req(path, "synthetic", Some(data)), status).await;
            assert_eq!(v["error"], expected);
        }
        for (state, status, message) in [
            ("expired", 410, "登录已过期，请重新登录"),
            ("consumed", 401, "登录事务已使用，请重新登录"),
            ("denied", 401, "登录未完成，请重试"),
        ] {
            let (_, p) = run(
                &f.public,
                req(
                    "/api/auth/start",
                    "",
                    Some(json!({"method":"browser","provider":"google"})),
                ),
                200,
            )
            .await;
            let mut tx = f.g.write(&call()).await.unwrap();
            let id = p["transactionId"].as_str().unwrap();
            if state == "consumed" {
                tx.consume_login(id).await.unwrap();
            } else {
                tx.close_login(id).await.unwrap();
            }
            tx.commit().await.unwrap();
            if state == "expired" {
                // The isolated fixture writes under G's role, with the same writer guard.
                let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
                db.seed(
                    &f.g.store,
                    &f.g.ctx,
                    &fence,
                    "UPDATE control.login_transactions SET status='expired' WHERE status='denied'",
                )
                .await;
            }
            let (_, body) = run(&f.public, req("/api/auth/poll", "", Some(p)), status).await;
            assert_eq!(body["error"], message);
        }
    })
    .await
}

mod registration;

#[tokio::test]
async fn upload_limit_errors_survive_hyper_and_legacy_route_fallback() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        for (path, n, status, message) in [
            ("/api/attachments/archive", 8390656, 400, "请求过大"),
            ("/api/attachments", 36000000, 400, "请求过大"),
            ("/api/groups/upload", 36000000, 400, "请求过大"),
            ("/api/feishu/stickers/import", 36000000, 400, "请求过大"),
            (
                "/api/feishu/stickers/create",
                15000000,
                400,
                "图片不能超过 10 MB",
            ),
            ("/api/bots/avatars", 15000000, 400, "图片不能超过 10 MB"),
            ("/api/cli-agents/attach", 8388608, 413, "附件不能超过 8 MB"),
            (
                "/api/cli-agents/images",
                26214400,
                413,
                "视频不能超过 25 MB",
            ),
            ("/api/regular", 256000, 400, "请求过大"),
        ] {
            let mut r = req(path, "synthetic", Some(json!({})));
            r.headers_mut()
                .insert("content-length", (n + 1usize).into());
            let (_, v) = run(&f.public, r, status).await;
            assert_eq!(v["error"], message);
            if status == 413 {
                assert_eq!(v["code"], "too_large")
            }
        }
        let mut r = req("/api/regular", "synthetic", Some(json!({})));
        *r.body_mut() = Body::from_stream(futures_util::stream::iter([Ok::<_, std::io::Error>(
            vec![0u8; 256001],
        )]));
        let (_, v) = run(&f.public, r, 400).await;
        assert_eq!(v["error"], "请求过大");
        let mut tx = f.g.write(&call()).await.unwrap();
        let l = Locator {
            wid: *f.g.network.legacy.iter().next().unwrap(),
            issuer: f.g.provider.base.clone(),
            subject: "old".into(),
            session: Session {
                id: "old".into(),
                version: 1,
            },
        };
        tx.record_legacy(&l, &sha(b"old-session"), now() + MONTH)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        run(
            &f.public,
            req("/api/user/nickname", "old-session", None),
            404,
        )
        .await;
        run(&f.public, req("/api/", "old-session", None), 404).await;
    })
    .await
}

async fn seed_old(f: &Fixture, t: &str) -> Locator {
    let l = Locator {
        wid: *f.g.network.legacy.iter().next().unwrap(),
        issuer: f.g.provider.base.clone(),
        subject: "old".into(),
        session: Session {
            id: t.to_owned(),
            version: 1,
        },
    };
    let mut tx = f.g.write(&call()).await.unwrap();
    tx.record_legacy(&l, &sha(t.as_bytes()), now() + MONTH)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    l
}
fn inject(f: &Fixture, n: u8) {
    f.g.fault.store(n, SeqCst);
}
async fn alive(f: &Fixture, t: &str) -> bool {
    f.g.resolve_token(t, false, &call()).await.is_ok()
}

#[tokio::test]
async fn receipt_survives_stage_rollback_lost_reply_and_confirmation_crashes() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        seed_old(&f, "old-receipt").await;
        for t in ["synthetic", "old-receipt"] {
            let refresh = || req("/api/auth/refresh", t, Some(json!({})));
            for stage in [1, 2] {
                inject(&f, stage);
                run(&f.public, refresh(), 503).await;
                assert!(alive(&f, t).await);
                assert!(
                    f.g.read()
                        .await
                        .unwrap()
                        .refresh_receipt(&hash(t), false)
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            inject(&f, 3);
            let (_, receipt) = run(&f.public, refresh(), 200).await;
            let next = receipt["token"].as_str().unwrap();
            assert_ne!(next, t);
            inject(&f, 4);
            run(&f.public, refresh(), 503).await;
            assert!(alive(&f, t).await);
            f.g.checked.lock().await.clear();
            let (_, retry) = run(&f.public, refresh(), 200).await;
            assert_eq!(retry["token"], next);
            for stage in [5, 6] {
                inject(&f, stage);
                assert!(matches!(
                    f.g.resolve_token(next, false, &call()).await,
                    Err(CoreError::Busy)
                ));
                assert!(alive(&f, t).await);
                assert!(f.g.bindings.protection.check(&hash(t)).is_ok());
            }
            inject(&f, 7);
            f.g.bindings.protection.fail_once();
            assert!(matches!(
                f.g.resolve_token(next, false, &call()).await,
                Err(CoreError::Busy)
            ));
            assert!(alive(&f, t).await);
            assert!(alive(&f, next).await);
            assert!(!alive(&f, t).await);
            let mut tx = f.g.write(&call()).await.unwrap();
            while let Some(change) = tx.claim_identity_change().await.unwrap() {
                if change.kind == "rotation_log" {
                    f.g.deliver_change(&change, &call()).await.unwrap();
                }
                tx.finish_identity_effect(&change.id, "done").await.unwrap();
            }
            tx.commit().await.unwrap();
            assert!(f.g.bindings.protection.check(&hash(t)).is_err());
        }
        f.servers[3].abort();
        let (h, _) = run(
            &f.public,
            req("/api/auth/logout", "legacy-next", Some(json!({}))),
            200,
        )
        .await;
        assert!(h["set-cookie"].to_str().unwrap().ends_with("Max-Age=0"));
        assert!(!alive(&f, "legacy-next").await);
        let mut tx = f.g.write(&call()).await.unwrap();
        let event = tx.claim_identity_change().await.unwrap().unwrap();
        assert_eq!(event.kind, "legacy_logout");
        assert_eq!(
            f.g.deliver_change(&event, &call()).await,
            Err(CoreError::Busy)
        );
    })
    .await
}
#[tokio::test]
async fn committed_rotations_remain_usable_across_log_and_response_failures() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let mut current = "synthetic".to_owned();
        for point in [8, 9] {
            let (_, r) = run(
                &f.public,
                req("/api/auth/refresh", &current, Some(json!({}))),
                200,
            )
            .await;
            let new = r["token"].as_str().unwrap();
            inject(&f, point);
            assert!(matches!(
                f.g.resolve_token(new, false, &call()).await,
                Err(CoreError::Busy)
            ));
            assert!(!alive(&f, &current).await);
            assert!(alive(&f, new).await);
            current = new.to_owned();
        }
    })
    .await
}
#[tokio::test]
async fn explicit_revocation_is_fail_closed_only_after_the_log() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let logout = || req("/api/auth/logout", "synthetic", Some(json!({})));
        inject(&f, 10);
        run(&f.public, logout(), 503).await;
        assert!(alive(&f, "synthetic").await);
        f.g.bindings.protection.fail_once();
        run(&f.public, logout(), 503).await;
        assert!(alive(&f, "synthetic").await);
        inject(&f, 11);
        run(&f.public, logout(), 503).await;
        assert!(!alive(&f, "synthetic").await);
        assert!(
            f.g.read()
                .await
                .unwrap()
                .primary(Some(&hash("synthetic")), None)
                .await
                .unwrap()
                .is_some()
        );
        inject(&f, 12);
        run(&f.public, logout(), 503).await;
        assert!(!alive(&f, "synthetic").await);
        assert!(
            f.g.read()
                .await
                .unwrap()
                .primary(Some(&hash("synthetic")), None)
                .await
                .unwrap()
                .is_none()
        );
    })
    .await
}
#[tokio::test]
async fn deletion_preflight_refusal_ambiguity_recovery_and_confirmation() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let old = seed_old(&f, "delete").await;
        seed_old(&f, "unscoped").await;
        let delete = |t: &str| req("/api/account/delete", t, Some(json!({"confirm":"DELETE"})));
        run(&f.public, delete("unscoped"), 403).await;
        assert!(alive(&f, "unscoped").await);
        for (code, public) in [(400, 400), (403, 403), (404, 503), (429, 429)] {
            f.counts.delete.store(code, SeqCst);
            run(&f.public, delete("delete"), public).await;
            assert!(alive(&f, "delete").await);
        }
        inject(&f,13);
        run(&f.public,delete("delete"),503).await;
        assert!(alive(&f,"delete").await);
        let released:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.identity_effect WHERE kind='delete' AND state='failed' AND resolution='not_dispatched')").fetch_one(&db.admin).await.unwrap();
        assert!(released);
        {
            f.counts.delete.store(503, SeqCst);
            run(&f.public, delete("delete"), 503).await;
            assert!(matches!(
                f.g.resolve_token("delete", false, &call()).await,
                Err(CoreError::Busy)
            ));
            let mut tx = f.g.write(&call()).await.unwrap();
            tx.maintain_identity(true).await.unwrap();
            tx.commit().await.unwrap();
            let id: String = sqlx::query_scalar(
                "SELECT id FROM control.identity_effect WHERE kind='delete' AND state='unknown'",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            let id = Uuid::parse_str(&id).unwrap();
            assert!(
                f.g.reconcile_not_deleted(old.wid, id, "", &call())
                    .await
                    .is_err()
            );
            f.g.reconcile_not_deleted(old.wid, id, "fixture-confirmed-not-deleted", &call())
                .await
                .unwrap();
            assert!(alive(&f, "delete").await);
        }
        f.counts.delete.store(202, SeqCst);
        run(&f.public, delete("delete"), 202).await;
        assert!(!alive(&f, "delete").await);
        assert!(f.g.bindings.protection.check(&old.wid.to_string()).is_err());
        assert!(alive(&f, "synthetic").await);
    })
    .await
}
#[tokio::test]
async fn maintenance_recovers_internal_only_and_bounds_provider_retries() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.start_identity_effect("external", "register", "registration")
            .await
            .unwrap();
        tx.queue_identity("profile", "name").await.unwrap();
        tx.queue_identity("expire_login", "missing").await.unwrap();
        let event = tx.claim_identity_change().await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        let (broken, cipher) = tx.maintain_identity(true).await.unwrap().unwrap();
        assert!(cipher.is_none());
        let stop = CancellationToken::new();
        let outcome = f.g.revoke_pending(&broken, cipher, &stop).await;
        assert_eq!(outcome, DispatchOutcome::Revoked(None));
        tx.finish_revoke(&broken, None).await.unwrap();
        assert_eq!(
            f.g.revoke_pending("logout:bad", Some("not a ciphertext".into()), &stop)
                .await,
            DispatchOutcome::Revoked(None)
        );
        assert_eq!(
            tx.claim_identity_change().await.unwrap().unwrap().id,
            event.id
        );
        tx.retry_change(&event.id, None).await.unwrap();
        tx.commit().await.unwrap();
        let states: Vec<(String, String)> =
            sqlx::query_as("SELECT id,state FROM control.identity_effect ORDER BY id")
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert!(states.contains(&("external".into(), "unknown".into())));
        assert!(states.contains(&(broken, "failed".into())));
        assert!(states.contains(&(event.id.clone(), "ready".into())));
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "UPDATE control.identity_effect SET due_ms=0 WHERE kind='profile'",
        )
        .await;
        let mut tx = f.g.write(&call()).await.unwrap();
        let replay = tx.claim_identity_change().await.unwrap().unwrap();
        assert_eq!(replay.id, event.id);
        tx.retry_change(&replay.id, None).await.unwrap();
        tx.commit().await.unwrap();
        run(
            &f.public,
            req("/api/auth/logout", "synthetic", Some(json!({}))),
            200,
        )
        .await;
        for attempt in 1..=3 {
            let mut tx = f.g.write(&call()).await.unwrap();
            let (id, stored) = tx.maintain_identity(false).await.unwrap().unwrap();
            assert_eq!(id, "logout:s");
            assert!(stored.is_some());
            let at = now();
            tx.finish_revoke(&id, Some(false)).await.unwrap();
            tx.commit().await.unwrap();
            let row: Option<(i64, i64)> =
                sqlx::query_as("SELECT attempts,next_attempt_at FROM control.identity_revocations")
                    .fetch_optional(&db.admin)
                    .await
                    .unwrap();
            if attempt < 3 {
                let (n, due) = row.unwrap();
                assert_eq!(n, attempt);
                assert!(due >= at + 60000);
                db.seed(
                    &f.g.store,
                    &f.g.ctx,
                    &fence,
                    "UPDATE control.identity_effect SET due_ms=0 WHERE kind='logout'",
                )
                .await;
            } else {
                assert!(row.is_none());
                let left: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM control.identity_secrets WHERE id='identity-session:s'",
                )
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(left, 0);
            }
        }
    })
    .await
}

async fn password_login(f: &Fixture, account: &str, status: u16) -> Value {
    let (_, mut p) = run(
        &f.public,
        req("/api/auth/start", "", Some(json!({"account":account}))),
        200,
    )
    .await;
    p["password"] = json!("fixture");
    run(&f.public, req("/api/auth/respond", "", Some(p)), status)
        .await
        .1
}
#[tokio::test]
async fn fresh_login_and_rotation_share_validation_and_enroll_only_new_legacy_subjects() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let resolve = || async { f.g.resolve_token("synthetic", false, &call()).await.is_ok() };
        assert_eq!(
            tokio::join!(resolve(), resolve(), resolve(), resolve()),
            (true, true, true, true)
        );
        assert_eq!(f.counts.status.load(SeqCst), 1);
        let login = password_login(&f, "new@example.org", 200).await;
        assert_eq!(login["token"], "enrolled");
        let Ok(Resolved::Old(l)) = f.g.resolve_token("enrolled", false, &call()).await else {
            panic!("wrong owner")
        };
        assert_ne!(l.wid, f.g.network.primary);
        assert!(f.g.read().await.unwrap().enrolled(l.wid).await.unwrap());
        assert!(f.g.allow_legacy(f.g.network.primary).await.is_err());
        f.g.network.enrolled.write().unwrap().clear();
        assert!(alive(&f, "enrolled").await);
        let login = password_login(&f, "one@example.org", 200).await;
        f.servers[0].abort();
        let t = login["token"].as_str().unwrap();
        assert!(alive(&f, t).await);
        let (_, r) = run(&f.public, req("/api/auth/refresh", t, Some(json!({}))), 200).await;
        assert!(alive(&f, r["token"].as_str().unwrap()).await);
    })
    .await
}
#[tokio::test]
async fn browser_double_callback_and_only_definitive_issuance_failure_revokes() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (_, p) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"browser","provider":"google"})),
            ),
            200,
        )
        .await;
        let url = url::Url::parse(p["authorizeUrl"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
        let path = format!("/api/auth/callback?state={state}&code=zyxwvutsrqponmlk");
        let cb = || async {
            let r = f
                .public
                .clone()
                .oneshot(req(&path, "", None))
                .await
                .unwrap();
            String::from_utf8(to_bytes(r.into_body(), 64000).await.unwrap().to_vec())
                .unwrap()
                .contains("授权完成")
        };
        assert_eq!(tokio::join!(cb(), cb()), (true, true));
        assert_eq!(f.counts.exchange.load(SeqCst), 1);
        run(&f.public, req("/api/auth/poll", "", Some(p.clone())), 200).await;
        let (_, r) = run(&f.public, req("/api/auth/poll", "", Some(p)), 401).await;
        assert_eq!(r["error"], "登录事务已使用，请重新登录");
        inject(&f, 10);
        password_login(&f, "one@example.org", 503).await;
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        let (_, pending) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"browser","provider":"google"})),
            ),
            200,
        )
        .await;
        let url = url::Url::parse(pending["authorizeUrl"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
        run(
            &f.public,
            req(
                &format!("/api/auth/callback?state={state}&code=zyxwvutsrqponmlk"),
                "",
                None,
            ),
            200,
        )
        .await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "UPDATE control.identity_provider SET version=version+1",
        )
        .await;
        for _ in 0..2 {
            let (_, r) = run(
                &f.public,
                req("/api/auth/poll", "", Some(pending.clone())),
                409,
            )
            .await;
            assert_eq!(r["error"], "用户中心配置已变化，请重新登录");
        }
        assert_eq!(f.counts.logout.load(SeqCst), 1);
    })
    .await
}
#[tokio::test]
async fn sms_and_choice_only_send_once_and_quota_precedes_provider() {
    isolated(|db| async move {
        let f = sms_fixture(&db).await;
        let (_, info) = run(&f.public, req("/api/client/identity", "", None), 200).await;
        assert_eq!(
            info["loginMethods"],
            json!(["password", "sms", "browser:google"])
        );
        let start = || {
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"sms","account":"+1234567890"})),
            )
        };
        let (_, mut p) = run(&f.public, start(), 200).await;
        p["code"] = json!("123456");
        for step in ["sms", "choice"] {
            let send = || {
                f.public
                    .clone()
                    .oneshot(req("/api/auth/respond", "", Some(p.clone())))
            };
            let (mut a, mut b) = (send(), send());
            let (busy, waiting) = tokio::select! {
                r=&mut a=>(r.unwrap(),b),
                r=&mut b=>(r.unwrap(),a)
            };
            f.counts.resume.notify_one();
            let ok = waiting.await.unwrap();
            assert_eq!(ok.status(), 200);
            assert_eq!(busy.status(), 429);
            if step == "choice" {
                let error: Value =
                    serde_json::from_slice(&to_bytes(busy.into_body(), 64000).await.unwrap())
                        .unwrap();
                assert_eq!(error["error"], "正在处理账号选择，请稍候");
            }
            p = serde_json::from_slice(&to_bytes(ok.into_body(), 64000).await.unwrap()).unwrap();
            p["choice"] = json!("register");
        }
        assert_eq!(f.counts.choice.load(SeqCst), 1);
        assert_eq!(f.counts.code.load(SeqCst), 1);
        let profile = f.g.read().await.unwrap().identity_profile().await.unwrap();
        assert!(profile.needs_nickname);
        assert_eq!(profile.suggested_nickname.as_deref(), Some("Login name"));
        for _ in 0..10 {
            run(&f.public, start(), 200).await;
        }
        run(&f.public, start(), 429).await;
        assert_eq!(f.counts.sms.load(SeqCst), 11);
    })
    .await
}

#[tokio::test]
async fn kick_protects_only_the_target_and_a_lost_response_does_not_undo_it() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let login = password_login(&f, "one@example.org", 200).await;
        let target = login["token"].as_str().unwrap();
        let kick = || {
            req(
                "/api/clients/revoke",
                "synthetic",
                Some(json!({"sessionId":login["sessionId"]})),
            )
        };
        for point in [10, 11, 12] {
            inject(&f, point);
            run(&f.public, kick(), 503).await;
            assert!(alive(&f, "synthetic").await);
            assert_eq!(alive(&f, target).await, point == 10);
        }
        let login = password_login(&f, "one@example.org", 200).await;
        let target = login["token"].as_str().unwrap();
        let (_, r) = run(
            &f.public,
            req("/api/auth/refresh", target, Some(json!({}))),
            200,
        )
        .await;
        run(
            &f.public,
            req(
                "/api/clients/revoke",
                "synthetic",
                Some(json!({"sessionId":login["sessionId"]})),
            ),
            200,
        )
        .await;
        assert!(!alive(&f, r["token"].as_str().unwrap()).await);
        assert!(!alive(&f, target).await);
        assert!(alive(&f, "synthetic").await);
    })
    .await
}
#[tokio::test]
async fn confirmed_deletion_remains_denied_even_when_commit_or_reply_is_lost() {
    for point in [10, 11, 12] {
        isolated(move |db| async move {
            let f = fixture(&db).await;
            let l = seed_old(&f, "deleting").await;
            f.counts.delete.store(202, SeqCst);
            inject(&f, point);
            run(
                &f.public,
                req(
                    "/api/account/delete",
                    "deleting",
                    Some(json!({"confirm":"DELETE"})),
                ),
                503,
            )
            .await;
            assert!(!alive(&f, "deleting").await);
            assert_eq!(
                f.g.bindings.protection.check(&l.wid.to_string()).is_err(),
                point >= 11
            );
            let state: String =
                sqlx::query_scalar("SELECT state FROM control.identity_effect WHERE kind='delete'")
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(state, if point < 12 { "sending" } else { "done" });
            assert!(alive(&f, "synthetic").await);
        })
        .await
    }
}
#[tokio::test]
async fn concurrent_refreshes_and_first_use_converge_on_one_receipt() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let refresh = || {
            run(
                &f.public,
                req("/api/auth/refresh", "synthetic", Some(json!({}))),
                200,
            )
        };
        let lock =
            f.g.exchange_lock(&format!("refresh:{}", hash("synthetic")))
                .await
                .lock_owned()
                .await;
        let (_, v) = run(
            &f.public,
            req("/api/auth/refresh", "synthetic", Some(json!({}))),
            409,
        )
        .await;
        assert_eq!(v["error"], "登录已刷新，请使用新凭据");
        drop(lock);
        let (_, a) = refresh().await;
        let (_, b) = refresh().await;
        assert_eq!(a, b);
        let t = a["token"].as_str().unwrap();
        let (l, r) = tokio::join!(alive(&f, t), alive(&f, t));
        assert!(l && r);
        assert!(!alive(&f, "synthetic").await);
    })
    .await
}

#[tokio::test]
async fn unactivated_refresh_can_logout_without_remote_confirmation() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        seed_old(&f, "legacy-logout").await;
        let mut tokens = vec![];
        for t in ["synthetic", "legacy-logout"] {
            let (_, r) = run(&f.public, req("/api/auth/refresh", t, Some(json!({}))), 200).await;
            tokens.push((t, r["token"].as_str().unwrap().to_owned()));
        }
        f.g.checked.lock().await.clear();
        f.servers[0].abort();
        f.servers[3].abort();
        for (old, new) in tokens {
            let (h, v) = run(
                &f.public,
                req("/api/auth/logout", &new, Some(json!({}))),
                200,
            )
            .await;
            assert_eq!(v["ok"], true);
            assert!(h["set-cookie"].to_str().unwrap().contains("Max-Age=0"));
            for t in [old, &new] {
                assert_eq!(
                    f.g.bindings.protection.check(&hash(t)),
                    Err(CoreError::Unauthorized)
                );
                run(
                    &f.public,
                    req("/api/client/logout", t, Some(json!({}))),
                    200,
                )
                .await;
            }
            assert!(
                f.g.read()
                    .await
                    .unwrap()
                    .refresh_receipt(&hash(&new), true)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    })
    .await
}
#[tokio::test]
async fn legacy_self_kick_completes_with_an_offline_node() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let s = seed_old(&f, "self").await;
        f.servers[3].abort();
        let (_, r) = run(
            &f.public,
            req(
                "/api/clients/revoke",
                "self",
                Some(json!({"sessionId":s.session.id})),
            ),
            200,
        )
        .await;
        assert_eq!(r, json!({"ok":true}));
        assert!(!alive(&f, "self").await);
        let mut tx = f.g.write(&call()).await.unwrap();
        let row = tx.claim_identity_change().await.unwrap().unwrap();
        assert_eq!(row.kind, "legacy_logout");
        assert_eq!(
            f.g.deliver_change(&row, &call()).await,
            Err(CoreError::Busy)
        );
        tx.retry_change(&row.id, None).await.unwrap();
        tx.commit().await.unwrap();
    })
    .await
}
#[tokio::test]
async fn damaged_cipher_cannot_block_local_logout() {
    isolated(|db|async move{
        let f=fixture(&db).await;
        let fence=f.g.ctx.claim(&f.g.store,&call()).await.unwrap();
        db.seed(&f.g.store,&f.g.ctx,&fence,"UPDATE control.identity_secrets SET ciphertext='damaged' WHERE id='identity-session:s'").await;
        run(&f.public,req("/api/user/profile","synthetic",None),503).await;
        run(&f.public,req("/api/client/logout","synthetic",Some(json!({}))),200).await;
        run(&f.public,req("/api/user/profile","synthetic",None),401).await;
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM control.identity_secrets WHERE id='identity-session:s'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(n,0);
    }).await
}

#[tokio::test]
async fn device_pair_is_not_an_external_code_or_a_renewable_binding() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let g = &f.g;
        let w = g.network.primary;
        let other = *g.network.legacy.iter().next().unwrap();
        let key = g.resource_digest("device_pair", "test-code").unwrap();
        let external = g.resource_digest("ext_pair", "test-code").unwrap();
        assert_ne!(key, external);
        assert_eq!(key, g.resource_digest("device_pair", "TEST CODE").unwrap());
        let expires = now() + 590_000;
        let registration = core_domain::domains::devices::PairRegistration {
            digest: hash("TESTCODE"),
            expires,
            attempt: Uuid::new_v4(),
        };
        let mut tx = g.write(&call()).await.unwrap();
        tx.apply_device_pair(w, "first", &key, &registration)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(g.lookup_resource("ext_pair", &external).await.is_err());
        let mut read = g.read().await.unwrap();
        assert!(
            read.pair_receipt(w, "first", &registration.receipt(w, "first", true))
                .await
                .unwrap()
        );
        let changed = core_domain::domains::devices::PairRegistration {
            attempt: Uuid::new_v4(),
            ..registration.clone()
        };
        assert!(
            read.pair_receipt(w, "first", &changed.receipt(w, "first", true))
                .await
                .is_err()
        );
        drop(read);
        assert_eq!(
            g.lookup_resource("device_pair", &key)
                .await
                .unwrap()
                .version,
            expires
        );
        let mut tx = g.write(&call()).await.unwrap();
        tx.apply_device_pair(w, "first", &key, &registration)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        for (wid, receipt, until) in [
            (other, "collision", expires),
            (w, "extend", expires + 1),
            (w, "first", expires + 2),
            (w, "expired", now() - 1),
        ] {
            let mut tx = g.write(&call()).await.unwrap();
            assert!(
                tx.apply_device_pair(
                    wid,
                    receipt,
                    &key,
                    &core_domain::domains::devices::PairRegistration {
                        expires: until,
                        ..registration.clone()
                    }
                )
                .await
                .is_err()
            );
        }
        let mut tx = g.write(&call()).await.unwrap();
        tx.revoke_resource("device_pair", &key, w).await.unwrap();
        tx.commit().await.unwrap();
        for receipt in ["first", "again"] {
            let mut tx = g.write(&call()).await.unwrap();
            assert!(
                tx.apply_device_pair(w, receipt, &key, &registration)
                    .await
                    .is_err()
            );
        }
        assert!(g.lookup_resource("device_pair", &key).await.is_err());
    })
    .await
}

#[tokio::test]
async fn device_directory_ignores_stale_snapshots_and_proves_effects() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let g = &f.g;
        let w = g.network.primary;
        let d = hash("active token");
        let mut tx = g.write(&call()).await.unwrap();
        assert!(!tx.directory_applied(w, "a").await.unwrap());
        tx.apply_device(w, "a", "device", 2, Some(&d))
            .await
            .unwrap();
        drop(tx);
        let mut tx = g.write(&call()).await.unwrap();
        assert!(!tx.directory_applied(w, "a").await.unwrap());
        tx.apply_device(w, "a", "device", 2, Some(&d))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let r = g.lookup_resource("device", &d).await.unwrap();
        assert_eq!(r.principal, "device");
        let mut tx = g.write(&call()).await.unwrap();
        assert!(tx.directory_applied(w, "a").await.unwrap());
        tx.apply_device(w, "a", "device", 2, Some(&d))
            .await
            .unwrap();
        tx.apply_device(w, "b", "device", 3, None).await.unwrap();
        tx.apply_device(w, "c", "device", 2, Some(&d))
            .await
            .unwrap();
        tx.apply_device(w, "d", "device", 3, Some(&d))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(g.lookup_resource("device", &d).await.is_err());
        let mut tx = g.write(&call()).await.unwrap();
        for k in ["a", "b", "c", "d"] {
            assert!(tx.directory_applied(w, k).await.unwrap())
        }
        assert!(matches!(
            tx.apply_device(w, "a", "other", 2, None).await,
            Err(CoreError::Conflict)
        ));
    })
    .await
}

#[tokio::test]
async fn scoped_session_and_callbacks_cannot_be_resurrected_by_replay() {
    use core_domain::domains::connectors::RouteChange;
    isolated(|db| async move {
        let f = fixture(&db).await;
        let g = &f.g;
        let w = g.network.primary;
        let ctx = core_store::test_support::workspace(w, 1).0;
        let fence = ctx.claim(&db.other, &call()).await.unwrap();
        run(&f.public, req("/api/thing/42", "synthetic", None), 200).await;
        let mut grant = g
            .read()
            .await
            .unwrap()
            .session_facts("s")
            .await
            .unwrap()
            .unwrap();
        let mut tx = db.other.write(&ctx, &fence).await.unwrap();
        assert!(tx.check_projection("s", 9, true).await.unwrap());
        assert!(!tx.check_projection("s", 8, true).await.unwrap());
        grant.revoked = Some(now());
        grant.version = 10;
        assert!(tx.project_session(&grant).await.unwrap());
        grant.revoked = None;
        grant.version = 9;
        assert!(!tx.project_session(&grant).await.unwrap());
        assert!(!tx.check_projection("s", 9, false).await.unwrap());
        tx.queue_callback(RouteChange::Monitor("test", true))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        g.network
            .changes(Arc::new(Dependencies))
            .deliver(
                &Change {
                    id: "change1".into(),
                    kind: "profile".into(),
                    reference: "local-owner".into(),
                    facts: None,
                    session_version: None,
                    instance: None,
                },
                &call(),
            )
            .await
            .unwrap();
        let mut first = None;
        for enabled in [true, false, true] {
            let mut tx = db.other.write(&ctx, &fence).await.unwrap();
            if first.is_some() {
                tx.queue_callback(RouteChange::Monitor("test", enabled))
                    .await
                    .unwrap();
            }
            let r = tx.pending_callback().await.unwrap().unwrap();
            tx.commit().await.unwrap();
            assert!(g.publish(db.wid, 1, &r, &call()).await.is_err());
            f.auth.publish(w, 1, &r, &call()).await.unwrap();
            if let Some(prior) = &first {
                g.publish(w, 1, prior, &call()).await.unwrap();
            }
            let result = g.lookup_resource("github", &hash("test")).await;
            assert_eq!(result.is_ok(), enabled);
            if let Ok(v) = result {
                assert_eq!(v.principal, "github.hook:test")
            }
            let mut tx = db.other.write(&ctx, &fence).await.unwrap();
            tx.ack_callback(&r).await.unwrap();
            tx.commit().await.unwrap();
            first.get_or_insert(r);
        }
    })
    .await
}

#[tokio::test]
async fn checked_user_and_inflight_status_do_not_invalidate_rotated_session() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let s =
            f.g.read()
                .await
                .unwrap()
                .primary(Some(&hash("synthetic")), None)
                .await
                .unwrap()
                .unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.rotate(&s, &hash("rotated"), s.expires + 10)
            .await
            .unwrap();
        let event = tx.claim_identity_change().await.unwrap().unwrap();
        assert_eq!(event.kind, "rotated");
        assert_eq!(event.reference, s.session.id);
        assert_eq!(event.facts.as_ref().unwrap().version, 10);
        tx.commit().await.unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        assert!(matches!(
            tx.checked_session(&s.session, true).await,
            Err(CoreError::Busy)
        ));
        drop(tx);
        assert!(matches!(
            f.g.verify_user(s, true, &call()).await,
            Err(CoreError::Busy)
        ));
        run(&f.public, req("/api/thing/42", "rotated", None), 200).await;
    })
    .await;
}

#[tokio::test]
async fn oauth_directory_tracks_both_providers_and_consumption() {
    use core_domain::domains::connectors::RouteChange;
    isolated(|db| async move{
        let f=fixture(&db).await;
        let w=f.g.network.primary;
        let ctx=core_store::test_support::workspace(w,1).0;
        let fence=ctx.claim(&db.other,&call()).await.unwrap();
        for (provider,kind) in [("gmail","google_oauth"),("github","github_oauth")]{
            let digest=hash(provider);
            let expires=now()+MONTH;
            db.seed(&db.other,&ctx,&fence,&format!("INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,state_hash,redirect,expires_at,status)
             VALUES(app.current_wid(),'{provider}','s',9,'{provider}','{digest}','',{expires},'pending')")).await;
            for consumed in [false,true]{
                let mut tx=db.other.write(&ctx,&fence).await.unwrap();
                tx.queue_callback(if consumed{RouteChange::Consumed(&digest)}else{RouteChange::State{hash:&digest,session:"s",expires}}).await.unwrap();
                let r=tx.pending_callback().await.unwrap().unwrap();
                tx.commit().await.unwrap();
                assert_eq!(r.kind,kind);
                f.auth.publish(w,1,&r,&call()).await.unwrap();
                let lookup=f.g.lookup_resource(kind,&digest).await;
                if consumed{assert!(lookup.is_err())}else{assert_eq!(lookup.unwrap().principal,format!("oauth.{provider}"))}
                let mut tx=db.other.write(&ctx,&fence).await.unwrap();
                tx.ack_callback(&r).await.unwrap();
                tx.commit().await.unwrap();
            }
        }
    }).await
}

#[tokio::test]
async fn missing_grant_retirement_port_never_acknowledges_a_cleanup() {
    assert_eq!(
        Dependencies
            .cancel_grant(Uuid::new_v4(), Uuid::new_v4(), &call())
            .await,
        Err(CoreError::MissingService)
    );
}

#[tokio::test]
async fn image_ports_forward_the_original_transaction_and_result() {
    use core_domain::domains::models::{Change as ModelChange, Links, network::Network};

    struct Images;
    impl core_domain::domains::models::SessionCheck for Images {
        fn recheck<'a>(&'a self, _: &'a WorkspaceContext) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
    }
    impl ModelEvents for Images {
        fn running<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn changed<'a>(&'a self, _: &'a mut PgWrite, _: ModelChange<'a>) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn image_task<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            operation: &'a str,
        ) -> Pending<'a, String> {
            Box::pin(async move {
                assert_eq!(operation, "draw");
                tx.lock_workflow().await?;
                Ok("task".into())
            })
        }
        fn save_image<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            operation: &'a str,
            model_id: &'a str,
            mime: &'a str,
            bytes: &'a [u8],
        ) -> Pending<'a, String> {
            Box::pin(async move {
                assert_eq!(
                    (operation, model_id, mime, bytes),
                    ("draw", "model", "image/png", &b"data"[..])
                );
                let receipt = tx
                    .accept_delivery(
                        "image-test",
                        operation,
                        core_domain::access::RequestHash::of(bytes),
                        "receipt",
                    )
                    .await?;
                assert!(receipt.is_none());
                Ok("receipt".into())
            })
        }
    }
    isolated(|db| async move {
        let links = ModelLinks {
            auth: Arc::new(Images),
            events: Images,
            network: Network::Local,
        };
        let store = db.store().await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(links.image_task(&mut tx, "draw").await.unwrap(), "task");
        assert_eq!(
            links
                .save_image(&mut tx, "draw", "model", "image/png", b"data")
                .await
                .unwrap(),
            "receipt"
        );
        assert_eq!(
            tx.accept_delivery(
                "image-test",
                "draw",
                core_domain::access::RequestHash::of(b"data"),
                "other"
            )
            .await
            .unwrap()
            .as_deref(),
            Some("receipt")
        );
        drop(tx);
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.inbound_receipt WHERE source='image-test'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(count, 0);
    })
    .await;
}

#[tokio::test]
async fn model_links_and_phone_share_scope_but_require_native_proof_for_grants() {
    use core_domain::domains::{
        devices::Identity,
        models::{Change as ModelChange, Links, network::Network},
    };
    use core_service::domains::identity::DeviceIdentity;
    use core_service::http::RequestAuth;
    struct Unused;
    impl ModelEvents for Unused {
        fn running<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
            Box::pin(async { Err(CoreError::Internal) })
        }
        fn changed<'a>(&'a self, _: &'a mut PgWrite, _: ModelChange<'a>) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::Internal) })
        }
    }
    isolated(|db| async move {
        let f = fixture(&db).await;
        let links = ModelLinks {
            auth: f.auth.clone(),
            network: Network::Public { exceptions: vec![] },
            events: Unused,
        };
        let permit = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        let mut tx = f.g.store.write(&f.g.ctx, &permit).await.unwrap();
        assert_eq!(
            links.image_task(&mut tx, "op").await,
            Err(CoreError::MissingService)
        );
        assert_eq!(
            links
                .save_image(&mut tx, "op", "model", "image/png", b"image")
                .await,
            Err(CoreError::MissingService)
        );
        drop(tx);
        let identity = DeviceIdentity {
            auth: f.auth.clone(),
            local_node: false,
            platform: None,
        };
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &permit,
            "INSERT INTO control.client_sessions VALUES(app.current_wid(),'s','android',1,NULL)",
        )
        .await;
        for (native, internal) in [(false, false), (true, false), (true, true)] {
            f.g.checked.lock().await.clear();
            f.counts.public_account.store(!internal, SeqCst);
            let path = "/api/thing/42";
            let mut env = envelope(
                f.g.network.main(),
                1,
                Uuid::new_v4(),
                Some(&Session {
                    id: "s".into(),
                    version: 9,
                }),
                "GET /api/thing/{id}".into(),
                path,
            )
            .unwrap();
            if native {
                env.nonce = env.nonce.replace('.', "~native.");
            }
            let (raw, sig) = key(1).sign(&env).unwrap().encode();
            let (parts, _) = HttpRequest::get(path)
                .header(ENVELOPE, raw)
                .header(SIGNATURE, sig)
                .body(Body::empty())
                .unwrap()
                .into_parts();
            let ctx = f
                .auth
                .authorize(
                    core_wire::public::RouteId("/api/thing/{id}"),
                    &parts,
                    &call(),
                )
                .await
                .unwrap();
            assert_eq!(
                identity
                    .owner(&ctx, &call())
                    .await
                    .unwrap()
                    .phone_grant_allowed,
                native
            );
            assert!(identity.phone_active(&ctx, "s", &call()).await.unwrap());
            links.recheck(&ctx).await.unwrap();
            let mut read = db.other.read(&ctx).await.unwrap();
            let user = links.authorize_read(&mut read, None).await.unwrap();
            assert!(user.owner);
            assert_eq!(matches!(user.network, Network::Local), internal);
            assert!(matches!(
                links.authorize_read(&mut read, Some("absent")).await,
                Err(CoreError::NotFound)
            ));
            drop(read);
            let fence = ctx.claim(&db.other, &call()).await.unwrap();
            let mut tx = db.other.write(&ctx, &fence).await.unwrap();
            assert!(links.authorize(&mut tx, None).await.unwrap() == user);
            drop(tx);
            if internal {
                run(
                    &f.public,
                    req("/api/auth/logout", "synthetic", Some(json!({}))),
                    200,
                )
                .await;
                // Even a still-current W projection cannot authorize a late model result.
                assert_eq!(
                    db.other
                        .read(&ctx)
                        .await
                        .unwrap()
                        .projected_version("s")
                        .await
                        .unwrap(),
                    Some(9)
                );
                assert_eq!(links.recheck(&ctx).await, Err(CoreError::Unauthorized));
            }
        }
    })
    .await
}
