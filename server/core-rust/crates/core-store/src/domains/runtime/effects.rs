use super::*;
use crate::postgres::{Decision, PgTx};
use core_domain::domains::{
    attachments as files,
    runtime::{
        catalog::Origin,
        media::{
            decode_stored_tool_image, extract_tool_images, has_non_empty_images, strip_tool_images,
            strip_tool_videos, tool_image_policy,
        },
        source::Source,
    },
};

mod claims;

const OWNER: &str = "local-owner";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedToolImage {
    pub tool_name: String,
    pub result_hash: String,
}

type Expiring = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
);

pub(super) enum ResultFence<'a> {
    Denied(&'a str, i64),
    Executing(&'a str, i64),
    Reconcile(i64),
}

pub enum Reply {
    Result(ToolResult),
    Pending(PendingState),
}

pub(super) fn retryable_read(op: &Operation) -> bool {
    READ_ONLY.contains(&op.action.as_str())
        || matches!(
            op.action.as_str(),
            "agent.directory"
                | "todo.list"
                | "routine.list"
                | "attachment.read"
                | "secret.list"
                | "job.list"
        )
        || (op.action == "web.fetch"
            && op.args.get("method").is_none_or(|v| {
                v.as_str().is_some_and(|m| {
                    m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD")
                })
            }))
        || (op.action == "connector.call"
            && op.args.get("tool").is_some_and(|v| v == "feishu_read"))
        || (op.action == "device.computer"
            && core_domain::domains::devices::device_read(
                &op.action,
                op.args.get("operation").and_then(Value::as_str),
            ))
}
fn decode_status(
    status: &str,
    interrupted: bool,
) -> Result<std::result::Result<ToolOutcome, PendingState>> {
    Ok(match status {
        "awaiting_approval" => Err(PendingState::Approval),
        "ready" | "proposed" | "executing" => Err(PendingState::Executing),
        "succeeded" => Ok(ToolOutcome::Succeeded),
        "cancelled" => Ok(ToolOutcome::Cancelled),
        "rejected" => Ok(ToolOutcome::Rejected),
        "failed" if interrupted => Ok(ToolOutcome::Interrupted),
        "failed" => Ok(ToolOutcome::Failed),
        "unknown" => Ok(ToolOutcome::Unknown),
        _ => return Err(CoreError::Invalid),
    })
}

fn bound_model_result(mut result: Value) -> Value {
    // Keep full evidence in the receipt. Bound only the projection returned to the pipe.
    let text = result.to_string();
    if text.len() > 512 * 1024 {
        result = json!({"truncated":true,"excerpt":core_domain::domains::conversations::prefix(&text,64_000)});
    }
    result
}

fn decode_local(
    id: &str,
    tool_name: &str,
    status: &str,
    result: Option<String>,
    interrupted: bool,
) -> Result<Reply> {
    let outcome = match decode_status(status, interrupted)? {
        Ok(outcome) => outcome,
        Err(pending) => return Ok(Reply::Pending(pending)),
    };
    let mut result = result
        .map(|s| serde_json::from_str::<Value>(&s))
        .transpose()
        .map_err(|_| CoreError::Invalid)?
        .unwrap_or_else(|| {
            json!({"error":if status=="unknown" {failure_text(FailureCode::UnknownEffect)}else{status}})
        });
    if tool_image_policy(tool_name).is_some() {
        strip_tool_videos(&mut result);
        strip_tool_images(&mut result);
    }
    Ok(Reply::Result(ToolResult {
        call_id: id.into(),
        outcome,
        result: bound_model_result(result),
        media: Vec::new(),
    }))
}

impl<M: Send> PgTx<M> {
    /// Live attachment visibility check for an active task (parity with
    /// `compose/attachments.rs::visible_for_task`). Used on every `attachment.read`
    /// image projection and `MediaRead` chunk so deleted, unlinked, forgotten, or
    /// revoked attachments fail closed immediately.
    async fn attachment_visible_for_task(
        &mut self,
        row: &files::Record,
        bot: &str,
        task: &str,
    ) -> Result<bool> {
        if !self.attachment_task_active(task, bot).await? {
            return Ok(false);
        }
        if bot != row.file.bot_id {
            if self.todo_has_attachment(&row.file.id, Some(bot)).await? {
                return Ok(true);
            }
        } else {
            if self.todo_has_attachment(&row.file.id, None).await? {
                return Ok(true);
            }
            if let Some(message) = &row.message {
                let rows = self
                    .message_attachments(bot, std::slice::from_ref(message), true)
                    .await?;
                if rows.iter().any(|v| v.file.id == row.file.id) {
                    return Ok(true);
                }
            } else if self
                .transcript_has_attachment(bot, &row.file.id, true)
                .await?
            {
                return Ok(true);
            }
        }
        if let Some(message) = &row.message
            && self.attachment_message_forgotten(message).await?
        {
            return Ok(false);
        }
        let caller = match self.tool_caller(task).await {
            Ok(c) => c,
            Err(CoreError::Forbidden) => return Ok(false),
            Err(e) => return Err(e),
        };
        if caller.external
            || matches!(
                caller.source,
                Source::Group | Source::Unknown | Source::Finance | Source::ExternalBot
            )
        {
            return Ok(false);
        }
        let search_allowed = self.memory_tool_search_allowed(bot).await?;
        let reader = match self
            .task_memory_reader(OWNER, bot, task, search_allowed)
            .await
        {
            Ok(r) => r,
            Err(CoreError::Forbidden) => return Ok(false),
            Err(e) => return Err(e),
        };
        let public = reader.public
            || caller.public
            || caller.channel.is_some()
            || matches!(caller.source, Source::PublicTopic | Source::ChannelOther);
        let local_notes = !public
            && search_allowed
            && matches!(
                caller.source,
                Source::OwnerChat | Source::PrivateTopic | Source::Delegated | Source::Job
            )
            && self.memory_local_request(task).await?;
        Ok(self
            .memory_attachment_task_evidence(row, bot, public, search_allowed, local_notes)
            .await?
            .is_some())
    }

    /// Confirms that `task` belongs to an authorized, non-forgotten, non-revoked
    /// private owner chat with an active native-v1 owner client session (required
    /// for `device.phone` `screenshot` model images).
    async fn phone_private_task_authorized(
        &mut self,
        task: &str,
        bot: &str,
        conversation: &str,
        require_active: bool,
    ) -> Result<bool> {
        let session: Option<(String,)> = get!(
            self,
            "SELECT coalesce(t.authorized_session_id,'')
             FROM app.tasks t
             JOIN app.bots b ON (b.wid,b.id,b.workspace_id,b.owner_user_id)=(t.wid,t.bot_id,t.workspace_id,t.owner_user_id)
             JOIN app.bot_policies p ON (p.wid,p.bot_id,p.workspace_id,p.owner_user_id)=(b.wid,b.id,b.workspace_id,b.owner_user_id)
             JOIN app.conversations v ON (v.wid,v.id,v.bot_id,v.workspace_id,v.owner_user_id)=(t.wid,t.conversation_id,b.id,t.workspace_id,t.owner_user_id)
             WHERE t.wid=app.current_wid()
               AND t.id=$1 AND t.bot_id=$2 AND t.conversation_id=$3
               AND t.workspace_id='personal' AND t.owner_user_id='local-owner'
               AND (NOT $4 OR (t.ended_at IS NULL AND t.status IN ('running','awaiting_approval','queued')))
               AND b.status='active' AND v.status='open'
               AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id))
               AND NOT EXISTS(SELECT FROM app.group_conversations g WHERE (g.wid,g.conversation_id)=(v.wid,v.id))
               AND NOT EXISTS(SELECT FROM app.chat_external h WHERE h.conversation_id=v.id)
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid,f.task_id)=(t.wid,t.id))
               AND NOT EXISTS(SELECT FROM app.chat_erase_batch e WHERE e.wid=t.wid
                   AND ((e.kind='task' AND t.id=ANY(e.ids)) OR (e.kind='closed' AND t.conversation_id=ANY(e.ids))))
               AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='tasks' AND h.id=t.id) OR (h.kind='bots' AND h.id=b.id))",
            task,
            bot,
            conversation,
            require_active
        );
        let Some((session,)) = session else {
            return Ok(false);
        };
        if session.is_empty() || self.projected_version(&session).await?.is_none() {
            return Ok(false);
        }
        let caller = match self.tool_caller(task).await {
            Ok(c) => c,
            Err(CoreError::Forbidden) => return Ok(false),
            Err(e) => return Err(e),
        };
        if caller.role != Origin::Owner
            || caller.public
            || caller.external
            || caller.channel.is_some()
            || !matches!(caller.source, Source::OwnerChat | Source::PrivateTopic)
        {
            return Ok(false);
        }
        let (phone_ok, _) = bridge::client_input(self, task).await?;
        Ok(phone_ok)
    }

    /// Lightweight authorization, receipt, retention, visibility, and revocation
    /// check for model-side tool images (`device.computer`, `device.read`,
    /// `attachment.read`, `device.phone` `screenshot`). Never fetches `result_json`
    /// so chunked `MediaRead` cache hits stay O(1) while still enforcing live
    /// boundaries on every chunk.
    pub async fn authorize_tool_image(
        &mut self,
        run: &Run,
        call: &str,
        index: Option<usize>,
    ) -> Result<Option<AuthorizedToolImage>> {
        type Row = (
            String,
            String,
            String,
            String,
            String,
            String,
            bool,
            String,
            String,
            Option<String>,
        );
        let row: Option<Row> = get!(
            self,
            "SELECT c.tool_name,c.task_id,c.target_kind,c.target_id,c.argument_hash,
                    c.status,c.interrupted,c.result_hash,c.arguments_json,c.authorization_snapshot_json
             FROM app.tool_calls c
             JOIN app.bots b ON (b.wid,b.id,b.workspace_id,b.owner_user_id)=(c.wid,c.bot_id,c.workspace_id,c.owner_user_id)
             JOIN app.conversations v ON (v.wid,v.id,v.bot_id,v.workspace_id,v.owner_user_id)=(c.wid,c.conversation_id,c.bot_id,c.workspace_id,c.owner_user_id)
             WHERE c.wid=app.current_wid()
               AND c.id=$1 AND c.conversation_id=$2 AND c.bot_id=$3
               AND c.workspace_id='personal' AND c.owner_user_id='local-owner'
               AND c.retention_stage=0 AND c.result_hash IS NOT NULL
               AND b.status='active' AND v.status='open'
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=c.wid AND f.task_id=c.task_id)
               AND NOT EXISTS(SELECT FROM app.chat_erase_batch e WHERE e.wid=c.wid
                   AND ((e.kind='task' AND c.task_id=ANY(e.ids)) OR (e.kind='closed' AND c.conversation_id=ANY(e.ids))))
               AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='tasks' AND h.id=c.task_id) OR (h.kind='bots' AND h.id=c.bot_id))",
            call,
            &run.conversation,
            &run.bot
        );
        let Some((
            tool_name,
            task_id,
            target_kind,
            target_id,
            argument_hash,
            status,
            interrupted,
            result_hash,
            arguments_json,
            snapshot_json,
        )) = row
        else {
            return Ok(None);
        };
        let Some(policy) = tool_image_policy(&tool_name) else {
            return Ok(None);
        };
        if index.is_some_and(|idx| idx >= policy.max_images) {
            return Ok(None);
        }
        if !policy.allows_status(&status, interrupted) {
            return Ok(None);
        }
        if let Some(active_task) = run.task.as_deref() {
            let active_ok: bool = val!(
                self,
                "SELECT EXISTS(
                    SELECT FROM app.tasks t
                    WHERE t.wid=app.current_wid()
                      AND t.id=$1 AND t.conversation_id=$2 AND t.bot_id=$3
                      AND t.workspace_id='personal' AND t.owner_user_id='local-owner'
                      AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)
                      AND NOT EXISTS(SELECT FROM app.chat_erase_batch e WHERE e.wid=t.wid
                          AND ((e.kind='task' AND t.id=ANY(e.ids)) OR (e.kind='closed' AND t.conversation_id=ANY(e.ids))))
                      AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='tasks' AND h.id=t.id) OR (h.kind='bots' AND h.id=t.bot_id))
                )",
                active_task,
                &run.conversation,
                &run.bot
            );
            if !active_ok {
                return Ok(None);
            }
        }
        let authorized = match tool_name.as_str() {
            "device.computer" => {
                target_kind == "device"
                    && val!(
                        self,
                        "SELECT EXISTS(
                            SELECT FROM app.device_calls dc
                            JOIN app.device_dispatch dd ON (dd.wid,dd.id)=(dc.wid,dc.id)
                            JOIN app.devices d ON (d.wid,d.id)=(dc.wid,dc.device_id)
                            JOIN app.device_local_grants g ON (g.wid,g.device_id)=(d.wid,d.id)
                            WHERE dc.wid=app.current_wid() AND dc.id=$1
                              AND dc.device_id=$2 AND dc.bot_id=$3
                              AND dc.workspace_id='personal' AND dc.owner_user_id='local-owner'
                              AND dc.status=$4 AND dc.received_at IS NOT NULL AND dc.wire_hash IS NOT NULL
                              AND dd.device_id=$2 AND dd.task_id=$5 AND dd.conversation_id=$6
                              AND dd.argument_hash=$7 AND dd.tool='device.computer'
                              AND d.status='bound' AND d.platform<>'android'
                              AND d.workspace_id='personal' AND d.owner_user_id='local-owner'
                              AND g.local_grant_id='shared' AND g.status='active'
                              AND g.workspace_id='personal' AND g.owner_user_id='local-owner'
                              AND g.scope_json IS JSON OBJECT AND g.scope_json::jsonb->'computer'='true'::jsonb
                        )",
                        call,
                        &target_id,
                        &run.bot,
                        &status,
                        &task_id,
                        &run.conversation,
                        &argument_hash
                    )
            }
            "device.read" => {
                target_kind == "device"
                    && val!(
                        self,
                        "SELECT EXISTS(
                            SELECT FROM app.device_calls dc
                            JOIN app.device_dispatch dd ON (dd.wid,dd.id)=(dc.wid,dc.id)
                            JOIN app.devices d ON (d.wid,d.id)=(dc.wid,dc.device_id)
                            JOIN app.device_local_grants g ON (g.wid,g.device_id)=(d.wid,d.id)
                            WHERE dc.wid=app.current_wid() AND dc.id=$1
                              AND dc.device_id=$2 AND dc.bot_id=$3
                              AND dc.workspace_id='personal' AND dc.owner_user_id='local-owner'
                              AND dc.status='succeeded' AND dc.received_at IS NOT NULL AND dc.wire_hash IS NOT NULL
                              AND dd.device_id=$2 AND dd.task_id=$4 AND dd.conversation_id=$5
                              AND dd.argument_hash=$6 AND dd.tool='device.read'
                              AND d.status='bound' AND d.platform<>'android'
                              AND d.workspace_id='personal' AND d.owner_user_id='local-owner'
                              AND g.local_grant_id='shared' AND g.status='active'
                              AND g.workspace_id='personal' AND g.owner_user_id='local-owner'
                              AND g.scope_json IS JSON OBJECT AND g.scope_json::jsonb->'read'='true'::jsonb
                        )",
                        call,
                        &target_id,
                        &run.bot,
                        &task_id,
                        &run.conversation,
                        &argument_hash
                    )
            }
            "attachment.read" => {
                let Some(active_task) = run.task.as_deref() else {
                    return Ok(None);
                };
                let Ok(args) = serde_json::from_str::<Value>(&arguments_json) else {
                    return Ok(None);
                };
                let Ok(file_id) = files::text(args["attachmentId"].as_str(), 100) else {
                    return Ok(None);
                };
                let Some(att) = self.attachment(&file_id).await? else {
                    return Ok(None);
                };
                self.attachment_visible_for_task(&att, &run.bot, active_task)
                    .await?
            }
            "device.phone" => {
                let Some(active_task) = run.task.as_deref() else {
                    return Ok(None);
                };
                if target_kind != "device" {
                    return Ok(None);
                }
                let Ok(args) = serde_json::from_str::<Value>(&arguments_json) else {
                    return Ok(None);
                };
                if args.get("operation").and_then(Value::as_str) != Some("screenshot") {
                    return Ok(None);
                }
                let Some(snap_raw) = snapshot_json.as_deref() else {
                    return Ok(None);
                };
                let Ok(snap) = serde_json::from_str::<Value>(snap_raw) else {
                    return Ok(None);
                };
                if snap.get("private") != Some(&Value::Bool(true))
                    || snap.get("public") != Some(&Value::Bool(false))
                    || !snap.get("channel").is_none_or(Value::is_null)
                {
                    return Ok(None);
                }
                let receipt_ok: bool = val!(
                    self,
                    "SELECT EXISTS(
                        SELECT FROM app.device_calls dc
                        JOIN app.device_dispatch dd ON (dd.wid,dd.id)=(dc.wid,dc.id)
                        JOIN app.devices d ON (d.wid,d.id)=(dc.wid,dc.device_id)
                        JOIN app.device_local_grants g ON (g.wid,g.device_id)=(d.wid,d.id)
                        WHERE dc.wid=app.current_wid() AND dc.id=$1
                          AND dc.device_id=$2 AND dc.bot_id=$3
                          AND dc.workspace_id='personal' AND dc.owner_user_id='local-owner'
                          AND dc.status='succeeded' AND dc.received_at IS NOT NULL AND dc.wire_hash IS NOT NULL
                          AND dd.device_id=$2 AND dd.task_id=$4 AND dd.conversation_id=$5
                          AND dd.argument_hash=$6 AND dd.tool='device.phone' AND dd.operation='screenshot'
                          AND d.status='bound' AND d.platform='android' AND d.session_id IS NOT NULL
                          AND d.workspace_id='personal' AND d.owner_user_id='local-owner'
                          AND g.local_grant_id='shared' AND g.status='active'
                          AND g.workspace_id='personal' AND g.owner_user_id='local-owner'
                          AND g.policy_version=dc.local_policy_version
                          AND g.scope_json IS JSON OBJECT AND g.scope_json::jsonb->'phone'='true'::jsonb
                          AND EXISTS(
                              SELECT FROM app.user_sessions ps
                              JOIN app.users pu ON (pu.wid,pu.id)=(ps.wid,ps.user_id)
                              JOIN app.memberships pm ON (pm.wid,pm.workspace_id,pm.user_id)=(ps.wid,ps.workspace_id,ps.user_id)
                              WHERE ps.wid=d.wid AND ps.id=d.session_id
                                AND ps.workspace_id='personal' AND ps.user_id='local-owner'
                                AND ps.protocol='native-v1' AND ps.revoked_at IS NULL AND ps.expires_at>$7
                                AND pu.status='active' AND pm.status='active'
                                AND NOT EXISTS(SELECT FROM app.stock_finance_sessions sf WHERE (sf.wid,sf.session_id)=(ps.wid,ps.id))
                          )
                    )",
                    call,
                    &target_id,
                    &run.bot,
                    &task_id,
                    &run.conversation,
                    &argument_hash,
                    now()
                );
                if !receipt_ok {
                    return Ok(None);
                }
                if !self
                    .phone_private_task_authorized(
                        &task_id,
                        &run.bot,
                        &run.conversation,
                        active_task == task_id,
                    )
                    .await?
                {
                    return Ok(None);
                }
                if active_task != task_id
                    && !self
                        .phone_private_task_authorized(
                            active_task,
                            &run.bot,
                            &run.conversation,
                            true,
                        )
                        .await?
                {
                    return Ok(None);
                }
                true
            }
            _ => false,
        };
        Ok(authorized.then_some(AuthorizedToolImage {
            tool_name,
            result_hash,
        }))
    }

    async fn decode_stored_call(
        &mut self,
        run: &Run,
        id: &str,
        tool_name: &str,
        status: &str,
        result: Option<String>,
        interrupted: bool,
        has_result_hash: bool,
    ) -> Result<Reply> {
        let outcome = match decode_status(status, interrupted)? {
            Ok(outcome) => outcome,
            Err(pending) => return Ok(Reply::Pending(pending)),
        };
        let mut result = result
            .map(|s| serde_json::from_str::<Value>(&s))
            .transpose()
            .map_err(|_| CoreError::Invalid)?
            .unwrap_or_else(|| {
                json!({"error":if status=="unknown" {failure_text(FailureCode::UnknownEffect)}else{status}})
            });
        let media = if let Some(policy) = tool_image_policy(tool_name) {
            strip_tool_videos(&mut result);
            if has_non_empty_images(&result)
                && has_result_hash
                && policy.allows_status(status, interrupted)
                && self.authorize_tool_image(run, id, None).await?.is_some()
            {
                extract_tool_images(tool_name, &mut result, id)
            } else {
                strip_tool_images(&mut result);
                Vec::new()
            }
        } else {
            // Non-allowlisted tools may never project model-side `ToolResult.media`.
            Vec::new()
        };
        Ok(Reply::Result(ToolResult {
            call_id: id.into(),
            outcome,
            result: bound_model_result(result),
            media,
        }))
    }
}

