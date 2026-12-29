use super::*;
use axum::{
    http::Uri,
    response::{Html, IntoResponse},
};
use core_domain::access::Session;
use core_wire::domains::identity::Choice;
use provider::{APPLE, CHOICE, EXCHANGE, PASSWORD, SMS, SMS_LOGIN, Verified, word};
use url::Url;

// A successful one-time code exchange may outlive a contended local write.
// Keep only an encrypted, challenge-bound result until a callback or poll
// stores it. The provider call is never part of the retry.
#[derive(Clone)]
pub(super) struct Exchanged {
    pub(super) expires: i64,
    binding: String,
    version: i64,
    route: &'static str,
    saved: Option<(String, String)>,
}
pub(super) const MAX_EXCHANGES: usize = 1000;

pub(super) struct SignupAdmin {
    backend: Backend,
    runtime_login: String,
}

impl SignupAdmin {
    async fn activate(&self, wid: Uuid, epoch: u64, call: &Call) -> Result<()> {
        use axum::body::{Body, to_bytes};
        use core_wire::{
            domains::identity::{ENVELOPE, SIGNATURE},
            internal::{RouteTarget, Target},
        };
        call.check()?;
        let path = format!("/internal/admin/workspaces/{wid}/provision");
        let env = envelope(
            RouteTarget {
                target: Target::Workspace,
                wid,
            },
            epoch,
            Uuid::new_v4(),
            None,
            format!("POST {path}"),
            &path,
        )?;
        let (raw, sig) = self.backend.key.sign(&env)?.encode();
        let request = axum::http::Request::post(path)
            .header(header::HOST, "localhost")
            .header(ENVELOPE, raw)
            .header(SIGNATURE, sig)
            .body(Body::empty())
            .map_err(|_| CoreError::Internal)?;
        let send = async {
            let response = self.backend.send(request).await?;
            if response.status() != 200 {
                return Err(CoreError::Busy);
            }
            let bytes = to_bytes(response.into_body(), 1024)
                .await
                .map_err(|_| CoreError::Busy)?;
            let ack: Value = serde_json::from_slice(&bytes).map_err(|_| CoreError::Busy)?;
            if ack != json!({"wid":wid,"epoch":epoch,"ready":true}) {
                return Err(CoreError::Busy);
            }
            Ok(())
        };
        tokio::select! {
            () = call.cancel.cancelled() => Err(CoreError::Busy),
            result = tokio::time::timeout_at(call.deadline,send) => result.map_err(|_| CoreError::Busy)?,
        }
    }
}
fn transient(e: &CoreError) -> bool {
    matches!(
        e,
        CoreError::Busy
            | CoreError::StaleFence
            | CoreError::Timeout
            | CoreError::UnknownEffect
            | CoreError::Internal
    )
}
// A retryable issuance must keep both the challenge and the upstream session.
fn retry_issuance(e: &CoreError) -> bool {
    transient(e)
        || matches!(
            e,
            CoreError::Identity {
                status: 429 | 500..=599,
                ..
            }
        )
}
enum Source {
    New(Option<String>),
    Previous(String),
}

fn instance_hash(data: &Value) -> Option<String> {
    data["clientInstanceId"]
        .as_str()
        .filter(|s| {
            s.len() == 36
                && Uuid::parse_str(s).is_ok_and(|id| {
                    id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122
                })
        })
        .map(|s| hash(&s.to_lowercase()))
}

enum Authorization<'a> {
    Challenge(&'a PendingLogin, &'a mut bool),
    Registration(&'a str, &'a mut bool),
}
struct Issuance<'a> {
    auth: Authorization<'a>,
    version: i64,
    name: &'a str,
    instance: Option<&'a str>,
    new_account: Option<&'a str>,
    verified_email: Option<&'a str>,
}
impl Authorization<'_> {
    async fn consume(&self, tx: &mut PgWrite, index: &Key) -> Result<()> {
        match self {
            Self::Registration(id, _) => tx.finish_identity_effect(id, "done").await,
            Self::Challenge(p, _) => {
                tx.consume_login(&p.id).await?;
                if p.kind == "password" && email(&p.secret.account) {
                    // A successful explicit sign-in closes the previous
                    // attempt for this email without asserting its outcome.
                    let mail = normalize_email_ascii(&p.secret.account);
                    for kind in [provider::REGISTER, "register_login"] {
                        tx.supersede_interactive(&p.id, kind, &index.routing_digest(kind, &mail))
                            .await?;
                    }
                }
                Ok(())
            }
        }
    }
}

fn pin(data: &Value) -> Result<&str> {
    data["code"]
        .as_str()
        .map(str::trim)
        .filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(error(400, "请输入 6 位验证码"))
}
fn password(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 4096)
        .ok_or(error(400, "请输入有效密码"))
}
fn apple(data: &Value, p: &PendingLogin) -> Result<Value> {
    let field = |name: &str, max| {
        data[name]
            .as_str()
            .filter(|s| !s.contains(['\r', '\n', '\0']) && s.encode_utf16().count() <= max)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let identity = field("identityToken", 8192)
        .filter(|t| t.split('.').count() == 3 && t.split('.').all(|s| word(s, 1, 8192)))
        .ok_or(error(400, "Apple 登录结果无效，请重试"))?;
    let mut out = json!({"identityToken":identity,"nonce":p.secret.apple_nonce.as_ref().ok_or_else(invalid_challenge)?});
    for (key, max) in [
        ("authorizationCode", 1024),
        ("givenName", 80),
        ("familyName", 80),
    ] {
        if let Some(s) = field(key, max) {
            out[key] = json!(s)
        }
    }
    Ok(out)
}
fn valid_callback_state_for_mode(s: &str, mode: &core_domain::site::account::RouteMode) -> bool {
    let Some(raw) = core_domain::site::account::strip_routed_for_mode(s, mode) else {
        return false;
    };
    word(raw, 43, 43)
}
fn valid_callback_state(s: &str) -> bool {
    let Ok(mode) = core_domain::site::account::route_mode() else {
        return false;
    };
    valid_callback_state_for_mode(s, &mode)
}
fn unique_query(uri: &Uri, key: &str) -> Option<String> {
    let mut values = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned());
    values.next().filter(|_| values.next().is_none())
}
fn selection(data: &Value, p: &PendingLogin, unified: bool) -> Result<Value> {
    if !unified && cfg!(feature = "account-canary") {
        return Err(CoreError::Forbidden);
    }
    let choice = p
        .secret
        .choice
        .as_ref()
        .filter(|c| c.expires_at > now())
        .ok_or(error(410, "验证已失效，请重新登录"))?;
    match data["choice"].as_str() {
        Some("register") => Ok(json!({"ticket":choice.ticket,"choice":"register"})),
        Some("link")
            if text(&data["email"], 254).is_ok() && password(&data["password"]).is_ok() =>
        {
            Ok(
                json!({"ticket":choice.ticket,"choice":"link","email":text(&data["email"],254)?,"password":data["password"]}),
            )
        }
        _ => Err(error(400, "请选择注册或输入原邮箱和密码")),
    }
}
impl Gateway {
    #[cfg(any(test, feature = "site"))]
    pub(crate) fn with_signup_admin(mut self, config: Option<(Backend, String)>) -> Self {
        self.signup_admin = config.map(|(backend, runtime_login)| SignupAdmin {
            backend,
            runtime_login,
        });
        self
    }

