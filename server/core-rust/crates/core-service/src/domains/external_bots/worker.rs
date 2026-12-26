use super::*;
use core_store::{domains::external_bots::ExternalResult, postgres::Attempt};
use futures_util::{StreamExt, stream};
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: SWEEP,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        run: |run| {
            Box::pin(async move {
                let port = run.state.service::<External>()?;
                let key = run.state.service::<VaultKey>()?;
                let svc = port.services(&key);
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                tx.sweep_delegations(svc.port, matches!(run.phase, jobs::Phase::Recover))
                    .await?;
                let more = tx.renew_external(&svc).await?;
                let seen = port.signals.take_seen(run.context.wid());
                tx.record_external_presence(&seen).await?;
                tx.commit().await?;
                Ok(Some(
                    Instant::now() + Duration::from_millis(if more { 1 } else { 30000 }),
                ))
            })
        },
    },
    jobs::Job {
        name: "groups.external",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        run: |run| {
            Box::pin(async move {
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                // relay_group_wake enters D13 after claiming outbox rows.
                tx.lock_workflow().await?;
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let due = tx.claim_due("groups.external", 8).await?;
                let full = due.len() == 8;
                if !due.is_empty() {
                    let port = run.state.service::<External>()?;
                    let key = run.state.service::<VaultKey>()?;
                    if run.stop.is_cancelled() {
                        return Ok(None);
                    }
                    tx.relay_group_batch(&port.services(&key), &due).await?;
                }
                tx.commit().await?;
                Ok(Some(
                    Instant::now() + Duration::from_millis(if full { 1 } else { 5000 }),
                ))
            })
        },
    },
    jobs::Job {
        name: WAKE,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        run: |run| {
            Box::pin(async move {
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                tx.lock_workflow().await?;
                tx.recover_effects().await?;
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let due = tx.claim_due(WAKE, 4).await?;
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let full = due.len() == 4;
                tx.commit().await?;
                let results = stream::iter(due)
                    .map(|a| send(&run, a))
                    .buffer_unordered(4)
                    .collect::<Vec<_>>()
                    .await;
                for result in results {
                    result?
                }
                Ok(Some(
                    Instant::now() + Duration::from_millis(if full { 1 } else { 5000 }),
                ))
            })
        },
    },
    jobs::Job {
        name: organizer::JOB,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        run: |run| {
            Box::pin(async move {
                let port = run.state.service::<External>()?;
                let key = run.state.service::<VaultKey>()?;
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let next = tx.organizer_tick(&port.services(&key)).await?;
                tx.commit().await?;
                Ok(Some(Instant::now() + next))
            })
        },
    },
];
async fn release_unsent(run: &jobs::Run, a: &Attempt, sending: bool) -> Result<()> {
    let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
    tx.release_unsent_external(a, sending).await?;
    tx.commit().await?;
    Ok(())
}

async fn send(run: &jobs::Run, a: Attempt) -> Result<()> {
    if run.stop.is_cancelled() {
        return release_unsent(run, &a, false).await;
    }
    let store = run.state.store()?;
    let port = run.state.service::<External>()?;
    let key = run.state.service::<VaultKey>()?;
    let svc = port.services(&key);
    let mut tx = store.write(&run.context, &run.fence).await?;
    if run.stop.is_cancelled() {
        tx.release_unsent_external(&a, false).await?;
        tx.commit().await?;
        return Ok(());
    }
    let dispatch = tx.external_dispatch(&svc, &a).await?;
    tx.commit().await?;
    let Some(job) = dispatch else { return Ok(()) };
    if run.stop.is_cancelled() {
        return release_unsent(run, &a, false).await;
    }
    if job.kind == "fetch" {
        return fetch(run, &a, &job, &port, &svc).await;
    }
    // Decode and resolve before recording a possible network effect.
    let prepare = async {
        let url = net::address(&job.url, true)?;
        let secret = key.decrypt(&job.key)?;
        let addresses = timeout(
            Duration::from_secs(10),
            net::destinations(&*port.transport, &url),
        )
        .await
        .map_err(|_| CoreError::Timeout)??;
        let seconds = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| CoreError::Internal)?
            .as_secs() as i64;
        let signature = net::signature(secret.as_bytes(), seconds, job.raw.as_bytes());
        Ok::<_, CoreError>((url, addresses, signature))
    };
    let prepared = tokio::select! {
        biased;
        _ = run.stop.cancelled() => return release_unsent(run,&a,false).await,
        result = prepare => result,
    };
    let mut tx = store.write(&run.context, &run.fence).await?;
    if run.stop.is_cancelled() {
        tx.release_unsent_external(&a, false).await?;
        return tx.commit().await.map(|_| ());
    }
    if !tx.sending_external(&svc, &a, &job).await? {
        return tx.commit().await.map(|_| ());
    }
    let Ok((url, addresses, signature)) = prepared else {
        tx.finish_external(&a, &job, Some(400)).await?;
        return tx.commit().await.map(|_| ());
    };
    tx.commit().await?;
    store.validate(&run.context, &run.fence).await?;
    if run.stop.is_cancelled() {
        return return_unsent(run, &a).await;
    }
    let post = net::Transmission::default();
    let status = timeout(
        Duration::from_secs(10),
        port.transport.post(net::Post {
            url: &url,
            addresses,
            transmission: &post,
            raw: job.raw.as_bytes(),
            signature,
        }),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .or_else(|| (!post.sent()).then_some(400));
    store
        .register_result(
            &run.context,
            &run.fence,
            &ExternalResult::Wake(&a, &job, status),
        )
        .await
}

