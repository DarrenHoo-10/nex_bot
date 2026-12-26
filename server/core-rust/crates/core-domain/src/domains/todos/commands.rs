use crate::{CoreError, Result};
use regex::Regex;
use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, SHA256, digest};
use serde_json::{Value, json};
use std::{pin::Pin, sync::LazyLock};
use time::{Date, Month};

pub fn invalid(message: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 400,
        message: message.into(),
        code: None,
    }
}
pub fn conflict(message: &'static str) -> CoreError {
    CoreError::TodoConflict(message.into())
}
pub fn text(v: &Value, max: usize) -> Result<&str> {
    v.as_str()
        .filter(|s| s.encode_utf16().count() <= max && !s.trim().is_empty())
        .map(str::trim)
        .ok_or_else(|| invalid("请输入有效内容（长度超出限制或为空）"))
}
pub fn optional(v: &Value, max: usize) -> Result<&str> {
    if v.is_null() {
        return Ok("");
    }
    v.as_str()
        .filter(|s| s.encode_utf16().count() <= max)
        .map(str::trim)
        .ok_or_else(|| invalid("请输入有效内容（长度超出限制或类型不正确）"))
}
fn date(v: &Value) -> Result<&str> {
    let s = optional(v, 10)?;
    if s.is_empty() {
        return Ok("");
    }
    let bad = || invalid("截止日期无效");
    if s.len() != 10 || !s.is_ascii() {
        return Err(bad());
    }
    let year = s[..4].parse::<i32>().map_err(|_| bad())?;
    let month = Month::try_from(s[5..7].parse::<u8>().map_err(|_| bad())?).map_err(|_| bad())?;
    let day = s[8..].parse::<u8>().map_err(|_| bad())?;
    if year < 1900
        || Date::from_calendar_date(year, month, day)
            .map_err(|_| bad())?
            .to_string()
            != s
    {
        return Err(bad());
    }
    Ok(s)
}

