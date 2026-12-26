use super::*;
use jobs::{Job, Owner, Phase, Run, Schedule, Stop};
pub const JOBS: &[Job] = &[
    Job {
        name: ROUTER,
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        run: |r| Box::pin(dispatch(r, Target::Workspace)),
    },
    Job {
        name: LEGACY,
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        run: |r| Box::pin(dispatch(r, Target::Legacy)),
    },
    Job {
        name: "feishu.connection",
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Drain(Duration::from_secs(4)),
        run: |r| Box::pin(connection(r)),
    },
];

async fn dispatch(r: Run, kind: Target) -> Result<Option<Instant>> {
    let cfg = r.state.service::<Shared>()?;
    let store = r.state.store()?;
    let mut due = now() + 30_000;
    if kind == Target::Workspace {
        let mut tx = store.write(&r.context, &r.fence).await?;
        if matches!(r.phase, Phase::Recover) {
            tx.recover_feishu().await?
        } else {
            tx.expire_feishu_sends().await?
        }
        tx.commit().await?;
    }
    for link in cfg.links.iter().filter(|l| l.target.target == kind) {
        cfg.link(link.target.wid)?;
        // One transaction per item. No held connection while waiting on N or W.
        for _ in 0..8 {
            let mut tx = store.write(&r.context, &r.fence).await?;
            let d = tx.next_feishu(link.target, now()).await?;
            tx.commit().await?;
            let Some(d) = d else { break };
            let send = async {
                cfg.guard(&d.scope.app_id)?;
                if !d.scope.group && !cfg.authority.authorized(link.target).await? {
                    return Err(CoreError::Unauthorized);
                }
                store
                    .read(&r.context)
                    .await?
                    .feishu_live(link.target.wid, &d.scope)
                    .await?;
                link.post::<_, Receipt>(RECEIVE, &d).await
            };
            let Ok(Ok(receipt)) = timeout(Duration::from_secs(4), send).await else {
                break;
            };
            let mut tx = store.write(&r.context, &r.fence).await?;
            tx.finish_feishu(&d, Some(&receipt)).await?;
            tx.commit().await?;
        }
        if let Some(at) = store
            .read(&r.context)
            .await?
            .feishu_due(link.target.wid)
            .await?
        {
            due = due.min(at)
        }
    }
    Ok(Some(
        Instant::now() + Duration::from_millis((due - now()).max(0) as u64),
    ))
}
async fn receive(
    r: &Run,
    cfg: &Shared,
    app: &str,
    generation: Uuid,
    v: Value,
) -> Result<Option<Value>> {
    let card = match v["header"]["event_type"].as_str() {
        Some("card.action.trigger") => true,
        Some("im.message.receive_v1") => false,
        _ => return Ok(None),
    };
    if v["header"]["app_id"] != app {
        return Err(CoreError::Forbidden);
    }
    let event = Incoming::parse(app, &v, card)?;
    let store = r.state.store()?;
    let mut read = store.read(&r.context).await?;
    let observed = read.feishu_observation(&event).await?;
    let candidate = read.binding_candidate(&event, cfg.primary).await?;
    drop(read);
    let mut proof = None;
    // Message delivery rechecks authorization after persistence. Only binding,
    // automatic group claims and old QR bootstrap need proof before the pin.
    if let Some(wid) = candidate {
        let target = cfg.link(wid)?.target;
        if (event.code_hash.is_some()
            || (event.group && observed[1].is_null())
            || (wid == cfg.primary && observed[0].is_null()))
            && timeout(Duration::from_secs(2), cfg.authority.authorized(target))
                .await
                .map_err(|_| CoreError::Timeout)??
        {
            proof = Some(store.read(&r.context).await?.feishu_account(wid).await?)
        } else if event.code_hash.is_some() {
            return Err(CoreError::Unauthorized);
        }
    }
    cfg.guard(app)?;
    let mut tx = store.write(&r.context, &r.fence).await?;
    if tx
        .feishu_receive_checked(&event, proof.as_ref(), cfg.primary, Some(&observed))
        .await?
    {
        let key = core_domain::legacy_digest::hash(
            &json!([app, event.tenant, event.chat, event.id]).to_string(),
        );
        tx.first_feishu(app, generation, &key).await?;
    }
    tx.commit().await?;
    if card {
        // Wait for the receipt only up to the upstream callback deadline.
        // A slow W never blocks reads or causes another card invocation.
        let mut notices = store.subscribe();
        let ack = async {
            loop {
                if let Some(v) = store
                    .read(&r.context)
                    .await?
                    .feishu_card_result(&event)
                    .await?
                {
                    return Ok(Some(v));
                }
                while let Ok(n) = notices.recv().await {
                    if n.topic == "feishu.card" && n.wid == r.context.wid() {
                        break;
                    }
                }
            }
        };
        return timeout(Duration::from_millis(1600), ack)
            .await
            .unwrap_or(Ok(None));
    }
    Ok(None)
}
async fn connection(r: Run) -> Result<Option<Instant>> {
    let cfg = r.state.service::<Shared>()?;
    let Some(app) = cfg.app.as_deref() else {
        return Ok(Some(Instant::now() + Duration::from_secs(300)));
    };
    let store = r.state.store()?;
    let guard = cfg.guard(app)?;
    let mut tx = store.write(&r.context, &r.fence).await?;
    if matches!(r.phase, Phase::Recover) {
        tx.recover_feishu().await?;
        tx.commit().await?;
        return Ok(Some(Instant::now()));
    }
    let creds = tx.channel_credentials(app, &cfg.cipher).await?;
    tx.channel_state(app, "busy").await?;
    tx.commit().await?;
    let connection = tokio::select! {
    _=guard.revoked.cancelled()=>return Err(CoreError::StaleFence),
    _=r.stop.cancelled()=>return Ok(None),
    result=timeout(Duration::from_secs(30),creds.connect())=>result.map_err(|_|CoreError::Timeout)?
    };
    let mut tx = store.write(&r.context, &r.fence).await?;
    let socket = match connection {
        Ok(c) => c,
        Err(e) => {
            tx.channel_state(app, "error").await?;
            tx.commit().await?;
            return Err(e);
        }
    };
    let generation = Uuid::new_v4();
    tx.handoff_feishu(
        app,
        generation,
        guard.last_key.as_deref(),
        guard.disconnected,
        now(),
        &guard.catchup,
    )
    .await?;
    tx.channel_state(app, "connected").await?;
    tx.commit().await?;
    let result = tokio::select! {
    _=guard.revoked.cancelled()=>Err(CoreError::StaleFence),
    result=socket.serve(r.stop.clone(),|v|receive(&r,&cfg,app,generation,v))=>result
    };
    let mut tx = store.write(&r.context, &r.fence).await?;
    tx.feishu_disconnect(app, generation).await?;
    tx.commit().await?;
    result?;
    Ok(Some(Instant::now() + Duration::from_secs(5)))
}
