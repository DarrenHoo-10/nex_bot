//! Tool policies and live resource checks. A work item names only a ledger row.
//! Its caller, task, target and generation come from storage, never broker args.
use super::*;
use core_domain::{
    domains::runtime::catalog::{self, Grants, Origin},
    ports::Call,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolScope {
    Task,
    Owner,
    Private,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolGate {
    Direct,
    Standard,
    Always,
    Missing(&'static str),
}
#[derive(Clone, Copy)]
pub struct ToolRule {
    pub scope: ToolScope,
    pub gate: ToolGate,
}
pub struct ToolContext<'a> {
    pub operation: &'a Operation,
    pub bot: String,
    pub conversation: String,
    pub session: String,
    pub private: bool,
}
pub trait ToolBindings: Send + Sync {
    fn rule(&self, name: &str) -> Option<ToolRule>;
    fn local<'a>(
        &'a self,
        workspace: &'a Workspace,
        tx: &'a mut PgWrite,
        context: ToolContext<'a>,
    ) -> Pending<'a, Option<ToolResult>>;
    fn outbound<'a>(
        &'a self,
        w: &'a Workspace,
        tx: &'a mut PgWrite,
        op: &'a Operation,
    ) -> Pending<'a, Option<Outbound>>;
    fn dispatch<'a>(&'a self, op: &'a Operation, call: &'a Call) -> Pending<'a, Dispatch>;
}
struct Subject {
    bot: String,
    conversation: String,
    session: String,
    owner: bool,
    private: bool,
    version: i64,
    standard: bool,
    mode_version: i64,
    grants: Grants,
}
impl Subject {
    fn permits(&self, scope: ToolScope) -> bool {
        match scope {
            ToolScope::Task => true,
            ToolScope::Owner => self.owner,
            ToolScope::Private => self.private,
        }
    }
}
fn target(action: &str, args: &Value, bot: &str) -> (&'static str, String) {
    let mut kind = "connector";
    let field = |name: &str| args[name].as_str().filter(|s| !s.trim().is_empty());
    let target = match action {
        "user.avatar" => "local-owner",
        "agent.delegate" | "agent.update" => field("botId").unwrap_or(action),
        "device.inventory" | "device.linux_command" => action,
        a if a.starts_with("device.") || a.starts_with("cli.") => {
            kind = "device";
            field("deviceId").or_else(|| field("key")).unwrap_or(action)
        }
        a if a.starts_with("memory.") => {
            kind = "memory";
            field("documentId").unwrap_or(action)
        }
        a if a.starts_with("connector.") => field("connectorId").unwrap_or(action),
        a if a.starts_with("group.") => field("groupId").unwrap_or(action),
        a if a.starts_with("job.") => field("jobId").unwrap_or(bot),
        a if a.starts_with("skill.") => field("skillId").unwrap_or(action),
        a if a.starts_with("todo.") => field("todoId").or_else(|| field("id")).unwrap_or(action),
        a if a.starts_with("routine.") => field("routineId").unwrap_or(action),
        _ => bot,
    };
    (kind, target.into())
}
impl Workspace {
    pub(super) async fn tool_grants<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        bot: &str,
        task: Option<&str>,
        origin: Origin,
    ) -> Result<Grants> {
        let row:Option<(Value,)>=get!(tx,"SELECT p.policy_json::jsonb FROM app.bot_policies p JOIN app.bots b ON (b.wid,b.id)=(p.wid,p.bot_id)
          WHERE p.wid=app.current_wid() AND p.bot_id=$1 AND b.status='active' AND p.owner_user_id='local-owner' AND p.workspace_id='personal'
          AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(p.wid,p.bot_id))",bot);
        let mut allowed = vec![];
        if let Some((policy,)) = row
            && task.is_some()
        {
            let names = policy["tools"].as_array();
            for name in catalog::actions()? {
                if self.tools.rule(name).is_some()
                    && (policy["inheritDefaults"] == true
                        || names.is_some_and(|a| a.iter().any(|v| v == name)))
                {
                    allowed.push(name.to_string())
                }
            }
        }
        Ok(Grants {
            allowed,
            origin,
            phone: false,
            avatar: origin == Origin::Owner,
        })
    }
    async fn subject<M: Send>(&self, tx: &mut PgTx<M>, task: &str) -> Result<Subject> {
        type Row = (
            String,
            String,
            String,
            i64,
            Option<String>,
            Option<i64>,
            Option<String>,
            bool,
            bool,
            bool,
        );
        let (bot,conversation,session,version,mode,mode_version,role,group,public,delegated):Row=get!(tx,
          "SELECT b.id,c.id,t.authorized_session_id,p.version,a.mode,a.version,l.origin,
            EXISTS(SELECT FROM app.group_task_origins WHERE task_id=t.id),
            EXISTS(SELECT FROM app.chat_external WHERE conversation_id=c.id)
              OR EXISTS(SELECT FROM app.agent_topics WHERE conversation_id=c.id)
              OR EXISTS(SELECT FROM app.personal_feishu_messages WHERE task_id=t.id)
              OR EXISTS(SELECT FROM app.personal_wecom_task_origins WHERE task_id=t.id),
            EXISTS(SELECT FROM app.a2a_messages WHERE child_task_id=t.id)
          FROM app.tasks t JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
          JOIN app.conversations c ON (c.wid,c.id,c.bot_id)=(t.wid,t.conversation_id,t.bot_id)
          JOIN app.bot_policies p ON (p.wid,p.bot_id)=(t.wid,t.bot_id)
          LEFT JOIN app.agent_approval_settings a ON (a.wid,a.bot_id)=(t.wid,t.bot_id)
          LEFT JOIN app.agent_task_links l ON (l.wid,l.task_id)=(t.wid,t.id)
          WHERE t.wid=app.current_wid() AND t.id=$1 AND t.ended_at IS NULL AND t.status IN ('running','awaiting_approval','queued')
          AND b.status='active' AND c.status='open' AND b.workspace_id='personal' AND b.owner_user_id='local-owner'
          AND (t.workspace_id,t.owner_user_id)=(b.workspace_id,b.owner_user_id)
          AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.bot_id=b.id)
          AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)",task).ok_or(CoreError::Forbidden)?;
        let local = external_origin(tx, &conversation, Some(task)).await? == origin::Origin::Local;
        let role = match role.as_deref() {
            _ if group => Origin::Group,
            Some("job") => Origin::Job,
            Some("routine") => Origin::Routine,
            _ if delegated || !local => Origin::Delegated,
            _ => Origin::Owner,
        };
        let owner =
            role == Origin::Owner && local && !public && !tx.is_finance_session(&session).await?;
        let private =
            owner && !session.is_empty() && tx.projected_version(&session).await?.is_some();
        let mut grants = self.tool_grants(tx, &bot, Some(task), role).await?;
        grants.avatar = private;
        Ok(Subject {
            bot,
            conversation,
            session,
            owner,
            private,
            version,
            mode_version: mode_version.unwrap_or(0),
            standard: mode.as_deref() != Some("full"),
            grants,
        })
    }
    pub(super) async fn authorize_tool(
        &self,
        tx: &mut PgWrite,
        run: &Run,
        intent: &Intent,
    ) -> Result<Authorization> {
        tx.lock_workflow().await?;
        tx.assert_run(run).await?;
        let task = run.task.as_deref().ok_or(CoreError::Forbidden)?;
        let s = self.subject(tx, task).await?;
        if s.bot != run.bot || s.conversation != run.conversation {
            return Err(CoreError::Forbidden);
        }
        let action = intent.action.as_str();
        let args = Value::Object(intent.arguments.clone());
        let (kind, id) = target(action, &args, &s.bot);
        let rule = self.tools.rule(action);
        let mut gate = Gate::Reject;
        let mut local_version = None;
        let mut connector_version = None;
        let mut pins = json!({});
        let mut mismatch = false;
        let mut approval = false;
        let mut remembered = None;
        let mut plan = None;
        if let Some(rule) = rule {
            if let ToolGate::Missing(owner) = rule.gate {
                gate = Gate::Unavailable(owner)
            } else if s.permits(rule.scope) && s.grants.permits(action)? {
                let valid = match self.pins(tx, &args).await {
                    Ok(v) => {
                        pins = v;
                        true
                    }
                    Err(
                        e @ (CoreError::Internal
                        | CoreError::Busy
                        | CoreError::Timeout
                        | CoreError::StaleFence),
                    ) => return Err(e),
                    Err(_) => false,
                };
                let has_refs = pins.as_object().is_some_and(|v| !v.is_empty());
                if valid && has_refs && action == "web.fetch" {
                    let url = args["url"].as_str().ok_or(CoreError::Invalid)?;
                    let origin = core_domain::domains::external_bots::net::address(url, false)?
                        .origin()
                        .ascii_serialization();
                    for key in pins.as_object().ok_or(CoreError::Invalid)?.keys() {
                        let origins = tx.vault_url_origins(&self.vault, key).await?;
                        mismatch |= !origins.is_empty() && !origins.contains(&origin);
                    }
                }
                let device =
                    kind == "device" && !action.starts_with("cli.") && action != "device.wake";
                if device {
                    local_version = local_grant(tx, &id).await?;
                }
                let mut connector_needs_gate = true;
                if action == "connector.call" {
                    let meta = tx.assistant_connector(&id).await.ok();
                    connector_version = meta.as_ref().and_then(|r| r["version"].as_i64());
                    let tool_meta = meta
                        .as_ref()
                        .and_then(|r| r["tools"].as_array())
                        .and_then(|list| list.iter().find(|t| t["name"] == args["tool"]));
                    connector_needs_gate =
                        core_domain::domains::connectors::call_needs_approval(&args, tool_meta);
                }
                let resource_version = local_version.or(connector_version).unwrap_or(0);
                let group = tx
                    .check_group_tool(&self.bridge(), task, action, &args)
                    .await;
                let permitted = match group {
                    Ok(crate::domains::groups::ToolPermission::Allowed) => true,
                    Ok(crate::domains::groups::ToolPermission::ConsentRequired(_)) => false,
                    Err(
                        e @ (CoreError::Internal
                        | CoreError::Busy
                        | CoreError::Timeout
                        | CoreError::StaleFence),
                    ) => return Err(e),
                    Err(_) => false,
                };
                if permitted
                    && valid
                    && valid_plan(action, &args)
                    && (action != "connector.call"
                        || core_domain::domains::connectors::validate_call_risk(&args).is_ok())
                    && (!has_refs || s.private)
                    && (!device || local_version.is_some())
                {
                    let gate_required = rule.gate == ToolGate::Always
                        || (rule.gate == ToolGate::Standard && s.standard && connector_needs_gate);
                    approval = mismatch || gate_required;
                    if approval && !mismatch && covered(action) && s.private {
                        plan = running_plan(tx, task).await?;
                        approval = plan.is_none();
                    }
                    if approval
                        && !mismatch
                        && rule.gate == ToolGate::Standard
                        && catalog::missing(action, &intent.arguments)?.is_none()
                    {
                        let facts = approval_facts(&s, action, &args, "", resource_version);
                        remembered = tx.approval_rule(&facts).await?;
                    }
                    gate = if approval && remembered.is_none() {
                        Gate::Approval
                    } else {
                        Gate::Execute
                    };
                }
            }
        }
        let avatar = if action == "user.avatar" {
            Some(avatar_version(tx).await?)
        } else {
            None
        };
        let resource_version = local_version.or(connector_version).unwrap_or(0);
        Ok(Authorization {
            target_kind: kind.into(),
            target_id: id,
            policy_version: s.version.to_string(),
            facts: json!({"avatarVersion":avatar,"policyVersion":s.version,"modeVersion":s.mode_version,"resourceVersion":resource_version,"localVersion":local_version,"requireApproval":approval,
              "coveredByPlan":plan,"vaultVersions":pins,"secretOriginMismatch":mismatch,
              "rule":remembered,"private":s.private,"rememberDisabled":matches!(action,"plan.propose"|"user.avatar")}),
            grants: s.grants,
            gate,
        })
    }
    async fn inspect_tool<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        op: &Operation,
    ) -> Result<(Subject, Value)> {
        let row:Option<(String,String,String,Value,Value)>=get!(tx,
          "SELECT bot_id,conversation_id,canonical_envelope,arguments_json::jsonb,authorization_snapshot_json::jsonb FROM app.tool_calls
           WHERE wid=app.current_wid() AND id=$1 AND task_id=$2 AND version=$3 AND retention_stage=0 AND tool_name=$4 AND target_id=$5
           AND argument_hash=$6 AND status IN ('awaiting_approval','ready','executing') AND authorization_snapshot_json IS NOT NULL",
           &op.call_id,&op.task,op.version,&op.action,&op.target,&op.hash);
        let (bot, conv, env, args, snapshot) = row.ok_or(CoreError::Forbidden)?;
        let s = self.subject(tx, &op.task).await?;
        let rule = self.tools.rule(&op.action).ok_or(CoreError::Forbidden)?;
        let expected = canonical(
            &json!({"version":1,"callId":op.call_id,"botId":s.bot,"taskId":op.task,"capability":op.action,"targetId":op.target,"arguments":args}),
        );
        let mut connector_needs_gate = true;
        if op.action == "connector.call" {
            let meta = tx.assistant_connector(&op.target).await.ok();
            let live_ver = meta.as_ref().and_then(|r| r["version"].as_i64());
            let snap_ver = snapshot["resourceVersion"].as_i64().unwrap_or(0);
            if snap_ver > 0 && live_ver != Some(snap_ver) {
                return Err(CoreError::Forbidden);
            }
            let tool_meta = meta
                .as_ref()
                .and_then(|r| r["tools"].as_array())
                .and_then(|list| list.iter().find(|t| t["name"] == args["tool"]));
            connector_needs_gate =
                core_domain::domains::connectors::call_needs_approval(&args, tool_meta);
        }
        if expected != env
            || hash(&env) != op.hash
            || bot != s.bot
            || conv != s.conversation
            || args != json!(op.args)
            || args["action"] != op.action
            || (op.action == "user.avatar"
                && snapshot["avatarVersion"] != avatar_version(tx).await?)
            || snapshot["policyVersion"] != s.version
            || snapshot["modeVersion"] != s.mode_version
            || !s.permits(rule.scope)
            || !s.grants.permits(&op.action)?
            || matches!(rule.gate, ToolGate::Missing(_))
            || (rule.gate == ToolGate::Always
                || (rule.gate == ToolGate::Standard && s.standard && connector_needs_gate))
                && snapshot["requireApproval"] != true
                && !(s.private
                    && covered(&op.action)
                    && snapshot["secretOriginMismatch"] == false
                    && snapshot["coveredByPlan"].is_string()
                    && running_plan(tx, &op.task).await?.as_deref()
                        == snapshot["coveredByPlan"].as_str())
        {
            return Err(CoreError::Forbidden);
        }
        if snapshot["vaultVersions"] != json!({}) {
            if !s.private {
                return Err(CoreError::Forbidden);
            }
            match self.pins(tx, &args).await {
                Ok(v) if v == snapshot["vaultVersions"] => (),
                Err(
                    e @ (CoreError::Internal
                    | CoreError::Busy
                    | CoreError::Timeout
                    | CoreError::StaleFence),
                ) => return Err(e),
                _ => return Err(CoreError::Forbidden),
            }
        }
        Ok((s, snapshot))
    }
    pub(super) async fn verify_tool<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        op: &Operation,
    ) -> Result<Policy> {
        let (s, snapshot) = self.inspect_tool(tx, op).await?;
        let live:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.tool_calls c JOIN app.tasks t ON (t.wid,t.id)=(c.wid,c.task_id)
            JOIN app.run_lease l ON (l.wid,l.task_id,l.generation)=(t.wid,t.id,t.run_generation)
            WHERE c.id=$1 AND (c.status='ready' OR (c.status='executing' AND c.delivery_run=l.run_id))
            AND t.status='running' AND l.deadline_ms>$2)",&op.call_id,now());
        if !live {
            return Err(CoreError::Forbidden);
        }
        let resource_version = snapshot["resourceVersion"].as_i64().unwrap_or(0);
        if snapshot["requireApproval"] == true {
            if let Some(id) = snapshot["rule"].as_str() {
                if tx
                    .approval_rule_preview(&approval_facts(
                        &s,
                        &op.action,
                        &json!(op.args),
                        &op.hash,
                        resource_version,
                    ))
                    .await?
                    .as_deref()
                    != Some(id)
                {
                    return Err(CoreError::Forbidden);
                }
            } else {
                let approved:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.approvals WHERE tool_call_id=$1 AND argument_hash=$2 AND bot_policy_version=$3
                   AND ((status='approved' AND expires_at>$4) OR (status='consumed' AND EXISTS(SELECT FROM app.tool_calls WHERE id=$1 AND status='executing'))))",&op.call_id,&op.hash,s.version,now());
                if !approved {
                    return Err(CoreError::Forbidden);
                }
            }
        }
        self.bound_policy(tx, op, false).await
    }
    pub(super) async fn local_tool(
        &self,
        tx: &mut PgWrite,
        op: &Operation,
    ) -> Result<Option<ToolResult>> {
        let (s, snapshot) = self.inspect_tool(tx, op).await?;
        let args = json!(op.args);
        match tx
            .check_group_tool(&self.bridge(), &op.task, &op.action, &args)
            .await?
        {
            crate::domains::groups::ToolPermission::Allowed => (),
            crate::domains::groups::ToolPermission::ConsentRequired(_) => {
                return Err(CoreError::Forbidden);
            }
        }
        if snapshot["requireApproval"] == true && snapshot["rule"].is_null() {
            let resource_version = snapshot["resourceVersion"].as_i64().unwrap_or(0);
            tx.consume_approval(
                &op.call_id,
                &approval_facts(&s, &op.action, &args, &op.hash, resource_version),
                None,
            )
            .await?;
        }
        self.tools
            .local(
                self,
                tx,
                ToolContext {
                    operation: op,
                    bot: s.bot,
                    conversation: s.conversation,
                    session: s.session,
                    private: s.private,
                },
            )
            .await
    }
}
fn approval_facts(
    s: &Subject,
    tool: &str,
    args: &Value,
    hash: &str,
    resource: i64,
) -> approvals::Call {
    approvals::Call {
        bot: s.bot.clone(),
        tool: tool.into(),
        args: args.clone(),
        argument_hash: hash.into(),
        policy: s.version,
        resource,
        live: true,
        device: false,
        local_snapshot: None,
        local_active: None,
        mismatch: false,
        remember_disabled: matches!(tool, "plan.propose" | "user.avatar"),
    }
}

