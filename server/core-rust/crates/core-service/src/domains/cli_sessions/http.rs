use super::*;
use crate::http::{ApiError, AppState, LegacyJson, LegacyQuery, Required, Route, Timeout, legacy};
use axum::{
    extract::State,
    http::Uri,
    response::Response,
    routing::{get, post},
};
use core_wire::public::LegacyResponse;
pub(super) type Reply = std::result::Result<Response, ApiError>;

macro_rules! read {
    ($p:literal) => {
        Route::new(concat!("/api/cli-agents", $p), Timeout::Long, || get(query))
    };
}
macro_rules! write {
    ($p:literal) => {
        Route::new(concat!("/api/cli-agents/", $p), Timeout::Long, || {
            post(change)
        })
        .write()
    };
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/cli-agents/stream", Timeout::Stream, || {
        get(super::stream::connect)
    }),
    read!(""),
    read!("/file"),
    write!("file/site"),
    write!("uploads/prepare"),
    write!("uploads/complete"),
    Route::new("/api/cli-agents/file/raw", Timeout::Long, || {
        get(files::raw)
    }),
    Route::new("/api/cli-agents/site/{*path}", Timeout::Long, || {
        get(files::site)
    }),
    Route::new("/api/cli-agents/images/{id}", Timeout::Long, || {
        get(files::image)
    }),
    Route::new("/api/cli-agents/attach", Timeout::Upload, || {
        post(files::upload)
    })
    .body_limit(8388608)
    .write(),
    Route::new("/api/cli-agents/images", Timeout::Upload, || {
        post(files::upload)
    })
    .body_limit(26214400)
    .write(),
    read!("/items"),
    read!("/queue"),
    read!("/send-receipt"),
    read!("/requests"),
    read!("/session-summary"),
    read!("/timeline"),
    write!("translate"),
    write!("draft"),
    write!("fork"),
    write!("fork-message"),
    write!("notes/update"),
    write!("notes/delete"),
    Route::new("/api/cli-agents/notes", Timeout::Normal, || {
        get(query).post(change)
    }),
    Route::new(
        "/api/cli-agents/translation-settings",
        Timeout::Normal,
        || get(query).post(change),
    ),
    Route::new("/api/cli-agents/summary-settings", Timeout::Normal, || {
        get(query).put(change)
    }),
    Route::new("/api/cli-agents/supervision", Timeout::Normal, || {
        get(query).put(change)
    }),
    Route::new("/api/cli-agents/pause", Timeout::Normal, || {
        get(query).put(change)
    }),
    Route::new(
        "/api/cli-agents/next-step/settings",
        Timeout::Normal,
        || get(query).put(change),
    ),
    read!("/search"),
    write!("start"),
    write!("continue"),
    write!("send"),
    write!("interrupt"),
    write!("regenerate"),
    write!("compact"),
    write!("steer-waiting"),
    write!("answer"),
    write!("probe"),
    write!("open-local"),
    write!("queue/edit"),
    write!("queue/withdraw"),
    write!("queue/resume"),
    write!("queue/steer"),
    write!("hide"),
    write!("seen"),
    write!("sessions/rename"),
    write!("sessions/reorder"),
    write!("sessions/archive"),
    write!("sessions/restore"),
    write!("sessions/delete"),
];
pub(super) fn response(v: Result<Value>) -> Reply {
    let body = v.map_err(|e| match e {
        CoreError::Invalid => err(CliErrorCode::Invalid),
        CoreError::NotFound => err(CliErrorCode::NotFound),
        CoreError::Conflict => err(CliErrorCode::Conflict),
        CoreError::TooLarge => err(CliErrorCode::TooLarge),
        CoreError::UnknownEffect | CoreError::Timeout => err(CliErrorCode::Unknown),
        _ => e,
    })?;
    Ok(legacy(LegacyResponse { status: 200, body }))
}
fn path(uri: &Uri) -> &str {
    uri.path()
        .trim_start_matches("/api/cli-agents")
        .trim_start_matches('/')
}
async fn query(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    uri: Uri,
    LegacyQuery(q): LegacyQuery<HashMap<String, String>>,
) -> Reply {
    let h = app.service::<Hub>()?;
    h.owner(&ctx, &call).await?;
    response(h.query(&ctx, path(&uri), json!(q), &call).await)
}
async fn change(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    uri: Uri,
    input: LegacyJson<Value>,
) -> Reply {
    let h = app.service::<Hub>()?;
    h.owner(&ctx, &call).await?;
    response(h.change(&ctx, path(&uri), input.value, &call).await)
}

