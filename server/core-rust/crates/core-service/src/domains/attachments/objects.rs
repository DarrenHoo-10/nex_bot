use super::*;
use core_store::postgres::{Attempt, Decision, Outcome};
use tokio::time::Instant;

pub(super) async fn sweep(run: jobs::Run) -> Result<Option<Instant>> {
    if run.stop.is_cancelled() || run.state.shutdown.is_cancelled() {
        return Ok(None);
    }
    let files = run.state.service::<Files>()?;
    let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
    tx.lock_workflow().await?;
    let at = now_ms();
    let mut more = files.objects.is_some() && tx.recover_object_intents(at).await?;
    let rows = tx.sweep_attachments(at, files.objects.is_some()).await?;
    more |= rows.len() == 20;
    for row in rows {
        tx.begin_attachment_item().await?;
        let result = async {
            if row.message.is_none()
                && tx.attachment_expired(&row.file.id, at).await?
                && !files.references.retained(&mut tx, &row).await?
            {
                tx.withdraw_attachment(&row.file.id).await?
            } else if let Some(oss) = &files.objects {
                tx.stage_object(&row.file.id, &oss.key(&row.file.id)?, at)
                    .await?
            }
            Ok(())
        }
        .await;
        tx.end_attachment_item(result).await?;
    }
    tx.commit().await?;
    if let Some(oss) = &files.objects {
        more |= reconcile(&run, &files, oss).await?;
    }
    Ok(Some(
        Instant::now()
            + if more {
                Duration::ZERO
            } else {
                Duration::from_secs(60)
            },
    ))
}
pub(super) async fn persist(
    app: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    files: &Arc<Files>,
    oss: &oss::Oss,
    id: &str,
) -> Result<()> {
    let store = app.store()?;
    let key = oss.key(id)?;
    // A Due worker may have won the claim. Only take the authority lock
    // when we have a due PUT. A pending backoff is not an HTTP retry loop.
    for _ in 0..1300 {
        if app.shutdown.is_cancelled() {
            return Err(CoreError::Busy);
        }
        let mut read = store.read(ctx).await?;
        if read.object_pending(&key).await?.is_none() {
            return if read.object_referenced(&key).await? {
                Ok(())
            } else {
                Err(denied())
            };
        }
        let Some((effect, due, unknown)) = read.active_upload(&key).await? else {
            return Err(bad("附件上传校验失败"));
        };
        drop(read);
        if unknown {
            // Only restart read-only receipt discovery on explicit demand.
            let mut tx = store.write(ctx, fence).await?;
            tx.lock_workflow().await?;
            tx.resume_object_probe(&effect).await?;
            tx.commit().await?;
            return Err(bad("附件上传结果待核对，请稍后重试"));
        }
        if due {
            let mut tx = store.write(ctx, fence).await?;
            tx.lock_workflow().await?;
            if let Some(attempt) = tx.claim_object(&effect).await? {
                tx.commit().await?;
                execute(app, ctx, fence, files, oss, attempt, &app.shutdown).await?;
                continue;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(bad("附件上传校验失败"))
}
enum Applied {
    Uploaded(String, String),
    Deleted,
    Referenced,
    Retry,
    Failed,
    Unknown,
}
async fn attempt_io(
    app: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    files: &Arc<Files>,
    oss: &oss::Oss,
    a: &Attempt,
    issued: &mut bool,
) -> Result<Applied> {
    let store = app.store()?;
    let key = &a.payload_ref;
    oss.validate(key)?;
    if a.kind == DELETE {
        let mut tx = store.write(ctx, fence).await?;
        tx.lock_workflow().await?;
        if !tx.reserve_attachment_delete(a).await?
            || files.references.cli_object(&mut tx, key).await?
        {
            return Ok(Applied::Referenced);
        }
        // The shared reservation fences references across the network gap.
        tx.commit().await?;
        store.validate(ctx, fence).await?;
        *issued = true;
        return Ok(match oss.delete(key).await? {
            200..=299 | 404 => Applied::Deleted,
            400..=499 => Applied::Retry,
            _ => Applied::Unknown,
        });
    }
    // Limit peak memory while joining large encrypted archive parts.
    static LARGE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let _permit = LARGE.acquire().await.map_err(|_| CoreError::Busy)?;
    let mut read = store.read(ctx).await?;
    let Some(id) = read.object_pending(key).await? else {
        return Ok(Applied::Failed);
    };
    if oss.key(&id)? != *key {
        return Ok(Applied::Failed);
    }
    let (ciphertext, digest) = if let Some(digest) = read.sealed_hash(&id).await? {
        let frozen = read.wire_bytes(&id).await?;
        drop(read);
        tokio::task::spawn_blocking(move || {
            if hash(&frozen) != digest {
                return Err(bad("附件完整性校验失败"));
            }
            Ok((frozen, digest))
        })
        .await
        .map_err(|_| CoreError::Internal)??
    } else {
        let Blob::Local(chunks) = read.attachment_blob(&id).await? else {
            return Ok(Applied::Failed);
        };
        drop(read);
        let count = chunks.len();
        let files = files.clone();
        let (frozen, digest) = tokio::task::spawn_blocking(move || -> Result<_> {
            let frozen = if count == 1 {
                chunks.into_iter().next().ok_or(CoreError::Internal)?
            } else {
                let mut encoded = zeroize::Zeroizing::new(String::new());
                for c in chunks {
                    encoded.push_str(&files.key.decrypt(&c)?)
                }
                files.key.encrypt(&encoded)?
            };
            let digest = hash(&frozen);
            Ok((frozen, digest))
        })
        .await
        .map_err(|_| CoreError::Internal)??;
        if count > 1 {
            // A new IV after a lost reply would change the object. Freeze
            // the exact wire envelope before allowing any PUT.
            for i in 0..count {
                let piece = &frozen[i * frozen.len() / count..(i + 1) * frozen.len() / count];
                let mut tx = store.write(ctx, fence).await?;
                tx.lock_workflow().await?;
                tx.freeze_piece(
                    a,
                    &id,
                    i as i32,
                    piece,
                    (i + 1 == count).then_some(digest.as_str()),
                )
                .await?;
                tx.commit().await?;
            }
        }
        (frozen, digest)
    };
    store.validate(ctx, fence).await?;
    *issued = true;
    match oss.put(key, ciphertext.into_bytes()).await? {
        200..=299 | 409 => {}
        400..=499 => return Ok(Applied::Retry),
        _ => return Ok(Applied::Unknown),
    }
    if oss.digest(key).await? != digest {
        return Ok(Applied::Unknown);
    }
    Ok(Applied::Uploaded(id, digest))
}
pub(super) async fn execute(
    app: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    files: &Arc<Files>,
    oss: &oss::Oss,
    a: Attempt,
    stop: &tokio_util::sync::CancellationToken,
) -> Result<()> {
    let store = app.store()?;
    let mut tx = store.write(ctx, fence).await?;
    tx.lock_workflow().await?;
    if stop.is_cancelled() || app.shutdown.is_cancelled() {
        tx.release_object_claim(&a).await?;
        tx.commit().await?;
        return Ok(());
    }
    tx.sending_for(&a, Duration::from_secs(300)).await?;
    tx.commit().await?;
    let mut issued = false;
    let result = tokio::select! {
        biased;
        ()=stop.cancelled()=>None,
        ()=app.shutdown.cancelled()=>None,
        r=attempt_io(app,ctx,fence,files,oss,&a,&mut issued)=>r.ok(),
    };
    let result = result.unwrap_or(if issued {
        Applied::Unknown
    } else {
        Applied::Retry
    });
    let mut tx = store.write(ctx, fence).await?;
    tx.lock_workflow().await?;
    let key = &a.payload_ref;
    if a.kind == DELETE && !matches!(&result, Applied::Unknown) {
        tx.release_attachment_delete(&a).await?;
    }
    let outcome = match result {
        Applied::Uploaded(id, digest) => {
            tx.confirm_object(&id, key, &digest).await?;
            Outcome::Sent("verified")
        }
        Applied::Deleted => {
            tx.deleted_object(key).await?;
            Outcome::Sent("deleted")
        }
        Applied::Failed => Outcome::Failed,
        Applied::Referenced => {
            tx.deleted_object(key).await?;
            Outcome::Failed
        }
        Applied::Retry => {
            tx.retry_object(&a).await?;
            tx.commit().await?;
            return Ok(());
        }
        Applied::Unknown => Outcome::Unknown,
    };
    tx.finish(&a, outcome).await?;
    tx.commit().await?;
    Ok(())
}
async fn reconcile(run: &jobs::Run, files: &Arc<Files>, oss: &oss::Oss) -> Result<bool> {
    let store = run.state.store()?;
    let mut tx = store.write(&run.context, &run.fence).await?;
    tx.lock_workflow().await?;
    let full = tx
        .recover_delivery_page(core_store::domains::sync_push::DeliveryQueue::Attachments)
        .await?;
    let batch = tx.unknown_objects(now_ms()).await?;
    tx.commit().await?;
    let more = full || batch.len() == 16;
    for a in batch {
        store.validate(&run.context, &run.fence).await?;
        tokio::select! {
            biased;
            ()=run.stop.cancelled()=>break,
            ()=run.state.shutdown.cancelled()=>break,
            result=observe(run,files,oss,&a)=>{
                match result{
                    Err(CoreError::StaleFence)=>return Err(CoreError::StaleFence),
                    Err(_)=>continue, // No evidence. Probe again after the reservation.
                    Ok(())=>{}
                }
            }
        }
    }
    Ok(more)
}
async fn observe(run: &jobs::Run, files: &Arc<Files>, oss: &oss::Oss, a: &Attempt) -> Result<()> {
    let store = run.state.store()?;
    let key = &a.payload_ref;
    let remote = oss.lookup_digest(key).await?;
    let mut verified = None;
    if a.kind == PUT
        && let Some(digest) = &remote
    {
        let mut read = store.read(&run.context).await?;
        if let Some(id) = read.object_pending(key).await? {
            if oss.key(&id)? != *key {
                return Err(CoreError::Invalid);
            }
            if let Some(expected) = read.sealed_hash(&id).await? {
                if expected != *digest {
                    return Err(CoreError::Conflict);
                }
            } else {
                let Blob::Local(parts) = read.attachment_blob(&id).await? else {
                    return Err(CoreError::Conflict);
                };
                drop(read);
                let value = if parts.len() == 1 {
                    None
                } else {
                    // Older attempts predate sealed_hash. Fetch without a transaction.
                    Some(oss.get(key).await?.ok_or(CoreError::Conflict)?)
                };
                let expected = digest.clone();
                let files = files.clone();
                tokio::task::spawn_blocking(move || -> Result<()> {
                    if let Some(value) = value {
                        if hash(&value) != expected {
                            return Err(CoreError::Conflict);
                        }
                        let mut encoded = zeroize::Zeroizing::new(String::new());
                        for c in parts {
                            encoded.push_str(&files.key.decrypt(&c)?)
                        }
                        if files.key.decrypt(&value)? != encoded {
                            return Err(CoreError::Conflict);
                        }
                    } else if hash(&parts[0]) != expected {
                        return Err(CoreError::Conflict);
                    }
                    Ok(())
                })
                .await
                .map_err(|_| CoreError::Internal)??;
            }
            verified = Some(id)
        }
    }
    let mut tx = store.write(&run.context, &run.fence).await?;
    tx.lock_workflow().await?;
    if tx.unknown_attempt(&a.key).await? != Some(a.attempt_id) {
        return Ok(());
    }
    if a.kind == DELETE {
        tx.release_attachment_delete(a).await?;
    }
    let decision = match (a.kind.as_str(), remote.as_deref()) {
        (PUT, Some(digest)) => {
            let pending = tx.object_pending(key).await?;
            if let Some(id) = pending {
                if verified.as_ref() != Some(&id) {
                    return Err(CoreError::Conflict);
                }
                tx.confirm_object(&id, key, digest).await?;
            }
            Decision::ConfirmedSent("oss-verified")
        }
        (PUT, None) => Decision::ConfirmedNotExecuted {
            retry: tx.object_pending(key).await?.is_some(),
        },
        (DELETE, None) => {
            tx.deleted_object(key).await?;
            Decision::ConfirmedSent("oss-absent")
        }
        (DELETE, Some(_)) => {
            let used = tx.object_referenced(key).await?
                || tx.avatar_references_attachment(key).await?
                || files.references.cli_object(&mut tx, key).await?;
            if used {
                tx.deleted_object(key).await?
            }
            Decision::ConfirmedNotExecuted { retry: !used }
        }
        _ => return Err(CoreError::Invalid),
    };
    let evidence = format!("{}:{}", hash(key), remote.as_deref().unwrap_or("404"));
    tx.reconcile(&a.key, a.attempt_id, "attachments", &evidence, decision)
        .await?;
    tx.finish_probe(a).await?;
    tx.commit().await?;
    Ok(())
}
pub(super) async fn drain(run: jobs::Run) -> Result<Option<Instant>> {
    if run.stop.is_cancelled() || run.state.shutdown.is_cancelled() {
        return Ok(None);
    }
    let files = run.state.service::<Files>()?;
    let Some(oss) = &files.objects else {
        return Ok(Some(Instant::now() + Duration::from_secs(60)));
    };
    let store = run.state.store()?;
    let mut tx = store.write(&run.context, &run.fence).await?;
    tx.lock_workflow().await?;
    let full = tx
        .recover_delivery_page(core_store::domains::sync_push::DeliveryQueue::Attachments)
        .await?;
    let mut more = tx.queue_deletions(now_ms()).await? || full;
    tx.commit().await?;
    for kind in [DELETE, PUT] {
        for n in 1..=16 {
            if run.stop.is_cancelled() || run.state.shutdown.is_cancelled() {
                return Ok(None);
            }
            let mut tx = store.write(&run.context, &run.fence).await?;
            tx.lock_workflow().await?;
            let Some(a) = tx.claim_due(kind, 1).await?.pop() else {
                break;
            };
            more |= n == 16;
            tx.commit().await?;
            execute(
                &run.state,
                &run.context,
                &run.fence,
                &files,
                oss,
                a,
                &run.stop,
            )
            .await?;
        }
    }
    Ok(Some(
        Instant::now()
            + if more {
                Duration::ZERO
            } else {
                Duration::from_secs(15)
            },
    ))
}
