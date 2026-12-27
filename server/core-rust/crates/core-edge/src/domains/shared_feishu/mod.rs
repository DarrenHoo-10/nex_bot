//! G is the sole owner of a configured shared app. Install Shared in both
//! listeners alongside D02's Arc<Gateway>. W and N only receive scoped links.
use crate::{
    domains::identity::Gateway,
    http::{self, ApiError, AppState, BoundedBody, LegacyJson, Required, Route, Timeout, jobs},
};
use axum::{
    extract::State,
    http::{HeaderMap, Uri},
    response::Response,
    routing::{get, post},
};
use core_domain::{
    CoreError, Result,
    domains::{
        identity::{now, text},
        shared_feishu::*,
    },
    legacy_crypto::WorkspaceCipher,
    ports::Call,
};
use core_store::{ReadTx, Store, WriteTx, domains::shared_feishu::*};
use core_wire::{
    domains::shared_feishu::*,
    internal::{RouteTarget, Target},
    public::LegacyResponse,
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, timeout};
use uuid::Uuid;
mod worker;
pub use worker::JOBS;

/// D02 / finance check an active native session or the bound owner. The
/// cutover controller supplies a cancellation handle only after old WS close.
pub trait Authority: Send + Sync {
    fn authorized(&self, target: RouteTarget) -> BoxFuture<'_, Result<bool>>;
    fn ownership(&self, app: &str) -> Result<Ownership>;
}
pub struct Ownership {
    pub revoked: tokio_util::sync::CancellationToken,
    pub disconnected: i64,
    pub last_key: Option<String>,
    pub catchup: String,
}
pub struct Shared {
    pub primary: Uuid,
    pub links: Vec<Link>,
    pub app: Option<String>,
    pub managed: bool,
    pub cipher: WorkspaceCipher,
    pub authority: Arc<dyn Authority>,
}
impl Shared {
    fn link(&self, wid: Uuid) -> Result<&Link> {
        let mut links = self.links.iter().filter(|l| l.target.wid == wid);
        let l = links.next().ok_or(CoreError::Forbidden)?;
        if links.next().is_some() || (wid == self.primary) != (l.target.target == Target::Workspace)
        {
            return Err(CoreError::Forbidden);
        }
        Ok(l)
    }
    fn guard(&self, app: &str) -> Result<Ownership> {
        if self.app.as_deref() != Some(app) {
            return Err(bad("application_not_shared"));
        }
        let hold = self.authority.ownership(app)?;
        if hold.revoked.is_cancelled() || hold.disconnected <= 0 {
            return Err(bad("channel_not_transferred"));
        }
        Ok(hold)
    }
}
type Reply = std::result::Result<Response, ApiError>;
fn ok(v: impl serde::Serialize) -> Response {
    http::legacy(LegacyResponse {
        status: 200,
        body: v,
    })
}
const fn account_route(path: &'static str) -> Route {
    Route::new(path, Timeout::Normal, || post(accounts))
        .public()
        .csrf(http::Csrf::SameSite("无效的跨站请求"))
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/feishu/accounts", Timeout::Normal, || get(accounts)).public(),
    account_route("/api/feishu/accounts/bind"),
    account_route("/api/feishu/accounts/unbind"),
    account_route("/api/feishu/accounts/claim"),
];
// D02's internal header verifier only accepts its own check route. Here the
// full original Packet is authenticated in the handler, including the body.
pub const INTERNAL_ROUTES: &[Route] = &[
    Route::new(COMMAND, Timeout::Normal, || post(command))
        .public()
        .body_limit(15_000_000),
    Route::new(REGISTER_SCAN, Timeout::Normal, || post(register_scan))
        .public()
        .body_limit(8192),
];

