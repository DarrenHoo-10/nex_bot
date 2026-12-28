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
pub fn valid_token_for_mode(s: &str, mode: &crate::site::account::RouteMode) -> bool {
    let Some(raw) = crate::site::account::unrouted_resource_for_mode(s, mode) else {
        return false;
    };
    raw.len() == 22
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
fn valid_token_for(s: &str, canary: bool, slot: Option<&str>) -> bool {
    let Some(raw) = crate::site::account::unrouted_resource_for(s, canary, slot) else {
        return false;
    };
    raw.len() == 22
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn valid_token(s: &str) -> bool {
    let Ok(mode) = crate::site::account::route_mode() else {
        return false;
    };
    valid_token_for_mode(s, &mode)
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
            // JS multiline ^ also matches after CR, LS and PS. The original
            // fence accepts at most three literal spaces (never tabs).
            for line in rest[..end].split(['\r', '\n', '\u{2028}', '\u{2029}']) {
                let trimmed = line.trim_start_matches(' ');
                let Some(marker @ ('~' | '`')) = trimmed.chars().next() else {
                    continue;
                };
                let n = trimmed.bytes().take_while(|b| *b == marker as u8).count();
                if line.len() - trimmed.len() > 3 || n < 3 {
                    continue;
                }
                if fence.is_empty() {
                    if n <= 64 {
                        fence = trimmed[..n].to_owned()
                    }
                } else if trimmed.starts_with(&fence)
                    && trimmed[n..]
                        .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                        .is_empty()
                {
                    fence.clear()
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
    use markdown::{ParseOptions, mdast::Node, to_mdast};
    let source = clip(s, 17500);
    let Ok(Node::Root(tree)) = to_mdast(source, &ParseOptions::gfm()) else {
        return false;
    };
    tree.children.iter().any(|block| {
        let start = block
            .position()
            .and_then(|p| source.get(p.start.offset..))
            .unwrap_or_default();
        match block {
            Node::Heading(_) => start.trim_start_matches(' ').starts_with('#'),
            Node::Code(_) => start.starts_with("```") || start.starts_with("~~~"),
            Node::Blockquote(_) | Node::List(_) | Node::Table(_) | Node::ThematicBreak(_) => true,
            Node::Paragraph(p) => p
                .children
                .iter()
                .any(|n| !matches!(n, Node::Text(_) | Node::Html(_))),
            _ => false,
        }
    })
}
#[test]
fn legacy_markdown_byte_vectors() {
    let vectors: Vec<Value> =
        serde_json::from_str(include_str!("../../../../../fixtures/D19/markdown.json")).unwrap();
    assert!(vectors.len() >= 100);
    let mut differences = vec![];
    for (index, v) in vectors.iter().enumerate() {
        let source: String = v["recipe"]
            .as_array()
            .unwrap()
            .iter()
            .map(|token| {
                if let Some(piece) = token.as_str() {
                    piece.to_owned()
                } else {
                    value(&token[0]).repeat(token[1].as_u64().unwrap() as usize)
                }
            })
            .collect();
        let parts: Vec<_> = chunks(&source, true).iter().map(|s| post(s)).collect();
        let fmt = if formatted(&source) { "post" } else { "text" };
        if v["format"] != fmt
            || v["parts"] != parts.len()
            || v["digest"] != hash(&json!(parts).to_string())
        {
            differences.push((index, fmt, v["recipe"].clone()));
        }
    }
    assert!(differences.is_empty(), "{differences:?}");
}
pub fn report_body(s: &str) -> String {
    static FILE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(!\[[^\]]*\]|\[(?:下载图片|下载视频)\])\(/api/attachments/[\w-]+\)").unwrap()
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
    let mut source_key = match &p.fallback {
        Some(kind) => format!("fallback:{kind}:{}", p.id),
        None => p.source_key.clone(),
    };
    if upload {
        source_key = format!("upload:{source_key}");
    }
    let uuid = if upload && p.uuid.len() == 32 {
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
mod interactive;
mod media;
pub use interactive::*;
pub use media::*;
pub fn page_token(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}
pub fn client_id(app: &str, chat: &str, mid: &str) -> String {
    format!("feishu:{}", hash(&format!("{app}:{chat}:{mid}")))
}

/// Built-in private Feishu tool definitions matching legacy `feishu/tools.ts`
/// (excluding retired shared-report `feishu_delivery`).
pub fn builtin_tools() -> Value {
    json!([
        {
            "name": "feishu_read",
            "description": "调用飞书开放平台只读接口（GET）。path 形如 /open-apis/docx/v1/documents/{document_id}/raw_content；params 为查询参数；as=user 表示以主人身份调用（需要主人已完成授权）。读取消息图片时传 path=/open-apis/im/v1/messages/{message_id}/resources/{image_key}、params={type:'image'}，会自动保存为附件并返回 attachmentId、url 与图片内容，可直接用于 todo.save(attachmentIds) 或 cli.send(attachmentIds)。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "params": {"type": "object", "additionalProperties": true},
                    "as": {"type": "string", "enum": ["bot", "user"]}
                },
                "required": ["path"]
            },
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "feishu_write",
            "description": "调用飞书开放平台写入接口（POST/PUT），按当前有效授权执行。path 形如 /open-apis/...；body 为请求体；as=user 表示以主人身份调用。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "body": {"type": "object", "additionalProperties": true},
                    "as": {"type": "string", "enum": ["bot", "user"]}
                },
                "required": ["path"]
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": true}
        },
        {
            "name": "feishu_send",
            "description": "在当前飞书会话发送消息（限定当前会话，免审批）。普通回复省略 format，自动识别纯文本和 Markdown。format='post' 渲染 Markdown，format='text' 原样发送；复杂分析、汇报、汇总或长结构化内容才用 format='card'。传 reply_to（某条 message_id）可引用回复该消息；不传则直接往群里单独发消息。传 mentions 可 @ 群成员（填姓名或 open_id）。调用后本轮不再自动重发最终文本。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "content": {"type": "string"},
                    "format": {"type": "string", "enum": ["text", "post", "card"]},
                    "reply_to": {"type": "string"},
                    "mentions": {"type": "array", "items": {"type": "string"}},
                    "reply_in_thread": {"type": "boolean"}
                },
                "required": ["content"]
            },
            "annotations": {"readOnlyHint": false}
        },
        {
            "name": "feishu_react",
            "description": "给当前飞书会话的某条消息添加表情反应（如 THUMBSUP、ClownFace、JIAYI、LAUGH、HEART、APPLAUSE、OK、DONE）。不传 message_id 时默认对当前触发消息点表情。调用后本轮不再自动重发最终文本。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "emoji_type": {"type": "string"},
                    "message_id": {"type": "string"}
                },
                "required": ["emoji_type"]
            },
            "annotations": {"readOnlyHint": false}
        },
        {
            "name": "feishu_sticker",
            "description": "从全局表情包库中按名称或标签挑一张发到当前飞书会话（优先原生表情包，失败自动转图片）。传 reply_to 引用某条消息回复，不传则单独发到群里。调用后本轮不再自动重发最终文本。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "sticker_id": {"type": "string"},
                    "reply_to": {"type": "string"}
                }
            },
            "annotations": {"readOnlyHint": false}
        },
        {
            "name": "feishu_silence",
            "description": "显式决定本次在飞书保持沉默、不发任何消息（例如不适合插话或无需回复时）。调用后本轮不会向飞书发送任何回复。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "reason": {"type": "string"}
                }
            },
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "feishu_sticker_manage",
            "description": "管理全局飞书表情包库（查看列表、修改名称/标签/适用场景、删除；仅限主人私聊或 NexBot 内操作）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": {"type": "string", "enum": ["list", "update", "delete"]},
                    "sticker_id": {"type": "string"},
                    "name": {"type": "string"},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "usage_hint": {"type": "string"}
                },
                "required": ["operation"]
            },
            "annotations": {"readOnlyHint": false}
        },
        {
            "name": "feishu_group_config",
            "description": "动态查看或调整飞书群聊触发规则与 Jev 门禁参数（别名、阈值、上下文条数、停用词、插科打诨开关及近期 Jev 判定记录），修改实时生效无需重启。仅限主人私聊或 NexBot 内操作。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": {"type": "string", "enum": ["get", "update_group", "update_defaults", "decisions"]},
                    "chat_id": {"type": "string"},
                    "trigger": {"type": "string", "enum": ["always", "topic", "ambient", "never", "jev"]},
                    "reply_in_thread": {"type": "boolean"},
                    "context": {"type": "string"},
                    "jev_config": {"type": "object", "additionalProperties": true},
                    "limit": {"type": "integer"}
                },
                "required": ["operation"]
            },
            "annotations": {"readOnlyHint": false}
        }
    ])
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
        let issued = oauth::scan_token().unwrap();
        assert!(valid_token(&issued));
        assert_eq!(
            issued.starts_with("nxc1_"),
            cfg!(feature = "account-canary")
        );
        let raw = "0123456789abcdefABCDEF";
        assert!(valid_token(raw));
        assert_eq!(
            valid_token(&format!("nxc1_{raw}")),
            cfg!(feature = "account-canary")
        );
        assert!(!valid_token(&format!("nxc1_nxc1_{raw}")));
        assert!(!valid_token("nxc1_short"));
        assert!(!valid_token("this/is/not/a/ticket"));
        let nxc2 = crate::site::account::routed_for(raw.into(), true, Some("0001")).unwrap();
        assert_eq!(nxc2, format!("nxc2_0001_{raw}"));
        assert!(valid_token_for(&nxc2, true, Some("0001")));
        assert!(!valid_token_for(&nxc2, true, Some("0002")));
        assert!(!valid_token_for(&nxc2, true, None));
        assert!(!valid_token_for(&nxc2, false, None));
        assert!(!valid_token_for(&format!("nxc1_{raw}"), true, Some("0001")));
        assert!(!valid_token_for(raw, true, Some("0001")));
        assert!(!valid_token_for(
            &format!("nxc2_0001_nxc2_0001_{raw}"),
            true,
            Some("0001")
        ));
        assert!(!valid_token_for("nxc2_0001_short", true, Some("0001")));
        assert!(!valid_token_for(
            &format!("nxc2_0000_{raw}"),
            true,
            Some("0000")
        ));
        let fwd = crate::site::account::RouteMode::ForwardMigrated("a".repeat(64));
        let nxf1 = crate::site::account::routed_for_mode(raw.into(), &fwd).unwrap();
        assert_eq!(nxf1, format!("nxf1_{raw}"));
        assert!(valid_token_for_mode(&nxf1, &fwd));
        assert!(!valid_token_for_mode(raw, &fwd));
        assert!(!valid_token_for_mode(&format!("nxc1_{raw}"), &fwd));
        assert!(!valid_token_for_mode(&format!("nxc2_0001_{raw}"), &fwd));
        assert!(!valid_token_for_mode(&format!("nxf1_nxf1_{raw}"), &fwd));
        assert!(!valid_token_for_mode("nxf1_short", &fwd));
        assert!(!valid_token_for_mode(
            &nxf1,
            &crate::site::account::RouteMode::Canary
        ));
        assert!(!valid_token_for_mode(
            &nxf1,
            &crate::site::account::RouteMode::Plain
        ));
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

