use super::*;
use core_store::postgres::Attempt;
use tokio::time::Instant;

pub(super) async fn sweep(run: jobs::Run) -> Result<Option<Instant>> {
    if run.stop.is_cancelled() || run.state.shutdown.is_cancelled() {
        return Ok(None);
    }
    let files = run.state.service::<Files>()?;
    let store = run.state.store()?;
    let mut more = false;
    let at = now_ms();
    let chat = store
        .read(&run.context)
        .await?
        .plan_attachment_sweep(at, files.objects.is_some(), files.references.as_ref())
        .await?;
    if !chat.is_empty() {
        let mut tx = store.write(&run.context, &run.fence).await?;
        more |= sweep_page(&mut tx, chat, files.objects.as_ref()).await?;
        tx.commit().await?;
    }
    let media = {
        let mut read = store.read(&run.context).await?;
        match &files.objects {
            Some(oss) => read.plan_media_sweep(at, Some(&|id| oss.key(id))).await?,
            None => read.plan_media_sweep(at, None).await?,
        }
    };
    if !media.is_empty() {
        let mut tx = store.write(&run.context, &run.fence).await?;
        more |= tx.sweep_media(media).await?;
        tx.commit().await?;
    }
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
pub(super) async fn sweep_page(
    tx: &mut PgWrite,
    page: AttachmentSweep,
    oss: Option<&oss::Oss>,
) -> Result<bool> {
    match oss {
        Some(oss) => {
            tx.apply_attachment_sweep(page, Some(&|id| oss.key(id)))
                .await
        }
        None => tx.apply_attachment_sweep(page, None).await,
    }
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
            tx.resume_object_probe(&effect).await?;
            tx.commit().await?;
            return Err(bad("附件上传结果待核对，请稍后重试"));
        }
        if due {
            let mut tx = store.write(ctx, fence).await?;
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
enum VerifiedMedia {
    Valid(String, String),
    Corrupt(&'static str),
}

// Decode locally before uploading, including recovery after a lost reply.
// The digest is over the exact encrypted envelope subsequently read from OSS.
async fn verified_media(
    files: &Arc<Files>,
    ciphertext: String,
    size: i64,
) -> Result<VerifiedMedia> {
    let files = files.clone();
    tokio::task::spawn_blocking(move || {
        let Some(n) = usize::try_from(size)
            .ok()
            .filter(|n| (1..=MAX_ARCHIVE).contains(n))
        else {
            return VerifiedMedia::Corrupt("invalid_size");
        };
        if ciphertext.len() != ciphertext_bound(n) {
            return VerifiedMedia::Corrupt("ciphertext_length");
        }
        let Ok(clear) = files.key.decrypt(&ciphertext) else {
            return VerifiedMedia::Corrupt("decrypt_failed");
        };
        let Ok(raw) = STANDARD
            .decode(clear.as_bytes())
            .map(zeroize::Zeroizing::new)
        else {
            return VerifiedMedia::Corrupt("invalid_base64");
        };
        if raw.len() != n {
            return VerifiedMedia::Corrupt("size_mismatch");
        }
        let digest = hash(&ciphertext);
        VerifiedMedia::Valid(ciphertext, digest)
    })
    .await
    .map_err(|_| CoreError::Internal)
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
    if oss.validate(key).is_err() {
        if a.kind == DELETE {
            eprintln!("attachment delete dropped: invalid_key");
            return Ok(Applied::InvalidKey);
        }
        let mut read = store.read(ctx).await?;
        if let Some((owner, id)) = read.upload_target(key).await?
            && oss.key(&owner.object_id(&id)).is_err()
        {
            let revision = if owner == ObjectOwner::Chat {
                read.attachment_archive_revision(&id).await?.unwrap_or(0)
            } else {
                0
            };
            eprintln!("attachment media quarantined: {owner:?} invalid_key");
            return Ok(Applied::Corrupt {
                owner,
                id,
                revision,
                reason: "invalid_key",
            });
        }
        eprintln!("attachment upload dropped: invalid_key");
        return Ok(Applied::InvalidKey);
    }
    if a.kind == DELETE {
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
    let Some((owner, id)) = read.upload_target(key).await? else {
        return Ok(Applied::Failed);
    };
    let revision = if owner == ObjectOwner::Chat {
        let Some(rev) = read.attachment_archive_revision(&id).await? else {
            return Ok(Applied::Failed);
        };
        rev
    } else {
        0
    };
    match oss.key(&owner.object_id(&id)) {
        Ok(expected) if expected == *key => {}
        Ok(_) => {
            eprintln!("attachment upload dropped: {owner:?} key_mismatch");
            return Ok(Applied::InvalidKey);
        }
        Err(_) => {
            eprintln!("attachment media quarantined: {owner:?} invalid_key");
            return Ok(Applied::Corrupt {
                owner,
                id,
                revision,
                reason: "invalid_key",
            });
        }
    }
    let (ciphertext, digest) =
        if let Some((payload, size)) = read.media_payload(owner, &id, key).await? {
            drop(read);
            match verified_media(files, payload, size).await? {
                VerifiedMedia::Valid(ciphertext, digest) => (ciphertext, digest),
                VerifiedMedia::Corrupt(reason) => {
                    eprintln!("attachment media quarantined: {owner:?} {reason}");
                    return Ok(Applied::Corrupt {
                        owner,
                        id,
                        revision,
                        reason,
                    });
                }
            }
        } else if let Some(digest) = read.sealed_hash(&id).await? {
            let frozen = read.wire_bytes(&id).await?;
            drop(read);
            let verified = tokio::task::spawn_blocking(move || {
                (hash(&frozen) == digest).then_some((frozen, digest))
            })
            .await
            .map_err(|_| CoreError::Internal)?;
            let Some(pair) = verified else {
                eprintln!("attachment media quarantined: {owner:?} sealed_hash_mismatch");
                return Ok(Applied::Corrupt {
                    owner,
                    id,
                    revision,
                    reason: "sealed_hash_mismatch",
                });
            };
            pair
        } else {
            let chunks = match read.attachment_blob(&id).await {
                Ok(Blob::Local(chunks)) => chunks,
                Ok(Blob::Remote { .. }) => return Ok(Applied::Failed),
                Err(CoreError::Legacy { status: 400, .. }) => {
                    eprintln!("attachment media quarantined: {owner:?} missing_local_bytes");
                    return Ok(Applied::Corrupt {
                        owner,
                        id,
                        revision,
                        reason: "missing_local_bytes",
                    });
                }
                Err(err) => return Err(err),
            };
            drop(read);
            let count = chunks.len();
            let files = files.clone();
            let sealed = tokio::task::spawn_blocking(move || -> Result<VerifiedMedia> {
                if chunks.is_empty() {
                    return Ok(VerifiedMedia::Corrupt("missing_local_bytes"));
                }
                let frozen = if count == 1 {
                    let chunk = chunks.into_iter().next().ok_or(CoreError::Internal)?;
                    if !files.key.verify(&chunk) {
                        return Ok(VerifiedMedia::Corrupt("decrypt_failed"));
                    }
                    chunk
                } else {
                    let mut encoded = zeroize::Zeroizing::new(String::new());
                    for c in chunks {
                        let Ok(plain) = files.key.decrypt(&c) else {
                            return Ok(VerifiedMedia::Corrupt("decrypt_failed"));
                        };
                        encoded.push_str(&plain);
                    }
                    files.key.encrypt(&encoded)?
                };
                let digest = hash(&frozen);
                Ok(VerifiedMedia::Valid(frozen, digest))
            })
            .await
            .map_err(|_| CoreError::Internal)??;
            let (frozen, digest) = match sealed {
                VerifiedMedia::Valid(frozen, digest) => (frozen, digest),
                VerifiedMedia::Corrupt(reason) => {
                    eprintln!("attachment media quarantined: {owner:?} {reason}");
                    return Ok(Applied::Corrupt {
                        owner,
                        id,
                        revision,
                        reason,
                    });
                }
            };
            if count > 1 {
                // A new IV after a lost reply would change the object. Freeze
                // the exact wire envelope before allowing any PUT.
                for i in 0..count {
                    let piece = &frozen[i * frozen.len() / count..(i + 1) * frozen.len() / count];
                    let mut tx = store.write(ctx, fence).await?;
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
    if stop.is_cancelled() || app.shutdown.is_cancelled() {
        tx.release_object_claim(&a).await?;
        tx.commit().await?;
        return Ok(());
    }
    tx.sending_for(&a, Duration::from_secs(300)).await?;
    if a.kind == DELETE {
        // Commit the sending transition, reference checks and durable
        // reservation together. No database lock spans the network call.
        let key = &a.payload_ref;
        if !tx.reserve_attachment_delete(&a).await?
            || files.references.cli_object(&mut tx, key).await?
        {
            ObjectResult(&a, Applied::Referenced)
                .finish_unsent(&mut tx)
                .await?;
            tx.commit().await?;
            return Ok(());
        }
    }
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
    let record = ObjectResult(&a, result);
    if issued {
        store.register_result(ctx, fence, &record).await
    } else {
        let mut tx = store.write(ctx, fence).await?;
        record.finish_unsent(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
async fn reconcile(run: &jobs::Run, files: &Arc<Files>, oss: &oss::Oss) -> Result<bool> {
    let store = run.state.store()?;
    let mut tx = store.write(&run.context, &run.fence).await?;
    let full = tx
        .recover_delivery_page(core_store::domains::sync_push::DeliveryQueue::Attachments)
        .await?;
    tx.commit().await?;
    // Include attempts just recovered from a previous boot. Drop the
    // read snapshot before reserving probes and the writer before OSS.
    let probes = store
        .read(&run.context)
        .await?
        .unknown_objects(now_ms())
        .await?;
    if probes.is_empty() {
        return Ok(full);
    }
    let mut tx = store.write(&run.context, &run.fence).await?;
    let batch = tx.reserve_object_probes(probes).await?;
    tx.commit().await?;
    let more = full || batch.len() == 16;
    for a in batch {
        store.validate(&run.context, &run.fence).await?;
        let (remote, verified) = tokio::select! {
            biased;
            ()=run.stop.cancelled()=>break,
            ()=run.state.shutdown.cancelled()=>break,
            result=observe(run,files,oss,&a)=>match result{
                Err(CoreError::StaleFence)=>return Err(CoreError::StaleFence),
                Err(_)=>continue,
                Ok(proof)=>proof,
            }
        };
        // Once the observation is available, drain only its database write.
        let record = ObjectProbe {
            attempt: &a,
            remote: remote.as_deref(),
            verified: verified.as_deref(),
            references: files.references.as_ref(),
        };
        match store
            .register_result(&run.context, &run.fence, &record)
            .await
        {
            Err(e @ (CoreError::StaleFence | CoreError::UnknownEffect)) => return Err(e),
            Err(_) => continue,
            Ok(()) => {}
        }
    }
    Ok(more)
}
async fn observe(
    run: &jobs::Run,
    files: &Arc<Files>,
    oss: &oss::Oss,
    a: &Attempt,
) -> Result<(Option<String>, Option<String>)> {
    let store = run.state.store()?;
    let key = &a.payload_ref;
    let remote = oss.lookup_digest(key).await?;
    let mut verified = None;
    if a.kind == PUT
        && let Some(digest) = &remote
    {
        let mut read = store.read(&run.context).await?;
        if let Some((owner, id)) = read.upload_target(key).await? {
            if oss.key(&owner.object_id(&id))? != *key {
                return Err(CoreError::Invalid);
            }
            if let Some((payload, size)) = read.media_payload(owner, &id, key).await? {
                drop(read);
                match verified_media(files, payload, size).await? {
                    VerifiedMedia::Valid(_, expected) if expected == *digest => {}
                    _ => return Err(CoreError::Conflict),
                }
            } else if let Some(expected) = read.sealed_hash(&id).await? {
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
    Ok((remote, verified))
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
