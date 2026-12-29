use super::*;
use crate::domains::public_assets::{Assets, Downloads};
use axum::http::Method;
use std::{fs, path::Path};

async fn gateway(db: &Database, node: Option<Router>) -> Fixture {
    let f = fixture_full(
        db,
        Arc::new(Dependencies),
        node,
        true,
        None,
        &[("GET", "/api/thing/{id}")],
        Some(&[9; 32]),
        true,
    )
    .await;
    assert!(f.g.is_unified());
    let mut tx = f.g.write(&call()).await.unwrap();
    tx.upsert_account_route(&UpsertAccountRoute {
        issuer: &f.g.provider.base,
        subject: "one",
        account_wid: f.g.network.primary,
        state: AccountRouteState::Active,
        email_sha256: Some(&hash("dev@example.org")),
    })
    .await
    .unwrap();
    tx.commit().await.unwrap();
    f
}

async fn with_assets(f: &mut Fixture, root: Option<&Path>) -> Router {
    let (oss, addr) = socket().await;
    f.servers.push(serve(
        oss,
        Router::new().route("/android/fixture.bin", get(|| async { "fixture" })),
    ));
    let assets = Assets::new(
        root,
        &f.g.origin,
        true,
        true,
        Downloads::fixture(addr).await,
    )
    .unwrap();
    let (public, _) = f.g.clone().install(f.g.shutdown.get().unwrap().clone());
    crate::router(public.with_service(assets))
}

fn read(path: &str, token: &str) -> Request {
    let mut request = req(path, token, None);
    if token.is_empty() {
        request.headers_mut().remove(header::COOKIE);
    }
    request
}

async fn login(app: &Router) -> String {
    let (_, mut challenge) = run(
        app,
        req(
            "/api/auth/start",
            "",
            Some(json!({"account":"dev@example.org"})),
        ),
        200,
    )
    .await;
    challenge["password"] = json!("synthetic");
    let (_, login) = run(app, req("/api/auth/respond", "", Some(challenge)), 200).await;
    let token = login["token"].as_str().unwrap();
    let (_, status) = run(app, read("/api/auth/status", token), 200).await;
    assert_eq!(status["authenticated"], true);
    token.into()
}

const FILES: &[(&str, &str)] = &[
    ("index.html", "<html>home</html>"),
    ("personal.html", "<html>personal</html>"),
    ("assets/app.js", "app()"),
    ("companions/pet.webp", "pet"),
    ("feishu-avatars/avatar.png", "avatar"),
    ("feishu-logo.png", "logo"),
];

async fn check_public(app: &Router, token: &str) {
    let (_, health) = run(app, read("/health", token), 200).await;
    assert_eq!(health["attachmentStorage"], "oss");
    assert_eq!(health["accountWorkspaces"], true);
    let (_, downloads) = run(app, read("/api/client/downloads", token), 200).await;
    let (_, update) = run(
        app,
        read("/api/client/update?platform=android&version=1.0.0", token),
        200,
    )
    .await;
    assert_eq!(update["available"], true);
    assert_eq!(update["version"], "1.2.3");
    assert_eq!(
        update["url"],
        "https://example.org/api/client/installer/android/fixture.bin"
    );
    assert_eq!(downloads["android"]["url"], update["url"]);
    let installer = app
        .clone()
        .oneshot(read("/api/client/installer/android/fixture.bin", token))
        .await
        .unwrap();
    assert_eq!(installer.status(), 200);
    assert_eq!(
        to_bytes(installer.into_body(), 100).await.unwrap(),
        "fixture"
    );
    for path in [
        "/html-preview.html",
        "/connect/api.md",
        "/connect/muse.md",
        "/connect/grok.md",
        "/connect/dot.md",
        "/api/client/linux/install.sh",
    ] {
        let response = app.clone().oneshot(read(path, token)).await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert_eq!(response.headers()["cache-control"], "no-store");
        let bytes = to_bytes(response.into_body(), 256_000).await.unwrap();
        assert!(!bytes.is_empty());
        if path.ends_with(".sh") {
            assert!(String::from_utf8_lossy(&bytes).contains("CORE='https://example.org'"));
        }
    }
}

