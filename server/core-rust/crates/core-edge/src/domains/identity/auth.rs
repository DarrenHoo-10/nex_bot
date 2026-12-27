use super::*;
use axum::http::{HeaderMap, request::Parts};
use core_domain::{
    access::{Grant, GrantVerifier, Principal, Session, Verification, WorkspaceContext},
    ports::{Authorize, CredentialKind, CredentialRef, Directory},
};
use core_wire::{
    domains::identity::{CHECK, COLLECTOR_OWNER, CollectorOwner, ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
    public::RouteId,
};
use futures_util::future::BoxFuture;
use std::{collections::BTreeSet, time::Instant};

pub enum Resolved {
    Main(Active, Box<Upstream>),
    Old(Locator),
}
impl Resolved {
    pub fn session(&self) -> &Session {
        match self {
            Self::Main(s, _) => &s.session,
            Self::Old(l) => &l.session,
        }
    }
    pub fn target(&self, primary: Uuid) -> RouteTarget {
        match self {
            Self::Main(..) => RouteTarget {
                target: Target::Workspace,
                wid: primary,
            },
            Self::Old(l) => RouteTarget {
                target: Target::Legacy,
                wid: l.wid,
            },
        }
    }
}
pub fn credential(headers: &HeaderMap) -> Result<&str> {
    // IncomingMessage keeps the first Authorization, including an empty
    // value. Only the absence of that field enables Cookie selection.
    let selected = if let Some(v) = headers.get("authorization") {
        let raw = std::str::from_utf8(v.as_bytes()).map_err(|_| CoreError::Unauthorized)?;
        let raw = raw.trim_matches([' ', '\t']);
        raw.strip_prefix("Bearer ").unwrap_or(raw)
    } else {
        cookie(headers, "nex").ok_or(CoreError::Unauthorized)?
    };
    if selected.is_empty() || selected.encode_utf16().count() > 200 {
        return Err(CoreError::Unauthorized);
    }
    Ok(selected)
}
pub(super) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    for h in headers.get_all("cookie") {
        for pair in h.as_bytes().split(|&b| b == b';') {
            let Ok(s) = std::str::from_utf8(pair) else {
                continue;
            };
            if let Some((k, v)) = s.trim().split_once('=')
                && k == name
            {
                return Some(v);
            }
        }
    }
    None
}
impl Gateway {
    pub async fn write(&self, call: &Call) -> Result<PgWrite> {
        let f = self.ctx.claim(&self.store, call).await?;
        self.store.write(&self.ctx, &f).await
    }
    pub async fn read(&self) -> Result<PgRead> {
        self.store.read(&self.ctx).await
    }
    pub async fn resolve_token(&self, token: &str, fresh: bool, call: &Call) -> Result<Resolved> {
        call.check()?;
        if token.is_empty() || token.encode_utf16().count() > 200 {
            return Err(CoreError::Unauthorized);
        }
        let bytes = sha(token.as_bytes());
        self.bindings.protection.check(&hex(&bytes))?;
        let (primary, legacy) = self.lookup_session(&bytes, call).await?;
        match (primary, legacy) {
            (Some(s), None) => self.verify_user(s, fresh, call).await,
            (None, Some(l)) => {
                self.admit_legacy(l.wid).await?;
                Ok(Resolved::Old(l))
            }
            (None, None) => Err(CoreError::Unauthorized),
            (Some(_), Some(_)) => Err(CoreError::Busy),
        }
    }
    pub(super) async fn remember(&self, id: &str, version: u64) {
        let mut cache = self.checked.lock().await;
        cache.retain(|_, (_, _, m)| m.elapsed().as_secs() < 60);
        cache.insert(id.to_owned(), (version, now(), Instant::now()));
    }
    pub(super) async fn cached(&self, id: &str, version: u64) -> bool {
        self.checked.lock().await.get(id).is_some_and(|(v, t, m)| {
            *v == version && (0..60_000).contains(&(now() - t)) && m.elapsed().as_secs() < 60
        })
    }
    pub(super) async fn verify_user(
        &self,
        s: Active,
        fresh: bool,
        call: &Call,
    ) -> Result<Resolved> {
        if s.issuer != self.provider.base {
            return Err(CoreError::Busy);
        }
        let upstream: Upstream = self.vault.open(&s.cipher).map_err(|_| CoreError::Busy)?;
        if s.subject != upstream.subject {
            return Err(CoreError::Busy);
        }
        if upstream.expires_at <= now() {
            return Err(CoreError::Unauthorized);
        }
        let id = &s.session.id;
        // Only the remote check is cached. The database predicate, including
        // revocation, is mandatory on every request and again at W admission.
        let cached = !fresh && self.cached(id, s.session.version).await;
        let mut seen = s.name.as_ref().is_some_and(|s| !s.is_empty())
            && s.last_seen.is_some_and(|t| t < now() - 60_000);
        if !cached {
            let key = format!("{}:{}", id, s.session.version);
            let cell = flight(&self.checking, &key).await;
            cell.get_or_init(|| async {
                if !fresh && self.cached(id, s.session.version).await {
                    return Ok(());
                }
                let verified = self.provider.status(&upstream).await;
                let user = match verified {
                    Ok(u) if u.subject == upstream.subject => u,
                    Err(CoreError::Identity { status: 401, .. }) => {
                        let mut tx = self.write(call).await?;
                        tx.lock_owner().await?;
                        if tx.primary(None, Some(&s.session)).await?.is_some() {
                            tx.revoke_session(id, false, None, &self.vault).await?;
                            self.protected_commit(tx).await?;
                        }
                        return Err(CoreError::Unauthorized);
                    }
                    _ => return Err(CoreError::Busy),
                };
                let mut tx = self.write(call).await?;
                tx.checked_session(&s.session, user.is_internal).await?;
                if seen {
                    tx.seen(id).await?;
                }
                tx.commit().await?;
                self.remember(id, s.session.version).await;
                Ok(())
            })
            .await
            .clone()?;
            seen = false;
        }
        if seen {
            let mut tx = self.write(call).await?;
            tx.seen(id).await?;
            tx.commit().await?;
        }
        if !cached || seen {
            let live = self
                .read()
                .await?
                .primary(None, Some(&s.session))
                .await?
                .ok_or(CoreError::Unauthorized)?;
            self.bindings.protection.check(&live.digest)?;
            return Ok(Resolved::Main(live, Box::new(upstream)));
        }
        Ok(Resolved::Main(s, Box::new(upstream)))
    }
}
impl Directory for Gateway {
    async fn resolve(&self, c: &CredentialRef, call: &Call) -> Result<RouteTarget> {
        call.check()?;
        if c.kind != CredentialKind::Session {
            let kind = match c.kind {
                CredentialKind::Device => "device",
                CredentialKind::DevicePair => "device_pair",
                CredentialKind::ExternalBot => "ext",
                CredentialKind::ExternalPair => "ext_pair",
                CredentialKind::Signal => "signal",
                // OAuth, callbacks and tickets need a more specific namespace.
                _ => return Err(CoreError::Unauthorized),
            };
            return Ok(self
                .lookup_resource(kind, &hex(&c.digest))
                .await?
                .destination);
        }
        self.bindings.protection.check(&hex(&c.digest))?;
        match self.lookup_session(&c.digest, call).await? {
            (Some(_), None) => Ok(self.network.main()),
            (None, Some(l)) => {
                self.admit_legacy(l.wid).await?;
                Ok(RouteTarget {
                    wid: l.wid,
                    target: Target::Legacy,
                })
            }
            (None, None) => Err(CoreError::Unauthorized),
            (Some(_), Some(_)) => Err(CoreError::Busy),
        }
    }
}

