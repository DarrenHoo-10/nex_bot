//! W accepts one request proof from G. It never sees browser credentials.
//! A private return call consumes the nonce in G's durable store. Restarting
//! either service cannot reopen a previously accepted request.
use crate::http::{RequestAuth, Route};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request, request::Parts},
};
use core_domain::{
    CoreError, Result,
    access::{Grant, GrantVerifier, Principal, Session, Verification, WorkspaceContext},
    domains::identity::*,
    ports::{Authorize, Call},
};
use core_store::{Store, WriteTx, postgres::PgStore};
use core_wire::{
    domains::identity::{CHECK, ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
    public::RouteId,
};
use futures_util::future::BoxFuture;
use hyper_util::rt::TokioIo;
use std::sync::OnceLock;
use uuid::Uuid;

mod channels;
use core_domain::domains::finance::internal as channel;
mod directory;
mod services;
pub use directory::{ChangeReceiver, RemoteDirectory};
mod avatar;
mod ports;
pub use avatar::{Avatars, CustomAvatars};
pub use ports::*;
pub const ROUTES: &[Route] = &[
    Route::new("/api/user/avatar", crate::http::Timeout::Normal, || {
        axum::routing::post(avatar::update)
    }),
    Route::new(CHANGES, crate::http::Timeout::Normal, || {
        axum::routing::post(directory::changes)
    })
    .authenticate_only(),
];

pub enum EdgeEndpoint {
    #[cfg(unix)]
    Unix(std::path::PathBuf),
    Loopback(std::net::SocketAddr),
}
pub struct WorkspaceAuth {
    pub store: PgStore,
    pub wid: Uuid,
    pub epoch: u64,
    pub incoming: Key,
    pub outgoing: Key,
    pub endpoint: EdgeEndpoint,
}
fn one<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or(CoreError::Busy)?;
    if values.next().is_some() {
        return Err(CoreError::Busy);
    }
    Ok(value)
}
impl RequestAuth for WorkspaceAuth {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        parts: &'a Parts,
        call: &'a Call,
    ) -> BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async move {
            let h = &parts.headers;
            if h.contains_key("cookie")
                || (h.contains_key("authorization")
                    && !(parts.uri.path().starts_with("/api/ext/v1/")
                        || matches!(
                            parts.uri.path(),
                            "/api/devices/hold-status" | "/dcp/v1/connect"
                        )))
            {
                return Err(CoreError::Busy);
            }
            let proof = Proof::decode(one(h, ENVELOPE)?, one(h, SIGNATURE)?)?;
            let path = parts.uri.path_and_query().ok_or(CoreError::Busy)?.as_str();
            let verify = Check(self, path, OnceLock::new());
            let ctx = verify
                .check(proof.signed(), parts.method.as_str(), route, call)
                .await
                .map_err(private_failure)?;
            // A previously delegated login can never become a native projection,
            // including when an older gateway omits the finance capability.
            if finance_capability_scope(&ctx).is_some() {
                return Err(CoreError::Forbidden);
            }
            if let Some(session) = ctx.session()
                && self
                    .store
                    .read(&ctx)
                    .await?
                    .is_finance_session(&session.id)
                    .await?
            {
                return Err(CoreError::Forbidden);
            }
            if let Some(f) = verify.2.get()
                && !self.store.read(&ctx).await?.projection_current(f).await?
            {
                let fence = ctx.claim(&self.store, call).await?;
                let mut tx = self.store.write(&ctx, &fence).await?;
                if !tx.project_session(f).await? {
                    return Err(CoreError::Busy);
                }
                tx.commit().await?;
            }
            Ok(ctx)
        })
    }
}
fn verified_session(session: &Session, facts: Option<Facts>) -> Result<Facts> {
    let facts = facts.ok_or(CoreError::Busy)?;
    if facts.session != session.id
        || facts.version <= 0
        || facts.version as u64 != session.version
        || facts.revoked.is_some()
        || facts.expires <= now()
    {
        return Err(CoreError::Busy);
    }
    Ok(facts)
}

