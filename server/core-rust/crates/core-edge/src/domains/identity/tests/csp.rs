use super::*;
use crate::domains::public_assets::tests::source;
use axum::http::{Uri, header::CONTENT_SECURITY_POLICY as CSP};
use core_wire::internal::{RouteTarget, Target};

const RAW: &str = "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'";
const MEDIA: &str = "sandbox; default-src 'none'; media-src 'self'; style-src 'unsafe-inline'";
const PREVIEW: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'";
fn site() -> String {
    source("server/personal-os/cli-agents/files.ts")
        .split_once("export const SITE_CSP = [")
        .unwrap()
        .1
        .split_once("].join(")
        .unwrap()
        .0
        .lines()
        .filter_map(|s| s.trim().strip_suffix(','))
        .map(|v| serde_json::from_str::<String>(v).unwrap())
        .collect::<Vec<_>>()
        .join("; ")
}
pub(super) async fn content(uri: Uri) -> Response {
    let path = uri.path();
    if let Some((mime, disposition)) = uri.query().and_then(|q| q.split_once(':')) {
        let mut response = Response::builder().header("content-type", mime);
        for value in match disposition {
            "download" => vec!["attachment; filename*=UTF-8''report.pdf"],
            "copy" => vec!["attachment; filename*=UTF-8''report%20(1).pdf"],
            "contract" => {
                vec!["attachment; filename*=UTF-8''%E5%90%88%E5%90%8C(%E7%BB%88%E7%89%88).pdf"]
            }
            "regular" => vec!["attachment; filename=report(1).pdf"],
            "comma" => vec!["attachment; filename*=UTF-8''a,inline"],
            "semicolon" => vec!["attachment; filename*=UTF-8''a;inline"],
            "space" => vec!["attachment; filename*=UTF-8''a b.pdf"],
            "repeat" => vec!["attachment; filename*=UTF-8''a(1); FILENAME*=UTF-8''b"],
            "quoted" => vec!["ATTACHMENT; filename=\"a,b;c\""],
            "inline" => vec!["inline"],
            "joined" => vec!["attachment; filename=x, inline"],
            "duplicate" => vec!["attachment", "inline"],
            "invalid" => vec!["attachment; filename=\"missing"],
            _ => vec![],
        } {
            response = response.header("content-disposition", value);
        }
        return response.body(Body::from("bytes")).unwrap();
    }
    let mut r = Response::builder()
        .header("content-type", "text/html; charset=utf-8")
        .header("referrer-policy", "no-referrer");
    let policy = match path {
        "/api/cli-agents/file/raw" if uri.query() == Some("media") => MEDIA.to_owned(),
        "/api/cli-agents/file/raw" => RAW.to_owned(),
        "/api/preview/raw" => PREVIEW.to_owned(),
        "/api/future/unsafe" => {
            "default-src 'none'; sandbox allow-same-origin allow-scripts".to_owned()
        }
        "/api/future/empty" => return r.body(Body::from("untrusted")).unwrap(),
        "/api/future/weak" => "sandbox allow-same-origin; sandbox".to_owned(),
        "/api/cli-agents/site/t/missing" => {
            return Response::builder()
                .header("content-type", "application/octet-stream")
                .body(Body::from("untrusted"))
                .unwrap();
        }
        "/api/ext/v1/groups/group/files/file" => {
            return Response::builder()
                .header("content-type", "application/octet-stream")
                .header("content-disposition", "attachment")
                .body(Body::from("bytes"))
                .unwrap();
        }
        p if p.starts_with("/api/cli-agents/site/") => site(),
        _ => return Response::builder().status(404).body(Body::empty()).unwrap(),
    };
    r = r.header(CSP, policy);
    r.body(Body::from("untrusted")).unwrap()
}