/// The public process has a separate PG scope. Never use the target wid
/// as an edge SQL context. This verifier is local and consumes no HTTP input.
struct Local<'a> {
    key: &'a Key,
    scope: RouteTarget,
    epoch: u64,
    principal: Principal,
    session: Option<Session>,
    capabilities: BTreeSet<String>,
}
impl GrantVerifier for Local<'_> {
    async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
        self.key
            .verify(v.signed, v.envelope, self.scope, self.epoch, "/local")?;
        Ok(v.grant(
            self.scope,
            self.principal.clone(),
            self.capabilities.clone(),
            self.epoch,
            self.session.clone(),
        ))
    }
}
async fn local(
    wid: Uuid,
    epoch: u64,
    id: Uuid,
    principal: Principal,
    session: Option<Session>,
    capabilities: BTreeSet<String>,
    call: &Call,
) -> Result<WorkspaceContext> {
    let scope = RouteTarget {
        wid,
        target: Target::Workspace,
    };
    let key = Key::new(&random::<32>()?)?;
    let p = key.sign(&envelope(
        scope,
        epoch,
        id,
        session.as_ref(),
        "LOCAL /local".into(),
        "/local",
    )?)?;
    Local {
        key: &key,
        scope,
        epoch,
        principal,
        session,
        capabilities,
    }
    .check(p.signed(), "LOCAL", RouteId("/local"), call)
    .await
}
pub async fn job_context(wid: Uuid, epoch: u64, call: &Call) -> Result<WorkspaceContext> {
    local(
        wid,
        epoch,
        Uuid::new_v4(),
        Principal::Job("identity".into()),
        None,
        BTreeSet::new(),
        call,
    )
    .await
}
pub struct PublicAuth(pub Arc<Gateway>);
impl http::RequestAuth for PublicAuth {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        p: &'a Parts,
        call: &'a Call,
    ) -> BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async move {
            let g = &self.0;
            let resolved = g
                .resolve_token(credential(&p.headers)?, false, call)
                .await?;
            // Legacy routing is not permission to run an edge-local user action.
            if matches!(resolved, Resolved::Old(_)) {
                return Err(if route.0 == "/api/{*path}" {
                    CoreError::NotFound
                } else {
                    CoreError::Forbidden
                });
            }
            let id = p
                .extensions
                .get::<http::RequestId>()
                .ok_or(CoreError::Internal)?
                .0;
            main_session(g, id, resolved.session(), call).await
        })
    }
}