impl PgRead {
    /// Check the committed attempt once more before crossing the I/O boundary.
    pub async fn live_tool_dispatch(
        &mut self,
        attempt: &Attempt,
        run: &str,
        op: &Operation,
    ) -> Result<bool> {
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.tool_calls c
          JOIN app.outbox o ON o.effect_key=c.effect_key AND o.payload_ref=c.id
          JOIN app.tasks t ON t.id=c.task_id AND t.ended_at IS NULL AND t.status='running'
          JOIN app.run_lease l ON l.task_id=t.id AND l.generation=t.run_generation AND l.run_id=c.delivery_run
          WHERE c.id=$1 AND c.version=$2 AND c.delivery_run=$3 AND c.argument_hash=$4
            AND c.status='executing' AND c.retention_stage=0 AND l.deadline_ms>$5 AND l.completion_code IS NULL
            AND o.kind=$6 AND o.effect_key=$7 AND o.attempt_id=$8
            AND o.claim_epoch=l.owner_epoch AND o.state='sending' AND o.claim_until>clock_timestamp()
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=c.task_id)
            AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=c.task_id))",
            &op.call_id,op.version,run,&op.hash,now(),TOOLS,attempt.key.as_str(),attempt.attempt_id))
    }

    /// A result hint is shared by all runners. Hydrate only this run's
    /// completed calls, in one query for the outstanding request ids.
    pub async fn ready_tools(&mut self, run: &Run, pending: &[String]) -> Result<Vec<ToolResult>> {
        if pending.is_empty() {
            return Ok(vec![]);
        }
        type Ready = (String, String, String, Option<String>, bool, bool);
        let calls: Vec<Ready> = rows!(self,
            "SELECT id,tool_name,status,result_json,interrupted,result_hash IS NOT NULL
             FROM app.tool_calls WHERE id=ANY($1) AND task_id=$2 AND conversation_id=$3
             AND retention_stage=0 AND status NOT IN ('ready','proposed','executing','awaiting_approval')",
             pending,&run.task,&run.conversation);
        let mut results = Vec::with_capacity(calls.len());
        for (call, tool, status, content, interrupted, has_hash) in calls {
            if let Reply::Result(result) = self
                .decode_stored_call(run, &call, &tool, &status, content, interrupted, has_hash)
                .await?
            {
                results.push(result);
            }
        }
        Ok(results)
    }

    pub async fn lookup_tool(&mut self, run: &Run, call: &str) -> Result<Reply> {
        let item: Option<(String, String, Option<String>, Option<String>, bool)> = get!(
            self,
            "SELECT tool_name,status,result_json,result_hash,interrupted FROM app.tool_calls WHERE id=$1 AND task_id=$2 AND conversation_id=$3 AND retention_stage=0",
            call,
            &run.task,
            &run.conversation
        );
        match item {
            Some((tool_name, status, result, result_hash, interrupted)) => {
                self.decode_stored_call(
                    run,
                    call,
                    &tool_name,
                    &status,
                    result,
                    interrupted,
                    result_hash.is_some(),
                )
                .await
            }
            // A checkpoint may precede dispatch. A missing ledger row does
            // not establish non-execution for an imported call.
            None => decode_local(call, "", "unknown", None, false),
        }
    }

    /// Fetches the stored `result_json` for an already-authorized tool image on
    /// cache miss, re-checking workspace, conversation, bot, tool name, retention,
    /// and exact `result_hash`.
    pub async fn tool_image_result_json(
        &mut self,
        conversation: &str,
        bot: &str,
        call: &str,
        tool_name: &str,
        result_hash: &str,
    ) -> Result<Option<String>> {
        let row: Option<(Option<String>,)> = get!(
            self,
            "SELECT c.result_json FROM app.tool_calls c
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.conversation_id=$2 AND c.bot_id=$3
               AND c.tool_name=$4 AND c.result_hash=$5 AND c.retention_stage=0
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=c.wid AND f.task_id=c.task_id)",
            call,
            conversation,
            bot,
            tool_name,
            result_hash
        );
        Ok(row.and_then(|(json,)| json))
    }

    /// Reads the `index`-th image stored in a `device.computer` tool result,
    /// strictly scoped to the current workspace, conversation, and active bot.
    pub async fn computer_tool_image(
        &mut self,
        conversation: &str,
        bot: &str,
        call: &str,
        index: usize,
    ) -> Result<Option<Vec<u8>>> {
        let row: Option<(Option<String>,)> = get!(
            self,
            "SELECT c.result_json FROM app.tool_calls c
             JOIN app.bots b ON (b.wid,b.id,b.workspace_id,b.owner_user_id)=(c.wid,c.bot_id,c.workspace_id,c.owner_user_id)
             JOIN app.conversations v ON (v.wid,v.id,v.bot_id,v.workspace_id,v.owner_user_id)=(c.wid,c.conversation_id,c.bot_id,c.workspace_id,c.owner_user_id)
             JOIN app.device_calls dc ON (dc.wid,dc.id)=(c.wid,c.id)
             JOIN app.device_dispatch dd ON (dd.wid,dd.id)=(c.wid,c.id)
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.conversation_id=$2 AND c.bot_id=$3
               AND c.tool_name='device.computer' AND c.target_kind='device'
               AND c.status IN ('succeeded','failed') AND NOT c.interrupted
               AND c.result_hash IS NOT NULL AND c.retention_stage=0
               AND b.status='active' AND v.status='open'
               AND dc.device_id=c.target_id AND dc.status=c.status
               AND dc.received_at IS NOT NULL AND dc.wire_hash IS NOT NULL
               AND dd.tool='device.computer' AND dd.device_id=c.target_id
               AND dd.task_id=c.task_id AND dd.conversation_id=c.conversation_id
               AND dd.argument_hash=c.argument_hash
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=c.wid AND f.task_id=c.task_id)
               AND NOT EXISTS(SELECT FROM app.chat_erase_batch e WHERE e.wid=c.wid
                   AND ((e.kind='task' AND c.task_id=ANY(e.ids)) OR (e.kind='closed' AND c.conversation_id=ANY(e.ids))))",
            call,
            conversation,
            bot
        );
        let Some((Some(result_json),)) = row else {
            return Ok(None);
        };
        Ok(decode_stored_tool_image(
            "device.computer",
            &result_json,
            index,
        ))
    }
}