pub(super) fn select(data: &Value, keys: &[&str]) -> Value {
    let mut out = json!({});
    for k in keys {
        if let Some(v) = data.get(k) {
            out[*k] = v.clone()
        }
    }
    out
}
impl Hub {
    pub(super) async fn owner(&self, ctx: &WorkspaceContext, call: &Call) -> Result<()> {
        if !matches!(ctx.principal(), Principal::User(_)) {
            return Err(CoreError::Forbidden);
        }
        self.check(ctx)?;
        self.gateway()?.ports.identity.owner(ctx, call).await?;
        Ok(())
    }
    pub(super) async fn devices(&self, ctx: &WorkspaceContext) -> Result<Vec<Value>> {
        let g = self.gateway()?;
        let mut read = self.0.store.read(ctx).await?;
        let devices = read.devices(&g.owner, None).await?;
        let ids = devices
            .iter()
            .filter(|d| d.status == "bound" && d.platform != "android")
            .map(|d| d.id.clone())
            .collect::<Vec<_>>();
        let wake = if ids.is_empty() {
            HashMap::new()
        } else {
            g.ports.wake.info(&mut read, &ids).await?
        };
        let links = self.links()?;
        let mut views = vec![];
        for d in devices.into_iter().filter(|d| d.status == "bound") {
            let l = links.get(&d.id);
            let mut v =
                json!({"id":d.id,"name":d.name,"online":l.is_some(),"cliAgents":l.map(|l|&l.cap)});
            if l.is_none() && wake.get(&d.id).is_some_and(|w| w.wakeable) {
                v["wakeable"] = json!(true)
            }
            views.push(v)
        }
        Ok(views)
    }
    pub(super) async fn query(
        &self,
        ctx: &WorkspaceContext,
        path: &str,
        q: Value,
        call: &Call,
    ) -> Result<Value> {
        let c = &self.0.cipher;
        let key = q["key"].as_str();
        let read = || self.0.store.read(ctx);
        match path {
            "" => {
                let sessions = self.sessions(ctx, None).await?;
                let devices = self.devices(ctx).await?;
                let mut tx = read().await?;
                let mut wb = tx.cli_board().await?;
                let deleted = wb
                    .iter()
                    .filter(|w| w["deleted"] == true)
                    .filter_map(|w| w["sessionKey"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>();
                wb.retain(|w| w["deleted"] != true);
                let mut queues = vec![];
                for id in tx.cli_live_queues().await? {
                    queues.push(tx.cli_queue(&id, c).await?)
                }
                Ok(
                    json!({"sessions":sessions,"devices":devices,"workbench":wb,"deletedKeys":deleted,"requests":tx.cli_requests(None,c).await?,"queues":queues,"paused":tx.cli_paused().await?}),
                )
            }
            "session-summary" => {
                let k = string(&q, "key")?;
                if read().await?.cli_list(Some(k)).await?.is_empty() {
                    return Err(CoreError::NotFound);
                }
                if self.settings(ctx, "summary-settings", call).await?["available"] != true {
                    return Ok(json!({}));
                }
                read().await?.cli_summary(k, c).await
            }
            "notes" => read().await?.cli_notes(string(&q, "key")?, c).await,
            "timeline" => self.timeline(ctx, &q, call).await,
            "supervision"
            | "translation-settings"
            | "summary-settings"
            | "pause"
            | "next-step/settings" => self.settings(ctx, path, call).await,
            "file" => self.file_view(ctx, call, &q).await,
            "queue" => Ok(json!({"queue":read().await?.cli_queue(string(&q,"key")?,c).await?})),
            "requests" => Ok(json!({"requests":read().await?.cli_requests(key,c).await?})),
            "send-receipt" => {
                read()
                    .await?
                    .cli_send_receipt(
                        string(&q, "key")?,
                        string(&q, "requestId")?,
                        string(&q, "clientMessageId")?,
                    )
                    .await
            }
            "items" => {
                let key = string(&q, "key")?;
                let (device, r) = split(key)?;
                let view = q["view"].as_str();
                if !matches!(view, None | Some("detail" | "conversation" | "activity"))
                    || view == Some("detail") && !q["turnId"].is_string()
                {
                    return Err(CoreError::Invalid);
                }
                let compact = view == Some("conversation");
                let before = q["before"].as_str();
                if before.is_some_and(|s| s.is_empty() || s.len() > 240) {
                    return Err(CoreError::Invalid);
                }
                let mut page = read().await?.cli_page(key, before, compact, c).await?;
                if self.links()?.contains_key(device) {
                    let mut args = select(&q, &["before", "turnId"]);
                    args["ref"] = json!(r);
                    args["limit"] = json!(match view {
                        Some("conversation") => 20,
                        Some("detail") => 50,
                        _ => 40,
                    });
                    if view == Some("activity") {
                        args["activity"] = json!(true)
                    } else if view.is_some() {
                        args["view"] = q["view"].clone()
                    }
                    if page["epoch"].is_number() {
                        args["epochFloor"] = page["epoch"].clone()
                    }
                    let mut result = self
                        .op(
                            ctx,
                            &ctx.request_id().to_string(),
                            device,
                            "read",
                            args,
                            call,
                        )
                        .await?;
                    if view == Some("activity") {
                        return Ok(json!({"view":"activity","activity":result["activity"]}));
                    }
                    self.resolve_page_images(ctx, key, &mut result).await?;
                    return Ok(result);
                }
                if matches!(view, Some("activity" | "detail")) {
                    return Err(err(CliErrorCode::DeviceOffline));
                }
                self.resolve_page_images(ctx, key, &mut page).await?;
                Ok(page)
            }
            "search" => {
                let query = string(&q, "q")?;
                if query.trim().is_empty() || query.encode_utf16().count() > 200 {
                    return Err(CoreError::Invalid);
                }
                let devices = self
                    .links()?
                    .iter()
                    .filter(|(_, l)| l.cap.has("search"))
                    .map(|(d, _)| d.clone())
                    .collect::<Vec<_>>();
                let mut hits = vec![];
                for d in devices {
                    let v = self
                        .op(
                            ctx,
                            &format!("{}:{d}", ctx.request_id()),
                            &d,
                            "search",
                            json!({"query":query,"limit":50}),
                            call,
                        )
                        .await?;
                    for h in v["hits"].as_array().into_iter().flatten().take(50) {
                        let r = string(h, "ref")?;
                        session_ref(r).ok_or(CoreError::Invalid)?;
                        hits.push(json!({"key":format!("{d}:{r}"),"snippet":h["snippet"]}))
                    }
                }
                Ok(json!({"hits":hits}))
            }
            _ => Err(CoreError::NotFound),
        }
    }
    pub(super) async fn change(
        &self,
        ctx: &WorkspaceContext,
        path: &str,
        mut b: Value,
        call: &Call,
    ) -> Result<Value> {
        if !b.is_object() {
            return Err(CoreError::Invalid);
        }
        let source = match b["requestId"].as_str() {
            Some(id) if !id.is_empty() && id.len() <= 128 => format!("user:{path}:{id}"),
            Some(_) => return Err(CoreError::Invalid),
            None => ctx.request_id().to_string(),
        };
        if matches!(
            path,
            "sessions/rename"
                | "sessions/delete"
                | "sessions/restore"
                | "sessions/archive"
                | "interrupt"
                | "queue/resume"
        ) {
            let by_id = !b["key"].is_string();
            let reference = ["key", "id", "workbenchId", "parentId"]
                .into_iter()
                .find_map(|k| b[k].as_str())
                .ok_or(CoreError::Invalid)?;
            let wb = self
                .0
                .store
                .read(ctx)
                .await?
                .cli_board_ref(reference)
                .await?;
            let versioned = path.starts_with("sessions/");
            if versioned && by_id && b.get("expectedVersion").is_none() {
                return Err(CoreError::Invalid);
            }
            if let Some(w) = wb {
                if versioned
                    && let Some(ver) = b.get("expectedVersion")
                    && ver != &w["version"]
                {
                    return Err(CoreError::Conflict);
                }
                b["key"] = w["session_key"].clone();
            } else if by_id {
                return Err(CoreError::NotFound);
            }
        }
        let key = b["key"].as_str().unwrap_or("").to_owned();
        let c = &self.0.cipher;
        match path {
            "supervision"
            | "translation-settings"
            | "summary-settings"
            | "pause"
            | "next-step/settings" => self.save_settings(ctx, path, &b, call).await,
            "translate" | "fork" | "fork-message" => self.assist_http(ctx, path, &b, call).await,
            "notes" | "notes/delete" | "notes/update" => {
                let mut tx = self.write(ctx, call).await?;
                let result = tx.cli_note(path, &b, c).await?;
                tx.commit().await?;
                Ok(result)
            }
            "draft" => self.draft(&key, b["active"].as_bool().ok_or(CoreError::Invalid)?),
            "file/site" => self.issue_site(ctx, call, &b).await,
            "uploads/prepare" | "uploads/complete" => {
                self.direct(ctx, &b, path.ends_with("prepare"), call).await
            }
            "open-local" => Err(CoreError::Legacy {
                status: 410,
                code: Some("unsupported"),
                message: "「在电脑上打开」已下线，请使用远程终端并更新客户端".into(),
            }),
            "start" | "continue" => {
                let mut args = select(&b, &["model", "effort", "permissions", "accountId"]);
                if let Some(obj) = args.as_object_mut() {
                    obj.retain(|_, v| !v.is_null() && v != "");
                }
                if args["permissions"] == "auto"
                    && (b["engine"] == "claude" || key.contains(":claude:"))
                {
                    args["permissions"] = json!("ask")
                }
                let d = if path == "start" {
                    let d = string(&b, "deviceId")?;
                    let engine = string(&b, "engine")?;
                    let cwd = string(&b, "cwd")?;
                    if !ENGINES.contains(&engine) || !valid_cwd(cwd) {
                        return Err(CoreError::Invalid);
                    }
                    for k in [
                        "engine",
                        "cwd",
                        "createDir",
                        "branch",
                        "branchDirty",
                        "branchCreate",
                        "forkFrom",
                        "forkAt",
                    ] {
                        if let Some(x) = b.get(k) {
                            args[k] = x.clone()
                        }
                    }
                    if let Some(branch) = b.get("worktreeBranch") {
                        args["worktree"] =
                            json!({"branch":branch,"requestId":string(&b,"requestId")?});
                        if let Some(base) = b.get("worktreeBaseBranch") {
                            args["worktree"]["baseBranch"] = base.clone()
                        }
                    }
                    d
                } else {
                    let (d, r) = split(&key)?;
                    args["ref"] = json!(r);
                    d
                };
                let v = self.op(ctx, &source, d, path, args, call).await?;
                Ok(select(&v, &["key", "cwd"]))
            }
            "steer-waiting" if b.get("entryId").is_some() && b["questionId"].is_string() => {
                let mut tx = self.write(ctx, call).await?;
                let result = tx.cli_edit("queue/steer", &b, c).await?;
                tx.commit().await?;
                Ok(result)
            }
            "send" | "regenerate" | "steer-waiting" => {
                let (d, r) = split(&key)?;
                if path == "steer-waiting" {
                    if b["questionId"].is_string() == (b["interruptWaiting"] == true) {
                        return Err(CoreError::Invalid);
                    }
                    if b["interruptWaiting"] == true {
                        if b.get("entryId").is_some() {
                            return Err(CoreError::Invalid);
                        }
                        let req = string(&b, "requestId")?;
                        let interrupted = self
                            .op(
                                ctx,
                                &format!("waiting:{req}"),
                                d,
                                "interrupt",
                                json!({"ref":r}),
                                call,
                            )
                            .await?;
                        if interrupted["outcome"] != "interrupted"
                            || !self
                                .0
                                .store
                                .read(ctx)
                                .await?
                                .cli_requests(Some(&key), c)
                                .await?
                                .is_empty()
                        {
                            return Err(err(CliErrorCode::TurnChanged));
                        }
                    }
                }
                let text = string(&b, "text")?;
                if text.len() > 32768 {
                    return Err(CoreError::TooLarge);
                }
                if path == "send"
                    && ["delivery", "clientMessageId", "requestId"]
                        .iter()
                        .all(|k| b.get(k).is_none())
                {
                    return self
                        .op(ctx, &source, d, "send", json!({"ref":r,"text":text}), call)
                        .await;
                }
                if path == "regenerate"
                    && (b["delivery"] != "send" || !b["revisesMessageId"].is_string())
                {
                    return Err(CoreError::Invalid);
                }
                if path == "steer-waiting" {
                    if b["questionId"].is_string() == (b["interruptWaiting"] == true) {
                        return Err(CoreError::Invalid);
                    }
                    b["delivery"] = if b["interruptWaiting"] == true {
                        json!("send")
                    } else {
                        json!("steer")
                    };
                }
                let mut safe = select(
                    &b,
                    &[
                        "text",
                        "clientMessageId",
                        "requestId",
                        "pasteRanges",
                        "attachments",
                        "questionId",
                        "interruptWaiting",
                        "delivery",
                        "revisesMessageId",
                        "claudeSettings",
                    ],
                );
                if path == "regenerate" {
                    safe["regenerate"] = json!(true)
                }
                self.submit(ctx, &key, &safe, call).await
            }
            "compact" => {
                let (device, _) = split(&key)?;
                {
                    let links = self.links()?;
                    let l = links.get(device).ok_or(err(CliErrorCode::DeviceOffline))?;
                    if !l.ready {
                        return Err(err(CliErrorCode::Busy));
                    }
                    if !l.cap.has("compact") {
                        return Err(err(CliErrorCode::CliMissing));
                    }
                }
                let mut tx = self.write(ctx, call).await?;
                let queue = tx.cli_compact(&key, &b, c).await?;
                tx.commit().await?;
                self.emit(json!({"type":"queue","queue":queue}));
                Ok(json!({"queue":queue}))
            }
            "interrupt" => {
                let (d, r) = split(&key)?;
                self.op(ctx, &source, d, path, json!({"ref":r}), call).await
            }
            "answer" => {
                if let Some(answer) = self.answer_triage(ctx, &b, call).await? {
                    return Ok(answer);
                }
                let id = string(&b, "id")?;
                let mut tx = self.write(ctx, call).await?;
                let k = tx.cli_answer(&b, c).await?;
                tx.commit().await?;
                let (device, _) = split(&k)?;
                let result = self
                    .op(
                        ctx,
                        &format!("answer:{id}"),
                        device,
                        "answer",
                        b.clone(),
                        call,
                    )
                    .await?;
                let mut tx = self.write(ctx, call).await?;
                tx.cli_resolve(id, device, "user").await?;
                tx.commit().await?;
                Ok(result)
            }
            "probe" => {
                let d = string(&b, "deviceId")?;
                let v = self.op(ctx, &source, d, "probe", json!({}), call).await?;
                let cap = CliAgentsCapability::parse(&v["capability"]).ok_or(CoreError::Invalid)?;
                if let Some(l) = self.links()?.get_mut(d) {
                    l.cap = cap
                }
                Ok(json!({"device":self.devices(ctx).await?.iter().find(|x|x["id"]==d)}))
            }
            p if p.starts_with("queue/") => {
                let mut tx = self.write(ctx, call).await?;
                let v = tx.cli_edit(path, &b, c).await?;
                let changed = if let Some(id) = b["entryId"].as_str() {
                    tx.cli_queue_key(id).await?
                } else {
                    Some(key.clone())
                };
                tx.commit().await?;
                if let Some(k) = changed {
                    self.publish_queue(&k).await?
                }
                Ok(v)
            }
            _ => {
                if matches!(
                    path,
                    "sessions/archive" | "sessions/restore" | "sessions/delete"
                ) {
                    let (d, r) = split(&key)?;
                    let del = path == "sessions/delete";
                    self.op(
                        ctx,
                        &source,
                        d,
                        if del { "delete" } else { "archive" },
                        if del {
                            json!({"ref":r})
                        } else {
                            json!({"ref":r,"archived":path=="sessions/archive"})
                        },
                        call,
                    )
                    .await?;
                }
                let mut tx = self.write(ctx, call).await?;
                tx.lock_workflow().await?;
                let v = tx.cli_mark(path, &b).await?;
                tx.commit().await?;
                if v.get("session").is_some() {
                    if path == "sessions/delete" {
                        let (d, _) = split(&key)?;
                        if let Some(link) = self.links()?.get_mut(d) {
                            link.sessions.remove(&key);
                        }
                        self.emit(json!({"type":"list.delta","upserts":[],"removes":[key]}));
                    }
                    let sessions = self.0.store.read(ctx).await?.cli_board().await?;
                    self.emit(json!({"type":"workbench","sessions":sessions}));
                }
                Ok(v)
            }
        }
    }
}
pub(super) fn valid_cwd(v: &str) -> bool {
    if v.is_empty() || v.encode_utf16().count() > 4096 || v.contains('\0') {
        return false;
    }
    let b = v.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\') {
        return true;
    }
    if b.len() >= 2 && b[..2].iter().all(|b| matches!(*b, b'/' | b'\\')) {
        let mut parts = v[2..].split(['/', '\\']);
        return parts
            .next()
            .is_some_and(|host| !host.is_empty() && !host.starts_with(['.', '?']))
            && parts.next().is_some_and(|share| !share.is_empty());
    }
    v.starts_with('/')
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn database_pressure_is_not_device_contention() {
        let status = |e| response(Err(e)).err().unwrap().0.public().status;
        assert_eq!(status(CoreError::Busy), 503);
        assert_eq!(status(err(CliErrorCode::Busy)), 409);
    }
    #[test]
    fn absolute_directories() {
        for path in ["/", "/tmp", r"C:\work", r"\\host\share"] {
            assert!(valid_cwd(path))
        }
        for path in ["", "x:foo", "//", "//host", "..", "a\0b"] {
            assert!(!valid_cwd(path))
        }
    }
}
