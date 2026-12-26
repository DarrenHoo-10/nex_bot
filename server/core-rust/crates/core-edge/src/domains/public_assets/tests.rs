use super::*;

use axum::{Router, body::to_bytes};
use std::io::Read;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
async fn get_file(app: &Router, path: &str, enc: &str) -> (HeaderMap, Bytes) {
    let request = Request::get(path)
        .header("accept-encoding", enc)
        .header("range", "bytes=1-2")
        .header("if-none-match", "*")
        .body(Body::empty())
        .unwrap();
    let r = app.clone().oneshot(request).await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(!r.headers().contains_key("etag"));
    let (p, b) = r.into_parts();
    (p.headers, to_bytes(b, 100_000).await.unwrap())
}
#[tokio::test]
async fn bytes_cache_headers_and_negotiation() {
    let dir = std::env::temp_dir().join(format!("d01-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    let data = "<html>你好\r\n</html>".repeat(100);
    std::fs::write(dir.join("index.html"), &data).unwrap();
    std::fs::write(dir.join("assets/app.js"), &data).unwrap();
    let assets = Assets::new(
        Some(&dir),
        "https://example.org",
        true,
        true,
        Downloads::new(None).unwrap(),
    )
    .unwrap();
    let state = http::AppState::locked(CancellationToken::new()).with_service(assets);
    let app = http::router(&[STATIC_ROUTES], state.clone());
    let (h, b) = get_file(&app, "/", "gzip;q=0,br;q=0").await;
    assert_eq!(b.as_ref(), data.as_bytes());
    assert_eq!(h["cache-control"], "no-cache");
    assert_eq!(h["referrer-policy"], "same-origin");
    for (accept, name) in [
        ("gzip, Br;q=0.5", "br"),
        ("br;q=0,gzip", "gzip"),
        ("br", "br"),
    ] {
        let (h, b) = get_file(&app, "/assets/app.js", accept).await;
        assert_eq!(h["content-encoding"], name);
        assert_eq!(h["vary"], "Accept-Encoding");
        assert_eq!(h["cache-control"], "public, max-age=31536000, immutable");
        let mut decoded = Vec::new();
        if name == "gzip" {
            flate2::read::GzDecoder::new(&b[..])
                .read_to_end(&mut decoded)
                .unwrap();
        } else {
            brotli::Decompressor::new(&b[..], 4096)
                .read_to_end(&mut decoded)
                .unwrap();
        }
        assert_eq!(decoded, data.as_bytes());
    }
    let r = app
        .oneshot(Request::get("/%2E%2E/other").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let app = http::router(&[ROUTES], state);
    for path in [
        "/health",
        "/api/client/linux/install.sh",
        "/html-preview.html",
        "/connect/api.md",
        "/connect/grok.md",
        "/connect/dot.md",
        "/connect/muse.md",
    ] {
        let (h, b) = get_file(&app, path, "").await;
        assert_eq!(h["cache-control"], "no-store");
        assert!(!b.is_empty() && !String::from_utf8_lossy(&b).contains("@@ORIGIN@@"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}