async fn check(path: &'static str, expected: String) {
    isolated(move |db| async move {
        let f = fixture(&db).await;
        let l = seed_old(&f, "old").await;
        let mut tx = f.g.write(&call()).await.unwrap();
        for (kind, value) in [("site", "t"), ("ext", "bot-token")] {
            tx.register_resource(
                kind,
                &f.g.resource_digest(kind, value).unwrap(),
                &Resource {
                    destination: RouteTarget {
                        target: Target::Legacy,
                        wid: l.wid,
                    },
                    principal: "owner".into(),
                    version: 1,
                },
                now() + 60000,
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let mut request = req(path, "old", None);
        if path.starts_with("/api/ext/") {
            request
                .headers_mut()
                .insert("authorization", "Bearer bot-token".parse().unwrap());
        }
        let (h, _) = run(&f.public, request, 200).await;
        assert_eq!(h.get_all(CSP).iter().count(), 1);
        assert_eq!(h[CSP], expected);
    })
    .await
}

#[tokio::test]
async fn site_preview() {
    check("/api/cli-agents/site/t/index.html", site()).await
}
#[tokio::test]
async fn cli_raw() {
    assert!(source("server/personal-os/cli-agents/files.ts").contains(RAW));
    check("/api/cli-agents/file/raw", RAW.into()).await
}
#[tokio::test]
async fn local_media() {
    assert!(source("server/personal-os/index.ts").contains(MEDIA));
    check("/api/cli-agents/file/raw?media", MEDIA.into()).await
}
#[tokio::test]
async fn attachment_preview() {
    assert!(source("server/personal-os/index.ts").contains(PREVIEW));
    check("/api/preview/raw?bot=b&attachmentId=a", PREVIEW.into()).await
}
#[tokio::test]
async fn group_file_preview() {
    check("/api/preview/raw?bot=b&attachmentId=group", PREVIEW.into()).await
}
#[tokio::test]
async fn shared_file_preview() {
    check("/api/preview/raw?bot=b&path=media", PREVIEW.into()).await
}
#[tokio::test]
async fn interactive_shell() {
    let js = source("shared/html-preview-shell.mjs");
    let policy = js
        .split_once("const HTML_PREVIEW_CSP = \"")
        .unwrap()
        .1
        .split_once("\";")
        .unwrap()
        .0;
    check(
        "/html-preview.html",
        format!("{policy}; sandbox allow-scripts; frame-ancestors 'self'"),
    )
    .await
}
#[tokio::test]
async fn callback() {
    let policy =
        "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'";
    assert!(source("server/personal-os/index.ts").contains(policy));
    check("/api/auth/callback", policy.into()).await
}
#[tokio::test]
async fn group_download_has_a_sandbox_fallback() {
    check(
        "/api/ext/v1/groups/group/files/file",
        "sandbox; default-src 'none'".into(),
    )
    .await
}

#[tokio::test]
async fn only_unambiguous_downloads_bypass_the_inline_content_check() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let l = seed_old(&f, "old").await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.register_resource(
            "ext",
            &hash("bot-token"),
            &Resource {
                destination: RouteTarget {
                    wid: l.wid,
                    target: Target::Legacy,
                },
                principal: "owner".into(),
                version: 1,
            },
            now() + 60000,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        for path in [
            "/api/ext/v1/attachments/id",
            "/api/ext/v1/groups/group/files/file",
            "/api/preview/raw",
        ] {
            for mime in [
                "application/pdf",
                "image/svg+xml",
                "application/xml",
                "text/xml",
                "text/html",
            ] {
                for mode in [
                    "download",
                    "copy",
                    "contract",
                    "regular",
                    "comma",
                    "semicolon",
                    "space",
                    "repeat",
                    "quoted",
                    "none",
                    "inline",
                    "joined",
                    "duplicate",
                    "invalid",
                ] {
                    let mut request = req(&format!("{path}?{mime}:{mode}"), "old", None);
                    if path.starts_with("/api/ext/") {
                        request
                            .headers_mut()
                            .insert("authorization", "Bearer bot-token".parse().unwrap());
                    }
                    let response = f.public.clone().oneshot(request).await.unwrap();
                    if path.starts_with("/api/ext/")
                        && matches!(mode, "download" | "quoted" | "copy" | "contract")
                    {
                        assert_eq!(response.status(), 200);
                        assert_eq!(response.headers()[CSP], "sandbox; default-src 'none'");
                        assert_eq!(to_bytes(response.into_body(), 64).await.unwrap(), "bytes");
                    } else {
                        assert_eq!(response.status(), 403, "{path} {mime} {mode}");
                    }
                }
            }
        }
    })
    .await
}
#[tokio::test]
async fn missing_sandbox_drops_body() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let l = seed_old(&f, "old").await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.register_resource(
            "site",
            &hash("t"),
            &Resource {
                destination: RouteTarget {
                    target: Target::Legacy,
                    wid: l.wid,
                },
                principal: "owner".into(),
                version: 1,
            },
            now() + 60000,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        for path in [
            "/api/cli-agents/site/t/missing",
            "/api/future/empty",
            "/api/future/weak",
            "/api/future/unsafe",
        ] {
            let r = f
                .public
                .clone()
                .oneshot(req(path, "old", None))
                .await
                .unwrap();
            assert_eq!(r.status(), 403);
            assert_ne!(
                to_bytes(r.into_body(), 64000).await.unwrap().as_ref(),
                b"untrusted"
            );
        }
    })
    .await
}