#[test]
fn report_body_only_strips_real_download_labels() {
    for label in ["下载图频", "下载视片"] {
        let link = format!("[{label}](/api/attachments/abc)");
        assert_eq!(report_body(&link), link);
    }
    for label in ["下载图片", "下载视频"] {
        assert!(!report_body(&format!("[{label}](/api/attachments/abc)")).contains(label));
    }
}

/// Paths, query parameters and key names are part of the requested operation.
/// Do not silently rename them. Only JSON values can be redacted.
pub fn safe_feishu_body(
    path: &str,
    query: &serde_json::Map<String, Value>,
    body: &Value,
    masks: &crate::domains::vault::Masks,
) -> Result<Value> {
    use crate::domains::vault::Masks;
    fn check(text: &str, masks: &Masks) -> Result<()> {
        if masks.contains(text) {
            return Err(CoreError::Forbidden);
        }
        if text.contains('%') {
            let decoded = percent_encoding::percent_decode_str(text)
                .decode_utf8()
                .map_err(|_| CoreError::Forbidden)?;
            if masks.contains(&decoded) {
                return Err(CoreError::Forbidden);
            }
        }
        Ok(())
    }
    fn validate(v: &Value, masks: &Masks, query: bool) -> Result<()> {
        match v {
            Value::Object(map) => {
                for (k, v) in map {
                    check(k, masks)?;
                    validate(v, masks, query)?;
                }
            }
            Value::Array(items) => {
                for v in items {
                    validate(v, masks, query)?;
                }
            }
            Value::String(s) if query => check(s, masks)?,
            Value::Number(_) | Value::Bool(_) if query => check(&v.to_string(), masks)?,
            _ => (),
        }
        Ok(())
    }
    check(path, masks)?;
    for (k, v) in query {
        check(k, masks)?;
        validate(v, masks, true)?;
    }
    validate(body, masks, false)?;
    Ok(masks.mask_deep(body).0)
}

