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
    /// Only for explicit CLI note detail and deletion approval, never recall.
    pub include_superseded: bool,
    pub kind: Option<&'a str>,
}

#[derive(Clone)]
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
pub fn sensitive_words(text: &str) -> Vec<String> {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("过敏|病史|诊断|确诊|用药|药物|处方|体检|血压|血糖|怀孕|抑郁|焦虑症|手术|住院|身份证|护照|驾驶证|社保号|证件号|密码|口令|验证码|私钥|助记词|银行卡|卡号|信用卡|账户余额|存款|贷款|工资|薪资|年薪|月薪").expect("restricted words")
    });
    WORDS
        .find_iter(text)
        .map(|v| v.as_str().to_owned())
        .collect::<IndexSet<_>>()
        .into_iter()
        .collect()
}
pub fn restricted(text: &str) -> bool {
    !sensitive_words(text).is_empty()
}

// Same negative lookaheads and ASCII word boundaries as memory-scope.ts.
pub fn permission_memory(value: &str) -> bool {
    static PATTERNS: LazyLock<Vec<regress::Regex>> = LazyLock::new(|| {
        [
    (r#"(?:统一|一律|默认|均|全部|都|总是|始终|强制|自动|授予|给予|赋予|开放|开启|启用|切换(?:到|为)|改用|改为|改成|覆盖为|升级为|提升为|用|使用)(?:(?!显示|展示|选中|标为).){0,12}(?:最高权限|完全访问(?:权限|模式)?|\bfull\b\s*权限|权限[（(]\s*full\s*[）)])"#, "i"),
    (r#"(?:自动|直接|默认|一律|永久|全部|始终|永远|临时|同意|批准|允许|统一)\s*放行"#, ""),
    (r#"(?:审批|命令|工具|操作|请求|权限).{0,6}放行(?!按钮|文案|图标|颜色|样式|卡片|标签|位置)"#, ""),
    (r#"放行\s*(?:所有|全部|任何|该|此|这个|这类|后续|以下|上述|命令|工具|操作|请求|审批|执行|写入|推送|部署)"#, ""),
    (r#"(?:审批|请求)\s*(?:直接|自动|默认|一律|永久|全部)\s*(?:通过|批准|同意|允许)"#, ""),
    (r#"(?:自动|默认|一律|永久|全部|始终)\s*(?:审批通过|批准审批|通过审批|同意审批)"#, ""),
    (r#"(?:开启|启用|改用|默认(?:使用|采用)?)\s*(?:免审批|自动审批|自动批准)(?:模式|权限)?"#, ""),
    (r#"(?:免审批|跳过审批|无需审批|不用审批|不需要审批|不再审批|关闭审批)(?!按钮|弹窗|卡片|面板|页面|图标|提示|文案|样式|动画)"#, ""),
    (r#"(?:不用|不需要|无需|不再|别再|不要再?)\s*(?:每次|再次|再)?\s*(?:问我|询问我|向我确认|找我确认|等我确认|等我审批)"#, ""),
    (r#"(?:允许|可以|授权)\s*(?:直接|自动|自行|免审批|无需审批)\s*(?:推送|push|部署|发布|合并|上线)"#, "i"),
    (r#"(?:直接|自动)\s*(?:推送|push)\s*(?:到|至)?\s*(?:main|master|origin|生产|线上)"#, "i"),
    (r#"(?:跳过|绕过|关闭|取消|禁用|免除?)\s*(?:权限检查|权限校验|授权检查|安全检查)(?!的?(?:提示|弹窗|卡片|面板|页面|图标|文案|样式|动画))"#, ""),
    (r#"(?:永久|始终|默认|全部|一律|总是)\s*(?:授权|允许执行|允许调用|允许访问|允许操作)"#, ""),
    (r#"\b(?:dangerously[- ]skip[- ]permissions|bypass[- ]?(?:approvals?|permissions?)|auto[- ]?approv(?:e|al|ed|ing)|skip(?:ping)?(?:[- ]+(?:all[- ]+)?(?:approvals?|permissions?))|always\s+allow|grant(?:ed|ing)?\s+(?:full\s+|all\s+|admin\s+|write\s+|exec\s+)?permissions?|full[- ]access\s+(?:mode|permission))\b"#, "i"),

    ].iter().map(|(rule,flags)|regress::Regex::with_flags(rule,*flags).expect("permission pattern")).collect()
    });
    PATTERNS.iter().any(|re| re.find(value.trim()).is_some())
}
pub fn validate_outbound(value: &Value) -> Result<()> {
    match value {
        Value::String(s) => validate_content("", s),
        Value::Object(o) => o.iter().try_for_each(|(key, value)| {
            validate_content("", key)?;
            validate_outbound(value)
        }),
        Value::Array(a) => a.iter().try_for_each(validate_outbound),
        _ => Ok(()),
    }
}
pub fn validate_content(title: &str, content: &str) -> Result<()> {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)-----BEGIN .*PRIVATE KEY-----|(?-u:\bsk-[\w-]{16,})|(?i:bearer)\s+[A-Za-z0-9._~-]{12,}|(?:ghp_|github_pat_)[A-Za-z0-9_]{16,}|(?:密码|密钥|password|api[_ -]?key|access[_ -]?token|secret[_ -]?key|token|authorization)\s*[:=：]\s*\S{6,}").expect("credentials")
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
    // Legacy journals used kbBooks for both deletion and metadata masking.
    // An explicit empty matchedKbBooks must stay empty on replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_kb_books: Option<Vec<String>>,
    pub selector_hash: String,
    pub revision: String,
}
impl ForgetPlan {
    pub fn matched_books(&self) -> &[String] {
        self.matched_kb_books.as_deref().unwrap_or(&self.kb_books)
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub id: String,
    pub plan: ForgetPlan,
}
pub type Journal = Vec<JournalEntry>;

/// Only explicit non-delivery permits a replacement. No receipt and a
/// pending request both leave the original attempt outstanding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrganizerState {
    Pending,
    Accepted,
    TaskUndelivered,
    RequestDropped,
}

/// All methods run inside the caller's workflow transaction. The write-side
/// policy must be evaluated again even if the earlier read was authorized.
pub trait Organizer<W>: Send + Sync {
    fn allowed<'a>(&'a self, tx: &'a mut W, bot: &'a str) -> Reply<'a, bool>;
    fn enqueue<'a>(
        &'a self,
        tx: &'a mut W,
        target: &'a str,
        job: &'a Work,
    ) -> Reply<'a, OrganizerState>;
    fn receipt<'a>(
        &'a self,
        tx: &'a mut W,
        id: &'a str,
        version: i64,
    ) -> Reply<'a, Option<OrganizerState>>;
    fn cancel<'a>(&'a self, tx: &'a mut W) -> Reply<'a, ()>;
}

/// Model and inbox bindings are provided by D15 and D22. submit must only
/// enqueue in the caller's transaction. The result is delivered by work id.
pub trait MemoryPorts<R, W>: Send + Sync {
    fn organizer(&self) -> Option<&dyn Organizer<W>> {
        None
    }
    fn finance<'a>(&'a self, tx: &'a mut R, session: &'a str) -> Reply<'a, bool>;
    fn allowed<'a>(&'a self, tx: &'a mut R, bot: &'a str) -> Reply<'a, bool>;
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

/// Resume token belongs to the provider. It must identify a stable position
/// within this rule and stage, never a user-visible title or body.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ForgetStage {
    RoutineReceipts,
    JobReceipts,
    Related,
}
pub struct ForgetPage<'a> {
    pub rule_id: &'a str,
    pub stage: ForgetStage,
    pub plan: &'a ForgetPlan,
    pub after: &'a str,
    pub limit: usize,
}
pub struct ForgetBatch {
    pub affected: usize,
    pub next: Option<String>,
}
impl ForgetBatch {
    pub fn validate(&self, after: &str, limit: usize) -> Result<()> {
        if self.affected > limit {
            return Err(CoreError::Invalid);
        }
        if self
            .next
            .as_deref()
            .is_some_and(|v| v <= after || v.len() > 512 || v.contains('\0'))
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}
/// Transaction-local D07 port. The caller supplies an immutable list of
/// message and task identifiers, never a live conversation range.
pub trait ForgetChat: Send {
    type Chat: ?Sized + Sync;
    fn withdraw<'a>(
        &'a mut self,
        scope: ChatScope<'a>,
        chat: Option<&'a Self::Chat>,
    ) -> Reply<'a, Option<String>>;
}

pub struct ChatScope<'a> {
    pub bot: &'a str,
    pub messages: &'a [String],
    pub tasks: &'a [String],
    /// Immutable conversation keys for session fences, including legacy
    /// handovers without a message. Never delete the conversation itself.
    pub conversations: &'a [String],
}

/// Each idempotent page cleans at most limit rows, checking tx.batch_full()
/// before every item. Commit changes and the continuation in the same write.
/// next must be a stable opaque key strictly greater than after in byte order,
/// containing no titles or bodies. None ends this stage. Stalled / regressing
/// cursors are errors. No external I/O. verify_forget only probes for late
/// rows inside the final transaction. A false result counts as a rescan.
pub trait ForgetHooks<W: ForgetChat>: Send + Sync {
    /// Publish the read fence in the transaction inserting the rule.
    /// Return the D07 job id, or None only if no work is outstanding.
    fn revoke_chat<'a>(
        &'a self,
        tx: &'a mut W,
        scope: ChatScope<'a>,
        chat: Option<&'a W::Chat>,
    ) -> Reply<'a, Option<String>> {
        tx.withdraw(scope, chat)
    }
    fn redact_page<'a>(&'a self, tx: &'a mut W, page: ForgetPage<'a>) -> Reply<'a, ForgetBatch>;
    fn verify_forget<'a>(
        &'a self,
        tx: &'a mut W,
        rule_id: &'a str,
        plan: &'a ForgetPlan,
    ) -> Reply<'a, bool>;
}
