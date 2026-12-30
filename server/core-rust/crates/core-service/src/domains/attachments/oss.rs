//! Private OSS objects. Bind every key to this workspace, including keys
//! recovered from an interrupted migration and signed device downloads.
use super::*;
use md5::{Digest, Md5};
use regex::Regex;
use reqwest::{Client, Method, Response as Reply, Url};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::sync::LazyLock;
use time::{OffsetDateTime, macros::format_description};
use zeroize::Zeroizing;

pub struct Oss {
    #[cfg(test)]
    pub(super) delete_gate: Option<std::sync::Arc<tokio::sync::Barrier>>,
    origin: String,
    bucket: String,
    region: String,
    id: String,
    secret: Zeroizing<String>,
    prefix: String,
    client: Client,
}
fn transport() -> CoreError {
    bad("无法连接附件存储")
}
fn invalid() -> CoreError {
    bad("OSS 对象路径无效")
}
fn sha1(key: &str, data: &str) -> String {
    STANDARD.encode(
        hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key.as_bytes()),
            data.as_bytes(),
        )
        .as_ref(),
    )
}
fn sign(key: &[u8], data: &str) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes())
}
impl Oss {
    pub fn from_environment(workspace_core_id: &str) -> Result<Option<Self>> {
        if std::env::var("NEX_ATTACHMENT_STORAGE").as_deref() != Ok("oss") {
            return Ok(None);
        }
        let var = |key| std::env::var(key).unwrap_or_default();
        Self::new(
            workspace_core_id,
            &var("OSS_ENDPOINT"),
            var("OSS_BUCKET"),
            var("OSS_ACCESS_KEY_ID"),
            var("OSS_ACCESS_KEY_SECRET"),
        )
        .map(Some)
    }
    pub fn new(
        core: &str,
        endpoint: &str,
        bucket: String,
        id: String,
        secret: String,
    ) -> Result<Self> {
        static REGION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^oss-([a-z0-9-]+)\.aliyuncs\.com$").expect("constant pattern")
        });
        let host = endpoint
            .strip_prefix("https://")
            .unwrap_or(endpoint)
            .trim_end_matches('/');
        let host = host.strip_prefix(&format!("{bucket}.")).unwrap_or(host);
        let region = REGION.captures(host).ok_or(bad("OSS 配置无效"))?[1]
            .trim_end_matches("-internal")
            .to_owned();
        if !(3..=63).contains(&bucket.len())
            || bucket.starts_with('-')
            || bucket.ends_with('-')
            || !bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || core.is_empty()
        {
            return Err(bad("OSS 配置无效"));
        }
        if id.is_empty() || secret.is_empty() {
            return Err(bad("OSS 凭据缺失"));
        }
        Ok(Self {
            #[cfg(test)]
            delete_gate: None,
            origin: format!("https://{bucket}.{host}"),
            bucket,
            region,
            id,
            secret: Zeroizing::new(secret),
            prefix: format!("nexbot/attachments/v1/{}/", hash(core)),
            client: core_domain::outbound::client_builder()
                .timeout(Duration::from_secs(60))
                .build()
                .map_err(|_| transport())?,
        })
    }
    pub fn key(&self, id: &str) -> Result<String> {
        if id.is_empty()
            || id.len() > 100
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(invalid());
        }
        // Legacy public IDs may include non-hex letters and underscores.
        // Preserve existing keys verbatim, hashing only the previously
        // unsupported IDs into the private canonical namespace.
        if id
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f' | b'-'))
        {
            Ok(format!("{}{id}.enc", self.prefix))
        } else {
            Ok(format!(
                "{}c-{}.enc",
                self.prefix,
                hash(&format!("chat-file:{id}"))
            ))
        }
    }
    pub fn validate(&self, key: &str) -> Result<()> {
        let id = key
            .strip_prefix(&self.prefix)
            .and_then(|s| s.strip_suffix(".enc"))
            .ok_or_else(invalid)?;
        if self.key(id)? != key {
            return Err(invalid());
        }
        Ok(())
    }
    pub fn public_origin(&self) -> String {
        self.origin
            .replace("-internal.aliyuncs.com", ".aliyuncs.com")
    }
    pub fn signed_get(&self, key: &str) -> Result<String> {
        self.validate(key)?;
        let expires = now_ms() / 1000 + 300;
        let signature = sha1(
            &self.secret,
            &format!("GET\n\n\n{expires}\n/{}/{key}", self.bucket),
        );
        let mut url =
            Url::parse(&format!("{}/{key}", self.public_origin())).map_err(|_| invalid())?;
        url.query_pairs_mut()
            .append_pair("OSSAccessKeyId", &self.id)
            .append_pair("Expires", &expires.to_string())
            .append_pair("Signature", &signature);
        Ok(url.to_string())
    }
    pub fn form(&self, key: &str, bytes: usize, expires_ms: i64) -> Result<Value> {
        self.validate(key)?;
        if !(1..=MAX_OBJECT).contains(&bytes) || expires_ms <= now_ms() {
            return Err(bad("附件参数无效"));
        }
        let at = OffsetDateTime::now_utc()
            .format(format_description!(
                "[year][month][day]T[hour][minute][second]Z"
            ))
            .map_err(|_| CoreError::Internal)?;
        let date = &at[..8];
        let expires = OffsetDateTime::from_unix_timestamp_nanos(i128::from(expires_ms) * 1000000)
            .map_err(|_| CoreError::Invalid)?
            .format(format_description!(
                "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
            ))
            .map_err(|_| CoreError::Invalid)?;
        let mut fields = json!({"key":key,"x-oss-signature-version":"OSS4-HMAC-SHA256",
 "x-oss-credential":format!("{}/{date}/{}/oss/aliyun_v4_request",self.id,self.region),
 "x-oss-date":at,"x-oss-object-acl":"private","x-oss-forbid-overwrite":"true","success_action_status":"204"});
        let mut rules = vec![json!({"bucket":self.bucket})];
        for (k, v) in fields.as_object().ok_or(CoreError::Internal)? {
            rules.push(json!({(k):v}))
        }
        rules.push(json!(["content-length-range", bytes, bytes]));
        let policy = STANDARD.encode(json!({"expiration":expires,"conditions":rules}).to_string());
        let secret = Zeroizing::new(format!("aliyun_v4{}", *self.secret));
        let mut k = sign(secret.as_bytes(), date);
        for part in [self.region.as_str(), "oss", "aliyun_v4_request", &policy] {
            k = sign(k.as_ref(), part)
        }
        fields["policy"] = json!(policy);
        fields["x-oss-signature"] = json!(
            k.as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        Ok(fields)
    }
    async fn request(
        &self,
        method: Method,
        key: &str,
        body: Option<Vec<u8>>,
        extra: Option<(&'static str, &str)>,
    ) -> Result<Reply> {
        self.validate(key)?;
        if body.as_ref().is_some_and(|b| b.len() > MAX_OBJECT) {
            return Err(bad("附件对象过大"));
        }
        let date = httpdate::fmt_http_date(std::time::SystemTime::now());
        let (digest, mime, custom) = if let Some(b) = &body {
            (
                STANDARD.encode(Md5::digest(b)),
                "application/octet-stream",
                "x-oss-forbid-overwrite:true\nx-oss-object-acl:private\n",
            )
        } else {
            (String::new(), "", "")
        };
        let signature = sha1(
            &self.secret,
            &format!(
                "{method}\n{digest}\n{mime}\n{date}\n{custom}/{}/{key}",
                self.bucket
            ),
        );
        let mut req = self
            .client
            .request(method, format!("{}/{key}", self.origin))
            .header("date", date)
            .header("authorization", format!("OSS {}:{signature}", self.id));
        if let Some((name, value)) = extra {
            req = req.header(name, value)
        }
        if let Some(data) = body {
            req = req
                .header("content-type", mime)
                .header("content-md5", digest)
                .header("x-oss-forbid-overwrite", "true")
                .header("x-oss-object-acl", "private")
                .body(data)
        }
        req.send().await.map_err(|_| transport())
    }
    pub async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<u16> {
        Ok(self
            .request(Method::PUT, key, Some(bytes), None)
            .await?
            .status()
            .as_u16())
    }
    pub async fn delete(&self, key: &str) -> Result<u16> {
        #[cfg(test)]
        if let Some(gate) = &self.delete_gate {
            gate.wait().await;
            gate.wait().await;
        }
        let status = self
            .request(Method::DELETE, key, None, None)
            .await?
            .status()
            .as_u16();
        #[cfg(test)]
        if let Some(gate) = &self.delete_gate {
            gate.wait().await;
            gate.wait().await;
        }
        Ok(status)
    }
    pub async fn exists(&self, key: &str) -> Result<bool> {
        match self
            .request(Method::HEAD, key, None, None)
            .await?
            .status()
            .as_u16()
        {
            200 => Ok(true),
            404 => Ok(false),
            _ => Err(transport()),
        }
    }
    pub async fn digest(&self, key: &str) -> Result<String> {
        self.lookup_digest(key).await?.ok_or_else(transport)
    }
    pub(super) async fn lookup_digest(&self, key: &str) -> Result<Option<String>> {
        let mut reply = self.request(Method::GET, key, None, None).await?;
        if reply.status() == 404 {
            return Ok(None);
        }
        if reply.status() != 200 {
            return Err(transport());
        }
        let mut count = 0;
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        while let Some(chunk) = reply.chunk().await.map_err(|_| transport())? {
            count += chunk.len();
            if count > MAX_OBJECT {
                return Err(bad("附件过大"));
            }
            digest.update(&chunk);
        }
        Ok(Some(
            digest
                .finish()
                .as_ref()
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect(),
        ))
    }
    pub async fn get(&self, key: &str) -> Result<Option<String>> {
        self.get_with_limit(key, MAX_OBJECT, false).await
    }
    pub async fn get_limited(&self, key: &str, max: usize) -> Result<Option<String>> {
        self.get_with_limit(key, max.min(MAX_OBJECT), true).await
    }
    async fn get_with_limit(
        &self,
        key: &str,
        limit: usize,
        too_large: bool,
    ) -> Result<Option<String>> {
        let reply = self.request(Method::GET, key, None, None).await?;
        if reply.status() == 404 {
            return Ok(None);
        }
        if reply.status() != 200 {
            return Err(transport());
        }
        String::from_utf8(bounded_with(reply, limit, too_large).await?)
            .map(Some)
            .map_err(|_| bad("附件完整性校验失败"))
    }
    pub async fn prefix(&self, key: &str, n: usize, total: usize) -> Result<(Vec<u8>, String)> {
        if n == 0 || n > total || total > MAX_OBJECT {
            return Err(bad("附件参数无效"));
        }
        let range = format!("bytes=0-{}", n - 1);
        let reply = self
            .request(Method::GET, key, None, Some(("Range", &range)))
            .await?;
        let tag = etag(&reply)?;
        if reply.status() != 206
            || reply
                .headers()
                .get("content-range")
                .and_then(|s| s.to_str().ok())
                != Some(format!("bytes 0-{}/{total}", n - 1).as_str())
        {
            return Err(bad("附件对象大小或版本不符"));
        }
        let data = bounded(reply, n).await?;
        if data.len() != n {
            return Err(bad("附件对象大小或版本不符"));
        }
        Ok((data, tag))
    }
    pub async fn read_version(&self, key: &str, max: usize, tag: &str) -> Result<Vec<u8>> {
        let reply = self
            .request(Method::GET, key, None, Some(("If-Match", tag)))
            .await?;
        if reply.status() != 200 || etag(&reply)? != tag {
            return Err(bad("附件对象版本不符"));
        }
        bounded(reply, max.min(MAX_OBJECT)).await
    }
    pub async fn write_version(&self, key: &str, data: Vec<u8>) -> Result<String> {
        let reply = self.request(Method::PUT, key, Some(data), None).await?;
        if !reply.status().is_success() {
            return Err(bad("附件上传校验失败"));
        }
        etag(&reply)
    }
}
fn etag(reply: &Reply) -> Result<String> {
    static TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^\"[a-zA-Z0-9_-]{1,128}\"$").expect("constant pattern"));
    reply
        .headers()
        .get("etag")
        .and_then(|s| s.to_str().ok())
        .filter(|s| TAG.is_match(s))
        .map(str::to_owned)
        .ok_or(bad("附件对象版本不符"))
}
async fn bounded(reply: Reply, max: usize) -> Result<Vec<u8>> {
    bounded_with(reply, max, false).await
}
async fn bounded_with(mut reply: Reply, max: usize, too_large: bool) -> Result<Vec<u8>> {
    let oversize = || {
        if too_large {
            CoreError::TooLarge
        } else {
            bad("附件过大")
        }
    };
    if reply.content_length().is_some_and(|n| n > max as u64) {
        return Err(oversize());
    }
    let mut data = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(|_| transport())? {
        if data.len().saturating_add(chunk.len()) > max {
            return Err(oversize());
        }
        data.extend_from_slice(&chunk)
    }
    Ok(data)
}
/// The first 4096 bytes of a CLI object are a separate authenticated record.
pub fn cli_records(input: &[u8], key: &[u8], size: usize, seal: bool) -> Result<Vec<u8>> {
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| CoreError::Invalid)?);
    if size == 0
        || size > MAX_ARCHIVE
        || input.len()
            != size
                + if seal {
                    0
                } else if size > 4096 {
                    56
                } else {
                    28
                }
    {
        return Err(bad("附件大小不符"));
    }
    let mut output = vec![];
    let split = if size <= 4096 {
        input.len()
    } else if seal {
        4096
    } else {
        4124
    };
    for record in [&input[..split], &input[split..]]
        .into_iter()
        .filter(|r| !r.is_empty())
    {
        let mut data = record.to_vec();
        if seal {
            let mut iv = [0; 12];
            SystemRandom::new()
                .fill(&mut iv)
                .map_err(|_| CoreError::Internal)?;
            key.seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut data)
                .map_err(|_| CoreError::Internal)?;
            output.extend(iv);
            output.extend(data)
        } else {
            let (iv, data) = data.split_at_mut(12);
            output.extend_from_slice(
                key.open_in_place(
                    Nonce::try_assume_unique_for_key(iv).map_err(|_| CoreError::Invalid)?,
                    Aad::empty(),
                    data,
                )
                .map_err(|_| bad("附件完整性校验失败"))?,
            )
        }
    }
    Ok(output)
}
#[cfg(test)]
pub(crate) fn localhost(oss: &mut Oss, addr: std::net::SocketAddr) {
    assert!(addr.ip().is_loopback());
    oss.origin = format!("http://{addr}")
}