#[test]
fn outbound_masks_decoded_leaves_and_rejects_encoded_parameters() {
    use crate::domains::vault::{Masks, merge};
    let secret = "quote\"line\nslash\\end";
    let form = json!({"fields":[{"key":"sample","label":"sample","type":"multiline"}]});
    let mut masks = Masks::default();
    masks.include(&merge(&form, &json!({"sample":secret}), None).unwrap());
    let body = json!({"array":[false,{"value":format!("before {secret} after")}]});
    let path = "/open-apis/docs";
    assert_eq!(
        safe_feishu_body(path, &Default::default(), &body, &masks).unwrap(),
        json!({"array":[false,{"value":"before [已隐藏] after"}]})
    );
    let encoded = "%71uote%22line%0aslash%5cend";
    for key in [encoded, secret] {
        for q in [json!({(key):"x"}), json!({"x":key}), json!({"x":[key]})] {
            assert_eq!(
                safe_feishu_body(path, q.as_object().unwrap(), &body, &masks),
                Err(CoreError::Forbidden)
            );
        }
        assert_eq!(
            safe_feishu_body(&format!("{path}/{key}"), &Default::default(), &body, &masks),
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            safe_feishu_body(
                path,
                &Default::default(),
                &json!({"nested":[{(key):true}]}),
                &masks
            ),
            Err(CoreError::Forbidden)
        );
    }
}