async fn local_grant<M: Send>(tx: &mut PgTx<M>, device: &str) -> Result<Option<i64>> {
    sqlx::query_scalar("SELECT g.policy_version FROM app.device_local_grants g JOIN app.devices d ON (d.wid,d.id)=(g.wid,g.device_id)
        WHERE g.wid=app.current_wid() AND g.device_id=$1 AND g.local_grant_id='shared' AND g.status='active' AND d.status='bound'
        AND g.workspace_id='personal' AND g.owner_user_id='local-owner' AND (d.workspace_id,d.owner_user_id)=(g.workspace_id,g.owner_user_id)")
        .bind(device).fetch_optional(tx.connection()).await.map_err(db_error)
}
impl Workspace {
    fn bound_policy<'a, M: Send>(
        &'a self,
        tx: &'a mut PgTx<M>,
        op: &'a Operation,
        remember: bool,
    ) -> Pending<'a, Policy> {
        Box::pin(async move {
            let (s, f) = self.inspect_tool(tx, op).await?;
            let local_snapshot = f["localVersion"].as_i64();
            let local_active = if local_snapshot.is_some() {
                local_grant(tx, &op.target).await?
            } else {
                None
            };
            if local_snapshot != local_active {
                return Err(CoreError::Forbidden);
            }
            let remember_disabled = f["rememberDisabled"] == true;
            if remember && remember_disabled {
                return Err(CoreError::Forbidden);
            }
            Ok(Policy {
                bot_version: s.version,
                resource_version: f["resourceVersion"].as_i64().ok_or(CoreError::Forbidden)?,
                local_active,
                local_snapshot,
                remember_disabled,
                mismatch: f["secretOriginMismatch"] == true,
                phone_allowed: s.private,
            })
        })
    }
}
impl ToolPolicy<PgRead> for Workspace {
    fn policy<'a>(
        &'a self,
        tx: &'a mut PgRead,
        op: &'a Operation,
        remember: bool,
    ) -> Pending<'a, Policy> {
        self.bound_policy(tx, op, remember)
    }
    fn secret<'a>(&'a self, tx: &'a mut PgRead, op: &'a Operation) -> Pending<'a, Option<Value>> {
        Box::pin(async move {
            self.verify_tool(tx, op).await?;
            Ok(None)
        })
    }
}
impl ToolPolicy<PgWrite> for Workspace {
    fn policy<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
        remember: bool,
    ) -> Pending<'a, Policy> {
        self.bound_policy(tx, op, remember)
    }
    fn secret<'a>(&'a self, tx: &'a mut PgWrite, op: &'a Operation) -> Pending<'a, Option<Value>> {
        Box::pin(self.device_material(tx, op))
    }
}
impl PgWrite {
    pub(super) async fn tool_retention(&mut self, id: &str) -> Result<Retention> {
        let row:Option<(i64,Option<String>)>=get!(self,"SELECT greatest(c.created_at,t.ended_at,a.settled),c.effect_key
          FROM app.tool_calls c JOIN app.tasks t ON (t.wid,t.id)=(c.wid,c.task_id)
          LEFT JOIN LATERAL (SELECT max(greatest(decided_at,consumed_at)) settled FROM app.approvals WHERE tool_call_id=c.id) a ON true
          WHERE c.wid=app.current_wid() AND c.id=$1 AND t.ended_at IS NOT NULL
          AND c.status IN ('succeeded','rejected','cancelled','failed')
          AND NOT EXISTS(SELECT FROM app.approvals WHERE tool_call_id=c.id AND status IN ('pending','approved'))
          AND NOT EXISTS(SELECT FROM app.outbox WHERE effect_key=c.effect_key AND state NOT IN ('sent','failed','cancelled'))
          AND NOT EXISTS(SELECT FROM app.pending_tool WHERE call_id=c.id)
          AND NOT EXISTS(SELECT FROM app.device_calls WHERE id=c.id AND status IN ('delivered','running','unknown'))",id);
        Ok(match row {
            Some((settled_ms, key)) => Retention::Eligible {
                settled_ms,
                receipt_key: key.map(|k| hash(&k)),
            },
            None => Retention::InUse,
        })
    }
}
impl ToolContext<'_> {
    pub fn record(&self) -> Value {
        let op = self.operation;
        json!({"id":op.call_id,"task_id":op.task,"conversation_id":self.conversation,"bot_id":self.bot,"argument_hash":op.hash,"tool_name":op.action,"arguments_json":json!(op.args).to_string()})
    }
}
impl PgWrite {
    pub async fn approved_plan(&mut self, task: &str) -> Result<Option<Value>> {
        sqlx::query_scalar("SELECT arguments_json::jsonb FROM app.tool_calls WHERE wid=app.current_wid() AND task_id=$1 AND tool_name='plan.propose' AND status='succeeded' AND retention_stage=0 ORDER BY created_at DESC,legacy_seq DESC LIMIT 1").bind(task).fetch_optional(self.connection()).await.map_err(db_error)
    }
}

