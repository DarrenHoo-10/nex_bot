use super::*;
use crate::http::{
    ApiError, AppState, LegacyJson, LegacyQuery, Required, Route, Timeout, errors, legacy,
};
use axum::{
    extract::State,
    http::Uri,
    response::Response,
    routing::{get, post},
};
use core_wire::public::LegacyResponse;
pub(super) type Reply = std::result::Result<Response, ApiError>;

fn cli_error(error: CoreError) -> Response {
    errors::cli(match error {
        CoreError::MalformedBody => CoreError::Invalid,
        other => other,
    })
}
macro_rules! read {
    ($p:literal) => {
        Route::new(concat!("/api/cli-agents", $p), Timeout::Long, || get(query)).errors(cli_error)
    };
}
macro_rules! write {
    ($p:literal) => {
        Route::new(concat!("/api/cli-agents/", $p), Timeout::Long, || {
            post(change)
        })
        .errors(cli_error)
        .write()
    };
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/cli-agents/stream", Timeout::Stream, || {
        get(super::stream::connect)
    })
    .errors(cli_error),
    read!(""),
    read!("/file"),
    write!("file/site"),
    write!("uploads/prepare"),
    write!("uploads/complete"),
    Route::new("/api/cli-agents/file/raw", Timeout::Long, || {
        get(files::raw)
    })
    .errors(cli_error),
    Route::new("/api/cli-agents/site/{*path}", Timeout::Long, || {
        get(files::site)
    })
    .errors(cli_error),
    Route::new("/api/cli-agents/images/{id}", Timeout::Long, || {
        get(files::image)
    })
    .errors(errors::cli_image),
    Route::new("/api/cli-agents/attach", Timeout::Upload, || {
        post(files::upload)
    })
    .errors(errors::cli_attachment)
    .body_limit(8388608)
    .write(),
    Route::new("/api/cli-agents/images", Timeout::Upload, || {
        post(files::upload)
    })
    .errors(errors::cli_media_upload)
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
    })
    .errors(cli_error),
    Route::new(
        "/api/cli-agents/translation-settings",
        Timeout::Normal,
        || get(query).post(change),
    )
    .errors(cli_error),
    Route::new("/api/cli-agents/summary-settings", Timeout::Normal, || {
        get(query).put(change)
    })
    .errors(cli_error),
    Route::new("/api/cli-agents/supervision", Timeout::Normal, || {
        get(query).put(change)
    })
    .errors(cli_error),
    Route::new("/api/cli-agents/pause", Timeout::Normal, || {
        get(query).put(change)
    })
    .errors(cli_error),
    Route::new(
        "/api/cli-agents/next-step/settings",
        Timeout::Normal,
        || get(query).put(change),
    )
    .errors(cli_error),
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
    h.bind_sync_from_state(&app);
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
    h.bind_sync_from_state(&app);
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
        drop(read);
        let mut links = self.links()?;
        let mut views = vec![];
        for d in devices.into_iter().filter(|d| d.status == "bound") {
            let l = links.get_mut(&d.id);
            if let Some(l) = l {
                l.meta.name = d.name.clone();
                l.meta.platform = d.platform.clone();
                views.push(json!({"id":d.id,"name":d.name,"online":true,"cliAgents":&l.cap}));
            } else {
                let mut v = json!({"id":d.id,"name":d.name,"online":false,"cliAgents":Value::Null});
                if wake.get(&d.id).is_some_and(|w| w.wakeable) {
                    v["wakeable"] = json!(true)
                }
                views.push(v);
            }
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
                let teams = if let Some(hooks) = self.0.teams.get() {
                    hooks.team_runs_snapshot(&mut tx).await?
                } else {
                    None
                };
                let mut body = json!({"sessions":sessions,"devices":devices,"workbench":wb,"deletedKeys":deleted,"requests":tx.cli_requests(None,c).await?,"queues":queues,"paused":tx.cli_paused().await?});
                if let Some(runs) = teams {
                    body["teams"] = json!(runs);
                }
                Ok(body)
            }
            "session-summary" => {
                let k = string(&q, "key")?;
                if read().await?.cli_list(Some(k)).await?.is_empty() {
                    return Err(CoreError::NotFound);
                }
                // Session auto-summaries are retired: never read historical summary rows.
                Ok(json!({}))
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
            "items" => self.segment_page(ctx, q, call).await,
            "search" => self.search_all(ctx, &q, call).await,
            _ => Err(CoreError::NotFound),
        }
    }
    pub(super) async fn native_items(
        &self,
        ctx: &WorkspaceContext,
        q: Value,
        call: &Call,
    ) -> Result<Value> {
        let c = &self.0.cipher;
        let read = || self.0.store.read(ctx);
        let key = string(&q, "key")?;
        let (device, r) = split(key)?;
        let view = q["view"].as_str();
        if !matches!(view, None | Some("detail" | "conversation" | "activity"))
            || view == Some("detail") && !q["turnId"].is_string()
        {
            return Err(CoreError::Invalid);
        }
        if view == Some("activity") && (q.get("before").is_some() || q.get("turnId").is_some()) {
            return Err(CoreError::Invalid);
        }
        let compact = view == Some("conversation");
        let before = q["before"].as_str();
        if before.is_some_and(|s| s.is_empty() || s.encode_utf16().count() > 240)
            || q["turnId"]
                .as_str()
                .is_some_and(|s| s.is_empty() || s.encode_utf16().count() > 240)
        {
            return Err(CoreError::Invalid);
        }
        let epoch = q
            .get("epoch")
            .map(|v| {
                v.as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|n| *n > 0)
                    .ok_or(CoreError::Invalid)
            })
            .transpose()?;
        let mut page = read().await?.cli_page(key, before, compact, c).await?;
        if epoch.is_some_and(|v| page["epoch"].is_number() && page["epoch"] != v) {
            return Err(CoreError::NotFound);
        }
        let capability = self
            .links()?
            .get(device)
            .filter(|l| l.ready)
            .map(|l| l.cap.has("conversation"));
        if let Some(conversation) = capability {
            if matches!(view, Some("activity" | "detail")) && !conversation {
                return Err(err(CliErrorCode::CliMissing));
            }
            let mut args = select(&q, &["before", "turnId"]);
            args["ref"] = json!(r);
            let mut limit = match view {
                Some("conversation") if conversation => 20,
                Some("detail") => 50,
                _ => 40,
            };
            if view == Some("activity") {
                args["activity"] = json!(true);
            } else if view.is_some() && conversation {
                args["view"] = q["view"].clone();
            }
            let floor = read().await?.cli_history_epoch(key).await?;
            if let Some(epoch) = floor {
                args["epochFloor"] = json!(epoch);
            }
            loop {
                if view != Some("activity") {
                    args["limit"] = json!(limit);
                }
                let result = self
                    .op(
                        ctx,
                        &ctx.request_id().to_string(),
                        device,
                        "read",
                        args.clone(),
                        call,
                    )
                    .await;
                match result {
                    Ok(mut result) => {
                        if let Some(floor) = floor
                            && result["epoch"].as_i64().is_some_and(|n| n < floor)
                        {
                            break;
                        }
                        if epoch.is_some_and(|n| {
                            result["epoch"].as_i64().or(page["epoch"].as_i64()) != Some(n)
                        }) {
                            return Err(CoreError::NotFound);
                        }
                        if view == Some("activity") {
                            let mut activity = result["activity"].take();
                            if !activity.is_object() {
                                return Err(CoreError::UnknownEffect);
                            }
                            activity["view"] = json!("activity");
                            return Ok(activity);
                        }
                        if result["view"] != args["view"] {
                            return Err(CoreError::Invalid);
                        }
                        if view == Some("detail") {
                            result["key"] = json!(key);
                            result["turnId"] = q["turnId"].clone();
                        }
                        self.resolve_page_images(ctx, key, &mut result).await?;
                        return Ok(result);
                    }
                    Err(
                        CoreError::TooLarge
                        | CoreError::Cli {
                            code: CliErrorCode::TooLarge,
                            ..
                        },
                    ) if limit > 1 && view != Some("activity") => {
                        limit /= 2;
                    }
                    Err(
                        CoreError::Timeout
                        | CoreError::UnknownEffect
                        | CoreError::Cli {
                            code: CliErrorCode::DeviceOffline | CliErrorCode::Unknown,
                            ..
                        },
                    ) => break,
                    Err(e) => return Err(e),
                }
            }
        }
        if matches!(view, Some("activity" | "detail"))
            || before.is_some() && page["items"].as_array().is_none_or(Vec::is_empty)
        {
            return Err(err(if capability.is_none() {
                CliErrorCode::DeviceOffline
            } else {
                CliErrorCode::Unknown
            }));
        }
        self.resolve_page_images(ctx, key, &mut page).await?;
        Ok(page)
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
                .cli_resolve_board(reference)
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
                b["key"] = if w["session_key"].is_null() && versioned {
                    w["id"].clone()
                } else {
                    w["session_key"].clone()
                };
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
            "translate" => {
                self.resolve_translation(ctx, &mut b).await?;
                self.assist_http(ctx, path, &b, call).await
            }
            "fork-message" => {
                self.resolve_translation(ctx, &mut b).await?;
                self.assist_http(ctx, path, &b, call).await
            }
            "fork" => self.assist_http(ctx, path, &b, call).await,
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
                if path == "continue" {
                    return self.resume_board(ctx, &source, &key, args, call).await;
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
                    if let Some(fork) = b.get("forkFrom") {
                        let k = fork.as_str().ok_or(CoreError::Invalid)?;
                        let (fork_device, r) = split(k)?;
                        if fork_device != d || session_ref(r).is_none_or(|(e, _)| e != engine) {
                            return Err(CoreError::Invalid);
                        }
                        if self.sessions(ctx, Some(k)).await?.is_empty() {
                            return Err(CoreError::NotFound);
                        }
                        args["forkFrom"] = json!(r);
                        if args.get("permissions").is_none() || args.get("effort").is_none() {
                            let inherited = self
                                .0
                                .store
                                .read(ctx)
                                .await?
                                .cli_session_settings(k)
                                .await?;
                            self.awake(ctx, d, &source, call).await?;
                            let cap = self.links()?.get(d).map(|l| l.cap.clone());
                            if let Some(cap) = cap {
                                let human = matches!(ctx.principal(), Principal::User(_));
                                if args.get("permissions").is_none()
                                    && let Some(mode) = inherited.permissions.as_deref()
                                    && (mode != "full" || human)
                                    && launch::supports_permission(&cap, engine, mode)
                                {
                                    args["permissions"] = json!(mode);
                                }
                                if args.get("effort").is_none()
                                    && cap.has("launchOptions")
                                    && let Some(eff) = inherited
                                        .effort
                                        .as_deref()
                                        .filter(|e| launch::valid_effort(engine, e))
                                {
                                    args["effort"] = json!(eff);
                                }
                            }
                        }
                    }
                    if let Some(parent) = ["id", "workbenchId", "parentId"]
                        .into_iter()
                        .find_map(|k| b.get(k))
                    {
                        args["parentId"] = json!(
                            parent
                                .as_str()
                                .filter(|v| !v.is_empty())
                                .ok_or(CoreError::Invalid)?
                        );
                    }
                    if b.get("worktreeBranch").is_none()
                        && (b.get("worktreeBaseBranch").is_some()
                            || b.get("worktreeName").is_some())
                    {
                        return Err(CoreError::Invalid);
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
            "queue/steer" => {
                if b.get("questionId").is_some() || b.get("interruptWaiting").is_some() {
                    return Err(CoreError::Invalid);
                }
                self.steer_entry(ctx, &b, call).await
            }
            "send" | "regenerate" | "steer-waiting" => {
                if path == "steer-waiting" {
                    if !((b.get("questionId").is_none() && b["interruptWaiting"] == true)
                        || (b.get("interruptWaiting").is_none()
                            && b["questionId"]
                                .as_str()
                                .is_some_and(|q| (1..=128).contains(&q.encode_utf16().count()))))
                    {
                        return Err(CoreError::Invalid);
                    }
                    if b.get("entryId").is_some() {
                        return self.steer_entry(ctx, &b, call).await;
                    }
                    b["delivery"] = json!("steer");
                } else if b.get("questionId").is_some() || b.get("interruptWaiting").is_some() {
                    return Err(CoreError::Invalid);
                }
                let (d, r) = split(&key)?;
                let text = string(&b, "text")?;
                if text.len() > 32768 {
                    return Err(CoreError::TooLarge);
                }
                if path == "send"
                    && ["delivery", "clientMessageId", "requestId"]
                        .iter()
                        .all(|k| b.get(k).is_none())
                {
                    if matches!(ctx.principal(), Principal::User(_)) && r.starts_with("agy:") {
                        self.awake(ctx, d, &source, call).await?;
                        self.ensure_agy_desktop_takeover(ctx, &source, &key, None, call)
                            .await?;
                    }
                    return self
                        .op(ctx, &source, d, "send", json!({"ref":r,"text":text}), call)
                        .await;
                }
                if path == "regenerate"
                    && (b["delivery"] != "send" || !b["revisesMessageId"].is_string())
                {
                    return Err(CoreError::Invalid);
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
                let mut result = self.submit(ctx, &key, &safe, call).await?;
                result["turn"] = json!(0);
                result["started"] = json!(result["queued"] == false);
                Ok(result)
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
                let _ = self.pump(&key).await;
                Ok(json!({"queue":self.publish_queue(&key).await.unwrap_or(queue)}))
            }
            "interrupt" => {
                let (d, r) = split(&key)?;
                self.op(ctx, &source, d, path, json!({"ref":r}), call).await
            }
            "answer" => {
                if let Some(reply) = self.answer_nex(ctx, &b, call).await? {
                    return Ok(reply);
                }
                if let Some(result) = self.answer_triage(ctx, &b, call).await? {
                    return Ok(result);
                }
                self.answer_device(ctx, &b, call).await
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
                if path == "queue/edit"
                    && b["text"]
                        .as_str()
                        .is_some_and(|s| s.contains("/api/cli-agents/images/"))
                {
                    let session = tx
                        .cli_queue_key(string(&b, "entryId")?)
                        .await?
                        .ok_or(CoreError::NotFound)?;
                    self.deliver_media(&mut tx, split(&session)?.0, &mut json!({"text":b["text"]}))
                        .await?;
                }
                let changed = if let Some(id) = b["entryId"].as_str() {
                    tx.cli_queue_key(id).await?
                } else {
                    Some(key.clone())
                };
                tx.commit().await?;
                if let Some(k) = changed {
                    let _ = self.publish_queue(&k).await;
                    if matches!(path, "queue/resume" | "queue/withdraw")
                        && b.get("closeUnknownOpId").is_none()
                    {
                        let _ = self.pump(&k).await;
                    }
                }
                Ok(v)
            }
            "sessions/archive" | "sessions/restore" | "sessions/delete" => {
                self.lifecycle(ctx, &source, path, &b, call).await
            }
            _ => {
                let mut tx = self.write(ctx, call).await?;
                let v = tx.cli_mark(path, &b).await?;
                tx.commit().await?;
                if path == "seen" {
                    self.emit(self.0.store.read(ctx).await?.cli_attention().await?);
                    self.overview_mark_attention_dirty(None);
                    self.sync_overview_best_effort(ctx).await;
                } else if path == "hide" {
                    let upserts = self.sessions(ctx, Some(&key)).await?;
                    self.emit(json!({"type":"list.delta","upserts":upserts,"removes":[]}));
                    let mut devices = std::collections::HashSet::new();
                    if let Some(arr) = b["keys"].as_array() {
                        for item in arr.iter().filter_map(Value::as_str) {
                            if let Some((d, _)) = session_key(item) {
                                devices.insert(d.to_owned());
                            }
                        }
                    } else if let Some((d, _)) = session_key(&key) {
                        devices.insert(d.to_owned());
                    }
                    if !devices.is_empty() {
                        self.overview_mark_sessions_dirty(devices);
                        self.sync_overview_best_effort(ctx).await;
                    }
                }
                if v.get("session").is_some() {
                    self.publish_board().await?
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

#[tokio::test]
async fn cli_extractors_and_size_limits_match_legacy_errors() {
    let wire: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D25/legacy-wire.json")).unwrap();
    for (response, status, code) in [
        (cli_error(CoreError::MalformedBody), 400, "invalid"),
        (cli_error(CoreError::Forbidden), 403, ""),
        (
            errors::cli_attachment(CoreError::TooLarge),
            413,
            "too_large",
        ),
        (
            errors::cli_media_upload(CoreError::TooLarge),
            413,
            "too_large",
        ),
        (errors::cli_image(CoreError::NotFound), 404, ""),
    ] {
        assert_eq!(response.status().as_u16(), status);
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        if !code.is_empty() {
            assert_eq!(body["code"], code);
        }
        if code == "invalid" {
            assert_eq!(body["error"], wire["errors"][code]);
        }
    }
}
