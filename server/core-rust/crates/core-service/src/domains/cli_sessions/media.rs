use super::*;
use crate::domains::attachments::oss::{ImageTickets, cli_records};
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::{
    domains::attachments::{MB, RAW, mime},
    legacy_digest::hash,
};
use regex::Regex;
mod history;
mod preview;
pub(super) use history::private_links;
pub(super) const OSS_MIME: &str = "application/vnd.nexbot.oss-download+json";
use std::collections::HashSet;
use zeroize::Zeroizing;

fn media_type(b: &[u8]) -> Result<&'static str> {
    media_type_for_size(b, b.len())
}
fn media_type_for_size(b: &[u8], size: usize) -> Result<&'static str> {
    let mime = mime(b);
    let limit = if mime.starts_with("video/") {
        25 * MB
    } else if matches!(mime, "image/png" | "image/jpeg" | "image/webp") {
        5 * MB
    } else {
        return Err(CoreError::Invalid);
    };
    if size > limit {
        return Err(CoreError::TooLarge);
    }
    Ok(mime)
}
fn oss_size(n: usize) -> usize {
    n + if n > 4096 { 56 } else { 28 }
}
fn open(data: &[u8], file_key: &str, size: usize) -> Result<Vec<u8>> {
    if size > 25 * MB {
        return Err(CoreError::Invalid);
    }
    let secret = Zeroizing::new(STANDARD.decode(file_key).map_err(|_| CoreError::Invalid)?);
    cli_records(data, &secret, size, false)
}
fn verify(key: &ImageTickets, id: &str, ticket: &str, now: i64) -> Result<()> {
    key.valid(id, ticket, now)
        .then_some(())
        .ok_or(CoreError::Forbidden)
}

fn download(f: &Files, cipher: &WorkspaceCipher, row: &Image) -> Result<Option<Value>> {
    let id = &row.id;
    let Some(secret) = row.ciphertext.strip_prefix("oss-gcm-v1:") else {
        return Ok(None);
    };
    let object = f.resources.object(id)?;
    if row.object.as_deref() != Some(&object) || !(1..=25 * MB as i64).contains(&row.size) {
        return Err(CoreError::Invalid);
    }
    let Some(url) = f.resources.signed_get(&object)? else {
        return Ok(None);
    };
    let etag = row.digest.as_deref().ok_or(CoreError::Invalid)?;
    let key = cipher.decrypt(secret)?;
    let tag = etag
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or(CoreError::Invalid)?;
    if !(1..=128).contains(&tag.len())
        || !tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        || STANDARD
            .decode(key.as_str())
            .map_err(|_| CoreError::Invalid)?
            .len()
            != 32
    {
        return Err(CoreError::Invalid);
    }

    Ok(Some(
        json!({"url":url,"size":row.size,"fileKey":key.as_str(),"etag":etag}),
    ))
}

