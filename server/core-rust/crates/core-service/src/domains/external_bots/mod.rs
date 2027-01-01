use crate::http::{
    ApiError, AppState, BoundedBody, LegacyPath, LegacyQuery, Required, Route, Timeout, jobs,
    legacy,
};
use axum::{
    extract::{MatchedPath, State},
    http::{HeaderMap, Method, header},
    response::{IntoResponse, Response},
};
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
    domains::{
        external_bots::{
            self as ext,
            mcp::{Request, Rpc},
            *,
        },
        vault::VaultKey,
    },
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    domains::external_bots::Services,
    postgres::{PgRead, PgWrite},
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    sync::Notify,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;
mod resources;
mod routes;
mod worker;
pub use routes::ROUTES;
pub use worker::JOBS;
pub(crate) struct OrganizerAuthorization(pub core_domain::access::WorkspaceContext);
pub struct External {
    pub port: Box<dyn Runtime<PgWrite>>,
    pub reader: Box<dyn ExternalReader<PgRead>>,
    pub transport: Box<dyn net::Transport>,
    pub origin: String,
    pub groups: Option<Arc<crate::domains::groups::Groups>>,
    pub signals: Signals,
}
impl External {
    pub(crate) fn services<'a>(&'a self, key: &'a VaultKey) -> Services<'a> {
        Services {
            port: &*self.port,
            key,
            origin: &self.origin,
            groups: self.groups.as_ref().map(|g| &*g.0),
        }
    }
}
type Queue = HashMap<(Uuid, String), VecDeque<Arc<Notify>>>;
type Presence = HashMap<(Uuid, String, bool), (String, i64)>;
#[derive(Default)]
pub struct Signals(Mutex<Queue>, Mutex<Presence>);
struct Slot<'a>(&'a Signals, (Uuid, String), Arc<Notify>);
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.0.0.lock()
            && let Some(q) = map.get_mut(&self.1)
        {
            q.retain(|n| !Arc::ptr_eq(n, &self.2));
            if q.is_empty() {
                map.remove(&self.1);
            }
        }
    }
}
impl Signals {
    // GET handlers never open a writer just to persist presence. The sweep
    // coalesces timestamps and checks the same credential before publishing.
    fn seen(&self, ctx: &WorkspaceContext, hash: &str, signal: bool) {
        if let Principal::ExternalBot(bot) = ctx.principal()
            && let Ok(mut seen) = self.1.lock()
        {
            let key = (ctx.wid(), bot.clone(), signal);
            if seen.len() < 4096 || seen.contains_key(&key) {
                seen.insert(
                    key,
                    (hash.to_owned(), core_domain::domains::sync_push::now_ms()),
                );
            }
        }
    }
    fn take_seen(&self, wid: Uuid) -> Vec<(String, bool, String, i64)> {
        let mut rows = vec![];
        if let Ok(mut seen) = self.1.lock() {
            seen.retain(|(w, bot, signal), (hash, at)| {
                if *w != wid || rows.len() >= 64 {
                    return true;
                }
                rows.push((bot.clone(), *signal, hash.clone(), *at));
                false
            });
        }
        rows
    }
    fn enter(&self, key: (Uuid, String)) -> Result<Slot<'_>> {
        let mut map = self.0.lock().map_err(|_| CoreError::Internal)?;
        let q = map.entry(key.clone()).or_default();
        if q.len() >= 3
            && let Some(old) = q.pop_front()
        {
            old.notify_one()
        }
        let next = Arc::new(Notify::new());
        q.push_back(next.clone());
        Ok(Slot(self, key, next))
    }
}
struct Run<'a> {
    state: &'a AppState,
    ctx: &'a WorkspaceContext,
    call: &'a Call,
    external: &'a External,
    svc: Services<'a>,
}
impl Run<'_> {
    async fn write(&self) -> Result<PgWrite> {
        let store = self.state.store()?;
        let f = self.ctx.claim(store, self.call).await?;
        store.write(self.ctx, &f).await
    }
    async fn signal(&self, external: &External, hash: &str, v: &Value) -> Result<Value> {
        let Principal::ExternalBot(bot) = self.ctx.principal() else {
            return Err(CoreError::Forbidden);
        };
        #[cfg(feature = "site")]
        if crate::compose::memory_admin::dedicated(self.ctx.wid(), bot) {
            self.state
                .store()?
                .read(self.ctx)
                .await?
                .verify_muse_worker(hash, true)
                .await?;
            external.signals.seen(self.ctx, hash, true);
            let wait = clamp(&v["wait"], 0, 0, 25);
            let after = v["after"]
                .as_str()
                .filter(|s| s.len() <= 64)
                .unwrap_or_default();
            let until = Instant::now() + Duration::from_secs(wait as u64);
            let mut slot = None;
            let mut ended = false;
            loop {
                let changed = crate::compose::platform_jobs::changed();
                let signal =
                    crate::compose::platform_jobs::poll(self.ctx.wid(), bot, Op::Signal, "", v)
                        .await?;
                if ended || wait == 0 || signal["wake"] == true && signal["token"] != after {
                    return Ok(signal);
                }
                if slot.is_none() {
                    slot = Some(external.signals.enter((self.ctx.wid(), bot.clone()))?);
                }
                let current = slot.as_ref().ok_or(CoreError::Internal)?;
                ended = tokio::select! {
                    _=self.state.shutdown.cancelled()=>return Err(CoreError::StaleFence),
                    _=current.2.notified()=>true,
                    _=changed=>false,
                    _=tokio::time::sleep_until(until)=>true
                };
                self.state
                    .store()?
                    .read(self.ctx)
                    .await?
                    .verify_muse_worker(hash, true)
                    .await?;
            }
        }
        let mut rx = self.state.store()?.subscribe();
        let first = self
            .state
            .store()?
            .read(self.ctx)
            .await?
            .external_signal_read(&*external.reader, hash)
            .await?;
        external.signals.seen(self.ctx, hash, true);
        let wait = clamp(&v["wait"], 0, 0, 25);
        let after = v["after"]
            .as_str()
            .filter(|s| s.encode_utf16().count() <= 64)
            .unwrap_or("");
        if wait == 0 || first["wake"] == true && first["token"] != after {
            return Ok(first);
        }
        let slot = external.signals.enter((self.ctx.wid(), bot.clone()))?;
        let until = Instant::now() + Duration::from_secs(wait as u64);
        loop {
            let end = tokio::select! {
            _=slot.2.notified()=>true,
            _=self.state.shutdown.cancelled()=>return Ok(json!({"wake":false,"token":"","seq":0})),
            _=tokio::time::sleep_until(until)=>true,
            _=sleep(Duration::from_secs(1))=>false,
            notice=rx.recv()=>{if notice.is_ok_and(|n|n.topic!=SIGNAL){continue}false}
            };
            let latest = match async {
                self.state
                    .store()?
                    .read(self.ctx)
                    .await?
                    .external_signal_read(&*external.reader, hash)
                    .await
            }
            .await
            {
                Err(CoreError::Busy) if !end && Instant::now() < until => continue,
                result => result?,
            };
            if end || latest != first || Instant::now() >= until {
                return Ok(latest);
            }
        }
    }
    async fn complete(
        &self,
        r: &Request,
        auth: Option<&str>,
        mut reply: ext::Response,
    ) -> Result<ext::Response> {
        if let ext::Response::Pending(ticket) = &reply {
            match r.op {
                Op::Download | Op::ReadFile => {
                    return self
                        .external_attachment(r, auth.ok_or(CoreError::Forbidden)?)
                        .await;
                }
                Op::Search | Op::Recall | Op::Find => {
                    return self
                        .search(r.op, ticket, auth.ok_or(CoreError::Forbidden)?)
                        .await;
                }
                _ => {}
            }
        }
        let limit = Instant::now() + Duration::from_secs(45);
        while let ext::Response::Pending(ticket) = reply {
            if Instant::now() >= limit {
                return Err(CoreError::Timeout);
            }
            tokio::select! {_=self.state.shutdown.cancelled()=>return Err(CoreError::StaleFence),_=sleep(Duration::from_millis(125))=>{}}
            let poll = async {
                let mut tx = self.state.store()?.read(self.ctx).await?;
                Ok::<_, CoreError>(if r.op == Op::Fetch {
                    match tx
                        .external_fetch_result(
                            &self.svc,
                            &ticket,
                            auth.ok_or(CoreError::Forbidden)?,
                        )
                        .await?
                    {
                        Some(v) => ext::Response::Json(v),
                        None => ext::Response::Pending(ticket.clone()),
                    }
                } else if matches!(r.op, Op::SetWake | Op::Wake | Op::DeviceWake) {
                    match tx.wake_result(&ticket, auth).await? {
                        Some(v) => ext::Response::Json(v),
                        None => ext::Response::Pending(ticket.clone()),
                    }
                } else {
                    tx.external_pending(
                        &*self.external.reader,
                        auth.ok_or(CoreError::Forbidden)?,
                        r,
                        &ticket,
                    )
                    .await?
                })
            }
            .await;
            reply = match poll {
                Err(CoreError::Busy) => ext::Response::Pending(ticket),
                other => other?,
            }
        }
        if let ext::Response::Json(ref mut v) = reply {
            if r.op == Op::Peer
                && v["external"] == false
                && let Some(task) = v["taskId"].as_str().map(str::to_string)
            {
                let until = Instant::now()
                    + Duration::from_secs(clamp(&r.data["waitSec"], 0, 0, 45) as u64);
                while Instant::now() < until {
                    let task = match async {
                        self.state
                            .store()?
                            .read(self.ctx)
                            .await?
                            .external_task_wait(auth.ok_or(CoreError::Forbidden)?, &task)
                            .await
                    }
                    .await
                    {
                        Err(CoreError::Busy) => {
                            sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                        other => other?,
                    };
                    if !task["endedAt"].is_null() {
                        v["status"] = task["status"].clone();
                        v["result"] = task["result"].clone();
                        break;
                    }
                    tokio::select! {_=self.state.shutdown.cancelled()=>return Err(CoreError::StaleFence),_=sleep(Duration::from_millis(350))=>{}}
                }
            }
            if matches!(r.op, Op::DeviceWake | Op::Wake) {
                let device = if r.op == Op::DeviceWake {
                    r.object.as_str()
                } else {
                    r.data["deviceId"].as_str().unwrap_or("").trim()
                };
                if !device.is_empty() {
                    let wait = if r.op == Op::DeviceWake {
                        60000
                    } else {
                        clamp(&r.data["waitOnlineMs"], 0, 0, 60000) as u64
                    };
                    let deadline = Instant::now() + Duration::from_millis(wait);
                    let (online, wakeable) = loop {
                        let poll = async {
                            let mut tx = self.state.store()?.read(self.ctx).await?;
                            let (wakeable, released) = tx.external_wait_state(device, auth).await?;
                            let online = self
                                .external
                                .reader
                                .device(&mut tx, device)
                                .await?
                                .is_some_and(|d| d.online);
                            Ok::<_, CoreError>((online, wakeable, released))
                        }
                        .await;
                        let (online, wakeable, released) = match poll {
                            Err(CoreError::Busy) if Instant::now() < deadline => {
                                sleep(Duration::from_millis(100)).await;
                                continue;
                            }
                            other => other?,
                        };
                        if v["detail"] == "唤醒已取消" || (released && v["ok"] == true) {
                            *v = json!({"ok":false,"detail":"唤醒已取消","online":false});
                            break (false, wakeable);
                        }
                        if online || v["ok"] != true || Instant::now() >= deadline {
                            break (online, wakeable);
                        }
                        tokio::select! {_=self.state.shutdown.cancelled()=>return Err(CoreError::StaleFence),_=sleep(Duration::from_millis(250))=>{}}
                    };
                    if v["ok"] == true && v["detail"] == "已发送" {
                        v["detail"] = json!(if online {
                            "已唤醒"
                        } else if wait == 0 {
                            "已发送唤醒请求"
                        } else {
                            "设备尚未上线"
                        });
                        v["ok"] = json!(online || wait == 0)
                    }
                    v["online"] = json!(online);
                    if r.op == Op::DeviceWake {
                        v["deviceId"] = json!(device);
                        v["status"] = json!(if online {
                            "online"
                        } else if !wakeable {
                            "offline"
                        } else {
                            "sleeping"
                        });
                    }
                }
            }
        }
        Ok(reply)
    }
    async fn external_attachment(&self, r: &Request, hash: &str) -> Result<ext::Response> {
        self.call.check()?;
        let files = self.state.service::<crate::domains::attachments::Files>()?;
        let store = self.state.store()?;
        let (row, blob) = {
            let mut tx = store.read(self.ctx).await?;
            tx.external_attachment(hash, &r.object).await?
        };
        let name = core_domain::domains::todos::text(&json!(&row.file.name), 200)?.to_owned();
        let mime = core_domain::domains::todos::text(&json!(&row.file.mime), 200)?.to_owned();
        let read_mode = r.op == Op::ReadFile;
        if read_mode && !external_readable_mime(&mime) {
            return Err(CoreError::Invalid);
        }
        let max_bytes = if read_mode {
            core_domain::domains::attachments::RAW
        } else {
            core_domain::domains::attachments::MAX_ARCHIVE
        };
        if row.file.size < 0 {
            return Err(CoreError::Invalid);
        }
        if row.file.size > max_bytes as i64 {
            return Err(CoreError::TooLarge);
        }
        self.call.check()?;
        let bytes = tokio::select! {
            biased;
            _ = self.call.cancel.cancelled() => return Err(CoreError::Busy),
            _ = self.state.shutdown.cancelled() => return Err(CoreError::StaleFence),
            _ = tokio::time::sleep_until(self.call.deadline) => return Err(CoreError::Timeout),
            res = files.read_blob(&row.file.id, blob, max_bytes, Some(row.file.size)) => res?,
        };
        self.call.check()?;
        let masks = {
            let mut tx = store.read(self.ctx).await?;
            tx.recheck_external_attachment(hash, &row).await?;
            tx.vault_masks(self.svc.key).await?
        };
        let name = masks.redact(&name);
        self.external.signals.seen(self.ctx, hash, false);
        let file = ext::File { name, mime, bytes };
        if !read_mode {
            return Ok(ext::Response::File(file));
        }
        if let Some(image) = ext::file_read(&row.file.id, &file) {
            return Ok(ext::Response::Json(image));
        }
        if core_domain::domains::attachments::mime(&file.bytes) != "application/octet-stream" {
            return Err(CoreError::Invalid);
        }
        let text = std::str::from_utf8(&file.bytes)
            .ok()
            .filter(|s| !s.contains('\0'))
            .ok_or(CoreError::Invalid)?;
        Ok(ext::Response::Json(json!({
            "name": file.name,
            "text": ext::material(&file.name, &masks.redact(text)),
            "id":row.file.id,"mime":file.mime,"size":file.bytes.len(),"isImage":false,
        })))
    }
    async fn execute(&self, r: &Request, hash: Option<&str>) -> Result<ext::Response> {
        #[cfg(feature = "site")]
        if let Principal::ExternalBot(bot) = self.ctx.principal()
            && crate::compose::memory_admin::dedicated(self.ctx.wid(), bot)
        {
            let token = hash.ok_or(CoreError::Forbidden)?;
            self.state
                .store()?
                .read(self.ctx)
                .await?
                .verify_muse_worker(token, false)
                .await?;
            self.external.signals.seen(self.ctx, token, false);
            // Authenticate the MCP envelope. The handler dispatches each inner
            // tool via execute again and enforces the same task-only scope.
            if r.op == Op::Mcp {
                return Ok(ext::Response::Json(Value::Null));
            }
            return crate::compose::platform_jobs::poll(
                self.ctx.wid(),
                bot,
                r.op,
                &r.object,
                &r.data,
            )
            .await
            .map(ext::Response::Json);
        }
        if matches!(r.op, Op::GroupUpload | Op::GroupRead | Op::GroupDownload) {
            let groups = self
                .external
                .groups
                .clone()
                .ok_or(CoreError::MissingService)?;
            let key = self.state.service::<VaultKey>()?;
            let hash = hash.ok_or(CoreError::Forbidden)?;
            if r.op == Op::GroupUpload {
                // Reject before cloning and decoding the body. Recheck in the
                // write transaction in case credentials or membership changed.
                self.state
                    .store()?
                    .read(self.ctx)
                    .await?
                    .check_external_group_upload(&*groups.1, hash, &r.object)
                    .await?;
                let data = r.data.clone();
                let file = tokio::task::spawn_blocking(move || {
                    core_store::domains::groups::PreparedUpload::prepare(
                        &core_store::domains::groups::Services {
                            port: &*groups.0,
                            key: &key,
                        },
                        &data,
                    )
                })
                .await
                .map_err(|_| CoreError::Internal)??;
                let mut tx = self.write().await?;
                let reply = tx
                    .external_group_upload(&self.svc, hash, &r.object, file)
                    .await?;
                tx.commit().await?;
                return Ok(reply);
            }
            let store = self.state.store()?;
            let sealed = store
                .read(self.ctx)
                .await?
                .external_group_file(&*groups.1, hash, r)
                .await?;
            let downloaded = if sealed.remote()?.is_some() {
                let files = self.state.service::<crate::domains::attachments::Files>()?;
                Some(crate::domains::groups::download_object(&files, &sealed).await?)
            } else {
                None
            };
            self.call.check()?;
            let masks = {
                let mut tx = store.read(self.ctx).await?;
                if downloaded.is_some()
                    && tx.external_group_file(&*groups.1, hash, r).await? != sealed
                {
                    return Err(CoreError::Forbidden);
                }
                tx.vault_masks(self.svc.key).await?
            };
            self.external.signals.seen(self.ctx, hash, false);
            let id = r.sub.clone();
            let download = r.op == Op::GroupDownload;
            return tokio::task::spawn_blocking(move || {
                let value = sealed.open(&key, downloaded)?;
                let mut file = file_from_group(&value)?;
                file.name = masks.redact(&file.name);
                if download {
                    return Ok(ext::Response::File(file));
                }
                if let Some(image) = file_read(&id, &file) {
                    return Ok(ext::Response::Json(image));
                }
                let mut v = groups.0.read_file(
                    &file.name,
                    &file.mime,
                    value["data"].as_str().ok_or(CoreError::Internal)?,
                )?;
                v["id"] = json!(id);
                v["name"] = json!(file.name);
                v["mime"] = json!(file.mime);
                v["size"] = json!(file.bytes.len());
                v["isImage"] = json!(false);
                Ok(ext::Response::Json(masks.mask_deep(&v).0))
            })
            .await
            .map_err(|_| CoreError::Internal)?;
        }
        if r.op.read_only() {
            let answer = self
                .state
                .store()?
                .read(self.ctx)
                .await?
                .external_query(&*self.external.reader, hash, r)
                .await?;
            if let Some(hash) = hash {
                self.external.signals.seen(self.ctx, hash, false);
            }
            return self.complete(r, hash, answer).await;
        }
        if matches!(r.op, Op::SendChat | Op::ReadChat) && r.object.starts_with("task:") {
            let auth = hash.ok_or(CoreError::Forbidden)?;
            const TASK_CHAT_ATTEMPTS: usize = 5;
            for attempt in 0..TASK_CHAT_ATTEMPTS {
                self.call.check()?;
                if self.state.shutdown.is_cancelled() {
                    return Err(CoreError::StaleFence);
                }
                let view = self
                    .state
                    .store()?
                    .read(self.ctx)
                    .await?
                    .external_task_view(&self.svc, auth, r)
                    .await?;
                let mut tx = self.write().await?;
                match tx.external_task_chat(&self.svc, auth, r, view).await {
                    Ok(answer) => {
                        tx.commit().await?;
                        return Ok(answer);
                    }
                    Err(CoreError::Busy) if attempt + 1 < TASK_CHAT_ATTEMPTS => {
                        drop(tx);
                        tokio::select! {
                            _ = self.state.shutdown.cancelled() => return Err(CoreError::StaleFence),
                            _ = self.call.cancel.cancelled() => return Err(CoreError::Busy),
                            _ = sleep(Duration::from_millis(10 * (attempt as u64 + 1))) => {}
                        }
                    }
                    Err(err) => return Err(err),
                }
            }
            return Err(CoreError::Busy);
        }
        let mut tx = self.write().await?;
        let answer = match r.op {
            Op::Pair => ext::Response::Json(tx.external_pair(&self.svc, &r.data).await?),
            Op::Wake | Op::Sleep | Op::PairStatus | Op::PairStart | Op::Remove => {
                tx.external_owner(&self.svc, r.op, &r.data).await?
            }
            _ => {
                tx.external_api(&self.svc, hash.ok_or(CoreError::Forbidden)?, r)
                    .await?
            }
        };
        if matches!(r.op, Op::Start | Op::SendCli | Op::Interrupt)
            && let ext::Response::Pending(ticket) = &answer
        {
            return self
                .dispatch_cli(tx, r, hash.ok_or(CoreError::Forbidden)?, ticket)
                .await;
        }
        tx.commit().await?;
        let mut answer = self.complete(r, hash, answer).await?;
        if r.op == Op::Pair
            && let ext::Response::Json(v) = &mut answer
            && v["platform"] == "grok"
        {
            self.offer_linux(v).await;
        }
        Ok(answer)
    }
}
fn external_readable_mime(mime: &str) -> bool {
    let kind = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if matches!(
        kind.as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) {
        return true;
    }
    !kind.starts_with("video/")
        && !kind.starts_with("audio/")
        && !matches!(
            kind.as_str(),
            "application/pdf"
                | "application/zip"
                | "application/vnd.rar"
                | "application/x-7z-compressed"
                | "application/x-tar"
                | "application/gzip"
                | "application/x-bzip2"
                | "application/x-xz"
        )
}
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}
fn render(out: ext::Response) -> Result<Response> {
    Ok(match out {
        ext::Response::Json(v) => ok(v),
        ext::Response::File(f) => {
            let mut response = f.bytes.into_response();
            let h = response.headers_mut();
            h.insert(
                header::CACHE_CONTROL,
                "no-store".parse().map_err(|_| CoreError::Internal)?,
            );
            h.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                "nosniff".parse().map_err(|_| CoreError::Internal)?,
            );
            h.insert(
                header::CONTENT_TYPE,
                if f.mime.is_empty() {
                    "application/octet-stream"
                } else {
                    &f.mime
                }
                .parse()
                .map_err(|_| CoreError::Internal)?,
            );
            h.insert(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename*=UTF-8''{}", path(&f.name))
                    .parse()
                    .map_err(|_| CoreError::Internal)?,
            );
            response
        }
        ext::Response::Pending(_) => return Err(CoreError::Internal),
    })
}
fn auth(headers: &HeaderMap, op: Op) -> Result<Option<String>> {
    let bearer = headers.get_all(header::AUTHORIZATION);
    let key = headers.get_all("x-nexbot-signal-key");
    if matches!(
        op,
        Op::PairStart | Op::PairStatus | Op::Wake | Op::Sleep | Op::Remove
    ) {
        return Ok(None);
    }
    if op == Op::Pair {
        if bearer.iter().next().is_some() || key.iter().next().is_some() {
            return Err(CoreError::Forbidden);
        }
        return Ok(None);
    }
    let signal = op == Op::Signal;
    if (if signal {
        bearer.iter().count()
    } else {
        key.iter().count()
    }) != 0
    {
        return Err(CoreError::Forbidden);
    }
    let chosen = if signal { key } else { bearer };
    if chosen.iter().count() > 1 {
        return Err(CoreError::Forbidden);
    }
    authenticate(
        chosen
            .iter()
            .next()
            .and_then(|s| s.to_str().ok())
            .unwrap_or(""),
        signal,
    )
    .map(Some)
}
// Query strings arrive as text. Keep an omitted cursor distinct from afterSeq=0.
fn board_query(data: &mut Value) -> Result<()> {
    if let Some(cursor) = data.get_mut("afterSeq") {
        let seq = cursor
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| error(400, "afterSeq 必须为非负整数"))?;
        *cursor = json!(seq);
    }
    if let Some(closed) = data.get_mut("includeClosed") {
        *closed = match closed.as_str() {
            Some("true" | "1") => Value::Bool(true),
            Some("false" | "0") => Value::Bool(false),
            _ => return Err(error(400, "includeClosed 必须为布尔值")),
        };
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    route: MatchedPath,
    method: Method,
    headers: HeaderMap,
    LegacyPath(params): LegacyPath<HashMap<String, String>>,
    LegacyQuery(query): LegacyQuery<Value>,
    body: BoundedBody,
) -> std::result::Result<Response, ApiError> {
    let op = routes::operation(route.as_str(), method.as_str())?;
    let hash = auth(&headers, op)?;
    let version = query
        .get("expectedVersion")
        .or_else(|| query.get("version"));
    let skip = matches!(op, Op::Rotate | Op::Interrupt | Op::Reveal)
        || op == Op::DeleteSecret && version.is_some();
    let mut data = if method == Method::GET {
        query.clone()
    } else if skip {
        json!({})
    } else {
        let raw = body.read().await?;
        serde_json::from_str::<Value>(&String::from_utf8_lossy(&raw))
            .ok()
            .filter(Value::is_object)
            .ok_or(CoreError::MalformedBody)?
    };
    if op == Op::GroupBoardRead {
        board_query(&mut data)?;
    }
    if op == Op::DeleteSecret
        && let Some(n) = version
    {
        data["expectedVersion"] = json!(
            core_domain::domains::routines::integer(n)
                .ok_or_else(|| error(400, "密钥版本号无效"))?
        )
    }
    let port = state.service::<External>()?;
    let key = state.service::<VaultKey>()?;
    let run = Run {
        state: &state,
        ctx: &ctx,
        call: &call,
        external: &port,
        svc: port.services(&key),
    };
    if op == Op::Signal {
        return Ok(ok(run
            .signal(&port, hash.as_deref().ok_or(CoreError::Forbidden)?, &data)
            .await?));
    }
    let r = Request {
        op,
        object: params
            .get("id")
            .or_else(|| params.get("book"))
            .cloned()
            .unwrap_or_default(),
        sub: params
            .get("file")
            .or_else(|| params.get("page"))
            .cloned()
            .unwrap_or_default(),
        data,
    };
    let output = run.execute(&r, hash.as_deref()).await?;
    if op == Op::Mcp {
        let result = match mcp::request(&r.data) {
            Ok(Rpc::Immediate(Some(reply))) => {
                #[cfg(feature = "site")]
                if let Principal::ExternalBot(bot) = ctx.principal()
                    && crate::compose::memory_admin::dedicated(ctx.wid(), bot)
                    && r.data["method"] == "tools/list"
                {
                    let mut reply = reply;
                    let tools = reply["result"]["tools"]
                        .as_array_mut()
                        .ok_or(CoreError::Internal)?;
                    tools.retain(|t| {
                        matches!(
                            t["name"].as_str(),
                            Some("nex_inbox" | "nex_chat_read" | "nex_chat_send")
                        )
                    });
                    return Ok(ok(reply));
                }
                return Ok(ok(reply));
            }
            Ok(Rpc::Immediate(None)) => {
                return Ok((
                    axum::http::StatusCode::ACCEPTED,
                    [(header::CACHE_CONTROL, "no-store")],
                )
                    .into_response());
            }
            Ok(Rpc::Call(tool)) => match run.execute(&tool, hash.as_deref()).await {
                Ok(ext::Response::Json(value)) => Ok(value),
                Ok(_) => Err(CoreError::Internal),
                Err(CoreError::Busy) => return Err(CoreError::Busy.into()),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        return Ok(ok(mcp::reply(&r.data, result)));
    }
    Ok(render(output)?)
}

#[cfg(test)]
mod tests;
