//! D08. Capabilities cross this boundary as references, never connection pools.
pub mod catalog;
use crate::{domains::conversations::Pending, ports::Call, session::v1::Snapshot};
use catalog::{Grants, Prompt};
use core_wire::runner::v1::*;
use serde_json::Value;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Run {
    pub id: String,
    pub generation: i64,
    pub task: Option<String>,
    pub bot: String,
    pub conversation: String,
    pub runtime: String,
    pub deadline: i64,
    pub through: i64,
}
pub struct Candidate {
    pub task: Option<String>,
    pub bot: String,
    pub conversation: String,
    pub runtime: String,
    pub selection: Value,
    pub reason: Option<MaintainReason>,
    pub estimate: i64,
}
/// D15 resolves the current connection at claim and again at every permit.
pub struct Plan {
    pub start: StartRun,
    pub connection: String,
    pub connection_version: i64,
}
pub struct Permit {
    pub credential: String,
    pub expires_at: i64,
    pub prompt: Prompt,
}
pub struct Intent {
    pub call: ToolCall,
    pub event: String,
    pub action: String,
    pub arguments: Object,
}
pub struct Authorization {
    pub target_kind: String,
    pub target_id: String,
    pub policy_version: String,
    pub facts: Value,
    pub gate: Gate,
    pub grants: Grants,
}
pub enum Gate {
    Execute,
    Approval,
    Reject,
}
pub enum Dispatch {
    Delivered(ToolResult),
    NotExecuted,
    Unknown,
}
pub struct Operation {
    pub call_id: String,
    pub task: String,
    pub action: String,
    pub args: Object,
    pub hash: String,
    pub target: String,
    pub version: i64,
}
pub enum Retention {
    InUse,
    Eligible {
        settled_ms: i64,
        receipt_key: Option<String>,
    },
}

/// W operations are short and local to the same PgWrite. Only dispatch and
/// media may perform external I/O. D16 must mask all material before commit.
pub trait Dependencies<W>: Send + Sync {
    fn plan<'a>(&'a self, tx: &'a mut W, work: &'a Candidate) -> Pending<'a, Plan>;
    fn permit<'a>(
        &'a self,
        tx: &'a mut W,
        run: &'a Run,
        purpose: Purpose,
        model: &'a str,
        tokens: u32,
    ) -> Pending<'a, Permit>;
    fn sanitize<'a>(
        &'a self,
        tx: &'a mut W,
        run: &'a Run,
        delta: &'a mut Snapshot,
    ) -> Pending<'a, ()>;
    fn visible<'a>(&'a self, tx: &'a mut W, run: &'a Run, text: &'a str) -> Pending<'a, String>;
    fn authorize<'a>(
        &'a self,
        tx: &'a mut W,
        run: &'a Run,
        intent: &'a Intent,
    ) -> Pending<'a, Authorization>;
    fn approval<'a>(&'a self, tx: &'a mut W, op: &'a Operation) -> Pending<'a, ()>;
    fn recheck<'a>(&'a self, tx: &'a mut W, op: &'a Operation) -> Pending<'a, ()>;
    fn dispatch<'a>(&'a self, op: &'a Operation, call: &'a Call) -> Pending<'a, Dispatch>;
    fn mask_result<'a>(
        &'a self,
        tx: &'a mut W,
        id: &'a str,
        result: &'a mut ToolResult,
    ) -> Pending<'a, ()>;
    fn media<'a>(
        &'a self,
        run: &'a Run,
        reference: &'a str,
        offset: u64,
        limit: u32,
        call: &'a Call,
    ) -> Pending<'a, (String, bool)>;
    fn context<'a>(
        &'a self,
        tx: &'a mut W,
        run: &'a Run,
        covered: &'a [String],
    ) -> Pending<'a, HandoverInfo>;
    fn activate<'a>(
        &'a self,
        tx: &'a mut W,
        run: &'a Run,
        compact: &'a Compact,
        summary: &'a str,
    ) -> Pending<'a, Option<String>>;
    fn ended<'a>(&'a self, tx: &'a mut W, task: &'a str, status: &'a str) -> Pending<'a, ()>;
    fn retention<'a>(&'a self, tx: &'a mut W, id: &'a str) -> Pending<'a, Retention>;
}
pub const DISPATCH: &str = "runtime.dispatch";
pub const MAINTAIN: &str = "runtime.maintenance";
pub const TOOLS: &str = "runtime.tool";
pub const DAY: i64 = 86_400_000;
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(120);
pub fn failure_text(code: FailureCode) -> &'static str {
    use FailureCode::*;
    match code {
        ContextOverflow => "内容超出模型上下文长度，请缩短内容后重试。",
        AuthFailed => "模型服务鉴权失败，请检查密钥和模型权限。",
        NetworkBlocked => "模型地址指向未获允许的私有网络。",
        EndpointNotFound => "找不到模型，请检查模型名称和服务地址。",
        ModelTimeout => "服务响应超时，请稍后重试",
        DnsFailure | TlsFailure | ConnectionReset | ConnectionRefused | InvalidPort => {
            "模型连接异常"
        }
        Truncated => "模型未返回完整摘要",
        InvalidSummary => "模型返回的段落档案无效",
        SummaryTooLong => "摘要未能缩短原文",
        InvalidConfig => "模型服务地址或配置错误，请检查模型连接。",
        RateLimited => "请求太频繁，请稍后再试。",
        ServiceBusy => "模型服务暂时繁忙，请稍后再试。",
        UnknownEffect => "操作结果不确定，请核对实际结果后再继续。",
        Cancelled => "用户取消",
        _ => "模型连接异常，请稍后重试。",
    }
}
pub fn backoff(at: i64, attempts: i64) -> i64 {
    match attempts {
        1 => at.saturating_add(1_800_000),
        2 => at.saturating_add(21_600_000),
        _ => 9_007_199_254_740_991,
    }
}
pub fn range(first: &str, last: &str) -> String {
    format!("range:{first}..{last}")
}

