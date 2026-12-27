//! Probe the public dispatch tree and the actual W method table. The two
//! private listeners only acknowledge correctly signed synthetic requests.
use super::*;
use crate::domains::{
    dictation::{Gate, Proxy, Relay},
    public_assets::{Assets, Downloads},
};
use axum::http::request::Parts;
use axum::{
    extract::{
        FromRequestParts,
        ws::{Message as Frame, WebSocket, WebSocketUpgrade},
    },
    response::IntoResponse,
};
use core_wire::{
    internal::{RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use futures_util::StreamExt;
use std::sync::Mutex as SyncMutex;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const MANIFEST: &str = include_str!("../../../../../../fixtures/D01/legacy-public.tsv");
const NAMED: &str = include_str!("../../../../../../fixtures/D01/compose-503.tsv");
const NOT_FOUND: &str = include_str!("../../../../../../fixtures/D01/legacy-404.tsv");
const MARK: &str = "x-route-probe";

// A new legacy path or a different method must break the regular Rust
// suite even when the developer forgot to regenerate the fixture.
#[test]
fn legacy_route_manifest_is_current() {
    let mut seen = std::collections::HashSet::new();
    for source in MANIFEST
        .lines()
        .filter_map(|line| line.strip_prefix("# source "))
    {
        let (name, expected) = source.split_once(' ').unwrap();
        assert!(seen.insert(name));
        let content = crate::domains::public_assets::tests::source(name);
        assert_eq!(
            hash(&content),
            expected,
            "origin/dev:{name} changed, regenerate fixtures/D01/extract-public.py and review dispatch"
        );
    }
    for required in [
        "server/personal-os/index.ts",
        "server/personal-os/upgrade.ts",
        "server/personal-os/cli-agents/routes.ts",
        "server/personal-os/workspaces.ts",
        "server/personal-os/memory-bookshelf.ts",
        "server/personal-os/memory-feed.ts",
        "server/personal-os/devices.ts",
        "server/personal-os/cli-agents/stream.ts",
        "server/personal-os/computer-preview.ts",
        "server/personal-os/dictation/stream.ts",
        "server/personal-os/feishu/workspace-router.ts",
        "server/personal-os/groups.ts",
        "server/personal-os/cli-agents/files.ts",
        "server/personal-os/feishu/module.ts",
        "shared/personal-appearance.ts",
    ] {
        assert!(seen.contains(required));
    }
}

fn annotations(input: &str) -> HashMap<(&str, &str), &str> {
    let mut entries = HashMap::new();
    for line in input.lines().filter(|s| !s.starts_with('#')) {
        let [verb, path, reason] = line.split('\t').collect::<Vec<_>>().try_into().unwrap();
        assert!(!reason.is_empty() && entries.insert((verb, path), reason).is_none());
    }
    entries
}

// A split development branch has empty registries for not-yet-integrated
// domains. Only exact method/path pairs verified against the composition
// root's named 503 declarations may be reported separately. Never forgive
// a method miss in an installed domain or silently add a new exception.
fn pending_domain(domain: &str) -> bool {
    use core_service::domains as w;
    match domain {
        "D08" => w::runtime::ROUTES.is_empty(),
        "D18" => crate::domains::shared_feishu::ROUTES.is_empty(),
        "D19" => w::feishu::ROUTES.is_empty(),
        "D25" => w::cli_sessions::ROUTES.is_empty(),
        "D26" => w::library::ROUTES.is_empty(),
        "D27" => w::memory::ROUTES.is_empty(),
        _ => false,
    }
}

#[derive(Default)]
struct WorkspaceMatch(SyncMutex<Option<&'static str>>);
impl wh::RequestAuth for WorkspaceMatch {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        _: &'a Parts,
        _: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(async move {
            *self.0.lock().unwrap() = Some(route.0);
            // Stop before parsing business inputs or starting a write. Axum
            // has already selected the method-specific handler at this point.
            Err(CoreError::Unauthorized)
        })
    }
}

impl http::RequestAuth for WorkspaceMatch {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        parts: &'a Parts,
        call: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        wh::RequestAuth::authorize(self, route, parts, call)
    }
}
fn fields(line: &'static str) -> [&'static str; 4] {
    line.split('\t').collect::<Vec<_>>().try_into().unwrap()
}
fn wire_method(method: &'static str) -> &'static str {
    if method == "WS" { "GET" } else { method }
}
// Resource credentials (tickets, signed hooks, callback states, device codes)
// have their own admission rules. All other workspace handlers require login.
fn requires_login(main: &str, p: &str) -> bool {
    if main == "G" {
        return p.starts_with("/api/account/")
            || matches!(
                p,
                "/api/clients"
                    | "/api/clients/invite"
                    | "/api/clients/revoke"
                    | "/api/user/profile"
                    | "/api/user/nickname"
                    | "/api/auth/refresh"
            );
    }
    !p.starts_with("/api/ext/v1/")
        && !p.starts_with("/hooks/")
        && !p.starts_with("/feishu/")
        && !p.starts_with("/api/cli-agents/site/")
        && !p.ends_with("/callback")
        && !matches!(
            p,
            "/api/devices/claim" | "/api/devices/hold-status" | "/dcp/v1/connect"
        )
}
async fn check_local(
    verb: &str,
    path: &str,
    r: Response,
    mirror: SocketAddr,
    failures: &mut Vec<String>,
) {
    let status = r.status().as_u16();
    let valid = if path.starts_with("/api/client/installer/") && path.ends_with("/latest") {
        let platform = path.split('/').nth(4).unwrap();
        status == 302
            && r.headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| {
                    s.starts_with(&format!("http://{mirror}/{platform}/fixture.bin?"))
                        && s.contains("Signature=")
                })
    } else if path.starts_with("/api/client/installer/") {
        let mime = match path.split('/').nth(4).unwrap() {
            "android" => "application/vnd.android.package-archive",
            "ios" => "application/octet-stream",
            "linux-x64" | "linux-arm64" => "application/gzip",
            _ => panic!("unclassified installer {path}"),
        };
        status == 200
            && r.headers()[header::CONTENT_TYPE] == mime
            && to_bytes(r.into_body(), 100).await.unwrap().as_ref() == b"fixture"
    } else if path == "/api/finance/exchange" {
        let data: Value =
            serde_json::from_slice(&to_bytes(r.into_body(), 4096).await.unwrap()).unwrap();
        status == 400 && data["error"] == "金融授权码无效"
    } else if matches!(path, "/api/auth/logout" | "/api/client/logout") {
        status == 200 && r.headers().contains_key(header::SET_COOKIE)
    } else if matches!(verb, "GET" | "HEAD") || matches!(path, "/api/auth/refresh" | "/api/session")
    {
        status == 200
    } else {
        matches!(status, 200 | 400 | 401 | 403 | 409 | 410)
    };
    if !valid {
        failures.push(format!("G {status} {verb} {path}"));
    }
}

type Signed = Arc<SyncMutex<Option<String>>>;

fn receiver(target: Target, signed: Signed) -> Router {
    Router::new()
        .fallback(
            move |axum::Extension(signed): axum::Extension<Signed>, r: Request| async move {
                let h = r.headers();
                let proof = Proof::decode(
                    h[ENVELOPE].to_str().unwrap(),
                    h[SIGNATURE].to_str().unwrap(),
                )
                .unwrap();
                let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                let workspace = target == Target::Workspace;
                key(if workspace { 1 } else { 2 })
                    .verify(
                        proof.signed(),
                        &env,
                        RouteTarget {
                            wid: env.wid,
                            target,
                        },
                        1,
                        r.uri().path_and_query().unwrap().as_str(),
                    )
                    .unwrap();
                assert!(env.route.starts_with(&format!("{} ", r.method())));
                if r.uri().path() == "/internal/legacy/refresh" {
                    assert!(!workspace);
                    return Json(Login {
                        token: "legacy-next".into(),
                        session_id: env.session_id.unwrap(),
                        expires_at: now() + MONTH,
                        core_id: "core".into(),
                        protocol: "native-v1".into(),
                        version: 1,
                        needs_nickname: false,
                    })
                    .into_response();
                }
                if !workspace && r.uri().path().starts_with("/internal/legacy/") {
                    return Json(json!({"ok":true})).into_response();
                }
                if env.session_id.is_none() {
                    assert!(!h.contains_key(header::COOKIE));
                }
                if r.uri().query() == Some("ticket=probe") {
                    assert!(env.session_id.is_none() && env.nonce.contains("~cli_image~"));
                }
                if workspace {
                    *signed.lock().unwrap() = Some(env.route.clone());
                    assert!(!h.contains_key(header::COOKIE));
                    if env.session_id.is_some() {
                        assert!(!h.contains_key(header::AUTHORIZATION));
                    }
                } else if env.session_id.is_some() {
                    assert!(
                        h.contains_key(header::COOKIE)
                            || h.contains_key(header::AUTHORIZATION)
                            || r.uri().path() == "/api/session"
                    );
                }
                if h.contains_key(header::UPGRADE) {
                    let (mut parts, _) = r.into_parts();
                    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &())
                        .await
                        .unwrap();
                    return ws.on_upgrade(move |mut ws| async move {
                        let _ = ws
                            .send(Frame::Text(if workspace { "W" } else { "N" }.into()))
                            .await;
                    });
                }
                (
                    [
                        (MARK, if workspace { "W" } else { "N" }),
                        ("content-security-policy", "sandbox; default-src 'none'"),
                    ],
                    Json(json!({"ok":true})),
                )
                    .into_response()
            },
        )
        .layer(axum::Extension(signed))
}