/// D25 passes its workspace-scoped ticket key. The public format is shared
/// with older CLI image URLs, which include no separate workspace field.
pub struct ImageTickets(hmac::Key);
impl ImageTickets {
    pub fn new(workspace_key: &[u8]) -> Result<Self> {
        if workspace_key.len() != 32 {
            return Err(CoreError::Invalid);
        }
        Ok(Self(hmac::Key::new(hmac::HMAC_SHA256, workspace_key)))
    }
    pub fn issue(&self, id: &str, now: i64) -> String {
        let expires = now + 3600000;
        let time = core_domain::site::account::image_ticket_expiry(expires);
        self.sign_with_expiry(id, &time)
    }
    fn sign_with_expiry(&self, id: &str, time: &str) -> String {
        let tag = hmac::sign(&self.0, format!("nexagent-image:{id}:{time}").as_bytes());
        let hex: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        format!("{time}.{hex}")
    }
    pub fn valid(&self, id: &str, ticket: &str, now: i64) -> bool {
        self.valid_with(
            id,
            ticket,
            now,
            core_domain::site::account::parse_image_ticket_expiry,
        )
    }
    fn valid_with(
        &self,
        id: &str,
        ticket: &str,
        now: i64,
        parse: impl FnOnce(&str) -> Option<i64>,
    ) -> bool {
        let Some((time, hex)) = ticket.split_once('.') else {
            return false;
        };
        if !parse(time).is_some_and(|n| n > now)
            || hex.len() != 64
            || !hex
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return false;
        }
        let mut tag = [0; 32];
        for (i, b) in tag.iter_mut().enumerate() {
            let Ok(value) = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16) else {
                return false;
            };
            *b = value;
        }
        hmac::verify(
            &self.0,
            format!("nexagent-image:{id}:{time}").as_bytes(),
            &tag,
        )
        .is_ok()
    }
}