/// Only the primary W can issue a D19 scan. Store a digest and a short
/// routing lifetime. The URL stays in W and is rechecked there on every GET.
async fn register_scan(
    State(state): State<AppState>,
    Required(call): Required<Call>,
    h: HeaderMap,
    LegacyJson { value: packet, .. }: LegacyJson<Packet>,
) -> Reply {
    if h.contains_key("cookie") || h.contains_key("authorization") {
        return Err(CoreError::Unauthorized.into());
    }
    let cfg = state.service::<Arc<Shared>>()?;
    let link = cfg.link(cfg.primary)?;
    let (env, r) = verify::<ScanRoute>(
        &link.inbound,
        link.target,
        link.epoch,
        REGISTER_SCAN,
        &packet,
    )?;
    // Tolerate a small W/G clock difference without extending the
    // lifetime of the route beyond fifteen minutes on this gateway.
    let limit = now() + 900_000;
    if r.digest.len() != 64
        || !r
            .digest
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        || r.expires > limit + 30_000
    {
        return Err(CoreError::Invalid.into());
    }
    let gateway = state.service::<Arc<Gateway>>()?;
    let mut tx = gateway.write(&call).await?;
    tx.consume_nonce(&env.nonce, env.deadline).await?;
    tx.register_resource(
        "feishu_scan",
        &r.digest,
        &core_store::domains::identity::Resource {
            destination: link.target,
            version: 1,
            principal: "feishu_scan".into(),
        },
        r.expires.min(limit),
    )
    .await?;
    tx.commit().await?;
    Ok(ok(json!({"ok":true})))
}

fn credential(h: &HeaderMap) -> Result<&str> {
    if let Some(v) = h.get("authorization") {
        let v = v.to_str().map_err(|_| CoreError::Unauthorized)?.trim();
        return Ok(v
            .split_once(' ')
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map_or(v, |(_, token)| token.trim()));
    }
    h.get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|v| v.trim().strip_prefix("nex="))
        .ok_or(CoreError::Unauthorized)
}
async fn accounts(
    State(state): State<AppState>,
    Required(call): Required<Call>,
    h: HeaderMap,
    uri: Uri,
    body: BoundedBody,
) -> Reply {
    let token = credential(&h)?;
    let g = state.service::<Arc<Gateway>>()?;
    let user = g.resolve_token(token, false, &call).await?;
    let cfg = state.service::<Arc<Shared>>()?;
    if cfg.app.is_none() && uri.path() == "/api/feishu/accounts" {
        return Ok(ok(json!([])));
    }
    let target = user.target(cfg.primary);
    let mut read = g.read().await?;
    let account = read.feishu_account(target.wid).await?;
    if uri.path() == "/api/feishu/accounts" {
        return Ok(ok(read
            .feishu_apps(&account, cfg.managed && target.wid == cfg.primary)
            .await?));
    }
    drop(read);
    let input: Value =
        serde_json::from_slice(&body.read().await?).map_err(|_| CoreError::MalformedBody)?;
    let app = text(&input["appId"], 100)?;
    let action = uri.path().rsplit('/').next().ok_or(CoreError::Invalid)?;
    let chat = if action == "claim" {
        text(&input["chatId"], 200)?
    } else {
        ""
    };
    if action != "unbind" {
        cfg.guard(app)?;
    }
    let current = g.resolve_token(token, true, &call).await?;
    if current.target(cfg.primary) != target || current.session() != user.session() {
        return Err(CoreError::Unauthorized.into());
    }
    let mut tx = g.write(&call).await?;
    let result = tx.feishu_change(&account, action, app, chat).await?;
    tx.commit().await?;
    Ok(ok(result))
}

