//! Bot profiles, lifecycle transactions and the cross-domain handoff.
mod appearance;
pub mod skills;
pub use crate::domains::models::{Pending, error, fail, now, text, version};
use crate::{CoreError, Result};
pub use appearance::*;
pub use core_wire::domains::bots::{Counts, Operation, Preview};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Create,
    Profile,
    Appearance,
    Policy,
    Approval,
    Model,
    Upload,
    Avatar,
    Skills,
    Archive,
    Preview,
    Execute,
    Status,
}
impl Action {
    pub fn local_only(self) -> bool {
        matches!(self, Self::Policy | Self::Model | Self::Approval)
    }
}
pub fn missing() -> CoreError {
    error(404, "助手不存在")
}
pub fn changed() -> CoreError {
    error(409, "助手状态已变化，请核对未结束工作后重新确认")
}
pub fn local(external: bool) -> Result<()> {
    if external {
        return Err(fail("外部 Bot 不支持此操作"));
    }
    Ok(())
}
pub fn instructions(v: &Value) -> Result<&str> {
    if v.is_null() {
        return Ok("");
    }
    v.as_str()
        .filter(|s| s.encode_utf16().count() <= 32000)
        .map(str::trim)
        .ok_or_else(|| fail("请输入有效内容（长度超出限制或类型不正确）"))
}
pub fn expertise(data: &Value) -> Result<Option<Vec<&str>>> {
    let Some(v) = data.get("expertise") else {
        return Ok(None);
    };
    let invalid = || fail("专长标签无效");
    let mut seen = HashSet::new();
    let mut items = vec![];
    for tag in v
        .as_array()
        .filter(|items| items.len() <= 20)
        .ok_or_else(invalid)?
    {
        let s = text(tag, 80).map_err(|_| invalid())?;
        if seen.insert(s) {
            items.push(s)
        }
    }
    Ok(Some(items))
}
/// These three legacy editors explicitly call Number(data.version).
pub fn editor_version(data: &Value) -> Option<i64> {
    let n = match data.get("version")? {
        Value::String(s) if s.trim().is_empty() => 0.,
        Value::String(s) => s.trim().parse().ok()?,
        Value::Bool(b) => i64::from(*b) as f64,
        Value::Null => 0.,
        v => v.as_f64()?,
    };
    (n.fract() == 0. && (0.0..=9007199254740991.).contains(&n)).then_some(n as i64)
}
pub struct Access {
    pub owner: bool,
    pub platform: Option<String>,
    /// None for a regular session. Delegations must carry the verified D21
    /// binding, including Some("") for a finance session with no active bot.
    pub finance_bot: Option<String>,
}
impl Access {
    pub fn check(&self, action: Action, method: &str, target: Option<&str>) -> Result<()> {
        if !self.owner {
            return Err(error(403, "无权管理助手"));
        }
        // D21 allowed() admits just these two exact method/path pairs in D06.
        if let Some(bot) = &self.finance_bot {
            if bot.is_empty() {
                return Err(error(403, "此账号尚未连接金融助手"));
            }
            if (action == Action::Skills && method == "GET")
                || (action == Action::Model && method == "POST" && target == Some(bot.as_str()))
            {
                return Ok(());
            }
            return Err(error(403, "此委托只可访问本人的金融助手"));
        }
        Ok(())
    }
}
/// Live work only. Display history never participates in confirmation.
#[derive(Default)]
pub struct Impact {
    pub open: Option<(String, String)>,
    pub pending: bool,
    pub unknown: bool,
    pub attachments: bool,
}
impl Impact {
    pub fn blocked(&self) -> bool {
        self.open.is_some() || self.pending || self.unknown || self.attachments
    }

    pub fn stoppable(&self) -> bool {
        (self.open.is_some() || self.pending) && !self.attachments
    }

