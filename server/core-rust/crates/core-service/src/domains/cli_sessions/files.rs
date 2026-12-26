use super::*;
use crate::http::{AppState, BoundedBody, LegacyPath, LegacyQuery, Required};
use axum::{extract::State, http::Uri, response::IntoResponse};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use core_domain::{
    domains::attachments::{MB, RAW, VIEW},
    legacy_digest::hash,
};
use ring::rand::{SecureRandom, SystemRandom};

const SITE_CSP: &str = "sandbox allow-scripts allow-forms allow-modals; default-src 'self' https: data: blob:; script-src 'self' 'unsafe-inline' 'unsafe-eval' https: data: blob:; style-src 'self' 'unsafe-inline' https: data:; img-src 'self' https: data: blob:; font-src 'self' https: data:; media-src 'self' https: data: blob:; connect-src 'self' https: data: blob:; worker-src 'self' blob:; frame-src 'self' https: data: blob:; form-action 'none'; base-uri 'self'; frame-ancestors 'self'";
const RAW_CSP: &str = "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'";

/// D02 registers the digest in the edge directory. D14 supplies the workspace
/// object namespace and short-lived forms. No client-supplied URL reaches I/O.
pub trait Resources: Send + Sync {
    fn register<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        kind: &'static str,
        digest: String,
        expires: i64,
        call: &'a Call,
    ) -> Pending<'a, ()>;
    fn origin(&self, device: &str) -> Result<String>;
    fn object(&self, id: &str) -> Result<String>;
    fn form(&self, object: &str, size: usize, expires: i64) -> Result<Option<(String, Value)>>;
    fn get<'a>(
        &'a self,
        object: &'a str,
        size: usize,
        etag: Option<&'a str>,
        call: &'a Call,
    ) -> Pending<'a, (Vec<u8>, String)>;
}
#[derive(Clone)]
struct Site {
    owner: WorkspaceContext,
    key: String,
    root: String,
    created: i64,
    used: i64,
}
impl Site {
    fn valid(&self, now: i64) -> bool {
        now - self.used < 1200000 && now - self.created < 7200000
    }
}
pub struct Files {
    pub(super) resources: Arc<dyn Resources>,
    pub(super) signing: ring::hmac::Key,
    sites: Mutex<HashMap<String, Site>>,
}
impl Files {
    pub fn new(resources: Arc<dyn Resources>, signing: &[u8]) -> Result<Self> {
        if signing.len() < 32 {
            return Err(CoreError::Invalid);
        }
        Ok(Self {
            resources,
            signing: ring::hmac::Key::new(ring::hmac::HMAC_SHA256, signing),
            sites: Mutex::default(),
        })
    }
}
pub(super) fn random() -> Result<[u8; 32]> {
    let mut b = [0; 32];
    SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| CoreError::Internal)?;
    Ok(b)
}
fn safe(part: &str) -> bool {
    !part.is_empty()
        && !part.ends_with(['.', ' '])
        && !part.contains(['/', '\\', ':', '\0'])
        && !part.chars().any(char::is_control)
}
fn decode(s: &str) -> Option<String> {
    let mut out = vec![];
    let mut b = s.bytes();
    while let Some(c) = b.next() {
        if c == b'%' {
            let a = (b.next()? as char).to_digit(16)?;
            let d = (b.next()? as char).to_digit(16)?;
            out.push((a * 16 + d) as u8)
        } else {
            out.push(c)
        }
    }
    String::from_utf8(out).ok().filter(|s| safe(s))
}
fn encode(s: &str) -> String {
    s.bytes()
        .map(|c| {
            if c.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&c) {
                (c as char).to_string()
            } else {
                format!("%{c:02X}")
            }
        })
        .collect()
}
fn relative(root: &str, path: &str) -> Option<String> {
    let root = root.replace('\\', "/");
    let path = path.replace('\\', "/");
    let prefix = format!("{}/", root.trim_end_matches('/'));
    if !prefix.starts_with('/') && prefix.as_bytes().get(1..3) != Some(b":/") {
        return None;
    }
    let relative = path.strip_prefix(&prefix)?;
    relative.split('/').all(safe).then(|| relative.to_owned())
}
fn target(root: &str, path: &str) -> Option<String> {
    let separator = if root.contains('\\') || root.as_bytes().get(1) == Some(&b':') {
        "\\"
    } else {
        "/"
    };
    let mut parts = path.split('/').collect::<Vec<_>>();
    if parts.last() == Some(&"") {
        *parts.last_mut()? = "index.html"
    }
    let parts = parts.into_iter().map(decode).collect::<Option<Vec<_>>>()?;
    Some(format!(
        "{}{}{}",
        root.trim_end_matches(['\\', '/']),
        separator,
        parts.join(separator)
    ))
}
fn classify(path: &str) -> (&'static str, &'static str) {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => ("html", "text/html; charset=utf-8"),
        "xhtml" => ("html", "application/xhtml+xml; charset=utf-8"),
        "md" | "markdown" | "mdown" | "mkd" | "mdx" => ("markdown", "text/plain; charset=utf-8"),
        "js" | "mjs" | "cjs" | "jsx" => ("text", "text/javascript; charset=utf-8"),
        "css" => ("text", "text/css; charset=utf-8"),
        "json" | "map" => ("text", "application/json; charset=utf-8"),
        "xml" => ("text", "application/xml; charset=utf-8"),
        "svg" => ("image", "image/svg+xml; charset=utf-8"),
        "png" => ("image", "image/png"),
        "jpg" | "jpeg" => ("image", "image/jpeg"),
        "webp" => ("image", "image/webp"),
        "gif" => ("image", "image/gif"),
        "bmp" => ("image", "image/bmp"),
        "avif" => ("image", "image/avif"),
        "ico" => ("image", "image/x-icon"),
        "mp4" | "m4v" => ("video", "video/mp4"),
        "webm" => ("video", "video/webm"),
        "mov" => ("video", "video/quicktime"),
        "mp3" => ("audio", "audio/mpeg"),
        "wav" => ("audio", "audio/wav"),
        "ogg" => ("audio", "audio/ogg"),
        "m4a" => ("audio", "audio/mp4"),
        "pdf" => ("pdf", "application/pdf"),
        "woff" => ("binary", "font/woff"),
        "woff2" => ("binary", "font/woff2"),
        "ttf" => ("binary", "font/ttf"),
        "otf" => ("binary", "font/otf"),
        "wasm" => ("binary", "application/wasm"),
        "zip" | "docx" | "doc" | "ppt" | "pptx" | "xls" | "xlsx" => {
            ("binary", "application/octet-stream")
        }
        "csv" => ("text", "text/csv; charset=utf-8"),
        "txt" => ("text", "text/plain; charset=utf-8"),
        _ => ("text", "application/octet-stream"),
    }
}
fn bytes(v: &Value) -> Result<Vec<u8>> {
    STANDARD
        .decode(v["data"].as_str().ok_or(CoreError::Invalid)?)
        .map_err(|_| CoreError::Invalid)
}
impl Hub {
    pub fn bind_files(&self, f: Files) -> Result<()> {
        self.0.files.set(f).map_err(|_| CoreError::Conflict)
    }
    pub(super) fn files(&self) -> Result<&Files> {
        self.0.files.get().ok_or(CoreError::MissingService)
    }
    async fn file(
        &self,
        ctx: &WorkspaceContext,
        call: &Call,
        key: &str,
        path: &str,
        root: Option<&str>,
        limit: usize,
    ) -> Result<Value> {
        let (d, r) = split(key)?;
        if path.is_empty() || path.encode_utf16().count() > 4096 || path.contains('\0') {
            return Err(CoreError::Invalid);
        }
        let mut args = json!({"ref":r,"path":path,"maxBytes":limit});
        if let Some(root) = root {
            args["root"] = json!(root)
        }
        let result = self
            .op(ctx, &Uuid::new_v4().to_string(), d, "file", args, call)
            .await?;
        let resolved = string(&result, "path")?;
        if root.is_some_and(|root| relative(root, resolved).is_none()) {
            return Err(CoreError::Forbidden);
        }
        if bytes(&result)?.len() > limit {
            return Err(CoreError::TooLarge);
        }
        Ok(result)
    }
    pub(super) async fn file_view(
        &self,
        ctx: &WorkspaceContext,
        call: &Call,
        q: &Value,
    ) -> Result<Value> {
        let path = string(q, "path")?;
        let (kind, _) = classify(path);
        let textual = matches!(kind, "text" | "html" | "markdown") || path.ends_with(".svg");
        let read = self
            .file(
                ctx,
                call,
                string(q, "key")?,
                path,
                None,
                if textual { VIEW } else { 1 },
            )
            .await?;
        let path = string(&read, "path")?;
        let mut v = json!({"path":path,"name":path.rsplit(['/','\\']).next(),"kind":kind,"size":read["size"],"updatedAt":read["mtime"],"truncated":textual&&read["truncated"]==true});
        if textual {
            let b = bytes(&read)?;
            if b.contains(&0) {
                v["kind"] = json!("binary");
                v["truncated"] = json!(false)
            } else {
                v["content"] = json!(String::from_utf8_lossy(&b))
            }
        }
        Ok(v)
    }
    pub(super) async fn issue_site(
        &self,
        ctx: &WorkspaceContext,
        call: &Call,
        q: &Value,
    ) -> Result<Value> {
        let key = string(q, "key")?;
        let path = string(q, "path")?;
        if classify(path).0 != "html" {
            return Err(CoreError::Invalid);
        }
        let s = self
            .sessions(ctx, Some(key))
            .await?
            .pop()
            .ok_or(CoreError::NotFound)?;
        let read = self.file(ctx, call, key, path, None, 1).await?;
        let resolved = string(&read, "path")?;
        let cwd = s["cwd"].as_str().unwrap_or("");
        let root = if relative(cwd, resolved).is_some() && !cwd.is_empty() {
            cwd
        } else {
            let i = resolved.rfind(['/', '\\']).ok_or(CoreError::Invalid)?;
            &resolved[..=i]
        };
        let rel = relative(root, resolved).ok_or(CoreError::Invalid)?;
        let token = URL_SAFE_NO_PAD.encode(random()?);
        let now = now_ms();
        let digest = hash(&token);
        let f = self.files()?;
        f.resources
            .register(ctx, "site", digest.clone(), now + 7200000, call)
            .await?;
        let mut sites = f.sites.lock().map_err(|_| CoreError::Internal)?;
        sites.retain(|_, s| s.valid(now));
        let mine = sites
            .iter()
            .filter(|(_, s)| s.owner.session() == ctx.session());
        if mine.clone().count() >= 40
            && let Some(old) = mine.min_by_key(|(_, s)| s.used).map(|(k, _)| k.clone())
        {
            sites.remove(&old);
        }
        sites.insert(
            digest,
            Site {
                owner: ctx.clone(),
                key: key.into(),
                root: root.into(),
                created: now,
                used: now,
            },
        );
        Ok(
            json!({"url":format!("/api/cli-agents/site/{token}/{}",rel.split('/').map(encode).collect::<Vec<_>>().join("/")),"path":resolved}),
        )
    }
}
pub(super) async fn raw(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    LegacyQuery(q): LegacyQuery<HashMap<String, String>>,
) -> http::Reply {
    let h = app.service::<Hub>()?;
    h.owner(&ctx, &call).await?;
    let v = json!(q);
    let read = h
        .file(
            &ctx,
            &call,
            string(&v, "key")?,
            string(&v, "path")?,
            None,
            RAW,
        )
        .await?;
    if read["truncated"] != false {
        return Ok((
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            "文件超过 8 MB，请在电脑上打开",
        )
            .into_response());
    }
    let path = string(&read, "path")?;
    let download = v["download"] == "1";
    let disp = format!(
        "{}; filename*=UTF-8''{}",
        if download { "attachment" } else { "inline" },
        encode(path.rsplit(['/', '\\']).next().unwrap_or(""))
    );
    Ok((
        [
            (
                "Content-Type",
                if download {
                    "application/octet-stream"
                } else {
                    classify(path).1
                },
            ),
            ("Content-Security-Policy", RAW_CSP),
            ("Content-Disposition", &disp),
            ("Cache-Control", "private, no-store"),
        ],
        bytes(&read)?,
    )
        .into_response())
}
pub(super) async fn site(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    uri: Uri,
) -> http::Reply {
    let h = app.service::<Hub>()?;
    let (token, path) = uri
        .path()
        .strip_prefix("/api/cli-agents/site/")
        .and_then(|p| p.split_once('/'))
        .ok_or(CoreError::NotFound)?;
    let site = {
        let mut sites = h.files()?.sites.lock().map_err(|_| CoreError::Internal)?;
        let now = now_ms();
        let s = sites
            .get_mut(&hash(token))
            .filter(|s| s.valid(now) && s.owner.wid() == ctx.wid())
            .ok_or(CoreError::NotFound)?;
        s.used = now;
        s.clone()
    };
    let target = target(&site.root, path).ok_or(CoreError::NotFound)?;
    h.owner(&site.owner, &call).await?;
    let read = h
        .file(
            &site.owner,
            &call,
            &site.key,
            &target,
            Some(&site.root),
            RAW,
        )
        .await?;
    if read["truncated"] != false {
        return Err(CoreError::TooLarge.into());
    }
    let mime = classify(string(&read, "path")?).1;
    Ok((
        [
            ("Content-Type", mime),
            ("Content-Security-Policy", SITE_CSP),
            ("Access-Control-Allow-Origin", "*"),
            ("Cross-Origin-Resource-Policy", "cross-origin"),
            ("Cache-Control", "no-store"),
            ("Referrer-Policy", "no-referrer"),
        ],
        bytes(&read)?,
    )
        .into_response())
}
pub(super) async fn upload(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    uri: Uri,
    LegacyQuery(q): LegacyQuery<HashMap<String, String>>,
    input: BoundedBody,
) -> http::Reply {
    let h = app.service::<Hub>()?;
    h.owner(&ctx, &call).await?;
    let q = json!(q);
    let key = string(&q, "key")?;
    let (d, r) = split(key)?;
    let bytes = input.read().await?;
    if uri.path().ends_with("/attach") {
        let name = string(&q, "name")?;
        if name.trim().is_empty() || name.encode_utf16().count() > 200 || bytes.len() > 8 * MB {
            return Err(CoreError::Invalid.into());
        }
        return http::response(
            h.op(
                &ctx,
                &ctx.request_id().to_string(),
                d,
                "attach",
                json!({"ref":r,"name":name,"data":STANDARD.encode(bytes)}),
                &call,
            )
            .await,
        );
    }
    http::response(h.upload_image(&ctx, key, &bytes, &call).await)
}
pub(super) async fn image(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    LegacyPath(id): LegacyPath<String>,
    LegacyQuery(q): LegacyQuery<HashMap<String, String>>,
) -> http::Reply {
    let h = app.service::<Hub>()?;
    let (mime, data) = h
        .image(&ctx, &id, q.get("ticket").map(String::as_str), &call)
        .await?;
    Ok((
        [
            ("Content-Type", mime.as_str()),
            ("Cache-Control", "private, no-store"),
            ("Content-Security-Policy", RAW_CSP),
        ],
        data,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confined() {
        for s in [
            "../a",
            "%2e%2e/x",
            "%2Fetc",
            "foo%5cbar",
            "x%00",
            "C%3a/a",
            "a//b",
            "..%20/x",
            "file%3Astream",
            "%zz",
        ] {
            assert_eq!(target("/home", s), None)
        }
        assert_eq!(
            target("C:\\a", "sub/").as_deref(),
            Some("C:\\a\\sub\\index.html")
        );
        assert!(relative("/a", "/abc/x").is_none());
        assert!(relative("/a", "/a/../etc").is_none());
    }
}
