//! D07. All hooks run against the caller's scoped transaction. They must not
//! perform network I/O. External effects need a durable intention in that tx.
use crate::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
    legacy_digest::{canonical, hash},
};
use core_wire::domains::conversations::{Selection, Topic};
use serde_json::{Value, json};
use std::pin::Pin;
use time::OffsetDateTime;

pub const MAX_SEQ: i64 = 9_007_199_254_740_991;
pub const READ_ONLY: &[&str] = &[
    "tool.search",
    "memory.search",
    "memory.read",
    "connector.list",
    "connector.tools",
    "device.inventory",
    "device.info",
    "device.list",
    "device.read",
    "skill.list",
    "skill.read",
];

pub fn error(status: u16, message: &'static str) -> CoreError {
    CoreError::Legacy {
        status,
        message: message.into(),
        code: None,
    }
}
pub fn invalid(message: &'static str) -> CoreError {
    error(400, message)
}
pub fn text(value: &str, max: usize) -> Result<&str> {
    if value.trim().is_empty() || value.encode_utf16().count() > max || value.contains('\0') {
        return Err(invalid("请输入有效内容（长度超出限制或为空）"));
    }
    Ok(value.trim())
}
pub fn user(ctx: &WorkspaceContext) -> Result<&str> {
    match ctx.principal() {
        Principal::User(id) if ctx.session().is_some() => Ok(id),
        _ => Err(CoreError::Forbidden),
    }
}
pub fn now() -> i64 {
    (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}
pub fn prefix(value: &str, units: usize) -> String {
    let mut taken = 0;
    value
        .chars()
        .take_while(|c| {
            taken += c.len_utf16();
            taken <= units
        })
        .collect()
}
pub fn snippet(value: &str, needle: &str) -> String {
    let folded = value.to_lowercase();
    let start = folded.find(&needle.to_lowercase()).map_or(0, |at| {
        folded[..at].encode_utf16().count().saturating_sub(45)
    });
    let data: Vec<_> = value.encode_utf16().collect();
    let end = (start + 180).min(data.len());
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        String::from_utf16_lossy(&data[start.min(end)..end]),
        if end < data.len() { "…" } else { "" }
    )
}
pub fn topic_hash(content: &str, options: &Topic) -> Result<String> {
    if options.new_conversation
        && options
            .conversation_id
            .as_ref()
            .is_some_and(|id| !id.is_empty())
    {
        return Err(invalid("新话题与已有话题不能同时指定"));
    }
    if !matches!(
        options.audience.as_deref(),
        None | Some("private" | "public")
    ) {
        return Err(invalid("受众无效"));
    }
    if canonical(&json!(options.source_context))
        .encode_utf16()
        .count()
        > 8000
    {
        return Err(invalid("来源过长"));
    }
    Ok(hash(&canonical(
        &json!({"content":content,"options":options}),
    )))
}

pub fn selected(s: &mut Selection) -> Result<()> {
    if s.message_ids.is_empty() || s.message_ids.len() > 500 {
        return Err(invalid("请选择 1 至 500 条消息"));
    }
    for id in &mut s.message_ids {
        *id = text(id, 100)?.to_owned()
    }
    s.message_ids
        .sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    s.message_ids.dedup();
    Ok(())
}

pub fn forward_hash(s: &Selection) -> String {
    let scope = if let Some(group) = &s.group_id {
        json!({"groupId":group})
    } else {
        json!({"botId":s.bot_id})
    };
    hash(&canonical(&json!([
        scope,
        s.message_ids,
        s.target_bot_id,
        s.target_group_id,
        s.target_conversation_id,
        s.mode
    ])))
}

pub fn format_entry(author: &str, ms: i64, body: &str, export: bool) -> Result<String> {
    let date = OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .map_err(|_| CoreError::Invalid)?;
    let (y, m, d) = date.to_calendar_date();
    let (h, minute, s, milli) = date.to_hms_milli();
    let content = if export {
        let re = regex::Regex::new(r"(!?)\[([^\]\n]*)\]\(/api/attachments/[a-zA-Z0-9_-]+\)")
            .map_err(|_| CoreError::Internal)?;
        re.replace_all(body, |caps: &regex::Captures<'_>| {
            format!(
                "{}：{}",
                if caps[1].is_empty() {
                    "附件"
                } else {
                    "图片"
                },
                if caps[2].is_empty() {
                    "未命名"
                } else {
                    &caps[2]
                }
            )
        })
    } else {
        body.into()
    };
    Ok(format!(
        "{author} · {y:04}-{:02}-{d:02}T{h:02}:{minute:02}:{s:02}.{milli:03}Z\n{content}",
        m as u8
    ))
}