// Exercise the D05 port with a real signed upgrade to the W receiver.
// The service composition adapter lives on a separate branch.
struct Speech(Arc<Gateway>);
struct SpeechSocket(
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
);
impl Proxy for Speech {
    fn origin_for(&self, host: &str) -> Option<String> {
        (host == "example.org").then(|| "https://example.org".into())
    }
    fn handshake<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        _: &'a HeaderMap,
        _: &'a Call,
    ) -> Pending<'a, Box<dyn Relay>> {
        Box::pin(async move {
            assert_eq!(ctx.session().unwrap().id, "s");
            let net = &self.0.network;
            #[cfg(not(unix))]
            let Endpoint::Loopback(addr) = net.workspace.endpoint;
            #[cfg(unix)]
            let Endpoint::Loopback(addr) = net.workspace.endpoint else {
                panic!("expected isolated test socket");
            };
            let path = core_wire::domains::dictation::PATH;
            let template = net.probe_template(&axum::http::Method::GET, path);
            let env = envelope(
                net.main(),
                net.epoch,
                ctx.request_id(),
                ctx.session(),
                format!("GET {template}"),
                path,
            )?;
            let (raw, sig) = net.workspace.key.sign(&env)?.encode();
            let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
            request.headers_mut().insert(ENVELOPE, raw.parse().unwrap());
            request
                .headers_mut()
                .insert(SIGNATURE, sig.parse().unwrap());
            let (ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
            Ok(Box::new(SpeechSocket(ws)) as Box<dyn Relay>)
        })
    }
}
impl Relay for SpeechSocket {
    fn forward<'a>(self: Box<Self>, socket: &'a mut WebSocket) -> Pending<'a, ()> {
        Box::pin(async move {
            let mut upstream = self.0;
            let owner = upstream.next().await.unwrap().unwrap().into_text().unwrap();
            socket
                .send(Frame::Text(owner.as_str().into()))
                .await
                .map_err(|_| CoreError::Busy)
        })
    }
}
async fn socket_owner(addr: SocketAddr, uri: &str, old: bool) -> String {
    let mut upgrade = format!("ws://{addr}{uri}").into_client_request().unwrap();
    let (parts, _) = request("WS", uri, old).into_parts();
    for (name, value) in &parts.headers {
        upgrade.headers_mut().insert(name, value.clone());
    }
    upgrade
        .headers_mut()
        .insert("origin", "https://example.org".parse().unwrap());
    let call = async {
        let (mut ws, _) = tokio_tungstenite::connect_async(upgrade).await.ok()?;
        ws.next()
            .await?
            .ok()?
            .into_text()
            .ok()
            .map(|v| v.to_string())
    };
    tokio::time::timeout(std::time::Duration::from_secs(4), call)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "no signed upgrade".into())
}

