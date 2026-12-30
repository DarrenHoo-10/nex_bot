//! API, private ingestion and chat tools share the same durable staging row.
//! Transfers always use an immutable, workspace-specific OSS key. Replaying
//! after a lost PUT response verifies the existing object before publication.
use super::*;
use crate::domains::attachments::{Files, oss::Oss};
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::legacy_digest::hash;
use jobs::Run;
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_IMAGE: usize = 10 * 1024 * 1024;
// WorkspaceCipher wraps the base64 body in a second base64 envelope.
const MAX_WIRE: usize = (MAX_IMAGE.div_ceil(3) * 4 + 28).div_ceil(3) * 4;

pub(super) fn prepare(mut v: Value, batch: bool) -> Result<Vec<(usize, PreparedSticker)>> {
    if !batch {
        return Ok(vec![(0, PreparedSticker::parse(&v)?)]);
    }
    let mut prepared = Vec::new();
    let app = v["appId"].clone();
    if let Some(items) = v.get_mut("items").and_then(Value::as_array_mut) {
        for (index, item) in items.iter_mut().take(100).enumerate() {
            if !item.is_object() {
                return Err(CoreError::Invalid);
            }
            for (k, alias) in [
                ("usageHint", "usage"),
                ("data", "imageBase64"),
                ("stickerFileKey", "fileKey"),
            ] {
                if !item[k].is_string() {
                    item[k] = item[alias].take();
                }
            }
            if !item["appId"].is_string() {
                item["appId"] = app.clone();
            }
            prepared.push((index, PreparedSticker::parse(item)?));
        }
    }
    // Concurrent imports visit common unique keys in the same order. Keep
    // the first copy's metadata and restore response order using the index.
    prepared.sort_by(|a, b| a.1.digest().cmp(b.1.digest()));
    Ok(prepared)
}

fn key_for(oss: &Oss, wid: Uuid, token: Uuid) -> Result<String> {
    oss.key(&format!("fe19-{}-{}", wid.simple(), token.simple()))
}

fn validate_key(oss: &Oss, wid: Uuid, key: &str) -> Result<()> {
    let token = key
        .strip_suffix(".enc")
        .and_then(|s| s.rsplit('-').next())
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or(CoreError::Forbidden)?;
    if key_for(oss, wid, token)? != key {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}

fn decode(cipher: &WorkspaceCipher, wire: &str, digest: &str) -> Result<Vec<u8>> {
    let encoded = cipher.decrypt(wire).map_err(|_| CoreError::InputMismatch)?;
    if hash(&encoded) != digest {
        return Err(CoreError::InputMismatch);
    }
    let bytes = STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| CoreError::InputMismatch)?;
    if !(1..=MAX_IMAGE).contains(&bytes.len()) {
        return Err(CoreError::InputMismatch);
    }
    Ok(bytes)
}

pub(super) async fn read(
    state: &AppState,
    ctx: &WorkspaceContext,
    id: &str,
) -> Result<(Vec<u8>, String)> {
    let store = state.store()?;
    let (image, mime) = store.read(ctx).await?.feishu_image(id).await?;
    let bytes = match image {
        FeishuImage::Local(bytes) => bytes,
        FeishuImage::Remote { key, digest } => {
            let files = state.service::<Files>()?;
            let oss = files.objects.as_ref().ok_or(CoreError::MissingService)?;
            validate_key(oss, ctx.wid(), &key)?;
            let wire = oss
                .get_limited(&key, MAX_WIRE)
                .await?
                .ok_or(CoreError::NotFound)?;
            let bytes = tokio::task::spawn_blocking(move || decode(&files.key, &wire, &digest))
                .await
                .map_err(|_| CoreError::Internal)??;
            if !store
                .read(ctx)
                .await?
                .feishu_image_current(id, &key)
                .await?
            {
                return Err(CoreError::NotFound);
            }
            bytes
        }
    };
    Ok((bytes, mime))
}