pub type Pending<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

pub struct BotModel {
    pub connection: String,
    pub model: String,
    pub context_window: i64,
}

pub enum Change<'a> {
    AskAnswered {
        id: &'a str,
        action: &'a str,
        message: &'a str,
    },
    InvalidateApprovals(&'a str),
    StopTasks(&'a [String]),
    StopBot(&'a str),
    StopTopic(&'a str),
    /// One call with the complete origin task set, then message-only pages
    /// per bot. Exactly one of the two slices is nonempty.
    RevokeMessages {
        bot: &'a str,
        ids: &'a [String],
        tasks: &'a [String],
    },
    BindFiles {
        bot: &'a str,
        client: &'a str,
        ids: &'a [String],
    },
}

/// D06/D15 select an immutable model, D14 binds validated file references,
/// D03 supplies the public sync identity, D09/12/14/27 revoke derived access.
pub trait Hooks<R, W>: Send + Sync {
    fn selection<'a>(&'a self, tx: &'a mut W, bot: &'a str) -> Pending<'a, Value>;
    fn model<'a>(&'a self, tx: &'a mut R, bot: &'a str) -> Pending<'a, Option<BotModel>>;
    fn sync<'a>(&'a self, tx: &'a mut R) -> Pending<'a, Value>;
    fn references<'a>(
        &'a self,
        tx: &'a mut W,
        bot: &'a str,
        ids: &'a [String],
    ) -> Pending<'a, String>;
    fn change<'a>(&'a self, tx: &'a mut W, change: Change<'a>) -> Pending<'a, ()>;
    fn destinations<'a>(&'a self, tx: &'a mut R) -> Pending<'a, Vec<Value>>;
    fn episode<'a>(
        &'a self,
        tx: &'a mut R,
        bot: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Value>>;
    fn mark_topic<'a>(&'a self, tx: &'a mut W, conversation: &'a str) -> Pending<'a, bool>;
    fn remove_topic<'a>(
        &'a self,
        tx: &'a mut W,
        bot: &'a str,
        conversation: &'a str,
    ) -> Pending<'a, Value>;
    fn remove_image<'a>(
        &'a self,
        tx: &'a mut W,
        bot: &'a str,
        message: &'a str,
        attachment: &'a str,
    ) -> Pending<'a, Value>;
    /// D13 execution conversations are inaccessible even to an owner.
    fn group_execution<'a>(&'a self, tx: &'a mut R, conv: &'a str) -> Pending<'a, bool>;
    /// D22 may accept an external DM under its own receipt in the same transaction.
    fn external<'a>(&'a self, tx: &'a mut W, bot: &'a str) -> Pending<'a, bool>;
    fn external_input<'a>(
        &'a self,
        tx: &'a mut W,
        bot: &'a str,
        content: &'a str,
        client: &'a str,
    ) -> Pending<'a, core_wire::domains::conversations::Sent>;
    fn export_group<'a>(&'a self, tx: &'a mut R, selection: &'a Selection) -> Pending<'a, Value>;
    fn groups<'a>(
        &'a self,
        tx: &'a mut W,
        action: &'a str,
        selection: &'a Selection,
    ) -> Pending<'a, Value>;
    /// Validate attachments and rewrite references for this ordered batch.
    /// Preserve the source IDs and order, including messages without files.
    fn copy_files<'a>(
        &'a self,
        tx: &'a mut W,
        target: &'a str,
        entries: &'a mut [(String, String)],
    ) -> Pending<'a, ()>;
}

pub mod projection;

/// Remove every rendered link to this attachment, including a generated
/// image's second download link. Do not accept a prefix of a different ID.
pub fn without_attachment_reference(body: &str, file: &str) -> Result<Option<String>> {
    let url = regex::escape(&format!("/api/attachments/{file}"));
    let link = regex::Regex::new(&format!(
        r#"!?\[[^\]\n]*\]\(\s*{url}(?:\?[^)\s]*)?(?:\s+(?:"[^"\n]*"|'[^'\n]*'))?\s*\)"#
    ))
    .map_err(|_| CoreError::Internal)?;
    let clean = link.replace_all(body, "");
    if clean == body {
        return Ok(None);
    }
    let mut lines = Vec::new();
    let mut gap = false;
    for line in clean.lines() {
        if line.trim().is_empty()
            || (line.trim() == ">" && line.len() - line.trim_start().len() <= 3)
        {
            gap = !lines.is_empty();
            continue;
        }
        if gap {
            lines.push("");
            gap = false;
        }
        lines.push(line);
    }
    Ok(Some(lines.join("\n").trim_end().to_owned()))
}