impl PgWrite {
    /// A canonical proposal acknowledged before the runner died may not have
    /// reached ToolIntent. Only D08 proposals with *no* ledger row can be
    /// authorized here. Imported calls without a positive proof stay unknown.
    pub async fn unsubmitted(
        &mut self,
        run: &Run,
        key: &str,
    ) -> Result<Option<(String, ToolCall)>> {
        let through = self.assert_run(run).await?;
        let row:Option<(Value,)>=get!(self,"SELECT to_jsonb(e)-'wid'-'work_tokens'-'metadata' FROM app.runtime_proposal p
         JOIN app.session_event e USING(wid,conversation_id,event_id)
         JOIN app.pending_tool t ON t.conversation_id=p.conversation_id AND t.call_id=p.call_id AND t.through=$4
         WHERE p.call_id=$1 AND p.conversation_id=$2 AND p.task_id=$3 AND NOT EXISTS(SELECT FROM app.tool_calls WHERE id=$1)",
         key,&run.conversation,&run.task,through);
        let Some((body,)) = row else { return Ok(None) };
        let event: SessionEvent = serde_json::from_value(body).map_err(|_| CoreError::Invalid)?;
        let call = event
            .event
            .calls()
            .find(|c| c.call_id == key)
            .cloned()
            .ok_or(CoreError::Conflict)?;
        Ok(Some((event.event_id, call)))
    }