    async fn unified_signup_route(
        &self,
        cfg: &Provider,
        request: &Issuance<'_>,
        u: &Upstream,
        call: &Call,
    ) -> Result<AccountRoute> {
        // A choice must have passed exchange, status and response-digest
        // verification. Never infer registration from a login method, a
        // user-supplied flag, or an unknown email or subject.
        let registering = match &request.auth {
            Authorization::Registration(..) => true,
            Authorization::Challenge(p, _) => {
                p.kind == "account_choice"
                    && p.secret.purpose == "login"
                    && request.new_account.is_some()
            }
        };
        let found = self
            .read()
            .await?
            .account_route_by_subject(&cfg.base, &u.subject)
            .await?;
        let route = match (found, &self.signup_admin) {
            (Some(route), _) => route,
            (None, Some(admin)) if registering => {
                let mail = request
                    .verified_email
                    .or(u.email.as_deref())
                    .filter(|s| email(s))
                    .map(|s| hash(&normalize_email_ascii(s)));
                let mut tx = self.write(call).await?;
                let route = tx
                    .provision_unified_signup(UnifiedSignup {
                        provider: cfg,
                        subject: &u.subject,
                        email_sha256: mail.as_deref(),
                        display_name: &u.display_name,
                        runtime_login: &admin.runtime_login,
                        workspace_epoch: self.network.epoch,
                    })
                    .await?;
                tx.commit().await?;
                route
            }
            _ => return Err(error(409, "该账号暂未迁入新网关，请暂时使用邮箱密码登录")),
        };
        unified::admit(route.state)?;
        self.bindings
            .protection
            .check(&route.account_wid.to_string())?;
        // A retry may be a password login after the provider already
        // registered the account. Only the durable pending flag permits it.
        if route.signup_pending {
            self.signup_admin
                .as_ref()
                .ok_or(CoreError::Busy)?
                .activate(route.account_wid, self.network.epoch, call)
                .await
                .map_err(|_| CoreError::Busy)?;
        }
        Ok(route)
    }

