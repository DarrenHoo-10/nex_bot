use super::images::transfer_images;
use super::*;
use core_store::postgres::PgWrite;
use futures_util::{StreamExt, stream::FuturesUnordered};
use jobs::{Job, Owner, Phase, Run, Schedule, Stop};

macro_rules! job {
    ($name:expr,$f:ident) => {
        job!($name, $f, Schedule::Due, Stop::Cancel, &[$name])
    };
    ($name:expr,$f:ident,$schedule:expr,$stop:expr) => {
        job!($name, $f, $schedule, $stop, &[$name])
    };
    ($name:expr,$f:ident,$schedule:expr,$stop:expr,$topics:expr) => {
        Job {
            name: $name,
            owner: Owner::Workspace,
            schedule: $schedule,
            stop: $stop,
            wake_topics: $topics,
            run: |r| Box::pin($f(r)),
        }
    };
}
pub const JOBS: &[Job] = &[
    job!(
        SEND,
        send,
        Schedule::LongDue,
        Stop::Drain(crate::http::DRAIN_TIMEOUT),
        &[SEND, core_store::postgres::topics::FEISHU]
    ),
    job!(RECEIVE_JOB, inbound, Schedule::LongDue, Stop::Cancel),
    job!(PUBLISH, publish),
    job!(
        AUTHORIZE,
        authorize,
        Schedule::LongDue,
        Stop::Drain(crate::http::DRAIN_TIMEOUT)
    ),
    job!("feishu.maintenance", maintenance),
    job!(IMAGES, transfer_images, Schedule::LongDue, Stop::Cancel),
    job!(
        PROFILE,
        profile,
        Schedule::LongDue,
        Stop::Drain(crate::http::DRAIN_TIMEOUT)
    ),
    job!("feishu.groups", groups, Schedule::LongDue, Stop::Cancel),
    job!("feishu.approvals", approvals),
    Job {
        name: PRIVATE,
        owner: Owner::Workspace,
        schedule: Schedule::LongLived(Duration::from_secs(1)),
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[],
        run: |r| Box::pin(private(r)),
    },
];
type Next = Result<Option<Instant>>;
fn due(ms: i64) -> Next {
    Ok(Some(
        Instant::now() + Duration::from_millis(ms.clamp(0, 60000) as u64),
    ))
}
async fn write(r: &Run) -> Result<PgWrite> {
    r.state.store()?.write(&r.context, &r.fence).await
}
async fn send(r: Run) -> Next {
    let cfg = r.state.service::<Feishu>()?;
    let store = r.state.store()?;
    let revoked = store.revoked();
    let more = {
        let _permit = crate::http::jobs::acquire_db_permit(&r.state, SEND, &revoked).await?;
        if r.stop.is_cancelled() {
            return Ok(None);
        }
        let mut tx = write(&r).await?;
        let more = tx.recover_feishu_parts().await?;
        tx.commit().await?;
        more
    };
    if more {
        return due(0);
    }
    for _ in 0..16 {
        if r.stop.is_cancelled() {
            return Ok(None);
        }
        let a = {
            let _permit = crate::http::jobs::acquire_db_permit(&r.state, SEND, &revoked).await?;
            if r.stop.is_cancelled() {
                return Ok(None);
            }
            let mut tx = write(&r).await?;
            let a = tx.claim_feishu_part().await?;
            tx.commit().await?;
            a
        };
        let Some(a) = a else { break };
        // Only preparation errors escape perform. A lost send response must
        // never be classified as a retryable preflight exception.
        let outcome = perform(&r, &cfg, &a.part)
            .await
            .unwrap_or_else(|e| transport::before_send(&e));
        store
            .register_result(
                &r.context,
                &r.fence,
                &SendResult {
                    attempt: &a,
                    outcome: &outcome,
                },
            )
            .await?;
    }
    due((store.read(&r.context).await?.feishu_next_send().await? - now()).min(30000))
}
async fn perform(r: &Run, cfg: &Feishu, p: &Part) -> Result<Outcome> {
    let store = r.state.store()?;
    let s = request(p);
    if r.stop.is_cancelled() {
        return Err(CoreError::StaleFence);
    }
    if p.binding.is_some()
        || p.subscription_id.is_some()
        || p.source_key.starts_with("report:")
        || !store
            .read(&r.context)
            .await?
            .feishu_bound(&p.app_id, None)
            .await?
    {
        return Err(CoreError::Forbidden);
    }
    let upload = if p.msg_type == "upload_image" {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let meta: Value = serde_json::from_str(&p.content).map_err(|_| CoreError::Invalid)?;
        let (bytes, _) = images::read(&r.state, &r.context, text(&meta["sticker"], 100)?).await?;
        if meta["digest"] != image_digest(&bytes) {
            return Err(CoreError::InputMismatch);
        }
        Some(STANDARD.encode(bytes))
    } else {
        None
    };
    let permit = cfg.permit(&p.app_id)?;
    let app = store
        .read(&r.context)
        .await?
        .private_credentials(&p.app_id, &cfg.cipher)
        .await?;
    let Ok(api) = app.authenticate().await else {
        return Ok(Outcome {
            state: "retry".into(),
            message_id: None,
            evidence: Some("before_send".into()),
        });
    };
    let mut read = store.read(&r.context).await?;
    if !read.feishu_send_allowed(p).await? {
        return Err(CoreError::Forbidden);
    }
    let masks = read.vault_masks(&cfg.vault).await?;
    if masks.contains(&s.content)
        || masks.contains(&s.scope.chat_id)
        || s.target_id.as_deref().is_some_and(|v| masks.contains(v))
    {
        return Err(CoreError::Forbidden);
    }
    drop(read);
    store.validate(&r.context, &r.fence).await?;
    if permit.is_cancelled() || r.stop.is_cancelled() {
        return Err(CoreError::StaleFence);
    }
    let sent = if let Some(body) = upload {
        api.upload(&s, &body).await
    } else {
        api.send(&s).await
    };
    Ok(transport::send_outcome(sent))
}
async fn publish(r: Run) -> Next {
    let cfg = r.state.service::<Feishu>()?;
    let mut tx = write(&r).await?;
    if matches!(r.phase, Phase::Recover) {
        tx.resume_feishu_waiting().await?;
    }
    let more = tx.feishu_waiting(&cfg.vault).await?;
    // Release retry locks and give new replies a fresh batch budget.
    tx.commit().await?;
    let mut tx = write(&r).await?;
    let batch = tx.feishu_publish_batch(&cfg.vault).await?;
    tx.commit().await?;
    due(if more || batch { 0 } else { 5000 })
}
async fn approvals(r: Run) -> Next {
    let cfg = r.state.service::<Feishu>()?;
    let mut tx = write(&r).await?;
    let count = tx.scan_feishu_approvals(&*cfg.hooks, &cfg.vault).await?;
    tx.commit().await?;
    due(if count == 16 { 0 } else { 30000 })
}
async fn inbound(r: Run) -> Next {
    let store = r.state.store()?;
    let cfg = r.state.service::<Feishu>()?;
    let chat = r.state.service::<Links>()?;
    if matches!(r.phase, Phase::Recover) {
        let mut tx = write(&r).await?;
        tx.resume_feishu_inbound().await?;
        tx.commit().await?;
    }
    for _ in 0..16 {
        let Some((x, at)) = store.read(&r.context).await?.feishu_next_inbound().await? else {
            return due(30000);
        };
        if at > now() {
            return due(at - now());
        }
        let work = async {
            if x.binding.is_some() {
                return Err(CoreError::Forbidden);
            }
            cfg.permit(&x.app_id)?;
            store
                .read(&r.context)
                .await?
                .require_private_feishu(&x.app_id)
                .await?;
            let mut input = if x.chat_type == "group" {
                store.read(&r.context).await?.feishu_judge_input(&x).await?
            } else {
                None
            };
            let attachments = media::collect(&r, &cfg, &x, &mut input).await?;
            cfg.permit(&x.app_id)?;
            let scores = match &mut input {
                Some(v) if v["imageDownloadFailed"] != true && v["skipJudge"] != true => {
                    if !cfg.channels.configured() {
                        v["judgeFailure"] = json!({
                            "reason": "no_api_key",
                            "error": "未配置 TYPESAFE_API_KEY",
                        });
                        None
                    } else {
                        let body = jev::gate(v);
                        match timeout(Duration::from_secs(15), cfg.channels.judge(&body)).await {
                            Ok(Ok(res)) if res["ok"] == true => {
                                let parsed = jev::scores(res);
                                if parsed.is_none() {
                                    v["judgeFailure"] = json!({
                                        "reason": "jev_error",
                                        "error": "Jev: malformed",
                                    });
                                }
                                parsed
                            }
                            Ok(Ok(res)) => {
                                let reason = res["reason"].as_str().unwrap_or("error");
                                v["judgeFailure"] = json!({
                                    "reason": "jev_error",
                                    "error": format!("Jev: {reason}"),
                                });
                                None
                            }
                            Ok(Err(_)) => {
                                v["judgeFailure"] = json!({
                                    "reason": "jev_error",
                                    "error": "Jev 暂不可用",
                                });
                                None
                            }
                            Err(_) => {
                                v["judgeFailure"] = json!({
                                    "reason": "jev_error",
                                    "error": "Jev: timeout",
                                });
                                None
                            }
                        }
                    }
                }
                _ => None,
            };
            cfg.permit(&x.app_id)?;
            let mut tx = write(&r).await?;
            tx.route_feishu_media(
                &x,
                None,
                input.as_ref().map(|v| (v, scores)),
                &*cfg.hooks,
                &*chat.0,
                attachments,
            )
            .await?;
            tx.commit().await?;
            Ok::<_, CoreError>(())
        }
        .await;
        if let Err(err) = work {
            let mut tx = write(&r).await?;
            tx.feishu_inbound_failure(&x, matches!(err, CoreError::Forbidden | CoreError::Invalid))
                .await?;
            tx.commit().await?;
        }
    }
    due(0)
}
async fn authorize(r: Run) -> Next {
    let cfg = r.state.service::<Feishu>()?;
    let store = r.state.store()?;
    if r.stop.is_cancelled() {
        return Ok(None);
    }
    let mut tx = write(&r).await?;
    if r.stop.is_cancelled() {
        return Ok(None);
    }
    let flow = tx.claim_feishu_flow(&cfg.cipher).await?;
    if r.stop.is_cancelled() {
        return Ok(None);
    }
    tx.commit().await?;
    if let Some(flow) = flow {
        // Every exit after the claim goes through FlowResult, including
        // local preparation and the gateway scan route acknowledgement.
        let prepared = async {
            if r.stop.is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            let (app, scopes, name) = if flow.kind == "register" {
                (None, json!([]), cfg.channels.profile(&flow.owner).await?)
            } else {
                let mut read = store.read(&r.context).await?;
                let info = read.feishu_app(&flow.owner).await?;
                let app = value(&info["app_id"]);
                cfg.permit(app)?;
                let creds = read.private_credentials(app, &cfg.cipher).await?;
                (
                    Some(creds),
                    serde_json::from_str(value(&info["user_scopes_json"]))
                        .map_err(|_| CoreError::Invalid)?,
                    String::new(),
                )
            };
            store.validate(&r.context, &r.fence).await?;
            if r.stop.is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            let step = oauth::advance(&flow, app.as_ref(), &scopes, &name).await?;
            let mut token = None;
            if flow.kind == "register"
                && let Step::Wait {
                    url: Some(_),
                    until,
                    ..
                } = &step
            {
                let t = oauth::scan_token()?;
                timeout(Duration::from_secs(5), register_scan(&cfg, &t, *until))
                    .await
                    .map_err(|_| CoreError::Timeout)??;
                token = Some(t);
            }
            Ok((step, token))
        }
        .await;
        let (step, token) = match prepared {
            Ok((step, token)) => (Ok(step), token),
            Err(e) => (Err(e), None),
        };
        store
            .register_result(
                &r.context,
                &r.fence,
                &FlowResult {
                    flow: &flow,
                    step,
                    token: token.as_deref(),
                    cipher: &cfg.cipher,
                    shared: cfg.shared_id(),
                    hooks: &*cfg.hooks,
                },
            )
            .await?;
    }
    due(store.read(&r.context).await?.next_feishu_flow().await? - now())
}
async fn register_scan(cfg: &Feishu, token: &str, expires: i64) -> Result<()> {
    cfg.channels.scan(token, expires).await
}

