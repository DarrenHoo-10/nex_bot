//! Select ownership before applying G's per-route body limits or rewriting
//! headers. Only an explicit directory miss is eligible for Node.
use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderValue, Method},
    middleware::{self, Next},
};
use core_domain::site::account::{RouteMode, unified_session_digest};
use core_wire::internal::{RouteTarget, Target};
use routing::{Check, Lifetime};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) fn admit(state: AccountRouteState) -> Result<()> {
    match state {
        AccountRouteState::Active => Ok(()),
        AccountRouteState::Disabled => Err(CoreError::Forbidden),
        AccountRouteState::Draining => Err(CoreError::Busy),
    }
}

const fn mutation(path: &'static str) -> Route {
    Route::new(path, Timeout::Normal, || post(routes::proxy))
        .public()
        .csrf(Csrf::Json("无效的会话请求"))
}

const fn account_mutation(path: &'static str) -> Route {
    Route::new(path, Timeout::Normal, || post(routes::proxy))
        .public()
        .csrf(Csrf::Json("无效的账号请求"))
}

const LOCAL: &[Route] = &[
    login_route("/api/auth/start"),
    login_route("/api/auth/respond"),
    login_route("/api/auth/continue"),
    login_route("/api/auth/verify"),
    login_route("/api/auth/poll"),
    login_route("/api/auth/email/continue"),
    login_route("/api/auth/register"),
    login_route("/api/auth/register/code"),
    get_route("/api/auth/callback"),
    get_route("/api/client/identity"),
    post_route("/api/client/login"),
];

#[derive(Clone)]
struct Destination {
    target: RouteTarget,
    check: Check,
}
enum Decision {
    Node,
    Login,
    Workspace(Destination),
}

pub(crate) fn router(g: Arc<Gateway>, state: http::AppState) -> Router {
    const MUTATIONS: &[Route] = &[
        mutation("/api/auth/logout"),
        mutation("/api/auth/refresh"),
        Route::new("/api/client/logout", Timeout::Normal, || {
            post(routes::proxy)
        })
        .public()
        .csrf(Csrf::SameSite("无效的会话请求")),
        Route::new("/api/clients/invite", Timeout::Normal, || {
            post(routes::proxy)
        })
        .public(),
        mutation("/api/clients/revoke"),
        mutation("/api/auth/sessions/revoke"),
        mutation("/api/user/nickname"),
        account_mutation("/api/account/methods"),
        account_mutation("/api/account/link/start"),
        account_mutation("/api/account/link/poll"),
        account_mutation("/api/account/link/confirm"),
        Route::new("/api/account/delete", Timeout::Normal, || {
            post(routes::proxy)
        })
        .public()
        .csrf(Csrf::Json("Invalid request")),
    ];
    let app = http::routes(&[LOCAL, MUTATIONS, PROXY_ROUTES], &state);
    let app = http::with_request_ids(security::layer(app, &state));
    app.layer(middleware::from_fn_with_state(
        (g, state.shutdown),
        dispatch,
    ))
}

async fn dispatch(
    State((g, shutdown)): State<(Arc<Gateway>, CancellationToken)>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(node) = &g.passthrough else {
        return http::errors::api(CoreError::Busy);
    };
    let relay = node.prepare(&req, &shutdown);
    let selected = tokio::time::timeout(Duration::from_secs(30), g.select_account(&mut req)).await;
    let mut response = match selected {
        Ok(Ok(Decision::Node)) => {
            return node
                .forward(req, relay)
                .await
                .unwrap_or_else(http::errors::api);
        }
        Ok(Ok(decision)) => {
            drop(relay);
            if let Decision::Workspace(dest) = decision {
                req.extensions_mut().insert(dest);
            }
            next.run(req).await
        }
        Ok(Err(e)) => http::errors::api(e),
        Err(_) => http::errors::api(CoreError::Timeout),
    };
    if response.status() == 503 {
        response
            .headers_mut()
            .entry(header::RETRY_AFTER)
            .or_insert(HeaderValue::from_static("3"));
    }
    response
}

async fn inspect(req: &mut Request) -> Result<Value> {
    let raw = to_bytes(std::mem::take(req.body_mut()), 256_000)
        .await
        .map_err(|_| CoreError::TooLarge)?;
    let data = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    *req.body_mut() = Body::from(raw);
    Ok(data)
}