async fn check_ui(f: &mut Fixture) -> (Router, String) {
    let dir = std::env::temp_dir().join(format!("unified-ui-{}", Uuid::new_v4()));
    for (file, data) in FILES
        .iter()
        .chain(&[("api/private", "hidden"), ("internal/private", "hidden")])
    {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    let app = with_assets(f, Some(&dir)).await;
    let login = login(&app).await;
    if f.g.passthrough.is_none() {
        run(&app, read("/api/private", ""), 401).await;
    }
    for token in ["", login.as_str()] {
        check_public(&app, token).await;
        for &(file, data) in FILES.iter().chain(&[("", FILES[0].1)]) {
            let path = format!("/{file}");
            let res = app.clone().oneshot(read(&path, token)).await.unwrap();
            assert_eq!(res.status(), 200, "{path}");
            assert!(res.headers().contains_key(header::CONTENT_SECURITY_POLICY));
            assert_eq!(to_bytes(res.into_body(), 100).await.unwrap(), data);
        }
        for path in ["/", "/assets/app.js", "/api/client/linux/install.sh"] {
            let mut head = read(path, token);
            *head.method_mut() = Method::HEAD;
            let res = app.clone().oneshot(head).await.unwrap();
            assert_eq!(res.status(), 200, "{path}");
            assert!(to_bytes(res.into_body(), 100).await.unwrap().is_empty());
        }
        for path in [
            "/internal/private",
            "/assets/missing",
            "/api/client/installer/android/missing",
        ] {
            run(&app, read(path, token), 404).await;
        }
    }
    fs::remove_dir_all(dir).unwrap();
    (app, login)
}

#[tokio::test]
async fn ui_and_updates_bypass_node_but_unmigrated_sessions_still_relay() {
    isolated(|db| async move {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let node = Router::new().fallback(move |req: Request| async move {
            count.fetch_add(1, SeqCst);
            Json(json!({"cookie":req.headers()["cookie"].to_str().unwrap()}))
        });
        let mut f = gateway(&db, Some(node)).await;
        let (app, _) = check_ui(&mut f).await;
        assert_eq!(calls.load(SeqCst), 0);
        let (_, relayed) = run(&app, read("/api/private", "unmigrated"), 200).await;
        assert_eq!(relayed["cookie"], "nex=unmigrated");
        assert_eq!(calls.load(SeqCst), 1);
    })
    .await;
}

#[tokio::test]
async fn standalone_serves_ui_and_handles_session_and_resource_misses() {
    isolated(|db| async move {
        let mut f = gateway(&db, None).await;
        assert!(f.g.passthrough.is_none());
        let (app, token) = check_ui(&mut f).await;
        for path in ["/api/devices/claim", "/api/ext/v1/pair"] {
            run(&app, req(path, "", Some(Value::Null)), 400).await;
            for code in ["", "ABCD-EFGH"] {
                let (_, body) = run(&app, req(path, &token, Some(json!({"code":code}))), 404).await;
                assert!(body["error"].as_str().unwrap().contains("配对码无效"));
            }
        }
        for (path, status) in [
            ("/feishu/s/expired", 410),
            ("/api/connectors/oauth/google/callback", 400),
            ("/api/connectors/oauth/github/callback?state=unknown", 400),
            ("/api/cli-agents/site/unknown/", 404),
            ("/api/ext/v1/signal", 401),
            ("/api/devices/hold-status", 401),
        ] {
            let (h, _) = run(&app, read(path, &token), status).await;
            assert_eq!(h["cache-control"], "no-store", "{path}");
        }
        for monitor in ["unknown".to_owned(), Uuid::new_v4().to_string()] {
            let path = format!("/hooks/github/{monitor}");
            let (_, body) = run(&app, req(&path, &token, Some(json!({}))), 404).await;
            assert_eq!(body["reason"], "unknown monitor");
        }
        run(&app, req("/api/auth/logout", &token, Some(json!({}))), 200).await;
        for invalid in ["", "unknown", &"x".repeat(201), &token] {
            let (_, status) = run(&app, read("/api/auth/status", invalid), 200).await;
            assert_eq!(status["authenticated"], false);
            assert_eq!(status["coreId"], "core");
            assert_eq!(status["loginRequired"], true);
            for path in ["/api/user/profile", "/api/private", "/api/state"] {
                run(&app, read(path, invalid), 401).await;
            }
        }
    })
    .await;
}

#[tokio::test]
async fn standalone_admin_lists_and_manages_accounts_without_node() {
    use core_wire::internal::{RouteTarget, Target};

    isolated(|db| async move {
        let f = gateway(&db, None).await;
        assert!(f.g.passthrough.is_none());
        let admin = f.g.admin_router(key(8));
        let base = "/internal/admin/accounts";
        let signed = |method: &str, path: &str, wid: Uuid| {
            let env = envelope(
                RouteTarget {
                    wid,
                    target: Target::Workspace,
                },
                if wid.is_nil() { 0 } else { f.g.ctx.cut_epoch() },
                Uuid::new_v4(),
                None,
                format!("{method} {path}"),
                path,
            )
            .unwrap();
            let (raw, signature) = key(8).sign(&env).unwrap().encode();
            HttpRequest::builder()
                .method(method)
                .uri(path)
                .header(ENVELOPE, raw)
                .header(SIGNATURE, signature)
                .body(Body::empty())
                .unwrap()
        };
        run(&admin, read(base, ""), 401).await;
        let (_, list) = run(&admin, signed("GET", base, Uuid::nil()), 200).await;
        let wid = f.g.network.primary;
        assert_eq!(list["accounts"][0]["accountWid"], json!(wid));
        for (action, state) in [
            ("drain", "draining"),
            ("activate", "active"),
            ("disconnect-ws", "active"),
        ] {
            let path = format!("{base}/{wid}/{action}");
            let (_, result) = run(&admin, signed("POST", &path, wid), 200).await;
            assert_eq!(result["state"], state);
            assert_eq!(result["disconnectedWs"], 0);
        }
    })
    .await;
}

#[tokio::test]
async fn standalone_without_ui_keeps_public_endpoints() {
    isolated(|db| async move {
        let mut f = gateway(&db, None).await;
        let app = with_assets(&mut f, None).await;
        check_public(&app, "").await;
        run(&app, read("/", ""), 404).await;
        for path in ["/api", "/api/", "/api/state"] {
            run(&app, read(path, ""), 401).await;
        }
    })
    .await;
}