struct Check<'a>(&'a WorkspaceAuth, &'a str, OnceLock<Facts>);
impl GrantVerifier for Check<'_> {
    async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
        let e = v.envelope;
        let dest = RouteTarget {
            target: Target::Workspace,
            wid: self.0.wid,
        };
        self.0
            .incoming
            .verify(v.signed, e, dest, self.0.epoch, self.1)?;
        let session = e
            .session_id
            .clone()
            .zip(e.session_version)
            .map(|(id, version)| Session { id, version });
        let mut back = envelope(
            dest,
            self.0.epoch,
            e.request_id,
            session.as_ref(),
            format!("POST {CHECK}"),
            CHECK,
        )?;
        let (salt, digest) = e.nonce.split_once('.').ok_or(CoreError::Busy)?;
        let path = self.1.split('?').next().ok_or(CoreError::Forbidden)?;
        if finance_scope(salt)?.is_some()
            || salt.contains("~finance-callback~")
            || matches!(
                path,
                channel::ACCEPT | channel::VERIFY | "/api/agents/finance"
            )
            || path.starts_with("/api/finance/")
        {
            return Err(CoreError::Forbidden);
        }
        back.nonce = format!("{salt}.{}", hash(CHECK));
        back.deadline = e.deadline;
        let (owner, facts) = self.0.confirm(&back).await.map_err(confirmed_failure)?;
        if session.is_some() != matches!(&owner, Principal::User(_)) {
            return Err(CoreError::Busy);
        }
        let mut capabilities = std::collections::BTreeSet::new();
        if let Some(session) = session.as_ref() {
            let f = verified_session(session, facts)?;
            // Authorize checked the method/template and Key::verify matched
            // this signed digest to the exact URI, including the query.
            let (method, _) = e.route.split_once(' ').ok_or(CoreError::Busy)?;
            capabilities.insert(format!("request:{method}:{digest}:{}", e.deadline));
            if salt.ends_with("~native") {
                capabilities.insert("native-bearer".into());
            }
            if f.internal {
                capabilities.insert("internal-account".into());
            }
            self.2.set(f).map_err(|_| CoreError::Busy)?;
        }
        Ok(v.grant(dest, owner, capabilities, self.0.epoch, session))
    }
}
impl WorkspaceAuth {
    /// Revalidate a stream operation or late write with a fresh deadline.
    pub async fn recheck(&self, ctx: &WorkspaceContext, call: &Call) -> Result<()> {
        self.recheck_expiry(ctx, call).await.map(|_| ())
    }
    /// A handshake may use only its own unexpired admission. Its lifetime
    /// still comes from a new live check at G, even with a current projection.
    pub async fn recheck_request(
        &self,
        ctx: &WorkspaceContext,
        method: &str,
        path: &str,
        call: &Call,
    ) -> Result<i64> {
        let prefix = format!("request:{method}:{}:", hash(path));
        let deadline = ctx
            .capabilities()
            .iter()
            .find_map(|c| c.strip_prefix(&prefix)?.parse::<i64>().ok())
            .ok_or(CoreError::Forbidden)?;
        if deadline <= now() {
            return Err(CoreError::Busy);
        }
        let expires = self.recheck_expiry(ctx, call).await?;
        if deadline <= now() {
            return Err(CoreError::Busy);
        }
        Ok(expires)
    }