impl Gateway {
    pub(crate) fn is_unified(&self) -> bool {
        self.network.unified
    }
    pub fn with_passthrough(mut self, backend: PassthroughBackend) -> Result<Self> {
        if self.store.is_forward_migrated()
            || self.store.signup_email_sha256().is_some()
            || !self.network.legacy.is_empty()
        {
            return Err(CoreError::Forbidden);
        }
        self.network.unified = true;
        self.passthrough = Some(backend);
        Ok(self)
    }
    async fn select_account(&self, req: &mut Request) -> Result<Decision> {
        let path = req.uri().path().to_owned();
        let path = path.as_str();
        if path == "/internal" || path.starts_with("/internal/") {
            return Err(CoreError::NotFound);
        }
        let post = req.method() == Method::POST;
        if LOCAL.iter().any(|r| r.path() == path) {
            if post
                && matches!(
                    path,
                    "/api/auth/start"
                        | "/api/auth/respond"
                        | "/api/auth/verify"
                        | "/api/auth/continue"
                        | "/api/auth/poll"
                )
            {
                let data = inspect(req).await?;
                if path != "/api/auth/start" {
                    let id = data["transactionId"].as_str().unwrap_or_default().trim();
                    if id.is_empty() || !self.read().await?.owns_login_transaction(id).await? {
                        return Ok(Decision::Node);
                    }
                } else if !matches!(data["method"].as_str(), Some("browser" | "apple" | "sms")) {
                    let mail = normalize_email_ascii(
                        data["account"]
                            .as_str()
                            .or_else(|| data["email"].as_str())
                            .unwrap_or_default(),
                    );
                    let matches = self
                        .read()
                        .await?
                        .account_routes_by_email_sha256(&hash(&mail))
                        .await?;
                    if matches.is_empty() {
                        return Ok(Decision::Node);
                    }
                    if matches.len() == 1 {
                        admit(matches[0].state)?
                    }
                }
            }
            return Ok(Decision::Login);
        }
        if !path.starts_with("/api/")
            && !path.starts_with("/hooks/github/")
            && !path.starts_with("/feishu/s/")
            && path != "/dcp/v1/connect"
            || matches!(
                path,
                "/api/client/update" | "/api/client/downloads" | "/api/client/linux/install.sh"
            )
            || path.starts_with("/api/client/installer/")
        {
            return Ok(Decision::Node);
        }
        let resource = if post && matches!(path, "/api/devices/claim" | "/api/ext/v1/pair") {
            let data = inspect(req).await?;
            Some((
                if path == "/api/devices/claim" {
                    "device_pair"
                } else {
                    "ext_pair"
                },
                data["code"].as_str().unwrap_or_default().to_owned(),
            ))
        } else if let Some(token) = path.strip_prefix("/feishu/s/") {
            Some(("feishu_scan", token.to_owned()))
        } else {
            match routing::classify_for_mode(req, &RouteMode::Plain) {
                Ok(found) => found,
                Err(_) => return Ok(Decision::Node),
            }
        };
        if let Some((kind, value)) = resource {
            let Ok(digest) = self.resource_digest(kind, &value) else {
                return Ok(Decision::Node);
            };
            let Some(found) = self
                .read()
                .await?
                .lookup_account_resource(kind, &digest)
                .await?
            else {
                return Ok(Decision::Node);
            };
            admit(found.state)?;
            self.bindings
                .protection
                .check(&found.account_wid.to_string())?;
            return Ok(Decision::Workspace(Destination {
                target: found.resource.destination,
                check: Check::Resource {
                    kind: kind.into(),
                    digest,
                    version: found.resource.version,
                },
            }));
        }
        let body_token = if path == "/api/session" && post {
            inspect(req).await?["token"].as_str().map(str::to_owned)
        } else {
            None
        };
        let Some(token) = body_token
            .as_deref()
            .or_else(|| auth::credential(req.headers()).ok())
        else {
            return Ok(Decision::Node);
        };
        let Ok(digest) = unified_session_digest(token) else {
            return Ok(Decision::Node);
        };
        let Some(found) = self
            .read()
            .await?
            .lookup_account_session_by_digest(&digest)
            .await?
        else {
            self.bindings.protection.check(&digest)?;
            return Ok(Decision::Node);
        };
        admit(found.state)?;
        self.bindings
            .protection
            .check(&found.account_wid.to_string())?;
        self.bindings.protection.check(&digest)?;
        let target = RouteTarget {
            wid: found.account_wid,
            target: Target::Workspace,
        };
        Ok(Decision::Workspace(Destination {
            target,
            check: Check::Session {
                session: found.active.session,
                digest,
            },
        }))
    }

