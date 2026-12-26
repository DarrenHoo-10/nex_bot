use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::{
    domains::attachments::{MB, RAW, mime},
    legacy_digest::hash,
};
use regex::Regex;
use ring::{aead, hmac};
use std::collections::HashSet;
use zeroize::Zeroizing;

fn media_type(b: &[u8]) -> Result<&'static str> {
    let mime = mime(b);
    let limit = if mime.starts_with("video/") {
        25 * MB
    } else if mime.starts_with("image/") {
        5 * MB
    } else {
        return Err(CoreError::Invalid);
    };
    if b.len() > limit {
        return Err(CoreError::TooLarge);
    }
    Ok(mime)
}
fn oss_size(n: usize) -> usize {
    n + if n > 4096 { 56 } else { 28 }
}
fn open(data: &mut [u8], file_key: &str, size: usize) -> Result<Vec<u8>> {
    if size > 25 * MB || data.len() != oss_size(size) {
        return Err(CoreError::Invalid);
    }
    let secret = Zeroizing::new(STANDARD.decode(file_key).map_err(|_| CoreError::Invalid)?);
    let key = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, &secret).map_err(|_| CoreError::Invalid)?,
    );
    let mut result = Vec::with_capacity(size);
    let mut record = |data: &mut [u8]| -> Result<()> {
        let (nonce, ciphertext) = data.split_at_mut(12);
        let nonce =
            aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| CoreError::Invalid)?;
        let b = key
            .open_in_place(nonce, aead::Aad::empty(), ciphertext)
            .map_err(|_| CoreError::Invalid)?;
        result.extend_from_slice(b);
        Ok(())
    };
    if size > 4096 {
        let (a, b) = data.split_at_mut(4124);
        record(a)?;
        record(b)?
    } else {
        record(data)?
    }
    Ok(result)
}
fn signed(key: &hmac::Key, id: &str, at: i64) -> String {
    let sig = hmac::sign(key, format!("nexagent-image:{id}:{at}").as_bytes());
    let hex: String = sig.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("{at}.{hex}")
}
fn verify(key: &hmac::Key, id: &str, ticket: &str, now: i64) -> Result<()> {
    let (at, s) = ticket.split_once('.').ok_or(CoreError::Forbidden)?;
    if at.len() != 13
        || at.parse::<i64>().map_err(|_| CoreError::Forbidden)? <= now
        || s.len() != 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(CoreError::Forbidden);
    }
    let decoded = (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| CoreError::Forbidden))
        .collect::<Result<Vec<_>>>()?;
    hmac::verify(
        key,
        format!("nexagent-image:{id}:{at}").as_bytes(),
        &decoded,
    )
    .map_err(|_| CoreError::Forbidden)
}
impl Hub {
    pub(super) async fn upload_image(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        bytes: &[u8],
        call: &Call,
    ) -> Result<Value> {
        let (d, _) = split(key)?;
        let mime = media_type(bytes)?;
        let id = Uuid::new_v4().to_string();
        let file = Image {
            id: id.clone(),
            device: d.into(),
            origin: self.files()?.resources.origin(d)?,
            mime: mime.into(),
            size: bytes.len() as i64,
            ciphertext: self.0.cipher.encrypt(&STANDARD.encode(bytes))?,
            object: None,
            digest: None,
        };
        let mut tx = self.write(ctx, call).await?;
        if tx.cli_list(Some(key)).await?.is_empty() {
            return Err(CoreError::NotFound);
        }
        tx.cli_save_image(&file).await?;
        tx.commit().await?;
        Ok(json!({"path":format!("/api/cli-agents/images/{id}")}))
    }
    pub(super) async fn image(
        &self,
        ctx: &WorkspaceContext,
        id: &str,
        ticket: Option<&str>,
        call: &Call,
    ) -> Result<(String, Vec<u8>)> {
        if ctx.wid() != self.0.job.wid() || Uuid::parse_str(id).is_err() {
            return Err(CoreError::Forbidden);
        }
        let f = self.files()?;
        let mut file_id = id.to_owned();
        if let Some(t) = ticket {
            verify(&f.signing, id, t, now_ms())?
        } else {
            self.owner(ctx, call).await?;
            if let Some((key, item, locator, bound)) =
                self.0.store.read(ctx).await?.cli_history_image(id).await?
            {
                if let Some(target) = bound {
                    file_id = target
                } else {
                    let (d, r) = split(&key)?;
                    let v = self
                        .op(
                            ctx,
                            &format!("history:{id}"),
                            d,
                            "history_image",
                            json!({"ref":r,"itemId":item,"locator":locator}),
                            call,
                        )
                        .await?;
                    let b = STANDARD
                        .decode(string(&v, "data")?)
                        .map_err(|_| CoreError::Invalid)?;
                    let mime = media_type(&b)?;
                    let mut tx = self.write(ctx, call).await?;
                    let image = Image {
                        id: Uuid::new_v4().to_string(),
                        device: d.into(),
                        origin: f.resources.origin(d)?,
                        mime: mime.into(),
                        size: b.len() as i64,
                        ciphertext: self.0.cipher.encrypt(&STANDARD.encode(&b))?,
                        object: None,
                        digest: None,
                    };
                    tx.cli_save_image(&image).await?;
                    tx.cli_bind_image(id, &image.id).await?;
                    tx.cli_publish_image(&image.id, d).await?;
                    tx.commit().await?;
                    return Ok((mime.into(), b));
                }
            }
        }
        let c = &self.0.cipher;
        let row = self.0.store.read(ctx).await?.cli_image(&file_id).await?;
        let n = usize::try_from(row.size)
            .ok()
            .filter(|n| *n <= 25 * MB)
            .ok_or(CoreError::Invalid)?;
        let data = if row.ciphertext.is_empty() || row.ciphertext.starts_with("oss-gcm-v1:") {
            let object = f.resources.object(&file_id)?;
            if row.object.as_deref() != Some(&object) {
                return Err(CoreError::Forbidden);
            }
            let digest = row.digest.ok_or(CoreError::Invalid)?;
            let b = if let Some(key) = row.ciphertext.strip_prefix("oss-gcm-v1:") {
                let (mut data, etag) = f
                    .resources
                    .get(&object, oss_size(n), Some(&digest), call)
                    .await?;
                if etag != digest {
                    return Err(CoreError::Conflict);
                }
                open(&mut data, &c.decrypt(key)?, n)?
            } else {
                let size = (n.div_ceil(3) * 4 + 28).div_ceil(3) * 4;
                let (data, _) = f.resources.get(&object, size, None, call).await?;
                let ciphertext = std::str::from_utf8(&data).map_err(|_| CoreError::Invalid)?;
                if hash(ciphertext) != digest {
                    return Err(CoreError::Conflict);
                }
                STANDARD
                    .decode(c.decrypt(ciphertext)?.as_bytes())
                    .map_err(|_| CoreError::Invalid)?
            };
            self.0.store.read(ctx).await?.cli_image(&file_id).await?;
            b
        } else {
            STANDARD
                .decode(c.decrypt(&row.ciphertext)?.as_bytes())
                .map_err(|_| CoreError::Invalid)?
        };
        if data.len() != n || media_type(&data)? != row.mime {
            return Err(CoreError::Invalid);
        }
        Ok((row.mime, data))
    }
    pub(super) async fn direct(
        &self,
        ctx: &WorkspaceContext,
        b: &Value,
        prepare: bool,
        call: &Call,
    ) -> Result<Value> {
        let key = string(b, "key")?;
        let (d, r) = split(key)?;
        let session = &ctx.session().ok_or(CoreError::Unauthorized)?.id;
        if self.sessions(ctx, Some(key)).await?.is_empty() {
            return Err(CoreError::NotFound);
        }
        let resources = &self.files()?.resources;
        if prepare {
            let kind = string(b, "kind")?;
            let name = string(b, "name")?;
            if !matches!(kind, "images" | "attach")
                || name.trim().is_empty()
                || name.encode_utf16().count() > 200
            {
                return Err(CoreError::Invalid);
            }
            let n = b["size"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or(CoreError::Invalid)? as usize;
            if n > if kind == "images" { 25 * MB } else { RAW } {
                return Err(CoreError::TooLarge);
            }
            if n <= MB {
                return Ok(json!({"mode":"core"}));
            }
            let id = Uuid::new_v4().to_string();
            let object = resources.object(&id)?;
            let expires = now_ms() + 600000;
            let Some((url, fields)) = resources.form(&object, oss_size(n), expires)? else {
                return Ok(json!({"mode":"core"}));
            };
            let file_key = STANDARD.encode(files::random()?);
            let grant = json!({"purpose":"cli-upload-v1","sessionId":session,"key":key,"kind":kind,"name":name,"size":n,"fileId":id,"expires":expires,"fileKey":file_key,"objectUrl":url});
            let mut tx = self.write(ctx, call).await?;
            if kind == "images" {
                tx.cli_media_quota(n as i64).await?
            }
            tx.cli_stage_upload(&object, expires).await?;
            tx.commit().await?;
            return Ok(
                json!({"mode":"oss","objectUrl":url,"fileKey":file_key,"fields":fields,"ticket":self.0.cipher.encrypt_json(&grant)?}),
            );
        }
        let ticket = string(b, "ticket")?;
        if ticket.len() > 8192 {
            return Err(CoreError::Invalid);
        }
        let g: Value = self
            .0
            .cipher
            .decrypt_json(ticket)
            .map_err(|_| CoreError::Invalid)?;
        let expires = g["expires"].as_i64().ok_or(CoreError::Invalid)?;
        if g["purpose"] != "cli-upload-v1"
            || g["sessionId"] != session.as_str()
            || g["key"] != key
            || expires <= now_ms()
        {
            return Err(CoreError::Invalid);
        }
        let id = string(&g, "fileId")?;
        let size = g["size"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= 25 * MB as u64)
            .ok_or(CoreError::Invalid)? as usize;
        let object = resources.object(id)?;
        let url = if let Some(url) = g["objectUrl"].as_str() {
            url.to_owned()
        } else {
            resources
                .form(&object, oss_size(size), expires)?
                .ok_or(CoreError::Invalid)?
                .0
        };
        if b["objectUrl"] != url {
            return Err(CoreError::Invalid);
        }
        let (mut bytes, etag) = resources.get(&object, oss_size(size), None, call).await?;
        let secret = string(&g, "fileKey")?;
        let data = open(&mut bytes, secret, size)?;
        let image = g["kind"] == "images";
        let mut tx = self.write(ctx, call).await?;
        tx.cli_claim_upload(&object, expires, image).await?;
        if image {
            let file = Image {
                id: id.into(),
                device: d.into(),
                origin: resources.origin(d)?,
                mime: media_type(&data)?.into(),
                size: size as i64,
                ciphertext: format!("oss-gcm-v1:{}", self.0.cipher.encrypt(secret)?),
                object: Some(object),
                digest: Some(etag),
            };
            tx.cli_save_image(&file).await?;
            tx.commit().await?;
            Ok(json!({"path":format!("/api/cli-agents/images/{id}")}))
        } else {
            if g["kind"] != "attach" || data.len() > RAW {
                return Err(CoreError::Invalid);
            }
            tx.commit().await?;
            self.op(
                ctx,
                &format!("upload:{id}"),
                d,
                "attach",
                json!({"ref":r,"name":g["name"],"data":STANDARD.encode(data)}),
                call,
            )
            .await
        }
    }
    pub(super) async fn deliver_media(
        &self,
        tx: &mut PgWrite,
        d: &str,
        args: &mut Value,
    ) -> Result<()> {
        let Some(text) = args["text"]
            .as_str()
            .filter(|s| s.contains("/api/cli-agents/images/"))
        else {
            return Ok(());
        };
        let pattern=Regex::new(r"(!\[[^\]\n]*\]\()((?:https?://[^/\s()]+)?/api/cli-agents/images/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\?ticket=[0-9]+\.[0-9a-f]{64})?)\)").map_err(|_|CoreError::Internal)?;
        let ids = pattern
            .captures_iter(text)
            .filter_map(|m| m.get(3).map(|v| v.as_str()))
            .collect::<HashSet<_>>();
        if ids.len() > 5 {
            return Err(CoreError::Invalid);
        }
        let mut replace = HashMap::new();
        for id in ids {
            let origin = tx.cli_publish_image(id, d).await?;
            let expires = now_ms() + 3600000;
            let f = self.files()?;
            if origin != f.resources.origin(d)? {
                return Err(CoreError::Forbidden);
            }
            replace.insert(
                id,
                format!(
                    "{}/api/cli-agents/images/{id}?ticket={}",
                    origin.trim_end_matches('/'),
                    signed(&f.signing, id, expires)
                ),
            );
        }
        let result = pattern
            .replace_all(text, |m: &regex::Captures<'_>| {
                format!(
                    "{}{})",
                    &m[1],
                    replace.get(&m[3]).map_or(&m[2], String::as_str)
                )
            })
            .into_owned();
        args["text"] = json!(result);
        Ok(())
    }
}
impl Hub {
    pub(super) async fn register_images(&self, args: &Value) -> Result<()> {
        let Some(text) = args["text"].as_str().filter(|s| s.contains("?ticket=")) else {
            return Ok(());
        };
        let re =
            Regex::new(r"/api/cli-agents/images/([0-9a-f-]{36})\?ticket=([0-9]{13}\.[0-9a-f]{64})")
                .map_err(|_| CoreError::Internal)?;
        for m in re.captures_iter(text) {
            let f = self.files()?;
            if verify(&f.signing, &m[1], &m[2], now_ms()).is_ok() {
                f.resources
                    .register(
                        &self.0.job,
                        "cli_image",
                        hash(&m[1]),
                        now_ms() + 3600000,
                        &self.call(),
                    )
                    .await?
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expires_and_binds_id() {
        let k = hmac::Key::new(hmac::HMAC_SHA256, &[17; 32]);
        let t = signed(&k, "a", 1700000000000);
        assert!(verify(&k, "a", &t, 1699999999999).is_ok());
        assert!(verify(&k, "a", &t, 1700000000000).is_err());
        assert!(verify(&k, "b", &t, 1699999999999).is_err());
        assert_eq!(oss_size(4096), 4124);
        assert_eq!(oss_size(4097), 4153)
    }
}