    async fn open(
        &self,
        kind: &str,
        secret: Challenge,
        source: Source,
        lifetime: i64,
        ip: Option<IpAddr>,
        call: &Call,
    ) -> Result<Value> {
        let binding = if self.network.unified {
            token()?
        } else {
            core_domain::site::account::routed(token()?)
        };
        let p = PendingLogin {
            configuration_valid: true,
            id: Uuid::new_v4().to_string(),
            step: Uuid::new_v4().to_string(),
            kind: kind.into(),
            binding: hash(&binding),
            state: match &source {
                Source::New(state) => state.clone(),
                Source::Previous(_) => None,
            },
            expires: now() + lifetime,
            secret,
            attempts: 0,
            version: 1,
        };
        let mut tx = self.write(call).await?;
        if let Source::Previous(id) = source {
            if !self.network.unified {
                tx.lock_owner().await?;
            }
            tx.consume_login(&id).await?;
        }
        tx.open_login(&p, &self.vault, &hash(&limits::ip_key(ip)))
            .await?;
        tx.commit().await?;
        Ok(
            json!({"transactionId":p.id,"bindingToken":binding,"stepId":p.step,"challenge":kind,"expiresAt":p.expires}),
        )
    }
    async fn start(
        &self,
        data: Value,
        config: Provider,
        client: ClientRequest<'_>,
        call: &Call,
    ) -> Result<Response> {
        let ip = client.ip;
        let method = data["method"]
            .as_str()
            .filter(|s| matches!(*s, "apple" | "browser" | "sms"))
            .unwrap_or("password");
        let (config, signup_state) = if self.signup_email_sha256().is_some() {
            self.configuration_and_signup_state().await?
        } else {
            (config, None)
        };
        if let Some(state) = signup_state {
            if state == SignupState::Reserved {
                return Err(CoreError::Forbidden);
            }
            if method != "password" {
                return Err(error(503, "该登录方式暂未开放"));
            }
        }
        let (purpose, operator) = match signup_state {
            Some(SignupState::Registered) => ("signup_bind", None),
            Some(SignupState::Bound) => ("login", None),
            Some(SignupState::Reserved) => return Err(CoreError::Forbidden),
            None => (
                if config.connected { "login" } else { "link" },
                (!config.connected).then(|| "desktop-owner".into()),
            ),
        };
        let mut secret = Challenge {
            response_digest: None,
            legacy_grant: false,
            name: if data["name"].is_null() {
                "这台设备"
            } else {
                text(&data["name"], 80)?
            }
            .into(),
            instance_hash: instance_hash(&data),
            account: String::new(),
            nonce: token()?,
            version: config.version,
            purpose: purpose.into(),
            operator,
            method: Some(method.into()),
            provider: None,
            verifier: None,
            redirect_uri: None,
            app_return: false,
            upstream: None,
            apple_nonce: None,
            choice: None,
        };
        let out = match method {
            "browser" => {
                if !self.provider.attested() {
                    return Err(error(503, "该登录方式暂未开放"));
                }
                let name = data["provider"]
                    .as_str()
                    .filter(|s| matches!(*s, "google" | "apple"))
                    .ok_or(error(400, "请选择登录方式"))?;
                if self.provider.offers().await[name] != true {
                    return Err(error(503, "该登录方式暂未开放"));
                }
                let state = if self.network.unified {
                    token()?
                } else {
                    core_domain::site::account::routed(token()?)
                };
                let verifier = token()?;
                let redirect = format!("{}/api/auth/callback", client.origin);
                secret.account = name.into();
                secret.provider = Some(name.into());
                secret.verifier = Some(verifier.clone());
                secret.redirect_uri = Some(redirect.clone());
                secret.app_return = data["appReturn"] == true;
                let mut url = Url::parse(&format!("{}/nexbot/authorize", config.base))
                    .map_err(|_| CoreError::Internal)?;
                url.query_pairs_mut()
                    .append_pair("provider", name)
                    .append_pair("state", &state)
                    .append_pair("code_challenge", &challenge(&verifier))
                    .append_pair("code_challenge_method", "S256")
                    .append_pair("redirect_uri", &redirect);
                let info = self
                    .open(
                        "browser",
                        secret,
                        Source::New(Some(hash(&state))),
                        600_000,
                        ip,
                        call,
                    )
                    .await?;
                json!({"transactionId":info["transactionId"],"bindingToken":info["bindingToken"],"expiresAt":info["expiresAt"],"authorizeUrl":url.as_str(),"pollIntervalSeconds":2})
            }
            "apple" => {
                if self.provider.offers().await["appleNative"] != true {
                    return Err(error(503, "Apple 登录暂未开放"));
                }
                let nonce = token()?;
                secret.account = "apple".into();
                secret.apple_nonce = Some(nonce.clone());
                let mut info = self
                    .open(
                        "apple_id_token",
                        secret,
                        Source::New(None),
                        600_000,
                        ip,
                        call,
                    )
                    .await?;
                info["nonce"] = json!(nonce);
                info
            }
            "sms" => {
                let phone = data["account"].as_str().unwrap_or_default().trim();
                if !regex::Regex::new(r"^\+?[0-9][0-9 ()-]{5,30}$").is_ok_and(|r| r.is_match(phone))
                {
                    return Err(error(400, "请输入有效的手机号"));
                }
                secret.account = phone.into();
                // Reserve a slot before spending SMS quota. No SQL
                // transaction spans the provider request.
                let mut info = self
                    .open("sms_otp", secret, Source::New(None), 600_000, ip, call)
                    .await?;
                let id = info["transactionId"].as_str().ok_or(CoreError::Internal)?;
                let sent = match self
                    .external(
                        SMS,
                        id,
                        call,
                        None,
                        self.provider.action(SMS, &json!({"phone":phone}), None, ip),
                    )
                    .await
                {
                    Ok(v) => v,
                    Err(e) => {
                        self.close(id, call).await?;
                        return Err(e);
                    }
                };
                info["resendAfterSeconds"] = sent["resendAfterSeconds"].clone();
                info
            }
            _ => {
                let account = if self.network.unified && data["account"].is_null() {
                    text(&data["email"], 254)?
                } else {
                    text(&data["account"], 254)?
                };
                if let Some(expected_email) = self.signup_email_sha256() {
                    if !email_matches_sha256(account, expected_email) {
                        return Err(CoreError::Forbidden);
                    }
                    secret.account = normalize_email_ascii(account);
                } else {
                    secret.account = account.into();
                }
                self.open("password", secret, Source::New(None), 300_000, ip, call)
                    .await?
            }
        };
        Ok(reply(200, out))
    }
    async fn offer_choice(
        &self,
        mut p: PendingLogin,
        c: Choice,
        ip: Option<IpAddr>,
        call: &Call,
    ) -> Result<Response> {
        if !self.network.unified && cfg!(feature = "account-canary") {
            return Err(CoreError::Forbidden);
        }
        let expected = if p.secret.method.as_deref() == Some("sms") {
            "phone"
        } else {
            p.secret.provider.as_deref().unwrap_or("apple")
        };
        let duration = c.expires_at.saturating_sub(now()).min(600_000);
        if c.provider != expected || duration < 1000 || p.expires <= now() {
            return Err(error(410, "验证已失效，请重新登录"));
        }
        p.secret.account = c.provider.clone();
        p.secret.choice = Some(c.clone());
        p.secret.nonce = token()?;
        p.secret.verifier = None;
        p.secret.upstream = None;
        p.secret.response_digest = None;
        let source = Source::Previous(p.id);
        let mut info = self
            .open("account_choice", p.secret, source, duration, ip, call)
            .await?;
        info["status"] = json!("choose_account");
        info["provider"] = json!(c.provider);
        Ok(reply(200, info))
    }
    /// Under `account-canary`, reject non-canary subjects and unlinked
    /// `choose_account` tickets right after provider exchange so no foreign
    /// upstream session or ticket is persisted into `control.identity_secrets`.
    async fn enforce_canary_exchange(
        &self,
        route: &'static str,
        effect: &str,
        fence: &core_domain::access::WriteFence,
        p: &PendingLogin,
        verified: &Verified,
        call: &Call,
    ) -> Result<()> {
        if self.network.unified || !cfg!(feature = "account-canary") {
            return Ok(());
        }
        let failure = if let Some(expected_email) = self.signup_email_sha256() {
            match verified {
                Verified::Choice(_) => Some(CoreError::Forbidden),
                Verified::Session(u) => {
                    if route != PASSWORD || p.kind != "password" || p.secret.purpose == "link" {
                        Some(CoreError::Forbidden)
                    } else {
                        async {
                            let (cfg, state) = match self.configuration_and_signup_state().await {
                                Ok((cfg, Some(state))) => (cfg, state),
                                Ok((_, None)) => return Some(CoreError::Forbidden),
                                Err(e) => return Some(e),
                            };
                            match state {
                                SignupState::Reserved => Some(CoreError::Forbidden),
                                SignupState::Registered => {
                                    if p.secret.purpose != "signup_bind" {
                                        return Some(CoreError::Forbidden);
                                    }
                                    // Verify with the user center before persisting any
                                    // upstream session into `control.identity_secrets`.
                                    let checked = match self.provider.status(u).await {
                                        Ok(user) if user.subject == u.subject => user,
                                        Ok(_) => {
                                            return Some(error(
                                                409,
                                                "用户中心身份不一致，请重新登录",
                                            ));
                                        }
                                        Err(e) => return Some(e),
                                    };
                                    let Some(verified_email) = checked.email.as_deref() else {
                                        return Some(CoreError::Forbidden);
                                    };
                                    if !email_matches_sha256(verified_email, expected_email) {
                                        return Some(CoreError::Forbidden);
                                    }
                                    // A registered slot has no owner yet. Only bind_signup
                                    // can establish one, under the session issuance lock.
                                    call.check().err()
                                }
                                SignupState::Bound => {
                                    if !matches!(p.secret.purpose.as_str(), "login" | "signup_bind")
                                    {
                                        return Some(CoreError::Forbidden);
                                    }
                                    match self.read().await {
                                        Ok(mut read) => match read
                                            .session_owner(
                                                &cfg.base,
                                                &u.subject,
                                                self.network.primary,
                                            )
                                            .await
                                        {
                                            Ok(owner) if owner == self.network.primary => {
                                                call.check().err()
                                            }
                                            Ok(_)
                                            | Err(CoreError::NotFound)
                                            | Err(CoreError::Forbidden) => {
                                                Some(CoreError::Forbidden)
                                            }
                                            Err(e) => Some(e),
                                        },
                                        Err(e) => Some(e),
                                    }
                                }
                            }
                        }
                        .await
                    }
                }
            }
        } else {
            match verified {
                Verified::Choice(_) => Some(CoreError::Forbidden),
                Verified::Session(u) => {
                    if p.secret.purpose == "link" {
                        Some(CoreError::Forbidden)
                    } else {
                        match self.read().await {
                            Ok(mut read) => match read
                                .session_owner(
                                    &self.provider.base,
                                    &u.subject,
                                    self.network.primary,
                                )
                                .await
                            {
                                Ok(owner) if owner == self.network.primary => None,
                                Ok(_) | Err(CoreError::NotFound) | Err(CoreError::Forbidden) => {
                                    Some(CoreError::Forbidden)
                                }
                                Err(
                                    e @ CoreError::Identity {
                                        status: 409 | 410, ..
                                    },
                                ) => Some(e),
                                // Transient DB failure: do not drop or revoke a one-time
                                // exchange that may belong to the canary owner; `issue()`
                                // still enforces `session_owner == primary` before minting.
                                Err(_) => None,
                            },
                            Err(_) => None,
                        }
                    }
                }
            }
        };
        let Some(failure) = failure else {
            return Ok(());
        };
        self.exchanged.lock().await.remove(&p.id);
        if let Verified::Session(u) = verified {
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(5), self.provider.revoke(u))
                    .await;
        }
        let _ = self
            .store
            .register_result(
                &self.ctx,
                fence,
                &InteractiveReceipt {
                    id: effect,
                    kind: route,
                    state: "done",
                    ticket: None,
                },
            )
            .await;
        let cleanup = Call {
            cancel: tokio_util::sync::CancellationToken::new(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(5),
        };
        if self.signup_email_sha256().is_some() && transient(&failure) {
            let _ = self.close(&p.id, &cleanup).await;
            return Err(failure);
        }
        Err(self.terminal(&p.id, failure, &cleanup).await?)
    }
    async fn exchange_login(
        &self,
        route: &'static str,
        p: &mut PendingLogin,
        payload: &Value,
        ip: Option<IpAddr>,
        call: &Call,
    ) -> Result<()> {
        let max = match route {
            SMS_LOGIN => 5,
            CHOICE => i64::MAX,
            _ => 1,
        };
        // Reserve capacity before spending a one-time credential. Never
        // evict a live result just because another client started a login.
        let version = p.version + 1;
        {
            let mut cache = self.exchanged.lock().await;
            let at = now();
            cache.retain(|_, item| item.expires > at);
            if cache.len() >= MAX_EXCHANGES && !cache.contains_key(&p.id) {
                return Err(CoreError::Busy);
            }
            cache.insert(
                p.id.clone(),
                Exchanged {
                    expires: p.expires,
                    binding: p.binding.clone(),
                    version,
                    route,
                    saved: None,
                },
            );
        }
        let result = self
            .send_interactive(
                route,
                &p.id,
                call,
                Some(Reservation::Challenge(p, max)),
                self.provider.exchange(route, payload, ip),
            )
            .await;
        let (effect, verified, fence) = match result {
            Ok(result) => result,
            Err(e) => {
                self.exchanged.lock().await.remove(&p.id);
                if route == EXCHANGE {
                    return Err(self.terminal(&p.id, e, call).await?);
                }
                let refused = matches!(
                    &e,
                    CoreError::Identity {
                        status: 400..=499,
                        ..
                    }
                );
                if refused
                    && (!matches!(route, SMS_LOGIN | CHOICE)
                        || matches!(
                            &e,
                            CoreError::Identity {
                                status: 409 | 410,
                                ..
                            }
                        )
                        || p.attempts >= max - 1)
                {
                    self.close(&p.id, call).await?;
                }
                return Err(e);
            }
        };
        self.enforce_canary_exchange(route, &effect, &fence, p, &verified, call)
            .await?;
        p.version = version;
        p.attempts += 1;
        let signup = self.signup_email_sha256().is_some();
        match verified {
            Verified::Choice(c) => p.secret.choice = Some(c),
            Verified::Session(mut u) => {
                if !signup && u.email.is_none() {
                    u.email = payload["email"]
                        .as_str()
                        .filter(|mail| email(mail))
                        .map(str::to_owned);
                }
                p.secret.upstream = Some(u);
            }
        }
        if route != EXCHANGE {
            p.secret.response_digest = Some(
                self.bindings
                    .index_key
                    .routing_digest(&p.id, &payload.to_string()),
            );
        }
        let secret = self.vault.seal(&p.secret)?;
        {
            let mut cache = self.exchanged.lock().await;
            let slot = cache.get_mut(&p.id).ok_or(CoreError::Busy)?;
            slot.saved = Some((effect, secret));
        }
        let saved = self.save_exchange(p, route, call).await;
        if let Err(err) = saved {
            if signup && let Some(u) = p.secret.upstream.take() {
                self.exchanged.lock().await.remove(&p.id);
                let persisted = match self.read().await {
                    Ok(mut read) => matches!(
                        read.pending_login(Some(&p.id), None, &self.vault, None).await,
                        Ok(current) if current.secret.upstream.is_some()
                    ),
                    Err(_) => !call.cancel.is_cancelled(),
                };
                if !persisted {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        self.provider.revoke(&u),
                    )
                    .await;
                    let cleanup = Call {
                        cancel: tokio_util::sync::CancellationToken::new(),
                        deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(5),
                    };
                    let _ = self.close(&p.id, &cleanup).await;
                }
            }
            return Err(err);
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    async fn finish(
        &self,
        p: PendingLogin,
        u: Upstream,
        verified_email: Option<&str>,
        origin: &str,
        bootstrap: Option<&str>,
        new_account: bool,
        call: &Call,
    ) -> Result<Response> {
        let mut grant_reserved = p.secret.legacy_grant;
        let request = Issuance {
            auth: Authorization::Challenge(&p, &mut grant_reserved),
            version: p.secret.version,
            name: &p.secret.name,
            instance: p.secret.instance_hash.as_deref(),
            new_account: new_account.then_some(u.display_name.as_str()),
            verified_email,
        };
        let result = self
            .issue(request, &u, bootstrap, call)
            .await
            .and_then(|login| {
                if self.network.unified && login.needs_nickname {
                    // Login skips this registration-only field on the wire.
                    let mut body = json!(&login);
                    body["needsNickname"] = json!(true);
                    let mut response = self.logged_in(login, origin)?;
                    *response.body_mut() = reply(200, body).into_body();
                    response.headers_mut().remove(header::CONTENT_LENGTH);
                    Ok(response)
                } else {
                    self.logged_in(login, origin)
                }
            });
        if !grant_reserved && result.as_ref().is_err_and(|e| !retry_issuance(e)) {
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(5), self.provider.revoke(&u))
                    .await;
        }
        result
    }