async fn profile(r: Run) -> Next {
    if r.stop.is_cancelled() {
        return Ok(None);
    }
    let cfg = r.state.service::<Feishu>()?;
    let store = r.state.store()?;
    let mut tx = write(&r).await?;
    if matches!(r.phase, Phase::Recover) {
        tx.feishu_recover_profile().await?
    }
    if r.stop.is_cancelled() {
        return Ok(None);
    }
    let job = tx.feishu_claim_profile().await?;
    if r.stop.is_cancelled() {
        return Ok(None);
    }
    tx.commit().await?;
    if let Some((connector, app, bot, revision)) = job {
        let work = async {
            if r.stop.is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            let name = cfg.channels.profile(&bot).await?;
            let permit = cfg.permit(&app)?;
            let a = store
                .read(&r.context)
                .await?
                .private_credentials(&app, &cfg.cipher)
                .await?;
            if r.stop.is_cancelled() || permit.is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            let api = a.authenticate().await?;
            let validate = || async {
                let latest = store.read(&r.context).await?.feishu_app(&connector).await?;
                store.validate(&r.context, &r.fence).await?;
                if permit.is_cancelled()
                    || r.stop.is_cancelled()
                    || number(&latest["profile_revision"]) != Some(revision)
                    || latest["profile_status"] != "sending"
                    || latest["bot_id"] != bot
                    || latest["connection"] == "disabled"
                {
                    return Err(CoreError::StaleFence);
                }
                Ok(())
            };
            let avatar = match store
                .read(&r.context)
                .await?
                .feishu_custom_avatar(&bot, &cfg.cipher)
                .await?
            {
                Some(image) => Some(image),
                None => cfg
                    .channels
                    .profile_asset(&bot)
                    .await?
                    .map(|data| ("image/png", data)),
            };
            let url = if let Some((mime, bytes)) = avatar {
                validate().await?;
                Some(api.upload_avatar(&bytes, mime).await?)
            } else {
                None
            };
            validate().await?;
            api.profile_with_avatar(
                &app,
                &name,
                if a.brand == "lark" { "en_us" } else { "zh_cn" },
                url.as_deref(),
            )
            .await
        }
        .await;
        store
            .register_result(
                &r.context,
                &r.fence,
                &ProfileResult {
                    connector: &connector,
                    revision,
                    response: work,
                },
            )
            .await?;
        return due(0);
    }
    due(60000)
}
pub(super) async fn avatar(url: Option<&str>) -> Option<(Vec<u8>, String)> {
    let url = url.filter(|s| official(s, true))?;
    let mut res = transport::client()
        .ok()?
        .get(url)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !res.status().is_success() || res.content_length().is_some_and(|n| n > 524288) {
        return None;
    }
    let mime = res
        .headers()
        .get("content-type")?
        .to_str()
        .ok()?
        .split(';')
        .next()?
        .trim()
        .to_owned();
    if !matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    ) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 524288 {
            return None;
        }
        bytes.extend_from_slice(&chunk)
    }
    (!bytes.is_empty()).then_some((bytes, mime))
}
async fn groups(r: Run) -> Next {
    if matches!(r.phase, Phase::Recover) {
        return due(0);
    }
    let cfg = r.state.service::<Feishu>()?;
    let next = r
        .state
        .store()?
        .read(&r.context)
        .await?
        .feishu_next_group_refresh()
        .await?;
    let Some((app, at)) = next else {
        return Ok(Some(Instant::now() + Duration::from_secs(300)));
    };
    if at > now() {
        return due(at - now());
    }
    let result = timeout(Duration::from_secs(45), refresh_groups(&r, &cfg, &app)).await;
    let mut tx = write(&r).await?;
    tx.feishu_group_refresh_result(&app, matches!(result, Ok(Ok(()))))
        .await?;
    tx.commit().await?;
    due(0)
}
async fn refresh_groups(r: &Run, cfg: &Feishu, app: &str) -> Result<()> {
    let permit = cfg.permit(app)?;
    let store = r.state.store()?;
    let creds = store
        .read(&r.context)
        .await?
        .private_credentials(app, &cfg.cipher)
        .await?;
    let api = creds.authenticate().await?;
    let mut url = "/open-apis/im/v1/chats?page_size=100".to_owned();
    let mut seen = Vec::new();
    let mut tokens = std::collections::HashSet::new();
    loop {
        let v = api.get(&url).await?;
        let data = &v["data"];
        let complete = !data["has_more"].as_bool().ok_or(CoreError::Invalid)?;
        let rows = data["items"].as_array().ok_or(CoreError::Invalid)?;
        for row in rows {
            if let Some(chat) = row["chat_id"].as_str() {
                seen.push(chat.to_owned())
            }
        }
        if permit.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        let mut tx = write(r).await?;
        tx.feishu_group_page(app, rows, complete.then_some(seen.as_slice()))
            .await?;
        tx.commit().await?;
        if complete {
            return Ok(());
        }
        let token = value(&data["page_token"]);
        if token.is_empty() || !tokens.insert(token.to_owned()) {
            return Err(CoreError::Invalid);
        }
        url = format!(
            "/open-apis/im/v1/chats?page_size=100&page_token={}",
            page_token(token)
        )
    }
}

