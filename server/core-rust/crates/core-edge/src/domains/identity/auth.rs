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
// Check before looking up a browser session, legacy locator, or bootstrap.
// A Stock delegation cannot authenticate any of these, even after retirement.
pub(super) fn reject_stock(token: &str) -> Result<()> {
    if token.starts_with("stock_") {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}
pub fn credential(headers: &HeaderMap) -> Result<&str> {
    let selected = selected(headers)?;
    if selected.is_empty() || selected.encode_utf16().count() > 200 {
        return Err(CoreError::Unauthorized);
    }
    Ok(selected)
}
pub(super) fn selected(headers: &HeaderMap) -> Result<&str> {
    // IncomingMessage keeps the first Authorization, including an empty
    // value. Only the absence of that field enables Cookie selection.
    let selected = if let Some(v) = headers.get("authorization") {
        let raw = std::str::from_utf8(v.as_bytes()).map_err(|_| CoreError::Unauthorized)?;
        let raw = raw.trim_matches([' ', '\t']);
        raw.strip_prefix("Bearer ").unwrap_or(raw)
    } else {
        cookie(headers, "nex").ok_or(CoreError::Unauthorized)?
    };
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
    pub(crate) fn admit_return_account(&self, route: Option<AccountRoute>) -> Result<AccountRoute> {
        let route = route.ok_or(CoreError::Forbidden)?;
        unified::admit(route.state)?;
        if route.issuer != self.provider.base {
            return Err(CoreError::Forbidden);
        }
        self.bindings
            .protection
            .check(&route.account_wid.to_string())?;
        Ok(route)
    }

    pub async fn write(&self, call: &Call) -> Result<PgWrite> {
        let f = self.ctx.claim(&self.store, call).await?;
        self.store.write(&self.ctx, &f).await
    }
    pub async fn read(&self) -> Result<PgRead> {
        self.store.read(&self.ctx).await
    }
    pub async fn resolve_token(&self, token: &str, fresh: bool, call: &Call) -> Result<Resolved> {
        call.check()?;
        reject_stock(token)?;
        if token.is_empty() || token.encode_utf16().count() > 200 {
            return Err(CoreError::Unauthorized);
        }
        if self.is_forward_migrated() {
            let Some(raw) = core_domain::site::account::strip_routed(token) else {
                return Err(CoreError::Unauthorized);
            };
            if !provider::word(raw, 43, 43) {
                return Err(CoreError::Unauthorized);
            }
        }
        let bytes = sha(token.as_bytes());
        self.bindings.protection.check(&hex(&bytes))?;
        let (primary, legacy) = self.lookup_session(&bytes, call).await?;
        match (primary, legacy) {
            (Some(s), None) => self.verify_user(s, fresh, call).await,
            (None, Some(l)) => {
                if self.is_forward_migrated() {
                    return Err(CoreError::Forbidden);
                }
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
    pub(super) async fn live_session(
        &self,
        account: Option<Uuid>,
        session: &Session,
    ) -> Result<Active> {
        let mut tx = self.read().await?;
        if let Some(wid) = account {
            let live = tx
                .lookup_account_session_by_id(wid, session)
                .await?
                .ok_or(CoreError::Unauthorized)?;
            unified::admit(live.state)?;
            return Ok(live.active);
        }
        tx.primary(None, Some(session))
            .await?
            .ok_or(CoreError::Unauthorized)
    }
    pub(super) async fn verify_user(
        &self,
        s: Active,
        fresh: bool,
        call: &Call,
    ) -> Result<Resolved> {
        self.verify_scoped(None, s, fresh, call).await
    }

    pub(super) async fn verify_scoped(
        &self,
        account: Option<Uuid>,
        s: Active,
        fresh: bool,
        call: &Call,
    ) -> Result<Resolved> {
        let scope = account.map(|wid| format!("{wid}:{}", s.digest));
        let cache_id = scope.as_deref().unwrap_or(&s.session.id);
        self.bindings.protection.check(&s.digest)?;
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
        let cached = !fresh && self.cached(cache_id, s.session.version).await;
        let mut seen = s.name.as_ref().is_some_and(|s| !s.is_empty())
            && s.last_seen.is_some_and(|t| t < now() - 60_000);
        if !cached {
            let key = format!("{}:{}", cache_id, s.session.version);
            let cell = flight(&self.checking, &key).await;
            cell.get_or_init(|| async {
                if !fresh && self.cached(cache_id, s.session.version).await {
                    return Ok(());
                }
                let verified = self.provider.status(&upstream).await;
                let user = match verified {
                    Ok(u) if u.subject == upstream.subject => u,
                    Err(CoreError::Identity { status: 401, .. }) => {
                        let mut tx = self.write(call).await?;
                        if account.is_none() {
                            tx.lock_owner().await?;
                        }
                        if let Some(wid) = account {
                            tx.revoke_account_session(wid, id, false, &self.vault)
                                .await?;
                            self.protected_commit(tx).await?;
                        } else if tx.primary(None, Some(&s.session)).await?.is_some() {
                            tx.revoke_session(id, false, None, &self.vault).await?;
                            self.protected_commit(tx).await?;
                        }
                        return Err(CoreError::Unauthorized);
                    }
                    _ => return Err(CoreError::Busy),
                };
                let mut tx = self.write(call).await?;
                if let Some(wid) = account {
                    tx.mark_account_session_checked(wid, &s.session, user.is_internal)
                        .await?;
                } else {
                    tx.checked_session(&s.session, user.is_internal).await?;
                }
                if seen {
                    if let Some(wid) = account {
                        tx.touch_account_session_seen(wid, id).await?;
                    } else {
                        tx.seen(id).await?;
                    }
                }
                tx.commit().await?;
                self.remember(cache_id, s.session.version).await;
                Ok(())
            })
            .await
            .clone()?;
            seen = false;
        }
        if seen {
            let mut tx = self.write(call).await?;
            if let Some(wid) = account {
                tx.touch_account_session_seen(wid, id).await?;
            } else {
                tx.seen(id).await?;
            }
            tx.commit().await?;
        }
        if !cached || seen {
            let live = self.live_session(account, &s.session).await?;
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
        if self.network.unified {
            let resolved = self
                .read()
                .await?
                .lookup_account_session_by_digest(&hex(&c.digest))
                .await?
                .ok_or(CoreError::Unauthorized)?;
            unified::admit(resolved.state)?;
            self.bindings
                .protection
                .check(&resolved.account_wid.to_string())?;
            return Ok(RouteTarget {
                wid: resolved.account_wid,
                target: Target::Workspace,
            });
        }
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
pub(super) async fn local(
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
            if route.0 == core_wire::domains::dictation::PATH {
                if !super::proxy::is_ws(&p.headers) || p.uri.query().is_some() {
                    return Err(CoreError::NotFound);
                }
                if !p.headers.contains_key(header::ORIGIN)
                    && !p.headers.get(header::AUTHORIZATION).is_some_and(|v| {
                        v.as_bytes().starts_with(b"Bearer ") && v.as_bytes().len() > 7
                    })
                {
                    return Err(CoreError::Forbidden);
                }
                if g.is_unified() {
                    return g.authorize_dictation(p, call).await;
                }
            }
            let resolved = g
                .resolve_token(credential(&p.headers)?, false, call)
                .await?;
            // Only D05's authenticate-only relay may use the N wid as a
            // quota key. All database operations still use G's own context.
            let (wid, owner) = match &resolved {
                Resolved::Main(..) => (g.ctx.wid(), "local-owner"),
                Resolved::Old(l)
                    if route.0 == core_wire::domains::dictation::PATH
                        && p.method == axum::http::Method::GET
                        && p.uri.path() == route.0 =>
                {
                    (l.wid, speech::LEGACY_OWNER)
                }
                Resolved::Old(_) if route.0 == "/api/{*path}" => return Err(CoreError::NotFound),
                Resolved::Old(_) => return Err(CoreError::Forbidden),
            };
            let id = p
                .extensions
                .get::<http::RequestId>()
                .ok_or(CoreError::Internal)?
                .0;
            local(
                wid,
                g.ctx.cut_epoch(),
                id,
                Principal::User(owner.into()),
                Some(resolved.session().clone()),
                BTreeSet::new(),
                call,
            )
            .await
        })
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
        let account = g.network.unified.then_some(e.wid);
        let dest = RouteTarget {
            wid: account.unwrap_or(g.network.primary),
            target: Target::Workspace,
        };
        let path = e.route.strip_prefix("POST ").ok_or(CoreError::Busy)?;
        let service = edge_service(path)?;
        g.network
            .return_key
            .verify(v.signed, e, dest, g.network.epoch, path)?;
        if let Some(wid) = account {
            g.admit_return_account(g.read().await?.account_return_route(wid).await?)?;
        }
        let salt = e.nonce.split_once('.').ok_or(CoreError::Busy)?.0;
        let tag = salt.split_once('~').map(|(_, t)| t);
        let mut caps = BTreeSet::new();
        // Retired delegations must never fall through to the native or
        // resource checks, even for an already signed return request.
        if tag.is_some_and(|t| {
            t.split('~')
                .any(|part| matches!(part, "finance" | "finance-callback" | "stock"))
        }) {
            return Err(CoreError::Forbidden);
        }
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
                if account.is_none() {
                    drop(g.read().await?);
                }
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
                g.resource_principal(dest, &e.nonce).await?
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
        let live = g.live_session(account, &session).await.map_err(|e| {
            if e == CoreError::Unauthorized {
                expired()
            } else {
                e
            }
        })?;
        g.bindings
            .protection
            .check(&live.digest)
            .map_err(confirmed_failure)?;
        let mut tx = g.write(call).await?;
        tx.consume_nonce(&e.nonce, e.deadline).await?;
        tx.commit().await?;
        g.verify_scoped(account, live, false, call)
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
    let target = service_target(&ctx, "collector")?;
    if input.value != json!({"target":target}) {
        return Err(CoreError::Forbidden.into());
    }
    // The identity rows belong to G. Never use the W wid as a G SQL scope.
    let mut tx = state.store()?.read(&ctx).await?;
    if g.network.unified {
        let route = g.admit_return_account(tx.account_return_route(target).await?)?;
        let provider = tx.provider().await?;
        // The unified projection contains only the owner subject. Profile
        // data belongs to W, never borrow the singleton owner's display name.
        let owner =
            (provider.connected && provider.base == route.issuer).then_some(CollectorOwner {
                subject: route.subject,
                display: None,
            });
        return Ok(reply(200, json!({"owner":owner})));
    }
    if target != g.network.primary {
        return Err(CoreError::Forbidden.into());
    }
    let binding = tx.cli_stats_binding().await?;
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
            let gateway = app.service::<Arc<Gateway>>()?;
            let mut tx = gateway.read().await?;
            let f = if gateway.network.unified {
                tx.account_session_facts(ctx.wid(), s).await?
            } else {
                tx.session_facts(&s.id).await?
            }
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