async fn transfer(r: &Run, files: &Arc<Files>, oss: &Oss, sticker: String, at: i64) -> Result<()> {
    let store = r.state.store()?;
    let key = key_for(oss, r.context.wid(), Uuid::new_v4())?;
    let mut tx = store.write(&r.context, &r.fence).await?;
    let claimed = tx.claim_feishu_transfer(sticker, &key, at).await?;
    tx.commit().await?;
    let Some(transfer) = claimed else {
        return Ok(());
    };
    let key = &transfer.key;
    validate_key(oss, r.context.wid(), key)?;
    let Some((source, expected)) = store
        .read(&r.context)
        .await?
        .feishu_transfer_bytes(&transfer)
        .await?
    else {
        return Ok(());
    };
    let files_for_upload = files.clone();
    let (source, digest, wire) = tokio::task::spawn_blocking(move || {
        let source = Zeroizing::new(source);
        let encoded = Zeroizing::new(STANDARD.encode(source.as_slice()));
        let digest = hash(&encoded);
        if expected.is_some_and(|d| d != digest) {
            return Err(CoreError::InputMismatch);
        }
        let wire = files_for_upload.key.encrypt(&encoded)?;
        Ok((source, digest, wire))
    })
    .await
    .map_err(|_| CoreError::Internal)??;
    if r.stop.is_cancelled() || now() > at + 120000 {
        return Err(CoreError::Busy);
    }
    store.validate(&r.context, &r.fence).await?;
    // PUT forbids overwrite. A duplicate key after a crash is success only
    // if a full GET, authenticated decrypt and byte comparison all succeed.
    match oss.put(key, wire.into_bytes()).await? {
        200..=299 | 409 => (),
        _ => return Err(CoreError::Busy),
    }
    let result = match oss.get_limited(key, MAX_WIRE).await {
        Ok(Some(remote)) => {
            let files = files.clone();
            tokio::task::spawn_blocking(move || {
                let clear = Zeroizing::new(decode(&files.key, &remote, &digest)?);
                if clear.as_slice() != source.as_slice() {
                    return Err(CoreError::InputMismatch);
                }
                Ok(digest)
            })
            .await
            .map_err(|_| CoreError::Internal)?
        }
        Err(CoreError::TooLarge) => Err(CoreError::InputMismatch),
        Ok(None) => return Err(CoreError::Busy),
        Err(e) => return Err(e),
    };
    let mut tx = store.write(&r.context, &r.fence).await?;
    match result {
        Ok(digest) => {
            // If a delete won, its trigger has already queued this exact key.
            tx.publish_feishu_image(&transfer, &digest).await?;
        }
        Err(e) => {
            tx.retire_feishu_upload(&transfer).await?;
            tx.commit().await?;
            return Err(e);
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn remove(r: &Run, oss: &Oss, key: &str, at: i64) -> Result<()> {
    let store = r.state.store()?;
    let mut tx = store.write(&r.context, &r.fence).await?;
    let clear = tx.claim_feishu_deletion(key, at).await?;
    tx.commit().await?;
    if !clear {
        return Ok(());
    }
    validate_key(oss, r.context.wid(), key)?;
    store.validate(&r.context, &r.fence).await?;
    if !matches!(oss.delete(key).await?, 200..=299 | 404) {
        return Err(CoreError::Busy);
    }
    let mut tx = store.write(&r.context, &r.fence).await?;
    tx.finish_feishu_deletion(key, at).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn transfer_images(r: Run) -> Result<Option<Instant>> {
    if r.stop.is_cancelled() {
        return Ok(None);
    }
    let files = r.state.service::<Files>()?;
    let idle = Some(Instant::now() + Duration::from_secs(60));
    let Some(oss) = &files.objects else {
        return Ok(idle);
    };
    let at = now();
    let next = r
        .state
        .store()?
        .read(&r.context)
        .await?
        .next_feishu_image(at)
        .await?;
    match next {
        Some(FeishuImageWork::Upload(sticker)) => transfer(&r, &files, oss, sticker, at).await?,
        Some(FeishuImageWork::Delete(key)) => remove(&r, oss, &key, at).await?,
        None => return Ok(idle),
    }
    Ok(Some(Instant::now()))
}

#[cfg(test)]
mod tests;