    pub(super) async fn auto_login(
        &self,
        data: &Value,
        mail: &str,
        password: &str,
        version: i64,
        client: ClientRequest<'_>,
        call: &Call,
    ) -> Result<Login> {
        let payload = json!({"email":mail,"password":password});
        let reference = self
            .bindings
            .index_key
            .routing_digest("register_login", mail);
        let (id, (mut upstream, verified_email, invalid), fence) = self
            .send_interactive("register_login", &reference, call, None, async {
                let mut acquired = None;
                let mut verified_email = None;
                match self
                    .provider
                    .login_captured(
                        PASSWORD,
                        &payload,
                        client.ip,
                        &mut acquired,
                        &mut verified_email,
                    )
                    .await
                {
                    Ok(Verified::Session(u)) => Ok((u, verified_email, None)),
                    Ok(Verified::Choice(_)) => Err(CoreError::Invalid),
                    Err(e) => match acquired {
                        Some(u) => Ok((u, None, Some(e))),
                        None => Err(e),
                    },
                }
            })
            .await?;
        let signup = self.signup_email_sha256();
        if signup.is_some() {
            upstream.email = verified_email.clone();
        } else {
            upstream.email.get_or_insert_with(|| mail.to_owned());
        }
        let mut accept_started = false;
        let result = async {
            if let Some(e) = invalid {
                return Err(e);
            }
            if self.network.unified
                && self.signup_admin.is_some()
                && upstream
                    .email
                    .as_deref()
                    .is_some_and(|s| normalize_email_ascii(s) != normalize_email_ascii(mail))
            {
                return Err(CoreError::Forbidden);
            }
            if let Some(expected_email) = signup
                && !verified_email
                    .as_deref()
                    .is_some_and(|e| email_matches_sha256(e, expected_email))
            {
                return Err(CoreError::Forbidden);
            }
            let name = data["name"].as_str().unwrap_or_default().trim();
            let name = String::from_utf16_lossy(&name.encode_utf16().take(80).collect::<Vec<_>>());
            let name = name.trim();
            let instance = instance_hash(data);
            let request = Issuance {
                auth: Authorization::Registration(&id, &mut accept_started),
                version,
                name: if name.is_empty() {
                    "这台设备"
                } else {
                    name
                },
                instance: instance.as_deref(),
                new_account: Some(""),
                verified_email: verified_email.as_deref(),
            };
            self.issue(request, &upstream, None, call).await
        }
        .await;
        // Enrollment creates a workspace, never a session. Only an
        // attempted accept can transfer ownership of the upstream cookie.
        if accept_started && matches!(result, Err(CoreError::UnknownEffect)) {
            self.store
                .register_result(
                    &self.ctx,
                    &fence,
                    &InteractiveReceipt {
                        id: &id,
                        kind: "register_login",
                        state: "unknown",
                        ticket: None,
                    },
                )
                .await?;
        } else if result.is_err() {
            self.revoke_registration(&id, &upstream).await;
        }
        result
    }