async fn private(r: Run) -> Next {
    if matches!(r.phase, Phase::Recover) {
        return due(0);
    }
    let cfg = r.state.service::<Feishu>()?;
    let store = r.state.store()?;
    let revoked = store.revoked();
    let mut changed = store.subscribe_topics();
    let mut active = std::collections::HashMap::<String, CancellationToken>::new();
    let mut sockets = FuturesUnordered::new();
    let jitter =
        crate::http::jobs::startup_jitter(r.context.wid(), PRIVATE, Duration::from_secs(5));
    if !jitter.is_zero() {
        tokio::select! {
            biased;
            _ = revoked.cancelled() => return Err(CoreError::StaleFence),
            _ = r.stop.cancelled() => return Ok(None),
            _ = tokio::time::sleep(jitter) => {}
            notice = changed.recv() => {
                if notice.is_ok_and(|n| n.topic != PRIVATE || n.wid != r.context.wid()) {
                    // Ignore unrelated topics and finish remaining startup poll below.
                }
            }
        }
    }
    // A fixed deadline must survive unrelated topic notifications.
    let mut refresh = Instant::now();
    loop {
        tokio::select! {
        _=r.stop.cancelled()=>{while sockets.next().await.is_some(){}return Ok(None)}
        _=tokio::time::sleep_until(refresh)=>{}
        Some(app)=sockets.next()=>{active.remove(&app);}
        notice=changed.recv()=>{if notice.is_ok_and(|n|n.topic!=PRIVATE||n.wid!=r.context.wid()){continue}}
        }
        if r.stop.is_cancelled() {
            while sockets.next().await.is_some() {}
            return Ok(None);
        }
        let ids = {
            let _permit = crate::http::jobs::acquire_db_permit(&r.state, PRIVATE, &revoked).await?;
            if r.stop.is_cancelled() {
                while sockets.next().await.is_some() {}
                return Ok(None);
            }
            store.read(&r.context).await?.feishu_private_ids().await?
        };
        refresh = Instant::now() + Duration::from_secs(if ids.is_empty() { 300 } else { 30 });
        for (app, cancel) in &active {
            if !ids.contains(app) {
                cancel.cancel()
            }
        }
        for app in ids {
            if active.contains_key(&app) || cfg.shared_id() == Some(&app) {
                continue;
            }
            let cancel = r.stop.child_token();
            active.insert(app.clone(), cancel.clone());
            let cfg = cfg.clone();
            let run = &r;
            sockets.push(async move {
                let attempt = uuid::Uuid::new_v4();
                let result = serve_private(run, &cfg, &app, &cancel, attempt).await;
                let closed = PrivateSocketResult {
                    app: &app,
                    attempt,
                    status: if result.is_ok() { "idle" } else { "error" },
                    bot: None,
                };
                if let Err(err) = store
                    .register_result(&run.context, &run.fence, &closed)
                    .await
                    && !matches!(err, CoreError::StaleFence)
                {
                    eprintln!("Feishu private socket close could not be recorded");
                }
                // Back off this app only. Other private sockets continue serving.
                tokio::select! {
                    _=cancel.cancelled()=>(),
                    _=tokio::time::sleep(Duration::from_secs(2))=>(),
                }
                app
            });
        }
    }
}
async fn serve_private(
    r: &Run,
    cfg: &Feishu,
    app: &str,
    cancel: &CancellationToken,
    attempt: uuid::Uuid,
) -> Result<()> {
    let permit = cfg.permit(app)?;
    let stopped = async {
        tokio::select! { _=permit.cancelled()=>(), _=cancel.cancelled()=>() }
    };
    tokio::pin!(stopped);
    let dial = async {
        let mut tx = write(r).await?;
        let creds = tx.private_credentials(app, &cfg.cipher).await?;
        tx.claim_private_socket(app, attempt, false).await?;
        tx.commit().await?;
        let info = creds
            .authenticate()
            .await?
            .get("/open-apis/bot/v3/info")
            .await?;
        let connection = timeout(Duration::from_secs(30), creds.connect())
            .await
            .map_err(|_| CoreError::Timeout)??;
        Ok::<_, CoreError>((connection, info))
    };
    let (connection, info) = tokio::select! {
        biased;
        _=&mut stopped=>return Ok(()),
        c=dial=>c?,
    };
    r.state
        .store()?
        .register_result(
            &r.context,
            &r.fence,
            &PrivateSocketResult {
                app,
                attempt,
                status: "connected",
                bot: Some(&info["bot"]),
            },
        )
        .await?;
    connection
        .serve_until(stopped, |v| private_event(r, cfg, app, v))
        .await
}
async fn private_event(r: &Run, cfg: &Feishu, app: &str, v: Value) -> Result<Option<Value>> {
    let card = match value(&v["header"]["event_type"]) {
        "im.message.receive_v1" => false,
        "card.action.trigger" => true,
        _ => return Ok(None),
    };
    if v["header"]["app_id"] != app {
        return Err(CoreError::Forbidden);
    }
    if !card {
        let e = v.get("event").unwrap_or(&v);
        if e["sender"]["sender_type"] != "user"
            || !matches!(e["message"]["chat_type"].as_str(), Some("group" | "p2p"))
        {
            return Ok(None);
        }
    }
    let x = channel::Incoming::parse(app, &v, card)?;
    cfg.permit(app)?;
    let scope = Scope {
        app_id: x.app,
        tenant_key: x.tenant,
        chat_id: x.chat,
        actor_open_id: x.actor,
        group: x.group,
        binding_version: 0,
        identity_version: 0,
    };
    let mut d = Delivery {
        source_key: channel::source(&scope, x.kind, &x.id),
        destination: core_wire::internal::RouteTarget {
            wid: r.context.wid(),
            target: core_wire::internal::Target::Workspace,
        },
        scope,
        message_id: x.id,
        kind: x.kind.into(),
        event: x.event,
        digest: String::new(),
    };
    d.digest = channel::digest(&d);
    let mut tx = write(r).await?;
    if !tx.feishu_bound(app, None).await? {
        return Err(CoreError::Forbidden);
    }
    let receipt = match tx.accept_feishu(None, &d, &*cfg.hooks).await {
        Ok(receipt) => receipt,
        Err(CoreError::Forbidden) if card => {
            return Ok(Some(json!({
                "toast": {"type": "error", "content": "仅主人可操作或审批已失效"}
            })));
        }
        Err(err) => return Err(err),
    };
    tx.commit().await?;
    Ok(receipt.response)
}

async fn maintenance(r: Run) -> Next {
    let mut tx = write(&r).await?;
    let more = tx.feishu_maintenance().await?;
    tx.commit().await?;
    due(if more { 0 } else { 60000 })
}
