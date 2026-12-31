use super::*;
use axum::http::{HeaderMap, HeaderValue, Method};
mod preview;
mod range;
mod search;
// Use the D14 lexer unchanged until its shared preview API is exported.
#[allow(clippy::duplicate_mod)]
#[path = "../attachments/syntax.rs"]
mod syntax;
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
    /// Revoke only this workspace's CLI image route. Ok requires G to
    /// confirm a terminal revocation, including against late registration.
    /// Missing or ambiguous mappings must leave the W tombstone pending.
    fn revoke_image<'a>(
        &'a self,
        _ctx: &'a WorkspaceContext,
        _digest: String,
        _call: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn origin(&self, device: &str) -> Result<String>;
    /// A host adapter may return a handle only after checking the canonical
    /// path against its authorized directories. Never open an RPC path here.
    fn local_media<'a>(
        &'a self,
        _device: &'a str,
        _path: &'a str,
        _call: &'a Call,
    ) -> Pending<'a, Option<tokio::fs::File>> {
        Box::pin(async { Ok(None) })
    }
    fn signed_get(&self, _object: &str) -> Result<Option<String>> {
        Ok(None)
    }
    fn object(&self, id: &str) -> Result<String>;
    fn archived_image_object(&self, id: &str) -> Result<String> {
        self.object(&core_store::domains::attachments::ObjectOwner::Cli.object_id(id))
    }
    fn form(&self, object: &str, size: usize, expires: i64) -> Result<Option<(String, Value)>>;
    /// Verify object length, fetch only the requested first record by Range,
    /// and return its strong ETag. Never fall back to a full download.
    fn prefix<'a>(
        &'a self,
        object: &'a str,
        size: usize,
        length: usize,
        call: &'a Call,
    ) -> Pending<'a, (Vec<u8>, String)>;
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
    pub(super) signing: Arc<crate::domains::attachments::oss::ImageTickets>,
    syncing: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    publishing: Mutex<HashMap<String, watch::Receiver<()>>>,
    sites: Mutex<HashMap<String, Site>>,
}
impl Files {
    pub(super) fn image_lock(&self, id: &str) -> Result<Arc<tokio::sync::Mutex<()>>> {
        let mut locks = self.syncing.lock().map_err(|_| CoreError::Internal)?;
        locks.retain(|_, v| v.strong_count() > 0);
        if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
            return Ok(lock);
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(id.into(), Arc::downgrade(&lock));
        Ok(lock)
    }
    pub fn close_session(&self, session: &str) -> Result<()> {
        self.sites
            .lock()
            .map_err(|_| CoreError::Internal)?
            .retain(|_, s| s.owner.session().is_none_or(|o| o.id != session));
        Ok(())
    }
    pub fn new(resources: Arc<dyn Resources>, signing: &[u8]) -> Result<Self> {
        Ok(Self::with_tickets(
            resources,
            Arc::new(crate::domains::attachments::oss::ImageTickets::new(
                signing,
            )?),
        ))
    }
    pub(crate) fn with_tickets(
        resources: Arc<dyn Resources>,
        signing: Arc<crate::domains::attachments::oss::ImageTickets>,
    ) -> Self {
        Self {
            resources,
            signing,
            syncing: Mutex::default(),
            publishing: Mutex::default(),
            sites: Mutex::default(),
        }
    }
}
fn valid_site_token_for_mode(token: &str, mode: &core_domain::site::account::RouteMode) -> bool {
    let Some(raw) = core_domain::site::account::unrouted_resource_for_mode(token, mode) else {
        return false;
    };
    raw.len() == 43
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
#[cfg(test)]
fn valid_site_token_for(token: &str, canary: bool, slot: Option<&str>) -> bool {
    let Some(raw) = core_domain::site::account::unrouted_resource_for(token, canary, slot) else {
        return false;
    };
    raw.len() == 43
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn valid_site_token(token: &str) -> bool {
    let Ok(mode) = core_domain::site::account::route_mode() else {
        return false;
    };
    valid_site_token_for_mode(token, &mode)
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
    let (start, relative) = path.split_at_checked(prefix.len())?;
    if start != prefix
        && !((prefix.as_bytes().get(1) == Some(&b':') || prefix.starts_with("//"))
            && start.eq_ignore_ascii_case(&prefix))
    {
        return None;
    }
    relative.split('/').all(safe).then(|| relative.to_owned())
}
/// A site ticket grants access to sibling files, so a single-file grant
/// outside the session cwd must never be promoted to a directory grant.
pub(super) fn site_entry(cwd: &str, resolved: &str) -> Result<String> {
    let root = cwd.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let components = if let Some(unc) = root.strip_prefix("//") {
        let mut path = unc.splitn(3, '/');
        if !path.next().is_some_and(safe) || !path.next().is_some_and(safe) {
            return Err(CoreError::Forbidden);
        }
        path.next()
    } else if root.as_bytes().get(1..3) == Some(b":/") && root.as_bytes()[0].is_ascii_alphabetic() {
        root.get(3..)
    } else {
        root.strip_prefix('/')
    };
    if !components.is_some_and(|p| p.split('/').all(safe)) || classify(resolved).0 != "html" {
        return Err(CoreError::Forbidden);
    }
    relative(root, resolved).ok_or(CoreError::Forbidden)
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
    let ext = path
        .rsplit(['/', '\\'])
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .filter(|(base, _)| !base.is_empty())
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => ("html", "text/html; charset=utf-8"),
        "xhtml" => ("html", "application/xhtml+xml; charset=utf-8"),
        "md" => ("markdown", "text/plain; charset=utf-8"),
        "markdown" | "mdown" | "mkd" | "mdx" => ("markdown", "application/octet-stream"),
        "webmanifest" => ("text", "application/manifest+json; charset=utf-8"),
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
pub(super) fn bytes(v: &Value) -> Result<Vec<u8>> {
    STANDARD
        .decode(v["data"].as_str().ok_or(CoreError::Invalid)?)
        .map_err(|_| CoreError::Invalid)
}
impl Hub {
    pub fn close_file_session(&self, session: &str) -> Result<()> {
        self.files()?.close_session(session)
    }
    pub fn bind_files(&self, f: Files) -> Result<()> {
        self.0.files.set(f).map_err(|_| CoreError::Conflict)
    }
    // A one-shot GET can arrive before sink.flush notifies the producer.
    // Only that producer holds the sender, until publication commits or the
    // write is rejected. Waiters never publish, and own no SQL or map lock.
    pub(crate) fn image_write(
        &self,
        copies: &[(String, Image)],
    ) -> Result<Option<watch::Sender<()>>> {
        if copies.is_empty() {
            return Ok(None);
        }
        let mut map = self
            .files()?
            .publishing
            .lock()
            .map_err(|_| CoreError::Internal)?;
        map.retain(|_, rx| rx.has_changed().is_ok());
        let (tx, rx) = watch::channel(());
        for (_, image) in copies {
            map.insert(image.id.clone(), rx.clone());
        }
        Ok(Some(tx))
    }
    async fn wait_for_image_write(
        &self,
        ctx: &WorkspaceContext,
        id: &str,
        ticket: &str,
        call: &Call,
    ) -> Result<()> {
        let f = self.files()?;
        if ctx.wid() != self.0.job.wid()
            || ctx.cut_epoch() != self.0.job.cut_epoch()
            || !f.signing.valid(id, ticket, now_ms())
        {
            return Err(CoreError::Forbidden);
        }
        let pending = f
            .publishing
            .lock()
            .map_err(|_| CoreError::Internal)?
            .get(id)
            .cloned();
        if let Some(mut pending) = pending {
            tokio::select! {
                biased;
                _=call.cancel.cancelled()=>return Err(CoreError::Busy),
                _=tokio::time::sleep_until(call.deadline)=>return Err(CoreError::Timeout),
                _=pending.changed()=>{}
            }
            call.check()?;
        }
        // Both device_download and image validate the ticket again before reading.
        Ok(())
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
        let textual = matches!(kind, "text" | "html" | "markdown")
            || classify(path).1.starts_with("image/svg+");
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
        let (kind, mime) = classify(path);
        let textual =
            matches!(kind, "text" | "html" | "markdown") || mime.starts_with("image/svg+");
        let mut v = json!({"path":path,"name":path.rsplit(['/','\\']).next(),"kind":kind,"size":read["size"],"updatedAt":read["mtime"],"truncated":textual&&read["truncated"]==true});
        if textual {
            let data = bytes(&read)?;
            return tokio::task::spawn_blocking(move || preview::source(v, data))
                .await
                .map_err(|_| CoreError::Internal);
        }
        if matches!(kind, "audio" | "video") && self.local_host(string(q, "key")?)? {
            v["streamable"] = json!(true);
        }
        Ok(v)
    }
    fn local_host(&self, key: &str) -> Result<bool> {
        Ok(self.gateway()?.owner.host.as_deref() == Some(split(key)?.0))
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
        let root = string(&s, "cwd")?;
        let rel = site_entry(root, resolved)?;
        let token = core_domain::site::account::try_routed(URL_SAFE_NO_PAD.encode(random()?))?;
        let now = now_ms();
        let digest = hash(&token);
        let f = self.files()?;
        f.resources
            .register(ctx, "site", digest.clone(), now + 7200000, call)
            .await?;
        self.owner(ctx, call).await?;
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
fn isolated(reply: http::Reply, csp: &'static str) -> http::Reply {
    // Render here. ApiError::into_response only attaches a marker, which
    // the outer renderer replaces wholesale, dropping our isolation headers.
    let mut response = reply.unwrap_or_else(|err| match err.0 {
        CoreError::TooLarge => {
            (axum::http::StatusCode::PAYLOAD_TOO_LARGE, "File too large").into_response()
        }
        CoreError::NotFound if csp == SITE_CSP => {
            (axum::http::StatusCode::NOT_FOUND, "Not found").into_response()
        }
        other => crate::http::errors::api(other),
    });
    let h = response.headers_mut();
    h.insert("content-security-policy", HeaderValue::from_static(csp));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.entry("cache-control")
        .or_insert(HeaderValue::from_static("private, no-store"));
    Ok(response)
}

pub(super) async fn raw(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    LegacyQuery(q): LegacyQuery<HashMap<String, String>>,
    method: Method,
    headers: HeaderMap,
) -> http::Reply {
    isolated(
        async {
            let h = app.service::<Hub>()?;
            h.owner(&ctx, &call).await?;
            let v = json!(q);
            let key = string(&v, "key")?;
            let path = string(&v, "path")?;
            let download = v["download"] == "1";
            if !download && matches!(classify(path).0, "video" | "audio") && h.local_host(key)? {
                let meta = h.file(&ctx, &call, key, path, None, 1).await?;
                let resolved = string(&meta, "path")?;
                let (kind, mime) = classify(resolved);
                if matches!(kind, "video" | "audio")
                    && let Some(file) = h
                        .files()?
                        .resources
                        .local_media(split(key)?.0, resolved, &call)
                        .await?
                {
                    h.owner(&ctx, &call).await?;
                    return Ok(range::Source::Local(file)
                        .serve(
                            &headers,
                            &method,
                            mime,
                            resolved.rsplit(['/', '\\']).next(),
                            false,
                            true,
                        )
                        .await?);
                }
            }
            let read = h.file(&ctx, &call, key, path, None, RAW).await?;
            h.owner(&ctx, &call).await?;
            if read["truncated"] != false {
                return Ok((
                    axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                    "文件超过 8 MB，请在电脑上打开",
                )
                    .into_response());
            }
            let path = string(&read, "path")?;
            Ok(range::Source::Bytes(bytes(&read)?.into())
                .serve(
                    &headers,
                    &method,
                    classify(path).1,
                    path.rsplit(['/', '\\']).next(),
                    download,
                    false,
                )
                .await?)
        }
        .await,
        RAW_CSP,
    )
}
pub(super) async fn site(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    uri: Uri,
) -> http::Reply {
    isolated(
        async {
            let h = app.service::<Hub>()?;
            let (token, path) = uri
                .path()
                .strip_prefix("/api/cli-agents/site/")
                .and_then(|p| p.split_once('/'))
                .ok_or(CoreError::NotFound)?;
            if !valid_site_token(token) || path.len() > 49152 {
                return Err(CoreError::NotFound.into());
            }
            let digest = hash(token);
            let (site, target) = {
                let mut sites = h.files()?.sites.lock().map_err(|_| CoreError::Internal)?;
                let now = now_ms();
                let s = sites
                    .get_mut(&digest)
                    .filter(|s| s.valid(now) && s.owner.wid() == ctx.wid())
                    .ok_or(CoreError::NotFound)?;
                let target = target(&s.root, path).ok_or(CoreError::NotFound)?;
                s.used = now;
                (s.clone(), target)
            };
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
            h.owner(&site.owner, &call).await?;
            if !h
                .files()?
                .sites
                .lock()
                .map_err(|_| CoreError::Internal)?
                .get(&digest)
                .is_some_and(|s| s.valid(now_ms()))
            {
                return Err(CoreError::NotFound.into());
            }
            let mime = classify(string(&read, "path")?).1;
            Ok((
                [
                    ("Content-Type", mime),
                    ("Access-Control-Allow-Origin", "*"),
                    ("Cross-Origin-Resource-Policy", "cross-origin"),
                    ("Cache-Control", "no-store"),
                    ("Referrer-Policy", "no-referrer"),
                ],
                bytes(&read)?,
            )
                .into_response())
        }
        .await,
        SITE_CSP,
    )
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
    method: Method,
    headers: HeaderMap,
    LegacyQuery(q): LegacyQuery<HashMap<String, String>>,
) -> http::Reply {
    isolated(
        async {
            let h = app.service::<Hub>()?;
            let ticket = q.get("ticket").map(String::as_str);
            if let Some(t) = ticket
                && method == Method::GET
            {
                h.wait_for_image_write(&ctx, &id, t, &call).await?;
            }
            if let Some(t) = ticket
                && method == Method::GET
                && headers.get("accept").is_some_and(|v| v == media::OSS_MIME)
                && let Some(d) = h.device_download(&ctx, &id, t).await?
            {
                return Ok((
                    [("content-type", media::OSS_MIME), ("vary", "Accept")],
                    serde_json::to_vec(&d).map_err(|_| CoreError::Internal)?,
                )
                    .into_response());
            }
            let download = q.get("download").is_some_and(|v| v == "1");
            let preview =
                ticket.is_none() && !download && q.get("preview").is_some_and(|v| v == "1");
            let (mime, data) = h.image(&ctx, &id, ticket, preview, &call).await?;
            call.check()?;
            if let Some(t) = ticket {
                if !h.files()?.signing.valid(&id, t, now_ms()) {
                    return Err(CoreError::Forbidden.into());
                }
            } else {
                h.owner(&ctx, &call).await?
            }
            let video = mime.starts_with("video/");
            let default = match mime.as_str() {
                "video/quicktime" => "视频.mov",
                "video/webm" => "视频.webm",
                "video/mp4" => "视频.mp4",
                "image/jpeg" => "图片.jpg",
                "image/webp" => "图片.webp",
                _ => "图片.png",
            };
            let name = if download {
                let name = q
                    .get("name")
                    .map(|s| {
                        s.replace(['\\', '/', '\r', '\n', '\0'], "_")
                            .trim()
                            .chars()
                            .take(160)
                            .collect::<String>()
                    })
                    .unwrap_or_default();
                Some(if name.is_empty() {
                    default.to_string()
                } else {
                    name
                })
            } else {
                video.then(|| default.to_string())
            };
            let mut response = range::Source::Bytes(data.into())
                .serve(
                    &headers,
                    &method,
                    &mime,
                    name.as_deref(),
                    download,
                    video && !download,
                )
                .await?;
            if preview && response.status().is_success() {
                response.headers_mut().insert(
                    "cache-control",
                    HeaderValue::from_static("private, max-age=31536000, immutable"),
                );
                response
                    .headers_mut()
                    .insert("vary", HeaderValue::from_static("Cookie, Authorization"));
            }
            Ok(response)
        }
        .await,
        RAW_CSP,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn errors_never_lose_the_sandbox() {
        let r = isolated(Err(CoreError::NotFound.into()), SITE_CSP)
            .ok()
            .unwrap();
        assert_eq!(r.status(), 404);
        assert!(r.extensions().get::<CoreError>().is_none());
        let csp = r.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.starts_with("sandbox "));
        assert!(!csp.contains("allow-same-origin"));
        assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    }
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
        assert_eq!(
            site_entry(r"\\HOST\share\project", "//host/SHARE/Project/Home.html").unwrap(),
            "Home.html"
        );
        for (cwd, resolved) in [
            ("/a", "/a/secret.txt"),
            ("/a", "/etc/x.html"),
            ("/", "/index.html"),
            ("C:/", "C:/index.html"),
            ("//host/share", "//host/share/index.html"),
            ("/a", "/a/../outside.html"),
        ] {
            assert_eq!(site_entry(cwd, resolved), Err(CoreError::Forbidden));
        }
        assert!(relative("/a", "/abc/x").is_none());
        assert!(relative("/a", "/a/../etc").is_none());
    }
    #[test]
    fn site_token_canary_clue_preserves_random_width() {
        let raw = URL_SAFE_NO_PAD.encode(random().unwrap());
        let issued = core_domain::site::account::routed(raw.clone());
        assert!(valid_site_token(&raw));
        assert!(valid_site_token(&issued));
        assert_eq!(
            issued.starts_with("nxc1_"),
            cfg!(feature = "account-canary")
        );
        assert_eq!(
            valid_site_token(&format!("nxc1_{raw}")),
            cfg!(feature = "account-canary")
        );
        assert!(!valid_site_token(&format!("nxc1_nxc1_{raw}")));
        assert!(!valid_site_token("nxc1_short"));
        assert!(!valid_site_token(&format!("{}!", &raw[..42])));

        let slotted =
            core_domain::site::account::routed_for(raw.clone(), true, Some("0001")).unwrap();
        assert_eq!(slotted, format!("nxc2_0001_{raw}"));
        assert!(valid_site_token_for(&slotted, true, Some("0001")));
        assert!(!valid_site_token_for(&slotted, true, Some("0002")));
        assert!(!valid_site_token_for(&slotted, true, None));
        assert!(!valid_site_token_for(&slotted, false, None));
        assert!(!valid_site_token_for(
            &format!("nxc1_{raw}"),
            true,
            Some("0001")
        ));
        assert!(!valid_site_token_for(&raw, true, Some("0001")));
        assert!(!valid_site_token_for(
            &format!("nxc2_0001_nxc2_0001_{raw}"),
            true,
            Some("0001")
        ));
        assert!(!valid_site_token_for("nxc2_0001_short", true, Some("0001")));
        assert!(!valid_site_token_for(
            &format!("nxc2_0000_{raw}"),
            true,
            Some("0000")
        ));

        let fwd = core_domain::site::account::RouteMode::ForwardMigrated("a".repeat(64));
        let nxf1 = core_domain::site::account::routed_for_mode(raw.clone(), &fwd).unwrap();
        assert_eq!(nxf1, format!("nxf1_{raw}"));
        assert!(valid_site_token_for_mode(&nxf1, &fwd));
        assert!(!valid_site_token_for_mode(&raw, &fwd));
        assert!(!valid_site_token_for_mode(&format!("nxc1_{raw}"), &fwd));
        assert!(!valid_site_token_for_mode(&slotted, &fwd));
        assert!(!valid_site_token_for_mode(
            &format!("nxf1_nxf1_{raw}"),
            &fwd
        ));
        assert!(!valid_site_token_for_mode("nxf1_short", &fwd));
        assert!(!valid_site_token_for_mode(
            &nxf1,
            &core_domain::site::account::RouteMode::Canary
        ));
    }
}