    async fn revoke_registration(&self, id: &str, u: &Upstream) {
        // The login intent was committed before acquiring the cookie. Give
        // cleanup its own deadline even if the original request was cancelled.
        let call = Call {
            cancel: tokio_util::sync::CancellationToken::new(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(12),
        };
        let claim = async {
            let mut tx = self.write(&call).await?;
            tx.begin_registration_revoke(id, u.expires_at).await?;
            tx.commit().await
        }
        .await;
        let state = match self.provider.revoke(u).await {
            Ok(()) => "done",
            Err(CoreError::Identity {
                status: 400..=499, ..
            }) => "failed",
            Err(_) => "unknown",
        };
        let recorded: Result<()> = async {
            let mut tx = self.write(&call).await?;
            if claim.is_err() {
                tx.begin_registration_revoke(id, u.expires_at).await?;
            }
            tx.finish_identity_effect(&format!("register_revoke:{id}"), state)
                .await?;
            tx.commit().await?;
            Ok(())
        }
        .await;
        if recorded.is_err() {
            eprintln!("WARN: unconfirmed registration cleanup receipt {id} ({state})");
        }
    }

    async fn issue(
        &self,
        mut request: Issuance<'_>,
        u: &Upstream,
        bootstrap: Option<&str>,
        call: &Call,
    ) -> Result<Login> {
        let (cfg, signup_state) = self.configuration_and_signup_state().await?;
        let (grant_id, linking, signup_bind, expires) = match request.auth {
            Authorization::Challenge(p, _) => (
                p.id.as_str(),
                p.secret.purpose == "link",
                p.secret.purpose == "signup_bind",
                p.expires,
            ),
            Authorization::Registration(id, _) => (id, false, true, u.expires_at),
        };
        let signup = if let Some(expected_email) = self.signup_email_sha256() {
            if linking || bootstrap.is_some() {
                return Err(CoreError::Forbidden);
            }
            let state = signup_state.ok_or(CoreError::Forbidden)?;
            if cfg.version != request.version || expires <= now() || u.expires_at <= now() {
                return Err(error(409, "登录事务已失效，请重新登录"));
            }
            Some((expected_email, state))
        } else {
            if cfg.connected == linking
                || cfg.version != request.version
                || expires <= now()
                || u.expires_at <= now()
            {
                return Err(error(409, "登录事务已失效，请重新登录"));
            }
            None
        };
        if self.network.unified {
            let route = self
                .unified_signup_route(&cfg, &request, u, call)
                .await
                .map_err(|e| if transient(&e) { CoreError::Busy } else { e })?;
            let wid = route.account_wid;
            let device = self
                .account_devices(wid)?
                .login(request.instance, call)
                .await
                .map_err(|e| {
                    if route.signup_pending {
                        CoreError::Busy
                    } else {
                        e
                    }
                })?;
            let mut tx = self.write(call).await?;
            let latest = tx.provider().await?;
            if latest.base != cfg.base || latest.version != cfg.version || !latest.connected {
                return Err(error(409, "登录事务已失效，请重新登录"));
            }
            request
                .auth
                .consume(&mut tx, &self.bindings.index_key)
                .await?;
            let token = core_domain::site::account::unified_session_token()?;
            let digest = core_domain::site::account::unified_session_digest(&token)?;
            let id = Uuid::new_v4().to_string();
            let expires = u.expires_at.min(now() + MONTH);
            tx.issue_account_session_with_devices(
                wid,
                IssueAccountSession {
                    issuer: &cfg.base,
                    upstream: u,
                    vault: &self.vault,
                    session_id: &id,
                    token_hash: &digest,
                    workspace_id: "personal",
                    user_id: "local-owner",
                    external_identity_id: &u.subject,
                    expires_at: expires,
                    client: Some(AccountClient {
                        name: device
                            .name
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(request.name),
                        last_seen_at: now(),
                        client_instance_hash: request.instance,
                    }),
                },
                &device.online,
            )
            .await?;
            let needs_nickname = route.signup_pending && tx.finish_unified_signup(wid).await?;
            self.commit_login(tx, &digest).await?;
            self.remember(&format!("{wid}:{digest}"), 1).await;
            return Ok(Login {
                needs_nickname,
                token,
                session_id: id,
                expires_at: expires,
                core_id: self.core_id.clone(),
                protocol: "native-v1".into(),
                version: 1,
            });
        }
        let primary = self.network.primary;
        let mut binding_signup: Option<&str> = None;
        let target = if let Some((expected_email, state)) = signup {
            match state {
                SignupState::Reserved => return Err(CoreError::Forbidden),
                SignupState::Registered => {
                    if !signup_bind {
                        return Err(CoreError::Forbidden);
                    }
                    let verified_email = request
                        .verified_email
                        .filter(|mail| email_matches_sha256(mail, expected_email))
                        .ok_or(CoreError::Forbidden)?;
                    binding_signup = Some(verified_email);
                    primary
                }
                SignupState::Bound => {
                    if signup_bind
                        && !request
                            .verified_email
                            .is_some_and(|mail| email_matches_sha256(mail, expected_email))
                    {
                        return Err(CoreError::Forbidden);
                    }
                    match self
                        .read()
                        .await?
                        .session_owner(&cfg.base, &u.subject, primary)
                        .await
                    {
                        Ok(owner) if owner == primary => primary,
                        Ok(_) | Err(CoreError::NotFound) => return Err(CoreError::Forbidden),
                        Err(e) => return Err(e),
                    }
                }
            }
        } else if cfg!(feature = "account-canary") {
            if linking {
                return Err(CoreError::Forbidden);
            }
            match self
                .read()
                .await?
                .session_owner(&cfg.base, &u.subject, primary)
                .await
            {
                Ok(owner) if owner == primary => primary,
                Ok(_) | Err(CoreError::NotFound) => return Err(CoreError::Forbidden),
                Err(e) => return Err(e),
            }
        } else if linking {
            primary
        } else {
            let owner = self
                .read()
                .await?
                .session_owner(&cfg.base, &u.subject, primary)
                .await;
            match owner {
                Err(CoreError::NotFound) => {
                    self.wecom_readiness.check()?;
                    let mut tx = self.write(call).await?;
                    let wid = tx.enroll_legacy(&cfg.base, &u.subject, primary).await?;
                    if self.wecom_readiness.is_required() && !tx.wecom_has_participant(wid).await? {
                        return Err(CoreError::Busy);
                    }
                    tx.commit().await?;
                    wid
                }
                other => other?,
            }
        };
        if matches!(&request.auth, Authorization::Challenge(p, _) if p.secret.legacy_grant)
            && !self
                .read()
                .await?
                .matches_pending_grant(grant_id, target)
                .await?
        {
            return Err(error(409, "登录目标已变化，请重新登录"));
        }
        self.bindings.protection.check(&target.to_string())?;
        let instance = request.instance;
        let login = if target == primary {
            let device = self.bindings.devices.login(instance, call).await?;
            let token = core_domain::site::account::routed(token()?);
            let id = Uuid::new_v4().to_string();
            let expires = u.expires_at.min(now() + MONTH);
            let mut tx = self.write(call).await?;
            tx.lock_owner().await?;
            request
                .auth
                .consume(&mut tx, &self.bindings.index_key)
                .await?;
            let mut first_signup_bind = false;
            if let Some((expected_email, _)) = signup {
                let latest = tx.provider().await?;
                if latest.base != cfg.base || latest.version != cfg.version {
                    return Err(error(409, "登录事务已失效，请重新登录"));
                }
                let current_state =
                    parse_signup_state(&tx.signup_state().await?, latest.connected)?;
                match current_state {
                    SignupState::Reserved => return Err(CoreError::Forbidden),
                    SignupState::Registered => {
                        let verified_email = binding_signup
                            .filter(|mail| email_matches_sha256(mail, expected_email))
                            .map(normalize_email_ascii)
                            .ok_or(CoreError::Forbidden)?;
                        tx.bind_signup(&cfg.base, &u.subject, &verified_email)
                            .await?;
                        match tx.session_owner(&cfg.base, &u.subject, primary).await {
                            Ok(owner) if owner == primary => {}
                            Ok(_) | Err(CoreError::NotFound) => return Err(CoreError::Forbidden),
                            Err(e) => return Err(e),
                        }
                        first_signup_bind = true;
                    }
                    SignupState::Bound => {
                        match tx.session_owner(&cfg.base, &u.subject, primary).await {
                            Ok(owner) if owner == primary => {}
                            Ok(_) | Err(CoreError::NotFound) => return Err(CoreError::Forbidden),
                            Err(e) => return Err(e),
                        }
                    }
                }
            } else if linking {
                tx.link_owner(
                    bootstrap.ok_or(CoreError::Forbidden)?,
                    &cfg,
                    &u.subject,
                    &self.vault,
                )
                .await?;
            }
            tx.issue_session(Issue {
                primary,
                upstream: u,
                issuer: &cfg.base,
                config_version: cfg.version + i64::from(linking),
                name: request.name,
                instance,
                device,
                vault: &self.vault,
                expires,
                id: &id,
                digest: &hash(&token),
            })
            .await?;
            let needs_nickname = if let Some(suggestion) = request.new_account
                && (signup.is_none() || first_signup_bind)
            {
                tx.nickname_onboarding(Some(suggestion)).await?;
                tx.identity_profile().await?.needs_nickname
            } else {
                false
            };
            self.commit_login(tx, &hash(&token)).await?;
            self.remember(&id, 1).await;
            Login {
                needs_nickname,
                token,
                session_id: id,
                expires_at: expires,
                core_id: self.core_id.clone(),
                protocol: "native-v1".into(),
                version: 1,
            }
        } else {
            self.admit_legacy(target).await?;
            if !self.network.legacy.contains(&target) {
                self.bindings
                    .legacy
                    .enroll(
                        target,
                        &u.subject,
                        &self.vault.enrollment_key(&cfg.base, &u.subject)?,
                        call,
                    )
                    .await?;
            }
            if let Authorization::Challenge(p, reserved) = &mut request.auth
                && !p.secret.legacy_grant
            {
                // N checks the full body digest when replaying a grant.
                let mut tx = self.write(call).await?;
                tx.lock_owner().await?;
                tx.freeze_legacy_grant(p, target, u, &self.vault).await?;
                tx.commit().await?;
                **reserved = true;
            }
            let grant = LegacyGrant {
                id: grant_id,
                target,
                upstream: u,
                new_account: request.new_account,
                instance,
                name: request.name,
            };
            let automatic = matches!(request.auth, Authorization::Registration(..));
            let (effect, login, _) = self
                .send_interactive(
                    "accept",
                    grant_id,
                    call,
                    automatic.then_some(Reservation::AutoGrant(target, u)),
                    async {
                        // send_interactive polls this only after reserving
                        // cleanup and passing the final cancellation check.
                        if let Authorization::Registration(_, started) = &mut request.auth {
                            **started = true;
                        }
                        self.bindings.legacy.accept(grant, call).await
                    },
                )
                .await
                .map_err(|e| {
                    if !automatic && retry_issuance(&e) {
                        CoreError::UnknownEffect
                    } else {
                        e
                    }
                })?;
            if login.core_id != self.core_id
                || login.protocol != "native-v1"
                || login.version != 1
                || login.session_id.is_empty()
                || !word(&login.token, 1, 200)
                || login.expires_at <= now()
                || login.expires_at > u.expires_at
            {
                return Err(CoreError::UnknownEffect);
            }
            let locator = Locator {
                wid: target,
                session: Session {
                    id: login.session_id.clone(),
                    version: 1,
                },
                issuer: cfg.base,
                subject: u.subject.clone(),
            };
            let recorded: Result<()> = async {
                self.fault(18)?;
                let mut tx = self.write(call).await?;
                tx.lock_owner().await?;
                tx.require_available(target).await?;
                let latest = tx.provider().await?;
                if !latest.connected
                    || latest.version != cfg.version
                    || latest.base != locator.issuer
                    || tx
                        .session_owner(&locator.issuer, &locator.subject, primary)
                        .await?
                        != target
                {
                    return Err(error(409, "登录事务已失效，请重新登录"));
                }
                request
                    .auth
                    .consume(&mut tx, &self.bindings.index_key)
                    .await?;
                tx.record_legacy(&locator, &sha(login.token.as_bytes()), login.expires_at)
                    .await?;
                tx.finish_legacy_grant(&effect, grant_id).await?;
                tx.disarm_grant_cleanup(grant_id).await?;
                tx.commit().await?;
                self.fault(19)
            }
            .await;
            if recorded.is_err() {
                // The locator and the disarmed cleanup are one commit. If
                // the read is inconclusive the durable reservation decides.
                let found = async {
                    self.read()
                        .await?
                        .legacy(&sha(login.token.as_bytes()))
                        .await
                }
                .await;
                if !matches!(found, Ok(Some(l)) if l.wid == target
                    && l.session == locator.session && l.subject == locator.subject
                    && l.issuer == locator.issuer)
                {
                    return Err(CoreError::UnknownEffect);
                }
            }
            login
        };
        Ok(login)
    }
    async fn close(&self, id: &str, call: &Call) -> Result<()> {
        let mut tx = self.write(call).await?;
        tx.close_login(id).await?;
        tx.commit().await?;
        Ok(())
    }
    pub(super) async fn login(
        &self,
        path: &str,
        data: Value,
        config: Provider,
        client: ClientRequest<'_>,
        bootstrap: Option<&str>,
        call: &Call,
    ) -> Result<Response> {
        let ip = client.ip;
        if path.ends_with("/start") {
            return self.start(data, config, client, call).await;
        }
        let id = text(&data["transactionId"], 100)?;
        let binding = text(&data["bindingToken"], 100)?;
        if self.is_forward_migrated() && !valid_callback_state(binding) {
            return Err(invalid_challenge());
        }
        let poll = path.ends_with("/poll");
        let step = if poll {
            None
        } else {
            Some(text(&data["stepId"], 100)?)
        };
        let digest = hash(binding);
        let load = || async {
            let p = self
                .read()
                .await?
                .pending_login(Some(id), None, &self.vault, poll.then_some(digest.as_str()))
                .await?;
            if p.binding != digest
                || poll && (p.state.is_none() || p.kind != "browser")
                || step.is_some_and(|id| id != p.step)
            {
                return Err(invalid_challenge());
            }
            if self.signup_email_sha256().is_some() {
                if p.kind != "password"
                    || !matches!(p.secret.purpose.as_str(), "login" | "signup_bind")
                {
                    return Err(CoreError::Forbidden);
                }
                let (_, signup_state) = self.configuration_and_signup_state().await?;
                match signup_state.ok_or(CoreError::Forbidden)? {
                    SignupState::Reserved => return Err(CoreError::Forbidden),
                    SignupState::Registered if p.secret.purpose != "signup_bind" => {
                        return Err(CoreError::Forbidden);
                    }
                    SignupState::Registered | SignupState::Bound => {}
                }
            } else if p.secret.purpose == "link"
                && (bootstrap.is_none()
                    || p.secret.operator.as_deref() != Some("desktop-owner")
                    || p.kind != "password"
                    || config.connected)
            {
                return Err(error(403, "关联操作的本机登录已失效"));
            }
            Ok(p)
        };
        // Reject unbound clients before acquiring a lock. The common case
        // (browser still authorizing) does not contend with its callback.
        let pending = || reply(202, json!({"status":"pending"}));
        let initial = load().await?;
        if poll
            && initial.attempts == 0
            && initial.secret.choice.is_none()
            && initial.secret.upstream.is_none()
        {
            return Ok(pending());
        }
        let _guard = match self.exchange_lock(id).await.try_lock_owned() {
            Ok(guard) => guard,
            Err(_) if poll => return Ok(pending()),
            Err(_) => {
                return Err(error(
                    429,
                    if initial.kind == "account_choice" {
                        "正在处理账号选择，请稍候"
                    } else {
                        "尝试次数过多，请稍后重试"
                    },
                ));
            }
        };
        // A callback may have finished after our first read. Only this
        // locked snapshot can prove the process has lost an exchange.
        let mut p = load().await?;
        if p.secret.legacy_grant && !p.configuration_valid {
            return Err(self
                .terminal(id, error(409, "用户中心配置已变化，请重新登录"), call)
                .await?);
        }
        let mut new_account = false;
        if poll {
            if p.secret.choice.is_none() && p.secret.upstream.is_none() {
                if p.attempts == 0 {
                    return Ok(pending());
                }
                self.save_exchange(&mut p, EXCHANGE, call).await?;
            }
        } else {
            let (route, payload) = match p.kind.as_str() {
                "password" => (
                    PASSWORD,
                    json!({"email":p.secret.account,"password":password(&data["password"])?}),
                ),
                "apple_id_token" => (APPLE, apple(&data, &p)?),
                "account_choice" => (CHOICE, selection(&data, &p, self.network.unified)?),
                "sms_otp" => (
                    SMS_LOGIN,
                    json!({"phone":p.secret.account,"code":pin(&data)?}),
                ),
                _ => return Err(error(400, "该登录事务不接受这个步骤")),
            };
            new_account = route == CHOICE && payload["choice"] == "register";
            if p.secret.response_digest.is_none() {
                if p.attempts > 0 && self.read().await?.exchange_may_have_run(id, route).await? {
                    self.save_exchange(&mut p, route, call).await?;
                } else {
                    if route == SMS_LOGIN && p.attempts >= 5 {
                        self.close(id, call).await?;
                        return Err(error(401, "验证码错误次数过多，请重新获取"));
                    }
                    self.exchange_login(route, &mut p, &payload, ip, call)
                        .await?;
                }
            }
            let expected = self
                .bindings
                .index_key
                .routing_digest(id, &payload.to_string());
            if p.secret.response_digest.as_deref() != Some(expected.as_str()) {
                return Err(invalid_challenge());
            }
        }
        if p.secret.upstream.is_some() || p.secret.choice.is_some() {
            self.exchanged.lock().await.remove(id);
        }
        let result = async {
            if let Some(mut s) = p.secret.upstream.clone() {
                if !p.configuration_valid {
                    if !p.secret.legacy_grant {
                        let _ = self.provider.revoke(&s).await;
                    }
                    return Err(error(409, "用户中心配置已变化，请重新登录"));
                }
                let user = match self.provider.status(&s).await {
                    Ok(user) if user.subject == s.subject => user,
                    Ok(_) => {
                        if !p.secret.legacy_grant {
                            let _ = self.provider.revoke(&s).await;
                        }
                        return Err(error(409, "用户中心身份不一致，请重新登录"));
                    }
                    Err(e @ CoreError::Identity { status: 401, .. }) => {
                        if !p.secret.legacy_grant {
                            let _ = self.provider.revoke(&s).await;
                        }
                        return Err(e);
                    }
                    // An unavailable verifier is not a denial. Retain both
                    // the upstream session and its pending challenge.
                    Err(_) => return Err(CoreError::Busy),
                };
                let verified_email = user.email.clone();
                // N hashes its complete grant body. Replay the exact payload
                // frozen before the first dispatch even if the profile changed.
                if !p.secret.legacy_grant {
                    s.display_name = user.display;
                    if self.signup_email_sha256().is_some() {
                        s.email = user.email;
                    } else {
                        s.email = user.email.or(s.email);
                    }
                    s.is_internal = user.is_internal;
                }
                let new_account = new_account || p.secret.purpose == "signup_bind";
                return self
                    .finish(
                        p,
                        s,
                        verified_email.as_deref(),
                        client.origin,
                        bootstrap,
                        new_account,
                        call,
                    )
                    .await;
            }
            let choice = p.secret.choice.take().ok_or_else(invalid_challenge)?;
            self.offer_choice(p, choice, ip, call).await
        }
        .await;
        match result {
            Err(e) if retry_issuance(&e) => Err(CoreError::Busy),
            Err(e) => Err(self.terminal(id, e, call).await?),
            ok => ok,
        }
    }
    // A browser client stops polling only on a terminal 4xx. Preserve
    // the classified result across retries and process restarts.
    async fn terminal(&self, id: &str, failure: CoreError, call: &Call) -> Result<CoreError> {
        if transient(&failure) {
            return Ok(failure);
        }
        let (status, message) = match failure {
            CoreError::Identity {
                status, message, ..
            } => (status, message),
            CoreError::Forbidden => (403, "登录授权已失效，请重新登录".into()),
            _ => (401, "登录验证失败，请重新登录".into()),
        };
        let mut tx = self.write(call).await?;
        tx.close_login(id).await?;
        let (status, message) = tx.terminal_login(id, status, &message).await?;
        tx.commit().await?;
        Ok(CoreError::Identity {
            status,
            message: message.into(),
            code: None,
        })
    }
    async fn redeem(
        &self,
        mut p: PendingLogin,
        code: &str,
        ip: Option<IpAddr>,
        call: &Call,
    ) -> Result<()> {
        if p.secret.choice.is_some() || p.secret.upstream.is_some() {
            return Ok(());
        }
        if p.attempts == 0 && (!p.configuration_valid || !word(code, 16, 256)) {
            self.close(&p.id, call).await?;
            return Err(invalid_challenge());
        }
        if p.attempts == 0 {
            let payload = json!({"code":code,"codeVerifier":p.secret.verifier,"redirectUri":p.secret.redirect_uri});
            self.exchange_login(EXCHANGE, &mut p, &payload, ip, call)
                .await
        } else {
            self.save_exchange(&mut p, EXCHANGE, call).await
        }
    }
    pub(super) async fn save_exchange(
        &self,
        p: &mut PendingLogin,
        route: &str,
        call: &Call,
    ) -> Result<()> {
        let saved = self
            .exchanged
            .lock()
            .await
            .get(&p.id)
            .filter(|item| {
                item.binding == p.binding
                    && item.version == p.version
                    && item.expires == p.expires
                    && item.expires > now()
                    && item.route == route
            })
            .and_then(|item| item.saved.clone());
        let Some((effect, secret)) = saved else {
            self.exchanged.lock().await.remove(&p.id);
            return Err(self
                .terminal(&p.id, error(409, "登录状态已中断，请重新登录"), call)
                .await?);
        };
        p.secret = self.vault.open(&secret)?;
        self.fault(15)?;
        let mut tx = self.write(call).await?;
        if !self.network.unified {
            tx.lock_owner().await?;
        }
        tx.hold_login(p, &self.vault).await?;
        tx.confirm_login_exchange(&effect, &p.id, route).await?;
        // Treat a lost COMMIT reply as uncertain. Check the exact exchange
        // in a fresh snapshot before dropping the only cached credential.
        if tx.commit().await.is_err() || self.fault(16).is_err() {
            let mut read = self.read().await.map_err(|_| CoreError::Busy)?;
            let current = read
                .pending_login(Some(&p.id), None, &self.vault, None)
                .await
                .map_err(|_| CoreError::Busy)?;
            if current.version != p.version
                || current.binding != p.binding
                || (current.secret.upstream.is_none() && current.secret.choice.is_none())
                || !read
                    .login_exchange_saved(&effect, &p.id, route)
                    .await
                    .map_err(|_| CoreError::Busy)?
            {
                return Err(CoreError::Busy);
            }
            *p = current;
        }
        self.exchanged.lock().await.remove(&p.id);
        Ok(())
    }
    pub(super) async fn callback(
        &self,
        uri: &Uri,
        ip: Option<IpAddr>,
        call: &Call,
    ) -> Result<Response> {
        let q = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes());
        let get = |k: &str| q.clone().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
        let binding = get("binding").is_some();
        let mut app = binding && get("app").as_deref() == Some("1");
        let mut ok = false;
        if !binding
            && let Some(state) = unique_query(uri, "state").filter(|s| {
                if self.network.unified {
                    word(s, 43, 43)
                } else {
                    valid_callback_state(s)
                }
            })
        {
            let key = hash(&state);
            let active = flight(&self.callbacks, &key).await;
            let result = active
                .get_or_init(|| async {
                    let mut read = self.read().await?;
                    let p = match read
                        .pending_login(None, Some(&key), &self.vault, None)
                        .await
                    {
                        Ok(p) => p,
                        Err(e) if transient(&e) => return Err(e),
                        Err(_) => return Ok((false, false)),
                    };
                    drop(read);
                    let deadline = call
                        .deadline
                        .min(tokio::time::Instant::now() + std::time::Duration::from_secs(3));
                    let lock = self.exchange_lock(&p.id).await;
                    let _guard = tokio::time::timeout_at(deadline, lock.lock_owned())
                        .await
                        .map_err(|_| CoreError::Busy)?;
                    let p = match self
                        .read()
                        .await?
                        .pending_login(None, Some(&key), &self.vault, None)
                        .await
                    {
                        Ok(current) if current.binding == p.binding && current.id == p.id => {
                            current
                        }
                        Err(e) if transient(&e) => return Err(e),
                        _ => return Ok((false, false)),
                    };
                    let app = p.secret.app_return;
                    let code = get("code")
                        .filter(|_| get("error").is_none())
                        .unwrap_or_default();
                    match self.redeem(p, &code, ip, call).await {
                        Err(e) if transient(&e) => Err(e),
                        result => Ok((result.is_ok(), app)),
                    }
                })
                .await;
            (ok, app) = result.clone()?;
        }
        let (title, note) = if binding {
            ("返回 NexBot", "请回到账号设置查看授权结果。")
        } else if ok {
            ("授权完成", "请返回 NexBot 继续。")
        } else {
            ("登录未完成", "请回到 NexBot 重新登录。")
        };
        let refresh = if app {
            r#"<meta http-equiv="refresh" content="0;url=nexbot://auth/complete">"#
        } else {
            ""
        };
        let link = if app {
            r#"<p><a href="nexbot://auth/complete">返回 NexBot</a></p>"#
        } else {
            ""
        };
        let html = format!(
            r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">{refresh}<title>{title} · NexBot</title><body style="font:16px system-ui;margin:80px auto;padding:24px;max-width:420px"><h1>{title}</h1><p>{note}</p>{link}</body></html>"#
        );
        Ok(([("cache-control","no-store"),("referrer-policy","no-referrer"),("x-frame-options","DENY"),("content-security-policy","default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'")],Html(html)).into_response())
    }
}

