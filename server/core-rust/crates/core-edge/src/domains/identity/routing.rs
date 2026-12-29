//! Resolve non-user credentials before considering a browser session.
//! Only the owning handler can validate or spend a capability.
use super::*;
use crate::http::LegacyJson;
use axum::response::IntoResponse;
use axum::{
    body::Body,
    extract::FromRequest,
    http::{HeaderMap, Method, header},
};
use core_domain::access::{Principal, Session};
use core_wire::internal::{RouteTarget, Target};
use std::time::Duration;
#[path = "state_profile.rs"]
pub(super) mod state_profile;
fn expired_scan(method: &Method) -> Response {
    use axum::http::StatusCode;
    if !matches!(*method, Method::GET | Method::HEAD) {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [
                (header::ALLOW, "GET, HEAD"),
                (header::CACHE_CONTROL, "no-store"),
            ],
        )
            .into_response();
    }
    (
        StatusCode::GONE,
        [(header::CACHE_CONTROL, "no-store")],
        "二维码已失效，请回到 NexBot 重新生成。",
    )
        .into_response()
}
pub(super) fn unknown(kind: &str, method: &Method) -> ResultResponse {
    match kind {
        "github" | "site" | "cli_image" => Err(CoreError::NotFound.into()),
        "feishu_scan" => Ok(expired_scan(method)),
        "device_pair" => {
            Err(error(404, "配对码无效或已过期，请在 NexBot「设备」里重新生成").into())
        }
        "ext_pair" => Err(error(404, "配对码无效或已过期，请在 NexBot 中重新生成").into()),
        "google_oauth" | "github_oauth" => {
            let provider = if kind == "google_oauth" {
                "gmail"
            } else {
                "github"
            };
            Ok((
                axum::http::StatusCode::BAD_REQUEST,
                [(header::CACHE_CONTROL, "no-store")],
                axum::response::Html(core_domain::domains::connectors::html(provider, false)),
            )
                .into_response())
        }
        _ => Err(CoreError::Unauthorized.into()),
    }
}

