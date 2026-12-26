use super::*;
use core_store::postgres::Attempt;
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
                tx.renew_external(&svc).await?;
                tx.commit().await?;
                Ok(Some(Instant::now() + Duration::from_secs(30)))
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
                    for a in due {
                        if run.stop.is_cancelled() {
                            return Ok(None);
                        }
                        tx.relay_group_wake(&port.services(&key), &a).await?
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
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        run: |run| {
            Box::pin(async move {
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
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
    let url = net::address(&job.url, true)?;
    let host = url.host_str().ok_or(CoreError::Invalid)?;
    let addresses = tokio::select! {
        biased;
        _ = run.stop.cancelled() => return release_unsent(run,&a,false).await,
        result = timeout(Duration::from_secs(10), port.transport.resolve(host)) =>
            result.ok().and_then(Result::ok).and_then(|ips| net::checked_dns(ips).ok()),
    };
    let seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| CoreError::Internal)?
        .as_secs() as i64;
    let signature = net::signature(
        key.decrypt(&job.key)?.as_bytes(),
        seconds,
        job.raw.as_bytes(),
    );
    let mut tx = store.write(&run.context, &run.fence).await?;
    if run.stop.is_cancelled() {
        tx.release_unsent_external(&a, false).await?;
        tx.commit().await?;
        return Ok(());
    }
    let live = tx.sending_external(&svc, &a, &job).await?;
    tx.commit().await?;
    if !live {
        return Ok(());
    }
    let status = if let Some(addresses) = addresses {
        store.validate(&run.context, &run.fence).await?;
        if run.stop.is_cancelled() {
            return release_unsent(run, &a, true).await;
        }
        timeout(
            Duration::from_secs(10),
            port.transport.post(net::Post {
                url: &url,
                addresses,
                raw: job.raw.as_bytes(),
                signature,
            }),
        )
        .await
        .ok()
        .and_then(Result::ok)
    } else {
        Some(400)
    };
    let mut tx = store.write(&run.context, &run.fence).await?;
    tx.finish_external(&a, &job, status).await?;
    tx.commit().await?;
    Ok(())
}

/// Check the binding for each HTTP hop, including after any wait for a
/// database connection. Cancellation before the first hop releases the
/// attempt. After a redirect the last completed response is still usable.
async fn fetch_ready(
    run: &jobs::Run,
    job: &core_store::domains::external_bots::Dispatch,
) -> Result<bool> {
    if run.stop.is_cancelled() {
        return Ok(false);
    }
    let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
    if !tx.external_fetch_live(job).await? {
        return Err(CoreError::Forbidden);
    }
    tx.commit().await?;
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
    let mut tx = store.write(&run.context, &run.fence).await?;
    if run.stop.is_cancelled() {
        tx.release_unsent_external(a, false).await?;
        tx.commit().await?;
        return Ok(());
    }
    let material = tx.external_fetch_material(svc, job).await;
    if material.is_ok() {
        tx.commit().await?;
    } else {
        drop(tx);
    }
    // Resolve before committing "sending". Stopping during DNS does not
    // count as a network attempt, including after a vault lookup.
    let prepared = async {
        let (v, masks) = material?;
        let url = net::address(&job.url, false)?;
        let host = url.host_str().ok_or(CoreError::Invalid)?;
        let addresses = tokio::select! {
            biased;
            _ = run.stop.cancelled() => return Err(CoreError::Busy),
            result=timeout(Duration::from_secs(10),port.transport.resolve(host)) =>
                net::checked_dns(result.map_err(|_|CoreError::Timeout)??)?,
        };
        Ok((v, masks, url, addresses))
    }
    .await;
    let mut tx = store.write(&run.context, &run.fence).await?;
    tx.lock_workflow().await?;
    if run.stop.is_cancelled() {
        tx.release_unsent_external(a, false).await?;
        return tx.commit().await.map(|_| ());
    }
    let Ok((mut v, masks, mut url, initial)) = prepared else {
        tx.reject_external_fetch(a).await?;
        return tx.commit().await.map(|_| ());
    };
    if !tx.sending_external(svc, a, job).await? {
        return tx.commit().await.map(|_| ());
    }
    tx.commit().await?;
    if run.stop.is_cancelled() {
        return release_unsent(run, a, true).await;
    }
    let mut started = false;
    let outcome = timeout(Duration::from_secs(30), async {
        let secret = v["versions"].as_object().is_some_and(|m| !m.is_empty());
        let max = v["maxChars"].as_u64().unwrap_or(30000) as usize;
        let mut hops = 0;
        let mut addresses = initial;
        if !fetch_ready(run, job).await? {
            return Err(CoreError::Busy);
        }
        let (res, head) = loop {
            let method = v["method"].as_str().ok_or(CoreError::Invalid)?;
            let head = method == "HEAD";
            started = true;
            let res = port
                .transport
                .fetch(net::Fetch {
                    url: &url,
                    method,
                    addresses,
                    headers: &v["headers"],
                    body: v["body"].as_str(),
                })
                .await?;
            let Some(loc) = res.location.as_deref() else {
                break (res, head);
            };
            if run.stop.is_cancelled() || !matches!(res.status, 301 | 302 | 303 | 307 | 308) {
                break (res, head);
            }
            // Keep the responding URL and method until the next hop is
            // ready. A cancelled lookup is not an unknown HTTP result.
            let next = net::redirect(&url, loc, secret, hops, &mut v, res.status)?;
            let host = next.host_str().ok_or(CoreError::Invalid)?;
            let ips = tokio::select! {
                biased;
                _ = run.stop.cancelled() => break (res, head),
                ips = port.transport.resolve(host) => ips,
            };
            if run.stop.is_cancelled() {
                break (res, head);
            }
            addresses = net::checked_dns(ips?)?;
            if !fetch_ready(run, job).await? {
                break (res, head);
            }
            url = next;
            hops += 1;
        };
        let body = if head {
            String::new()
        } else if res.content_type.to_lowercase().contains("html") {
            net::readable(&res.text)
        } else {
            res.text
        };
        let mut safe = json!({
            "status": res.status, "ok": (200..300).contains(&res.status),
            "url": url.as_str(), "contentType": res.content_type, "text": body
        });
        // Redact before clipping to avoid leaking a partial secret at a length boundary.
        let redacted = masks.redact(&safe.to_string());
        safe = serde_json::from_str(&redacted).map_err(|_| CoreError::Internal)?;
        let text = safe["text"].as_str().ok_or(CoreError::Internal)?;
        let n = text.encode_utf16().count();
        let clipped = prefix(text, max);
        safe["text"] = json!(clipped);
        safe["totalChars"] = json!(n);
        safe["truncated"] = json!(res.truncated || n > max);
        let count = redacted.matches("[已隐藏]").count();
        if count > 0 {
            safe["masked"] = json!(count)
        }
        Ok(safe)
    })
    .await
    .ok()
    .and_then(Result::ok);
    if !started && run.stop.is_cancelled() {
        return release_unsent(run, a, true).await;
    }
    let mut tx = store.write(&run.context, &run.fence).await?;
    tx.finish_external_fetch(svc, a, outcome.as_ref()).await?;
    tx.commit().await?;
    Ok(())
}
