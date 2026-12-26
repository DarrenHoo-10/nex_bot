use super::*;
use crate::{CoreError, legacy_digest::hash};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pool {
    Memory,
    Episode,
    Document,
    Note,
    Message,
}
impl Pool {
    pub fn key(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Episode => "episode",
            Self::Document => "document",
            Self::Note => "workspace_memory",
            Self::Message => "message",
        }
    }
}

/// Supplied by the verified session, D24 or the task dispatcher, never by the request body.
#[derive(Clone)]
pub struct Reader<'a> {
    pub owner: &'a str,
    pub bot: &'a str,
    pub public: bool,
    pub search_allowed: bool,
}
impl<'a> Reader<'a> {
    pub fn owner(owner: &'a str) -> Self {
        Self {
            owner,
            bot: "",
            public: false,
            search_allowed: false,
        }
    }
}
#[derive(Default, Clone, Copy)]
pub struct Filter<'a> {
    pub project: Option<&'a str>,
    pub project_only: bool,
    pub all: bool,
    pub ids: &'a [String],
    pub query: Option<&'a str>,
    pub model: Option<(&'a str, usize)>,
    pub exact: bool,
    /// Unified/agent lookup has tighter scope than the owner's management views.
    pub unified: bool,
    pub metadata_only: bool,
    pub missing_vector: bool,
    pub kind: Option<&'a str>,
}

pub struct Row {
    pub pool: Pool,
    pub id: String,
    pub title: String,
    pub content: String,
    pub version: i64,
    pub updated: i64,
    pub extra: Value,
    pub vector: Option<Vec<u8>>,
    pub vector_hash: Option<String>,
}
impl Row {
    pub fn reference(&self) -> String {
        let prefix = match self.pool {
            Pool::Note => "note",
            Pool::Memory => "personal",
            Pool::Document => "memory",
            p => p.key(),
        };
        format!("{prefix}:{}", self.id)
    }
    pub fn text(&self) -> String {
        if self.pool == Pool::Note {
            let tags = self.extra["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let mut lines = vec![self.title.trim(), self.content.trim()];
            let last = format!("tags: {tags}");
            if !tags.is_empty() {
                lines.push(&last);
            }
            lines.retain(|v| !v.is_empty());
            lines.join("\n")
        } else {
            format!("{}\n{}", self.title, self.content)
        }
    }
    pub fn embedding(&self) -> String {
        clip(&self.text(), 3000)
    }
    pub fn fresh(&self) -> bool {
        self.vector.is_some() && self.vector_hash.as_deref() == Some(&hash(&self.embedding()))
    }
    pub fn item(&self) -> Value {
        let mut v = self.extra.clone();
        for (k, val) in [
            ("id", json!(self.id)),
            ("title", json!(self.title)),
            ("content", json!(self.content)),
            ("version", json!(self.version)),
            ("updatedAt", json!(self.updated)),
        ] {
            v[k] = val;
        }
        v
    }
    pub fn header(&self) -> Value {
        json!({"ref":self.reference(),"title":self.title,"kind":self.pool.key(),"version":self.version,"updatedAt":self.updated})
    }
}
pub fn clip(s: &str, max: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(max).collect::<Vec<_>>())
}
pub fn tokens(s: &str) -> usize {
    s.encode_utf16()
        .map(|c| if c < 128 { 2 } else { 9 })
        .sum::<usize>()
        .div_ceil(6)
}
pub fn limit_tokens(s: &str, max: usize) -> String {
    let mut left = 6 * max;
    s.chars()
        .take_while(|c| {
            let cost = if c.is_ascii() { 2 } else { 9 * c.len_utf16() };
            if left < cost {
                return false;
            }
            left -= cost;
            true
        })
        .collect()
}
pub fn now() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000000) as i64
}
pub fn error(message: impl Into<std::borrow::Cow<'static, str>>) -> CoreError {
    CoreError::Legacy {
        status: 400,
        message: message.into(),
        code: None,
    }
}
pub fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("").trim()
}
pub fn required<'a>(v: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    let s = string(v, key);
    if s.is_empty() || s.encode_utf16().count() > max || s.contains('\0') {
        return Err(CoreError::Invalid);
    }
    Ok(s)
}
pub fn restricted(text: &str) -> bool {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("过敏|病史|诊断|确诊|用药|药物|处方|体检|血压|血糖|怀孕|抑郁|焦虑症|手术|住院|身份证|护照|驾驶证|社保号|证件号|密码|口令|验证码|私钥|助记词|银行卡|卡号|信用卡|账户余额|存款|贷款|工资|薪资|年薪|月薪").expect("restricted words")
    });
    WORDS.is_match(text)
}
pub fn validate_content(title: &str, content: &str) -> Result<()> {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)-----BEGIN .*PRIVATE KEY-----|(?-u:\bsk-[\w-]{16,})|(?:密码|密钥|password|api[_ -]?key)\s*[:=：]\s*\S{6,}").expect("credentials")
    });
    if SECRET.is_match(title) || SECRET.is_match(content) {
        return Err(error(
            "记忆内容包含疑似密钥或凭据，已拒绝写入；请使用 nex secret 管理凭据",
        ));
    }
    Ok(())
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgetPlan {
    pub documents: Vec<String>,
    pub messages: Vec<String>,
    pub tasks: Vec<String>,
    pub bots: Vec<String>,
    #[serde(default)]
    pub memories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_memories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kb_books: Vec<String>,
    #[serde(default)]
    pub matched_kb_books: Vec<String>,
    pub selector_hash: String,
    pub revision: String,
}
#[derive(Serialize, Deserialize)]
pub struct JournalEntry {
    pub id: String,
    pub plan: ForgetPlan,
}
pub type Journal = Vec<JournalEntry>;

/// Model and inbox bindings are provided by D15 and D22. submit must only
/// enqueue in the caller's transaction. The result is delivered by work id.
pub trait MemoryPorts<R, W>: Send + Sync {
    fn finance<'a>(&'a self, tx: &'a mut R, session: &'a str) -> Reply<'a, bool>;
    fn allowed<'a>(&'a self, tx: &'a mut R, bot: &'a str) -> Reply<'a, bool>;
    fn usage<'a>(&'a self, tx: &'a mut R, bot: Option<&'a str>, days: i64) -> Reply<'a, Value>;
    fn reflect<'a>(&'a self, bot: &'a str, query: &'a str, facts: Vec<Value>) -> Reply<'a, Value>;
    fn submit<'a>(&'a self, tx: &'a mut W, job: &'a Work) -> Reply<'a, ()>;
}
pub struct Work {
    pub id: String,
    pub bot: String,
    pub kind: String,
    pub input: Value,
    pub organizer: Option<String>,
    pub settings: Value,
}

/// Commit is allowed only after every implicated domain has scrubbed its
/// rows in this transaction. Unwired adapters must return MissingService.
pub trait ForgetHooks<W>: Send + Sync {
    fn redact_routine_receipts<'a>(
        &'a self,
        tx: &'a mut W,
        task_ids: &'a [String],
    ) -> Reply<'a, ()>;
    fn redact_job_receipts<'a>(&'a self, tx: &'a mut W, task_ids: &'a [String]) -> Reply<'a, ()>;
    fn redact_related<'a>(&'a self, tx: &'a mut W, plan: &'a ForgetPlan) -> Reply<'a, ()>;
}