fn sample_id(old: bool) -> &'static str {
    if old {
        "22222222-2222-4222-8222-222222222222"
    } else {
        "11111111-1111-4111-8111-111111111111"
    }
}
fn sample(path: &str, old: bool) -> String {
    if path == "/api/client/update" {
        return format!("{path}?platform=windows&version=0.0.0");
    }
    let id = sample_id(old);
    let mut p = path
        .replace("{monitor}", id)
        .replace("{guide}", "api.md")
        .replace("{*file}", "fixture.js")
        .replace("{file}", "fixture.bin")
        .replace("{*path}", &format!("{id}/index.html"))
        .replace("{token}", &id.replace('-', "")[..22])
        .replace("{name}", "worker-a");
    for field in ["{id}", "{page}", "{book}", "{run}"] {
        p = p.replace(field, id);
    }
    if p.ends_with("/callback") && p.starts_with("/api/connectors/") {
        p.push_str(&format!("?state={id}"));
    }
    p
}
fn request(verb: &str, uri: &str, old: bool) -> Request {
    let session = if old { "legacy-probe" } else { "synthetic" };
    let id = sample_id(old);
    let path = uri.split('?').next().unwrap();
    let mut r = HttpRequest::builder()
        .method(if verb == "WS" { "GET" } else { verb })
        .uri(uri)
        // Use independent client IPs for the two populations, as each
        // exercises the full set of rate-limited login and pairing routes.
        .extension(axum::extract::ConnectInfo(SocketAddr::from((
            [192, 0, 2, if old { 2 } else { 1 }],
            1234,
        ))))
        .header("host", "example.org")
        .header("content-type", "application/json");
    r = if matches!(
        path,
        "/api/client/push/register" | "/api/client/push/unregister"
    ) {
        r.header(header::AUTHORIZATION, format!("Bearer {session}"))
    } else {
        r.header("cookie", format!("nex={session}"))
    };
    if path.starts_with("/api/ext/v1/")
        || matches!(path, "/api/devices/hold-status" | "/dcp/v1/connect")
    {
        r = r
            .header("authorization", format!("Bearer {id}"))
            .header("x-nexbot-signal-key", format!("nbsig_{id}"));
    }
    if path == "/api/finance/exchange" {
        r = r.header(header::AUTHORIZATION, format!("Bearer {}", "x".repeat(32)));
    }
    if verb == "WS" {
        r = r
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "AAECAwQFBgcICQoLDA0ODw==")
            .header("origin", "https://example.org");
    }
    let body = match path {
        "/api/session" => json!({"token":session}),
        "/api/ext/v1/pair" | "/api/devices/claim" => json!({"code":id}),
        _ => json!({}),
    };
    r.body(if matches!(verb, "GET" | "WS" | "HEAD") {
        Body::empty()
    } else {
        Body::from(body.to_string())
    })
    .unwrap()
}
async fn register(g: &Gateway, destination: RouteTarget, old: bool) {
    let id = sample_id(old);
    let mut tx = g.write(&call()).await.unwrap();
    for kind in [
        "cli_image",
        "device",
        "device_pair",
        "ext",
        "ext_pair",
        "signal",
        "google_oauth",
        "github_oauth",
        "feishu_scan",
        "github",
        "site",
    ] {
        let raw = match kind {
            "signal" => format!("nbsig_{id}"),
            "feishu_scan" => id.replace('-', "")[..22].to_string(),
            _ => id.to_string(),
        };
        tx.register_resource(
            kind,
            &g.resource_digest(kind, &raw).unwrap(),
            &Resource {
                destination,
                version: 1,
                principal: "fixture".into(),
            },
            now() + MONTH,
        )
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn legacy_public_inventory_reaches_both_account_owners() {
    async fn scenario(db: Database) {
        let capture = Arc::new(WorkspaceMatch::default());
        let state = wh::AppState::new(
            CancellationToken::new(),
            wh::Config {
                core_id: "fixture".into(),
                now: std::time::SystemTime::now,
            },
            db.other.clone(),
            capture.clone(),
        );
        // Retain the real method routers and paths, but force all access
        // modes (including public) through the aborting probe above.
        let routes: Vec<_> = core_service::domains::REGISTRY
            .iter()
            .flat_map(|routes| routes.iter())
            .map(|route| route.authenticate_only())
            .collect();
        let workspace = wh::router(&[&routes], state);
        let named = annotations(NAMED);
        let mut matched = HashMap::new();
        let mut templates = std::collections::BTreeSet::new();
        for line in MANIFEST.lines().filter(|s| !s.starts_with('#')) {
            let [verb, path, main, _] = fields(line);
            if main != "W" {
                continue;
            }
            let response = workspace
                .clone()
                .oneshot(request(verb, &sample(path, false), false))
                .await
                .unwrap();
            let captured = capture.0.lock().unwrap().take();
            if captured.is_none()
                && (response.status() != 404
                    || !named.get(&(verb, path)).is_some_and(|d| pending_domain(d)))
            {
                panic!("ROUTE-GAP W {} {verb} {path}", response.status());
            }
            let method = wire_method(verb);
            let template = captured.unwrap_or(path);
            templates.insert((method, template));
            matched.insert((verb, path), captured);
        }
        let signed = Signed::default();
        let mut f = fixture_routes(
            &db,
            Arc::new(Dependencies),
            Some(receiver(Target::Legacy, signed.clone())),
            false,
            Some(receiver(Target::Workspace, signed.clone())),
            &templates.into_iter().collect::<Vec<_>>(),
        )
        .await;
        let locator = seed_old(&f, "legacy-probe").await;
        register(&f.g, f.g.network.main(), false).await;
        register(
            &f.g,
            RouteTarget {
                wid: locator.wid,
                target: Target::Legacy,
            },
            true,
        )
        .await;
        let g_capture = Arc::new(WorkspaceMatch::default());
        let shared: Vec<_> = crate::domains::REGISTRY
            .iter()
            .flat_map(|routes| routes.iter())
            .map(|route| route.authenticate_only())
            .collect();
        let edge = http::router(
            &[&shared],
            http::AppState::new(
                CancellationToken::new(),
                http::Config {
                    core_id: "probe".into(),
                    now: std::time::SystemTime::now,
                },
                f.g.store.clone(),
                g_capture.clone(),
            ),
        );
        let (mirror, mirror_addr) = socket().await;
        f.servers.push(serve(
            mirror,
            Router::new().route("/{platform}/fixture.bin", get(|| async { "fixture" })),
        ));
        let root = std::env::temp_dir().join(format!("routes-{}", Uuid::new_v4()));
        for entry in [
            "index.html",
            "personal.html",
            "fixture.js",
            "assets/fixture.js",
            "companions/fixture.js",
            "feishu-avatars/fixture.js",
            "feishu-logo.png",
        ] {
            let path = root.join(entry);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"fixture").unwrap();
        }
        let assets = Assets::new(
            Some(&root),
            "https://example.org",
            true,
            true,
            Downloads::fixture(mirror_addr).await,
        )
        .unwrap();
        let public = crate::router(
            f.g.clone()
                .install(CancellationToken::new())
                .0
                .with_service(assets)
                .with_service(finance_proxy::probe(&db, f.g.clone()))
                .with_service(Gate {
                    permits: Default::default(),
                    account_workspaces: true,
                    proxy: Arc::new(Speech(f.g.clone())),
                }),
        );
        let (listener, addr) = socket().await;
        f.servers.push(serve(listener, public.clone()));
        let mut failures = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let old_missing = annotations(NOT_FOUND);
        let mut pending = 0;
        let mut lines: Vec<_> = MANIFEST.lines().filter(|s| !s.starts_with('#')).collect();
        lines.sort_by_key(|s| match fields(s)[1] {
            "/api/auth/refresh" => 1,
            "/api/auth/logout" => 2,
            "/api/client/logout" => 3,
            _ => 0,
        });
        for line in lines {
            let [verb, path, main, legacy] =
                line.split('\t').collect::<Vec<_>>().try_into().unwrap();
            assert!(seen.insert((verb, path)), "duplicate route {line}");
            assert!(matches!(main, "G" | "W") && matches!(legacy, "G" | "N"));
            if named.get(&(verb, path)) == Some(&"D18") {
                assert_eq!((main, legacy), ("G", "G"));
                if pending_domain("D18") {
                    pending += 1;
                    eprintln!("ROUTE-PENDING D18 {verb} {path}");
                } else {
                    for old in [false, true] {
                        edge.clone()
                            .oneshot(request(verb, path, old))
                            .await
                            .unwrap();
                        assert_eq!(g_capture.0.lock().unwrap().take(), Some(path), "G {line}");
                    }
                }
                continue;
            }
            if main == "W" && matched[&(verb, path)].is_none() {
                let domain = named[&(verb, path)];
                pending += 1;
                eprintln!("ROUTE-PENDING {domain} {verb} {path}");
            }
            if requires_login(main, path) {
                let mut anonymous = request(verb, &sample(path, false), false);
                anonymous.headers_mut().remove(header::COOKIE);
                anonymous.headers_mut().remove(header::AUTHORIZATION);
                anonymous
                    .extensions_mut()
                    .insert(axum::extract::ConnectInfo(SocketAddr::from((
                        [192, 0, 2, 3],
                        1234,
                    ))));
                if path == "/api/account/delete" {
                    *anonymous.body_mut() = Body::from(json!({"confirm":"DELETE"}).to_string());
                }
                let reply = public.clone().oneshot(anonymous).await.unwrap();
                if reply.status() != 401 {
                    failures.push(format!("anonymous {verb} {path} {}", reply.status()));
                }
            }
            for (old, expected) in [(false, main), (true, legacy)] {
                let uri = sample(path, old);
                let mut samples = vec![uri.clone()];
                if path == "/api/cli-agents/images/{id}" {
                    samples.push(format!("{uri}?ticket=probe"))
                }
                for uri in samples {
                    signed.lock().unwrap().take();
                    if verb == "WS" {
                        let actual = socket_owner(addr, &uri, old).await;
                        if actual != expected {
                            failures.push(format!("G->{expected} actual={actual} {verb} {path}"))
                        }
                    } else {
                        let mut probe = request(verb, &uri, old);
                        if uri.ends_with("?ticket=probe") {
                            probe.headers_mut().remove(header::COOKIE);
                        }
                        let response = public.clone().oneshot(probe).await.unwrap();
                        let actual = response
                            .headers()
                            .get(MARK)
                            .and_then(|h| h.to_str().ok())
                            .unwrap_or("none")
                            .to_owned();
                        if expected == "G" {
                            assert_eq!(actual, "none", "local dispatch {line}");
                            check_local(verb, path, response, mirror_addr, &mut failures).await;
                        } else if actual != expected || !response.status().is_success() {
                            failures.push(format!(
                                "G->{expected} actual={actual} {} {verb} {uri}",
                                response.status()
                            ));
                        }
                    }
                    if expected == "W" {
                        let route = matched[&(verb, path)].unwrap_or(path);
                        let actual = signed.lock().unwrap().take();
                        let wanted = format!("{} {route}", wire_method(verb));
                        if actual.as_ref() != Some(&wanted) {
                            failures.push(format!(
                                "G signature {actual:?} expected {wanted} for {uri}"
                            ));
                        }
                    }
                }
            }
        }
        for uri in [
            "/html-preview.html",
            "/api/client/downloads",
            "/api/client/update?platform=windows",
        ] {
            let r = public
                .clone()
                .oneshot(request("HEAD", uri, false))
                .await
                .unwrap();
            assert_eq!(r.status(), 404, "GET only {uri}");
        }
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            named
                .keys()
                .chain(old_missing.keys())
                .all(|k| seen.contains(k))
        );
        for gap in &failures {
            eprintln!("ROUTE-GAP {gap}");
        }
        assert!(failures.is_empty(), "{} missing handlers", failures.len());
        let fingerprint = MANIFEST
            .lines()
            .next()
            .unwrap()
            .strip_prefix("# route guards ")
            .unwrap();
        eprintln!("ROUTE-AUDIT {fingerprint} {} pending={pending}", seen.len());
    }
    isolated(scenario).await;
}
