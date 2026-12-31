//! D08. Capabilities cross this boundary as references, never connection pools.
pub mod catalog;
pub mod media;
pub mod risk;
pub mod source;
use crate::{domains::conversations::Pending, ports::Call, session::v1::Snapshot};
use catalog::{Grants, Prompt};
use core_wire::{domains::models::Selection, runner::v1::*};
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
/// D06/D15 supply the saved task selection, falling back to the input or
/// bot default only when no saved selection exists. Keep credentials out
/// of this contract. The adapter receives a credential only at permit time.
pub trait TaskModels<W>: Send + Sync {
    fn task_model<'a>(
        &'a self,
        tx: &'a mut W,
        bot: &'a str,
        task: &'a str,
        selection: &'a Value,
    ) -> Pending<'a, TaskModel>;
}

pub struct TaskModel {
    /// D15's resolved, credential-free selection. Persist the exact default
    /// marker and reasoning value, even when the provider uses a fallback.
    pub selection: Selection,
    pub version: i64,
    pub api_protocol: ApiProtocol,
    pub auth_scheme: AuthScheme,
    pub image_input: bool,
    pub context_window: u32,
    pub max_output_tokens: u32,
    pub context_budget: Option<u32>,
    pub calibration: Option<f64>,
    pub calibration_trusted: bool,
}

/// Execution policy and prompt material stay with D08, separate from D15.
pub struct RunOptions {
    pub deadline: i64,
    pub tools: Vec<ToolDefinition>,
    pub policy_ref: String,
    pub system_prompt: String,
    pub volatile_prompt: String,
    pub opening_gap: Option<OpeningGap>,
    pub handover_idle_timeout_ms: Option<u64>,
    pub handover_total_timeout_ms: Option<u64>,
    pub handover_extended_timeout_ms: Option<u64>,
    pub restrict_private_network: bool,
    pub allowed_private_model_hosts: Vec<String>,
}

impl TaskModel {
    pub fn plan(self, options: RunOptions) -> crate::Result<Plan> {
        if self.selection.connection_id.trim().is_empty()
            || self.version <= 0
            || self.selection.model.trim().is_empty()
            || self.context_window == 0
            || self.max_output_tokens == 0
            || self.context_budget == Some(0)
            || self.calibration.is_some_and(|v| !v.is_finite() || v <= 0.0)
        {
            return Err(crate::CoreError::Invalid);
        }
        Ok(Plan {
            selection: self.selection.clone(),
            connection_version: self.version,
            start: StartRun {
                conversation_id: String::new(),
                task_id: None,
                mode: Mode::Answer,
                maintain_reason: None,
                task_input_ids: vec![],
                inputs: vec![],
                committed_through: 0,
                tools: options.tools,
                api_protocol: self.api_protocol,
                auth_scheme: self.auth_scheme,
                policy_ref: options.policy_ref,
                provider: self.selection.provider,
                endpoint: self.selection.endpoint,
                model: self.selection.model,
                system_prompt: options.system_prompt,
                volatile_prompt: options.volatile_prompt,
                context_window: self.context_window,
                max_output_tokens: self.max_output_tokens,
                reasoning: Some(
                    serde_json::from_value(Value::String(self.selection.reasoning))
                        .map_err(|_| crate::CoreError::Invalid)?,
                ),
                image_input: self.image_input,
                context_budget: self.context_budget,
                calibration: self.calibration,
                calibration_trusted: self.calibration_trusted,
                blocked_ranges: vec![],
                opening_gap: options.opening_gap,
                prepared_handover: None,
                compaction_state: None,
                handover_idle_timeout_ms: options.handover_idle_timeout_ms,
                handover_total_timeout_ms: options.handover_total_timeout_ms,
                handover_extended_timeout_ms: options.handover_extended_timeout_ms,
                restrict_private_network: options.restrict_private_network,
                allowed_private_model_hosts: options.allowed_private_model_hosts,
                deadline: options.deadline,
            },
        })
    }
}
pub struct Plan {
    pub start: StartRun,
    pub selection: Selection,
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
    Unavailable(&'static str),
    Execute,
    Approval,
    Reject,
}
pub enum Dispatch {
    Delivered(ToolResult),
    NotExecuted,
    Unknown,
}
/// Memory-only work. The driver invokes it only after committing the outbox.
/// Neither a connection nor a borrowed transaction can escape in the closure.
pub type Outbound = Box<dyn FnOnce(Call) -> Pending<'static, Dispatch> + Send>;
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

/// Local D16 redaction in the same write as the receipt. The registration
/// path only gets this database capability, never a dispatcher or client.
pub trait ToolResultMask<W>: Send + Sync {
    fn mask_result<'a>(
        &'a self,
        tx: &'a mut W,
        id: &'a str,
        result: &'a mut ToolResult,
    ) -> Pending<'a, ()>;
}