// During integration, replace the snapshot declaration with
// pub use crate::domains as contracts; after merging G4 and G5.
pub mod contracts;

/// Offline estimate for maintenance admission. Actual trigger and foldability
/// are checked again by the runner with its fully rendered model messages.
pub fn estimate_text(text: &str) -> i64 {
    let mut sixths = 0;
    for unit in text.encode_utf16() {
        sixths += if unit <= 127 { 2 } else { 9 };
    }
    (sixths + 5) / 6
}
pub fn event_cost(event: &crate::session::v1::Event) -> crate::Result<i64> {
    use crate::session::v1::Event;
    let cost = match event {
        Event::Input { content, .. }
        | Event::Notice { content, .. }
        | Event::Assistant { content }
        | Event::Summary { content, .. } => {
            let mut total = 0;
            for part in content {
                total += match part {
                    Content::Text { text } => estimate_text(text),
                    Content::Media(_) => 2000,
                    Content::SummaryRef { .. } => 0,
                    _ => estimate_text(
                        &serde_json::to_string(part).map_err(|_| crate::CoreError::Invalid)?,
                    ),
                }
            }
            total
        }
        Event::Handover { summary, .. } => estimate_text(summary),
        Event::ToolRequest(c) => estimate_text(&Value::Object(c.arguments.clone()).to_string()),
        Event::ToolResult(r) => estimate_text(&r.result.to_string()) + 2000 * r.media.len() as i64,
        Event::Branch { .. }
        | Event::SessionStart { .. }
        | Event::Redaction { .. }
        | Event::Excerpt { .. } => 0,
    };
    Ok(cost)
}
pub fn working_budget(plan: &StartRun) -> i64 {
    let window = i64::from(plan.context_window);
    let reserve = i64::from(plan.max_output_tokens).min(21000).min(window / 4);
    let cap = (window - reserve - (window / 20).min(2048) - 2048)
        .max(1)
        .min(window * 4 / 5);
    i64::from(plan.context_budget.unwrap_or(256000))
        .max(8000)
        .min(cap)
}
