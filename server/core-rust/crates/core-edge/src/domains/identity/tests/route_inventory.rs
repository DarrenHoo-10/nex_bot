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

fn receiver(target: Target) -> Router {
    Router::new().fallback(move |r: Request| async move {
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
        if workspace {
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
    })
}

// This branch has no composition root. The primary D05 adapter is a port,
// so observe the actual invocation and reject any legacy or unrelated login.
struct Speech;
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
            Ok(Box::new(Speech) as Box<dyn Relay>)
        })
    }
}
impl Relay for Speech {
    fn forward<'a>(self: Box<Self>, socket: &'a mut WebSocket) -> Pending<'a, ()> {
        Box::pin(async move {
            socket
                .send(Frame::Text("W".into()))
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
        .header("host", "example.org")
        .header("content-type", "application/json")
        .header("cookie", format!("nex={session}"));
    if path.starts_with("/api/ext/v1/")
        || matches!(path, "/api/devices/hold-status" | "/dcp/v1/connect")
    {
        r = r
            .header("authorization", format!("Bearer {id}"))
            .header("x-nexbot-signal-key", format!("nbsig_{id}"));
    }
    // Test method admission without mutating either directory credential.
    if matches!(
        path,
        "/api/auth/logout" | "/api/auth/refresh" | "/api/finance/exchange"
    ) {
        r = r.header("sec-fetch-site", "cross-site");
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
        let mut f = fixture_settings(
            &db,
            Arc::new(Dependencies),
            Some(receiver(Target::Legacy)),
            false,
            Some(receiver(Target::Workspace)),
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
        let workspace = wh::router(core_service::domains::REGISTRY, state);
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
            Downloads::offline().await,
        )
        .unwrap();
        let public = crate::router(
            f.g.clone()
                .install(CancellationToken::new())
                .0
                .with_service(assets)
                .with_service(Gate {
                    permits: Default::default(),
                    account_workspaces: true,
                    proxy: Arc::new(Speech),
                }),
        );
        let (listener, addr) = socket().await;
        f.servers.push(serve(listener, public.clone()));
        let mut failures = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let named = annotations(NAMED);
        let old_missing = annotations(NOT_FOUND);
        let mut pending = 0;
        let mut lines: Vec<_> = MANIFEST.lines().filter(|s| !s.starts_with('#')).collect();
        lines.sort_by_key(|s| s.contains("\t/api/client/logout\t"));
        for line in lines {
            let [verb, path, main, legacy] =
                line.split('\t').collect::<Vec<_>>().try_into().unwrap();
            assert!(seen.insert((verb, path)), "duplicate route {line}");
            assert!(matches!(main, "G" | "W") && matches!(legacy, "G" | "N"));
            for (old, expected) in [(false, main), (true, legacy)] {
                let uri = sample(path, old);
                if expected == "W" {
                    capture.0.lock().unwrap().take();
                    let r = workspace
                        .clone()
                        .oneshot(request(verb, &uri, old))
                        .await
                        .unwrap();
                    let reached = capture.0.lock().unwrap().take();
                    if reached.is_none()
                        && r.status() == 404
                        && let Some(domain) = named.get(&(verb, path))
                        && pending_domain(domain)
                    {
                        pending += 1;
                        eprintln!("ROUTE-PENDING {domain} {verb} {path}");
                    } else if reached.is_none() {
                        failures.push(format!("W {} {verb} {path}", r.status().as_u16()));
                    }
                }
                if verb == "WS" {
                    let actual = socket_owner(addr, &uri, old).await;
                    if actual != expected {
                        failures.push(format!("G->{expected} actual={actual} {verb} {path}"));
                    }
                    continue;
                }
                let r = public
                    .clone()
                    .oneshot(request(verb, &uri, old))
                    .await
                    .unwrap();
                let actual = r
                    .headers()
                    .get(MARK)
                    .and_then(|h| h.to_str().ok())
                    .unwrap_or("none");
                if expected == "G" {
                    if actual != "none"
                        || r.status().is_server_error()
                        || r.status() == 404
                            && !(path.starts_with("/api/client/installer/")
                                && old_missing.contains_key(&(verb, path)))
                    {
                        failures.push(format!(
                            "G actual={actual} {} {verb} {path}",
                            r.status().as_u16()
                        ));
                    } else if r.status() == 404 && verb != "HEAD" {
                        let body = to_bytes(r.into_body(), 4096).await.unwrap();
                        assert!(std::str::from_utf8(&body).unwrap().contains("安装包不存在"));
                    }
                } else if actual != expected || !r.status().is_success() {
                    failures.push(format!(
                        "G->{expected} actual={actual} {} {verb} {path}",
                        r.status().as_u16()
                    ));
                }
            }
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