async fn main_session(
    g: &Gateway,
    id: Uuid,
    session: &Session,
    call: &Call,
) -> Result<WorkspaceContext> {
    local(
        g.ctx.wid(),
        g.ctx.cut_epoch(),
        id,
        Principal::User("local-owner".into()),
        Some(session.clone()),
        BTreeSet::new(),
        call,
    )
    .await
}

/// Resolve the login once, before consuming OnUpgrade. Only a primary
/// account can receive an edge user context. N uses the ordinary D02 proxy.
#[cfg(feature = "local-compose")]
pub(crate) async fn speech(
    State(state): State<http::AppState>,
    Required(RequestId(id)): Required<RequestId>,
    Required(stream): Required<http::StreamContext>,
    mut req: Request,
) -> ResultResponse {
    use crate::domains::dictation;
    use axum::{
        extract::{FromRequestParts, WebSocketUpgrade},
        response::IntoResponse,
    };
    use core_domain::domains::dictation::HANDSHAKE;
    use core_wire::domains::dictation::PATH;
    let g = state.service::<Arc<Gateway>>()?;
    let mut call = stream.operation();
    call.deadline = tokio::time::Instant::now() + HANDSHAKE;
    let token = credential(req.headers())?;
    let resolved = g.resolve_token(token, false, &call).await?;
    if req.method() != "GET"
        || req
            .uri()
            .path_and_query()
            .is_none_or(|x| x.as_str() != PATH)
    {
        return Err(CoreError::NotFound.into());
    }
    match resolved {
        Resolved::Main(active, _) => {
            let ctx = main_session(&g, id, &active.session, &call).await?;
            let (mut parts, _) = req.into_parts();
            let upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
                Ok(ws) => ws,
                Err(e) => return Ok(e.into_response()),
            };
            dictation::open(
                State(state),
                Required(ctx),
                Required(stream),
                parts.uri,
                parts.headers,
                upgrade,
            )
            .await
        }
        Resolved::Old(old) => {
            let gate = state.service::<dictation::Gate>()?;
            dictation::check_origin(gate.proxy.as_ref(), req.headers())?;
            if !proxy::is_ws(req.headers())
                || req.headers().get_all("authorization").iter().count() > 1
            {
                return Err(CoreError::Invalid.into());
            }
            let permit = gate.permits.acquire(
                old.wid,
                &old.session.id,
                id,
                if gate.account_workspaces { 2 } else { 4 },
            )?;
            let target = RouteTarget {
                wid: old.wid,
                target: Target::Legacy,
            };
            let check = routing::Check::Session {
                session: old.session,
                digest: hash(token),
            };
            req.extensions_mut().insert(routing::Lifetime {
                connection: stream,
                gateway: g.as_ref().clone(),
                destination: target,
                check: check.clone(),
                speech: Some(Arc::new(permit)),
            });
            Ok(
                tokio::time::timeout_at(call.deadline, g.network.route(target, &check, req, id))
                    .await
                    .map_err(|_| CoreError::Busy)??,
            )
        }
    }
}
// Only the service endpoints below execute under G's database scope.
// The two existing D02 endpoints use the verified peer scope directly.
fn edge_service(path: &str) -> Result<Option<&'static str>> {
    use crate::domains::{sync_push, wecom};
    match path {
        CHECK | DIRECTORY => Ok(None),
        sync_push::BIND | sync_push::CHECK => Ok(Some("push")),
        wecom::REGISTRY => Ok(Some("wecom")),
        COLLECTOR_OWNER => Ok(Some("collector")),
        _ => Err(CoreError::Busy),
    }
}

