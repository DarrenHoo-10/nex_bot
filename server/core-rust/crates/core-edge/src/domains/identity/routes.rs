use super::*;
use crate::http::LegacyJson;
use axum::{body::Body, extract::FromRequest, http::HeaderValue};
use core_domain::access::Session;
use provider::{CODE, EMAIL_CONTINUE, REGISTER, word};
const CLEAR: &str = "nex=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0";

fn registration_email(data: &Value) -> Result<String> {
    data["email"]
        .as_str()
        .filter(|s| s.encode_utf16().count() <= 254 && !s.chars().any(char::is_control))
        .map(normalize_email_ascii)
        .filter(|s| email(s))
        .ok_or(error(400, "请输入有效的邮箱地址"))
}

fn set_cookie(mut r: Response, value: &str) -> Result<Response> {
    r.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(value).map_err(|_| CoreError::Internal)?,
    );
    Ok(r)
}

fn account_summary(
    profile: core_wire::domains::identity::Profile,
    device_name: Option<&str>,
) -> Value {
    let mut account = json!({
        "displayName": profile.nickname,
        "nickname": profile.nickname,
        "nicknameIsCustom": profile.is_custom,
        "nicknameVersion": profile.version,
        "nicknameQuota": profile.quota,
        "protocol": "native-v1",
        "deviceName": device_name,
        "needsNickname": profile.needs_nickname,
    });
    if let Some(suggestion) = profile.suggested_nickname {
        account["suggestedNickname"] = json!(suggestion);
    }
    account
}
impl Gateway {
    fn cookie(
        &self,
        response: Response,
        token: &str,
        expires: i64,
        origin: &str,
    ) -> Result<Response> {
        let age = ((expires - now()) / 1000).max(1);
        let secure = if origin.starts_with("https:") {
            "; Secure"
        } else {
            ""
        };
        set_cookie(
            response,
            &format!("nex={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={age}{secure}"),
        )
    }
    pub(super) fn logged_in(&self, login: Login, origin: &str) -> Result<Response> {
        self.cookie(reply(200, &login), &login.token, login.expires_at, origin)
    }
    pub(super) async fn status(
        &self,
        identity: bool,
        active: Option<Active>,
        bootstrap: bool,
    ) -> Result<Response> {
        let (p, signup_state) = self.configuration_and_signup_state().await?;
        let signup = signup_state.is_some();
        let mut out = json!({"mode":"connected","loginRequired":true,"initialized":p.connected || signup,"version":1,"coreId":self.core_id,"provider":{"type":"nex-user","name":p.name,"baseUrl":p.base}});
        if identity {
            let mut methods = vec!["password"];
            if !signup {
                let caps = self.provider.offers().await;
                for (k, v) in [
                    ("phone", "sms"),
                    ("google", "browser:google"),
                    ("apple", "browser:apple"),
                    ("appleNative", "apple"),
                ] {
                    if caps[k] == true && (k != "phone" || self.phone_enabled) {
                        methods.push(v)
                    }
                }
            }
            out["loginMethods"] = json!(methods);
        } else {
            out["authenticated"] = json!(active.is_some());
            out["canInitialize"] =
                json!(!signup && !self.is_forward_migrated() && !p.connected && bootstrap);
            if let Some(s) = active {
                let profile = self.read().await?.identity_profile().await?;
                out["account"] = account_summary(profile, s.name.as_deref());
                out["sessionId"] = json!(s.session.id);
                out["expiresAt"] = json!(s.expires);
            }
        }
        Ok(reply(200, out))
    }
    pub(super) async fn account_logout(
        &self,
        wid: Uuid,
        caller: &Session,
        id: &str,
        client_only: bool,
        call: &Call,
    ) -> Result<Response> {
        let mut tx = self.write(call).await?;
        tx.lock_account_session(wid, caller).await?;
        let live = tx
            .lookup_account_session_by_id(wid, caller)
            .await?
            .ok_or(CoreError::Unauthorized)?;
        unified::admit(live.state)?;
        tx.revoke_account_session(wid, id, client_only, &self.vault)
            .await?;
        self.protected_commit(tx).await?;
        let r = reply(200, json!({"ok":true}));
        if client_only {
            Ok(r)
        } else {
            set_cookie(r, CLEAR)
        }
    }

