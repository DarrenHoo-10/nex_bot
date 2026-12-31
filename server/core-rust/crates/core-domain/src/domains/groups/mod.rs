use crate::{
    CoreError, Result,
    domains::{
        jobs::{get, num},
        todos::{Pending, invalid, optional, text},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::LazyLock};
pub mod work;
pub const DRAIN: &str = "groups.drain";
pub const INACTIVE: &str = "群已归档或成员已离开";
pub const NO_OPINIONS: &str = "暂无可汇总的发言";
pub const DISCUSSION: &str = "本轮只讨论，可查资料。请直接回复，等主人点名后再动手。";
pub fn error(status: u16, message: &'static str) -> CoreError {
    CoreError::Legacy {
        status,
        message: message.into(),
        code: None,
    }
}
pub fn ids(input: Option<&Value>) -> Result<Vec<String>> {
    let Some(value) = input else {
        return Ok(vec![]);
    };
    let mut out = vec![];
    let mut seen = HashSet::new();
    for v in value
        .as_array()
        .filter(|a| a.len() <= 100)
        .ok_or_else(|| invalid("成员列表无效"))?
    {
        let id = text(v, 100)?;
        if seen.insert(id) {
            out.push(id.to_string())
        }
    }
    Ok(out)
}
pub fn rules(patch: Option<&Value>, prior: &Value) -> Result<Value> {
    let Some(patch) = patch else {
        return Ok(prior.clone());
    };
    if !patch.is_object() {
        return Err(invalid("群规则无效"));
    }
    let field = |k: &str| patch.get(k).unwrap_or(&prior[k]);
    let bad = || invalid("路由阈值或上下文条数无效");
    let minimum = field("minimum")
        .as_f64()
        .filter(|n| (0.5..=1.0).contains(n))
        .ok_or_else(bad)?;
    let margin = field("margin")
        .as_f64()
        .filter(|n| (0.0..=1.0).contains(n))
        .ok_or_else(bad)?;
    let history = field("history")
        .as_f64()
        .filter(|n| n.fract() == 0.0 && (1.0..=30.0).contains(n))
        .ok_or_else(bad)?;
    Ok(
        json!({"instructions":optional(field("instructions"),4000)?,"minimum":minimum,"margin":margin,"history":history as i64}),
    )
}
pub fn defaults() -> Value {
    json!({"minimum":0.7,"margin":0.1,"history":8,"instructions":""})
}
pub fn prefix(s: &str, limit: usize) -> String {
    let mut n = 0;
    s.chars()
        .take_while(|c| {
            n += c.len_utf16();
            n <= limit
        })
        .collect()
}
/// Legacy `group-dispatch.ts` (`groupProgress` + `createGroupCard`):
/// strip secrets, internal IDs, commands, code and paths when external members are present.
pub fn dispatch_card_content(
    raw: &str,
    redacted: &str,
    external: bool,
    public_prose: impl FnOnce(&str) -> String,
) -> String {
    let shown = if external {
        group_progress(raw, redacted, public_prose)
    } else {
        prefix(redacted.trim(), 80)
    };
    format!(
        "开始：{}",
        if shown.is_empty() {
            "协作任务"
        } else {
            &shown
        }
    )
}
fn group_progress(raw: &str, redacted: &str, public_prose: impl FnOnce(&str) -> String) -> String {
    static INTERNAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(?:requestId|dispatchId|sessionKey|diff --git|@@ |\bcli\.|\b(?:claude|codex|agy|zcode|pi):|\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b)",
        )
        .expect("group progress filter")
    });
    static INLINE_CODE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)`[^`\n]*(?:`|$)").expect("inline code"));
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!?\[([^\]\n]*)\]\([^)\n]*\)").expect("markdown link"));
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>\n]+>").expect("html tag"));
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*(?:#{1,6}|>+|[-+*]|\d+[.)])\s+").expect("prefix"));
    static FLAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|\s)--?[\w-]+(?:=\S+)?").expect("cli flag"));
    static SLASH_WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"[^\s，。；、！？（）【】"'<>]+"#).expect("slash word"));
    static DECOR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[*_~#`>|\[\]]|（\s*）|\(\s*\)").expect("decor"));
    static LEAD_PUNCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{P}").expect("punct"));
    static BAD_PUNCT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s[,，；;、：:！!?？.]|\p{P}\s*\p{P}").expect("bad punct"));
    static TRAIL_PUNCT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\p{P}\s]+$").expect("trail punct"));
    if raw.is_empty() {
        return String::new();
    }
    if raw != redacted || crate::domains::approvals::sensitive(raw) {
        return "已隐藏".into();
    }
    if INTERNAL.is_match(raw) {
        return String::new();
    }
    let slice = prefix(raw, 4000);
    let cleaned = public_prose(&slice);
    let cleaned = INLINE_CODE.replace_all(&cleaned, " ");
    let cleaned = LINK.replace_all(&cleaned, "$1");
    let cleaned = TAG.replace_all(&cleaned, " ");
    let cleaned = PREFIX.replace_all(&cleaned, "");
    let cleaned = SLASH_WORD.replace_all(&cleaned, |m: &regex::Captures<'_>| {
        if m[0].contains(['/', '\\']) {
            " ".to_owned()
        } else {
            m[0].to_owned()
        }
    });
    let cleaned = FLAG.replace_all(&cleaned, " ");
    let cleaned = DECOR.replace_all(&cleaned, "");
    for part in cleaned.split(['。', '！', '？', '\r', '\n']) {
        let line = part
            .split(|c: char| c.is_whitespace() || c.is_control())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if line.is_empty() || LEAD_PUNCT.is_match(&line) || BAD_PUNCT.is_match(&line) {
            continue;
        }
        let clipped = prefix(&line, 60);
        let clipped = TRAIL_PUNCT.replace(&clipped, "");
        if clipped.chars().any(char::is_alphanumeric) {
            return clipped.into_owned();
        }
    }
    String::new()
}
pub struct Bot {
    pub name: String,
    pub external: bool,
    pub ready: bool,
}
pub struct Member {
    pub id: String,
    pub bot: Bot,
    pub manager: bool,
    pub joined: i64,
}
pub struct Room {
    pub group: String,
    pub raw: Value,
    pub members: Vec<Member>,
    pub lead: Option<String>,
    pub rules: Value,
}
impl Room {
    pub fn member(&self, id: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.id == id)
    }
    pub fn access(&self, actor: &Actor<'_>, manage: bool) -> Result<i64> {
        if let Some(bot) = actor.bot {
            let member = self
                .member(bot)
                .filter(|m| !manage || m.manager)
                .ok_or_else(|| error(403, "此助手没有该群权限"))?;
            Ok(member.joined)
        } else {
            Ok(0)
        }
    }
    pub fn archived(&self) -> bool {
        self.raw["archived"] == 1
    }
    pub fn check_version(&self, input: &Value) -> Result<()> {
        if input["version"] != self.raw["version"] {
            return Err(error(409, "群资料已变化，请刷新"));
        }
        Ok(())
    }
    pub fn speaker(&self, id: &str) -> bool {
        self.member(id)
            .is_some_and(|m| m.bot.ready || m.bot.external)
    }
    pub fn check_discuss(&self) -> Result<&str> {
        if self.archived() {
            return Err(invalid("群已归档"));
        }
        let lead = self
            .lead
            .as_deref()
            .filter(|l| self.speaker(l))
            .ok_or_else(|| invalid("讨论需要一位可用的负责助手收尾"))?;
        if !self
            .members
            .iter()
            .any(|m| m.id != lead && self.speaker(&m.id))
        {
            return Err(invalid("负责助手之外至少需要一位可用的发言成员"));
        }
        Ok(lead)
    }
    pub fn select_lead(&self, requested: Option<&Value>) -> Result<Option<String>> {
        if let Some(v) = requested
            && !(v.is_null() && self.members.is_empty())
        {
            let id = text(v, 100)?;
            if self.member(id).is_none() {
                return Err(invalid("负责助手必须是群成员"));
            }
            return Ok(Some(id.into()));
        }
        Ok(self
            .lead
            .clone()
            .filter(|id| self.member(id).is_some())
            .or_else(|| {
                self.members
                    .iter()
                    .find(|m| !m.bot.external)
                    .or(self.members.first())
                    .map(|m| m.id.clone())
            }))
    }
    pub fn candidates(&self, ids: &[String]) -> Result<()> {
        if ids.iter().any(|id| self.member(id).is_none()) {
            return Err(error(409, "被点名的助手已离群，请重新选择"));
        }
        Ok(())
    }
    pub fn outsiders(&self) -> Vec<&str> {
        self.members
            .iter()
            .filter(|m| m.bot.external)
            .map(|m| m.id.as_str())
            .collect()
    }
    pub fn view(&self, joined: i64, preview: String, unread: i64) -> Result<Value> {
        let members = self.members.iter().map(|m| &m.id).collect::<Vec<_>>();
        let managers = self
            .members
            .iter()
            .filter(|m| m.manager)
            .map(|m| &m.id)
            .collect::<Vec<_>>();
        Ok(
            json!({"id":self.group,"name":get(&self.raw,"name")?,"leadId":self.lead,"memberIds":members,"managerIds":managers,
            "rules":self.rules,"inheritsRules":self.raw["rules"]=="{}","version":self.raw["version"],"archived":self.archived(),
            "readSeq":num(&self.raw,"read_seq")?.max(joined),"unread":unread,"preview":preview}),
        )
    }
}
pub struct Actor<'a> {
    pub session: &'a str,
    pub bot: Option<&'a str>,
    pub task: Option<&'a str>,
    pub operation: Option<&'a str>,
}
impl Actor<'_> {
    pub fn who(&self) -> &str {
        self.bot.unwrap_or("owner")
    }
}
pub struct Upload<'a> {
    pub encoded: &'a str,
    pub name: String,
    pub mime: String,
    pub size: i64,
}
pub fn upload<'a>(
    data: &'a Value,
    mime: impl FnOnce(&[u8]) -> Result<String>,
) -> Result<Upload<'a>> {
    let bad = || invalid("文件编码无效");
    let encoded = data["data"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len().is_multiple_of(4) && s.len() <= 34_952_536)
        .ok_or_else(bad)?;
    let bytes = STANDARD.decode(encoded).map_err(|_| bad())?;
    let mime = mime(&bytes)?;
    if bytes.is_empty()
        || bytes.len()
            > if mime.starts_with("video/") {
                25 * 1024 * 1024
            } else {
                5 * 1024 * 1024
            }
    {
        return Err(invalid("文件超过上传限制"));
    }
    let name = text(&data["name"], 200)?.replace(['\\', '/', '\r', '\n', '\0'], "_");
    Ok(Upload {
        encoded,
        name,
        mime,
        size: bytes.len() as i64,
    })
}
pub fn check_discussion(action: &str, input: &Value, group: &str) -> Result<()> {
    let public = action == "web.fetch"
        && matches!(
            input["method"]
                .as_str()
                .unwrap_or("GET")
                .to_ascii_uppercase()
                .as_str(),
            "GET" | "HEAD"
        )
        && input.get("headers").is_none()
        && input.get("body").is_none();
    if !public
        && !matches!(
            action,
            "tool.search"
                | "group.get"
                | "group.history"
                | "group.file"
                | "group.board.read"
                | "agent.directory"
                | "device.inventory"
                | "device.info"
                | "device.list"
                | "device.read"
        )
    {
        return Err(invalid(DISCUSSION));
    }
    if action.starts_with("group.") && input["groupId"] != group {
        return Err(invalid("讨论时只能查阅本群资料"));
    }
    Ok(())
}
pub fn instruction(stage: &str) -> &'static str {
    match stage {
        "summary" => {
            "请收尾。第一行用 **加粗结论**，再用最多三条列表写「都同意」「没谈拢」「我倾向」。没有分歧就省去「没谈拢」。若有人缺席，写清缺谁，不能替他表态。约 200 字以内，不派活、不点名。"
        }
        "respond" => {
            "结合你自己的介绍和做过的事，回应一条。看完上一轮意见和收尾，用一两句话说清在回应谁、补充或修正什么。没有新意见就用一句话说明。"
        }
        _ => {
            "结合你自己的介绍和做过的事，独立给一条意见。第一句用 **加粗结论**，再用一两句说明理由，约 120 字以内。只给意见，不执行。"
        }
    }
}
pub struct Delivery<'a> {
    pub room: &'a Room,
    pub bot: &'a str,
    pub root: &'a str,
    pub message: &'a Value,
    pub stage: &'a str,
    pub source: String,
    pub conversation: Option<&'a str>,
    pub session: &'a str,
    pub content: String,
    pub dispatch: Option<&'a str>,
}
pub enum Admission {
    Started { conversation: String, task: String },
    Busy,
    Failed,
}
pub trait Reader<T>: Send + Sync {
    fn bot<'a>(&'a self, tx: &'a mut T, bot: &'a str) -> Pending<'a, Bot>;
    fn joined<'a>(&'a self, tx: &'a mut T, group: &'a str, bot: &'a str) -> Pending<'a, i64>;
}
/// D23 supplies still-open needs_user rows in the write transaction. The "transfer"
/// callback applies the returned answer references and withdraws old screenshots.
pub struct PendingAnswer {
    pub id: String,
    pub bot: String,
    pub message: String,
    pub answer: String,
}
/// All operations are local to the same PgWrite. Publish external notifications only via outbox.
pub trait Runtime<T>: Reader<T> {
    fn pending_answers<'a>(
        &'a self,
        tx: &'a mut T,
        group: &'a str,
    ) -> Pending<'a, Vec<PendingAnswer>>;
    fn membership<'a>(
        &'a self,
        tx: &'a mut T,
        group: &'a str,
        bot: &'a str,
        joined: Option<i64>,
    ) -> Pending<'a, ()>;
    fn ancestors<'a>(&'a self, tx: &'a mut T, task: &'a str) -> Pending<'a, Vec<String>>;
    fn start<'a>(&'a self, tx: &'a mut T, work: Delivery<'a>) -> Pending<'a, Admission>;
    fn task<'a>(&'a self, tx: &'a mut T, task: &'a str, op: &'static str) -> Pending<'a, ()>;
    fn dispatch<'a>(
        &'a self,
        tx: &'a mut T,
        group: &'a str,
        op: &'static str,
        info: Value,
    ) -> Pending<'a, bool>;
    fn erase<'a>(
        &'a self,
        tx: &'a mut T,
        group: &'a str,
        deleted: bool,
    ) -> Pending<'a, Vec<String>>;
    fn cleanup<'a>(&'a self, tx: &'a mut T, runtime: &'a str) -> Pending<'a, bool>;
    fn audit<'a>(
        &'a self,
        tx: &'a mut T,
        op: &'static str,
        group: &'a str,
        details: Value,
    ) -> Pending<'a, ()>;
    fn public_prose(&self, content: &str) -> String;
    fn mime(&self, bytes: &[u8]) -> Result<String>;
    fn read_file(&self, name: &str, mime: &str, base64: &str) -> Result<Value>;
}
