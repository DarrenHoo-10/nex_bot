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
mod state_profile;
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
fn unknown(kind: &str, method: &Method) -> ResultResponse {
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
fn classify(r: &Request) -> Result<Option<(&'static str, String)>> {
    let p = r.uri().path();
    let method = r.method();
    let read = matches!(*method, Method::GET | Method::HEAD);
    let found = if let Some(id) = p.strip_prefix("/hooks/github/") {
        if method != Method::POST
            || id.len() != 36
            || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
        {
            return Err(CoreError::NotFound);
        }
        ("github", id.to_owned())
    } else if let Some(token) = p.strip_prefix("/feishu/s/") {
        if !read || !provider::word(token, 22, 22) {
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
        && query(r, "ticket").is_some()
    {
        if Uuid::parse_str(file).is_err() || file.len() != 36 {
            return Err(CoreError::NotFound);
        }
        ("cli_image", file.to_owned())
    } else if let Some(site) = p.strip_prefix("/api/cli-agents/site/")
        && read
    {
        (
            "site",
            site.split('/').next().unwrap_or_default().to_owned(),
        )
    } else if matches!(p, "/api/devices/hold-status" | "/dcp/v1/connect") {
        if method != Method::GET || (p == "/dcp/v1/connect" && r.uri().query().is_some()) {
            return Err(CoreError::NotFound);
        }
        ("device", bearer(r.headers())?.into())
    } else if p == "/api/ext/v1/signal" && method == Method::GET {
        let key = r
            .headers()
            .get("x-nexbot-signal-key")
            .and_then(|v| v.to_str().ok())
            .ok_or(CoreError::Unauthorized)?
            .trim();
        if !key.starts_with("nbsig_") {
            return Err(CoreError::Unauthorized);
        }
        ("signal", key.into())
    } else if p.starts_with("/api/ext/v1/") {
        ("ext", bearer(r.headers())?.into())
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

#[derive(Clone)]
pub(super) enum Check {
    Finance {
        session: Session,
        scope: String,
    },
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
                    Check::Finance { .. } => return Err(CoreError::Forbidden),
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
                            let live = self
                                .gateway
                                .read()
                                .await?
                                .primary(None, Some(session))
                                .await?
                                .ok_or(CoreError::Unauthorized)?;
                            self.gateway.verify_user(live, false, &call).await?;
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
    pub(super) async fn resource_principal(&self, nonce: &str) -> Result<Principal> {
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
        if r.destination != self.network.main() || r.version != version {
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
        if let Ok(token) = auth::selected(req.headers())
            && token.starts_with("stock_")
        {
            if token.len() > 200 {
                return Err(CoreError::Unauthorized.into());
            }
            let selected = zeroize::Zeroizing::new(token.to_owned());
            return self.finance_proxy(&state, selected, req, id).await;
        }
        let path = req.uri().path().to_owned();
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
