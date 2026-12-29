//! D01. UI files are the immutable, already-built release tree. Never
//! decode and re-encode HTML or inject a different bootstrap script.
use crate::http::{self, Route, Timeout};
use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use core_domain::{CoreError, Result};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
pub(crate) mod compression;
mod updates;
pub use updates::{Downloads, Mirror};
#[cfg(test)]
pub(crate) mod tests;
type Answer = std::result::Result<Response, http::ApiError>;

pub struct Assets {
    pub root: Option<PathBuf>,
    pub origin: String,
    pub object_storage: bool,
    pub account_workspaces: bool,
    pub downloads: std::sync::Arc<Downloads>,
    cache: compression::Cache,
}
impl Assets {
    pub fn new(
        root: Option<&Path>,
        origin: &str,
        object_storage: bool,
        account_workspaces: bool,
        downloads: Downloads,
    ) -> Result<Self> {
        let root = root
            .map(|p| p.canonicalize().map_err(|_| CoreError::Invalid))
            .transpose()?;
        if root.as_ref().is_some_and(|p| !p.is_dir())
            || url::Url::parse(origin)
                .map_err(|_| CoreError::Invalid)?
                .origin()
                .ascii_serialization()
                != origin
        {
            return Err(CoreError::Invalid);
        }
        Ok(Self {
            root,
            origin: origin.into(),
            object_storage,
            account_workspaces,
            downloads: std::sync::Arc::new(downloads),
            cache: Default::default(),
        })
    }
}
const fn public(path: &'static str) -> Route {
    Route::new(path, Timeout::Normal, || get(resource)).public()
}
pub const ROUTES: &[Route] = &[
    Route::new("/health", Timeout::Normal, || any(resource)).public(),
    public("/api/client/downloads"),
    public("/api/client/update"),
    public("/api/client/linux/install.sh"),
    Route::new(
        "/api/client/installer/{platform}/{file}",
        Timeout::Long,
        || get(resource),
    )
    .public(),
    public("/connect/{guide}"),
    public("/html-preview.html"),
];
pub const STATIC_ROUTES: &[Route] = &[
    Route::new("/", Timeout::Normal, || any(file)).public(),
    Route::new("/{*path}", Timeout::Normal, || any(file)).public(),
];
pub(crate) fn template(s: &str) -> String {
    s.replace("\r\n", "\n")
}
pub(crate) fn preview_policy() -> String {
    format!(
        "{}; sandbox allow-scripts; frame-ancestors 'self'",
        include_str!("templates/preview-csp.txt").trim_end()
    )
}
fn answer(mime: &'static str, cache: &'static str, body: impl Into<Body>) -> Response {
    (
        [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, cache)],
        body.into(),
    )
        .into_response()
}
async fn resource(State(state): State<http::AppState>, req: Request) -> Answer {
    let assets = state.service::<Assets>()?;
    let path = req.uri().path();
    if req.method() == "HEAD"
        && matches!(
            path,
            "/html-preview.html" | "/api/client/downloads" | "/api/client/update"
        )
    {
        return Err(CoreError::NotFound.into());
    }
    let origin = req
        .extensions()
        .get::<RequestOrigin>()
        .map_or(assets.origin.as_str(), |o| o.0.as_str());
    match path {
        "/health" => {
            let mut body = json!({"app":"NexBot","backend":"personal-os","runtime":"pi/1.0.4","attachmentStorage":if assets.object_storage{"oss"}else{"database"}});
            if assets.account_workspaces {
                body["accountWorkspaces"] = json!(true)
            }
            Ok(http::legacy(LegacyResponse { status: 200, body }))
        }
        "/html-preview.html" => {
            let mut r = answer(
                "text/html; charset=utf-8",
                "no-store",
                template(include_str!("templates/preview.txt"))
                    .trim_end_matches('\n')
                    .to_owned(),
            );
            r.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_str(&preview_policy()).map_err(|_| CoreError::Internal)?,
            );
            Ok(r)
        }
        "/api/client/linux/install.sh" => Ok(answer(
            "text/x-shellscript; charset=utf-8",
            "no-store",
            template(include_str!("templates/linux.txt")).replace("@@ORIGIN@@", origin),
        )),
        _ if path.starts_with("/connect/") => {
            let raw = match path {
                "/connect/api.md" => include_str!("templates/api.txt"),
                "/connect/muse.md" => include_str!("templates/muse.txt"),
                "/connect/grok.md" => include_str!("templates/grok.txt"),
                "/connect/dot.md" => include_str!("templates/dot.txt"),
                _ => return Err(CoreError::NotFound.into()),
            };
            let host = assets.origin.split_once("://").ok_or(CoreError::Invalid)?.1;
            let body = template(raw)
                .replace("@@ORIGIN@@", &assets.origin)
                .replace("@@HOST@@", host);
            Ok(answer("text/markdown; charset=utf-8", "no-store", body))
        }
        _ => {
            let origin = origin.to_owned();
            assets.downloads.serve(req, &origin).await
        }
    }
}
#[derive(Clone)]
pub struct RequestOrigin(pub String);
fn missing() -> Response {
    StatusCode::NOT_FOUND.into_response()
}
async fn file(State(state): State<http::AppState>, req: Request) -> Answer {
    let assets = state.service::<Assets>()?;
    let Some(root) = &assets.root else {
        return Ok(missing());
    };
    let path = req.uri().path();
    let entry = matches!(path, "/" | "/index.html" | "/personal.html");
    let relative = percent_encoding::percent_decode_str(if path == "/" {
        "index.html"
    } else {
        path.trim_start_matches('/')
    })
    .decode_utf8()
    .map_err(|_| CoreError::Invalid)?;
    if relative.contains(['\\', '\0', ':'])
        || Path::new(relative.as_ref())
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Ok(missing());
    }
    let Ok(name) = tokio::fs::canonicalize(root.join(relative.as_ref())).await else {
        return Ok(missing());
    };
    if !name.starts_with(root) {
        return Ok(missing());
    }
    let Ok(info) = tokio::fs::metadata(&name).await else {
        return Ok(missing());
    };
    if !info.is_file() {
        return Ok(missing());
    }
    let ext = name
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or_default();
    let mime = match ext {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    };
    let cache = if path.starts_with("/assets/") {
        "public, max-age=31536000, immutable"
    } else if path.starts_with("/companions/")
        || path.starts_with("/feishu-avatars/")
        || path == "/feishu-logo.png"
    {
        "public, max-age=300"
    } else {
        "no-cache"
    };
    let vary = info.len() >= 1400
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "html" | "js" | "mjs" | "css" | "svg" | "txt" | "json"
        );
    let coding = if vary {
        compression::select(req.headers())
    } else {
        None
    };
    let (data, encoded) = assets.cache.load(&name, &info, coding).await?;
    let mut r = answer(mime, cache, data.clone());
    let h = r.headers_mut();
    h.insert(header::CONTENT_LENGTH, data.len().into());
    if vary {
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if let Some(c) = encoded {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(c));
    }
    if entry {
        h.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );
    }
    Ok(r)
}