#[cfg(test)]
mod canary_unit_tests {
    use super::*;

    #[test]
    fn callback_state_validation_matches_routing_mode() {
        let raw = "a".repeat(43);
        let marked = format!("nxc1_{raw}");
        if cfg!(feature = "account-canary") {
            assert!(valid_callback_state(&marked));
            assert!(!valid_callback_state(&raw));
            assert!(!valid_callback_state(&format!("nxc1_{}", "a".repeat(42))));
            assert!(!valid_callback_state(&format!("nxc2_{raw}")));
            assert!(!valid_callback_state(&format!("nxc2_0001_{raw}")));
        } else {
            assert!(valid_callback_state(&raw));
            assert!(!valid_callback_state(&marked));
            assert!(!valid_callback_state(&format!("nxc2_0001_{raw}")));
            assert!(!valid_callback_state(&"a".repeat(42)));
        }

        let fwd = core_domain::site::account::RouteMode::ForwardMigrated("a".repeat(64));
        let nxf1 = format!("nxf1_{raw}");
        assert!(valid_callback_state_for_mode(&nxf1, &fwd));
        assert!(!valid_callback_state_for_mode(&raw, &fwd));
        assert!(!valid_callback_state_for_mode(&marked, &fwd));
        assert!(!valid_callback_state_for_mode(
            &format!("nxc2_0001_{raw}"),
            &fwd
        ));
        assert!(!valid_callback_state_for_mode(
            &format!("nxf1_{}", "a".repeat(42)),
            &fwd
        ));
        assert!(!valid_callback_state_for_mode(
            &nxf1,
            &core_domain::site::account::RouteMode::Canary
        ));
        assert!(!valid_callback_state_for_mode(
            &nxf1,
            &core_domain::site::account::RouteMode::Plain
        ));
    }