static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"/api/attachments/([A-Za-z0-9_-]{1,100})").expect("attachment URL")
});
static ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"/api/attachments/([A-Za-z0-9_-]{1,100})(?:[?#].*)?$").expect("attachment suffix")
});
pub fn attachments(input: &Value) -> Result<Vec<String>> {
    let items = input
        .as_array()
        .filter(|a| a.len() <= 20)
        .ok_or_else(|| invalid("附件列表无效"))?;
    let mut ids = Vec::new();
    for item in items {
        let raw = text(item, 300)?;
        let id = ID
            .captures(raw)
            .and_then(|c| c.get(1))
            .map_or(raw, |m| m.as_str());
        if id.len() > 100
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(invalid("附件 ID 无效"));
        }
        if !ids.iter().any(|v| v == id) {
            ids.push(id.to_string())
        }
    }
    Ok(ids)
}
pub struct Save<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub date: Option<&'a str>,
    pub undated: bool,
    pub bot: Option<&'a str>,
    pub priority: &'a str,
    pub attachments: Option<Vec<String>>,
}
impl<'a> Save<'a> {
    pub fn parse(v: &'a Value) -> Result<Self> {
        let id = text(&v["id"], 100)?;
        let title = text(&v["title"], 120)?;
        let description = optional(&v["description"], 4000)?;
        let owner = text(&v["owner"], 100)?;
        let priority = text(&v["priority"], 10)?;
        let attachments = v.get("attachmentIds").map(attachments).transpose()?;
        let date = v.get("date").map(date).transpose()?;
        if !matches!(priority, "高" | "普通" | "低") {
            return Err(invalid("优先级无效"));
        }
        Ok(Self {
            id,
            title,
            description,
            date,
            undated: v.get("date") == Some(&Value::Null),
            bot: (owner != "me").then_some(owner),
            priority,
            attachments,
        })
    }
    pub fn due<'b>(&'b self, prior: Option<(&'b str, bool)>, today: &'b str) -> (&'b str, bool) {
        if self.date.is_none()
            && let Some(old) = prior
        {
            return old;
        }
        let s = self.date.unwrap_or("");
        if self.undated || s.is_empty() && prior.is_some_and(|(_, u)| u) {
            ("", true)
        } else if s.is_empty() {
            (today, false)
        } else {
            (s, false)
        }
    }
}
pub fn steps(v: &Value) -> Result<String> {
    let bad = || invalid("步骤无效");
    let steps = v.as_array().filter(|a| a.len() <= 50).ok_or_else(bad)?;
    let mut out = vec![];
    for step in steps {
        let t = text(&step["text"], 300).map_err(|_| bad())?;
        let done = step["done"].as_bool().ok_or_else(bad)?;
        out.push(json!({"text":t,"done":done}))
    }
    Ok(Value::Array(out).to_string())
}
/// Known todo command fields are ASCII. Sort object keys recursively, independent of incoming key order.
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<_> = o.keys().collect();
            keys.sort_by_key(|k| k.to_lowercase());
            format!(
                "{{{}}}",
                keys.into_iter()
                    .map(|k| format!("{}:{}", json!(k), canonical(&o[k])))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        Value::Number(n) if n.is_f64() => n
            .as_f64()
            .map(|f| f.to_string())
            .unwrap_or_else(|| v.to_string()),
        _ => v.to_string(),
    }
}
pub fn request_hash(v: &Value) -> String {
    digest(&SHA256, canonical(v).as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub fn revision(fingerprint: &Value) -> u64 {
    // Legacy client cache key: first thirteen hex digits of SHA-1. Never used for authentication.
    digest(
        &SHA1_FOR_LEGACY_USE_ONLY,
        fingerprint.to_string().as_bytes(),
    )
    .as_ref()[..7]
        .iter()
        .fold(0u64, |n, b| n << 8 | u64::from(*b))
        >> 4
}
pub struct Tool<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub hash: &'a str,
    pub bot: Option<&'a str>,
    pub task: Option<&'a str>,
    pub conversation: Option<&'a str>,
}
#[derive(Default)]
pub struct Sources {
    pub users: Vec<String>,
    pub transcript: Vec<String>,
    pub quoted_feishu: Vec<String>,
    /// Only for a Feishu conversation, newest first, within five minutes.
    pub recent_feishu: Vec<String>,
}
impl Sources {
    pub fn candidates(&self, description: &str) -> Vec<String> {
        fn add(out: &mut Vec<String>, line: &str) {
            for m in URL.captures_iter(line) {
                if out.len() >= 20 {
                    break;
                }
                if !out.iter().any(|id| id == &m[1]) {
                    out.push(m[1].to_owned())
                }
            }
        }
        let mut ids = vec![];
        add(&mut ids, description);
        for msg in &self.users {
            add(&mut ids, msg)
        }
        for fallback in [&self.transcript, &self.quoted_feishu] {
            if ids.is_empty() {
                for msg in fallback {
                    add(&mut ids, msg)
                }
            }
        }
        for msg in self.recent_feishu.iter().take(5) {
            if !ids.is_empty() {
                break;
            }
            add(&mut ids, msg)
        }
        ids
    }
}
pub struct Run<'a> {
    pub todo_id: &'a str,
    pub bot_id: &'a str,
    pub title: &'a str,
    pub session: &'a str,
    pub prompt: String,
    pub feedback: &'a str,
    pub source_key: String,
    pub client_key: String,
}
pub type Pending<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;
/// No external I/O. start reuses an unstopped job for this todo and bot, otherwise starts one.
/// stop chooses the active job for the task's conversation or cancels the task itself.
pub trait Hooks<T>: Send + Sync {
    fn start<'a>(&'a self, tx: &'a mut T, run: Run<'a>) -> Pending<'a, String>;
    fn stop<'a>(&'a self, tx: &'a mut T, task: &'a str, reason: &'static str) -> Pending<'a, ()>;
    fn authorize<'a>(&'a self, tx: &'a mut T, id: &'a str, bot: Option<&'a str>)
    -> Pending<'a, ()>;
    fn sources<'a>(&'a self, tx: &'a mut T, tool: &'a Tool<'a>) -> Pending<'a, Sources>;
    fn channel<'a>(&'a self, tx: &'a mut T, todo: &'a str) -> Pending<'a, Option<(Value, String)>>;
    fn propagate<'a>(
        &'a self,
        tx: &'a mut T,
        todo: &'a str,
        tool: Option<&'a Tool<'a>>,
        files: &'a [String],
    ) -> Pending<'a, ()>;
    fn audit<'a>(&'a self, tx: &'a mut T, todo: &'a str, action: &'a str) -> Pending<'a, ()>;
}
pub fn prompt(item: &Value, due: &str, hint: &str, feedback: &str) -> Result<String> {
    let value = |name: &str| item[name].as_str().ok_or(CoreError::Internal);
    let mut prompt = format!(
        "请完成待办：{}\n\n{}",
        value("title")?,
        value("description")?
    );
    if let Some(steps) = item["steps"].as_array().filter(|a| !a.is_empty()) {
        prompt.push_str("\n\n步骤：");
        for step in steps {
            prompt.push_str(&format!(
                "\n- [{}] {}",
                if step["done"] == true { "x" } else { " " },
                step["text"].as_str().ok_or(CoreError::Internal)?
            ))
        }
    }
    if let Some(files) = item["attachments"].as_array().filter(|a| !a.is_empty()) {
        prompt.push_str("\n\n附件：");
        for f in files {
            let name = f["name"]
                .as_str()
                .ok_or(CoreError::Internal)?
                .replace(['[', ']', '\\'], "_");
            let id = f["id"].as_str().ok_or(CoreError::Internal)?;
            prompt.push_str(&format!("\n- [{name}](/api/attachments/{id})（attachmentId: {id}；可用 attachment.read 查看，派发 NexAgent 编码任务时传给 cli.send 的 attachmentIds）"))
        }
    }
    if !hint.is_empty() {
        prompt.push_str(&format!("\n\n{hint}"))
    }
    if !due.is_empty() {
        prompt.push_str(&format!("\n截止日期：{due}"))
    }
    if !feedback.is_empty() {
        let previous = String::from_utf16_lossy(
            &value("result")?
                .encode_utf16()
                .take(12000)
                .collect::<Vec<_>>(),
        );
        prompt.push_str(&format!(
            "\n\n上一版结果：\n{previous}\n\n修改要求：{feedback}"
        ))
    }
    prompt.push_str("\n\n完成后提交具体结果，等待用户验收。");
    Ok(prompt)
}
