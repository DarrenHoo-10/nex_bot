use super::*;
use futures_util::{StreamExt, stream};
use jobs::{Job, Owner, Phase, Run, Schedule, Stop};
pub const JOBS: &[Job] = &[
    Job {
        name: ROUTER,
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        run: |r| Box::pin(dispatch(r, Some(Target::Workspace))),
    },
    Job {
        name: LEGACY,
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        run: |r| Box::pin(dispatch(r, Some(Target::Legacy))),
    },
    Job {
        name: CARDS,
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
        run: |r| Box::pin(dispatch(r, None)),
    },
    Job {
        name: "feishu.connection",
        owner: Owner::Edge,
        schedule: Schedule::Due,
        stop: Stop::Drain(crate::http::DRAIN_TIMEOUT),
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
        let mut tx = store.write(&r.context, &r.fence).await?;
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
            link.post::<_, Receipt>(RECEIVE, &d).await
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
    let guard = cfg.guard(app)?;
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
    let mut tx = store.write(&r.context, &r.fence).await?;
    let creds = tx.channel_credentials(app, &cfg.cipher).await?;
    let generation = Uuid::new_v4();
    tx.claim_feishu_socket(app, generation).await?;
    let mut reservation = SocketGuard(Some((wid, app.to_owned(), generation)));
    tx.commit().await?;
    let serve = async {
        let socket = tokio::select! {
            biased;
            _=guard.revoked.cancelled()=>return Err(CoreError::StaleFence),
            _=r.stop.cancelled()=>return Ok(()),
            result=timeout(Duration::from_secs(30),creds.connect())=>result.map_err(|_|CoreError::Timeout)??,
        };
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
                    tokio::select! {_=guard.revoked.cancelled()=>(),_=r.stop.cancelled()=>()}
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