fn valid_plan(action: &str, args: &Value) -> bool {
    let proposal = action == "plan.propose";
    if !proposal && action != "plan.update" {
        return true;
    }
    let text = |s: &Value, n: usize| {
        s.as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.encode_utf16().count() <= n)
    };
    let optional = |k: &str, n: usize| {
        args[k].is_null()
            || args[k]
                .as_str()
                .is_some_and(|s| s.encode_utf16().count() <= n)
    };
    (!proposal || text(&args["title"], 60))
        && optional("note", 80)
        && optional("summary", 160)
        && args["steps"].as_array().is_some_and(|v| {
            (2..=8).contains(&v.len())
                && v.iter().all(|step| {
                    text(&step["text"], 160)
                        && step["done"].is_boolean()
                        && (!proposal || step["done"] == false)
                })
        })
}
fn covered(action: &str) -> bool {
    matches!(action, "skill.delete" | "secret.delete")
}
// The latest proposal always supersedes the previous one. Check again on consumption.
async fn running_plan<M: Send>(tx: &mut PgTx<M>, task: &str) -> Result<Option<String>> {
    let row:Option<(String,Option<Value>)>=get!(tx,"WITH p AS (SELECT * FROM app.tool_calls WHERE wid=app.current_wid() AND task_id=$1 AND tool_name='plan.propose'
        ORDER BY created_at DESC,legacy_seq DESC LIMIT 1)
        SELECT p.id,(SELECT u.arguments_json::jsonb FROM app.tool_calls u WHERE u.wid=p.wid AND u.task_id=p.task_id
          AND u.tool_name='plan.update' AND u.status='succeeded' AND (u.created_at,u.legacy_seq)>(p.created_at,p.legacy_seq)
          ORDER BY u.created_at DESC,u.legacy_seq DESC LIMIT 1)
        FROM p WHERE p.status='succeeded' AND p.retention_stage=0 AND EXISTS(SELECT FROM app.approvals a
         WHERE (a.wid,a.tool_call_id,a.argument_hash)=(p.wid,p.id,p.argument_hash) AND a.status='consumed')",task);
    Ok(row.and_then(|(id, update)| {
        if let Some(v) = update
            && (!valid_plan("plan.update", &v)
                || v["summary"].as_str().is_some_and(|s| !s.trim().is_empty())
                || v["steps"]
                    .as_array()
                    .is_some_and(|s| s.iter().all(|x| x["done"] == true)))
        {
            return None;
        }
        Some(id)
    }))
}

async fn avatar_version<M: Send>(tx: &mut PgTx<M>) -> Result<i64> {
    Ok(val!(
        tx,
        "SELECT coalesce((SELECT version FROM app.user_preferences WHERE wid=app.current_wid() AND key='user.avatar'),0)"
    ))
}