    /// Imported ready calls lack a native outbox key. They have not started,
    /// and are still subject to recheck immediately before sending.
    pub(super) async fn adopt_legacy_calls(&mut self, task: &str) -> Result<()> {
        let items: Vec<(String, String)> = rows!(
            self,
            "SELECT id,target_id FROM app.tool_calls WHERE task_id=$1 AND effect_key IS NULL
         AND status='ready' AND retention_stage=0 ORDER BY legacy_seq",
            task
        );
        for (id, target) in items {
            let key = EffectKey::new(TOOLS, &id, &hash(&target), 0)?;
            if exec!(
                self,
                "UPDATE app.tool_calls SET effect_key=$2
                WHERE id=$1 AND status='ready' AND retention_stage=0 AND effect_key IS NULL",
                &id,
                key.as_str()
            ) == 1
            {
                self.enqueue_tool(&id, key).await?;
            }
        }
        Ok(())
    }
    pub async fn propose(&mut self, run: &Run, intent: &Intent, ports: &Ports) -> Result<Reply> {
        self.assert_run(run).await?;
        let task = run.task.as_ref().ok_or(CoreError::Forbidden)?;
        let key = &intent.call.call_id;
        let record:Option<(Value,)>=get!(self,"SELECT to_jsonb(e)-'wid'-'work_tokens'-'metadata' FROM app.runtime_proposal p JOIN app.session_event e USING(wid,conversation_id,event_id)
            WHERE p.call_id=$1 AND p.event_id=$2 AND p.task_id=$3 AND p.provider_id=$4",key,&intent.event,task,&intent.call.provider_id);
        let source: SessionEvent = serde_json::from_value(record.ok_or(CoreError::Conflict)?.0)
            .map_err(|_| CoreError::Invalid)?;
        if !source.event.calls().any(|c| c == &intent.call)
            || intent.arguments.get("action").and_then(Value::as_str) != Some(&intent.action)
        {
            return Err(CoreError::Conflict);
        }
        let saved: Option<(String, String, Option<String>, Option<String>, bool)> = get!(
            self,
            "SELECT arguments_json,status,result_json,result_hash,interrupted FROM app.tool_calls WHERE id=$1 AND task_id=$2 AND retention_stage=0",
            key,
            task
        );
        if let Some((args, status, result, result_hash, interrupted)) = saved {
            if canonical(&serde_json::from_str(&args).map_err(|_| CoreError::Invalid)?)
                != canonical(&json!(intent.arguments))
            {
                return Err(CoreError::InputMismatch);
            }
            return self
                .decode_stored_call(
                    run,
                    key,
                    &intent.action,
                    &status,
                    result,
                    interrupted,
                    result_hash.is_some(),
                )
                .await;
        }
        let auth = ports.authorize(self, run, intent).await?;
        let authorized = auth.grants.permits(&intent.action)?;
        let args = Value::Object(intent.arguments.clone());
        let envelope = json!({"version":1,"callId":key,"botId":run.bot,"taskId":task,"capability":intent.action,"targetId":auth.target_id,"arguments":args});
        let digest = hash(&canonical(&envelope));
        let mut status = match auth.gate {
            Gate::Unavailable(_) => "failed",
            Gate::Approval => "awaiting_approval",
            Gate::Execute => "ready",
            Gate::Reject => "rejected",
        };
        if !authorized {
            status = "rejected"
        }
        let invalid = catalog::missing(&intent.action, &intent.arguments)?;
        let mut local = if let Gate::Unavailable(owner) = auth.gate {
            status = "failed";
            Some(
                json!({"error":format!("{} 暂未接入（{owner}）",intent.action),"code":"tool_unavailable","owner":owner,"action":intent.action}),
            )
        } else if status == "rejected" {
            Some(json!({"error":"该助手无权调用此工具"}))
        } else if invalid.is_some() {
            status = "failed";
            invalid
        } else if status == "ready" && intent.action == "tool.search" {
            status = "succeeded";
            Some(auth.grants.search(&intent.arguments)?)
        } else {
            None
        };
        if local.is_none()
            && intent.action == "device.computer"
            && matches!(status, "awaiting_approval" | "ready")
        {
            let computer_check = async {
                core_domain::domains::devices::computer::validate_computer_args(&args)?;
                let device: Option<(String, Value)> = get!(
                    self,
                    "SELECT d.platform, g.scope_json::jsonb
                     FROM app.devices d
                     JOIN app.device_local_grants g ON (g.wid, g.device_id) = (d.wid, d.id)
                     WHERE d.wid = app.current_wid()
                       AND d.id = $1
                       AND d.status = 'bound'
                       AND g.local_grant_id = 'shared'
                       AND g.status = 'active'",
                    &auth.target_id
                );
                let Some((platform, scope)) = device else {
                    return Err(core_domain::domains::devices::bad(
                        "设备未连接或未提供本地授权",
                    ));
                };
                if platform == "android" || scope["phone"] == true {
                    return Err(core_domain::domains::devices::bad("手机不支持电脑操作"));
                }
                if scope["computer"] != true {
                    return Err(core_domain::domains::devices::bad(
                        "目标设备未提供可用的 computer use 执行器，请检查客户端运行状态",
                    ));
                }
                Ok::<_, CoreError>(())
            }
            .await;
            if let Err(err) = computer_check {
                match err {
                    CoreError::Internal
                    | CoreError::Busy
                    | CoreError::Timeout
                    | CoreError::StaleFence => return Err(err),
                    other => {
                        let public = other.public();
                        status = "failed";
                        local = Some(json!({"error": public.message, "code": public.code}));
                    }
                }
            }
        }
        let effect = EffectKey::new(TOOLS, key, &hash(&auth.target_id), 0)?;
        let mut facts = auth.facts;
        if !facts.is_object() {
            return Err(CoreError::Invalid);
        }
        if facts.get("policyVersion").is_none() {
            facts["policyVersion"] = json!(
                auth.policy_version
                    .parse::<i64>()
                    .map_err(|_| CoreError::Invalid)?
            );
        }
        let result = local.map(|value| value.to_string());
        let result_hash = result.as_deref().map(hash);
        self.advance_execution(task, run.generation).await?;
        if exec!(self,"INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,
            provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,
            result_json,result_hash,created_at,effect_key)
            SELECT wid,$1,id,$2,workspace_id,owner_user_id,conversation_id,bot_id,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18
            FROM app.tasks t WHERE id=$19 AND status='running' AND run_generation=$20 AND ended_at IS NULL
            AND EXISTS(SELECT FROM app.run_lease l WHERE l.task_id=t.id AND l.run_id=$2
                AND l.generation=t.run_generation AND l.owner_epoch=$21 AND l.deadline_ms>$22)",key,&run.id,&run.runtime,&intent.event,&intent.call.provider_id,&intent.action,"1",
            &auth.target_kind,&auth.target_id,canonical(&args),canonical(&envelope),&digest,status,facts.to_string(),&result,&result_hash,now(),effect.as_str(),task,run.generation,number(self.fence().epoch())?,now()) != 1 {
            return Err(CoreError::StaleFence);
        }
        self.audit_run(
            "tool.propose",
            "tool_call",
            key,
            json!({"taskId":task,"action":intent.action,"hash":digest}),
        )
        .await?;
        if status == "awaiting_approval" {
            let op = self.operation(key).await?;
            ports.approval(self, &op).await?;
        } else if status == "ready" {
            self.enqueue_tool(key, effect).await?;
        }
        decode_local(key, &intent.action, status, result, false)
    }

