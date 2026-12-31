use super::*;
use core_store::{domains::external_bots::ExternalResult, postgres::Attempt};
use futures_util::{StreamExt, stream};
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: SWEEP,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &[SWEEP],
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
        wake_topics: &["groups.external", core_store::postgres::topics::OUTBOX],
        run: |run| {
            Box::pin(async move {
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                // relay_group_wake enters D13 after claiming outbox rows.
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let due = tx.claim_due("groups.external", 8).await?;
                let full = due.len() == 8;
                if !due.is_empty() {
                    let port = run.state.service::<External>()?;
                    let key = run.state.service::<VaultKey>()?;
                    if !tx
                        .relay_group_batch_until(&port.services(&key), &due, || {
                            run.stop.is_cancelled()
                        })
                        .await?
                    {
                        // Roll back the claim and all local relays together.
                        return Ok(None);
                    }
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
        schedule: jobs::Schedule::LongDue,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[WAKE, core_store::postgres::topics::OUTBOX],
        run: |run| {
            Box::pin(async move {
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let store = run.state.store()?;
                let (due, full) = {
                    let _permit =
                        jobs::acquire_db_permit(&run.state, WAKE, &store.revoked()).await?;
                    if run.stop.is_cancelled() {
                        return Ok(None);
                    }
                    let mut tx = store.write(&run.context, &run.fence).await?;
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
                    (due, full)
                };
                let results = stream::iter(due)
                    .map(|a| send(&run, a))
                    .buffer_unordered(4)
                    .collect::<Vec<_>>()
                    .await;
                for result in results {
                    result?
                }
                if run.stop.is_cancelled() {
                    return Ok(None);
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
        wake_topics: &[organizer::JOB],
        run: |run| {
            Box::pin(async move {
                let port = run.state.service::<External>()?;
                let key = run.state.service::<VaultKey>()?;
                let auth = run
                    .state
                    .optional_service::<super::OrganizerAuthorization>();
                let ctx = auth.as_ref().map_or(&run.context, |a| &a.0);
                let mut tx = run.state.store()?.write(ctx, &run.fence).await?;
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
    let prepared = async {
        let url = net::address(&job.url, true)?;
        let secret = key.decrypt(&job.key)?;
        let addresses = tokio::select! {
            biased;
            _ = run.stop.cancelled() => return Err(CoreError::Busy),
            result = timeout(Duration::from_secs(10), net::destinations(&*port.transport, &url)) =>
                result.map_err(|_| CoreError::Timeout)??,
        };
        let seconds = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| CoreError::Internal)?
            .as_secs() as i64;
        let signature = net::signature(secret.as_bytes(), seconds, job.raw.as_bytes());
        Ok::<_, CoreError>((url, addresses, signature))
    }
    .await;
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
    if let Err(e) = store.validate(&run.context, &run.fence).await {
        if matches!(e, CoreError::Busy | CoreError::Timeout) {
            release_unsent(run, &a, true).await?;
        }
        return Err(e);
    }
    if run.stop.is_cancelled() {
        return release_unsent(run, &a, true).await;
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

/// Revalidate identity and referenced secret versions after every DNS wait.
/// Never open a write transaction while waiting for a redirect.
async fn fetch_ready(
    run: &jobs::Run,
    job: &core_store::domains::external_bots::Dispatch,
) -> Result<bool> {
    if run.stop.is_cancelled() {
        return Ok(false);
    }
    let store = run.state.store()?;
    store.validate(&run.context, &run.fence).await?;
    if !store
        .read(&run.context)
        .await?
        .external_fetch_live(job)
        .await?
    {
        return Err(CoreError::Forbidden);
    }
    Ok(!run.stop.is_cancelled())
}

async fn fetch(
    run: &jobs::Run,
    a: &Attempt,
    job: &core_store::domains::external_bots::Dispatch,
    port: &External,
    svc: &Services<'_>,
) -> Result<()> {
    let store = run.state.store()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut sending = false;
    let mut opened = false;
    let result: Result<Option<Value>> = async {
        let mut tx = store.write(&run.context, &run.fence).await?;
        if run.stop.is_cancelled() {
            tx.release_unsent_external(a, false).await?;
            return tx.commit().await.map(|_| None);
        }
        let (mut v, masks) = tx.external_fetch_material(svc, job).await?;
        tx.commit().await?;
        let mut url = net::address(&job.url, false)?;
        let secret = v["versions"].as_object().is_some_and(|m| !m.is_empty());
        let max = v["maxChars"].as_u64().unwrap_or(30000) as usize;
        let mut hops = 0;
        // Resolve before committing "sending". IP literals bypass DNS but
        // still pass the same destination policy as a resolved address.
        let first = tokio::select! {
            biased;
            _ = run.stop.cancelled() => None,
            result = tokio::time::timeout_at(deadline, net::destinations(&*port.transport, &url)) => Some(result),
        };
        let Some(first) = first.filter(|_| !run.stop.is_cancelled()) else {
            release_unsent(run, a, false).await?;
            return Ok(None);
        };
        let mut addresses = first.map_err(|_| error(400, "域名解析超时"))??;
        let mut tx = store.write(&run.context, &run.fence).await?;
        if !tx.external_fetch_live(job).await? {
            return Err(CoreError::Forbidden);
        }
        if run.stop.is_cancelled() {
            tx.release_unsent_external(a, false).await?;
            return tx.commit().await.map(|_| None);
        }
        if !tx.sending_external(svc, a, job).await? {
            return tx.commit().await.map(|_| None);
        }
        tx.commit().await?;
        sending = true;
        if !fetch_ready(run, job).await? {
            release_unsent(run, a, true).await?;
            return Ok(None);
        }
        let (res, head) = loop {
            let method = v["method"].as_str().ok_or(CoreError::Invalid)?;
            let head = method == "HEAD";
            let body = if matches!(method, "GET" | "HEAD") {
                None
            } else {
                v["body"].as_str()
            };
            if Instant::now() >= deadline {
                return Err(error(400, "请求超时"));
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
            opened = true;
            let res = match tokio::time::timeout_at(deadline, port.transport.fetch(request)).await {
                Ok(Ok(r)) => r,
                _ if transmission.sent() => return Err(CoreError::UnknownEffect),
                Err(_) | Ok(Err(CoreError::Timeout)) => return Err(error(400, "请求超时")),
                Ok(Err(_)) => return Err(error(400, "请求失败")),
            };
            if !matches!(res.status, 301 | 302 | 303 | 307 | 308) {
                break (res, head);
            }
            // The first response is definitive, but a redirect with a
            // pending hop is not a completed fetch. Never replay the first
            // request or expose its intermediate body to the caller.
            let incomplete = || error(502, "请求未完成，未继续跟随重定向");
            // Revocation or shutdown can race the response itself. Check
            // before inspecting Location (even when missing), and again
            // after resolving the next address, before opening that hop.
            let redirect_ready = async || match fetch_ready(run, job).await {
                Ok(true) => Ok(()),
                Err(CoreError::StaleFence) => Err(CoreError::StaleFence),
                _ => Err(incomplete()),
            };
            redirect_ready().await?;
            let Some(loc) = res.location.as_deref().filter(|s| !s.is_empty()) else {
                break (res, head);
            };
            let next = net::redirect(&url, loc, secret, hops, &mut v, res.status)?;
            addresses = tokio::select! {
                biased;
                _ = run.stop.cancelled() => return Err(incomplete()),
                result = tokio::time::timeout_at(deadline, net::destinations(&*port.transport, &next)) =>
                    result.ok().and_then(Result::ok).ok_or_else(incomplete)?,
            };
            redirect_ready().await?;
            url = next;
            hops += 1;
        };
        Ok(Some(net::response(url.as_str(), head, res, &masks, max)))
    }
    .await;
    let record = match &result {
        Ok(None) => return Ok(()),
        Ok(Some(v)) => ExternalResult::Fetch(a, svc.key, Some(v)),
        Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
        // A busy validation read before the first HTTP call is proven
        // unsent, even if the sending transition has already committed.
        Err(e @ (CoreError::Busy | CoreError::Timeout)) if !opened => {
            release_unsent(run, a, sending).await?;
            return Err(e.clone());
        }
        Err(e) if !sending => {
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