    pub fn blockers(&self, locale: &str) -> Vec<String> {
        let english = locale == "en";
        let label = |zh, en| if english { en } else { zh };
        let mut out = Vec::new();
        if let Some((status, objective)) = &self.open {
            let state = match status.as_str() {
                "queued" => label("排队中", "Queued"),
                "running" => label("执行中", "Running"),
                "awaiting_approval" => label("等你批准", "Awaiting approval"),
                "paused" => label("已暂停", "Paused"),
                "needs_reconciliation" => label("需核对结果", "Needs review"),
                "cancelling" => label("停止中", "Stopping"),
                s => s,
            };
            let s = objective.split_whitespace().collect::<Vec<_>>().join(" ");
            let phrase = String::from_utf16_lossy(&s.encode_utf16().take(28).collect::<Vec<_>>());
            out.push(match (english, phrase.is_empty()) {
                (true, true) => format!("Unfinished task ({state})"),
                (true, false) => format!("Unfinished task (“{phrase}” · {state})"),
                (false, true) => format!("未结束任务（{state}）"),
                (false, false) => format!("未结束任务（「{phrase}」· {state}）"),
            });
        }
        for (blocked, reason) in [
            (
                self.pending,
                label("排队中的话题消息", "Queued topic messages"),
            ),
            (
                self.unknown,
                label("待核对的工具调用", "Tool calls awaiting review"),
            ),
            (
                self.attachments,
                label("处理中的附件", "Attachment uploads in progress"),
            ),
        ] {
            if blocked {
                out.push(reason.to_owned())
            }
        }
        out
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    References,
    Versions,
    Attachments,
    Messages,
    Tasks,
    Memories,
    Archives,
    Sessions,
    Finish,
}
impl Phase {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "references" => Ok(Self::References),
            "reference_versions" => Ok(Self::Versions),
            "attachments" => Ok(Self::Attachments),
            "messages" => Ok(Self::Messages),
            "tasks" => Ok(Self::Tasks),
            "memories" => Ok(Self::Memories),
            "archives" => Ok(Self::Archives),
            "sessions" => Ok(Self::Sessions),
            "finish" => Ok(Self::Finish),
            _ => Err(CoreError::Internal),
        }
    }
    pub fn owners(self) -> &'static [CleanupOwner] {
        use CleanupOwner::*;
        match self {
            Self::References | Self::Versions => &[D27],
            Self::Attachments => &[D14],
            Self::Messages => &[D07],
            // D12 (agent_jobs.todo_id -> app.todos) must run before D10 (todos).
            Self::Tasks => &[D09, D12, D10, D11, D16, D08],
            // D27 scrubs memory_documents before D26 marks private kb_books deleted.
            Self::Memories => &[D27, D26],
            Self::Archives => &[D13],
            Self::Sessions => &[D23, D24, D25],
            Self::Finish => &[D03, D04, D17, D19, D20, D21, D22],
        }
    }
    pub fn limit(self) -> usize {
        match self {
            Self::Messages => 256,
            Self::Tasks => 24,
            Self::Archives => 32,
            Self::Sessions => 12,
            Self::Finish => 1,
            _ => 64,
        }
    }
    pub fn next(self) -> &'static str {
        match self {
            Self::References => "reference_versions",
            Self::Versions => "attachments",
            Self::Attachments => "tasks",
            Self::Tasks => "messages",
            Self::Messages => "memories",
            Self::Memories => "archives",
            Self::Archives => "sessions",
            Self::Sessions => "finish",
            Self::Finish => "done",
        }
    }
}
pub struct Cleanup<'a> {
    pub operation: &'a str,
    pub bot: &'a str,
    pub phase: Phase,
    pub cursor: &'a str,
}
/// None means this stage is complete. Some(cursor) continues this stage,
/// including destructive pages that remove the first N items each time.
pub struct Page {
    pub next: Option<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CleanupOwner {
    D03,
    D04,
    D07,
    D08,
    D09,
    D10,
    D11,
    D12,
    D13,
    D14,
    D16,
    D17,
    D19,
    D20,
    D21,
    D22,
    D23,
    D24,
    D25,
    D26,
    D27,
}
/// A later foreign key may require revisiting a completed phase. All pages
/// must be idempotent from an empty cursor as well as after a committed page.
pub trait Cleaner<W>: Send + Sync {
    fn clean<'a>(&'a self, tx: &'a mut W, page: Cleanup<'a>) -> Pending<'a, Page>;
    /// Check indirect references, external intents and reverse indexes.
    fn verify<'a>(&'a self, tx: &'a mut W, operation: &'a str, bot: &'a str) -> Pending<'a, bool>;
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AttachmentState {
    Complete,
    Pending,
    NeedsRetry,
}
pub trait AttachmentStatus<T>: Send + Sync {
    /// D14 supplies this query for both read and write transactions.
    fn attachment_status<'a>(
        &'a self,
        tx: &'a mut T,
        operation: &'a str,
        bot: &'a str,
    ) -> Pending<'a, AttachmentState>;
}
pub enum Update<'a> {
    Bootstrap,
    Created {
        external: bool,
    },
    ProfileChanged,
    Approval {
        mode: &'a str,
        version: &'a Value,
    },
    Archive,
    Retire {
        operation: &'a str,
        replacement: Option<&'a str>,
    },
    Audit {
        action: &'a str,
        detail: Value,
    },
}
/// Required adapters. All writes and intents must use tx. Never await external
/// I/O in these callbacks. An incomplete cleanup must return an error.
pub trait ReadLinks<R>: AttachmentStatus<R> {
    fn authorize_read<'a>(
        &'a self,
        tx: &'a mut R,
        action: Action,
        id: Option<&'a str>,
    ) -> Pending<'a, Access>;
}
pub trait Links<W>: AttachmentStatus<W> {
    fn authorize<'a>(
        &'a self,
        tx: &'a mut W,
        action: Action,
        id: Option<&'a str>,
    ) -> Pending<'a, Access>;
    fn update<'a>(&'a self, tx: &'a mut W, bot: &'a str, change: Update<'a>) -> Pending<'a, ()>;
    fn approval_version<'a>(&'a self, tx: &'a mut W, bot: &'a str) -> Pending<'a, i64>;
    fn inspect<'a>(&'a self, tx: &'a mut W, bot: &'a str) -> Pending<'a, Impact>;
    /// Check all D14/D02 references while D06 holds the object lock. D06 owns
    /// the only durable reservation. Writers must call guard_bot_object_reference
    /// in the transaction that publishes a reference.
    fn reserve_object<'a>(
        &'a self,
        tx: &'a mut W,
        key: &'a str,
        token: &'a str,
    ) -> Pending<'a, bool>;
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Deleted {
    /// A successful read-only HEAD found this immutable key.
    Present,
    Confirmed,
    NotExecuted,
    Unknown,
}
pub trait Objects: Send + Sync {
    fn delete<'a>(
        &'a self,
        key: &'a str,
        operation: &'a str,
        attempt: uuid::Uuid,
    ) -> Pending<'a, Deleted>;
    /// Read-only. Confirmed requires a matching receipt or verified absence of
    /// this immutable key. NotExecuted needs positive evidence for this attempt.
    /// Return Present only for verified existence. Offline and timeout are Unknown.
    fn check_delete<'a>(
        &'a self,
        key: &'a str,
        operation: &'a str,
        attempt: uuid::Uuid,
    ) -> Pending<'a, Deleted>;
}
pub fn policy(data: &Value) -> Result<Value> {
    let tools = data["tools"]
        .as_array()
        .ok_or_else(|| fail("工具清单无效"))?;
    let catalog = &*skills::CATALOG;
    if tools.iter().any(|t| !catalog.actions.contains(t)) {
        return Err(fail("工具清单无效"));
    }
    let mut seen = HashSet::new();
    let tools: Vec<_> = tools
        .iter()
        .chain(&catalog.universal_actions)
        .filter(|s| seen.insert(s.as_str()))
        .collect();
    Ok(json!({"tools":tools}))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub wid: uuid::Uuid,
    pub cut_id: uuid::Uuid,
    pub epoch: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finance_binding_never_grants_a_non_owner_access() {
        let access = Access {
            owner: false,
            platform: None,
            finance_bot: Some("bot".into()),
        };
        for (action, method) in [(Action::Model, "POST"), (Action::Skills, "GET")] {
            assert!(matches!(
                access.check(action, method, Some("bot")),
                Err(CoreError::Legacy { status: 403, .. })
            ));
        }
    }
    #[test]
    fn policy_matches_legacy_and_ignores_untrusted_capabilities() {
        let v = policy(&json!({"tools":["device.wake","skill.list","device.wake"]})).unwrap();
        assert_eq!(
            v["tools"],
            json!([
                "device.wake",
                "skill.list",
                "image.models",
                "image.generate",
                "html.render",
                "web.fetch",
                "tool.search",
                "skill.read"
            ])
        );
        assert!(policy(&json!({"tools":["admin.unknown"]})).is_err());
        assert!(editor_version(&json!({"version":9007199254740992_u64})).is_none());
        assert_eq!(editor_version(&json!({"version":"12"})), Some(12));
        assert!(local(true).is_err());
    }
    #[test]
    fn previews_and_skills_preserve_legacy_validation() {
        assert!(appearance(&json!({"kind":"custom","id":"../x.jpg"})).is_err());
        assert!(appearance(&json!({"kind":"external","id":"grok"})).is_ok());
        assert!(skills::pagination(&json!({"offset":-1})).is_err());
        assert!(skills::body(&json!("😀".repeat(10001))).is_err());
        assert_eq!(skills::CATALOG.skills.len(), 6);
        for skill in &skills::CATALOG.skills {
            assert!(
                !skills::content(skill["id"].as_str().unwrap())
                    .unwrap()
                    .is_empty()
            );
        }
        let impact = Impact {
            open: Some(("running".into(), " first\n  task ".into())),
            pending: true,
            unknown: true,
            attachments: true,
        };
        assert!(impact.blocked());
        assert!(!impact.stoppable());
        assert_eq!(impact.blockers("en")[2], "Tool calls awaiting review");
        assert_eq!(
            impact.blockers("zh"),
            vec![
                "未结束任务（「first task」· 执行中）",
                "排队中的话题消息",
                "待核对的工具调用",
                "处理中的附件"
            ]
        );
    }
}
