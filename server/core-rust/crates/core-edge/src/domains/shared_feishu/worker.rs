use super::*;
use futures_util::{StreamExt, stream};
use jobs::{Job, Owner, Phase, Run, Schedule, Stop};
pub const JOBS: &[Job] = &[
    Job {
        name: ROUTER,
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[ROUTER, core_store::postgres::topics::FEISHU],
        run: |r| Box::pin(dispatch(r, Some(Target::Workspace))),
    },
    Job {
        name: LEGACY,
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[LEGACY, core_store::postgres::topics::FEISHU],
        run: |r| Box::pin(dispatch(r, Some(Target::Legacy))),
    },
    Job {
        name: CARDS,
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[CARDS, core_store::postgres::topics::FEISHU],
        run: |r| Box::pin(dispatch(r, None)),
    },
    Job {
        name: "feishu.connection",
        owner: Owner::Edge,
        schedule: Schedule::LongLived(Duration::from_secs(1)),
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[],
        run: |r| Box::pin(connection(r)),
    },
];

async fn recover(r: &Run) -> Result<()> {
    let store = r.state.store()?;
    loop {
        if r.stop.is_cancelled() {
            return Ok(());
        }
        let mut tx = store.write(&r.context, &r.fence).await?;
        let more = tx.recover_feishu().await?;
        tx.commit().await?;
        if !more {
            return Ok(());
        }
    }
}