    pub(super) async fn route_account(
        self: &Arc<Self>,
        state: http::AppState,
        mut req: Request,
        id: Uuid,
        call: &Call,
    ) -> ResultResponse {
        let Destination { target, check } =
            req.extensions_mut().remove().ok_or(CoreError::Forbidden)?;
        let path = req.uri().path().to_owned();
        let path = path.as_str();
        let method = req.method().clone();
        if let Check::Session { session, digest } = &check {
            let account = Some(target.wid);
            let is_account = path.starts_with("/api/account/");
            let is_delete = path == "/api/account/delete";
            let is_status = path == "/api/auth/status" && method == Method::GET;
            let logout =
                matches!(path, "/api/auth/logout" | "/api/client/logout") && method == Method::POST;
            let active = match self.live_session(account, session).await {
                Ok(active) if &active.digest == digest => active,
                Ok(_) | Err(CoreError::Unauthorized) if is_status => {
                    return Ok(self.status(false, None, false).await?);
                }
                Ok(_) | Err(CoreError::Unauthorized)
                    if is_account || path == "/api/auth/refresh" =>
                {
                    return Err(expired().into());
                }
                Ok(_) => return Err(CoreError::Unauthorized.into()),
                Err(e) => return Err(e.into()),
            };
            if logout {
                return Ok(self
                    .account_logout(target.wid, session, &session.id, false, call)
                    .await?);
            }
            if method == Method::POST
                && matches!(
                    path,
                    "/api/auth/refresh"
                        | "/api/account/delete"
                        | "/api/account/link/start"
                        | "/api/account/link/confirm"
                )
            {
                let peer = req.extensions().get::<Peer>().copied().unwrap_or_default();
                self.budgets
                    .login
                    .take(limits::ip_key(peer.ip), "登录尝试过多，请稍后重试")
                    .await?;
            }
            if is_account {
                let peer = req.extensions().get::<Peer>().copied().unwrap_or_default();
                let origin = req
                    .extensions()
                    .get::<crate::domains::public_assets::RequestOrigin>()
                    .map_or(self.origin.as_str(), |v| v.0.as_str());
                let remote = !peer.private && !peer.loopback && !origin.starts_with("https:");
                if remote {
                    return Err(error(
                        426,
                        if is_delete {
                            "远程账号注销须使用 HTTPS Core 地址"
                        } else {
                            "远程账号绑定须使用 HTTPS Core 地址"
                        },
                    )
                    .into());
                }
                if !is_delete && !self.provider.attested() {
                    return Err(error(404, "账号绑定暂未开放").into());
                }
            }
            let fresh = is_delete
                || path == "/api/account/link/start"
                || path == "/api/account/link/confirm";
            let (s, u) = match self.verify_scoped(account, active, fresh, call).await {
                Ok(Resolved::Main(s, u)) => (s, u),
                Ok(Resolved::Old(_)) => return Err(CoreError::Forbidden.into()),
                Err(CoreError::Unauthorized) if is_status => {
                    return Ok(self.status(false, None, false).await?);
                }
                Err(CoreError::Unauthorized) if is_account || path == "/api/auth/refresh" => {
                    return Err(expired().into());
                }
                Err(e) => return Err(e.into()),
            };
            if matches!(
                path,
                "/api/session"
                    | "/api/auth/status"
                    | "/api/clients"
                    | "/api/clients/invite"
                    | "/api/clients/revoke"
                    | "/api/auth/refresh"
                    | "/api/auth/sessions"
                    | "/api/auth/sessions/list"
                    | "/api/auth/sessions/revoke"
                    | "/api/user/profile"
                    | "/api/user/nickname"
                    | "/api/account/methods"
                    | "/api/account/link/start"
                    | "/api/account/link/poll"
                    | "/api/account/link/confirm"
                    | "/api/account/delete"
            ) {
                return self
                    .account_request(state, target.wid, s, &u, req, call)
                    .await;
            }
        } else if matches!(path, "/api/devices/claim" | "/api/ext/v1/pair") {
            if req
                .headers()
                .get_all("sec-fetch-site")
                .iter()
                .any(|v| v.as_bytes().eq_ignore_ascii_case(b"cross-site"))
            {
                return Err(CoreError::Forbidden.into());
            }
            let peer = req.extensions().get::<Peer>().copied().unwrap_or_default();
            self.budgets
                .login
                .take(limits::ip_key(peer.ip), "登录尝试过多，请稍后重试")
                .await?;
        }
        if let Some(connection) = req.extensions().get::<http::StreamContext>().cloned() {
            req.extensions_mut().insert(Lifetime {
                gateway: self.clone(),
                connection,
                destination: target,
                check: check.clone(),
            });
        }
        let state_profile =
            method == Method::GET && path == "/api/state" && matches!(check, Check::Session { .. });
        let response = self.network.route(target, &check, req, id).await?;
        if state_profile {
            return Ok(
                routing::state_profile::attach_account(self, target.wid, &check, response).await?,
            );
        }
        Ok(response)
    }
}