fn body_digest<'a>(tag: Option<&'a str>, expected: &str) -> Result<&'a str> {
    let (role, digest) = tag.and_then(|s| s.split_once('~')).ok_or(CoreError::Busy)?;
    if role != expected
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(CoreError::Busy);
    }
    Ok(digest)
}

pub struct InternalAuth(pub Arc<Gateway>);
impl http::RequestAuth for InternalAuth {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        p: &'a Parts,
        call: &'a Call,
    ) -> BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async move {
            let h = &p.headers;
            let service = edge_service(route.0)?;
            if p.method != axum::http::Method::POST
                || p.uri.path_and_query().is_none_or(|v| v.as_str() != route.0)
                || h.contains_key("authorization")
                || h.contains_key("cookie")
            {
                return Err(CoreError::Busy);
            }
            let one = |name: &str| {
                let mut all = h.get_all(name).iter();
                let s = all
                    .next()
                    .and_then(|v| v.to_str().ok())
                    .ok_or(CoreError::Busy)?;
                if all.next().is_some() {
                    return Err(CoreError::Busy);
                }
                Ok(s)
            };
            let proof = Proof::decode(one(ENVELOPE)?, one(SIGNATURE)?)?;
            let peer = self
                .check(proof.signed(), p.method.as_str(), route, call)
                .await
                .map_err(private_failure)?;
            if service.is_none() {
                return Ok(peer);
            }
            // The envelope proves W's identity and epoch. The control tables
            // belong to G, whose own permit can have a different epoch.
            let edge = &self.0.ctx;
            local(
                edge.wid(),
                edge.cut_epoch(),
                peer.request_id(),
                peer.principal().clone(),
                None,
                peer.capabilities().clone(),
                call,
            )
            .await
        })
    }
}
impl GrantVerifier for InternalAuth {
    async fn verify(&self, v: Verification<'_>, call: &Call) -> Result<Grant> {
        let g = &self.0;
        let e = v.envelope;
        let dest = g.network.main();
        let path = e.route.strip_prefix("POST ").ok_or(CoreError::Busy)?;
        let service = edge_service(path)?;
        g.network
            .return_key
            .verify(v.signed, e, dest, g.network.epoch, path)?;
        let salt = e.nonce.split_once('.').ok_or(CoreError::Busy)?.0;
        let tag = salt.split_once('~').map(|(_, t)| t);
        let mut caps = BTreeSet::new();
        if let Some(role) = service {
            if e.session_id.is_some() {
                return Err(CoreError::Busy);
            }
            caps.insert(body_digest(tag, role)?.to_owned());
        } else if path == DIRECTORY {
            caps.insert(body_digest(tag, "directory")?.to_owned());
        } else if e.session_id.is_some() && !matches!(tag, None | Some("native")) {
            return Err(CoreError::Busy);
        }
        if e.session_id.is_none() {
            let principal = if let Some(role) = service {
                // Consuming a nonce must never implicitly activate a cold
                // edge for a read-only push check or registry lookup.
                drop(g.read().await?);
                let peer = format!("{role}:{}", dest.wid);
                if role == "push" {
                    caps.insert(peer.clone());
                }
                Principal::Callback(peer)
            } else if path == DIRECTORY {
                Principal::Job("identity.directory".into())
            } else if tag.is_some_and(|t| t.starts_with("changes~")) {
                let body = body_digest(tag, "changes")?;
                Principal::Callback(format!("identity.changes:{body}"))
            } else {
                g.resource_principal(&e.nonce).await?
            };
            let mut tx = g.write(call).await?;
            tx.consume_nonce(&e.nonce, e.deadline).await?;
            tx.commit().await?;
            return Ok(v.grant(dest, principal, caps, g.network.epoch, None));
        }
        let session = Session {
            id: e.session_id.clone().ok_or(CoreError::Unauthorized)?,
            version: e.session_version.ok_or(CoreError::Unauthorized)?,
        };
        // An obsolete version must not burn the nonce for a valid proof.
        // Validate locally first. Only one caller may pass the subsequent
        // atomic insert and contact the provider.
        let live = g
            .read()
            .await?
            .primary(None, Some(&session))
            .await?
            .ok_or_else(expired)?;
        g.bindings
            .protection
            .check(&live.digest)
            .map_err(confirmed_failure)?;
        let mut tx = g.write(call).await?;
        tx.consume_nonce(&e.nonce, e.deadline).await?;
        tx.commit().await?;
        g.verify_user(live, false, call)
            .await
            .map_err(confirmed_failure)?;
        Ok(v.grant(
            dest,
            Principal::User("local-owner".into()),
            caps,
            g.network.epoch,
            Some(session),
        ))
    }
}
pub(super) async fn collector_owner(
    State(state): State<http::AppState>,
    Required(ctx): Required<WorkspaceContext>,
    input: http::LegacyJson<Value>,
) -> ResultResponse {
    check_service_body(&ctx, &input.raw)?;
    let g = state.service::<Arc<Gateway>>()?;
    let primary = g.network.main().wid;
    if ctx.principal() != &Principal::Callback(format!("collector:{primary}"))
        || input.value != json!({"target":primary})
    {
        return Err(CoreError::Forbidden.into());
    }
    // The identity rows belong to G. Never use the W wid as a G SQL scope.
    let binding = state.store()?.read(&ctx).await?.cli_stats_binding().await?;
    let owner = match binding {
        Some(b) if b.wid == ctx.wid() && b.workspace == "personal" && b.user == "local-owner" => {
            Some(CollectorOwner {
                subject: b.subject,
                display: b.display,
            })
        }
        Some(_) => return Err(CoreError::Forbidden.into()),
        None => None,
    };
    Ok(reply(200, json!({"owner":owner})))
}

pub(super) async fn check(
    axum::extract::State(app): axum::extract::State<http::AppState>,
    http::Required(ctx): http::Required<WorkspaceContext>,
) -> ResultResponse {
    Ok(match ctx.principal() {
        Principal::User(owner) => {
            let s = ctx.session().ok_or(CoreError::Busy)?;
            let f = app
                .service::<Arc<Gateway>>()?
                .read()
                .await?
                .session_facts(&s.id)
                .await?
                .ok_or(CoreError::Busy)?;
            if f.version as u64 != s.version || f.revoked.is_some() || f.expires <= now() {
                return Err(CoreError::Busy.into());
            }
            reply(200, json!({"owner":owner,"session":f}))
        }
        Principal::Device(id) => reply(200, json!({"device":id})),
        Principal::ExternalBot(id) => reply(200, json!({"external":id})),
        Principal::Callback(id) => reply(200, json!({"callback":id})),
        _ => return Err(CoreError::Forbidden.into()),
    })
}
