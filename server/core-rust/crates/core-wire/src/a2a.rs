//! Versioned unified A2A task envelope, state events, and handoff wire types.
//! Mirrors `shared/a2a-task.ts` with strict deserialization, normalization, and boundary checks.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const A2A_PROTOCOL_VERSION: u16 = 1;
pub const MAX_A2A_DEPTH: usize = 8;
pub const MAX_SAFE_JS_INT: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum A2AAgentKind {
    Bot,
    Session,
    Worker,
    ExternalBot,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum A2ATaskStatus {
    Created,
    Delegated,
    InProgress,
    Blocked,
    Delivered,
    ReviewRequested,
    Accepted,
    Failed,
    Cancelled,
}

impl A2ATaskStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Accepted | Self::Failed | Self::Cancelled)
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        use A2ATaskStatus::*;
        match self {
            Created => matches!(next, Created | Delegated | InProgress | Blocked | Failed | Cancelled),
            Delegated => matches!(
                next,
                Delegated | InProgress | Blocked | Delivered | ReviewRequested | Failed | Cancelled
            ),
            InProgress => matches!(
                next,
                InProgress | Delegated | Blocked | Delivered | ReviewRequested | Accepted | Failed | Cancelled
            ),
            Blocked => matches!(
                next,
                Blocked | InProgress | Delegated | Delivered | Accepted | Failed | Cancelled
            ),
            Delivered => matches!(
                next,
                Delivered | ReviewRequested | Accepted | InProgress | Delegated | Blocked | Failed | Cancelled
            ),
            ReviewRequested => matches!(
                next,
                ReviewRequested | Accepted | InProgress | Delegated | Blocked | Delivered | Failed | Cancelled
            ),
            Accepted | Failed | Cancelled => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum A2ATaskEventKind {
    Created,
    Accepted,
    Delegated,
    Progress,
    Blocked,
    Delivered,
    ReviewRequested,
    HandedOff,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum A2AAcceptScope {
    Intake,
    Completion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum A2APermissionMode {
    Readonly,
    Default,
    Scoped,
    Full,
}

impl A2APermissionMode {
    fn rank(self) -> u8 {
        match self {
            Self::Readonly => 0,
            Self::Default | Self::Scoped => 1,
            Self::Full => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum A2AContextKind {
    Inline,
    Memory,
    Handover,
    Transcript,
    Mail,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct A2AValidateOptions {
    /// Legacy compatibility flag for reading historical synthetic rows where `sender == receiver`.
    /// Never relaxes `A2ATaskHandoffRequest` or `HandedOff` self-participant rejection.
    pub allow_self_participant: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct A2AAgentRef {
    pub kind: A2AAgentKind,
    pub id: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null", skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
}

impl A2AAgentRef {
    pub fn identity_key(&self) -> String {
        format!("{}:{}", kind_name(self.kind), self.id.trim())
    }

    pub fn normalize_and_validate(&mut self, field: &str) -> Result<(), A2AValidationError> {
        self.id = check_single_line(&self.id, &format!("{field}.id"), 160)?;
        self.role = check_single_line(&self.role, &format!("{field}.role"), 64)?;
        if let Some(label) = &mut self.label {
            *label = check_single_line(label, &format!("{field}.label"), 120)?;
        }
        if let Some(engine) = &mut self.engine {
            let trimmed = engine.trim();
            if !matches!(trimmed, "claude" | "codex" | "agy" | "zcode" | "pi") {
                return Err(A2AValidationError::InvalidField(format!("{field}.engine")));
            }
            *engine = trimmed.to_owned();
        }
        if let Some(caps) = &mut self.capabilities {
            *caps = normalize_capabilities(caps, &format!("{field}.capabilities"))?;
        }
        if let Some(device_id) = &mut self.device_id {
            *device_id = check_single_line(device_id, &format!("{field}.deviceId"), 128)?;
        }
        if let Some(session_key) = &mut self.session_key {
            *session_key = check_single_line(session_key, &format!("{field}.sessionKey"), 256)?;
        }
        Ok(())
    }

    pub fn validate(&self, field: &str) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate(field)
    }

    pub fn validated(mut self, field: &str) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate(field)?;
        Ok(self)
    }
}

pub fn same_agent_ref(a: &A2AAgentRef, b: &A2AAgentRef) -> bool {
    a.kind == b.kind && a.id.trim() == b.id.trim()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct A2APermissionScope {
    pub mode: A2APermissionMode,
    #[serde(default, deserialize_with = "deserialize_non_null", skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_handoff: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u8>,
}

impl A2APermissionScope {
    pub fn normalize_and_validate(&mut self, field: &str) -> Result<(), A2AValidationError> {
        if let Some(caps) = &mut self.capabilities {
            *caps = normalize_capabilities(caps, &format!("{field}.capabilities"))?;
        }
        if let Some(tools) = &mut self.allowed_tools {
            *tools = normalize_allowed_tools(tools, &format!("{field}.allowedTools"))?;
        }
        if let Some(depth) = self.max_depth {
            if !(1..=MAX_A2A_DEPTH as u8).contains(&depth) {
                return Err(A2AValidationError::InvalidField(format!("{field}.maxDepth")));
            }
        }
        Ok(())
    }

    pub fn validate(&self, field: &str) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate(field)
    }

    pub fn validated(mut self, field: &str) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate(field)?;
        Ok(self)
    }
}

/// Partial permission override matching TypeScript `Partial<A2APermissionScope>`.
/// Explicit JSON `null` on any patch field is rejected so only omitted keys resolve to `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct A2APermissionPatch {
    #[serde(default, deserialize_with = "deserialize_non_null", skip_serializing_if = "Option::is_none")]
    pub mode: Option<A2APermissionMode>,
    #[serde(default, deserialize_with = "deserialize_non_null", skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null", skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null", skip_serializing_if = "Option::is_none")]
    pub allow_handoff: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null", skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u8>,
}

impl A2APermissionPatch {
    pub fn normalize_and_validate(&mut self, field: &str) -> Result<(), A2AValidationError> {
        if let Some(caps) = &mut self.capabilities {
            *caps = normalize_capabilities(caps, &format!("{field}.capabilities"))?;
        }
        if let Some(tools) = &mut self.allowed_tools {
            *tools = normalize_allowed_tools(tools, &format!("{field}.allowedTools"))?;
        }
        if let Some(depth) = self.max_depth {
            if !(1..=MAX_A2A_DEPTH as u8).contains(&depth) {
                return Err(A2AValidationError::InvalidField(format!("{field}.maxDepth")));
            }
        }
        Ok(())
    }

    pub fn validate(&self, field: &str) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate(field)
    }

    pub fn validated(mut self, field: &str) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate(field)?;
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct A2AWorkspaceRef {
    pub workspace_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
}

impl A2AWorkspaceRef {
    pub fn normalize_and_validate(&mut self, field: &str) -> Result<(), A2AValidationError> {
        self.workspace_id = check_single_line(&self.workspace_id, &format!("{field}.workspaceId"), 128)?;
        if let Some(cwd) = &mut self.cwd {
            *cwd = check_safe_path(cwd, &format!("{field}.cwd"))?;
        }
        if let Some(device_id) = &mut self.device_id {
            *device_id = check_single_line(device_id, &format!("{field}.deviceId"), 128)?;
        }
        if let Some(repo_root) = &mut self.repo_root {
            *repo_root = check_safe_path(repo_root, &format!("{field}.repoRoot"))?;
        }
        if let Some(branch) = &mut self.branch {
            *branch = check_single_line(branch, &format!("{field}.branch"), 256)?;
        }
        if let Some(base_ref) = &mut self.base_ref {
            *base_ref = check_single_line(base_ref, &format!("{field}.baseRef"), 256)?;
        }
        if let Some(conversation_id) = &mut self.conversation_id {
            *conversation_id = check_single_line(conversation_id, &format!("{field}.conversationId"), 128)?;
        }
        Ok(())
    }

    pub fn validate(&self, field: &str) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate(field)
    }

    pub fn validated(mut self, field: &str) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate(field)?;
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct A2AContextSummaryRef {
    pub kind: A2AContextKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ancestry: Option<Vec<String>>,
}

impl A2AContextSummaryRef {
    pub fn normalize_and_validate(&mut self, field: &str) -> Result<(), A2AValidationError> {
        if let Some(ref_id) = &mut self.ref_id {
            *ref_id = check_single_line(ref_id, &format!("{field}.refId"), 256)?;
        }
        if let Some(summary) = &mut self.summary {
            *summary = check_multiline(summary, &format!("{field}.summary"), 4_000)?;
        }
        if let Some(digest) = &mut self.digest {
            *digest = check_single_line(digest, &format!("{field}.digest"), 128)?;
        }
        if let Some(ancestry) = &mut self.ancestry {
            if ancestry.len() > 16 {
                return Err(A2AValidationError::InvalidField(format!("{field}.ancestry")));
            }
            for item in ancestry.iter_mut() {
                *item = check_single_line(item, &format!("{field}.ancestry"), 160)?;
            }
        }
        Ok(())
    }

    pub fn validate(&self, field: &str) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate(field)
    }

    pub fn validated(mut self, field: &str) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate(field)?;
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct A2ATaskEnvelope {
    pub protocol_version: u16,
    pub task_id: String,
    pub parent_task_id: Option<String>,
    pub root_task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub sender: A2AAgentRef,
    pub receiver: A2AAgentRef,
    pub role: String,
    pub goal: String,
    #[serde(default)]
    pub completion_criteria: Vec<String>,
    pub permissions: A2APermissionScope,
    pub workspace_ref: A2AWorkspaceRef,
    pub context_summary_ref: Option<A2AContextSummaryRef>,
    pub status: A2ATaskStatus,
    pub version: u64,
    pub idempotency_key: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl A2ATaskEnvelope {
    pub fn normalize_and_validate(&mut self) -> Result<(), A2AValidationError> {
        self.normalize_and_validate_with_options(A2AValidateOptions::default())
    }

    pub fn normalize_and_validate_with_options(
        &mut self,
        options: A2AValidateOptions,
    ) -> Result<(), A2AValidationError> {
        if self.protocol_version != A2A_PROTOCOL_VERSION {
            return Err(A2AValidationError::UnsupportedVersion(self.protocol_version));
        }
        self.task_id = check_single_line(&self.task_id, "taskId", 128)?;
        self.root_task_id = check_single_line(&self.root_task_id, "rootTaskId", 128)?;
        if let Some(parent) = &mut self.parent_task_id {
            let trimmed = check_single_line(parent, "parentTaskId", 128)?;
            if trimmed == self.task_id {
                return Err(A2AValidationError::CycleDetected);
            }
            *parent = trimmed;
        } else if self.root_task_id != self.task_id {
            return Err(A2AValidationError::InvalidField("rootTaskId".into()));
        }
        if let Some(assignment_id) = &mut self.assignment_id {
            *assignment_id = check_single_line(assignment_id, "assignmentId", 128)?;
        }
        if let Some(dispatch_id) = &mut self.dispatch_id {
            *dispatch_id = check_single_line(dispatch_id, "dispatchId", 128)?;
        }
        if let Some(run_id) = &mut self.run_id {
            *run_id = check_single_line(run_id, "runId", 128)?;
        }
        self.sender.normalize_and_validate("sender")?;
        self.receiver.normalize_and_validate("receiver")?;
        if !options.allow_self_participant
            && self.sender.kind != A2AAgentKind::System
            && same_agent_ref(&self.sender, &self.receiver)
        {
            return Err(A2AValidationError::CycleDetected);
        }
        self.role = check_single_line(&self.role, "role", 64)?;
        self.goal = check_multiline(&self.goal, "goal", 16_000)?;
        if self.completion_criteria.len() > 16 {
            return Err(A2AValidationError::InvalidField("completionCriteria".into()));
        }
        for criterion in &mut self.completion_criteria {
            *criterion = check_multiline(criterion, "completionCriteria", 500)?;
        }
        self.permissions.normalize_and_validate("permissions")?;
        self.workspace_ref.normalize_and_validate("workspaceRef")?;
        if let Some(ctx) = &mut self.context_summary_ref {
            ctx.normalize_and_validate("contextSummaryRef")?;
        }
        if !(1..=MAX_SAFE_JS_INT).contains(&self.version) {
            return Err(A2AValidationError::InvalidField("version".into()));
        }
        self.idempotency_key = check_single_line(&self.idempotency_key, "idempotencyKey", 160)?;
        check_safe_js_timestamp(self.created_at, "createdAt")?;
        check_safe_js_timestamp(self.updated_at, "updatedAt")?;
        if self.updated_at < self.created_at {
            return Err(A2AValidationError::InvalidField("updatedAt".into()));
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate()
    }

    pub fn validate_with_options(&self, options: A2AValidateOptions) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate_with_options(options)
    }

    pub fn validated(mut self) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate()?;
        Ok(self)
    }

    pub fn validated_with_options(
        mut self,
        options: A2AValidateOptions,
    ) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate_with_options(options)?;
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct A2ATaskEvent {
    pub protocol_version: u16,
    pub event_id: String,
    pub kind: A2ATaskEventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<A2AAcceptScope>,
    pub task_id: String,
    pub parent_task_id: Option<String>,
    pub root_task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub sender: A2AAgentRef,
    pub receiver: A2AAgentRef,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_status: Option<A2ATaskStatus>,
    pub to_status: A2ATaskStatus,
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    pub idempotency_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_summary_ref: Option<A2AContextSummaryRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub occurred_at: i64,
}

impl A2ATaskEvent {
    pub fn normalize_and_validate(&mut self) -> Result<(), A2AValidationError> {
        self.normalize_and_validate_with_options(A2AValidateOptions::default())
    }

    pub fn normalize_and_validate_with_options(
        &mut self,
        _options: A2AValidateOptions,
    ) -> Result<(), A2AValidationError> {
        if self.protocol_version != A2A_PROTOCOL_VERSION {
            return Err(A2AValidationError::UnsupportedVersion(self.protocol_version));
        }
        self.event_id = check_single_line(&self.event_id, "eventId", 128)?;
        if self.scope.is_some() && self.kind != A2ATaskEventKind::Accepted {
            return Err(A2AValidationError::InvalidField("scope".into()));
        }
        self.task_id = check_single_line(&self.task_id, "taskId", 128)?;
        self.root_task_id = check_single_line(&self.root_task_id, "rootTaskId", 128)?;
        if let Some(parent) = &mut self.parent_task_id {
            let trimmed = check_single_line(parent, "parentTaskId", 128)?;
            if trimmed == self.task_id {
                return Err(A2AValidationError::CycleDetected);
            }
            *parent = trimmed;
        } else if self.root_task_id != self.task_id {
            return Err(A2AValidationError::InvalidField("rootTaskId".into()));
        }
        if let Some(assignment_id) = &mut self.assignment_id {
            *assignment_id = check_single_line(assignment_id, "assignmentId", 128)?;
        }
        if let Some(dispatch_id) = &mut self.dispatch_id {
            *dispatch_id = check_single_line(dispatch_id, "dispatchId", 128)?;
        }
        if let Some(run_id) = &mut self.run_id {
            *run_id = check_single_line(run_id, "runId", 128)?;
        }
        self.sender.normalize_and_validate("sender")?;
        self.receiver.normalize_and_validate("receiver")?;
        if self.kind == A2ATaskEventKind::HandedOff && same_agent_ref(&self.sender, &self.receiver) {
            return Err(A2AValidationError::CycleDetected);
        }
        self.role = check_single_line(&self.role, "role", 64)?;
        if !valid_event_status_pair(self.kind, self.to_status, self.scope) {
            return Err(A2AValidationError::InvalidTransition);
        }
        if let Some(from) = self.from_status {
            if !from.can_transition_to(self.to_status) {
                return Err(A2AValidationError::InvalidTransition);
            }
        }
        if !(1..=MAX_SAFE_JS_INT).contains(&self.version) {
            return Err(A2AValidationError::InvalidField("version".into()));
        }
        if let Some(expected) = self.expected_version {
            if !(1..=MAX_SAFE_JS_INT).contains(&expected) {
                return Err(A2AValidationError::InvalidField("expectedVersion".into()));
            }
        }
        self.idempotency_key = check_single_line(&self.idempotency_key, "idempotencyKey", 160)?;
        if let Some(ctx) = &mut self.context_summary_ref {
            ctx.normalize_and_validate("contextSummaryRef")?;
        }
        if let Some(summary) = &mut self.summary {
            *summary = check_multiline(summary, "summary", 4_000)?;
        }
        if let Some(reason) = &mut self.reason {
            *reason = check_multiline(reason, "reason", 1_000)?;
        }
        check_safe_js_timestamp(self.occurred_at, "occurredAt")?;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate()
    }

    pub fn validate_with_options(&self, options: A2AValidateOptions) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate_with_options(options)
    }

    pub fn validated(mut self) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate()?;
        Ok(self)
    }

    pub fn validated_with_options(
        mut self,
        options: A2AValidateOptions,
    ) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate_with_options(options)?;
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct A2ATaskHandoffRequest {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u16,
    pub task_id: String,
    pub expected_version: u64,
    pub idempotency_key: String,
    pub from: A2AAgentRef,
    pub to: A2AAgentRef,
    pub target_role: String,
    pub required_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_permissions: Option<A2APermissionPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null", skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_summary_ref: Option<A2AContextSummaryRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn default_protocol_version() -> u16 {
    A2A_PROTOCOL_VERSION
}

fn deserialize_non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl A2ATaskHandoffRequest {
    pub fn normalize_and_validate(&mut self) -> Result<(), A2AValidationError> {
        if self.protocol_version != A2A_PROTOCOL_VERSION {
            return Err(A2AValidationError::UnsupportedVersion(self.protocol_version));
        }
        self.task_id = check_single_line(&self.task_id, "taskId", 128)?;
        if !(1..=MAX_SAFE_JS_INT).contains(&self.expected_version) {
            return Err(A2AValidationError::InvalidField("expectedVersion".into()));
        }
        self.idempotency_key = check_single_line(&self.idempotency_key, "idempotencyKey", 160)?;
        self.from.normalize_and_validate("from")?;
        self.to.normalize_and_validate("to")?;
        if same_agent_ref(&self.from, &self.to) {
            return Err(A2AValidationError::CycleDetected);
        }
        self.target_role = check_single_line(&self.target_role, "targetRole", 64)?;
        self.required_capabilities = normalize_capabilities(&self.required_capabilities, "requiredCapabilities")?;
        if let Some(perms) = &mut self.required_permissions {
            perms.normalize_and_validate("requiredPermissions")?;
        }
        if let Some(goal) = &mut self.goal {
            *goal = check_multiline(goal, "goal", 16_000)?;
        }
        if let Some(criteria) = &mut self.completion_criteria {
            if criteria.len() > 16 {
                return Err(A2AValidationError::InvalidField("completionCriteria".into()));
            }
            for criterion in criteria.iter_mut() {
                *criterion = check_multiline(criterion, "completionCriteria", 500)?;
            }
        }
        if let Some(ctx) = &mut self.context_summary_ref {
            ctx.normalize_and_validate("contextSummaryRef")?;
        }
        if let Some(reason) = &mut self.reason {
            *reason = check_multiline(reason, "reason", 1_000)?;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), A2AValidationError> {
        self.clone().normalize_and_validate()
    }

    pub fn validated(mut self) -> Result<Self, A2AValidationError> {
        self.normalize_and_validate()?;
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum A2AValidationError {
    UnsupportedVersion(u16),
    InvalidField(String),
    InvalidPath(String),
    CycleDetected,
    DepthExceeded,
    PermissionMismatch(String),
    InvalidTransition,
}

pub fn check_permission_compatibility(
    current: &A2APermissionScope,
    required_capabilities: &[String],
    required_permissions: Option<&A2APermissionPatch>,
    target: &A2AAgentRef,
    target_role: &str,
    target_permissions: Option<&A2APermissionScope>,
) -> Result<(), A2AValidationError> {
    if current.allow_handoff == Some(false) {
        return Err(A2AValidationError::PermissionMismatch("allowHandoff=false".into()));
    }
    let effective_mode = target_permissions
        .map(|p| p.mode)
        .or_else(|| required_permissions.and_then(|p| p.mode))
        .unwrap_or(current.mode);
    if effective_mode.rank() > current.mode.rank() {
        return Err(A2AValidationError::PermissionMismatch("privilege escalation".into()));
    }
    if let Some(req_mode) = required_permissions.and_then(|p| p.mode) {
        if effective_mode.rank() < req_mode.rank() {
            return Err(A2AValidationError::PermissionMismatch("insufficient mode".into()));
        }
    }
    let norm_tool_set = |tools: &[String]| -> BTreeSet<String> {
        tools
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    };
    if current.mode == A2APermissionMode::Scoped && current.allowed_tools.is_none() {
        return Err(A2AValidationError::PermissionMismatch(
            "scoped currentPermissions missing allowedTools".into(),
        ));
    }
    if target_permissions.is_some_and(|p| p.mode == A2APermissionMode::Scoped && p.allowed_tools.is_none()) {
        return Err(A2AValidationError::PermissionMismatch(
            "scoped targetPermissions missing allowedTools".into(),
        ));
    }
    if current.mode == A2APermissionMode::Scoped
        && target_permissions.is_some_and(|p| p.mode == A2APermissionMode::Scoped)
    {
        if let (Some(curr_tools), Some(target_tools)) =
            (&current.allowed_tools, target_permissions.and_then(|p| p.allowed_tools.as_ref()))
        {
            let allowed = norm_tool_set(curr_tools);
            for tool in target_tools {
                let tool_name = tool.trim();
                if tool_name.is_empty() || !allowed.contains(tool_name) {
                    return Err(A2AValidationError::PermissionMismatch(format!(
                        "disallowed tool: {tool_name}"
                    )));
                }
            }
        }
    }
    if let Some(req_tools) = required_permissions.and_then(|p| p.allowed_tools.as_ref()) {
        let req_list: Vec<&str> = req_tools.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        if !req_list.is_empty() && current.mode != A2APermissionMode::Full {
            let curr_tools = current.allowed_tools.as_deref().ok_or_else(|| {
                A2AValidationError::PermissionMismatch(
                    "non-full currentPermissions missing allowedTools".into(),
                )
            })?;
            let curr_set = norm_tool_set(curr_tools);
            if curr_set.is_empty() {
                return Err(A2AValidationError::PermissionMismatch(
                    "non-full currentPermissions missing allowedTools".into(),
                ));
            }
            for tool in &req_list {
                if !curr_set.contains(*tool) {
                    return Err(A2AValidationError::PermissionMismatch(format!(
                        "current missing tool: {tool}"
                    )));
                }
            }
        }
        if !req_list.is_empty() && effective_mode != A2APermissionMode::Full {
            let granted = target_permissions
                .and_then(|p| p.allowed_tools.as_ref())
                .or(current.allowed_tools.as_ref())
                .ok_or_else(|| {
                    A2AValidationError::PermissionMismatch(
                        "non-full target missing allowedTools".into(),
                    )
                })?;
            let granted_set = norm_tool_set(granted);
            if granted_set.is_empty() {
                return Err(A2AValidationError::PermissionMismatch(
                    "non-full target missing allowedTools".into(),
                ));
            }
            for tool in &req_list {
                if !granted_set.contains(*tool) {
                    return Err(A2AValidationError::PermissionMismatch(format!(
                        "missing tool: {tool}"
                    )));
                }
            }
        }
    }

    let norm_target_role = check_single_line(target_role, "targetRole", 64)?;
    let norm_agent_role = check_single_line(&target.role, "target.role", 64)?;
    let mut caps: BTreeSet<String> = match target.capabilities.as_deref() {
        Some(items) => normalize_capabilities(items, "target.capabilities")?.into_iter().collect(),
        None => match target_permissions.and_then(|p| p.capabilities.as_deref()) {
            Some(items) => normalize_capabilities(items, "targetPermissions.capabilities")?.into_iter().collect(),
            None => derive_role_capabilities(&norm_agent_role, effective_mode),
        },
    };
    if norm_agent_role != norm_target_role {
        let role_specific: Vec<String> = derive_role_capabilities(&norm_target_role, effective_mode)
            .into_iter()
            .filter(|cap| !cap.starts_with("workspace:"))
            .collect();
        let has_explicit_role_match = !caps.is_empty()
            && !role_specific.is_empty()
            && role_specific.iter().all(|cap| caps.contains(cap));
        if !has_explicit_role_match {
            return Err(A2AValidationError::PermissionMismatch("targetRole mismatch".into()));
        }
    }
    if effective_mode == A2APermissionMode::Readonly {
        for cap in ["workspace:write", "workspace:exec", "write", "edit", "exec"] {
            caps.remove(cap);
        }
    }
    let norm_req_caps = normalize_capabilities(required_capabilities, "requiredCapabilities")?;
    let norm_perm_caps = match required_permissions.and_then(|p| p.capabilities.as_deref()) {
        Some(items) => normalize_capabilities(items, "requiredPermissions.capabilities")?,
        None => Vec::new(),
    };
    for cap in norm_req_caps.into_iter().chain(norm_perm_caps) {
        if effective_mode == A2APermissionMode::Readonly
            && matches!(cap.as_str(), "workspace:write" | "workspace:exec" | "write" | "edit" | "exec")
        {
            return Err(A2AValidationError::PermissionMismatch(cap));
        }
        if !caps.contains(&cap) {
            return Err(A2AValidationError::PermissionMismatch(cap));
        }
    }
    Ok(())
}

pub fn detect_delegation_cycle(
    ancestry: &[String],
    from: &A2AAgentRef,
    to: &A2AAgentRef,
    max_depth: usize,
) -> Result<Vec<String>, A2AValidationError> {
    let from_id = check_single_line(&from.id, "from.id", 160)?;
    let to_id = check_single_line(&to.id, "to.id", 160)?;
    if from.kind == to.kind && from_id == to_id {
        return Err(A2AValidationError::CycleDetected);
    }
    let mut norm_ancestry = Vec::with_capacity(ancestry.len());
    for item in ancestry {
        let trimmed = item.trim();
        if !trimmed.is_empty() {
            norm_ancestry.push(check_single_line(trimmed, "ancestry", 160)?);
        }
    }
    let from_key = format!("{}:{}", kind_name(from.kind), from_id);
    let to_key = format!("{}:{}", kind_name(to.kind), to_id);
    if norm_ancestry.iter().any(|item| item == &to_key || item == &to_id) {
        return Err(A2AValidationError::CycleDetected);
    }
    if !norm_ancestry.iter().any(|item| item == &from_key) {
        norm_ancestry.push(from_key);
    }
    if norm_ancestry.len() > max_depth {
        return Err(A2AValidationError::DepthExceeded);
    }
    Ok(norm_ancestry)
}

fn derive_role_capabilities(role: &str, mode: A2APermissionMode) -> BTreeSet<String> {
    let mut caps = BTreeSet::from(["workspace:read".to_owned()]);
    if matches!(mode, A2APermissionMode::Default | A2APermissionMode::Full) {
        caps.insert("workspace:write".to_owned());
    }
    if mode == A2APermissionMode::Full {
        caps.insert("workspace:exec".to_owned());
    }
    let lower = role.trim().to_lowercase();
    if ["把关", "主控", "lead", "orchestrat", "coordinator"]
        .iter()
        .any(|kw| role.contains(kw) || lower.contains(kw))
    {
        caps.insert("orchestrate".to_owned());
        caps.insert("handoff".to_owned());
        caps.insert("review".to_owned());
    }
    if ["审查", "评审", "复核", "review"]
        .iter()
        .any(|kw| role.contains(kw) || lower.contains(kw))
    {
        caps.insert("review".to_owned());
    }
    if ["实现", "执行", "worker", "implement", "execut"]
        .iter()
        .any(|kw| role.contains(kw) || lower.contains(kw))
    {
        caps.insert("execute".to_owned());
    }
    caps
}

fn valid_event_status_pair(
    kind: A2ATaskEventKind,
    to_status: A2ATaskStatus,
    scope: Option<A2AAcceptScope>,
) -> bool {
    use A2ATaskEventKind::*;
    match kind {
        Created => to_status == A2ATaskStatus::Created,
        Delegated => to_status == A2ATaskStatus::Delegated,
        Accepted => match scope {
            Some(A2AAcceptScope::Intake) => to_status == A2ATaskStatus::InProgress,
            Some(A2AAcceptScope::Completion) => to_status == A2ATaskStatus::Accepted,
            None => matches!(to_status, A2ATaskStatus::InProgress | A2ATaskStatus::Accepted),
        },
        Progress => to_status == A2ATaskStatus::InProgress,
        Blocked => to_status == A2ATaskStatus::Blocked,
        Delivered => to_status == A2ATaskStatus::Delivered,
        ReviewRequested => to_status == A2ATaskStatus::ReviewRequested,
        HandedOff => matches!(to_status, A2ATaskStatus::Delegated | A2ATaskStatus::InProgress),
        Failed => to_status == A2ATaskStatus::Failed,
        Cancelled => to_status == A2ATaskStatus::Cancelled,
    }
}

fn kind_name(kind: A2AAgentKind) -> &'static str {
    match kind {
        A2AAgentKind::Bot => "bot",
        A2AAgentKind::Session => "session",
        A2AAgentKind::Worker => "worker",
        A2AAgentKind::ExternalBot => "external_bot",
        A2AAgentKind::System => "system",
    }
}

fn check_safe_js_timestamp(value: i64, field: &str) -> Result<(), A2AValidationError> {
    if value < 0 || (value as u64) > MAX_SAFE_JS_INT {
        return Err(A2AValidationError::InvalidField(field.to_owned()));
    }
    Ok(())
}

fn check_single_line(value: &str, field: &str, max: usize) -> Result<String, A2AValidationError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{0085}' | '\u{2028}' | '\u{2029}'))
    {
        return Err(A2AValidationError::InvalidField(field.to_owned()));
    }
    Ok(trimmed.to_owned())
}

fn check_multiline(value: &str, field: &str, max: usize) -> Result<String, A2AValidationError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max
        || trimmed
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(A2AValidationError::InvalidField(field.to_owned()));
    }
    Ok(trimmed.to_owned())
}

fn check_safe_path(path: &str, field: &str) -> Result<String, A2AValidationError> {
    let trimmed = check_single_line(path, field, 4_096)?;
    let is_windows = trimmed.as_bytes().get(1) == Some(&b':')
        && trimmed.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && matches!(trimmed.as_bytes().get(2), Some(b'/' | b'\\'))
        || trimmed.starts_with("\\\\");
    let has_dot = if is_windows {
        trimmed.split(['/', '\\']).any(|s| s == "." || s == "..")
    } else {
        trimmed.split('/').any(|s| s == "." || s == "..")
    };
    if has_dot {
        return Err(A2AValidationError::InvalidPath(field.to_owned()));
    }
    Ok(trimmed)
}

fn normalize_capabilities(items: &[String], field: &str) -> Result<Vec<String>, A2AValidationError> {
    if items.len() > 32 {
        return Err(A2AValidationError::InvalidField(field.to_owned()));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let token = check_single_line(item, field, 64)?.to_ascii_lowercase();
        let valid = token.as_bytes().first().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && token
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b':' | b'_' | b'.' | b'-'));
        if !valid {
            return Err(A2AValidationError::InvalidField(field.to_owned()));
        }
        if seen.insert(token.clone()) {
            out.push(token);
        }
    }
    Ok(out)
}

fn normalize_allowed_tools(items: &[String], field: &str) -> Result<Vec<String>, A2AValidationError> {
    if items.len() > 128 {
        return Err(A2AValidationError::InvalidField(field.to_owned()));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let tool = check_single_line(item, field, 128)?;
        if seen.insert(tool.clone()) {
            out.push(tool);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agent(kind: A2AAgentKind, id: &str, role: &str, engine: Option<&str>) -> A2AAgentRef {
        A2AAgentRef {
            kind,
            id: id.into(),
            role: role.into(),
            label: None,
            engine: engine.map(str::to_owned),
            capabilities: Some(vec!["orchestrate".into(), "handoff".into(), "workspace:read".into()]),
            device_id: None,
            session_key: None,
        }
    }

    fn base_envelope(sender: A2AAgentRef, receiver: A2AAgentRef) -> A2ATaskEnvelope {
        A2ATaskEnvelope {
            protocol_version: 1,
            task_id: "t1".into(),
            parent_task_id: Some("t0".into()),
            root_task_id: "t0".into(),
            assignment_id: Some("a1".into()),
            dispatch_id: None,
            run_id: Some("run1".into()),
            sender,
            receiver,
            role: "把关".into(),
            goal: "实现切片".into(),
            completion_criteria: vec!["typecheck pass".into()],
            permissions: A2APermissionScope {
                mode: A2APermissionMode::Full,
                capabilities: Some(vec!["orchestrate".into()]),
                allowed_tools: None,
                allow_handoff: Some(true),
                max_depth: Some(4),
            },
            workspace_ref: A2AWorkspaceRef {
                workspace_id: "personal".into(),
                cwd: Some("/repo/app".into()),
                device_id: Some("dev".into()),
                repo_root: None,
                branch: Some("feat/a2a".into()),
                base_ref: None,
                conversation_id: None,
            },
            context_summary_ref: Some(A2AContextSummaryRef {
                kind: A2AContextKind::Handover,
                ref_id: Some("h1".into()),
                summary: Some("context".into()),
                digest: None,
                ancestry: Some(vec!["bot:bot-a".into()]),
            }),
            status: A2ATaskStatus::Delegated,
            version: 1,
            idempotency_key: "idem-1".into(),
            created_at: 100,
            updated_at: 100,
        }
    }

    #[test]
    fn validates_envelope_and_rejects_unknown_fields_and_bad_paths() {
        let env = base_envelope(
            agent(A2AAgentKind::Bot, "bot-a", "orchestrator", None),
            agent(A2AAgentKind::Session, "dev:codex:1", "把关", Some("codex")),
        );
        assert!(env.validate().is_ok());

        let unknown: Result<A2ATaskEnvelope, _> = serde_json::from_value(json!({
            "protocolVersion": 1,
            "taskId": "t1",
            "parentTaskId": null,
            "rootTaskId": "t1",
            "sender": { "kind": "bot", "id": "b1", "role": "lead" },
            "receiver": { "kind": "worker", "id": "w1", "role": "worker" },
            "role": "worker",
            "goal": "g",
            "permissions": { "mode": "default" },
            "workspaceRef": { "workspaceId": "personal" },
            "contextSummaryRef": null,
            "status": "created",
            "version": 1,
            "idempotencyKey": "k",
            "createdAt": 1,
            "updatedAt": 1,
            "extraUnexpected": true
        }));
        assert!(unknown.is_err());

        let mut bad_path = env.clone();
        bad_path.workspace_ref.cwd = Some("/repo/../secret".into());
        assert!(matches!(bad_path.validate(), Err(A2AValidationError::InvalidPath(_))));

        let mut bad_ver = env;
        bad_ver.protocol_version = 99;
        assert!(matches!(bad_ver.validate(), Err(A2AValidationError::UnsupportedVersion(99))));
    }

    #[test]
    fn deserializes_partial_required_permissions_matching_typescript() {
        let req = serde_json::from_value::<A2ATaskHandoffRequest>(json!({
            "taskId": "task-1",
            "expectedVersion": 1,
            "idempotencyKey": "handoff-partial-1",
            "from": { "kind": "session", "id": "dev1:codex:lead", "role": "把关" },
            "to": { "kind": "session", "id": "dev2:agy:lead", "role": "把关" },
            "targetRole": "把关",
            "requiredCapabilities": ["  ORCHESTRATE ", "workspace:read", "orchestrate"],
            "requiredPermissions": {
                "capabilities": [" HANDOFF ", "handoff"],
                "allowedTools": [" bash ", "bash"],
                "allowHandoff": false,
                "maxDepth": 4
            }
        }))
        .expect("partial requiredPermissions without mode should deserialize")
        .validated()
        .expect("partial requiredPermissions without mode should normalize and validate");
        assert_eq!(
            req.required_capabilities,
            vec!["orchestrate".to_owned(), "workspace:read".to_owned()]
        );
        let patch = req.required_permissions.as_ref().expect("patch present");
        assert_eq!(patch.mode, None);
        assert_eq!(patch.capabilities, Some(vec!["handoff".to_owned()]));
        assert_eq!(patch.allowed_tools, Some(vec!["bash".to_owned()]));
        assert_eq!(patch.allow_handoff, Some(false));
        assert_eq!(patch.max_depth, Some(4));

        let serialized = serde_json::to_value(patch).expect("serialize patch");
        assert!(serialized.get("mode").is_none());

        let empty_patch_req = serde_json::from_value::<A2ATaskHandoffRequest>(json!({
            "taskId": "task-2",
            "expectedVersion": 1,
            "idempotencyKey": "handoff-partial-empty",
            "from": { "kind": "session", "id": "dev1:codex:lead", "role": "把关" },
            "to": { "kind": "session", "id": "dev2:agy:lead", "role": "把关" },
            "targetRole": "把关",
            "requiredCapabilities": ["orchestrate"],
            "requiredPermissions": {}
        }))
        .expect("empty partial requiredPermissions should deserialize")
        .validated()
        .expect("empty partial requiredPermissions should validate");
        assert_eq!(empty_patch_req.required_permissions, Some(A2APermissionPatch::default()));

        let unknown_patch_key: Result<A2ATaskHandoffRequest, _> = serde_json::from_value(json!({
            "taskId": "task-3",
            "expectedVersion": 1,
            "idempotencyKey": "handoff-partial-bad",
            "from": { "kind": "session", "id": "dev1:codex:lead", "role": "把关" },
            "to": { "kind": "session", "id": "dev2:agy:lead", "role": "把关" },
            "targetRole": "把关",
            "requiredCapabilities": ["orchestrate"],
            "requiredPermissions": { "unknownField": true }
        }));
        assert!(unknown_patch_key.is_err());
    }

    #[test]
    fn aligns_allow_self_participant_without_opening_self_handoff() {
        let self_agent = agent(A2AAgentKind::Bot, "bot-a", "把关", None);
        let env = base_envelope(self_agent.clone(), self_agent.clone());
        assert!(matches!(env.validate(), Err(A2AValidationError::CycleDetected)));
        assert!(
            env.validate_with_options(A2AValidateOptions {
                allow_self_participant: true,
            })
            .is_ok()
        );

        let handoff = A2ATaskHandoffRequest {
            protocol_version: 1,
            task_id: "t1".into(),
            expected_version: 1,
            idempotency_key: "self-handoff".into(),
            from: self_agent.clone(),
            to: agent(A2AAgentKind::Bot, " bot-a ", "把关", None),
            target_role: "把关".into(),
            required_capabilities: vec!["orchestrate".into()],
            required_permissions: None,
            goal: None,
            completion_criteria: None,
            context_summary_ref: None,
            reason: None,
        };
        assert!(matches!(handoff.validate(), Err(A2AValidationError::CycleDetected)));

        let self_handoff_event = A2ATaskEvent {
            protocol_version: 1,
            event_id: "ev-self".into(),
            kind: A2ATaskEventKind::HandedOff,
            scope: None,
            task_id: "t1".into(),
            parent_task_id: None,
            root_task_id: "t1".into(),
            assignment_id: None,
            dispatch_id: None,
            run_id: None,
            sender: self_agent,
            receiver: agent(A2AAgentKind::Bot, " bot-a ", "把关", None),
            role: "把关".into(),
            from_status: Some(A2ATaskStatus::InProgress),
            to_status: A2ATaskStatus::Delegated,
            version: 2,
            expected_version: Some(1),
            idempotency_key: "ev-self".into(),
            context_summary_ref: None,
            summary: None,
            reason: None,
            occurred_at: 100,
        };
        assert!(matches!(
            self_handoff_event.validate_with_options(A2AValidateOptions {
                allow_self_participant: true,
            }),
            Err(A2AValidationError::CycleDetected)
        ));

        let mut progress_event = self_handoff_event;
        progress_event.kind = A2ATaskEventKind::Progress;
        progress_event.to_status = A2ATaskStatus::InProgress;
        assert!(
            progress_event
                .validate_with_options(A2AValidateOptions {
                    allow_self_participant: true,
                })
                .is_ok()
        );
    }

    #[test]
    fn enforces_trimmed_cycle_safe_integer_bounds_and_capability_normalization() {
        assert_eq!(check_single_line(" lead ", "id", 64), Ok("lead".to_owned()));
        let trimmed_ref = agent(A2AAgentKind::Session, " lead ", " 把关 ", None)
            .validated("agent")
            .expect("agent ref normalizes");
        assert_eq!(trimmed_ref.id, "lead");
        assert_eq!(trimmed_ref.role, "把关");
        assert_eq!(trimmed_ref.identity_key(), "session:lead");

        let mut padded = base_envelope(
            agent(A2AAgentKind::Session, "lead", "把关", None),
            agent(A2AAgentKind::Session, " lead ", "把关", None),
        );
        assert!(matches!(padded.validate(), Err(A2AValidationError::CycleDetected)));

        assert!(matches!(
            detect_delegation_cycle(
                &[" session:dev:codex:lead ".into()],
                &agent(A2AAgentKind::Session, "dev:agy:lead", "把关", Some("agy")),
                &agent(A2AAgentKind::Session, " dev:codex:lead ", "把关", Some("codex")),
                4,
            ),
            Err(A2AValidationError::CycleDetected)
        ));
        assert!(matches!(
            detect_delegation_cycle(
                &[" lead ".into()],
                &agent(A2AAgentKind::Worker, "worker-a", "实现", None),
                &agent(A2AAgentKind::Session, " lead ", "把关", None),
                4,
            ),
            Err(A2AValidationError::CycleDetected)
        ));

        padded.receiver = agent(A2AAgentKind::Session, " next-lead ", " 把关 ", None);
        padded.permissions.capabilities =
            Some(vec![" ORCHESTRATE ".into(), "orchestrate".into(), "Handoff".into()]);
        padded.version = MAX_SAFE_JS_INT;
        padded.created_at = MAX_SAFE_JS_INT as i64;
        padded.updated_at = MAX_SAFE_JS_INT as i64;
        let normalized_env = padded.clone().validated().expect("max safe int boundary valid");
        assert_eq!(normalized_env.receiver.id, "next-lead");
        assert_eq!(
            normalized_env.permissions.capabilities,
            Some(vec!["orchestrate".to_owned(), "handoff".to_owned()])
        );

        let mut overflow_ver = padded.clone();
        overflow_ver.version = MAX_SAFE_JS_INT + 1;
        assert!(matches!(
            overflow_ver.validate(),
            Err(A2AValidationError::InvalidField(_))
        ));

        let mut zero_ver = padded.clone();
        zero_ver.version = 0;
        assert!(matches!(
            zero_ver.validate(),
            Err(A2AValidationError::InvalidField(_))
        ));

        let mut overflow_ts = padded.clone();
        overflow_ts.updated_at = (MAX_SAFE_JS_INT + 1) as i64;
        assert!(matches!(
            overflow_ts.validate(),
            Err(A2AValidationError::InvalidField(_))
        ));

        let mut negative_ts = padded;
        negative_ts.created_at = -1;
        assert!(matches!(
            negative_ts.validate(),
            Err(A2AValidationError::InvalidField(_))
        ));

        let safe_event = A2ATaskEvent {
            protocol_version: 1,
            event_id: "ev-safe".into(),
            kind: A2ATaskEventKind::Progress,
            scope: None,
            task_id: "t1".into(),
            parent_task_id: None,
            root_task_id: "t1".into(),
            assignment_id: None,
            dispatch_id: None,
            run_id: None,
            sender: agent(A2AAgentKind::Worker, " w1 ", "实现", None),
            receiver: agent(A2AAgentKind::Session, " lead ", "把关", None),
            role: "把关".into(),
            from_status: Some(A2ATaskStatus::InProgress),
            to_status: A2ATaskStatus::InProgress,
            version: MAX_SAFE_JS_INT,
            expected_version: Some(MAX_SAFE_JS_INT),
            idempotency_key: "ev-safe-key".into(),
            context_summary_ref: None,
            summary: None,
            reason: None,
            occurred_at: MAX_SAFE_JS_INT as i64,
        };
        assert!(safe_event.validate().is_ok());

        let mut bad_expected = safe_event.clone();
        bad_expected.expected_version = Some(MAX_SAFE_JS_INT + 1);
        assert!(matches!(
            bad_expected.validate(),
            Err(A2AValidationError::InvalidField(_))
        ));

        let mut bad_occurred = safe_event;
        bad_occurred.occurred_at = (MAX_SAFE_JS_INT + 1) as i64;
        assert!(matches!(
            bad_occurred.validate(),
            Err(A2AValidationError::InvalidField(_))
        ));

        let mut bad_handoff_ver = A2ATaskHandoffRequest {
            protocol_version: 1,
            task_id: "t1".into(),
            expected_version: MAX_SAFE_JS_INT + 1,
            idempotency_key: "h-safe-key".into(),
            from: agent(A2AAgentKind::Session, "lead-1", "把关", None),
            to: agent(A2AAgentKind::Session, "lead-2", "把关", None),
            target_role: "把关".into(),
            required_capabilities: vec!["orchestrate".into()],
            required_permissions: None,
            goal: None,
            completion_criteria: None,
            context_summary_ref: None,
            reason: None,
        };
        assert!(matches!(
            bad_handoff_ver.validate(),
            Err(A2AValidationError::InvalidField(_))
        ));
        bad_handoff_ver.expected_version = MAX_SAFE_JS_INT;
        assert!(bad_handoff_ver.validate().is_ok());

        let current_perms = A2APermissionScope {
            mode: A2APermissionMode::Default,
            capabilities: None,
            allowed_tools: None,
            allow_handoff: Some(true),
            max_depth: None,
        };
        let target = A2AAgentRef {
            kind: A2AAgentKind::Worker,
            id: "w-1".into(),
            role: "实现".into(),
            label: None,
            engine: Some("agy".into()),
            capabilities: Some(vec!["  Workspace:Read ".into(), "WORKSPACE:WRITE".into(), "execute".into()]),
            device_id: None,
            session_key: None,
        };
        assert!(
            check_permission_compatibility(
                &current_perms,
                &[" WORKSPACE:READ ".into(), "workspace:write".into()],
                None,
                &target,
                " 实现 ",
                None,
            )
            .is_ok()
        );
        let target_from_perm_caps = A2AAgentRef {
            kind: A2AAgentKind::Session,
            id: "dev:codex:reviewer".into(),
            role: "reviewer".into(),
            label: None,
            engine: Some("codex".into()),
            capabilities: None,
            device_id: None,
            session_key: None,
        };
        let grant_via_perm_scope = A2APermissionScope {
            mode: A2APermissionMode::Default,
            capabilities: Some(vec![" ORCHESTRATE ".into(), "Handoff".into(), "Review".into(), "orchestrate".into()]),
            allowed_tools: None,
            allow_handoff: Some(true),
            max_depth: None,
        };
        assert!(
            check_permission_compatibility(
                &current_perms,
                &["ORCHESTRATE".into()],
                None,
                &target_from_perm_caps,
                "把关",
                Some(&grant_via_perm_scope),
            )
            .is_ok()
        );
        let readonly_perms = A2APermissionScope {
            mode: A2APermissionMode::Readonly,
            capabilities: Some(vec!["workspace:read".into()]),
            allowed_tools: None,
            allow_handoff: Some(true),
            max_depth: None,
        };
        let ro_target = agent(A2AAgentKind::Session, "dev:codex:lead", "把关", Some("codex"));
        assert!(matches!(
            check_permission_compatibility(
                &current_perms,
                &["workspace:write".into()],
                None,
                &ro_target,
                "把关",
                Some(&readonly_perms),
            ),
            Err(A2AValidationError::PermissionMismatch(_))
        ));

        assert!(!A2ATaskStatus::Accepted.can_transition_to(A2ATaskStatus::Delivered));
        assert!(A2ATaskStatus::Delegated.can_transition_to(A2ATaskStatus::ReviewRequested));
        assert!(A2ATaskStatus::Blocked.can_transition_to(A2ATaskStatus::Accepted));
    }

    #[test]
    fn rejects_explicit_nulls_matching_typescript_parser() {
        // 1. A2AAgentRef.capabilities: null and A2APermissionScope.capabilities: null must be rejected;
        // omitted capabilities must deserialize to None.
        let agent_omitted_caps = serde_json::from_value::<A2AAgentRef>(json!({
            "kind": "bot",
            "id": "bot-a",
            "role": "把关"
        }))
        .expect("omitted A2AAgentRef.capabilities should deserialize");
        assert_eq!(agent_omitted_caps.capabilities, None);

        let agent_null_caps: Result<A2AAgentRef, _> = serde_json::from_value(json!({
            "kind": "bot",
            "id": "bot-a",
            "role": "把关",
            "capabilities": null
        }));
        assert!(agent_null_caps.is_err());

        let scope_omitted_caps = serde_json::from_value::<A2APermissionScope>(json!({
            "mode": "default"
        }))
        .expect("omitted A2APermissionScope.capabilities should deserialize");
        assert_eq!(scope_omitted_caps.capabilities, None);

        let scope_null_caps: Result<A2APermissionScope, _> = serde_json::from_value(json!({
            "mode": "default",
            "capabilities": null
        }));
        assert!(scope_null_caps.is_err());

        // 2. A2APermissionPatch explicit null fields must be rejected, while partial/omitted fields
        // remain None and deny_unknown_fields remains enforced.
        for key in ["mode", "capabilities", "allowedTools", "allowHandoff", "maxDepth"] {
            let mut patch_obj = serde_json::Map::new();
            patch_obj.insert(key.to_owned(), serde_json::Value::Null);
            let res: Result<A2APermissionPatch, _> =
                serde_json::from_value(serde_json::Value::Object(patch_obj));
            assert!(res.is_err(), "A2APermissionPatch.{key}: null must be rejected");
        }

        let partial_patch = serde_json::from_value::<A2APermissionPatch>(json!({
            "mode": "scoped"
        }))
        .expect("partial A2APermissionPatch should deserialize");
        assert_eq!(partial_patch.mode, Some(A2APermissionMode::Scoped));
        assert_eq!(partial_patch.capabilities, None);
        assert_eq!(partial_patch.allowed_tools, None);
        assert_eq!(partial_patch.allow_handoff, None);
        assert_eq!(partial_patch.max_depth, None);

        let unknown_patch: Result<A2APermissionPatch, _> = serde_json::from_value(json!({
            "unknownField": true
        }));
        assert!(unknown_patch.is_err());

        let handoff_null_patch_field: Result<A2ATaskHandoffRequest, _> = serde_json::from_value(json!({
            "taskId": "task-null-patch",
            "expectedVersion": 1,
            "idempotencyKey": "handoff-null-patch",
            "from": { "kind": "session", "id": "dev1:codex:lead", "role": "把关" },
            "to": { "kind": "session", "id": "dev2:agy:lead", "role": "把关" },
            "targetRole": "把关",
            "requiredCapabilities": ["orchestrate"],
            "requiredPermissions": { "mode": null }
        }));
        assert!(handoff_null_patch_field.is_err());

        // 3. A2ATaskHandoffRequest.completionCriteria: null must be rejected, whereas omitted is None
        let handoff_null_criteria: Result<A2ATaskHandoffRequest, _> = serde_json::from_value(json!({
            "taskId": "task-null-criteria",
            "expectedVersion": 1,
            "idempotencyKey": "handoff-null-criteria",
            "from": { "kind": "session", "id": "dev1:codex:lead", "role": "把关" },
            "to": { "kind": "session", "id": "dev2:agy:lead", "role": "把关" },
            "targetRole": "把关",
            "requiredCapabilities": ["orchestrate"],
            "completionCriteria": null
        }));
        assert!(handoff_null_criteria.is_err());

        let handoff_omitted_criteria = serde_json::from_value::<A2ATaskHandoffRequest>(json!({
            "taskId": "task-omitted-criteria",
            "expectedVersion": 1,
            "idempotencyKey": "handoff-omitted-criteria",
            "from": { "kind": "session", "id": "dev1:codex:lead", "role": "把关" },
            "to": { "kind": "session", "id": "dev2:agy:lead", "role": "把关" },
            "targetRole": "把关",
            "requiredCapabilities": ["orchestrate"]
        }))
        .expect("omitted completionCriteria should deserialize")
        .validated()
        .expect("omitted completionCriteria should validate");
        assert_eq!(handoff_omitted_criteria.completion_criteria, None);
    }

    #[test]
    fn fail_closed_on_missing_allowed_tools_in_non_full_modes() {
        let ro_target = agent(A2AAgentKind::Session, "dev:codex:ro", "审查", Some("codex"));
        let ro_perms = A2APermissionScope {
            mode: A2APermissionMode::Readonly,
            capabilities: Some(vec!["workspace:read".into()]),
            allowed_tools: Some(vec!["memory.read".into()]),
            allow_handoff: Some(true),
            max_depth: None,
        };
        let scoped_missing = A2APermissionScope {
            mode: A2APermissionMode::Scoped,
            capabilities: Some(vec!["workspace:read".into()]),
            allowed_tools: None,
            allow_handoff: Some(true),
            max_depth: None,
        };
        assert!(matches!(
            check_permission_compatibility(
                &scoped_missing,
                &["workspace:read".into()],
                None,
                &ro_target,
                "审查",
                Some(&ro_perms),
            ),
            Err(A2AValidationError::PermissionMismatch(_))
        ));

        let default_missing = A2APermissionScope {
            mode: A2APermissionMode::Default,
            capabilities: Some(vec!["workspace:read".into(), "workspace:write".into()]),
            allowed_tools: None,
            allow_handoff: Some(true),
            max_depth: None,
        };
        let target_with_tool = A2APermissionScope {
            mode: A2APermissionMode::Default,
            capabilities: Some(vec!["workspace:read".into(), "workspace:write".into()]),
            allowed_tools: Some(vec!["device.read".into()]),
            allow_handoff: Some(true),
            max_depth: None,
        };
        let req_patch = A2APermissionPatch {
            allowed_tools: Some(vec!["device.read".into()]),
            ..Default::default()
        };
        assert!(matches!(
            check_permission_compatibility(
                &default_missing,
                &["workspace:read".into()],
                Some(&req_patch),
                &ro_target,
                "审查",
                Some(&target_with_tool),
            ),
            Err(A2AValidationError::PermissionMismatch(_))
        ));
    }
}