    pub(super) async fn account_request(
        &self,
        state: http::AppState,
        wid: Uuid,
        s: Active,
        u: &Upstream,
        req: Request,
        call: &Call,
    ) -> ResultResponse {
        let peer = req.extensions().get::<Peer>().copied().unwrap_or_default();
        let origin = req
            .extensions()
            .get::<crate::domains::public_assets::RequestOrigin>()
            .map_or(&self.origin, |v| &v.0)
            .clone();
        let client = ClientRequest {
            ip: peer.ip,
            origin: &origin,
        };
        let post = req.method() == "POST";
        let get = req.method() == "GET";
        let path = req.uri().path().to_owned();
        let path = path.as_str();
        Ok(match path {
            "/api/auth/status" | "/api/session" if get => {
                let p = self.configuration().await?;
                let profile = self
                    .read()
                    .await?
                    .account_profile(wid, &u.display_name, u.email.as_deref())
                    .await?;
                let account = account_summary(profile, s.name.as_deref());
                reply(
                    200,
                    json!({
                        "authenticated": true,
                        "sessionId": s.session.id,
                        "expiresAt": s.expires,
                        "mode": "connected",
                        "loginRequired": true,
                        "initialized": true,
                        "version": 1,
                        "coreId": self.core_id,
                        "canInitialize": false,
                        "provider": {"type": "nex-user", "name": p.name, "baseUrl": p.base},
                        "account": account,
                    }),
                )
            }
            "/api/session" if post => {
                let data = LegacyJson::<Value>::from_request(req, &state).await?;
                let token = data.value["token"]
                    .as_str()
                    .ok_or(CoreError::Unauthorized)?;
                if hash(token) != s.digest {
                    return Err(CoreError::Unauthorized.into());
                }
                self.cookie(
                    reply(
                        200,
                        json!({"authenticated":true,"protocol":"native-v1","sessionId":s.session.id,
                    "coreId":self.core_id,"expiresAt":s.expires}),
                    ),
                    token,
                    s.expires,
                    &origin,
                )?
            }
            "/api/user/profile" if get => reply(
                200,
                self.read()
                    .await?
                    .account_profile(wid, &u.display_name, u.email.as_deref())
                    .await?,
            ),
            "/api/user/nickname" if post => {
                let data = LegacyJson::<Value>::from_request(req, &state).await?.value;
                let mut tx = self.write(call).await?;
                let profile = tx
                    .account_rename(
                        wid,
                        &s.session,
                        &data["nickname"],
                        &u.display_name,
                        u.email.as_deref(),
                    )
                    .await?;
                tx.commit().await?;
                reply(200, profile)
            }
            "/api/clients" | "/api/auth/sessions" | "/api/auth/sessions/list" if get => {
                let clients = self.read().await?.account_clients(wid).await?;
                let devices = self
                    .account_devices(wid)?
                    .list(&clients, &s.session.id, call)
                    .await?;
                reply(
                    200,
                    json!({"sessions":clients,"currentSessionId":s.session.id,"maxSessions":10,"devices":devices}),
                )
            }
            "/api/clients/invite" if post => {
                return Err(error(410, "请在其他设备使用同一账号登录").into());
            }
            "/api/clients/revoke" | "/api/auth/sessions/revoke" if post => {
                let data = LegacyJson::<Value>::from_request(req, &state).await?;
                self.account_logout(
                    wid,
                    &s.session,
                    text(&data.value["sessionId"], 100)?,
                    true,
                    call,
                )
                .await?
            }
            "/api/auth/refresh" if post => self.refresh_account(wid, &s, u, &origin, call).await?,
            "/api/account/methods"
            | "/api/account/link/start"
            | "/api/account/link/poll"
            | "/api/account/link/confirm"
                if post =>
            {
                let data = LegacyJson::<Value>::from_request(req, &state).await?.value;
                self.account(path, &data, &s, u, client, call).await?
            }
            "/api/account/delete" if post => {
                let data = LegacyJson::<Value>::from_request(req, &state).await?.value;
                self.account_delete(wid, &s, u, &data, client.ip, call)
                    .await?
            }
            _ => return Err(CoreError::NotFound.into()),
        })
    }