fn bearer(h: &HeaderMap) -> Result<&str> {
    let v = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(CoreError::Unauthorized)?;
    Ok(v.strip_prefix("Bearer ").unwrap_or(v))
}
fn query(r: &Request, key: &str) -> Option<String> {
    url::form_urlencoded::parse(r.uri().query().unwrap_or_default().as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}
fn query_count(r: &Request, key: &str) -> usize {
    url::form_urlencoded::parse(r.uri().query().unwrap_or_default().as_bytes())
        .filter(|(k, _)| k == key)
        .count()
}
fn valid_forward_routed_43(value: &str, mode: &core_domain::site::account::RouteMode) -> bool {
    core_domain::site::account::strip_routed_for_mode(value, mode).is_some_and(|raw| {
        raw.len() == 43
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}
pub(super) fn classify_for_mode(
    r: &Request,
    mode: &core_domain::site::account::RouteMode,
) -> Result<Option<(&'static str, String)>> {
    let p = r.uri().path();
    let method = r.method();
    let read = matches!(*method, Method::GET | Method::HEAD);
    let forward = matches!(
        mode,
        core_domain::site::account::RouteMode::ForwardMigrated(_)
    );
    let found = if let Some(id) = p.strip_prefix("/hooks/github/") {
        if method != Method::POST
            || id.len() != 36
            || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
            || (forward && !core_domain::site::account::is_forward_monitor_id(id))
        {
            return Err(CoreError::NotFound);
        }
        ("github", id.to_owned())
    } else if let Some(token) = p.strip_prefix("/feishu/s/") {
        if !read || !core_domain::domains::feishu::valid_token_for_mode(token, mode) {
            return Err(CoreError::NotFound);
        }
        ("feishu_scan", token.to_owned())
    } else if matches!(
        p,
        "/api/connectors/oauth/google/callback" | "/api/connectors/oauth/github/callback"
    ) {
        if method != Method::GET {
            return Err(CoreError::NotFound);
        }
        (
            if p.contains("/google/") {
                "google_oauth"
            } else {
                "github_oauth"
            },
            query(r, "state").unwrap_or_default(),
        )
    } else if let Some(file) = p.strip_prefix("/api/cli-agents/images/")
        && read
        && query_count(r, "ticket") > 0
    {
        if query_count(r, "ticket") != 1 || Uuid::parse_str(file).is_err() || file.len() != 36 {
            return Err(CoreError::NotFound);
        }
        ("cli_image", file.to_owned())
    } else if let Some(site) = p.strip_prefix("/api/cli-agents/site/")
        && read
    {
        let token = site.split('/').next().unwrap_or_default();
        if forward && !valid_forward_routed_43(token, mode) {
            return Err(CoreError::NotFound);
        }
        ("site", token.to_owned())
    } else if matches!(p, "/api/devices/hold-status" | "/dcp/v1/connect") {
        if method != Method::GET || (p == "/dcp/v1/connect" && r.uri().query().is_some()) {
            return Err(CoreError::NotFound);
        }
        let token = bearer(r.headers())?;
        if forward && !valid_forward_routed_43(token, mode) {
            return Err(CoreError::Unauthorized);
        }
        ("device", token.into())
    } else if p == "/api/ext/v1/signal" && method == Method::GET {
        let key = r
            .headers()
            .get("x-nexbot-signal-key")
            .and_then(|v| v.to_str().ok())
            .ok_or(CoreError::Unauthorized)?
            .trim();
        let Some(suffix) = key.strip_prefix("nbsig_") else {
            return Err(CoreError::Unauthorized);
        };
        if forward && !valid_forward_routed_43(suffix, mode) {
            return Err(CoreError::Unauthorized);
        }
        ("signal", key.into())
    } else if p.starts_with("/api/ext/v1/") {
        let token = bearer(r.headers())?;
        if forward {
            let Some(suffix) = token.strip_prefix("nbext_") else {
                return Err(CoreError::Unauthorized);
            };
            if !valid_forward_routed_43(suffix, mode) {
                return Err(CoreError::Unauthorized);
            }
        }
        ("ext", token.into())
    } else {
        return Ok(None);
    };
    if (found.1.is_empty() || found.1.len() > 4096)
        && !matches!(found.0, "google_oauth" | "github_oauth" | "site")
    {
        return Err(CoreError::Unauthorized);
    }
    Ok(Some(found))
}
fn classify(r: &Request) -> Result<Option<(&'static str, String)>> {
    let mode = core_domain::site::account::route_mode()?;
    classify_for_mode(r, &mode)
}

#[derive(Clone)]
pub(super) enum Check {
    Session {
        session: Session,
        digest: String,
    },
    Resource {
        kind: String,
        digest: String,
        version: i64,
    },
}
#[derive(Clone)]
pub(super) struct Lifetime {
    pub connection: http::StreamContext,
    pub gateway: Arc<Gateway>,
    pub destination: RouteTarget,
    pub check: Check,
}
impl Lifetime {
    pub async fn expired(&self) {
        let mut busy = false;
        loop {
            tokio::select! {
            _=self.connection.cancelled()=>return,
            _=tokio::time::sleep(if busy {Duration::from_millis(200)}else{Duration::from_secs(5)})=>{}
            }
            let call = self.connection.operation();
            let verify = async {
                match &self.check {
                    Check::Resource {
                        kind,
                        digest,
                        version,
                    } => {
                        let resource = self.gateway.lookup_resource(kind, digest).await?;
                        if resource.version != *version || resource.destination != self.destination
                        {
                            return Err(CoreError::Unauthorized);
                        }
                    }
                    Check::Session { session, digest } => {
                        self.gateway.bindings.protection.check(digest)?;
                        if self.destination.target == Target::Workspace {
                            let account =
                                self.gateway.network.unified.then_some(self.destination.wid);
                            let live = self.gateway.live_session(account, session).await?;
                            self.gateway
                                .verify_scoped(account, live, false, &call)
                                .await?;
                        } else {
                            let bytes = unhex(digest)?;
                            let live = self
                                .gateway
                                .read()
                                .await?
                                .legacy(&bytes)
                                .await?
                                .ok_or(CoreError::Unauthorized)?;
                            if live.session != *session || live.wid != self.destination.wid {
                                return Err(CoreError::Unauthorized);
                            }
                            self.gateway.admit_legacy(live.wid).await?;
                        }
                    }
                }
                Ok(())
            };
            tokio::select! {
            _=self.connection.cancelled()=>return,
            result=tokio::time::timeout_at(call.deadline,verify)=>match result {
                Ok(Ok(()))=>busy=false,
                Ok(Err(CoreError::Busy)) if !busy=>busy=true,
                _=>return,
            }
            }
        }
    }
}
// The public wildcard also covers routes removed from the gateway registry.
// Only the two canonical compatibility reads may reach W. N must not expose
// its old channel directory or subscription records through these paths.
fn compatibility_read(method: &Method, path: &str) -> Result<bool> {
    if *method == Method::GET
        && matches!(path, "/api/feishu/accounts" | "/api/feishu/subscriptions")
    {
        return Ok(true);
    }
    let decoded = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
    let lower = decoded.to_ascii_lowercase();
    for prefix in [
        "/api/finance",
        "/api/agents/finance",
        "/api/feishu/accounts",
        "/api/feishu/subscriptions",
    ] {
        if lower == prefix
            || lower
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
        {
            return Err(CoreError::NotFound);
        }
    }
    Ok(false)
}

fn valid_proxy_path(path: &str) -> bool {
    (path.starts_with("/api/")
        || path.starts_with("/feishu/s/")
        || path.starts_with("/hooks/github/")
        || path == "/dcp/v1/connect")
        && !path.contains("//")
        && !path.contains('\\')
        && !path.split('/').any(|s| matches!(s, "." | ".."))
        && !path.to_ascii_lowercase().contains("%2e")
}

/// Match the 5 public WeCom business routes (`/api/wecom` and
/// `/api/wecom/{save,bind/start,toggle,delete}`) including case/percent-encoding
/// and trailing-slash aliases without rewriting the forwarded request URI.
/// Returns `Err(CoreError::Invalid)` if a decoded WeCom-prefixed path hides
/// traversal or control/backslash characters so malformed requests keep their
/// stricter 400 rejection instead of 503.
fn check_wecom_business_route(path: &str) -> Result<bool> {
    let Ok(decoded) = percent_encoding::percent_decode_str(path).decode_utf8() else {
        return Ok(false);
    };
    let lower = decoded.to_ascii_lowercase();
    if lower != "/api/wecom" && !lower.starts_with("/api/wecom/") {
        return Ok(false);
    }
    if decoded.contains("//")
        || decoded.contains('\\')
        || decoded.contains('\0')
        || decoded.split('/').any(|s| matches!(s, "." | ".."))
    {
        return Err(CoreError::Invalid);
    }
    let trimmed = lower.trim_end_matches('/');
    Ok(matches!(
        trimmed,
        "/api/wecom"
            | "/api/wecom/save"
            | "/api/wecom/bind/start"
            | "/api/wecom/toggle"
            | "/api/wecom/delete"
    ))
}

fn unhex(s: &str) -> Result<Vec<u8>> {
    if !s.is_ascii() || s.len() != 64 {
        return Err(CoreError::Invalid);
    }
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| CoreError::Invalid))
        .collect()
}
impl Gateway {
    /// Callers publish a digest only after ownership is known. Short codes
    /// use a keyed index specific to their distinct pairing namespaces.
    pub fn resource_digest(&self, kind: &str, value: &str) -> Result<String> {
        if value.is_empty() || value.len() > 4096 {
            return Err(CoreError::Invalid);
        }
        if matches!(kind, "ext_pair" | "device_pair") {
            let normalized: String = value
                .to_uppercase()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(32)
                .collect();
            if normalized.is_empty() {
                return Err(CoreError::Invalid);
            }
            return Ok(self
                .bindings
                .index_key
                .routing_digest(kind, &hash(&normalized)));
        }
        Ok(hash(value))
    }
    pub(super) async fn lookup_resource(&self, kind: &str, digest: &str) -> Result<Resource> {
        if self.network.unified {
            let resolved = self
                .read()
                .await?
                .lookup_account_resource(kind, digest)
                .await?
                .ok_or(CoreError::Unauthorized)?;
            unified::admit(resolved.state)?;
            self.bindings
                .protection
                .check(&resolved.account_wid.to_string())?;
            return Ok(resolved.resource);
        }
        let r = self.read().await?.resource_route(kind, digest).await?;
        let d = r.destination;
        if d.target == Target::Legacy {
            self.admit_legacy(d.wid).await?;
        } else if d != self.network.main() {
            return Err(CoreError::Forbidden);
        }
        self.bindings.protection.check(&d.wid.to_string())?;
        Ok(r)
    }
    pub(super) async fn resource_principal(
        &self,
        dest: RouteTarget,
        nonce: &str,
    ) -> Result<Principal> {
        let salt = nonce.split_once('.').ok_or(CoreError::Unauthorized)?.0;
        let mut fields = salt.split('~').skip(1);
        let kind = fields.next().ok_or(CoreError::Unauthorized)?;
        let digest = fields.next().ok_or(CoreError::Unauthorized)?;
        let version = fields
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(CoreError::Unauthorized)?;
        if fields.next().is_some() || unhex(digest).is_err() {
            return Err(CoreError::Unauthorized);
        }
        let r = self.lookup_resource(kind, digest).await?;
        if r.destination != dest || r.version != version {
            return Err(CoreError::Unauthorized);
        }
        Ok(match kind {
            "device" => Principal::Device(r.principal),
            "ext" | "signal" => Principal::ExternalBot(r.principal),
            _ => Principal::Callback(r.principal),
        })
    }
    pub(super) async fn route(
        self: &Arc<Self>,
        state: http::AppState,
        mut req: Request,
        id: Uuid,
        call: &Call,
    ) -> ResultResponse {
        if self.network.unified {
            return self.route_account(state, req, id, call).await;
        }
        if let Ok(token) = auth::selected(req.headers()) {
            auth::reject_stock(token)?;
        }
        let path = req.uri().path().to_owned();
        let compatibility_list = compatibility_read(req.method(), &path)?;
        if path.starts_with("/hooks/github/") && req.method() == Method::POST {
            let (parts, body) = req.into_parts();
            // The signature covers the exact bytes, never a re-serialized JSON value.
            let bytes = axum::body::to_bytes(body, 256_000)
                .await
                .map_err(|_| CoreError::TooLarge)?;
            req = Request::from_parts(parts, Body::from(bytes));
        }
        let resource = if req.method() == Method::POST
            && matches!(path.as_str(), "/api/devices/claim" | "/api/ext/v1/pair")
        {
            if path == "/api/devices/claim"
                && req
                    .headers()
                    .get_all("sec-fetch-site")
                    .iter()
                    .any(|h| h.as_bytes().eq_ignore_ascii_case(b"cross-site"))
            {
                return Err(CoreError::Forbidden.into());
            }
            let peer = req.extensions().get::<Peer>().copied().unwrap_or_default();
            self.budgets
                .login
                .take(limits::ip_key(peer.ip), "登录尝试过多，请稍后重试")
                .await?;
            let (parts, body) = req.into_parts();
            let data =
                LegacyJson::<Value>::from_request(Request::from_parts(parts.clone(), body), &state)
                    .await?;
            req = Request::from_parts(parts, Body::from(data.raw));
            Some((
                if path == "/api/devices/claim" {
                    "device_pair"
                } else {
                    "ext_pair"
                },
                data.value["code"].as_str().unwrap_or_default().to_owned(),
            ))
        } else {
            match classify(&req) {
                Err(_) if path.starts_with("/feishu/s/") => return Ok(expired_scan(req.method())),
                other => other?,
            }
        };
        let (target, check) = if let Some((kind, value)) = resource {
            if self.is_forward_migrated() && matches!(kind, "device_pair" | "ext_pair") {
                let normalized: String = value
                    .to_uppercase()
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .take(32)
                    .collect();
                if !normalized.starts_with("NXF1") {
                    return unknown(kind, req.method());
                }
            }
            let Ok(digest) = self.resource_digest(kind, &value) else {
                return unknown(kind, req.method());
            };
            let r = match self.lookup_resource(kind, &digest).await {
                Err(CoreError::Unauthorized | CoreError::NotFound) => {
                    return unknown(kind, req.method());
                }
                other => other?,
            };
            (
                r.destination,
                Check::Resource {
                    kind: kind.into(),
                    digest,
                    version: r.version,
                },
            )
        } else {
            let token = auth::credential(req.headers())?;
            let identity = self.resolve_token(token, false, call).await?;
            (
                identity.target(self.network.primary),
                Check::Session {
                    session: identity.session().clone(),
                    digest: hash(token),
                },
            )
        };
        if !valid_proxy_path(&path) {
            return Err(CoreError::Invalid.into());
        }
        if compatibility_list && target.target == Target::Legacy {
            return Ok(reply(200, json!([])));
        }
        if check_wecom_business_route(&path)? {
            self.wecom_readiness.check()?;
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
            req.method() == Method::GET && path == "/api/state" && target == self.network.main();
        let response = self.network.route(target, &check, req, id).await?;
        if state_profile {
            return Ok(state_profile::attach(self, &check, response).await?);
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: Method, uri: &str) -> Request {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap()
    }

    #[test]
    fn classifies_canary_and_legacy_resource_clues_without_cookies() {
        let scan_raw = "0123456789abcdefABCDEF";
        assert_eq!(
            classify(&req(Method::GET, &format!("/feishu/s/{scan_raw}"))).unwrap(),
            Some(("feishu_scan", scan_raw.into()))
        );
        let scan_canary = format!("nxc1_{scan_raw}");
        let scan_res = classify(&req(Method::GET, &format!("/feishu/s/{scan_canary}")));
        if cfg!(feature = "account-canary") {
            assert_eq!(scan_res.unwrap(), Some(("feishu_scan", scan_canary)));
        } else {
            assert!(scan_res.is_err());
        }
        assert!(classify(&req(Method::POST, &format!("/feishu/s/{scan_raw}"))).is_err());

        let site_token = format!("nxc1_{}", "a".repeat(43));
        assert_eq!(
            classify(&req(
                Method::GET,
                &format!("/api/cli-agents/site/{site_token}/index.html")
            ))
            .unwrap(),
            Some(("site", site_token.clone()))
        );
        assert_eq!(
            classify(&req(
                Method::POST,
                &format!("/api/cli-agents/site/{site_token}/index.html")
            ))
            .unwrap(),
            None
        );

        let id = "12345678-abcd-4123-9521-123456789abc";
        let ticket = format!("01799999999999.{}", "a".repeat(64));
        assert_eq!(
            classify(&req(
                Method::GET,
                &format!("/api/cli-agents/images/{id}?ticket={ticket}")
            ))
            .unwrap(),
            Some(("cli_image", id.into()))
        );
        assert_eq!(
            classify(&req(Method::GET, &format!("/api/cli-agents/images/{id}"))).unwrap(),
            None
        );
        assert!(
            classify(&req(
                Method::GET,
                &format!("/api/cli-agents/images/{id}?ticket={ticket}&ticket={ticket}")
            ))
            .is_err()
        );
    }

    #[test]
    fn forward_mode_strictly_enforces_nxf1_markers_for_resources_devices_and_hooks() {
        let fwd = core_domain::site::account::RouteMode::ForwardMigrated("a".repeat(64));
        let raw43 = "0123456789abcdefABCDEF0123456789abcdefABCDE";
        let raw22 = "0123456789abcdefABCDEF";
        let f1_43 = format!("nxf1_{raw43}");
        let f1_22 = format!("nxf1_{raw22}");

        // Feishu scan token: accepts nxf1_<22>, rejects unprefixed/nxc1/nxc2.
        assert_eq!(
            classify_for_mode(&req(Method::GET, &format!("/feishu/s/{f1_22}")), &fwd).unwrap(),
            Some(("feishu_scan", f1_22.clone()))
        );
        assert!(classify_for_mode(&req(Method::GET, &format!("/feishu/s/{raw22}")), &fwd).is_err());
        assert!(
            classify_for_mode(&req(Method::GET, &format!("/feishu/s/nxc1_{raw22}")), &fwd).is_err()
        );

        // Site token: accepts nxf1_<43>, rejects unprefixed/nxc1/nxc2.
        assert_eq!(
            classify_for_mode(
                &req(
                    Method::GET,
                    &format!("/api/cli-agents/site/{f1_43}/index.html")
                ),
                &fwd
            )
            .unwrap(),
            Some(("site", f1_43.clone()))
        );
        assert!(
            classify_for_mode(
                &req(
                    Method::GET,
                    &format!("/api/cli-agents/site/{raw43}/index.html")
                ),
                &fwd
            )
            .is_err()
        );
        assert!(
            classify_for_mode(
                &req(
                    Method::GET,
                    &format!("/api/cli-agents/site/nxc1_{raw43}/index.html")
                ),
                &fwd
            )
            .is_err()
        );

        // GitHub monitor hook: accepts group-3 `c` RFC4122 UUID, rejects v4/v8/bNNN.
        let hook_c = "12345678-9abc-cdef-9123-456789abcdef";
        let hook_v4 = "12345678-9abc-4def-9123-456789abcdef";
        let hook_b = "12345678-9abc-b001-9123-456789abcdef";
        assert_eq!(
            classify_for_mode(&req(Method::POST, &format!("/hooks/github/{hook_c}")), &fwd)
                .unwrap(),
            Some(("github", hook_c.into()))
        );
        assert!(
            classify_for_mode(
                &req(Method::POST, &format!("/hooks/github/{hook_v4}")),
                &fwd
            )
            .is_err()
        );
        assert!(
            classify_for_mode(&req(Method::POST, &format!("/hooks/github/{hook_b}")), &fwd)
                .is_err()
        );

        // Device bearer token: accepts nxf1_<43>, strictly rejects unmarked legacy/nxc1/nxc2 tokens.
        let with_auth = |uri: &str, auth: &str| {
            Request::builder()
                .method(Method::GET)
                .uri(uri)
                .header(header::AUTHORIZATION, auth)
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(
            classify_for_mode(
                &with_auth("/dcp/v1/connect", &format!("Bearer {f1_43}")),
                &fwd
            )
            .unwrap(),
            Some(("device", f1_43.clone()))
        );
        assert!(
            classify_for_mode(
                &with_auth("/dcp/v1/connect", &format!("Bearer {raw43}")),
                &fwd
            )
            .is_err()
        );
        assert!(
            classify_for_mode(
                &with_auth("/api/devices/hold-status", &format!("Bearer nxc1_{raw43}")),
                &fwd
            )
            .is_err()
        );

        // External bot bearer and signal keys: require nbext_nxf1_<43> / nbsig_nxf1_<43>.
        let ext_ok = format!("nbext_{f1_43}");
        assert_eq!(
            classify_for_mode(
                &with_auth("/api/ext/v1/messages", &format!("Bearer {ext_ok}")),
                &fwd
            )
            .unwrap(),
            Some(("ext", ext_ok))
        );
        assert!(
            classify_for_mode(
                &with_auth("/api/ext/v1/messages", &format!("Bearer nbext_{raw43}")),
                &fwd
            )
            .is_err()
        );
        let sig_req = |val: &str| {
            Request::builder()
                .method(Method::GET)
                .uri("/api/ext/v1/signal")
                .header("x-nexbot-signal-key", val)
                .body(Body::empty())
                .unwrap()
        };
        let sig_ok = format!("nbsig_{f1_43}");
        assert_eq!(
            classify_for_mode(&sig_req(&sig_ok), &fwd).unwrap(),
            Some(("signal", sig_ok))
        );
        assert!(classify_for_mode(&sig_req(&format!("nbsig_{raw43}")), &fwd).is_err());
        assert!(classify_for_mode(&sig_req(&format!("nbsig_nxc1_{raw43}")), &fwd).is_err());
    }
}