async fn earliest<I, F>(jobs: I, now: i64) -> i64
where
    I: IntoIterator<Item = F>,
    F: Future<Output = Result<Option<i64>>>,
{
    let mut due = now + 30000;
    let mut pending = stream::iter(jobs).buffer_unordered(13);
    while let Some(result) = pending.next().await {
        match result {
            Ok(Some(at)) => due = due.min(at),
            Ok(None) => {}
            Err(_) => due = due.min(now + 5000),
        }
    }
    due
}
async fn dispatch(r: Run, kind: Option<Target>) -> Result<Option<Instant>> {
    let cfg = r.state.service::<Arc<Shared>>()?;
    let store = r.state.store()?;
    if matches!(r.phase, Phase::Recover) {
        if kind == Some(Target::Workspace) {
            recover(&r).await?
        }
        return Ok(Some(Instant::now()));
    }
    let mut more = false;
    if kind == Some(Target::Workspace) {
        let mut tx = store.write(&r.context, &r.fence).await?;
        more = tx.expire_feishu_sends().await?;
        tx.commit().await?;
        let mut tx = store.write(&r.context, &r.fence).await?;
        more |= tx.clean_feishu_account().await?;
        tx.commit().await?;
    }
    // Cards have their own wake-up and deadline. One offline legacy account
    // cannot delay the other eleven or block an unrelated card behind a POST.
    let jobs = cfg
        .links
        .iter()
        .filter(|l| kind.is_none_or(|k| l.target.target == k))
        .map(|link| dispatch_link(&r, &cfg, link, kind.is_none()))
        .collect::<Vec<_>>();
    let due = earliest(jobs, now()).await;
    Ok(Some(
        Instant::now() + Duration::from_millis(if more { 0 } else { (due - now()).max(0) as u64 }),
    ))
}
async fn dispatch_link(r: &Run, cfg: &Shared, link: &Link, card: bool) -> Result<Option<i64>> {
    let store = r.state.store()?;
    cfg.link(link.target.wid)?;
    let budget = Duration::from_millis(if card { 1250 } else { 4000 });
    let until = Instant::now() + budget;
    for _ in 0..8 {
        if r.stop.is_cancelled() || Instant::now() >= until {
            break;
        }
        let call = Call {
            deadline: until,
            cancel: r.stop.child_token(),
        };
        let channel = if r.state.optional_service::<gate::SharedGate>().is_some() {
            if link.target.target != Target::Workspace {
                return Ok(None);
            }
            if store
                .read(&r.context)
                .await?
                .feishu_lane_due(link.target.wid, card)
                .await?
                .is_none_or(|due| due > now())
            {
                break;
            }
            gate::enter(
                &r.state,
                cfg.app.as_deref().ok_or(CoreError::Forbidden)?,
                link.target,
                None,
                &call,
            )
            .await?
        } else {
            None
        };
        let mut tx = store.write(&r.context, &r.fence).await?;
        if let Some(lease) = &channel {
            lease.protect(&mut tx);
        }
        let d = tx.claim_feishu_dispatch(link.target, now(), card).await?;
        tx.commit().await?;
        let Some((d, attempt)) = d else { break };
        let send = async {
            cfg.guard(&d.scope.app_id)?;
            if (!d.scope.group || link.target.target == Target::Legacy)
                && !cfg.authority.authorized(link.target).await?
            {
                return Err(CoreError::Unauthorized);
            }
            store
                .read(&r.context)
                .await?
                .feishu_live(link.target.wid, &d.scope)
                .await?;
            if let Some(lease) = &channel {
                lease.check(gate::Phase::Connected, &call).await?;
                link.post::<_, Receipt>(RECEIVE, &lease.delivery(&d)?).await
            } else {
                link.post::<_, Receipt>(RECEIVE, &d).await
            }
        };
        let Ok(Ok(receipt)) = tokio::time::timeout_at(until, send).await else {
            break;
        };
        store
            .register_result(
                &r.context,
                &r.fence,
                &DispatchResult {
                    attempt,
                    delivery: &d,
                    receipt: &receipt,
                },
            )
            .await?;
    }
    store
        .read(&r.context)
        .await?
        .feishu_lane_due(link.target.wid, card)
        .await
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
    let call = Call {
        cancel: r.stop.child_token(),
        deadline: Instant::now() + Duration::from_secs(3),
    };
    let channel = gate::enter(&r.state, app, cfg.link(cfg.primary)?.target, None, &call).await?;
    if let Some(lease) = &channel {
        if !lease.matches(generation)
            || candidate.is_some_and(|wid| wid != cfg.primary)
            || [0, 1]
                .into_iter()
                .any(|i| observed[i][2] == true && observed[i][4] != cfg.primary.to_string())
        {
            return Err(CoreError::Forbidden);
        }
    }
    let mut proof = None;
    // Message delivery rechecks authorization after persistence. Only binding,
    // automatic group claims and old QR bootstrap need proof before the pin.
    if let Some(wid) = candidate {
        let target = cfg.link(wid)?.target;
        if (event.code_hash.is_some()
            || (event.group && (observed[1].is_null() || observed[1][2] == false))
            || (wid == cfg.primary && observed[0].is_null()))
            && timeout(Duration::from_secs(2), cfg.authority.authorized(target))
                .await
                .map_err(|_| CoreError::Timeout)??
        {
            proof = Some(store.read(&r.context).await?.feishu_account(wid).await?)
        }
    }
    cfg.guard(app)?;
    if let Some(lease) = &channel {
        lease.check(gate::Phase::Connected, &call).await?;
    }
    let mut tx = store.write(&r.context, &r.fence).await?;
    if let Some(lease) = &channel {
        lease.protect(&mut tx);
    }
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
// A cancelled job or failed post-close commit can leave a reservation
// in this same epoch. Preserve its exact generation until a later job
// releases it. Across process crashes the D02 writer epoch takes over.
type Orphan = (Uuid, String, Uuid);
static ORPHANS: std::sync::Mutex<Vec<Orphan>> = std::sync::Mutex::new(Vec::new());
struct SocketGuard(Option<Orphan>);
impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Some(key) = self.0.take() {
            ORPHANS.lock().unwrap_or_else(|e| e.into_inner()).push(key)
        }
    }
}
async fn connection(r: Run) -> Result<Option<Instant>> {
    let cfg = r.state.service::<Arc<Shared>>()?;
    let Some(app) = cfg.app.as_deref() else {
        return Ok(Some(Instant::now() + Duration::from_secs(300)));
    };
    let store = r.state.store()?;
    if matches!(r.phase, Phase::Recover) {
        recover(&r).await?;
        return Ok(Some(Instant::now()));
    }
    let wid = r.context.wid();
    let abandoned: Vec<_> = ORPHANS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(w, a, _)| *w == wid && a == app)
        .cloned()
        .collect();
    if !abandoned.is_empty() {
        for (_, _, g) in &abandoned {
            store
                .register_result(
                    &r.context,
                    &r.fence,
                    &SocketClosed {
                        app,
                        generation: *g,
                    },
                )
                .await?;
        }
        ORPHANS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|k| !abandoned.contains(k));
        return Ok(Some(Instant::now()));
    }
    if r.stop.is_cancelled() {
        return Ok(None);
    }
    let guard = cfg.guard(app)?;
    let generation = Uuid::new_v4();
    let call = Call {
        deadline: Instant::now() + Duration::from_secs(30),
        cancel: r.stop.child_token(),
    };
    let channel = gate::enter(
        &r.state,
        app,
        cfg.link(cfg.primary)?.target,
        Some(generation),
        &call,
    )
    .await?;
    let mut tx = store.write(&r.context, &r.fence).await?;
    if let Some(lease) = &channel {
        lease.protect(&mut tx);
    }
    let creds = tx.channel_credentials(app, &cfg.cipher).await?;
    tx.claim_feishu_socket(app, generation).await?;
    let mut reservation = SocketGuard(Some((wid, app.to_owned(), generation)));
    tx.commit().await?;
    let serve = async {
        let revoked = channel
            .as_ref()
            .map(gate::Lease::stop)
            .unwrap_or_else(|| guard.revoked.clone());
        let dial = async {
            if let Some(lease) = &channel {
                lease.check(gate::Phase::Reserved, &call).await?;
                creds
                    .connect_checked(true, lease.check(gate::Phase::Reserved, &call))
                    .await
            } else {
                creds.connect().await
            }
        };
        let socket = tokio::select! {
            biased;
            _=revoked.cancelled()=>return Err(CoreError::StaleFence),
            _=r.stop.cancelled()=>return Ok(()),
            result=tokio::time::timeout_at(call.deadline,dial)=>result.map_err(|_|CoreError::Timeout)??,
        };
        if let Some(lease) = &channel {
            lease.check(gate::Phase::Reserved, &call).await?;
        }
        store
            .register_result(
                &r.context,
                &r.fence,
                &SocketOpened {
                    app,
                    generation,
                    last: guard.last_key.as_deref(),
                    disconnected: guard.disconnected,
                    authenticated: now(),
                    catchup: &guard.catchup,
                },
            )
            .await?;
        socket
            .serve_until(
                async {
                    loop {
                        tokio::select! {
                            biased;
                            _=revoked.cancelled()=>break,
                            _=r.stop.cancelled()=>break,
                            _=tokio::time::sleep(Duration::from_secs(2)), if channel.is_some()=>{
                                let idle=Call{deadline:Instant::now()+Duration::from_secs(3),cancel:r.stop.child_token()};
                                if let Some(lease)=&channel && lease.check(gate::Phase::Connected,&idle).await.is_err(){break;}
                            }
                        }
                    }
                },
                |v| receive(&r, &cfg, app, generation, v),
            )
            .await
    };
    let result = serve.await;
    // Drop the socket before advertising that another owner may dial.
    store
        .register_result(&r.context, &r.fence, &SocketClosed { app, generation })
        .await?;
    reservation.0 = None;
    result?;
    Ok(Some(Instant::now() + Duration::from_secs(2)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn twelve_legacy_targets_progress_independently() {
        let barrier = tokio::sync::Barrier::new(12);
        let jobs = (0..12).map(|i| {
            let barrier = &barrier;
            async move {
                barrier.wait().await;
                if i == 0 {
                    Err(CoreError::Busy)
                } else {
                    Ok(Some(10 + i))
                }
            }
        });
        assert_eq!(
            timeout(Duration::from_secs(1), earliest(jobs, 0))
                .await
                .unwrap(),
            11
        );
    }
}