/// Both the read-only wake check and the locked send must authorize the
/// original operation, without turning a read into a write transaction.
pub trait ToolRecheck<W>: Send + Sync {
    fn recheck<'a>(&'a self, tx: &'a mut W, op: &'a Operation) -> Pending<'a, ()>;
}

/// W operations are short and local to the same PgWrite. Only dispatch and
/// media may perform external I/O. D16 must mask all material before commit.
pub trait Dependencies<W>: TaskModels<W> + ToolResultMask<W> + ToolRecheck<W> {
    /// Only the original live runner may receive a protected install command.
    fn pairing_command(
        &self,
        _wid: uuid::Uuid,
        _run: &Run,
        _call: &str,
        _sealed: &str,
    ) -> crate::Result<String> {
        Err(crate::CoreError::Forbidden)
    }
    fn run_options<'a>(&'a self, tx: &'a mut W, work: &'a Candidate) -> Pending<'a, RunOptions>;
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
    /// Called once the durable effect is sending, before the local operation's
    /// savepoint. Business failure must not resurrect a consumed approval.
    fn start_tool<'a>(
        &'a self,
        tx: &'a mut W,
        op: &'a Operation,
        key: &'a crate::access::EffectKey,
    ) -> Pending<'a, ()>;
    /// A local tool and its receipt are committed atomically. None means
    /// dispatch after commit. Never perform I/O from this hook.
    fn local<'a>(&'a self, _tx: &'a mut W, _op: &'a Operation) -> Pending<'a, Option<ToolResult>> {
        Box::pin(async { Ok(None) })
    }
    fn outbound<'a>(&'a self, _tx: &'a mut W, _op: &'a Operation) -> Pending<'a, Option<Outbound>> {
        Box::pin(async { Ok(None) })
    }
    fn dispatch<'a>(&'a self, op: &'a Operation, call: &'a Call) -> Pending<'a, Dispatch>;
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

pub const COMPACTION_MAX_ATTEMPTS: i32 = 4;

/// Shared foreground/background cooldown backoff (1m -> 5m -> 15m -> 60m).
pub fn shared_compaction_backoff(at: i64, attempts: i64) -> i64 {
    match attempts {
        ..=1 => at.saturating_add(60_000),
        2 => at.saturating_add(300_000),
        3 => at.saturating_add(900_000),
        _ => at.saturating_add(3_600_000),
    }
}

/// Shrinks incremental batch size after repeated failures (100% -> 75% -> 50% -> 25%).
pub fn compaction_batch_scale_pct(attempts: i64) -> i32 {
    match attempts {
        ..=0 => 100,
        1 => 75,
        2 => 50,
        _ => 25,
    }
}

pub fn shared_cooldown_target(conversation: &str, checkpoint_id: &str, strategy: &str) -> String {
    let cp = if checkpoint_id.is_empty() {
        "none"
    } else {
        checkpoint_id
    };
    let strat = if strategy.is_empty() {
        "incremental"
    } else {
        strategy
    };
    format!("shared:{conversation}|cp:{cp}|strat:{strat}")
}

pub fn failure_class(code: FailureCode) -> &'static str {
    use FailureCode::*;
    match code {
        ContextOverflow => "context_overflow",
        AuthFailed => "auth_failed",
        NetworkBlocked => "network_blocked",
        EndpointNotFound => "endpoint_not_found",
        ModelTimeout => "model_timeout",
        DnsFailure => "dns_failure",
        TlsFailure => "tls_failure",
        ConnectionReset => "connection_reset",
        ConnectionRefused => "connection_refused",
        InvalidPort => "invalid_port",
        Truncated => "truncated",
        InvalidSummary => "invalid_summary",
        SummaryTooLong => "summary_too_long",
        InvalidConfig => "invalid_config",
        RateLimited => "rate_limited",
        ServiceBusy => "service_busy",
        ProviderError => "provider_error",
        InvalidRequest => "invalid_request",
        ModelUnavailable => "model_unavailable",
        CompactionFailed => "compaction_failed",
        Cancelled => "cancelled",
        _ => "internal",
    }
}
pub fn range(first: &str, last: &str) -> String {
    format!("range:{first}..{last}")
}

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
    budget_for_limits(
        i64::from(plan.context_window),
        i64::from(plan.max_output_tokens),
        i64::from(plan.context_budget.unwrap_or(256000)),
    )
}

pub fn budget_for_limits(window: i64, max_output: i64, budget: i64) -> i64 {
    let reserve = max_output.min(21000).min(window / 4);
    let cap = (window - reserve - (window / 20).min(2048) - 2048)
        .max(1)
        .min(window * 4 / 5);
    budget.max(8000).min(cap)
}