async fn offloaded(
    f: &Files,
    c: &WorkspaceCipher,
    row: &Image,
    n: usize,
    call: &Call,
) -> Result<Vec<u8>> {
    let mut object = f.resources.object(&row.id)?;
    if row.object.as_deref() != Some(&object) {
        if !row.ciphertext.is_empty() {
            return Err(CoreError::Forbidden);
        }
        object = f.resources.archived_image_object(&row.id)?;
        if row.object.as_deref() != Some(&object) {
            return Err(CoreError::Forbidden);
        }
    }
    let digest = row.digest.as_deref().ok_or(CoreError::Invalid)?;
    let b = if let Some(key) = row.ciphertext.strip_prefix("oss-gcm-v1:") {
        let (data, etag) = f
            .resources
            .get(&object, oss_size(n), Some(digest), call)
            .await?;
        if etag != digest {
            return Err(CoreError::Conflict);
        }
        open(&data, &c.decrypt(key)?, n)?
    } else {
        let size = (n.div_ceil(3) * 4 + 28).div_ceil(3) * 4;
        let (data, _) = f.resources.get(&object, size, None, call).await?;
        let ciphertext = std::str::from_utf8(&data).map_err(|_| CoreError::Invalid)?;
        if ciphertext.len() != size || hash(ciphertext) != digest {
            return Err(CoreError::Conflict);
        }
        STANDARD
            .decode(c.decrypt(ciphertext)?.as_bytes())
            .map_err(|_| CoreError::Invalid)?
    };
    Ok(b)
}
impl Hub {
    pub(super) async fn device_download(
        &self,
        ctx: &WorkspaceContext,
        id: &str,
        ticket: &str,
    ) -> Result<Option<Value>> {
        let f = self.files()?;
        if ctx.wid() != self.0.job.wid() || Uuid::parse_str(id).is_err() {
            return Err(CoreError::Forbidden);
        }
        verify(&f.signing, id, ticket, now_ms())?;
        let row = self.0.store.read(ctx).await?.cli_image(id).await?;
        let grant = download(f, &self.0.cipher, &row)?;
        verify(&f.signing, id, ticket, now_ms())?;
        Ok(grant)
    }
    pub(crate) async fn upload_image(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        bytes: &[u8],
        call: &Call,
    ) -> Result<Value> {
        let file = self.encode_image(key, bytes).await?;
        let mut tx = self.write(ctx, call).await?;
        if tx.cli_list(Some(key)).await?.is_empty() {
            return Err(CoreError::NotFound);
        }
        tx.cli_save_image(&file).await?;
        tx.commit().await?;
        Ok(json!({"path":format!("/api/cli-agents/images/{}",file.id)}))
    }
    pub(crate) async fn encode_image(&self, key: &str, bytes: &[u8]) -> Result<Image> {
        let (d, _) = split(key)?;
        let mime = media_type(bytes)?;
        let id = Uuid::new_v4().to_string();
        let cipher = self.0.cipher.clone();
        let raw = bytes.to_vec();
        let ciphertext = tokio::task::spawn_blocking(move || cipher.encrypt(&STANDARD.encode(raw)))
            .await
            .map_err(|_| CoreError::Internal)??;
        Ok(Image {
            id,
            device: d.into(),
            origin: self.files()?.resources.origin(d)?,
            mime: mime.into(),
            size: bytes.len() as i64,
            ciphertext,
            object: None,
            digest: None,
        })
    }
    pub(crate) async fn image(
        &self,
        ctx: &WorkspaceContext,
        id: &str,
        ticket: Option<&str>,
        mut preview: bool,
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
            let lock = f.image_lock(id)?;
            let _guard = tokio::select! {
                g=lock.lock()=>g,
                _=call.cancel.cancelled()=>return Err(CoreError::Busy),
                _=tokio::time::sleep_until(call.deadline)=>return Err(CoreError::Timeout)
            };
            let history = self.0.store.read(ctx).await?.cli_history_image(id).await?;
            if let Some((key, item, locator, bound)) = history {
                preview = false;
                if let Some(target) = bound {
                    file_id = target
                } else {
                    if !history::valid(&locator) {
                        return Err(CoreError::Invalid);
                    }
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
                    let cipher = self.0.cipher.clone();
                    let (b, mime, ciphertext) =
                        tokio::task::spawn_blocking(move || -> Result<_> {
                            let b = STANDARD
                                .decode(string(&v, "data")?)
                                .map_err(|_| CoreError::Invalid)?;
                            let mime = media_type(&b)?;
                            let ciphertext = cipher.encrypt(&STANDARD.encode(&b))?;
                            Ok((b, mime, ciphertext))
                        })
                        .await
                        .map_err(|_| CoreError::Internal)??;
                    self.owner(ctx, call).await?;
                    let image = Image {
                        id: Uuid::new_v4().to_string(),
                        device: d.into(),
                        origin: f.resources.origin(d)?,
                        mime: mime.into(),
                        size: b.len() as i64,
                        ciphertext,
                        object: None,
                        digest: None,
                    };
                    let mut tx = self.write(ctx, call).await?;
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
            let b = offloaded(f, c, &row, n, call).await?;
            let live = self.0.store.read(ctx).await?.cli_image(&file_id).await?;
            if live.object != row.object
                || live.digest != row.digest
                || live.size != row.size
                || live.mime != row.mime
            {
                return Err(CoreError::Conflict);
            }
            b
        } else {
            STANDARD
                .decode(c.decrypt(&row.ciphertext)?.as_bytes())
                .map_err(|_| CoreError::Invalid)?
        };
        if data.len() != n || media_type(&data)? != row.mime {
            return Err(CoreError::Invalid);
        }
        if preview && ticket.is_none() && row.mime.starts_with("image/") {
            return Ok(("image/webp".into(), preview::compress(data, call).await?));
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
        let _unique = self
            .files()?
            .image_lock(&format!("upload:{id}"))?
            .try_lock_owned()
            .map_err(|_| CoreError::Busy)?;
        if !self
            .0
            .store
            .read(ctx)
            .await?
            .cli_upload_ready(&object, expires)
            .await?
        {
            return Err(CoreError::Conflict);
        }
        let image = g["kind"] == "images";
        if !image && (g["kind"] != "attach" || size > RAW) {
            return Err(CoreError::Invalid);
        }
        let secret = string(&g, "fileKey")?;
        let length = size.min(4096);
        let (bytes, etag) = resources
            .prefix(&object, oss_size(size), length + 28, call)
            .await?;
        let header = open(&bytes, secret, length)?;
        let mut payload = json!({"ref":r,"name":g["name"]});
        if !image {
            let direct = self.links()?.get(d).is_some_and(|l| l.cap.has("ossAttach"));
            if direct && let Some(url) = resources.signed_get(&object)? {
                payload["download"] = json!({"url":url,"size":size,"fileKey":secret,"etag":etag});
            } else {
                let (bytes, tag) = resources
                    .get(&object, oss_size(size), Some(&etag), call)
                    .await?;
                if tag != etag {
                    return Err(CoreError::Conflict);
                }
                payload["data"] = json!(STANDARD.encode(open(&bytes, secret, size)?));
            }
        }
        let file = if image {
            // A valid first record says nothing about the authenticated tail.
            // Pin the same ETag and verify both records before claiming the grant.
            let mime = media_type_for_size(&header, size)?;
            if size > length {
                let (body, current) = resources
                    .get(&object, oss_size(size), Some(&etag), call)
                    .await?;
                if current != etag {
                    return Err(CoreError::Conflict);
                }
                let secret = Zeroizing::new(secret.to_owned());
                tokio::task::spawn_blocking(move || {
                    let decoded = Zeroizing::new(open(&body, &secret, size)?);
                    if media_type(&decoded)? != mime {
                        return Err(CoreError::Conflict);
                    }
                    Ok(())
                })
                .await
                .map_err(|_| CoreError::Internal)??;
                call.check()?;
            }
            Some(Image {
                id: id.into(),
                device: d.into(),
                origin: resources.origin(d)?,
                mime: mime.into(),
                size: size as i64,
                ciphertext: format!("oss-gcm-v1:{}", self.0.cipher.encrypt(secret)?),
                object: Some(object.clone()),
                digest: Some(etag),
            })
        } else {
            None
        };
        let mut tx = self.write(ctx, call).await?;
        tx.cli_claim_upload(&object, expires, image).await?;
        if let Some(file) = file {
            tx.cli_save_image(&file).await?;
            tx.commit().await?;
            Ok(json!({"path":format!("/api/cli-agents/images/{id}")}))
        } else {
            tx.commit().await?;
            drop(_unique);
            self.op(ctx, &format!("upload:{id}"), d, "attach", payload, call)
                .await
        }
    }
    pub(crate) async fn deliver_media(
        &self,
        tx: &mut PgWrite,
        d: &str,
        args: &mut Value,
    ) -> Result<()> {
        // Agent messages are plain text. Never issue attachment tickets for
        // image references copied from another session.
        if args["clientMessageId"]
            .as_str()
            .is_some_and(|id| id.starts_with("agent-message:"))
        {
            return Ok(());
        }
        self.sign_cli_media(tx, d, args, &[]).await
    }
    pub(super) async fn deliver_media_with_prefix(
        &self,
        tx: &mut PgWrite,
        d: &str,
        args: &mut Value,
        prefix_len: usize,
    ) -> Result<()> {
        if prefix_len == 0 {
            return self.deliver_media(tx, d, args).await;
        }
        let Some(text) = args["text"].as_str() else {
            return Ok(());
        };
        if text.len() < prefix_len || !text.is_char_boundary(prefix_len) {
            return self.deliver_media(tx, d, args).await;
        }
        let (prefix, tail) = text.split_at(prefix_len);
        if !tail.contains("/api/cli-agents/images/") {
            return Ok(());
        }
        let prefix = prefix.to_owned();
        let tail = tail.to_owned();
        let mut tail_args = json!({"text": tail,"clientMessageId":args["clientMessageId"]});
        self.deliver_media(tx, d, &mut tail_args).await?;
        let signed_tail = tail_args["text"].as_str().unwrap_or(&tail);
        if let Some(combined) =
            core_domain::domains::cli_sessions::auto_context::wrap_prompt(&prefix, signed_tail)
        {
            args["text"] = json!(combined);
        } else {
            args["text"] = json!(signed_tail);
        }
        Ok(())
    }
    pub(crate) async fn sign_cli_media(
        &self,
        tx: &mut PgWrite,
        d: &str,
        args: &mut Value,
        copies: &[(String, Image)],
    ) -> Result<()> {
        let Some(text) = args["text"]
            .as_str()
            .filter(|s| s.contains("/api/cli-agents/images/"))
        else {
            return if copies.is_empty() {
                Ok(())
            } else {
                Err(CoreError::Invalid)
            };
        };
        let pattern=Regex::new(r"(!\[[^\]\n]*\]\()((?:https?://[^/\s()]+)?/api/cli-agents/images/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\?ticket=[0-9]+\.[0-9a-f]{64})?)\)").map_err(|_|CoreError::Internal)?;
        let ids = pattern
            .captures_iter(text)
            .filter_map(|m| m.get(3).map(|v| v.as_str()))
            .collect::<HashSet<_>>();
        if ids.len() > 5
            || copies
                .iter()
                .any(|(_, image)| image.device != d || !ids.contains(image.id.as_str()))
        {
            return Err(CoreError::Invalid);
        }
        let mut replace = HashMap::new();
        for id in ids {
            let origin = match copies.iter().find(|(_, i)| i.id == id) {
                Some((_, image)) => image.origin.clone(),
                None => tx.cli_publish_image(id, d).await?,
            };
            let f = self.files()?;
            if origin != f.resources.origin(d)? {
                return Err(CoreError::Forbidden);
            }
            replace.insert(
                id,
                format!(
                    "{}/api/cli-agents/images/{id}?ticket={}",
                    origin.trim_end_matches('/'),
                    f.signing.issue(id, now_ms())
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
struct Producer<'a> {
    call: &'a Call,
    fence: &'a core_domain::access::WriteFence,
    bridge: Option<(&'a str, Uuid)>,
}

impl Hub {
    pub(crate) async fn admit_bridge(&self, op: &str, socket: Uuid) -> Result<()> {
        let mut tx = self.write(&self.0.job, &self.call()).await?;
        tx.cli_admit_bridge(op, socket).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn retry_image_revocations(&self, op: Option<&str>) -> Result<()> {
        let files = self.files()?;
        let mut call = self.call();
        call.deadline = Instant::now() + Duration::from_millis(500);
        // Bound the whole batch including W. Poll all five peers together;
        // reserve the end of the same budget for acknowledging W tombstones.
        tokio::time::timeout_at(call.deadline, async {
            let mut tx = self.write(&self.0.job, &call).await?;
            let fence = tx.fence().clone();
            let ids = tx.cli_bridge_revocations(op).await?;
            tx.commit().await?;
            if ids.is_empty() {
                return Ok(());
            }
            self.0.store.validate(&self.0.job, &fence).await?;
            let revoked = self.0.store.revoked();
            let mut rpc = call.clone();
            rpc.deadline -= Duration::from_millis(100);
            let rpc = &rpc;
            let batch = futures_util::future::join_all(ids.iter().map(|id| async move {
                rpc.check().ok()?;
                Some(
                    tokio::time::timeout_at(
                        rpc.deadline,
                        files.resources.revoke_image(&self.0.job, hash(id), rpc),
                    )
                    .await
                    .unwrap_or(Err(CoreError::Timeout)),
                )
            }));
            let replies = tokio::select! {
                biased;
                _=revoked.cancelled()=>return Err(CoreError::StaleFence),
                res=batch=>res,
            };
            let mut completed = Vec::new();
            let mut failed = Vec::new();
            let mut result = Ok(());
            for (id, reply) in ids.into_iter().zip(replies) {
                match reply {
                    Some(Ok(())) => completed.push(id),
                    None => result = Err(CoreError::Timeout),
                    Some(Err(CoreError::StaleFence)) => return Err(CoreError::StaleFence),
                    Some(Err(CoreError::MissingService)) => result = Err(CoreError::MissingService),
                    Some(Err(e)) => {
                        failed.push(id);
                        result = Err(e)
                    }
                }
            }
            if !completed.is_empty() || !failed.is_empty() {
                let mut tx = self.0.store.write(&self.0.job, &fence).await?;
                tx.cli_finish_revocations(&completed, &failed).await?;
                tx.commit().await?;
            }
            result
        })
        .await
        .map_err(|_| CoreError::Timeout)?
    }

    pub(crate) async fn register_images(&self, args: &Value) -> Result<()> {
        self.register_routes(args, None).await
    }

    pub(crate) async fn register_producer_images(
        &self,
        args: &Value,
        call: &Call,
        fence: &core_domain::access::WriteFence,
        bridge: Option<(&str, Uuid)>,
    ) -> Result<()> {
        self.register_routes(
            args,
            Some(Producer {
                call,
                fence,
                bridge,
            }),
        )
        .await
    }

    async fn register_routes(&self, args: &Value, producer: Option<Producer<'_>>) -> Result<()> {
        let Some(text) = args["text"]
            .as_str()
            .filter(|s| s.contains("/api/cli-agents/images/") && s.contains("?ticket="))
        else {
            return Ok(());
        };
        let f = self.files()?;
        let re = Regex::new(r"/api/cli-agents/images/([0-9a-f-]{36})\?ticket=([^)\s]*)")
            .map_err(|_| CoreError::Internal)?;
        let mut routes = HashMap::new();
        let mut first_expiry = i64::MAX;
        for m in re.captures_iter(text) {
            let id = m.get(1).ok_or(CoreError::Invalid)?.as_str();
            let ticket = &m[2];
            verify(&f.signing, id, ticket, now_ms())?;
            let expires = ticket
                .split_once('.')
                .and_then(|(ts, _)| core_domain::site::account::parse_image_ticket_expiry(ts))
                .ok_or(CoreError::Forbidden)?;
            first_expiry = first_expiry.min(expires);
            routes
                .entry(id)
                .and_modify(|n: &mut i64| *n = (*n).max(expires))
                .or_insert(expires);
        }
        for (&id, &expires) in &routes {
            if expires <= now_ms() {
                return Err(CoreError::Forbidden);
            }
            let mut rpc = self.call();
            if let Some(p) = &producer {
                p.call.check()?;
                self.0.store.validate(&self.0.job, p.fence).await?;
                if let Some((op, socket)) = p.bridge {
                    self.0
                        .store
                        .read(&self.0.job)
                        .await?
                        .cli_check_registering(op, socket, p.fence.owner_boot())
                        .await?;
                }
                rpc.deadline = rpc.deadline.min(p.call.deadline);
                rpc.cancel = p.call.cancel.child_token();
            }
            rpc.check()?;
            tokio::time::timeout_at(
                rpc.deadline,
                f.resources
                    .register(&self.0.job, "cli_image", hash(id), expires, &rpc),
            )
            .await
            .map_err(|_| CoreError::Timeout)??;
        }
        if first_expiry <= now_ms() {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expires_and_binds_id() {
        let k = ImageTickets::new(&[17; 32]).unwrap();
        let t = k.issue("a", 1700000000000 - 3600000);
        assert_eq!(t.starts_with('0'), cfg!(feature = "account-canary"));
        assert!(verify(&k, "a", &t, 1699999999999).is_ok());
        assert!(verify(&k, "a", &t, 1700000000000).is_err());
        assert!(verify(&k, "b", &t, 1699999999999).is_err());
        let tampered = if let Some(stripped) = t.strip_prefix('0') {
            stripped.to_owned()
        } else {
            format!("0{t}")
        };
        assert!(verify(&k, "a", &tampered, 1699999999999).is_err());
        assert_eq!(oss_size(4096), 4124);
        assert_eq!(oss_size(4097), 4153);

        let slotted_time = core_domain::site::account::image_ticket_expiry_for(
            1_700_000_000_000,
            true,
            Some("0001"),
        )
        .unwrap();
        let slotted_ticket = format!("{slotted_time}.{}", "a".repeat(64));
        let path = "/api/cli-agents/images/12345678-1234-4123-8123-123456789abc";
        let public = format!("![shot](https://bot.nexorai.com.cn{path}?ticket={slotted_ticket})");
        assert_eq!(private_links(&public), format!("![shot]({path})"));
    }
}
#[cfg(test)]
mod objects;