    async fn recheck_expiry(&self, ctx: &WorkspaceContext, call: &Call) -> Result<i64> {
        call.check()?;
        if ctx.wid() != self.wid || ctx.cut_epoch() != self.epoch {
            return Err(CoreError::Forbidden);
        }
        let session = ctx.session().ok_or(CoreError::Busy)?;
        let target = RouteTarget {
            wid: self.wid,
            target: Target::Workspace,
        };
        let request = envelope(
            target,
            self.epoch,
            ctx.request_id(),
            Some(session),
            format!("POST {CHECK}"),
            CHECK,
        )?;
        if finance_capability_scope(ctx).is_some()
            || self
                .store
                .read(ctx)
                .await?
                .is_finance_session(&session.id)
                .await?
        {
            return Err(CoreError::Forbidden);
        }
        let (owner, facts) = tokio::select! {
            _=call.cancel.cancelled()=>return Err(CoreError::Busy),
            result=tokio::time::timeout_at(call.deadline,self.confirm(&request))=>result.map_err(|_|CoreError::Timeout)??,
        };
        let f = verified_session(session, facts)?;
        if ctx.principal() != &owner {
            return Err(CoreError::Forbidden);
        }
        Ok(f.expires)
    }
    async fn confirm(
        &self,
        back: &core_wire::internal::RouteEnvelope,
    ) -> Result<(Principal, Option<Facts>)> {
        let (raw, sig) = self.outgoing.sign(back)?.encode();
        let request = Request::post(CHECK)
            .header("host", "localhost")
            .header(ENVELOPE, raw)
            .header(SIGNATURE, sig)
            .body(Body::empty())
            .map_err(|_| CoreError::Internal)?;
        parse_check(self.send(request).await?)
    }
    async fn send(&self, request: Request<Body>) -> Result<serde_json::Value> {
        let owner = match &self.endpoint {
            #[cfg(unix)]
            EdgeEndpoint::Unix(path) if path.is_absolute() => {
                check(
                    tokio::net::UnixStream::connect(path)
                        .await
                        .map_err(|_| CoreError::Busy)?,
                    request,
                )
                .await?
            }
            EdgeEndpoint::Loopback(addr) if addr.ip().is_loopback() => {
                check(
                    tokio::net::TcpStream::connect(addr)
                        .await
                        .map_err(|_| CoreError::Busy)?,
                    request,
                )
                .await?
            }
            _ => return Err(CoreError::Busy),
        };
        Ok(owner)
    }
}
fn parse_check(value: serde_json::Value) -> Result<(Principal, Option<Facts>)> {
    if value["owner"] == "local-owner" {
        let facts =
            serde_json::from_value(value["session"].clone()).map_err(|_| CoreError::Busy)?;
        return Ok((Principal::User("local-owner".into()), Some(facts)));
    }
    for (k, f) in [
        ("device", Principal::Device as fn(String) -> Principal),
        ("external", Principal::ExternalBot),
        ("callback", Principal::Callback),
    ] {
        if let Some(id) = value[k].as_str().filter(|s| !s.is_empty()) {
            return Ok((f(id.to_owned()), None));
        }
    }
    Err(CoreError::Busy)
}
// Only an internally constructed delegated request carries this marker.
#[derive(Clone)]
struct DelegationReply;
fn active_reply(raw: &[u8], delegated: bool) -> Result<serde_json::Value> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Ordinary {
        ok: bool,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Proof {
        ok: bool,
        delegated: bool,
        version: u64,
    }
    let object = raw.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{');
    if !delegated {
        if object
            && matches!(
                serde_json::from_slice::<Ordinary>(raw),
                Ok(Ordinary { ok: true })
            )
        {
            return Ok(serde_json::json!({"ok":true}));
        }
        return Err(CoreError::Forbidden);
    }
    if !object {
        return Err(CoreError::Unauthorized);
    }
    let p: Proof = serde_json::from_slice(raw).map_err(|_| CoreError::Unauthorized)?;
    if !p.ok || !p.delegated || p.version == 0 || p.version > i64::MAX as u64 {
        return Err(CoreError::Unauthorized);
    }
    Ok(serde_json::json!({"ok":true,"delegated":true,"version":p.version}))
}
async fn check<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: S,
    request: Request<Body>,
) -> Result<serde_json::Value> {
    let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| CoreError::Busy)?;
    let registry = request.uri().path() == services::REGISTRY;
    let transfer = request.uri().path() == channel::TRANSFER;
    let active = request.uri().path() == channel::ACTIVE;
    let delegated = active && request.extensions().get::<DelegationReply>().is_some();
    let stock = !registry && channel::edge_path(request.uri().path());
    let receive = async move {
        let response = client
            .send_request(request)
            .await
            .map_err(|_| CoreError::Busy)?;
        if stock {
            let status = response.status().as_u16();
            if active && status != 200 {
                return Err(match status {
                    401 => CoreError::Unauthorized,
                    409 => CoreError::Conflict,
                    400 | 403 | 413 | 422 | 201..=299 => CoreError::Forbidden,
                    _ => CoreError::Busy,
                });
            }
            let bytes = to_bytes(Body::new(response.into_body()), 128 * 1024)
                .await
                .map_err(|e| {
                    use std::error::Error;
                    if active
                        && e.source()
                            .is_some_and(|s| s.is::<http_body_util::LengthLimitError>())
                    {
                        CoreError::Forbidden
                    } else {
                        CoreError::Busy
                    }
                })?;
            if active {
                return active_reply(&bytes, delegated);
            }
            let data: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|_| CoreError::Busy)?;
            return match status {
                200 => Ok(data),
                // Only the authenticated G transfer adapter can attest that
                // no CAS was sent. A dropped response remains uncertain.
                _ if transfer && data["code"] == "finance_unsent" => {
                    Err(core_domain::domains::finance::not_sent(CoreError::Busy))
                }
                409 if data["code"] == core_domain::domains::finance::VERSION_CONFLICT => {
                    Err(core_domain::domains::finance::version_conflict())
                }
                401 => Err(CoreError::Unauthorized),
                403 => Err(CoreError::Forbidden),
                409 => Err(CoreError::Conflict),
                _ => Err(CoreError::Busy),
            };
        }
        if registry && !response.status().is_success() {
            return Err(services::registry_error(response).await);
        }
        if !response.status().is_success() {
            return Err(if response.status().as_u16() == 401 {
                CoreError::Unauthorized
            } else {
                CoreError::Busy
            });
        }
        // One verified inventory page may contain 64 escaped pairs of IDs.
        let limit = if registry { 96 * 1024 } else { 4096 };
        let bytes = to_bytes(Body::new(response.into_body()), limit)
            .await
            .map_err(|_| CoreError::Busy)?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| CoreError::Busy)?;
        Ok(value)
    };
    tokio::pin!(receive);
    tokio::select! {r=&mut receive=>r, r=connection=>{r.map_err(|_|CoreError::Busy)?;receive.await}}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn delegated_active_replies_are_strict_before_json_map_decoding() {
        for (raw, accepted) in [
            (r#"{"ok":true,"delegated":true,"version":1}"#, true),
            (r#"{"ok":true}"#, false),
            (
                r#"{"ok":false,"ok":true,"delegated":true,"version":1}"#,
                false,
            ),
            (
                r#"{"ok":true,"delegated":false,"dele\u0067ated":true,"version":1}"#,
                false,
            ),
            (
                r#"{"ok":true,"delegated":true,"version":1,"version":2}"#,
                false,
            ),
            (r#"{"ok":true,"delegated":true,"version":0}"#, false),
            (r#"{"ok":true,"delegated":true,"version":-1}"#, false),
            (r#"{"ok":true,"delegated":true,"version":"1"}"#, false),
            (r#"{"ok":true,"delegated":true,"version":1.0}"#, false),
            (
                r#"{"ok":true,"delegated":true,"version":1,"extra":false}"#,
                false,
            ),
            ("[true,true,1]", false),
        ] {
            let (client, mut server) = tokio::io::duplex(4096);
            let mut request = Request::post(channel::ACTIVE).body(Body::empty()).unwrap();
            request.extensions_mut().insert(DelegationReply);
            let peer = async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0; 1024];
                assert!(server.read(&mut buf).await.unwrap() > 0);
                server.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",raw.len()).as_bytes()).await.unwrap();
            };
            let (result, ()) = tokio::join!(check(client, request), peer);
            if accepted {
                assert_eq!(result.unwrap()["version"], 1);
            } else {
                assert!(matches!(result, Err(CoreError::Unauthorized)));
            }
        }
    }
    #[tokio::test]
    async fn only_a_definite_denial_from_g_is_unauthorized() {
        for (status, body) in [
            (401, "{}"),
            (403, "{}"),
            (404, "{}"),
            (429, "{}"),
            (503, "{}"),
            (200, "invalid"),
            (200, "{}"),
        ] {
            let (client, mut server) = tokio::io::duplex(1024);
            let response = format!(
                "HTTP/1.1 {status} Result\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let peer = async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0; 512];
                assert!(server.read(&mut buf).await.unwrap() > 0);
                server.write_all(response.as_bytes()).await.unwrap();
                server.shutdown().await.unwrap();
            };
            let (result, ()) = tokio::join!(check(client, Request::new(Body::empty())), peer);
            assert_eq!(
                result.and_then(parse_check).err(),
                Some(if status == 401 {
                    CoreError::Unauthorized
                } else {
                    CoreError::Busy
                })
            );
        }
    }

    #[tokio::test]
    async fn registry_error_preserves_typed_expired_and_missing_while_rejecting_untyped_404_and_400()
     {
        use core_domain::domains::wecom::{
            DUPLICATE, EXPIRED, EXPIRED_CODE, MISSING_CODE, expired, invalid,
        };
        let cases = [
            (
                400,
                serde_json::json!({"error": DUPLICATE}).to_string(),
                invalid(DUPLICATE),
            ),
            (
                400,
                serde_json::json!({"error": EXPIRED, "code": EXPIRED_CODE}).to_string(),
                expired(),
            ),
            (
                400,
                serde_json::json!({"error": EXPIRED}).to_string(),
                CoreError::Busy,
            ),
            (
                400,
                serde_json::json!({"error": "other", "code": EXPIRED_CODE}).to_string(),
                CoreError::Busy,
            ),
            (400, "not-json".to_owned(), CoreError::Busy),
            (
                404,
                serde_json::json!({"error": "Not found", "code": MISSING_CODE}).to_string(),
                CoreError::NotFound,
            ),
            (
                404,
                serde_json::json!({"error": "Not found"}).to_string(),
                CoreError::Busy,
            ),
            (404, "<html>not found</html>".to_owned(), CoreError::Busy),
            (403, "{}".to_owned(), CoreError::Forbidden),
            (409, "{}".to_owned(), CoreError::Conflict),
            (503, "{}".to_owned(), CoreError::Busy),
        ];
        for (status, body, expected) in cases {
            let (client, mut server) = tokio::io::duplex(2048);
            let response = format!(
                "HTTP/1.1 {status} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let peer = async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0; 512];
                assert!(server.read(&mut buf).await.unwrap() > 0);
                server.write_all(response.as_bytes()).await.unwrap();
                server.shutdown().await.unwrap();
            };
            let req = Request::post(services::REGISTRY)
                .body(Body::empty())
                .unwrap();
            let (result, ()) = tokio::join!(check(client, req), peer);
            assert_eq!(result.unwrap_err(), expected, "status={status} body={body}");
        }
    }
}
