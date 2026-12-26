//! Feishu workspace rules and the narrow integration surface used by D07/D09/D17.
use crate::{CoreError, Result, legacy_digest::hash};
use base64::{Engine, engine::general_purpose::STANDARD};
use core_wire::domains::{
    feishu::*,
    shared_feishu::{Scope, SendPart},
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::LazyLock};
use url::Url;
pub mod jev;
pub mod oauth;

pub fn error(message: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 400,
        message: message.into(),
        code: None,
    }
}
pub fn value(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn number(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}
pub fn clip(v: &str, n: usize) -> &str {
    let mut size = 0;
    for (index, c) in v.char_indices() {
        size += c.len_utf16();
        if size > n {
            return &v[..index];
        }
    }
    v
}
pub fn words(v: &Value, max: usize, n: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let items: Vec<&str> = match v {
        Value::String(s) => s.split([',', '，', '、', '\n', '\r']).collect(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    items
        .into_iter()
        .map(|s| clip(s.trim(), n))
        .filter(|s| !s.is_empty() && seen.insert(s.to_lowercase()))
        .take(max)
        .map(str::to_owned)
        .collect()
}
pub fn official(s: &str, avatar: bool) -> bool {
    let Ok(url) = Url::parse(s) else { return false };
    let Some(host) = url.host_str() else {
        return false;
    };
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && if avatar {
            s.len() <= 2048
                && [".feishucdn.com", ".larksuitecdn.com", ".larkofficecdn.com"]
                    .iter()
                    .any(|d| host.ends_with(d))
        } else {
            ["feishu.cn", "larksuite.com"]
                .iter()
                .any(|d| host == *d || host.ends_with(&format!(".{d}")))
        }
}
pub fn valid_token(s: &str) -> bool {
    s.len() == 22
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
pub fn sticker_bytes(raw: &str) -> Result<(Vec<u8>, String)> {
    let raw = raw.trim();
    let (declared, b64) = raw
        .strip_prefix("data:")
        .and_then(|s| s.split_once(";base64,"))
        .unwrap_or(("", raw));
    let data = STANDARD
        .decode(b64.split_whitespace().collect::<String>())
        .map_err(|_| error("图片内容为空"))?;
    if data.is_empty() {
        return Err(error("图片内容为空"));
    }
    if data.len() > 10 * 1024 * 1024 {
        return Err(error("表情包图片不能超过 10 MB"));
    }
    let mime = if data.len() >= 8 && data.starts_with(b"\x89PNG") {
        "image/png"
    } else if data.starts_with(&[255, 216, 255]) {
        "image/jpeg"
    } else if data.len() >= 6 && data.starts_with(b"GIF") {
        "image/gif"
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        match declared {
            "image/jpg" => "image/jpeg",
            "image/gif" | "image/png" | "image/webp" | "image/jpeg" => declared,
            _ => return Err(error("仅支持 PNG / JPG / WebP / GIF 格式图片")),
        }
    };
    Ok((data, mime.into()))
}
pub fn card(body: &str, actions: Option<&Approval>) -> String {
    let mut elements = vec![json!({"tag":"div","text":{"tag":"lark_md","content":body}})];
    if let Some(a) = actions {
        let button = |text: &str, kind: &str, v: Value| json!({"tag":"button","text":{"tag":"plain_text","content":text},"type":kind,"value":v});
        let decision =
            |choice: &str| json!({"kind":"approval","id":a.id,"hash":a.digest,"decision":choice});
        elements.push(json!({"tag":"hr"}));
        elements.push(json!({"tag":"action","actions":[button("同意","primary",decision("allow")),button("拒绝","default",decision("deny")),button("停止任务","default",json!({"kind":"stop","taskId":a.task}))]}))
    }
    json!({"config":{"wide_screen_mode":true},"elements":elements}).to_string()
}
pub fn chunks(input: &str, markdown: bool) -> Vec<String> {
    let body = clip(input, 17500);
    let mut rest = body.to_owned();
    if body.len() != input.len() {
        rest.push_str("\n（内容过长已截断，请在 NexBot 查看完整回复）")
    }
    let mut parts = vec![];
    let mut fence = String::new();
    let mut prefix = String::new();
    loop {
        if markdown && json!(post(&format!("{prefix}{rest}"))).to_string().len() <= 28000
            || !markdown && (parts.len() == 4 || rest.encode_utf16().count() <= 3500)
        {
            parts.push(format!("{prefix}{rest}"));
            return parts;
        }
        let mut end = clip(&rest, if markdown { 3800 } else { 3500 }).len();
        if markdown {
            if let Some(i) = rest[..end].rfind('\n')
                && rest[..i].encode_utf16().count() >= 3499
            {
                end = i + 1
            }
            for line in rest[..end].lines() {
                let line = line.trim_start();
                if !fence.is_empty()
                    && line.starts_with(&fence)
                    && line.trim_end().chars().all(|c| fence.starts_with(c))
                {
                    fence.clear()
                } else if fence.is_empty() && (line.starts_with("```") || line.starts_with("~~~")) {
                    let mark: String = line.chars().take_while(|&c| line.starts_with(c)).collect();
                    if mark.len() <= 64 {
                        fence = mark
                    }
                }
            }
        }
        let mut part = format!("{prefix}{}", &rest[..end]);
        prefix.clear();
        if !fence.is_empty() {
            part.push('\n');
            part.push_str(&fence);
            prefix = format!("{fence}\n")
        }
        parts.push(part);
        rest.drain(..end);
    }
}
pub fn post(s: &str) -> String {
    json!({"zh_cn":{"content":[[{"tag":"md","text":s}]]}}).to_string()
}
pub fn formatted(s: &str) -> bool {
    static MD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^ {0,3}(#{1,6} |[-+*>] |\d+\. |```|~~~|---$)|\*\*[^*]+\*\*|`[^`]+`|\[[^\]]+\]\([^)]+\)|~~[^~]+~~").unwrap()
    });
    MD.is_match(clip(s, 17500))
}
pub fn report_body(s: &str) -> String {
    static FILE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(!\[[^\]]*\]|\[下载(图|视)(片|频)\])\(/api/attachments/[\w-]+\)").unwrap()
    });
    let mut body = FILE.replace_all(s, "").trim().to_string();
    while body.contains("\n\n\n") {
        body = body.replace("\n\n\n", "\n\n")
    }
    let shortened = clip(&body, 3400);
    if shortened != s.trim() {
        format!("{}\n\n完整结果在 App 中查看", shortened.trim_end())
    } else {
        body
    }
}
pub fn part_key(source: &str, app: &str, chat: &str, part: i64) -> String {
    hash(&format!("{source}:{app}:{chat}:{part}"))
}
pub fn request(p: &Part) -> SendPart {
    let upload = p.msg_type == "upload_image";
    let source_key = if upload {
        format!("upload:{}", p.source_key)
    } else {
        p.source_key.clone()
    };
    let uuid = if upload {
        part_key(&source_key, &p.app_id, &p.chat_id, p.part)[..32].to_owned()
    } else {
        p.uuid.clone()
    };
    SendPart {
        source_key,
        part: p.part,
        uuid,
        operation: p.operation.clone(),
        msg_type: p.msg_type.clone(),
        target_id: if p.operation == "patch" {
            p.target_id.clone()
        } else {
            p.root_id.clone()
        },
        content: p.content.clone(),
        inline: p.inline == 1,
        scope: p.binding.clone().unwrap_or_else(|| Scope {
            app_id: p.app_id.clone(),
            chat_id: p.chat_id.clone(),
            actor_open_id: p.actor_open_id.clone().unwrap_or_default(),
            tenant_key: String::new(),
            identity_version: 0,
            binding_version: 0,
            group: p.audience == "public",
        }),
    }
}
pub fn validate_reconciliation(r: &Reconcile) -> Result<Option<&str>> {
    if r.evidence.trim().is_empty() || r.evidence.encode_utf16().count() > 2000 {
        return Err(error("请记录人工核对依据"));
    }
    match (r.action.trim(), r.message_id.as_deref().map(str::trim)) {
        ("delivered", Some(id))
            if id.len() <= 200
                && id.len() > 3
                && id.starts_with("om_")
                && crate::domains::shared_feishu::transport::identifier(id).is_ok() =>
        {
            Ok(Some(id))
        }
        ("delivered", _) => Err(error("请输入有效的飞书 message_id")),
        ("cancel", None) => Ok(None),
        ("not_delivered", None) if r.confirmed_not_delivered => Ok(None),
        _ => Err(error("必须明确核实未送达后才能重试")),
    }
}
pub enum Connector<'a> {
    Create {
        id: &'a str,
        brand: &'a str,
        bot: &'a str,
    },
    Receiver {
        id: &'a str,
        version: i64,
        bot: &'a str,
    },
    Toggle {
        id: &'a str,
        version: i64,
        enabled: bool,
    },
    Delete {
        id: &'a str,
        version: i64,
    },
    ValidateBot(&'a str),
}
/// Implementations operate within the supplied transaction and perform no network I/O.
pub trait Hooks<T, R>: Send + Sync {
    fn check_connector<'a>(
        &'a self,
        tx: &'a mut R,
        id: &'a str,
        version: i64,
    ) -> BoxFuture<'a, Result<()>>;
    fn connector<'a>(&'a self, tx: &'a mut T, change: Connector<'a>) -> BoxFuture<'a, Result<()>>;
    fn session<'a>(
        &'a self,
        tx: &'a mut T,
        app: &'a str,
        chat: &'a str,
    ) -> BoxFuture<'a, Result<String>>;
    fn pending<'a>(&'a self, tx: &'a mut T, limit: usize) -> BoxFuture<'a, Result<Vec<Approval>>>;
    fn decide<'a>(
        &'a self,
        tx: &'a mut T,
        task: &'a str,
        action: &'a Value,
    ) -> BoxFuture<'a, Result<Value>>;
    fn report_topic<'a>(
        &'a self,
        tx: &'a mut T,
        r: &'a Report,
        bot: &'a str,
        audience: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<String>>;
}
/// D08 must pass the verified task origin. A group grant is never transferable
/// to another app/chat, even if both chats have the same bot or owner.
pub fn authorize_resource(
    origin: Option<(&str, &str)>,
    as_user: bool,
    grant: Option<(&str, &str)>,
    other_group: bool,
) -> Result<()> {
    if as_user && (origin.is_some() || other_group) {
        return Err(error("群话题不能使用主人的私人飞书授权"));
    }
    if grant.is_some() && origin != grant {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}
pub fn image_digest(bytes: &[u8]) -> String {
    hash(&STANDARD.encode(bytes))
}
pub fn extract(m: &Value) -> String {
    let kind = value(&m["message_type"]);
    let payload = serde_json::from_str::<Value>(value(&m["content"])).unwrap_or_default();
    let text = match kind {
        "image" => "[图片]".to_owned(),
        "sticker" => "[表情]".into(),
        "file" => "[文件]".into(),
        "audio" => "[语音]".into(),
        "post" => {
            let post = payload
                .get("zh_cn")
                .or_else(|| payload.get("en_us"))
                .unwrap_or(&payload);
            let mut lines = vec![value(&post["title"]).to_owned()];
            for line in post["content"].as_array().into_iter().flatten() {
                let mut text = String::new();
                for node in line.as_array().into_iter().flatten() {
                    match value(&node["tag"]) {
                        "img" => text.push_str("[图片]"),
                        "at" => text.push_str(&format!("@{}", value(&node["user_name"]))),
                        _ => text.push_str(value(&node["text"])),
                    }
                }
                lines.push(text)
            }
            lines.join("\n")
        }
        _ => value(&payload["text"]).into(),
    };
    text.trim().to_owned()
}
pub fn client_id(app: &str, chat: &str, mid: &str) -> String {
    format!("feishu:{}", hash(&format!("{app}:{chat}:{mid}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tenant_and_chat_bound_permissions() {
        assert!(authorize_resource(Some(("a", "g")), false, Some(("a", "g")), false).is_ok());
        for grant in [("a", "other"), ("b", "g")] {
            assert!(authorize_resource(Some(("a", "g")), false, Some(grant), false).is_err())
        }
        assert!(authorize_resource(Some(("a", "g")), true, None, false).is_err());
        assert!(authorize_resource(None, true, None, true).is_err());
        assert!(authorize_resource(None, true, None, false).is_ok());
    }
    #[test]
    fn utf16_fragment_limit_and_legacy_jev() {
        let s = "🦀".repeat(1800);
        let parts = chunks(&s, false);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts.concat(), s);
        assert_eq!(parts[0].encode_utf16().count(), 3500);
        let max = chunks(&"abc".repeat(7000), false);
        assert_eq!(max.len(), 5);
        assert!(max[4].contains("截断"));
        assert!(jev::responds("never", false, false, 0));
        assert!(!jev::responds("always", false, false, 0));
        assert_eq!(
            jev::wake(
                &json!({"wantsSilence":0.9,"needsAnswer":0.1}),
                &jev::defaults(),
                Some("mention")
            ),
            (false, "no_reply_requested")
        );
        assert_eq!(
            jev::wake(
                &json!({"recipient":{"value":"others","probability":0.7},"named":0.9}),
                &jev::defaults(),
                None
            ),
            (false, "other_participants")
        );
    }
    #[test]
    fn link_host_and_token_checks() {
        assert!(valid_token(&oauth::scan_token().unwrap()));
        assert!(!valid_token("this/is/not/a/ticket"));
        for host in [
            "https://feishu.cn.fake.test",
            "https://user@accounts.feishu.cn",
            "https://feishu.cn:8080",
            "http://feishu.cn",
        ] {
            assert!(!official(host, false))
        }
        assert!(official("https://accounts.larksuite.com/qr", false));
        assert!(official("https://cdn.feishucdn.com/i", true));
        assert!(!official("https://feishucdn.com.example.com/i", true));
    }
}
