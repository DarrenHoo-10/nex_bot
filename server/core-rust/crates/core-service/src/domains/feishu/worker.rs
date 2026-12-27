use super::*;
use core_store::postgres::PgWrite;
use futures_util::{StreamExt, stream::FuturesUnordered};
use jobs::{Job, Owner, Phase, Run, Schedule, Stop};

macro_rules! job {
    ($name:expr,$f:ident) => {
        job!($name, $f, Stop::Cancel)
    };
    ($name:expr,$f:ident,$stop:expr) => {
        Job {
            name: $name,
            owner: Owner::Workspace,
            schedule: Schedule::Due,
            stop: $stop,
            run: |r| Box::pin($f(r)),
        }
    };
}
pub const JOBS: &[Job] = &[
    job!(SEND, send, Stop::Drain(crate::http::DRAIN_TIMEOUT)),
    job!(
        "feishu.receipts",
        receipts,
        Stop::Drain(crate::http::DRAIN_TIMEOUT)
    ),
    job!(RECEIVE_JOB, inbound),
    job!(PUBLISH, publish),
    job!(
        AUTHORIZE,
        authorize,
        Stop::Drain(crate::http::DRAIN_TIMEOUT)
    ),
    job!("feishu.maintenance", maintenance),
    job!(PROFILE, profile, Stop::Drain(crate::http::DRAIN_TIMEOUT)),
    job!("feishu.groups", groups),
    job!("feishu.approvals", approvals),
    job!(PRIVATE, private, Stop::Drain(crate::http::DRAIN_TIMEOUT)),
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
    let mut tx = write(&r).await?;
    let more = tx.recover_feishu_parts().await?;
    tx.commit().await?;
    if more {
        return due(0);
    }
    for _ in 0..16 {
        if r.stop.is_cancelled() {
            return Ok(None);
        }
        let mut tx = write(&r).await?;
        let a = tx.claim_feishu_part().await?;
        tx.commit().await?;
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
    let shared_bot = if p.binding.is_some() {
        Some(cfg.shared(&p.app_id)?.bot.as_str())
    } else {
        None
    };
    if !store
        .read(&r.context)
        .await?
        .feishu_bound(&p.app_id, shared_bot)
        .await?
    {
        return Err(CoreError::Forbidden);
    }
    let upload = if p.msg_type == "upload_image" {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let meta: Value = serde_json::from_str(&p.content).map_err(|_| CoreError::Invalid)?;
        let (bytes, _) = store
            .read(&r.context)
            .await?
            .feishu_image(text(&meta["sticker"], 100)?)
            .await?;
        Some(STANDARD.encode(bytes))
    } else {
        None
    };
    if let Some(scope) = &p.binding {
        let masks = store
            .read(&r.context)
            .await?
            .vault_masks(&cfg.vault)
            .await?;
        if masks.contains(&s.content)
            || masks.contains(&s.scope.chat_id)
            || s.target_id.as_deref().is_some_and(|v| masks.contains(v))
        {
            return Err(CoreError::Forbidden);
        }
        cfg.verify_scope(scope).await?;
        if !store.read(&r.context).await?.feishu_send_allowed(p).await? {
            return Err(CoreError::Forbidden);
        }
        store.validate(&r.context, &r.fence).await?;
        let link = &cfg.shared(&p.app_id)?.link;
        let command = match upload {
            Some(base64) => Command::Upload {
                send: s.clone(),
                base64,
            },
            None => Command::Send(s.clone()),
        };
        if r.stop.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        return Ok(link.dispatch(&command).await);
    }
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
            // A revoked group must not disclose its history to a classifier.
            if let Some(b) = &x.binding {
                cfg.verify_scope(b).await?
            } else {
                cfg.permit(&x.app_id)?;
            }
            let mut input = if x.chat_type == "group" {
                store.read(&r.context).await?.feishu_judge_input(&x).await?
            } else {
                None
            };
            let mut attachments = media::collect(&r, &cfg, &x, &mut input).await?;
            if let Some(b) = &x.binding {
                cfg.verify_scope(b).await?;
            } else {
                cfg.permit(&x.app_id)?;
            }
            let scores = match &input {
                Some(v)
                    if cfg.channels.configured()
                        && v["imageDownloadFailed"] != true
                        && v["skipJudge"] != true =>
                {
                    let body = jev::gate(v);
                    timeout(Duration::from_secs(15), cfg.channels.judge(&body))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .and_then(jev::scores)
                }
                _ => None,
            };
            let bot = if let Some(b) = &x.binding {
                cfg.verify_scope(b).await?;
                let a = cfg.shared(&x.app_id)?;
                Some((a.bot.as_str(), a.open_id.as_str()))
            } else {
                cfg.permit(&x.app_id)?;
                None
            };
            let mut tx = write(&r).await?;
            if !attachments.images.is_empty() {
                tx.lock_workflow().await?;
                let files = r.state.service::<crate::domains::attachments::Files>()?;
                attachments.cli_bytes = files.references.cli_bytes(&mut tx).await?;
            }
            tx.route_feishu_media(
                &x,
                bot,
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
    let Some(shared) = &cfg.shared else {
        return cfg.channels.scan(token, expires).await;
    };
    let ack: Value = shared
        .link
        .post(
            REGISTER_SCAN,
            &ScanRoute {
                digest: core_domain::legacy_digest::hash(token),
                expires,
            },
        )
        .await?;
    if ack["ok"] != true {
        return Err(CoreError::Busy);
    }
    Ok(())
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
    let mut changed = store.subscribe();
    let mut active = std::collections::HashMap::<String, CancellationToken>::new();
    let mut sockets = FuturesUnordered::new();
    let mut refresh = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
        _=r.stop.cancelled()=>{while sockets.next().await.is_some(){}return Ok(None)}
        _=refresh.tick()=>{}
        Some(app)=sockets.next()=>{active.remove(&app);}
        notice=changed.recv()=>{if notice.is_ok_and(|n|n.topic!=PRIVATE||n.wid!=r.context.wid()){continue}}
        }
        if r.stop.is_cancelled() {
            while sockets.next().await.is_some() {}
            return Ok(None);
        }
        let ids = store.read(&r.context).await?.feishu_private_ids().await?;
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
    let lease = match r
        .state
        .optional_service::<crate::composition::ReceiverGate>()
    {
        Some(gate) => gate.acquire(r, app).await?,
        None => None,
    };
    let stopped = async {
        let revoked = async {
            match &lease {
                Some(lease) => lease.stop.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! { _=permit.cancelled()=>(), _=cancel.cancelled()=>(), _=revoked=>() }
    };
    tokio::pin!(stopped);
    let dial = async {
        let mut tx = write(r).await?;
        let creds = tx.private_credentials(app, &cfg.cipher).await?;
        tx.claim_private_socket(app, attempt, lease.is_some())
            .await?;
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
    tx.lock_workflow().await?;
    if !tx.feishu_bound(app, None).await? {
        return Err(CoreError::Forbidden);
    }
    let receipt = tx.accept_feishu(None, &d, &*cfg.hooks).await?;
    tx.commit().await?;
    Ok(receipt.response)
}

async fn receipts(r: Run) -> Next {
    let cfg = r.state.service::<Feishu>()?;
    if matches!(r.phase, Phase::Recover) {
        return due(0);
    }
    for _ in 0..8 {
        if r.stop.is_cancelled() {
            return Ok(None);
        }
        let mut tx = write(&r).await?;
        let part = tx.feishu_lookup_due().await?;
        tx.commit().await?;
        let Some(p) = part else {
            let at = r
                .state
                .store()?
                .read(&r.context)
                .await?
                .feishu_next_lookup()
                .await?;
            let ms = at.map_or(3600000, |at| at.saturating_sub(now()).clamp(0, 3600000));
            return Ok(Some(Instant::now() + Duration::from_millis(ms as u64)));
        };
        let Ok(shared) = cfg.shared(&p.app_id) else {
            continue;
        };
        let link = &shared.link;
        if let Ok(o) = link
            .post::<_, Outcome>(COMMAND, &Command::Lookup(request(&p)))
            .await
            && matches!(o.state.as_str(), "sent" | "failed" | "cancelled")
        {
            r.state
                .store()?
                .register_result(&r.context, &r.fence, &Confirmation::Lookup(&p, &o))
                .await?;
        }
    }
    due(0)
}

async fn maintenance(r: Run) -> Next {
    let mut tx = write(&r).await?;
    let more = tx.feishu_maintenance().await?;
    tx.commit().await?;
    due(if more { 0 } else { 60000 })
}
