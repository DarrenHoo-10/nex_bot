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

pub(crate) fn source(name: &str) -> String {
    let out = std::process::Command::new("git")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["show", &format!("origin/dev:{name}")])
        .output()
        .expect("read origin/dev");
    assert!(out.status.success(), "missing origin/dev:{name}");
    template(&String::from_utf8(out.stdout).unwrap())
}
fn between<'a>(s: &'a str, prefix: &str, suffix: &str) -> &'a str {
    s.split_once(prefix)
        .unwrap()
        .1
        .split_once(suffix)
        .unwrap()
        .0
}
/// Compare the bytes to the tracked legacy literals without starting a
/// Node application or accessing a real release directory.
#[test]
fn trusted_preview_and_bootstrap_track_the_shared_sources() {
    let js = source("shared/html-preview-shell.mjs");
    let function = |start: &str| {
        let from = js.find(start).unwrap();
        let body = &js[from..];
        &body[..body.find("\n}").unwrap() + 2]
    };
    let policy = between(&js, "const HTML_PREVIEW_CSP = \"", "\";");
    assert_eq!(include_str!("templates/preview-csp.txt").trim_end(), policy);
    let bootstrap = format!("({})()", function("function contentBootstrap("));
    let script = format!(
        "({})({},{})",
        function("function previewHost("),
        json!(bootstrap),
        json!(policy)
    );
    let page = between(&js, "  return '<!doctype html>", "';\n}");
    let (start, end) = page.split_once("' + script.replace").unwrap();
    let tail = end.split_once(" + '").unwrap().1;
    let expected = format!(
        "<!doctype html>{}{}{tail}",
        start.replace("' + HTML_PREVIEW_CSP + '", policy),
        script.replace("</script", "<\\/script")
    );
    assert!(template(include_str!("templates/preview.txt")).trim_end_matches('\n') == expected);
    let theme = source("shared/theme-boot.ts");
    let mut script = between(&theme, "THEME_BOOT_SCRIPT =\n  `", "`;").to_string();
    for color in ["THEME_COLOR_LIGHT", "THEME_COLOR_DARK"] {
        script = script.replace(
            &format!("${{{color}}}"),
            between(&theme, &format!("const {color} = \""), "\";"),
        );
    }
    assert_eq!(script, include_str!("templates/theme.txt").trim_end());
}
fn unescape(text: &str) -> String {
    let mut output = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let next = chars.next().unwrap();
            assert!(matches!(next, '$' | '`' | '\\'));
            output.push(next)
        } else {
            output.push(c)
        }
    }
    output
}
#[test]
fn scripts_and_guides_track_the_legacy_literals() {
    let linux = source("server/personal-os/linux-install.ts");
    let unit = between(&linux, "const unitBody = `", "`;");
    let body = between(&linux, "return `#!", "`;");
    let expected = unescape(&format!("#!{body}"))
        .replace("${unitBody}", unit)
        .replace("${core}", "@@ORIGIN@@")
        .replace(
            "${shellQuote(core + LINUX_INSTALL_PATH)}",
            "'@@ORIGIN@@/api/client/linux/install.sh'",
        )
        .replace("${shellQuote(core)}", "'@@ORIGIN@@'");
    assert!(template(include_str!("templates/linux.txt")) == expected);
    let bots = source("server/personal-os/external-bots.ts");
    let api = source("server/personal-os/external-bot-ecosystem.ts");
    let task: String = serde_json::from_str(between(&bots, "const TASK_CHATS = ", ";\n")).unwrap();
    // The board section is Rust-only. Compare the remaining text with the
    // frozen Node guide and the advertised count with the live MCP catalog.
    let tools: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../core-domain/src/domains/external_bots/tools.json"
    ))
    .unwrap();
    let guide = template(include_str!("templates/api.txt"));
    let (intro, rest) = guide.split_once("### 群共享板\n").unwrap();
    let (board, rest) = rest.split_once("### 跨轮工作\n").unwrap();
    let (work, tail) = rest.split_once("## 2. ").unwrap();
    for (method, tool) in [
        ("GET", "nex_group_board_read"),
        ("POST", "nex_group_board_write"),
    ] {
        assert!(board.contains(&format!(
            "{method} @@ORIGIN@@/api/ext/v1/groups/<groupId>/board"
        )));
        assert!(board.contains(tool) && tools.iter().any(|t| t["name"] == tool));
    }
    assert!(work.contains("POST @@ORIGIN@@/api/ext/v1/groups/<groupId>/work"));
    for suffix in ["search", "create", "attach", "update"] {
        let name = format!("nex_group_work_{suffix}");
        assert!(work.contains(&name) && tools.iter().any(|t| t["name"] == name));
    }
    let legacy_guide = format!("{intro}## 2. {tail}");
    for (input, title, compiled) in [
        (
            &bots,
            "接入 NexBot（Grok Bot）",
            include_str!("templates/grok.txt"),
        ),
        (
            &bots,
            "接入 NexBot（Dot）",
            include_str!("templates/dot.txt"),
        ),
        (
            &bots,
            "接入 NexBot（Muse）",
            include_str!("templates/muse.txt"),
        ),
        (
            &api,
            "NexBot 完整生态接口参考（REST & MCP）",
            legacy_guide.as_str(),
        ),
    ] {
        let prefix = format!("return `# {title}");
        let text = between(input, &prefix, "\n`;");
        let expected = unescape(&format!("# {title}{text}\n"))
            .replace("${origin}", "@@ORIGIN@@")
            .replace("${new URL(origin).host}", "@@HOST@@")
            .replace("${TASK_CHATS}", &task)
            .replace("${MCP_TOOLS.length}", &tools.len().to_string());
        assert!(template(compiled) == expected, "{title}");
    }
}
