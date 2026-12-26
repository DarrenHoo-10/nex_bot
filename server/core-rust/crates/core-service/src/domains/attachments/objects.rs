use super::*;
use core_store::{
    ReadTx,
    events::EffectState,
    postgres::{Attempt, Decision, Outcome},
};
use tokio::time::Instant;

pub(super) async fn sweep(run: jobs::Run) -> Result<Option<Instant>> {
    let files = run.state.service::<Files>()?;
    let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
    let at = now_ms();
    if files.objects.is_some() {
        tx.recover_object_intents(at).await?;
    }
    for row in tx.sweep_attachments(at, files.objects.is_some()).await? {
        if row.message.is_none() && !files.references.retained(&mut tx, &row).await? {
            if tx.attachment_expired(&row.file.id, at).await? {
                tx.withdraw_attachment(&row.file.id).await?
            }
        } else if let Some(oss) = &files.objects {
            tx.stage_object(&row.file.id, &oss.key(&row.file.id)?, at)
                .await?
        }
    }
    tx.commit().await?;
    if let Some(oss) = &files.objects {
        reconcile(&run, &files, oss).await?
    }
    Ok(None)
}
pub(super) async fn persist(
    app: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    files: &Files,
    oss: &oss::Oss,
    id: &str,
) -> Result<()> {
    let store = app.store()?;
    let key = oss.key(id)?;
    let effect = object_effect(PUT, &key)?;
    // A Due worker may have won the claim. Only the committed object reference
    // acknowledges success; never retry sending after losing a response.
    for _ in 0..1300 {
        let mut tx = store.write(ctx, fence).await?;
        if tx.object_pending(&key).await?.is_none() {
            if !tx.object_referenced(&key).await? {
                return Err(denied());
            }
            return Ok(());
        }
        match tx.effect_state(&effect).await? {
            Some(EffectState::Ready) => {
                if let Some(attempt) = tx.claim_object(&effect).await? {
                    tx.commit().await?;
                    execute(app, ctx, fence, files, oss, attempt).await?;
                    continue;
                }
            }
            Some(EffectState::Claimed | EffectState::Sending) => {}
            _ => return Err(bad("附件上传校验失败")),
        }
        drop(tx);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(bad("附件上传校验失败"))
}
enum Applied {
    Uploaded(String, String),
    Deleted,
    Retry,
    Failed,
    Unknown,
}
async fn attempt_io(
    app: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    files: &Files,
    oss: &oss::Oss,
    a: &Attempt,
) -> Result<Applied> {
    let store = app.store()?;
    let key = &a.payload_ref;
    oss.validate(key)?;
    if a.kind == DELETE {
        let mut tx = store.write(ctx, fence).await?;
        if tx.object_referenced(key).await? || files.references.cli_object(&mut tx, key).await? {
            return Ok(Applied::Failed);
        }
        drop(tx);
        store.validate(ctx, fence).await?;
        return Ok(match oss.delete(key).await? {
            200..=299 | 404 => Applied::Deleted,
            429 => Applied::Retry,
            400..=499 => Applied::Failed,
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
    let Blob::Local(chunks) = read.attachment_blob(&id).await? else {
        return Ok(Applied::Failed);
    };
    drop(read);
    let ciphertext = if chunks.len() == 1 {
        chunks.into_iter().next().ok_or(CoreError::Internal)?
    } else {
        let mut encoded = zeroize::Zeroizing::new(String::new());
        for c in chunks {
            encoded.push_str(&files.key.open(&c)?)
        }
        files.key.seal(&encoded)?
    };
    let digest = hash(&ciphertext);
    store.validate(ctx, fence).await?;
    match oss.put(key, ciphertext.into_bytes()).await? {
        200..=299 | 409 => {}
        429 => return Ok(Applied::Retry),
        400..=499 => return Ok(Applied::Failed),
        _ => return Ok(Applied::Unknown),
    }
    if oss.digest(key).await? != digest {
        return Ok(Applied::Unknown);
    }
    Ok(Applied::Uploaded(id, digest))
}
async fn execute(
    app: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    files: &Files,
    oss: &oss::Oss,
    a: Attempt,
) -> Result<()> {
    let store = app.store()?;
    let mut tx = store.write(ctx, fence).await?;
    tx.sending_for(&a, Duration::from_secs(300)).await?;
    tx.commit().await?;
    let result = attempt_io(app, ctx, fence, files, oss, &a)
        .await
        .unwrap_or(Applied::Unknown);
    let mut tx = store.write(ctx, fence).await?;
    let key = &a.payload_ref;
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
        Applied::Retry => Outcome::RetryNotExecuted,
        Applied::Unknown => Outcome::Unknown,
    };
    tx.finish(&a, outcome).await?;
    tx.commit().await?;
    Ok(())
}
async fn reconcile(run: &jobs::Run, files: &Files, oss: &oss::Oss) -> Result<()> {
    let store = run.state.store()?;
    for (kind, key) in store.read(&run.context).await?.unknown_objects().await? {
        let effect = object_effect(&kind, &key)?;
        let Ok(remote) = oss.get(&key).await else {
            continue;
        };
        let mut verified = None;
        if kind == PUT {
            let Some(value) = remote else { continue };
            let mut read = store.read(&run.context).await?;
            if let Some(id) = read.object_pending(&key).await? {
                if oss.key(&id)? != key {
                    continue;
                }
                let Blob::Local(parts) = read.attachment_blob(&id).await? else {
                    continue;
                };
                drop(read);
                let mut encoded = zeroize::Zeroizing::new(String::new());
                for c in parts {
                    encoded.push_str(&files.key.open(&c)?)
                }
                if files.key.open(&value)? != encoded {
                    continue;
                }
                verified = Some((id, hash(value)));
            }
        } else if remote.is_some() {
            continue;
        }
        let mut tx = store.write(&run.context, &run.fence).await?;
        let Some(attempt) = tx.unknown_attempt(&effect).await? else {
            continue;
        };
        if let Some((id, digest)) = verified {
            tx.confirm_object(&id, &key, &digest).await?
        }
        if kind == DELETE {
            tx.deleted_object(&key).await?
        }
        tx.reconcile(
            &effect,
            attempt,
            "attachments",
            &hash(&key),
            Decision::ConfirmedSent("oss-observed"),
        )
        .await?;
        tx.commit().await?;
    }
    Ok(())
}
pub(super) async fn drain(run: jobs::Run) -> Result<Option<Instant>> {
    let files = run.state.service::<Files>()?;
    let Some(oss) = &files.objects else {
        return Ok(Some(Instant::now() + Duration::from_secs(60)));
    };
    let store = run.state.store()?;
    let mut tx = store.write(&run.context, &run.fence).await?;
    tx.recover_effects().await?;
    tx.queue_deletions(now_ms()).await?;
    tx.commit().await?;
    for kind in [DELETE, PUT] {
        for _ in 0..16 {
            let mut tx = store.write(&run.context, &run.fence).await?;
            let Some(a) = tx.claim_due(kind, 1).await?.pop() else {
                break;
            };
            tx.commit().await?;
            execute(&run.state, &run.context, &run.fence, &files, oss, a).await?;
        }
    }
    Ok(Some(Instant::now() + Duration::from_secs(15)))
}
