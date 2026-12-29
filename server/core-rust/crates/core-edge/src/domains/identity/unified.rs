//! Select ownership before applying G's per-route body limits or rewriting
//! headers. Only an explicit directory miss is eligible for Node.
use super::*;
use crate::domains::public_assets;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderValue, Method},
    middleware::{self, Next},
};
use core_domain::access::WriteFence;
use core_domain::site::account::{RouteMode, unified_session_digest, unified_session_token};
use core_wire::internal::{RouteTarget, Target};
use routing::{Check, Lifetime};
use std::time::Duration;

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
    refresh: Option<Arc<Receipt>>,
}
enum Decision {
    Login,
    Workspace(Destination),
    Fallback(Miss),
    DenyResource(&'static str),
}

// During migration these requests belong to Node. Once the directory is
// authoritative, let the local handler render its normal response instead.
#[derive(Clone)]
enum Miss {
    Local,
    Session,
    Resource(&'static str),
    Invalid(CoreError),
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
    let app = http::routes(
        &[
            LOCAL,
            MUTATIONS,
            crate::domains::dictation::ROUTES,
            PROXY_ROUTES,
        ],
        &state,
    );
    let secure = |app| http::with_request_ids(security::layer(app, &state));
    let standalone = g.passthrough.is_none();
    let native = standalone
        || state
            .optional_service::<public_assets::Assets>()
            .is_some_and(|a| a.root.is_some());
    let select = middleware::from_fn_with_state((g, state.clone()), dispatch);
    if !native {
        return secure(app).layer(select);
    }

    // Match public endpoints before the account wildcard, and files only
    // after it. Neither a public 404 nor an asset read consults the directory.
    let public = http::routes(&[public_assets::ROUTES], &state)
        .method_not_allowed_fallback(http::missing)
        .route("/internal", any(http::missing))
        .route("/internal/", any(http::missing))
        .route("/internal/{*path}", any(http::missing));
    let files = http::routes(&[public_assets::STATIC_ROUTES], &state);
    let app = app
        .route("/api", any(http::missing))
        .route("/api/", any(http::missing));
    // Only a transparent relay needs the original, unmodified headers.
    let accounts = if standalone {
        secure(app.layer(select))
    } else {
        secure(app).layer(select)
    };
    secure(public).fallback_service(accounts.fallback_service(secure(files)))
}

async fn dispatch(
    State((g, state)): State<(Arc<Gateway>, http::AppState)>,
    mut req: Request,
    next: Next,
) -> Response {
    let relay = g
        .passthrough
        .as_ref()
        .map(|node| (node, node.prepare(&req, &state.shutdown)));
    let selected = tokio::time::timeout(Duration::from_secs(30), g.select_account(&mut req))
        .await
        .unwrap_or(Err(CoreError::Timeout));
    let mut response = match (selected, relay) {
        (Ok(Decision::Fallback(_)), Some((node, relay))) => {
            return node
                .forward(req, relay, &state)
                .await
                .unwrap_or_else(http::errors::api);
        }
        (Ok(Decision::Fallback(Miss::Session)) | Err(CoreError::Unauthorized), None) => {
            if is_status(&req) {
                req.extensions_mut().insert(Miss::Session);
                next.run(req).await
            } else {
                http::errors::api(CoreError::Unauthorized)
            }
        }
        (Ok(decision), relay) => {
            drop(relay);
            match decision {
                Decision::Workspace(dest) => {
                    req.extensions_mut().insert(dest);
                }
                Decision::Fallback(miss) => {
                    req.extensions_mut().insert(miss);
                }
                Decision::DenyResource(kind) => {
                    req.extensions_mut().insert(Miss::Resource(kind));
                }
                Decision::Login => {}
            }
            next.run(req).await
        }
        (Err(e), _) => http::errors::api(e),
    };
    if response.status() == 503 {
        response
            .headers_mut()
            .entry(header::RETRY_AFTER)
            .or_insert(HeaderValue::from_static("3"));
    }
    response
}

fn is_status(req: &Request) -> bool {
    req.method() == Method::GET && req.uri().path() == "/api/auth/status"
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
    // The shared receipt journal has unique credential digests. Bind the
    // account and predecessor into the sealed reply as well as the SQL row.
    fn account_reply(&self, r: &Receipt) -> Result<Login> {
        let (account, previous, version, login): (Uuid, String, u64, Login) =
            self.vault.open(&r.reply).map_err(|_| CoreError::Busy)?;
        if account != r.target
            || previous != r.previous
            || version != r.session.version
            || login.session_id != r.session.id
            || login.core_id != self.core_id
            || login.protocol != "native-v1"
            || login.expires_at != r.expires
            || unified_session_digest(&login.token)? != r.replacement
        {
            return Err(CoreError::Busy);
        }
        Ok(login)
    }

    pub(super) async fn refresh_account(
        &self,
        account: Uuid,
        active: &Active,
        upstream: &Upstream,
        origin: &str,
        call: &Call,
    ) -> Result<Response> {
        let previous = &active.digest;
        let _refresh = self
            .exchange_lock(&format!("refresh:{account}:{previous}"))
            .await
            .try_lock_owned()
            .map_err(|_| error(409, "登录已刷新，请使用新凭据"))?;
        let cached = self.read().await?.refresh_receipt(previous, false).await?;
        let receipt = if let Some(receipt) = cached {
            receipt
        } else {
            let login = Login {
                token: unified_session_token()?,
                session_id: active.session.id.clone(),
                expires_at: upstream.expires_at.min(now() + MONTH),
                core_id: self.core_id.clone(),
                protocol: "native-v1".into(),
                version: 1,
                needs_nickname: false,
            };
            let receipt = Receipt {
                previous: previous.clone(),
                replacement: unified_session_digest(&login.token)?,
                target: account,
                session: active.session.clone(),
                expires: login.expires_at,
                reply: self
                    .vault
                    .seal(&(account, previous, active.session.version, &login))?,
            };
            // Only an over-limit imported roster needs W's online snapshot.
            let online = if self.read().await?.account_clients(account).await?.len() > 10 {
                self.account_devices(account)?
                    .login(None, call)
                    .await?
                    .online
            } else {
                Default::default()
            };
            let mut tx = self.write(call).await?;
            self.bindings.protection.check(previous)?;
            tx.stage_account_refresh(&receipt, &online, upstream, &self.vault)
                .await?;
            self.commit_replacement(tx, &receipt.replacement, Some(previous))
                .await?;
            // Re-read the winner even after a lost commit acknowledgement.
            self.read()
                .await?
                .refresh_receipt(previous, false)
                .await?
                .ok_or(CoreError::Busy)?
        };
        if receipt.target != account
            || receipt.session != active.session
            || receipt.expires > upstream.expires_at
        {
            return Err(CoreError::Busy);
        }
        self.bindings.protection.check(previous)?;
        self.bindings.protection.check(&receipt.replacement)?;
        self.logged_in(self.account_reply(&receipt)?, origin)
    }

    async fn activate_account(&self, receipt: &Receipt, call: &Call) -> Result<()> {
        self.account_reply(receipt)?;
        let mut tx = self.write(call).await?;
        if tx.promote_account_refresh(receipt).await? {
            self.bindings.protection.check(&receipt.previous)?;
            self.bindings.protection.check(&receipt.replacement)?;
            self.bindings
                .protection
                .check(&receipt.target.to_string())?;
            self.commit_login(tx, &receipt.replacement).await?;
            let key = format!("{}:{}", receipt.target, receipt.previous);
            if self.cached(&key, receipt.session.version).await {
                self.remember(
                    &format!("{}:{}", receipt.target, receipt.replacement),
                    receipt.session.version + 1,
                )
                .await;
            }
        }
        Ok(())
    }

    // Compete with maintenance for the same durable delivery. Never wait
    // for a provider logout before waking W, or hold a SQL lock over HTTP.
    pub(super) async fn wake_revocations(&self, fence: &WriteFence, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let call = Call {
            deadline: tokio::time::Instant::now() + Duration::from_secs(1),
            cancel: self.store.revoked().child_token(),
        };
        for id in ids {
            if call.check().is_err() {
                break;
            }
            // Once committed, W downtime cannot undo a local logout.
            let _ = self
                .dispatch_account_change(fence, Some(&id), &[], &call)
                .await;
        }
    }

    pub(super) async fn dispatch_account_change(
        &self,
        fence: &WriteFence,
        only: Option<&str>,
        tried: &[String],
        call: &Call,
    ) -> Result<Option<String>> {
        if call.cancel.is_cancelled() {
            return Ok(None);
        }
        let attempt = Uuid::new_v4();
        let mut tx = self.store.write(&self.ctx, fence).await?;
        let Some(change) = tx.claim_account_change(attempt, only, tried).await? else {
            return Ok(None);
        };
        call.check()?;
        tx.commit().await?;
        let outcome = match tokio::time::timeout_at(
            call.deadline,
            self.deliver_change(&change, call),
        )
        .await
        {
            Ok(Ok(())) => DispatchOutcome::Delivered,
            Ok(Err(error)) => DispatchOutcome::Retry(Rejection::from_error(&error)),
            Err(_) => DispatchOutcome::Retry(None),
        };
        self.store
            .register_result(
                &self.ctx,
                fence,
                &DispatchReceipt {
                    id: &change.id,
                    attempt,
                    outcome,
                },
            )
            .await?;
        Ok(Some(change.id))
    }

    // Only the authenticated speech route needs a local context for the
    // destination W. Database operations continue to use G's job context.
    pub(super) async fn authorize_dictation(
        &self,
        parts: &axum::http::request::Parts,
        call: &Call,
    ) -> Result<WorkspaceContext> {
        let Some(Destination {
            target,
            check: Check::Session { session, digest },
            refresh,
        }) = parts.extensions.get::<Destination>()
        else {
            return Err(CoreError::Unauthorized);
        };
        if let Some(receipt) = refresh {
            self.activate_account(receipt, call).await?;
        }
        let active = self.live_session(Some(target.wid), session).await?;
        if active.digest != *digest
            || unified_session_digest(auth::credential(&parts.headers)?)? != *digest
        {
            return Err(CoreError::Unauthorized);
        }
        self.verify_scoped(Some(target.wid), active, false, call)
            .await?;
        auth::local(
            target.wid,
            self.network.epoch,
            parts
                .extensions
                .get::<RequestId>()
                .ok_or(CoreError::Internal)?
                .0,
            core_domain::access::Principal::User("local-owner".into()),
            Some(session.clone()),
            Default::default(),
            call,
        )
        .await
    }

    pub(crate) fn is_unified(&self) -> bool {
        self.network.unified
    }
    pub fn with_passthrough(self, backend: PassthroughBackend) -> Result<Self> {
        self.with_unified(Some(backend))
    }
    pub(crate) fn with_unified(mut self, backend: Option<PassthroughBackend>) -> Result<Self> {
        if self.store.is_forward_migrated()
            || self.store.signup_email_sha256().is_some()
            || !self.network.legacy.is_empty()
        {
            return Err(CoreError::Forbidden);
        }
        self.network.unified = true;
        self.passthrough = backend;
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
                        return Ok(Decision::Fallback(Miss::Local));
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
                        return Ok(Decision::Fallback(Miss::Local));
                    }
                    if matches.len() == 1 {
                        admit(matches[0].state)?
                    }
                }
            }
            return Ok(Decision::Login);
        }
        if self.passthrough.is_some()
            && (!path.starts_with("/api/")
                && !path.starts_with("/hooks/github/")
                && !path.starts_with("/feishu/s/")
                && path != "/dcp/v1/connect"
                || matches!(
                    path,
                    "/api/client/update" | "/api/client/downloads" | "/api/client/linux/install.sh"
                )
                || path.starts_with("/api/client/installer/"))
        {
            return Ok(Decision::Fallback(Miss::Local));
        }
        let resource = if post && matches!(path, "/api/devices/claim" | "/api/ext/v1/pair") {
            let data = inspect(req).await?;
            if self.passthrough.is_none() && !data.is_object() {
                return Ok(Decision::Fallback(Miss::Invalid(CoreError::MalformedBody)));
            }
            Some((
                if path == "/api/devices/claim" {
                    "device_pair"
                } else {
                    "ext_pair"
                },
                data["code"].as_str().unwrap_or_default().to_owned(),
            ))
        } else if let Some(token) = path.strip_prefix("/feishu/s/") {
            if self.passthrough.is_none() && !matches!(*req.method(), Method::GET | Method::HEAD) {
                return Ok(Decision::Fallback(Miss::Resource("feishu_scan")));
            }
            Some(("feishu_scan", token.to_owned()))
        } else {
            match routing::classify_for_mode(req, &RouteMode::Plain) {
                Ok(found) => found,
                Err(e) => return Ok(Decision::Fallback(Miss::Invalid(e))),
            }
        };
        if let Some((kind, value)) = resource {
            let Ok(digest) = self.resource_digest(kind, &value) else {
                return Ok(Decision::Fallback(Miss::Resource(kind)));
            };
            // Use one repeatable-read snapshot so concurrent deletion/revocation
            // cannot create a window that leaks a revoked credential to Node.
            let mut read = self.read().await?;
            let Some(found) = read.lookup_account_resource(kind, &digest).await? else {
                if read.is_account_resource_revoked(kind, &digest).await? {
                    return Ok(Decision::DenyResource(kind));
                }
                return Ok(Decision::Fallback(Miss::Resource(kind)));
            };
            admit(found.state)?;
            self.bindings
                .protection
                .check(&found.account_wid.to_string())?;
            return Ok(Decision::Workspace(Destination {
                target: found.resource.destination,
                refresh: None,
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
            return Ok(Decision::Fallback(Miss::Session));
        };
        let Ok(digest) = unified_session_digest(token) else {
            return Ok(Decision::Fallback(Miss::Session));
        };
        self.bindings.protection.check(&digest)?;
        // One repeatable-read snapshot: a concurrent activation cannot leave
        // a gap between the session and receipt lookups that leaks to Node.
        let mut read = self.read().await?;
        let (wid, session, refresh) =
            if let Some(found) = read.lookup_account_session_by_digest(&digest).await? {
                admit(found.state)?;
                (found.account_wid, found.active.session, None)
            } else if read.revoked_digest(&digest).await? {
                return Err(CoreError::Unauthorized);
            } else if let Some(receipt) = read.refresh_receipt(&digest, true).await? {
                let mut next = receipt.session.clone();
                next.version = next.version.checked_add(1).ok_or(CoreError::Invalid)?;
                (receipt.target, next, Some(Arc::new(receipt)))
            } else {
                return Ok(Decision::Fallback(Miss::Session));
            };
        self.bindings.protection.check(&wid.to_string())?;
        let target = RouteTarget {
            wid,
            target: Target::Workspace,
        };
        Ok(Decision::Workspace(Destination {
            target,
            check: Check::Session { session, digest },
            refresh,
        }))
    }

    pub(super) async fn route_account(
        self: &Arc<Self>,
        state: http::AppState,
        mut req: Request,
        id: Uuid,
        call: &Call,
    ) -> ResultResponse {
        if req.method() == Method::POST
            && matches!(req.uri().path(), "/api/devices/claim" | "/api/ext/v1/pair")
        {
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
        if let Some(miss) = req.extensions_mut().remove::<Miss>() {
            return match miss {
                Miss::Session if is_status(&req) => Ok(self.status(false, None, false).await?),
                Miss::Session => Err(CoreError::Unauthorized.into()),
                Miss::Resource(kind) => routing::unknown(kind, req.method()),
                Miss::Invalid(e) => Err(e.into()),
                Miss::Local => Err(CoreError::NotFound.into()),
            };
        }
        let Destination {
            target,
            check,
            refresh,
        } = req.extensions_mut().remove().ok_or(CoreError::Forbidden)?;
        if let Some(receipt) = refresh {
            self.activate_account(&receipt, call).await?;
        }
        let path = req.uri().path().to_owned();
        let path = path.as_str();
        let method = req.method().clone();
        if let Check::Session { session, digest } = &check {
            let account = Some(target.wid);
            let is_account = path.starts_with("/api/account/");
            let is_delete = path == "/api/account/delete";
            let is_status = is_status(&req);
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
