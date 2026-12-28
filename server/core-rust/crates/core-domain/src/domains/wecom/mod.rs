//! D20 channel policy shared by the edge registry and workspace receiver.
pub use crate::domains::identity::text;
use crate::{CoreError, Result, legacy_digest::hash};
mod bridge;
mod card;
mod inventory;
pub use bridge::{
    ACK_PATH, AckError, AckPayload, AckResult, BRIDGE_WIRE_LIMIT, BridgeAction, BridgeOp,
    EVENTS_PATH, EventsResponse, LEGACY_WECOM_REPLY_DOMAIN, MAX_EVENTS_WAIT_MS, MAX_EVENTS_WIDS,
    MAX_PULL_OPS, MAX_SAFE_INT, MAX_VERIFIED_ITEMS, PULL_PATH, PullResponse, QUARANTINE_PATH,
    QuarantineStopProof, chunk_ack_results, encode_legacy_reply, fit_verified_ack,
    parse_ack_ok_strict, sign_legacy_reply, verify_legacy_reply,
};
pub use card::approval;
pub use inventory::{Inventory, Registration};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;
pub const ENDPOINT: &str = "wss://openws.work.weixin.qq.com";
pub const DUPLICATE: &str = "此 BotID 已添加";
pub const UNOWNED: &str = "此机器人尚未完成切换确权，暂不能启用收发";
pub const EXPIRED: &str = "临时注册已过期，请删除后重新添加";
pub const EXPIRED_CODE: &str = "wecom_registration_expired";
pub const MISSING_CODE: &str = "wecom_registration_missing";
pub const STALE: &str = "连接器已变化，请刷新后重试";
pub const CHANGED: &str = "接收助手已变化";
pub const WINDOW: i64 = 900_000;
pub const FILE_LIMIT: usize = 5 * 1024 * 1024;
pub fn now() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}
pub fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn invalid(message: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 400,
        message: message.into(),
        code: None,
    }
}
pub fn expired() -> CoreError {
    CoreError::Legacy {
        status: 400,
        message: EXPIRED.into(),
        code: Some(EXPIRED_CODE),
    }
}
pub fn missing_registration() -> CoreError {
    CoreError::Legacy {
        status: 404,
        message: "Not found".into(),
        code: Some(MISSING_CODE),
    }
}
pub fn optional(v: &Value, len: usize) -> Result<&str> {
    if v.is_null() {
        return Ok("");
    }
    v.as_str()
        .filter(|s| s.encode_utf16().count() <= len)
        .map(str::trim)
        .ok_or_else(|| invalid("请输入有效内容（长度超出限制或类型不正确）"))
}
pub fn code() -> Result<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0; 4];
    loop {
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| CoreError::Internal)?;
        let n = u32::from_le_bytes(bytes);
        if n < u32::MAX / 900000 * 900000 {
            return Ok((100000 + n % 900000).to_string());
        }
    }
}
pub type Reply<'a, T> = std::pin::Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;
/// G derives target_wid from the authenticated peer. Claims must be acknowledged before dialing.
pub trait Registry: Send + Sync {
    /// G returns at most 64 verified (BotID, connector ID) pairs after
    /// the supplied BotID, scoped to this authenticated W or N only.
    fn verified<'a>(&'a self, wid: Uuid, after: &'a str) -> Reply<'a, Vec<(String, String)>>;