async fn command(
    State(state): State<AppState>,
    Required(call): Required<Call>,
    h: HeaderMap,
    LegacyJson { value: packet, .. }: LegacyJson<Packet>,
) -> Reply {
    if h.contains_key("cookie") || h.contains_key("authorization") {
        return Err(CoreError::Unauthorized.into());
    }
    let g = state.service::<Arc<Gateway>>()?;
    let cfg = state.service::<Arc<Shared>>()?;
    let (env, cmd) = cfg
        .links
        .iter()
        .find_map(|link| {
            verify::<Command>(&link.inbound, link.target, link.epoch, COMMAND, &packet).ok()
        })
        .ok_or(CoreError::Unauthorized)?;
    let target = cfg.link(env.wid)?.target;
    let scope = match &cmd {
        Command::Check(s) | Command::Read { scope: s, .. } => s,
        Command::Upload { send: p, .. }
        | Command::Send(p)
        | Command::Lookup(p)
        | Command::Reconcile { send: p, .. } => &p.scope,
    };
    // A signed cancellation can only close the matching target and digest.
    // It cannot expose a receipt to an owner whose binding has expired.
    if let Command::Reconcile {
        send,
        decision,
        message_id: None,
        evidence,
    } = &cmd
        && decision == "cancel"
    {
        let mut tx = g.write(&call).await?;
        tx.consume_nonce(&env.nonce, env.deadline).await?;
        let o = tx.close_feishu_send(target.wid, send, evidence).await?;
        tx.commit().await?;
        return Ok(ok(o));
    }
    let lease = cfg.guard(&scope.app_id)?;
    if (!scope.group || target.target == Target::Legacy)
        && !cfg.authority.authorized(target).await?
    {
        return Err(CoreError::Forbidden.into());
    }
    let send = match &cmd {
        Command::Read {
            message_id,
            resource,
            ..
        } => {
            let parent = g
                .read()
                .await?
                .feishu_resource_parent(target.wid, scope, message_id)
                .await?;
            let creds = g
                .read()
                .await?
                .channel_credentials(&scope.app_id, &cfg.cipher)
                .await?;
            let data = creds
                .authenticate()
                .await?
                .resource(
                    &scope.chat_id,
                    scope.group,
                    message_id,
                    parent.as_deref(),
                    resource,
                )
                .await?;
            if lease.revoked.is_cancelled() {
                return Err(CoreError::StaleFence.into());
            }
            g.read().await?.feishu_live(target.wid, scope).await?;
            return Ok(ok(data));
        }
        Command::Check(_) => {
            g.read().await?.feishu_live(target.wid, scope).await?;
            return Ok(ok(json!({"ok":true})));
        }
        Command::Send(s) if s.msg_type != "upload_image" => s,
        Command::Upload { send: s, .. }
            if s.msg_type == "upload_image" && s.operation == "send" =>
        {
            s
        }
        Command::Upload { .. } | Command::Send(_) => return Err(CoreError::Invalid.into()),
        Command::Lookup(s) | Command::Reconcile { send: s, .. } => s,
    };

    if let Command::Reconcile {
        ref decision,
        ref message_id,
        ref evidence,
        ..
    } = cmd
    {
        match (decision.as_str(), message_id) {
            ("delivered", Some(id)) => {
                g.read()
                    .await?
                    .feishu_send_status(target.wid, send)
                    .await?
                    .ok_or(CoreError::NotFound)?;
                let api = g
                    .read()
                    .await?
                    .channel_credentials(&scope.app_id, &cfg.cipher)
                    .await?;
                if !matches_delivery(send, id, &api.authenticate().await?.message(id).await?) {
                    return Err(CoreError::InputMismatch.into());
                }
            }
            ("not_delivered", None) => {}
            _ => return Err(CoreError::Invalid.into()),
        }
        let mut tx = g.write(&call).await?;
        tx.consume_nonce(&env.nonce, env.deadline).await?;
        let result = tx
            .decide_feishu(target.wid, send, evidence, message_id.as_deref())
            .await?;
        tx.commit().await?;
        return Ok(ok(result));
    }
    let prior = g.read().await?.feishu_send_status(target.wid, send).await?;
    if matches!(&cmd, Command::Lookup(_)) {
        return Ok(ok(prior.ok_or(CoreError::NotFound)?));
    }
    if let Some(o) = prior
        && !matches!(o.state.as_str(), "pending" | "retry")
    {
        return Ok(ok(o));
    }
    // Finish all fallible preparation before the durable sending transition.
    let creds = g
        .read()
        .await?
        .channel_credentials(&scope.app_id, &cfg.cipher)
        .await?;
    let api = match creds.authenticate().await {
        Ok(api) => api,
        Err(e) => return Ok(ok(transport::before_send(&e))),
    };
    let mut tx = g.write(&call).await?;
    tx.consume_nonce(&env.nonce, env.deadline).await?;
    let reservation = tx.reserve_feishu(target.wid, send, true).await?;
    let context = tx.context().clone();
    let fence = tx.fence().clone();
    if lease.revoked.is_cancelled() {
        return Err(CoreError::StaleFence.into());
    }
    tx.commit().await?;
    let attempt = match reservation {
        Reservation::Recorded(o) => return Ok(ok(o)),
        Reservation::Start(a) => a,
    };
    let sent = if lease.revoked.is_cancelled() {
        Err(CoreError::StaleFence)
    } else if let Command::Upload { base64, .. } = &cmd {
        api.upload(send, base64).await
    } else {
        api.send(send).await
    };
    let outcome = transport::send_outcome(sent);
    state
        .store()?
        .register_result(
            &context,
            &fence,
            &GatewaySendResult {
                attempt,
                outcome: &outcome,
            },
        )
        .await?;
    Ok(ok(outcome))
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode};
    use core_domain::domains::identity::Key;
    use std::{
        collections::{HashMap, HashSet},
        sync::Mutex,
    };
    #[test]
    fn credential_scheme_is_case_insensitive() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "bEaReR  fixture".parse().unwrap());
        assert_eq!(credential(&headers).unwrap(), "fixture");
    }
    #[tokio::test]
    async fn node_commit_then_lost_ack() {
        let route = RouteTarget {
            target: Target::Legacy,
            wid: Uuid::new_v4(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let link = Link::new(
            route,
            7,
            Key::new(&[1; 32]).unwrap(),
            Key::new(&[2; 32]).unwrap(),
            &listener.local_addr().unwrap().to_string(),
        )
        .unwrap();
        let receipts = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let nonces = Arc::new(Mutex::new(HashSet::new()));
        let seen = receipts.clone();
        let consumed = nonces.clone();
        let router = Router::new().route(
            RECEIVE,
            post(move |Json(p): Json<Packet>| {
                let seen = seen.clone();
                let consumed = consumed.clone();
                async move {
                    let (e, d) =
                        verify::<Delivery>(&Key::new(&[1; 32]).unwrap(), route, 7, RECEIVE, &p)
                            .unwrap();
                    assert!(consumed.lock().unwrap().insert(e.nonce));
                    assert_eq!(digest(&d), d.digest);
                    let mut records = seen.lock().unwrap();
                    let exists = records.contains_key(&d.source_key);
                    let id = records
                        .entry(d.source_key.clone())
                        .or_insert_with(|| Uuid::new_v4().to_string())
                        .clone();
                    if !exists {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    Ok(Json(Receipt {
                        receipt_id: id,
                        digest: d.digest,
                        source_key: d.source_key,
                        response: None,
                    }))
                }
            }),
        );
        let scope = Scope {
            app_id: "a".into(),
            tenant_key: "t".into(),
            chat_id: "c".into(),
            actor_open_id: "o".into(),
            group: false,
            binding_version: 1,
            identity_version: 2,
        };
        let mut d = Delivery {
            source_key: source(&scope, "message", "m"),
            destination: route,
            scope,
            message_id: "m".into(),
            kind: "message".into(),
            event: json!({}),
            digest: String::new(),
        };
        d.digest = digest(&d);
        tokio::select! {
        _=axum::serve(listener,router)=>panic!("fixture closed"),
        _=async{
        assert!(link.post::<_,Receipt>(RECEIVE,&d).await.is_err());
        let r:Receipt=link.post(RECEIVE,&d).await.unwrap();
        assert_eq!(receipts.lock().unwrap()[&d.source_key],r.receipt_id);
        assert_eq!(receipts.lock().unwrap().len(),1);
        assert_eq!(nonces.lock().unwrap().len(),2);
        }=>{}
        }
    }
}