#[cfg(test)]
mod ticket_tests {
    use super::*;

    #[test]
    fn signup_slot_image_ticket_hmac_covers_full_expiry_and_rejects_tampering() {
        let k1 = ImageTickets::new(&[17; 32]).unwrap();
        let k2 = ImageTickets::new(&[19; 32]).unwrap();
        let expires = 1_700_000_000_000_i64;
        let time = core_domain::site::account::image_ticket_expiry_for(expires, true, Some("0001"))
            .unwrap();
        assert_eq!(time, "0200011700000000000");

        let ticket = k1.sign_with_expiry("img-1", &time);
        let parse_slot_1 = |raw: &str| {
            core_domain::site::account::parse_image_ticket_expiry_for(raw, true, Some("0001"))
        };
        let parse_slot_2 = |raw: &str| {
            core_domain::site::account::parse_image_ticket_expiry_for(raw, true, Some("0002"))
        };
        let parse_nxc1 =
            |raw: &str| core_domain::site::account::parse_image_ticket_expiry_for(raw, true, None);
        let parse_plain =
            |raw: &str| core_domain::site::account::parse_image_ticket_expiry_for(raw, false, None);

        assert!(k1.valid_with("img-1", &ticket, expires - 1, parse_slot_1));
        assert!(!k1.valid_with("img-1", &ticket, expires, parse_slot_1));
        assert!(!k1.valid_with("img-2", &ticket, expires - 1, parse_slot_1));
        // Routing label is not authorization: another workspace key must fail even with matching slot.
        assert!(!k2.valid_with("img-1", &ticket, expires - 1, parse_slot_1));
        // Cross-slot and legacy parsers reject the ticket.
        assert!(!k1.valid_with("img-1", &ticket, expires - 1, parse_slot_2));
        assert!(!k1.valid_with("img-1", &ticket, expires - 1, parse_nxc1));
        assert!(!k1.valid_with("img-1", &ticket, expires - 1, parse_plain));

        // HMAC covers the full time string including `02<slot>`: rewriting prefix breaks MAC.
        let (_, mac) = ticket.split_once('.').unwrap();
        let swapped_slot = format!("020002{expires}.{mac}");
        assert!(!k1.valid_with("img-1", &swapped_slot, expires - 1, parse_slot_2));
        let stripped_prefix = format!("{expires}.{mac}");
        assert!(!k1.valid_with("img-1", &stripped_prefix, expires - 1, parse_plain));
        let nxc1_prefix = format!("0{expires}.{mac}");
        assert!(!k1.valid_with("img-1", &nxc1_prefix, expires - 1, parse_nxc1));

        // Forward-migrated (`03<13-digit-ms>`) HMAC covers the `03` prefix and isolates from nxc1/nxc2/plain.
        let fwd = core_domain::site::account::RouteMode::ForwardMigrated("a".repeat(64));
        let fwd_time =
            core_domain::site::account::image_ticket_expiry_for_mode(expires, &fwd).unwrap();
        assert_eq!(fwd_time, "031700000000000");
        let fwd_ticket = k1.sign_with_expiry("img-1", &fwd_time);
        let parse_fwd =
            |raw: &str| core_domain::site::account::parse_image_ticket_expiry_for_mode(raw, &fwd);
        assert!(k1.valid_with("img-1", &fwd_ticket, expires - 1, parse_fwd));
        assert!(!k2.valid_with("img-1", &fwd_ticket, expires - 1, parse_fwd));
        assert!(!k1.valid_with("img-1", &fwd_ticket, expires - 1, parse_nxc1));
        assert!(!k1.valid_with("img-1", &fwd_ticket, expires - 1, parse_slot_1));
        assert!(!k1.valid_with("img-1", &fwd_ticket, expires - 1, parse_plain));
        assert!(!k1.valid_with("img-1", &ticket, expires - 1, parse_fwd));
        let (_, fwd_mac) = fwd_ticket.split_once('.').unwrap();
        assert!(!k1.valid_with(
            "img-1",
            &format!("{expires}.{fwd_mac}"),
            expires - 1,
            parse_plain
        ));
        assert!(!k1.valid_with(
            "img-1",
            &format!("0{expires}.{fwd_mac}"),
            expires - 1,
            parse_nxc1
        ));
    }
}