    fn update<'a>(
        &'a self,
        wid: Uuid,
        action: &'static str,
        bot: &'a str,
        connector: &'a str,
    ) -> Reply<'a, ()>;
}
pub struct File {
    pub name: String,
    pub data: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receiver {
    pub id: String,
    pub bot: String,
    pub account: String,
    pub generation: i64,
    pub version: i64,
}
impl Receiver {
    pub fn from_row(row: &Value) -> Result<Self> {
        Ok(Self {
            id: text(&row["connector_id"], 100)?.into(),
            bot: text(&row["bot_id"], 100)?.into(),
            account: text(&row["wecom_bot_id"], 128)?.into(),
            generation: row["receiver_generation"]
                .as_i64()
                .ok_or(CoreError::Invalid)?,
            version: row["version"].as_i64().ok_or(CoreError::Invalid)?,
        })
    }
}
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_secs((1u64 << attempt.min(5)).min(30))
}
pub fn chunks(body: &str) -> Vec<&str> {
    let mut start = 0;
    let mut out = Vec::new();
    for (i, c) in body.char_indices() {
        if i + c.len_utf8() - start > 4096 {
            out.push(&body[start..i]);
            start = i
        }
    }
    if start < body.len() {
        out.push(&body[start..])
    }
    out
}
#[derive(Clone)]
pub struct Incoming {
    pub id: String,
    pub chat: String,
    pub group: bool,
    pub sender: String,
    pub request: String,
    pub content: String,
    pub files: Vec<Value>,
}
impl Incoming {
    pub fn parse(frame: &Value, account: &str, name: &str) -> Result<Self> {
        let b = &frame["body"];
        let group = b["chattype"] == "group";
        if b["aibotid"] != account || (!group && b["chattype"] != "single") {
            return Err(CoreError::Forbidden);
        }
        let sender = text(&b["from"]["userid"], 256)?.to_string();
        let chat = if group {
            text(&b["chatid"], 256)?.to_string()
        } else {
            sender.clone()
        };
        let mut files = vec![];
        let mut lines = vec![];
        let parts = if b["msgtype"] == "mixed" {
            b["mixed"]["msg_item"]
                .as_array()
                .ok_or(CoreError::Invalid)?
                .as_slice()
        } else {
            std::slice::from_ref(b)
        };
        for p in parts {
            match s(&p["msgtype"]) {
                "text" => lines.push(s(&p["text"]["content"])),
                "image" => files.push(
                    json!({"image":true,"url":p["image"]["url"],"aeskey":p["image"]["aeskey"]}),
                ),
                "file" if b["msgtype"] != "mixed" => files.push(p["file"].clone()),
                _ => (),
            }
        }
        let joined = lines.join("\n");
        let mut content = joined.trim();
        if group && let Some(mentioned) = content.strip_prefix('@') {
            content = mentioned
                .strip_prefix(name)
                .filter(|tail| {
                    !name.is_empty() && (tail.is_empty() || tail.starts_with(char::is_whitespace))
                })
                .unwrap_or_else(|| {
                    mentioned
                        .split_once(char::is_whitespace)
                        .map_or("", |x| x.1)
                })
                .trim_start()
        }
        if files.is_empty() && content.is_empty() {
            return Err(CoreError::Invalid);
        }
        Ok(Self {
            id: text(&b["msgid"], 190)?.into(),
            chat,
            group,
            sender,
            content: content.into(),
            request: s(&frame["headers"]["req_id"]).into(),
            files,
        })
    }
    pub fn client_id(&self, r: &Receiver) -> String {
        format!("wecom:{}", hash(&json!([r.id, self.id]).to_string()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protocol() {
        let text = format!("{}一🙂", "a".repeat(4094));
        let parts = chunks(&text);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts.concat(), text);
        assert!(parts.iter().all(|v| v.len() <= 4096));
        let v = json!({"body":{"chattype":"group","aibotid":"w","from":{"userid":"u"},"chatid":"g","msgid":"m","msgtype":"mixed","mixed":{"msg_item":[{"msgtype":"text","text":{"content":"@小 王 hello"}},{"msgtype":"image","image":{"url":"u"}}]}}});
        let msg = Incoming::parse(&v, "w", "小 王").unwrap();
        assert_eq!(msg.content, "hello");
        assert_eq!(msg.files.len(), 1);
        assert!(Incoming::parse(&v, "other", "").is_err());
        assert!(approval(&json!({"arguments_json":"{\"token\":1}"}), false)["card"].is_null());
        assert_eq!(
            approval(
                &json!({"argument_hash":"h","arguments_json":"{}","policy":"{}"}),
                false
            )["card"]["button_list"][0]["key"],
            "allow:h"
        );
        assert_eq!(
            (0..7).map(|i| backoff(i).as_secs()).collect::<Vec<_>>(),
            [1, 2, 4, 8, 16, 30, 30]
        );
    }
}