// The sending transition committed, but no transport has been called.
// Only a proven unsent attempt is eligible for a later dispatch.
async fn return_unsent(run: &jobs::Run, a: &Attempt) -> Result<()> {
    let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
    tx.defer_unsent_external(a).await?;
    tx.commit().await?;
    Ok(())
}

async fn fetch(
    run: &jobs::Run,
    a: &Attempt,
    job: &core_store::domains::external_bots::Dispatch,
    port: &External,
    svc: &Services<'_>,
) -> Result<()> {
    let store = run.state.store()?;
    let mut started = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    let result: Result<Option<Value>> = async {
        let mut tx = store.write(&run.context, &run.fence).await?;
        let (mut v, masks) = tx.external_fetch_material(svc, job).await?;
        tx.commit().await?;
        let mut url = net::address(&job.url, false)?;
        let secret = v["versions"].as_object().is_some_and(|m| !m.is_empty());
        let max = v["maxChars"].as_u64().unwrap_or(30000) as usize;
        let mut hops = 0;
        loop {
            if run.stop.is_cancelled() {
                return if started {
                    Err(CoreError::UnknownEffect)
                } else {
                    release_unsent(run,a,false).await?;
                    Ok(None)
                };
            }
            let addresses = tokio::select! {
                biased;
                _=run.stop.cancelled()=> {
                    if started {return Err(CoreError::UnknownEffect);}
                    release_unsent(run,a,false).await?;
                    return Ok(None);
                }
                result=tokio::time::timeout_at(deadline, net::destinations(&*port.transport, &url))=>result.map_err(|_| error(400, "域名解析超时"))??,
            };
            let method = v["method"].as_str().ok_or(CoreError::Invalid)?;
            let body = if matches!(method, "GET" | "HEAD") {
                None
            } else {
                v["body"].as_str()
            };
            if !started {
                let mut tx = store.write(&run.context, &run.fence).await?;
                tx.lock_workflow().await?;
                if !tx.external_fetch_live(job).await? {
                    return Err(CoreError::Forbidden);
                }
                if run.stop.is_cancelled() {
                    tx.release_unsent_external(a,false).await?;
                    tx.commit().await?;
                    return Ok(None);
                }
                if !tx.sending_external(svc, a, job).await? {
                    tx.commit().await?;
                    return Ok(None);
                }
                tx.commit().await?;
                started = true;
            } else {
                store.validate(&run.context, &run.fence).await?;
                if !store
                    .read(&run.context)
                    .await?
                    .external_fetch_live(job)
                    .await?
                {
                    return Err(CoreError::Forbidden);
                }
            }
            if Instant::now() >= deadline {
                return Err(error(400, "请求超时"));
            }
            if run.stop.is_cancelled() {
                if hops > 0 {
                    return Err(CoreError::UnknownEffect);
                }
                return_unsent(run, a).await?;
                return Ok(None);
            }
            let transmission = net::Transmission::default();
            let request = net::Fetch {
                transmission: &transmission,
                url: &url,
                method,
                addresses,
                headers: &v["headers"],
                body,
            };
            let res = match tokio::time::timeout_at(deadline, port.transport.fetch(request)).await {
                Ok(Ok(r)) => r,
                _ if transmission.sent() => return Err(CoreError::UnknownEffect),
                Err(_) | Ok(Err(CoreError::Timeout)) => return Err(error(400, "请求超时")),
                Ok(Err(_)) => return Err(error(400, "请求失败")),
            };
            if matches!(res.status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = res.location.as_deref().filter(|s| !s.is_empty())
            {
                url = net::redirect(&url, loc, secret, hops, &mut v, res.status)?;
                hops += 1;
                continue;
            }
            return Ok(Some(net::response(
                url.as_str(),
                method == "HEAD",
                res,
                &masks,
                max,
            )));
        }
    }
    .await;
    let record = match &result {
        Ok(None) => return Ok(()),
        Ok(Some(v)) => ExternalResult::Fetch(a, svc.key, Some(v)),
        Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
        Err(CoreError::Busy) if !started => return Err(CoreError::Busy),
        Err(CoreError::Timeout) if !started => return Err(CoreError::Timeout),
        Err(e) if !started => {
            let mut tx = store.write(&run.context, &run.fence).await?;
            tx.reject_external_fetch(a, false, e).await?;
            return tx.commit().await.map(|_| ());
        }
        Err(CoreError::UnknownEffect | CoreError::Busy | CoreError::Timeout) => {
            ExternalResult::Fetch(a, svc.key, None)
        }
        Err(e) => ExternalResult::Refused(a, e),
    };
    store
        .register_result(&run.context, &run.fence, &record)
        .await
}