    async fn enqueue_tool(&mut self, call: &str, key: EffectKey) -> Result<()> {
        self.enqueue(Effect {
            wid: self.context().wid(),
            key,
            kind: TOOLS.into(),
            payload_ref: call.to_owned(),
            due_ms: now(),
        })
        .await?;
        self.notify_on_commit(TOOLS);
        Ok(())
    }
    pub async fn operation(&mut self, call: &str) -> Result<Operation> {
        let record: Option<(String, String, String, String, String, i64)> = get!(
            self,
            "SELECT task_id,tool_name,arguments_json,argument_hash,target_id,version
           FROM app.tool_calls c WHERE id=$1 AND retention_stage=0
           AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=c.task_id)",
            call
        );
        let (task, action, args, hash, target, version) = record.ok_or(CoreError::NotFound)?;
        Ok(Operation {
            task,
            action,
            hash,
            target,
            call_id: call.into(),
            version,
            args: serde_json::from_str(&args).map_err(|_| CoreError::Invalid)?,
        })
    }
    pub async fn decide_tool(
        &mut self,
        call: &str,
        digest: &str,
        version: i64,
        allow: bool,
    ) -> Result<()> {
        let row:Option<(String,Option<String>,String)>=get!(self,"UPDATE app.tool_calls c SET status=$4,version=version+1
            WHERE id=$1 AND argument_hash=$2 AND version=$3 AND status='awaiting_approval'
            AND EXISTS(SELECT FROM app.tasks t WHERE t.id=c.task_id AND t.ended_at IS NULL AND t.status IN ('running','awaiting_approval'))
            RETURNING task_id,effect_key,target_id",call,digest,version,if allow{"ready"}else{"rejected"});
        let (task, key, target) = row.ok_or(CoreError::StaleFence)?;
        if allow {
            let effect = if let Some(key) = key {
                EffectKey::from_stored(&key)?
            } else {
                let fresh = EffectKey::new(TOOLS, call, &hash(&target), 0)?;
                exec!(
                    self,
                    "UPDATE app.tool_calls SET effect_key=$2 WHERE id=$1",
                    call,
                    fresh.as_str()
                );
                fresh
            };
            self.enqueue_tool(call, effect).await?
        }
        exec!(
            self,
            "UPDATE app.tasks SET status='queued',version=version+1 WHERE id=$1 AND status='awaiting_approval' AND NOT EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status='awaiting_approval')",
            task
        );
        self.audit_run("approval.decide", "tool_call", call, json!({"allow":allow}))
            .await?;
        self.notify_on_commit(DISPATCH);
        Ok(())
    }

    /// Caller must commit this transaction before calling dispatch.
    pub async fn begin_effect(
        &mut self,
        attempt: &Attempt,
        ports: &Ports,
    ) -> Result<Option<Operation>> {
        Ok(self
            .begin_effect_with_run(attempt, ports)
            .await?
            .map(|(op, _)| op))
    }

    /// The job also needs the exact run for cancellation and masking. Reuse
    /// the lease pinned by the executing update rather than reading it back.
    pub async fn begin_effect_with_run(
        &mut self,
        attempt: &Attempt,
        ports: &Ports,
    ) -> Result<Option<(Operation, String)>> {
        self.begin_effect_if_active(attempt, ports, |_| true).await
    }

    /// Bind the worker's cancellation check to the lease we actually found,
    /// including for local operations which never return a send to the worker.
    pub async fn begin_effect_if_active(
        &mut self,
        attempt: &Attempt,
        ports: &Ports,
        active: impl FnOnce(&str) -> bool + Send,
    ) -> Result<Option<(Operation, String)>> {
        let result = self.prepare_effect(attempt, ports, active).await;
        if matches!(result, Err(CoreError::StaleFence)) {
            // Approval and result changes can precede the final claim CAS.
            // A caller catching a lost race must not commit partial changes.
            self.check_before_commit(std::sync::Arc::new(|| Err(CoreError::StaleFence)));
        }
        result
    }

    async fn prepare_effect(
        &mut self,
        attempt: &Attempt,
        ports: &Ports,
        active: impl FnOnce(&str) -> bool + Send,
    ) -> Result<Option<(Operation, String)>> {
        let id = &attempt.payload_ref;
        if attempt.kind != TOOLS {
            return Err(CoreError::Conflict);
        }
        let epoch = number(self.fence().epoch())?;
        type Live = (String, i64, String, String, String, String, String, i64);
        let live: Option<Live> = get!(self,
           "SELECT l.run_id,l.generation,c.task_id,c.tool_name,c.arguments_json,c.argument_hash,c.target_id,c.version
           FROM app.tool_calls c
           JOIN app.outbox o ON (o.wid,o.effect_key,o.payload_ref)=(c.wid,c.effect_key,c.id)
           JOIN app.tasks t ON (t.wid,t.id,t.conversation_id,t.bot_id,t.workspace_id,t.owner_user_id)
              =(c.wid,c.task_id,c.conversation_id,c.bot_id,c.workspace_id,c.owner_user_id)
           JOIN app.run_lease l ON l.wid=t.wid AND l.task_id=t.id AND l.generation=t.run_generation
             AND l.runtime_id=c.runtime_session_id AND l.conversation_id=c.conversation_id
           WHERE c.wid=app.current_wid() AND c.id=$1 AND c.status='ready' AND c.retention_stage=0 AND c.effect_key=$2
             AND t.status='running' AND t.ended_at IS NULL AND l.owner_epoch=$3 AND l.deadline_ms>$4 AND l.completion_code IS NULL
             AND o.kind=$5 AND o.state='claimed' AND o.attempt_id=$6 AND o.claim_epoch=$3 AND o.claim_until>clock_timestamp()
             AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=c.task_id)
             AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.kind='tasks' AND p.target_id=c.task_id)",
           id,attempt.key.as_str(),epoch,now(),TOOLS,attempt.attempt_id);
        let Some((run_id, generation, task, action, args, hash, target, version)) = live else {
            self.inactive_tool(attempt).await?;
            return Ok(None);
        };
        if !active(&run_id) {
            // The lease may have committed just before runner registration.
            // Leave the approval intact and recheck the lease on a later claim.
            self.release_tool_claim(attempt, Some(1)).await?;
            return Ok(None);
        }
        let Ok(args) = serde_json::from_str(&args) else {
            self.reject_unsent_tool(attempt, &run_id, version, "decode", "invalid_input")
                .await?;
            return Ok(None);
        };
        let op = Operation {
            task,
            action,
            args,
            hash,
            target,
            version,
            call_id: id.clone(),
        };
        if let Err(e) = ports.recheck(self, &op).await {
            let reason = claims::permanent_rejection(&e).ok_or(e)?;
            self.reject_unsent_tool(attempt, &run_id, version, "dispatch", reason)
                .await?;
            return Ok(None);
        }
        if op.action == "agent.delegate" && self.defer_child(attempt, false).await? {
            return Ok(None);
        }
        // Roll back the provisional send, including approval consumption,
        // if the start hook rejects it. Keep the task -> call -> outbox
        // write order shared with cancellation. Never classify SQL failures
        // in those transitions as business denials.
        self.begin_item().await?;
        self.audit_run(
            "tool.dispatch",
            "tool_call",
            id,
            json!({"attempt":attempt.attempt_id}),
        )
        .await?;
        self.advance_execution(&op.task, generation).await?;
        if exec!(self,"UPDATE app.tool_calls c SET status='executing',delivery_run=l.run_id
            FROM app.run_lease l JOIN app.tasks t ON t.id=l.task_id AND t.run_generation=l.generation
            WHERE c.id=$1 AND c.status='ready' AND c.version=$2 AND c.argument_hash=$3
              AND c.effect_key=$4 AND c.retention_stage=0 AND l.run_id=$5 AND l.generation=$6
              AND l.owner_epoch=$7 AND l.deadline_ms>$8 AND l.task_id=c.task_id AND l.completion_code IS NULL
              AND t.status='running' AND t.ended_at IS NULL
              AND l.runtime_id=c.runtime_session_id AND l.conversation_id=c.conversation_id
              AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=c.task_id)
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=c.task_id)",
            id,op.version,&op.hash,attempt.key.as_str(),&run_id,generation,epoch,now()) != 1 {
            return Err(CoreError::StaleFence);
        }
        self.sending_for(attempt, TOOL_TIMEOUT).await?;
        let started = ports.start_tool(self, &op, &attempt.key).await;
        if let Err(e) = self.end_item(started).await? {
            let reason = claims::permanent_rejection(&e).ok_or(e)?;
            self.reject_unsent_tool(attempt, &run_id, version, "start", reason)
                .await?;
            return Ok(None);
        }
        // A rollback must undo both the domain mutation and its receipt.
        // Only the external lane may leave this transaction in "sending".
        self.begin_item().await?;
        let local = ports.local(self, &op).await;
        let result = match self.end_item(local).await? {
            Ok(None) => return Ok(Some((op, run_id))),
            Ok(Some(result)) => result,
            Err(
                e @ (CoreError::Busy
                | CoreError::Timeout
                | CoreError::StaleFence
                | CoreError::Internal),
            ) => return Err(e),
            Err(e) => {
                let public = e.public();
                ToolResult {
                    call_id: id.clone(),
                    outcome: ToolOutcome::Failed,
                    media: vec![],
                    result: json!({"error":public.message,"code":public.code}),
                }
            }
        };
        if op.action == "agent.delegate"
            && result.outcome == ToolOutcome::Succeeded
            && self.defer_child(attempt, true).await?
        {
            return Ok(None);
        }
        self.record_tool(attempt, &op, &Dispatch::Delivered(result), ports)
            .await?;
        Ok(None)
    }
    // A local delegation is durable but is not a result yet. Poll the same
    // link without keeping a worker transaction open or starting another child.
    async fn defer_child(&mut self, attempt: &Attempt, started: bool) -> Result<bool> {
        if !val!(self,"SELECT EXISTS(SELECT FROM app.a2a_messages a JOIN app.tasks t ON (a.wid,a.child_task_id)=(t.wid,t.id)
           WHERE a.wid=app.current_wid() AND a.call_id=$1 AND a.status IN ('queued','running') AND t.ended_at IS NULL)",&attempt.payload_ref){return Ok(false)}
        if exec!(
            self,
            "UPDATE app.outbox SET state='ready',attempt_id=NULL,claim_epoch=NULL,claim_until=NULL,due_at=clock_timestamp()+interval '1 second' WHERE effect_key=$1 AND attempt_id=$2 AND state=$3",
            attempt.key.as_str(),
            attempt.attempt_id,
            if started { "sending" } else { "claimed" }
        ) != 1
        {
            return Err(CoreError::StaleFence);
        }
        if started {
            exec!(
                self,
                "UPDATE app.tool_calls SET status='ready',delivery_run=NULL WHERE wid=app.current_wid() AND id=$1 AND status='executing'",
                &attempt.payload_ref
            );
        }
        Ok(true)
    }
    /// D04 owns the outer receipt transaction when a device reports back.
    /// Never open a nested PgStore transaction from that path.
    pub async fn settle_tool_effect(
        &mut self,
        attempt: &Attempt,
        op: &Operation,
        dispatch: Dispatch,
        ports: &Ports,
    ) -> Result<()> {
        self.record_tool(attempt, op, &dispatch, ports).await
    }

    pub(super) async fn write_tool_outcome(
        &mut self,
        attempt: &Attempt,
        op: &Operation,
        run: &str,
        dispatch: &Dispatch,
        mask: &dyn ToolResultMask<PgWrite>,
    ) -> Result<()> {
        let id = &op.call_id;
        match dispatch {
            Dispatch::Delivered(result) if result.outcome != ToolOutcome::Unknown => {
                let mut result = result.clone();
                if result.call_id != *id {
                    return Err(CoreError::Conflict);
                }
                mask.mask_result(self, id, &mut result).await?;
                if result.call_id != *id || result.outcome == ToolOutcome::Unknown {
                    return Err(CoreError::Conflict);
                }
                self.write_result(ResultFence::Executing(run, op.version), &result)
                    .await?;
                self.finish(attempt, Outcome::Sent(id)).await?;
            }
            Dispatch::NotExecuted => {
                // Stop can race this receipt. Advance the exact call first,
                // but publish 'cancelled' only after finish: on a still-sending
                // outbox the cancellation trigger would record 'unknown'.
                let (version,): (i64,) = get!(
                    self,
                    "UPDATE app.tool_calls SET version=version+1
                     WHERE wid=app.current_wid() AND id=$1 AND status='executing'
                       AND effect_key=$2 AND version=$3 AND delivery_run=$4
                     RETURNING version",
                    id,
                    attempt.key.as_str(),
                    op.version,
                    run
                )
                .ok_or(CoreError::StaleFence)?;
                self.finish(
                    attempt,
                    if retryable_read(op) {
                        Outcome::RetryNotExecuted
                    } else {
                        Outcome::Failed
                    },
                )
                .await?;
                if exec!(self,"UPDATE app.tool_calls SET status=CASE WHEN (SELECT state FROM app.outbox WHERE effect_key=$2)='ready'
                  THEN 'ready' ELSE 'cancelled' END WHERE wid=app.current_wid() AND id=$1 AND status='executing'
                  AND effect_key=$2 AND version=$3 AND delivery_run=$4",id,attempt.key.as_str(),version,run) != 1 {
                    return Err(CoreError::StaleFence);
                }
            }
            _ => {
                // runtime_unknown_tool also covers expiry by another worker.
                self.finish(attempt, Outcome::Unknown).await?;
            }
        }
        Ok(())
    }
    pub(super) async fn write_result(
        &mut self,
        fence: ResultFence<'_>,
        result: &ToolResult,
    ) -> Result<()> {
        let content = result.result.to_string();
        self.store_result(
            fence,
            &result.call_id,
            result.outcome,
            &content,
            &hash(&content),
            json!(result.media),
        )
        .await
    }

    /// The caller has already masked, encoded and hashed the body.
    pub(super) async fn store_result(
        &mut self,
        fence: ResultFence<'_>,
        call: &str,
        outcome: ToolOutcome,
        content: &str,
        digest: &str,
        media: Value,
    ) -> Result<()> {
        let status = match outcome {
            ToolOutcome::Succeeded => "succeeded",
            ToolOutcome::Rejected => "rejected",
            ToolOutcome::Cancelled => "cancelled",
            _ => "failed",
        };
        let (expected, version, run) = match fence {
            ResultFence::Denied(run, version) => ("ready", version, Some(run)),
            ResultFence::Executing(run, version) => ("executing", version, Some(run)),
            ResultFence::Reconcile(version) => ("unknown", version, None),
        };
        // A historical unknown can still be reconciled after cancellation,
        // but only a live generation may deliver a running tool's result.
        // Check the tool update, not the optional delivery INSERT count.
        let changed: bool = val!(self,"WITH stored AS (
             UPDATE app.tool_calls c SET status=$2,result_json=$7,result_hash=$3,media=$4,version=version+1,interrupted=$5
             WHERE c.id=$1 AND c.status=$8 AND c.version=$9 AND c.retention_stage=0
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=c.task_id)
               AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.kind='tasks' AND p.target_id=c.task_id)
               AND ($10::text IS NULL OR ((c.status='ready' OR c.delivery_run=$10) AND EXISTS(
                 SELECT FROM app.run_lease l JOIN app.tasks t ON t.id=l.task_id AND t.run_generation=l.generation
                 WHERE l.run_id=$10 AND l.owner_epoch=$11 AND l.task_id=c.task_id
                   AND l.conversation_id=c.conversation_id AND l.runtime_id=c.runtime_session_id
                   AND t.status='running' AND t.ended_at IS NULL AND l.deadline_ms>$6 AND l.completion_code IS NULL)))
             RETURNING wid,runtime_session_id,id,workspace_id,owner_user_id,conversation_id,result_hash,task_id),
           delivered AS (INSERT INTO app.runtime_deliveries(wid,runtime_session_id,tool_call_id,workspace_id,owner_user_id,conversation_id,result_hash,status,created_at)
           SELECT wid,runtime_session_id,id,workspace_id,owner_user_id,conversation_id,result_hash,'pending',$6
           FROM stored c WHERE EXISTS(
             SELECT FROM app.tasks t WHERE t.wid=c.wid AND t.id=c.task_id AND t.ended_at IS NULL AND t.status<>'cancelling')
           ON CONFLICT DO NOTHING)
           SELECT EXISTS(SELECT FROM stored)",call,status,digest,media,outcome == ToolOutcome::Interrupted,
           now(),content,expected,version,run,number(self.fence().epoch())?);
        if !changed {
            return Err(CoreError::StaleFence);
        }
        self.notify_on_commit("runtime.result");
        Ok(())
    }

    /// Unknown effects can only transition through evidence-backed reconciliation.
    pub async fn resolve_unknown(
        &mut self,
        op: &Operation,
        proof: &str,
        result: &ToolResult,
        ports: &Ports,
    ) -> Result<()> {
        if proof.trim().is_empty()
            || result.call_id != op.call_id
            || !matches!(
                result.outcome,
                ToolOutcome::Succeeded | ToolOutcome::Failed | ToolOutcome::Interrupted
            )
        {
            return Err(CoreError::Invalid);
        }
        let decision = self.start_reconciliation(op, proof).await?;
        let mut masked = result.clone();
        ports.mask_result(self, &op.call_id, &mut masked).await?;
        self.write_result(ResultFence::Reconcile(op.version), &masked)
            .await?;
        self.complete_reconciliation(
            op,
            proof,
            &decision,
            masked.outcome == ToolOutcome::Succeeded,
        )
        .await
    }

    pub(super) async fn start_reconciliation(
        &mut self,
        op: &Operation,
        proof: &str,
    ) -> Result<String> {
        let stored: Option<(Option<String>,)> = get!(
            self,
            "SELECT effect_key FROM app.tool_calls WHERE id=$1 AND version=$2 AND argument_hash=$3 AND status='unknown' AND retention_stage=0",
            &op.call_id,
            op.version,
            &op.hash
        );
        let actor = match self.context().principal() {
            Principal::Job(s) | Principal::User(s) | Principal::Device(s) => s.clone(),
            _ => return Err(CoreError::Forbidden),
        };
        let decision = if let Some(raw) = stored.ok_or(CoreError::StaleFence)?.0 {
            let key = EffectKey::from_stored(&raw)?;
            let attempt = self
                .unknown_attempt(&key)
                .await?
                .ok_or(CoreError::UnknownEffect)?;
            self.reconcile(
                &key,
                attempt,
                &actor,
                proof,
                Decision::ConfirmedSent(&op.call_id),
            )
            .await?;
            attempt.to_string()
        } else {
            // Migrated sending rows never had a PG attempt. Preserve the old
            // receipt as evidence and do not manufacture an outbox delivery.
            hash(&json!(["import", op.call_id, op.hash, proof]).to_string())
        };
        Ok(decision)
    }

    pub(super) async fn complete_reconciliation(
        &mut self,
        op: &Operation,
        proof: &str,
        decision: &str,
        succeeded: bool,
    ) -> Result<()> {
        exec!(self,"INSERT INTO app.call_reconciliations(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,decision_key,expected_call_version,source,outcome,evidence_json,created_at)
             SELECT wid,$1,id,workspace_id,owner_user_id,argument_hash,$2,$3,'tool_receipt',$4,$5,$6 FROM app.tool_calls WHERE id=$7",
             id(),decision,op.version,if succeeded{"confirmed_succeeded"}else{"confirmed_failed"},json!({"ref":proof}).to_string(),now(),&op.call_id);
        self.wake_reviewed_task(&op.task).await
    }

    pub(super) async fn wake_reviewed_task(&mut self, task: &str) -> Result<()> {
        exec!(
            self,
            "UPDATE app.tasks SET status=CASE WHEN EXISTS(
              SELECT FROM app.tool_calls WHERE task_id=$1 AND status='awaiting_approval')
              THEN 'awaiting_approval' ELSE 'queued' END,version=version+1,result_summary=NULL
              WHERE id=$1 AND status='needs_reconciliation' AND ended_at IS NULL AND NOT EXISTS(
              SELECT FROM app.tool_calls WHERE task_id=$1 AND status IN ('unknown','executing'))",
            task
        );
        self.notify_on_commit(DISPATCH);
        Ok(())
    }

    pub async fn prune_calls(&mut self, ports: &Ports, at: i64) -> Result<BatchProgress> {
        if self.batch_full() {
            return Ok(BatchProgress::new(true));
        }
        let due:Vec<Expiring>=rows!(self,"SELECT c.id,c.task_id,c.runtime_session_id,c.assistant_entry_id,c.provider_tool_call_id,
             c.tool_name,c.status,t.ended_at,c.retention_stage FROM app.tool_calls c JOIN app.tasks t ON t.id=c.task_id
             WHERE c.retention_stage<2 AND c.created_at<=$1 AND t.ended_at<=CASE WHEN c.retention_stage=0 THEN $1 ELSE $2 END
             AND c.status IN ('succeeded','failed','rejected','cancelled') AND NOT EXISTS(SELECT FROM app.pending_tool p WHERE p.call_id=c.id)
             AND NOT EXISTS(SELECT FROM app.runtime_deliveries d WHERE d.tool_call_id=c.id AND d.status='pending')
             AND NOT EXISTS(SELECT FROM app.runtime_batch_retry b WHERE b.kind='prune' AND b.item=c.id AND b.next_ms>$3)
             ORDER BY c.created_at,c.legacy_seq LIMIT 64 FOR UPDATE OF c SKIP LOCKED",at-7*DAY,at-30*DAY,at);
        let mut batch = BatchProgress::new(due.len() == 64);
        for item in due {
            if self.batch_full() {
                batch.more = true;
                break;
            }
            self.begin_item().await?;
            let result = self.prune_item(ports, at, &item).await;
            batch.record(
                self.finish_runtime_item("prune", &item.0, at, result)
                    .await?,
            );
        }
        Ok(batch)
    }

    async fn prune_item(&mut self, ports: &Ports, at: i64, item: &Expiring) -> Result<bool> {
        let (call, task, runtime, entry, provider, tool, status, ended, stage) = item;
        let Retention::Eligible {
            settled_ms,
            receipt_key,
        } = ports.retention(self, call).await?
        else {
            return Ok(false);
        };
        let since = at - (*ended).max(settled_ms);
        // A late receipt can postpone retirement even after the task is
        // 30 days old. Back off instead of reclaiming the same first page.
        if since < 7 * DAY || (*stage == 1 && since < 30 * DAY) {
            return Ok(false);
        }
        let retire = since >= 30 * DAY;
        if retire {
            let mut keys = vec![hash(
                &json!(["proposal", runtime, entry, provider]).to_string(),
            )];
            if let Some(key) = receipt_key {
                keys.push(key);
            }
            if status == "succeeded" && !READ_ONLY.contains(&tool.as_str()) {
                keys.push(hash(&json!(["effect", task]).to_string()))
            }
            exec!(
                self,
                "INSERT INTO app.retired_call_keys SELECT app.current_wid(),unnest($1::text[]) ON CONFLICT DO NOTHING",
                keys
            );
        }
        exec!(self,"UPDATE app.tool_calls SET arguments_json='{}',canonical_envelope='{}',authorization_snapshot_json=NULL,
               result_json=$2,result_artifact_id=NULL,media='[]',retention_stage=$3 WHERE id=$1",call,json!({"error":"调用详情已过期"}).to_string(),if retire{2_i64}else{1_i64});
        Ok(true)
    }
}