    async fn abort_account_delete(&self, id: Uuid, wid: Uuid) {
        let cleanup = Call {
            cancel: tokio_util::sync::CancellationToken::new(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(3),
        };
        if let Ok(mut tx) = self.write(&cleanup).await
            && tx
                .abort_account_delete(id, wid, self.network.primary)
                .await
                .is_ok()
        {
            let _ = tx.commit().await;
        }
    }

    async fn restore_rejected_account_delete(
        &self,
        id: Uuid,
        wid: Uuid,
        workspace_admin: &WorkspaceAdminClient,
        fence: &core_domain::access::WriteFence,
    ) {
        // Persist a durable retryable restore intent BEFORE trying immediate
        // activation: W's previous PG lease may still be active (~15s), in
        // which case `identity.maintenance` retries until activation succeeds.
        if let Ok(mut tx) = self.store.write(&self.ctx, fence).await
            && tx
                .queue_account_restore(id, wid, self.network.primary)
                .await
                .is_ok()
        {
            let _ = tx.commit().await;
        }
        let restore = Call {
            cancel: tokio_util::sync::CancellationToken::new(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(10),
        };
        if workspace_admin.activate(wid, &restore).await.is_ok()
            && let Ok(mut tx) = self.store.write(&self.ctx, fence).await
            && tx
                .complete_account_restore(id, wid, self.network.primary)
                .await
                .is_ok()
        {
            let _ = tx.commit().await;
        }
    }

    /// Retry one due durable account restore queued after a rejected or
    /// cancelled deletion whose W slot had already been deactivated.
    pub(super) async fn process_account_restore(&self, call: &Call) -> Result<bool> {
        let Some(workspace_admin) = self.workspace_admin.clone() else {
            return Ok(false);
        };
        let mut tx = self.write(call).await?;
        let fence = tx.fence().clone();
        let next = tx.next_account_restore().await?;
        tx.commit().await?;
        let Some((id, wid)) = next else {
            return Ok(false);
        };
        let Ok(_guard) = self
            .exchange_lock(&format!("delete:{wid}"))
            .await
            .try_lock_owned()
        else {
            return Ok(false);
        };
        workspace_admin.activate(wid, call).await?;
        let mut tx = self.store.write(&self.ctx, &fence).await?;
        tx.complete_account_restore(id, wid, self.network.primary)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn account_delete(
        &self,
        wid: Uuid,
        s: &Active,
        u: &Upstream,
        data: &Value,
        ip: Option<IpAddr>,
        call: &Call,
    ) -> Result<Response> {
        if data["confirm"] != "DELETE" {
            return Err(error(400, "请确认注销"));
        }
        if !self.provider.attested() {
            return Err(error(503, "暂时无法注销账号，请稍后重试"));
        }
        if s.issuer != self.provider.base {
            return Err(CoreError::Forbidden);
        }
        if wid == self.network.primary {
            return Err(error(403, "这是这台 NexBot 的主账号，不能在这里注销"));
        }
        if self
            .read()
            .await?
            .account_subject_deleted(&s.issuer, &s.subject)
            .await?
        {
            return Err(error(410, "该账号已注销，请重新注册"));
        }
        if !provider::scoped(&u.cookie) {
            return Err(error(403, "请重新登录后再注销账号"));
        }
        if HeaderValue::from_str(&u.csrf).is_err() || u.subject != s.subject {
            return Err(CoreError::Busy);
        }
        let Some(workspace_admin) = self.workspace_admin.clone() else {
            return Err(error(503, "暂时无法注销账号，请稍后重试"));
        };
        let _guard = self
            .exchange_lock(&format!("delete:{wid}"))
            .await
            .try_lock_owned()
            .map_err(|_| CoreError::Busy)?;
        let id = Uuid::new_v4();
        let mut tx = self.write(call).await?;
        let fence = tx.fence().clone();
        let streams = tx
            .prepare_account_delete(
                id,
                wid,
                self.network.primary,
                &s.issuer,
                &s.subject,
                &s.session,
            )
            .await?;
        if let Err(e) = tx.commit().await {
            self.abort_account_delete(id, wid).await;
            return Err(e);
        }
        self.speech.isolate(wid);
        if let Some(node) = &self.passthrough {
            node.disconnect_digests(streams.devices, streams.sessions);
        }
        if let Err(e) = call.check().and_then(|_| self.fault(13)) {
            self.abort_account_delete(id, wid).await;
            return Err(e);
        }
        if workspace_admin.deactivate(wid, call).await.is_err() {
            self.abort_account_delete(id, wid).await;
            return Err(error(503, "暂时无法注销账号，请稍后重试"));
        }
        if let Err(e) = call.check() {
            let _ = self.unsent(&id.to_string(), None).await;
            self.restore_rejected_account_delete(id, wid, &workspace_admin, &fence)
                .await;
            return Err(e);
        }
        let (result, rejected) = self.provider.delete(u, ip).await;
        // Once the provider has seen the request, client cancellation is
        // not evidence of failure. Bound persistence and isolation separately.
        let mut cleanup_streams = None;
        let registered = async {
            if result.is_ok() {
                let mut tx = self.store.write(&self.ctx, &fence).await?;
                let streams = tx
                    .complete_account_delete(id, wid, self.network.primary, &s.issuer, &s.subject)
                    .await?;
                self.protected_commit_as(tx, &id.to_string()).await?;
                cleanup_streams = Some(streams);
                Ok(())
            } else {
                self.store
                    .register_result(
                        &self.ctx,
                        &fence,
                        &InteractiveReceipt {
                            id: &id.to_string(),
                            kind: "delete",
                            state: if rejected { "failed" } else { "unknown" },
                            ticket: None,
                        },
                    )
                    .await
            }
        }
        .await;
        if !rejected {
            self.speech.isolate(wid);
            if let (Some(node), Some(streams)) = (&self.passthrough, cleanup_streams) {
                node.disconnect_digests(streams.devices, streams.sessions);
            }
        } else if registered.is_ok() {
            self.restore_rejected_account_delete(id, wid, &workspace_admin, &fence)
                .await;
        }
        registered?;
        set_cookie(reply(202, result?), CLEAR)
    }
    async fn revoke(
        &self,
        caller: &Session,
        id: &str,
        client_only: bool,
        call: &Call,
    ) -> Result<Response> {
        let mut tx = self.write(call).await?;
        tx.lock_owner().await?;
        tx.primary(None, Some(caller))
            .await?
            .ok_or(CoreError::Unauthorized)?;
        tx.revoke_session(id, client_only, None, &self.vault)
            .await?;
        self.protected_commit(tx).await?;
        let r = reply(200, json!({"ok":true}));
        if client_only {
            Ok(r)
        } else {
            set_cookie(r, CLEAR)
        }
    }
    pub(super) async fn delete(
        &self,
        l: Locator,
        token: &str,
        ip: Option<IpAddr>,
        call: &Call,
    ) -> Result<Response> {
        if !self.provider.attested() {
            return Err(error(503, "暂时无法注销账号，请稍后重试"));
        }
        if l.issuer != self.provider.base || l.wid == self.network.primary {
            return Err(CoreError::Forbidden);
        }
        let id = Uuid::new_v4();
        let upstream = self
            .bindings
            .legacy
            .prepare_delete(id, l.wid, &l.session, token, call)
            .await?;
        if upstream.subject != l.subject {
            return Err(CoreError::Busy);
        }
        if !provider::scoped(&upstream.cookie) {
            return Err(error(403, "请重新登录后再注销账号"));
        }
        if HeaderValue::from_str(&upstream.csrf).is_err() {
            return Err(CoreError::Busy);
        }
        if self.provider.status(&upstream).await?.subject != l.subject {
            return Err(CoreError::Busy);
        }
        let mut tx = self.write(call).await?;
        tx.lock_owner().await?;
        tx.require_available(l.wid).await?;
        let live = tx
            .legacy(&sha(token.as_bytes()))
            .await?
            .ok_or(CoreError::Busy)?;
        if live.wid != l.wid || live.session != l.session || live.subject != l.subject {
            return Err(CoreError::Busy);
        }
        let fence = tx.fence().clone();
        tx.start_identity_effect(&id.to_string(), "delete", &l.wid.to_string())
            .await?;
        if let Err(e) = tx.commit().await {
            self.unsent(&id.to_string(), None).await?;
            return Err(e);
        }
        if let Err(e) = call.check().and_then(|_| self.fault(13)) {
            self.unsent(&id.to_string(), None).await?;
            return Err(e);
        }
        let (result, rejected) = self.provider.delete(&upstream, ip).await;
        // Once the provider has seen the request, client cancellation is
        // not evidence of failure. Bound persistence and isolation separately.
        let registered = async {
            if result.is_ok() {
                let mut tx = self.store.write(&self.ctx, &fence).await?;
                tx.lock_owner().await?;
                tx.block_subject(&l).await?;
                tx.tombstone(&l).await?;
                tx.finish_identity_effect(&id.to_string(), "done").await?;
                self.protected_commit_as(tx, &id.to_string()).await
            } else {
                self.store
                    .register_result(
                        &self.ctx,
                        &fence,
                        &InteractiveReceipt {
                            id: &id.to_string(),
                            kind: "delete",
                            state: if rejected { "failed" } else { "unknown" },
                            ticket: None,
                        },
                    )
                    .await
            }
        }
        .await;
        let stopped = if !rejected {
            self.hold_after_delete(l.wid, id).await
        } else {
            false
        };
        registered?;
        if result.is_ok() && stopped {
            self.release_wecom_after_confirmed_stop(l.wid, id, &fence)
                .await;
        }
        set_cookie(reply(202, result?), CLEAR)
    }

    async fn hold_after_delete(&self, wid: Uuid, id: Uuid) -> bool {
        self.speech.isolate(wid);
        let cleanup = Call {
            cancel: tokio_util::sync::CancellationToken::new(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(3),
        };
        // A pending deletion is also picked up by maintenance after restart.
        matches!(
            tokio::time::timeout_at(
                cleanup.deadline,
                self.bindings.legacy.quarantine(wid, id, true, &cleanup),
            )
            .await,
            Ok(Ok(()))
        )
    }
    /// For the trusted cutover controller only. Evidence is the upstream
    /// no-deletion confirmation reference. No public route accepts it.
    pub async fn reconcile_not_deleted(
        &self,
        wid: Uuid,
        id: Uuid,
        evidence: &str,
        call: &Call,
    ) -> Result<()> {
        let _guard = self
            .exchange_lock(&format!("delete:{wid}"))
            .await
            .try_lock_owned()
            .map_err(|_| CoreError::Busy)?;
        if evidence.trim().is_empty()
            || self.read().await?.deletion_status(id, wid).await? != "unknown"
        {
            return Err(CoreError::Conflict);
        }
        if self.is_unified() {
            if wid.is_nil() || wid == self.ctx.wid() || wid == self.network.primary {
                return Err(CoreError::Forbidden);
            }
            self.bindings.protection.check(&wid.to_string())?;
            let workspace_admin = self
                .workspace_admin
                .as_ref()
                .ok_or(CoreError::MissingService)?;
            call.check()?;
            let sent = Call {
                deadline: call.deadline,
                cancel: tokio_util::sync::CancellationToken::new(),
            };
            workspace_admin.activate(wid, &sent).await?;
            let mut tx = self.write(&sent).await?;
            tx.release_account_isolation(id, wid, self.network.primary, evidence)
                .await?;
            tx.commit().await?;
            return Ok(());
        }
        self.allow_legacy(wid).await?;
        self.bindings.protection.check(&wid.to_string())?;
        call.check()?;
        let sent = Call {
            deadline: call.deadline,
            cancel: tokio_util::sync::CancellationToken::new(),
        };
        self.bindings
            .legacy
            .quarantine(wid, id, false, &sent)
            .await?;
        let mut tx = self.write(&sent).await?;
        tx.lock_owner().await?;
        tx.release_isolation(id, wid, evidence).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn account(
        &self,
        path: &str,
        data: &Value,
        s: &Active,
        u: &Upstream,
        client: ClientRequest<'_>,
        call: &Call,
    ) -> Result<Response> {
        let payload = match path {
            "/api/account/methods" => json!({}),
            "/api/account/link/start" => {
                let p = &data["provider"];
                if !matches!(p.as_str(), Some("phone" | "apple" | "google")) {
                    return Err(error(400, "请选择绑定方式"));
                }
                let pass = match &data["password"] {
                    Value::Null => None,
                    Value::String(s) if s.is_empty() => None,
                    Value::String(s) if s.encode_utf16().count() <= 4096 => Some(s.as_str()),
                    _ => return Err(error(400, "请输入有效密码")),
                };
                let mut payload = if p == "phone" {
                    let phone =
                        text(&data["phone"], 32).map_err(|_| error(400, "请输入有效的手机号"))?;
                    json!({"provider":p,"phone":phone})
                } else {
                    json!({"provider":p,"redirectUri":format!("{}/api/auth/callback",client.origin),"appReturn":data["appReturn"]==true})
                };
                if let Some(pass) = pass {
                    payload["password"] = json!(pass);
                }
                payload
            }
            "/api/account/link/poll" | "/api/account/link/confirm" => {
                let ticket = data["ticket"]
                    .as_str()
                    .filter(|s| word(s, 43, 43))
                    .ok_or(error(410, "验证已失效，请重试"))?;
                let mut payload = json!({"ticket":ticket});
                if path.ends_with("/confirm")
                    && data["code"].as_str().is_some_and(|s| !s.is_empty())
                {
                    payload["code"] = json!(text(&data["code"], 6)?)
                }
                payload
            }
            _ => return Err(CoreError::NotFound),
        };
        let route = path.replacen("/api/", "/v1/nexbot/", 1);
        if matches!(path, "/api/account/methods" | "/api/account/link/poll") {
            let mut out = self
                .provider
                .action(&route, &payload, Some(u), client.ip)
                .await?;
            if path == "/api/account/methods" && self.signup_email_sha256().is_some() {
                out["canBind"] = json!(false);
                out["available"] = json!([]);
            }
            return Ok(reply(200, out));
        }
        let digest = |kind: &str, value: &str| {
            self.bindings
                .index_key
                .routing_digest(kind, &json!([s.issuer, s.subject, value]).to_string())
        };
        let scope = if let Some(provider) = payload["provider"].as_str() {
            digest("link", provider)
        } else {
            let ticket = digest(
                "link-ticket",
                payload["ticket"].as_str().ok_or(CoreError::Invalid)?,
            );
            self.read().await?.binding_scope(&ticket).await?
        };
        let (id, out, fence) = self
            .send_interactive(
                &route,
                &scope,
                call,
                None,
                self.provider.action(&route, &payload, Some(u), client.ip),
            )
            .await?;
        let ticket = out["ticket"].as_str().map(|v| digest("link-ticket", v));
        self.store
            .register_result(
                &self.ctx,
                &fence,
                &InteractiveReceipt {
                    id: &id,
                    kind: &route,
                    state: "done",
                    ticket: ticket.as_deref(),
                },
            )
            .await?;
        Ok(reply(200, out))
    }
    async fn continue_email(
        &self,
        data: &Value,
        ip: Option<IpAddr>,
        call: &Call,
    ) -> Result<Response> {
        if self.is_forward_migrated() {
            return Err(CoreError::Forbidden);
        }
        let mail = registration_email(data)?;
        let login = || reply(200, json!({"status":"login","email":mail}));
        if let Some(expected_email) = self.signup_email_sha256() {
            if !email_matches_sha256(&mail, expected_email) {
                return Err(CoreError::Forbidden);
            }
            let (_, signup_state) = self.configuration_and_signup_state().await?;
            let state = signup_state.ok_or(CoreError::Forbidden)?;
            if state != SignupState::Reserved {
                return Ok(login());
            }
            return match self
                .external(
                    EMAIL_CONTINUE,
                    &self
                        .bindings
                        .index_key
                        .routing_digest(EMAIL_CONTINUE, &mail),
                    call,
                    None,
                    self.provider
                        .action(EMAIL_CONTINUE, &json!({"email":mail}), None, ip),
                )
                .await
            {
                Ok(next) if next["status"] == "register" => Ok(reply(
                    200,
                    json!({
                        "status":"register",
                        "email":mail,
                        "resendAfterSeconds":next["resendAfterSeconds"]
                    }),
                )),
                Ok(next) if next["status"] == "login" => {
                    Err(error(409, "该邮箱已注册，请直接登录"))
                }
                Ok(_) => Err(error(502, "用户中心返回了无效的邮箱验证结果")),
                Err(CoreError::Identity {
                    code: Some("email_continue_unavailable"),
                    ..
                }) => Err(error(503, "邮箱注册暂未开放")),
                Err(e) => Err(e),
            };
        }
        match self.configuration().await {
            Err(CoreError::Identity { status: 409, .. }) => return Ok(login()),
            Ok(cfg) if !cfg.connected => return Ok(login()),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        match self
            .external(
                EMAIL_CONTINUE,
                &self
                    .bindings
                    .index_key
                    .routing_digest(EMAIL_CONTINUE, &mail),
                call,
                None,
                self.provider
                    .action(EMAIL_CONTINUE, &json!({"email":mail}), None, ip),
            )
            .await
        {
            Ok(next) if next["status"] == "register" => Ok(reply(
                200,
                json!({
                    "status":"register",
                    "email":mail,
                    "resendAfterSeconds":next["resendAfterSeconds"]
                }),
            )),
            Ok(next) if next["status"] == "login" => Ok(login()),
            Ok(_) => Err(error(502, "用户中心返回了无效的邮箱验证结果")),
            Err(CoreError::Identity {
                code: Some("email_continue_unavailable"),
                ..
            }) => Ok(login()),
            Err(e) => Err(e),
        }
    }
    async fn request_registration_code(
        &self,
        mail: &str,
        ip: Option<IpAddr>,
        call: &Call,
    ) -> Result<Value> {
        self.external(
            CODE,
            &self.bindings.index_key.routing_digest(CODE, mail),
            call,
            None,
            self.provider.action(CODE, &json!({"email":mail}), None, ip),
        )
        .await
    }
    async fn persist_signup_confirmation(&self, mail: &str) -> Result<()> {
        // Upstream REGISTER already succeeded. Use an independent short
        // deadline so client cancellation cannot skip persisting `registered`.
        let persist = Call {
            cancel: tokio_util::sync::CancellationToken::new(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(5),
        };
        let committed = async {
            let mut tx = self.write(&persist).await?;
            tx.lock_owner().await?;
            tx.confirm_signup(mail).await?;
            tx.commit().await
        }
        .await;
        if let Err(err) = committed {
            if let Ok(mut read) = self.read().await
                && let Ok(state) = read.signup_state().await
                && matches!(state.as_str(), "registered" | "bound")
            {
                return Ok(());
            }
            return Err(err);
        }
        Ok(())
    }
    async fn register(
        &self,
        path: &str,
        data: &Value,
        config: Provider,
        client: ClientRequest<'_>,
        call: &Call,
    ) -> Result<Response> {
        let mail = registration_email(data)?;
        if let Some(expected_email) = self.signup_email_sha256()
            && !email_matches_sha256(&mail, expected_email)
        {
            return Err(CoreError::Forbidden);
        }
        if path.ends_with("/code") {
            return Ok(reply(
                202,
                self.request_registration_code(&mail, client.ip, call)
                    .await?,
            ));
        }
        let name = match &data["displayName"] {
            Value::Null => default_name("", &mail),
            Value::String(s) if s.trim().is_empty() && !s.chars().any(char::is_control) => {
                default_name("", &mail)
            }
            Value::String(s) if s.encode_utf16().count() > 320 => {
                return Err(error(400, "请输入有效昵称"));
            }
            Value::String(s) if s.chars().any(char::is_control) => {
                return Err(error(400, "昵称不能包含换行或控制字符"));
            }
            Value::String(s) => {
                let name = s.trim();
                if name.chars().count() > 80 {
                    return Err(error(400, "昵称不能超过 80 个字符"));
                }
                name.to_owned()
            }
            _ => return Err(error(400, "请输入有效昵称")),
        };
        let pin = data["code"]
            .as_str()
            .filter(|s| s.encode_utf16().count() <= 32 && !s.chars().any(char::is_control))
            .map(str::trim)
            .filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_digit()))
            .ok_or(error(400, "请输入 6 位验证码"))?;
        let password = data["password"].as_str().unwrap_or_default();
        if password.len() > 128 {
            return Err(error(400, "密码过长，请缩短后重试"));
        }
        if password.chars().count() < 8 {
            return Err(error(400, "密码至少 8 个字符"));
        }
        if data
            .get("passwordConfirm")
            .is_some_and(|v| v.as_str() != Some(password))
        {
            return Err(error(400, "两次输入的密码不一致"));
        }
        let payload = json!({"email":mail,"code":pin,"displayName":name,"password":password});
        let mut confirmed = false;
        let result = self
            .external(
                REGISTER,
                &self.bindings.index_key.routing_digest(REGISTER, &mail),
                call,
                None,
                async {
                    self.provider
                        .action(REGISTER, &payload, None, client.ip)
                        .await?;
                    confirmed = true;
                    Ok(())
                },
            )
            .await;
        // Even if writing the audit acknowledgement failed, the provider
        // already registered the account. Never submit the form a second time.
        if let Err(e) = result
            && !confirmed
        {
            return Err(e);
        }
        if self.signup_email_sha256().is_some() {
            self.persist_signup_confirmation(&mail).await?;
        }
        if data["autoLogin"] != true {
            return Ok(reply(201, json!({"status":"registered"})));
        }
        let result = self
            .auto_login(data, &mail, password, config.version, client, call)
            .await;
        if self.network.unified
            && let Err(
                e @ (CoreError::Identity { status: 409, .. }
                | CoreError::Forbidden
                | CoreError::Busy),
            ) = result
        {
            return Err(e);
        }
        if let Ok(login) = result {
            let mut response = json!(login);
            response["status"] = json!("registered");
            if login.needs_nickname {
                response["needsNickname"] = json!(true);
            }
            return self.cookie(
                reply(201, response),
                &login.token,
                login.expires_at,
                client.origin,
            );
        }
        Ok(reply(
            201,
            json!({"status":"registered","autoLoginFailed":true}),
        ))
    }
}

pub(super) async fn proxy(
    State(state): State<http::AppState>,
    Required(RequestId(id)): Required<RequestId>,
    req: Request,
) -> ResultResponse {
    let call = req
        .extensions()
        .get::<Call>()
        .cloned()
        .or_else(|| {
            req.extensions()
                .get::<http::StreamContext>()
                .map(|s| s.operation())
        })
        .ok_or(CoreError::Internal)?;
    let g = state.service::<Arc<Gateway>>()?;
    g.route(state, req, id, &call).await
}

pub(super) async fn handle(
    State(state): State<http::AppState>,
    Required(call): Required<Call>,
    Required(RequestId(id)): Required<RequestId>,
    req: Request,
) -> ResultResponse {
    let g = state.service::<Arc<Gateway>>()?;
    let peer = req.extensions().get::<Peer>().copied().unwrap_or_default();
    let ip = peer.ip;
    let path = req.uri().path().to_string();
    let path = match path.as_str() {
        "/api/auth/verify" | "/api/auth/continue" if g.network.unified => "/api/auth/respond",
        path => path,
    };
    let origin = req
        .extensions()
        .get::<crate::domains::public_assets::RequestOrigin>()
        .map_or(&g.origin, |s| &s.0);
    let origin = origin.clone();
    let client = ClientRequest {
        ip,
        origin: &origin,
    };
    let remote = !peer.private && !peer.loopback && !origin.starts_with("https:");
    let logout = matches!(path, "/api/auth/logout" | "/api/client/logout");
    if let Ok(token) = auth::selected(req.headers()) {
        auth::reject_stock(token)?;
    }
    let mut bootstrap = None;
    if !g.network.unified
        && g.signup_email_sha256().is_none()
        && !g.is_forward_migrated()
        && peer.loopback
        && matches!(
            path,
            "/api/auth/status" | "/api/auth/start" | "/api/auth/respond"
        )
        && let Some(value) = auth::cookie(req.headers(), "nex-bootstrap")
    {
        let digest = hash(value);
        if g.read().await?.desktop_bootstrap(&digest).await? {
            bootstrap = Some(digest)
        }
    }
    if path == "/api/client/identity" {
        return Ok(g.status(true, None, false).await?);
    }
    if path == "/api/client/login" {
        return Err(error(410, "请使用 NexorAI 账号登录").into());
    }
    if path == "/api/auth/callback" {
        return Ok(g.callback(req.uri(), ip, &call).await?);
    }
    if path == "/api/auth/poll" {
        g.budgets
            .poll
            .take(limits::ip_key(ip), "轮询请求过多，请稍后重试")
            .await?
    }
    if matches!(
        path,
        "/api/auth/start"
            | "/api/auth/respond"
            | "/api/auth/email/continue"
            | "/api/auth/register"
            | "/api/auth/register/code"
            | "/api/auth/refresh"
            | "/api/account/delete"
            | "/api/account/link/start"
            | "/api/account/link/confirm"
    ) {
        let message = match path {
            "/api/auth/email/continue" => "请求过于频繁，请稍后再试",
            "/api/auth/register/code" => "验证码发送太频繁，请稍后再试",
            "/api/auth/register" => "注册尝试过多，请稍后重试",
            _ => "登录尝试过多，请稍后重试",
        };
        g.budgets.login.take(limits::ip_key(ip), message).await?;
    }
    if matches!(
        path,
        "/api/auth/start"
            | "/api/auth/respond"
            | "/api/auth/email/continue"
            | "/api/auth/register"
            | "/api/auth/register/code"
            | "/api/auth/poll"
    ) {
        let reg = path.starts_with("/api/auth/register");
        if remote {
            return Err(error(
                426,
                if reg {
                    "远程账号注册须使用 HTTPS Core 地址"
                } else {
                    "远程账号登录须使用 HTTPS Core 地址"
                },
            )
            .into());
        }
        let data = LegacyJson::<Value>::from_request(req, &state).await?.value;
        if path == "/api/auth/poll"
            && let Some(id) = data["transactionId"].as_str()
        {
            g.budgets.poll_id(id.trim()).await?;
        }
        if path == "/api/auth/email/continue" {
            return Ok(g.continue_email(&data, ip, &call).await?);
        }
        if reg && g.is_forward_migrated() {
            return Err(CoreError::Forbidden.into());
        }
        if path == "/api/auth/start"
            && data["method"] == "sms"
            && (!g.phone_enabled || !g.provider.attested())
        {
            return Err(error(503, "手机号登录暂未开放").into());
        }
        let (config, signup_state) = g.configuration_and_signup_state().await?;
        if let Some(expected_email) = g.signup_email_sha256() {
            let state = signup_state.ok_or(CoreError::Forbidden)?;
            if reg {
                if state != SignupState::Reserved {
                    return Err(error(409, "该邮箱已注册，请直接登录").into());
                }
                let mail = registration_email(&data)?;
                if !email_matches_sha256(&mail, expected_email) {
                    return Err(CoreError::Forbidden.into());
                }
                return Ok(g.register(path, &data, config, client, &call).await?);
            }
            if state == SignupState::Reserved || path.ends_with("/poll") {
                return Err(CoreError::Forbidden.into());
            }
            if path == "/api/auth/start"
                && matches!(data["method"].as_str(), Some("browser" | "apple" | "sms"))
            {
                return Err(error(503, "该登录方式暂未开放").into());
            }
            return Ok(g.login(path, data, config, client, None, &call).await?);
        }
        if !config.connected {
            if reg
                || path.ends_with("/poll")
                || matches!(data["method"].as_str(), Some("browser" | "apple" | "sms"))
            {
                return Err(error(409, "请先在主设备关联账号").into());
            }
            if bootstrap.is_none() {
                return Err(error(403, "账号关联必须由主设备 owner 发起").into());
            }
        }
        return Ok(if reg {
            g.register(path, &data, config, client, &call).await?
        } else {
            g.login(path, data, config, client, bootstrap.as_deref(), &call)
                .await?
        });
    }
    if path == "/api/session" {
        let (parts, body) = req.into_parts();
        let data =
            LegacyJson::<Value>::from_request(Request::from_parts(parts.clone(), body), &state)
                .await?;
        let token = data.value["token"]
            .as_str()
            .ok_or(CoreError::Unauthorized)?;
        auth::reject_stock(token)?;
        if g.signup_email_sha256().is_none()
            && !g.is_forward_migrated()
            && peer.loopback
            && g.read().await?.desktop_bootstrap(&hash(token)).await?
        {
            return Ok(set_cookie(
                reply(200, json!({"authenticated":false,"coreId":g.core_id})),
                &format!(
                    "nex-bootstrap={token}; HttpOnly; SameSite=Strict; Path=/api/; Max-Age=28800"
                ),
            )?);
        }
        match g.resolve_token(token, false, &call).await? {
            Resolved::Main(s, _) => {
                let response = reply(
                    200,
                    json!({
                        "authenticated":true,
                        "protocol":"native-v1",
                        "sessionId":s.session.id,
                        "coreId":g.core_id,
                        "expiresAt":s.expires
                    }),
                );
                return Ok(g.cookie(response, token, s.expires, &origin)?);
            }
            r @ Resolved::Old(_) => {
                let mut out = Request::from_parts(parts, Body::from(data.raw));
                out.headers_mut().remove(header::COOKIE);
                out.headers_mut().remove(header::AUTHORIZATION);
                return Ok(g.network.forward(&r, out, id).await?);
            }
        }
    }
    let account = path.starts_with("/api/account/");
    let delete = path == "/api/account/delete";
    if account && remote {
        return Err(error(
            426,
            if delete {
                "远程账号注销须使用 HTTPS Core 地址"
            } else {
                "远程账号绑定须使用 HTTPS Core 地址"
            },
        )
        .into());
    }
    if delete {
        let (parts, body) = req.into_parts();
        let data =
            LegacyJson::<Value>::from_request(Request::from_parts(parts.clone(), body), &state)
                .await?;
        if data.value["confirm"] != "DELETE" {
            return Err(error(400, "请确认注销").into());
        }
        let token = auth::credential(&parts.headers).map_err(|_| expired())?;
        return match g.resolve_token(token, true, &call).await {
            Ok(Resolved::Old(l)) => Ok(g.delete(l, token, ip, &call).await?),
            Ok(Resolved::Main(..)) => {
                Err(error(403, "这是这台 NexBot 的主账号，不能在这里注销").into())
            }
            Err(CoreError::Unauthorized) => Err(expired().into()),
            Err(e) => Err(e.into()),
        };
    }
    if account && !g.provider.attested() {
        return Err(error(404, "账号绑定暂未开放").into());
    }
    if g.signup_email_sha256().is_some()
        && matches!(
            path,
            "/api/account/link/start" | "/api/account/link/poll" | "/api/account/link/confirm"
        )
    {
        return Err(error(404, "账号绑定暂未开放").into());
    }
    let old = auth::credential(req.headers())
        .unwrap_or_default()
        .to_owned();
    let fresh = delete || path.ends_with("/link/start") || path.ends_with("/link/confirm");
    if logout {
        match g.logout_local(&old, &call).await {
            Ok(()) | Err(CoreError::Unauthorized) => {
                return Ok(set_cookie(reply(200, json!({"ok":true})), CLEAR)?);
            }
            Err(e) => return Err(e.into()),
        }
    }
    let found = g.resolve_token(&old, fresh, &call).await;
    let (s, u) = match found {
        Err(CoreError::Unauthorized) if path == "/api/auth/status" => {
            return Ok(g.status(false, None, bootstrap.is_some()).await?);
        }
        Err(CoreError::Unauthorized) if account || path == "/api/auth/refresh" => {
            return Err(expired().into());
        }
        Err(e) => return Err(e.into()),
        Ok(Resolved::Old(l)) => {
            if path == "/api/clients/revoke" {
                let data = LegacyJson::<Value>::from_request(req, &state).await?;
                let client = text(&data.value["sessionId"], 100)?;
                if client != l.session.id {
                    g.bindings
                        .legacy
                        .prepare_revoke(l.wid, &l.session, &old, client, &call)
                        .await?;
                }
                let mut tx = g.write(&call).await?;
                tx.lock_owner().await?;
                let live = tx
                    .legacy(&sha(old.as_bytes()))
                    .await?
                    .ok_or(CoreError::Busy)?;
                if live.session != l.session || live.wid != l.wid {
                    return Err(CoreError::Busy.into());
                }
                tx.revoke_legacy_client(&l, client).await?;
                g.protected_commit(tx).await?;
                return Ok(reply(200, json!({"ok":true})));
            }
            if path == "/api/auth/refresh" {
                return Ok(g.refresh(Resolved::Old(l), &old, &origin, &call).await?);
            }
            return Ok(g.network.forward(&Resolved::Old(l), req, id).await?);
        }
        Ok(Resolved::Main(s, u)) => (s, u),
    };
    Ok(match path {
        "/api/auth/status" => g.status(false, Some(s), false).await?,
        "/api/auth/refresh" => {
            g.refresh(Resolved::Main(s, u), &old, &origin, &call)
                .await?
        }
        "/api/user/profile" => reply(200, g.read().await?.identity_profile().await?),
        "/api/clients" => {
            let clients = g.read().await?.identity_clients().await?;
            let devices = g
                .bindings
                .devices
                .list(&clients, &s.session.id, &call)
                .await?;
            reply(
                200,
                json!({"sessions":clients,"currentSessionId":s.session.id,"maxSessions":10,"devices":devices}),
            )
        }
        "/api/user/avatar" => g.network.forward(&Resolved::Main(s, u), req, id).await?,
        _ => {
            let data = LegacyJson::<Value>::from_request(req, &state).await?.value;
            match path {
                "/api/clients/invite" => {
                    return Err(error(410, "请在其他设备使用同一账号登录").into());
                }
                "/api/clients/revoke" => {
                    g.revoke(&s.session, text(&data["sessionId"], 100)?, true, &call)
                        .await?
                }
                "/api/user/nickname" => {
                    let mut tx = g.write(&call).await?;
                    let profile = tx.identity_rename(&s.session, &data["nickname"]).await?;
                    tx.commit().await?;
                    reply(200, profile)
                }
                _ => g.account(path, &data, &s, &u, client, &call).await?,
            }
        }
    })
}