    #[test]
    fn signup_state_matrix_enforces_connected_invariants() {
        assert_eq!(
            parse_signup_state("reserved", false),
            Ok(SignupState::Reserved)
        );
        assert_eq!(
            parse_signup_state("registered", false),
            Ok(SignupState::Registered)
        );
        assert_eq!(parse_signup_state("bound", true), Ok(SignupState::Bound));

        for (raw, connected) in [
            ("reserved", true),
            ("registered", true),
            ("bound", false),
            ("", false),
            ("unknown", true),
        ] {
            assert_eq!(
                parse_signup_state(raw, connected),
                Err(CoreError::Forbidden)
            );
        }
    }

    #[test]
    fn signup_email_matching_uses_trim_ascii_lower_sha256() {
        let expected = hex(&sha(b"invitee@example.com"));
        assert!(valid_sha256_hex(&expected));
        assert!(!valid_sha256_hex(&expected.to_uppercase()));
        assert!(!valid_sha256_hex(&expected[..63]));
        assert!(email_matches_sha256("  Invitee@Example.COM ", &expected));
        assert!(!email_matches_sha256("other@example.com", &expected));
        assert!(!email_matches_sha256("not-an-email", &expected));
    }

    #[test]
    fn unique_query_rejects_duplicate_state_parameters() {
        let single: Uri = "/api/auth/callback?state=abc&code=123".parse().unwrap();
        assert_eq!(unique_query(&single, "state").as_deref(), Some("abc"));

        let duplicate: Uri = "/api/auth/callback?state=abc&state=def&code=123"
            .parse()
            .unwrap();
        assert_eq!(unique_query(&duplicate, "state"), None);

        let missing: Uri = "/api/auth/callback?code=123".parse().unwrap();
        assert_eq!(unique_query(&missing, "state"), None);
    }

    #[test]
    fn account_choice_selection_is_disabled_in_account_canary() {
        let pending = PendingLogin {
            configuration_valid: true,
            id: "tx".into(),
            step: "step".into(),
            kind: "account_choice".into(),
            binding: "binding".into(),
            state: None,
            expires: now() + 60_000,
            attempts: 0,
            version: 1,
            secret: Challenge {
                response_digest: None,
                legacy_grant: false,
                name: "dev".into(),
                instance_hash: None,
                account: "phone".into(),
                nonce: "nonce".into(),
                version: 1,
                purpose: "login".into(),
                operator: None,
                method: Some("sms".into()),
                provider: None,
                verifier: None,
                redirect_uri: None,
                app_return: false,
                upstream: None,
                apple_nonce: None,
                choice: Some(Choice {
                    provider: "phone".into(),
                    ticket: "t".repeat(43),
                    expires_at: now() + 60_000,
                }),
            },
        };
        let register = selection(&json!({"choice":"register"}), &pending, false);
        if cfg!(feature = "account-canary") {
            assert_eq!(register, Err(CoreError::Forbidden));
        } else {
            assert!(register.is_ok());
        }
    }
}
