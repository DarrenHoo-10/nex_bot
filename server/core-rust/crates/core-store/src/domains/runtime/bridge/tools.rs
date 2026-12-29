//! Tool policies and live resource checks. A work item names only a ledger row.
//! Its caller, task, target and generation come from storage, never broker args.
use super::*;
use core_domain::{
    domains::runtime::{
        catalog::{self, Grants, Origin},
        source::Source,
    },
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
    pub remote: bool,
    pub scope: ToolScope,
    pub gate: ToolGate,
}
pub struct ToolContext<'a> {
    pub operation: &'a Operation,
    pub source: Source,
    pub public: bool,
    pub channel: Option<&'static str>,
    pub bot: String,
    pub conversation: String,
    pub session: String,
    pub private: bool,
}
impl<M: Send> PgTx<M> {
    /// D27 needs a positive local origin for restricted notes and destructive
    /// operations. Reuse D08's complete, cycle-checked set of parents.
    pub async fn memory_local_request(&mut self, task: &str) -> Result<bool> {
        let actor = self.tool_caller(task).await?;
        if actor.external
            || actor.public
            || actor.channel.is_some()
            || !matches!(
                actor.source,
                Source::OwnerChat | Source::PrivateTopic | Source::Job | Source::Delegated
            )
        {
            return Ok(false);
        }
        let conversation: String = val!(
            self,
            "SELECT conversation_id FROM app.tasks WHERE id=$1",
            task
        );
        let (trace, ids) = origin::lineage(self, Some(&conversation), task, true).await?;
        if trace != origin::Origin::Local {
            return Ok(false);
        }
        // routine_origins records the owner request that saved a schedule.
        // Only actual invocations (including earlier attempts) restrict a
        // descendant, even if an imported link is labelled as an owner.
        Ok(val!(self,"SELECT NOT EXISTS(
            SELECT FROM app.tasks t
            LEFT JOIN app.agent_task_links l ON (l.wid,l.task_id,l.bot_id)=(t.wid,t.id,t.bot_id)
            LEFT JOIN app.agent_topic_children c ON (c.wid,c.conversation_id)=(t.wid,t.conversation_id)
            WHERE t.id=ANY($1) AND (l.origin='routine'
             OR EXISTS(SELECT FROM app.external_bots b WHERE b.bot_id=t.bot_id)
             OR EXISTS(SELECT FROM app.routine_occurrences r WHERE (r.wid,r.task_id)=(t.wid,t.id))
             OR EXISTS(SELECT FROM app.routine_occurrence_attempts r WHERE (r.wid,r.task_id)=(t.wid,t.id))
             OR (c.root_conversation_id IS NOT NULL AND NOT EXISTS(SELECT FROM app.agent_topics a WHERE a.conversation_id=c.root_conversation_id))
            ))",&ids))
    }
}
impl ToolGate {
    fn label(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Standard => "standard",
            Self::Always => "always",
            Self::Missing(_) => "missing",
        }
    }
}
pub trait ToolBindings: Send + Sync {
    fn model_media<'a>(
        &'a self,
        _run: &'a Run,
        _reference: &'a str,
        _offset: u64,
        _limit: u32,
        _call: &'a Call,
    ) -> Pending<'a, (String, bool)> {
        Box::pin(async { Err(CoreError::NotFound) })
    }
    fn prompt_devices<'a>(&'a self, _tx: &'a mut PgWrite, _phone: bool) -> Pending<'a, Vec<Value>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Normalize the selector only. D27 resolves its type and current state.
    fn memory_target(&self, _action: &str, _args: &Value) -> Result<Value> {
        Err(CoreError::Forbidden)
    }
    fn queue_approval<'a>(
        &'a self,
        _w: &'a Workspace,
        _tx: &'a mut PgWrite,
        _id: &'a str,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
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
    channel: Option<&'static str>,
    public: bool,
    grants: Grants,
}
impl Subject {
    fn secret_channel(&self) -> Option<&'static str> {
        match self.grants.source {
            Source::ChannelOwner => self.channel,
            Source::Job | Source::Routine | Source::Delegated => Some("app"),
            Source::OwnerChat | Source::PrivateTopic if self.private => Some("app"),
            _ => None,
        }
    }
    fn permits(&self, scope: ToolScope) -> bool {
        match scope {
            ToolScope::Task => true,
            ToolScope::Owner => self.owner,
            ToolScope::Private => self.private,
        }
    }
}
// Both proposal and revalidation derive the gate from the very row
// captured in the review. No second query can race the reviewed level.
fn effective_gate(
    action: &str,
    args: &Value,
    review: &Value,
    connector_tool: Option<&Value>,
    baseline: ToolGate,
) -> ToolGate {
    use core_domain::domains::runtime::risk;
    match action {
        "memory.access" if review["after"].as_str() < review["before"].as_str() => ToolGate::Always,
        "device.computer" if args["risk"] == "dangerous" => ToolGate::Always,
        "device.computer"
            if core_domain::domains::devices::device_read(action, args["operation"].as_str()) =>
        {
            ToolGate::Direct
        }
        "device.exec" => {
            if args["risk"] == "dangerous"
                || risk::command_needs_approval(
                    args["command"].as_str().unwrap_or_default(),
                    args["risk"] == "standard",
                )
            {
                ToolGate::Standard
            } else {
                ToolGate::Direct
            }
        }
        "connector.call" => {
            if args["risk"] == "dangerous" || risk::connector_needs_approval(args, connector_tool) {
                ToolGate::Standard
            } else {
                ToolGate::Direct
            }
        }
        "cli.start" | "cli.send" | "cli.interrupt" | "agent.create" | "agent.update"
        | "memory.delete" | "memory.forget" | "skill.delete" | "secret.delete" => {
            ToolGate::Standard
        }
        _ => baseline,
    }
}

async fn connector_info<M: Send>(
    tx: &mut PgTx<M>,
    action: &str,
    args: &Value,
) -> Result<(Option<i64>, Option<Value>)> {
    if action != "connector.call" {
        return Ok((None, None));
    }
    let Some(connector_id) = args["connectorId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok((None, None));
    };
    let tool_name = args["tool"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match tx.assistant_connector(connector_id).await {
        Ok(connector) => {
            let version = connector["version"].as_i64();
            let tool = tool_name.and_then(|name| {
                connector["tools"]
                    .as_array()
                    .and_then(|list| list.iter().find(|item| item["name"] == name))
                    .cloned()
            });
            Ok((version, tool))
        }
        Err(
            CoreError::Invalid
            | CoreError::Forbidden
            | CoreError::Unauthorized
            | CoreError::NotFound
            | CoreError::Legacy { .. },
        ) => Ok((None, None)),
        Err(e) => Err(e),
    }
}
fn target(action: &str, args: &Value, bot: &str) -> (&'static str, String) {
    let mut kind = "connector";
    let field = |name: &str| args[name].as_str().filter(|s| !s.trim().is_empty());
    let target = match action {
        "user.avatar" => "local-owner",
        "agent.delegate" | "agent.update" => field("botId").unwrap_or(action),
        "device.inventory" | "device.linux_command" => action,
        a if a.starts_with("cli.") => {
            kind = "device";
            field("deviceId")
                .map(str::trim)
                .or_else(|| {
                    field("key")
                        .and_then(|k| k.split_once(':').map(|(d, _)| d))
                        .filter(|d| !d.is_empty())
                })
                .unwrap_or(action)
        }
        a if a.starts_with("device.") => {
            kind = "device";
            field("deviceId")
                .map(str::trim)
                .or_else(|| field("key").map(str::trim))
                .unwrap_or(action)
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
fn needs_local_grant(kind: &str, action: &str) -> bool {
    kind == "device" && !action.starts_with("cli.") && action != "device.wake"
}
fn local_pin(snapshot: &Value) -> Result<Option<i64>> {
    let current = snapshot.get("localVersion");
    let legacy = snapshot.get("localPolicyVersion");
    if matches!((current, legacy), (Some(a), Some(b)) if a != b) {
        return Err(CoreError::Forbidden);
    }
    match current.or(legacy) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().map(Some).ok_or(CoreError::Forbidden),
    }
}
impl Workspace {
    pub(super) async fn tool_grants<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        bot: &str,
        task: Option<(&str, &Caller)>,
    ) -> Result<Grants> {
        // Legacy policyTools grants the catalog to every active local bot.
        // A stored tools list predates later universal capabilities.
        let active:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.bot_policies p JOIN app.bots b ON (b.wid,b.id,b.workspace_id,b.owner_user_id)=(p.wid,p.bot_id,p.workspace_id,p.owner_user_id)
          WHERE p.wid=app.current_wid() AND p.bot_id=$1 AND b.status='active' AND p.owner_user_id='local-owner' AND p.workspace_id='personal'
          AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(p.wid,p.bot_id)))",bot);
        let mut allowed = vec![];
        let mut phone = false;
        let mut avatar = false;
        let (source, origin) = task.map_or((Source::Unknown, Origin::Delegated), |(_, c)| {
            (c.source, c.role)
        });
        if let Some((task, caller)) = task
            && active
        {
            for name in catalog::actions()? {
                if caller.permits(name) && self.tools.rule(name).is_some() {
                    allowed.push(name.to_string())
                }
            }
            if caller.permits("user.avatar") && !caller.public {
                (phone, avatar) = client_input(tx, task).await?;
            }
        }
        let standard = tx
            .approval_mode(bot)
            .await?
            .is_some_and(|(mode, _)| mode == "standard");
        Ok(Grants {
            source,
            allowed,
            origin,
            phone,
            avatar,
            standard,
        })
    }
    async fn subject<M: Send>(&self, tx: &mut PgTx<M>, task: &str) -> Result<Subject> {
        type Row = (String, String, String, i64, Option<String>, Option<i64>);
        let (bot,conversation,session,version,mode,mode_version):Row=get!(tx,
          "SELECT b.id,c.id,t.authorized_session_id,p.version,a.mode,a.version
          FROM app.tasks t JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
          JOIN app.conversations c ON (c.wid,c.id,c.bot_id)=(t.wid,t.conversation_id,t.bot_id)
          JOIN app.bot_policies p ON (p.wid,p.bot_id)=(t.wid,t.bot_id)
          LEFT JOIN app.agent_approval_settings a ON (a.wid,a.bot_id)=(t.wid,t.bot_id)
          WHERE t.wid=app.current_wid() AND t.id=$1 AND t.ended_at IS NULL AND t.status IN ('running','awaiting_approval','queued')
          AND b.status='active' AND c.status='open' AND b.workspace_id='personal' AND b.owner_user_id='local-owner'
          AND (t.workspace_id,t.owner_user_id)=(b.workspace_id,b.owner_user_id)
          AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.bot_id=b.id)
          AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)",task).ok_or(CoreError::Forbidden)?;
        let caller = tx.tool_caller(task).await?;
        let owner = caller.source.owner();
        let private =
            owner && !session.is_empty() && tx.projected_version(&session).await?.is_some();
        let grants = self.tool_grants(tx, &bot, Some((task, &caller))).await?;
        Ok(Subject {
            bot,
            conversation,
            session,
            owner,
            private,
            version,
            mode_version: mode_version.unwrap_or(0),
            channel: caller.channel,
            public: caller.public,
            standard: mode.as_deref() == Some("standard"),
            grants,
        })
    }
    async fn review_memory<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        s: &Subject,
        task: &str,
        action: &str,
        args: &Value,
    ) -> Result<Value> {
        if !action.starts_with("memory.") {
            return Ok(Value::Null);
        }
        if matches!(
            s.grants.source,
            Source::Unknown | Source::ExternalBot | Source::Group | Source::Finance
        ) || (s.owner && !s.private)
        {
            return Err(CoreError::Forbidden);
        }
        let (origin, ids) = origin::lineage(tx, Some(&s.conversation), task, true).await?;
        if origin!=origin::Origin::Local || val!(tx,"SELECT EXISTS(
           SELECT FROM app.tasks t JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
           WHERE t.wid=app.current_wid() AND t.id=ANY($1) AND (b.status<>'active'
              OR EXISTS(SELECT FROM app.external_bots x WHERE x.wid=t.wid AND x.bot_id=b.id)
              OR EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)
              OR EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='tasks' AND h.id=t.id) OR (h.kind='bots' AND h.id=t.bot_id))))",&ids) {
            return Err(CoreError::Forbidden)
        }
        // This branch cannot attest a private receiver incarnation. A
        // channel marker must not grant private memory or management.
        let public = s.public || s.channel.is_some();
        let session = if s.private {
            tx.projected_version(&s.session).await?
        } else {
            None
        };
        let mut facts =
            if action == "memory.access" || (action == "memory.delete" && args["purge"] == true) {
                let target = self.tools.memory_target(action, args)?;
                tx.memory_review(task, &s.bot, public, action == "memory.access", &target)
                    .await?
            } else {
                json!({})
            };
        facts["origin"] = json!(hash(&canonical(&json!([
            s.bot,
            s.conversation,
            s.session,
            session,
            format!("{:?}", s.grants.source),
            format!("{:?}", s.grants.origin),
            public,
            ids
        ]))));
        Ok(facts)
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
        let mut review = Value::Null;
        let mut requested = None;
        let mut remembered = None;
        let mut plan = None;
        if let Some(rule) = rule
            && s.grants.permits(action)?
            && valid_metadata(&args, s.public)
        {
            if let ToolGate::Missing(owner) = rule.gate {
                gate = Gate::Unavailable(owner)
            } else if s.permits(rule.scope) {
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
                let device = needs_local_grant(kind, action);
                if device {
                    local_version = local_grant(tx, &id).await?;
                }
                let (conn_version, conn_tool) = connector_info(tx, action, &args).await?;
                connector_version = conn_version;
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
                let review_valid = if permitted && valid {
                    match self.review_memory(tx, &s, task, action, &args).await {
                        Ok(value) => {
                            review = value;
                            true
                        }
                        Err(
                            CoreError::Invalid
                            | CoreError::Forbidden
                            | CoreError::Unauthorized
                            | CoreError::NotFound
                            | CoreError::Legacy { .. }
                            | CoreError::Conflict
                            | CoreError::TooLarge,
                        ) => false,
                        Err(e) => return Err(e),
                    }
                } else {
                    false
                };
                if review_valid
                    && valid_plan(action, &args)
                    && (!has_refs || s.secret_channel().is_some())
                    && (!device || local_version.is_some())
                {
                    let required =
                        effective_gate(action, &args, &review, conn_tool.as_ref(), rule.gate);
                    requested = Some(required.label());
                    approval = mismatch
                        || required == ToolGate::Always
                        || (required == ToolGate::Standard && s.standard);
                    if approval && !mismatch && covered(action) && s.private {
                        plan = running_plan(tx, task).await?;
                        approval = plan.is_none();
                    }
                    if approval
                        && !mismatch
                        && required == ToolGate::Standard
                        && catalog::missing(action, &intent.arguments)?.is_none()
                    {
                        let resource_version = local_version.or(connector_version).unwrap_or(0);
                        let facts =
                            approval_facts(&s, action, &args, "", local_version, resource_version);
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
        let mut facts = json!({"avatarVersion":avatar,"policyVersion":s.version,"modeVersion":s.mode_version,"resourceVersion":resource_version,"localVersion":local_version,"requireApproval":approval,
              "coveredByPlan":plan,"vaultVersions":pins,"secretOriginMismatch":mismatch,
              "rule":remembered,"private":s.private,"channel":s.channel,"public":s.public,"rememberDisabled":mismatch || matches!(action,"plan.propose"|"user.avatar"|"memory.access") || (action == "device.computer" && args["risk"] == "dangerous")});
        if action.starts_with("memory.") {
            facts["memoryReview"] = review;
            facts["requestedGate"] = json!(requested);
        }
        Ok(Authorization {
            target_kind: kind.into(),
            target_id: id,
            policy_version: s.version.to_string(),
            facts,
            grants: s.grants,
            gate,
        })
    }
    async fn inspect_tool<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        op: &Operation,
    ) -> Result<(Subject, Value, Policy)> {
        let row:Option<(String,String,String,Value,Value,bool)>=get!(tx,
          "SELECT bot_id,conversation_id,canonical_envelope,arguments_json::jsonb,authorization_snapshot_json::jsonb,
           EXISTS(SELECT FROM app.legacy_approval_proof old WHERE old.wid=app.current_wid() AND old.tool_call_id=$1)
           FROM app.tool_calls
           WHERE wid=app.current_wid() AND id=$1 AND task_id=$2 AND version=$3 AND retention_stage=0 AND tool_name=$4 AND target_id=$5
           AND argument_hash=$6 AND status IN ('awaiting_approval','ready','executing') AND authorization_snapshot_json IS JSON OBJECT WITH UNIQUE KEYS",
           &op.call_id,&op.task,op.version,&op.action,&op.target,&op.hash);
        let (bot, conv, env, args, snapshot, imported) = row.ok_or(CoreError::Forbidden)?;
        let snapshot = if imported {
            crate::domains::approvals::legacy::snapshot(tx, &op.call_id).await?
        } else {
            snapshot
        };
        let s = self.subject(tx, &op.task).await?;
        let rule = self.tools.rule(&op.action).ok_or(CoreError::Forbidden)?;
        let expected = canonical(
            &json!({"version":1,"callId":op.call_id,"botId":s.bot,"taskId":op.task,"capability":op.action,"targetId":op.target,"arguments":args}),
        );
        if expected != env
            || hash(&env) != op.hash
            || bot != s.bot
            || conv != s.conversation
            || args != json!(op.args)
            || args["action"] != op.action
            || !valid_metadata(&args, s.public)
            || (op.action == "user.avatar"
                && snapshot["avatarVersion"] != avatar_version(tx).await?)
            || snapshot.get("channel") != Some(&json!(s.channel))
            || snapshot["public"].as_bool() != Some(s.public)
            || !snapshot["requireApproval"].is_boolean()
            || (imported
                && (!s.private
                    || s.public
                    || s.channel.is_some()
                    || !matches!(s.grants.source, Source::OwnerChat | Source::PrivateTopic)))
            || snapshot["policyVersion"] != s.version
            || snapshot["modeVersion"] != s.mode_version
            || !s.permits(rule.scope)
            || !s.grants.permits(&op.action)?
            || matches!(rule.gate, ToolGate::Missing(_))
        {
            return Err(CoreError::Forbidden);
        }
        let review = self
            .review_memory(tx, &s, &op.task, &op.action, &args)
            .await
            .map_err(|e| match e {
                CoreError::Legacy { .. }
                | CoreError::Invalid
                | CoreError::Conflict
                | CoreError::TooLarge => CoreError::Forbidden,
                other => other,
            })?;
        let (connector_version, conn_tool) = connector_info(tx, &op.action, &args).await?;
        let required = effective_gate(&op.action, &args, &review, conn_tool.as_ref(), rule.gate);
        if (op.action.starts_with("memory.")
            && (snapshot["memoryReview"] != review
                || snapshot["requestedGate"] != required.label()
                || snapshot["coveredByPlan"].is_string()
                || op.action == "memory.access"
                    && (snapshot["rule"].is_string() || snapshot["rememberDisabled"] != true)))
            || (required == ToolGate::Always || (required == ToolGate::Standard && s.standard))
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
            if s.secret_channel().is_none() {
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
        // Proposal, remembered rule and dispatch must refer to the same live grant.
        // A missing device pin must never fall back to a version-zero rule.
        let local_snapshot = local_pin(&snapshot)?;
        let (kind, _) = target(&op.action, &args, &s.bot);
        let local_active = if needs_local_grant(kind, &op.action) {
            Some(
                local_grant(tx, &op.target)
                    .await?
                    .ok_or(CoreError::Forbidden)?,
            )
        } else {
            None
        };
        let resource_version = local_active.or(connector_version).unwrap_or(0);
        if local_snapshot != local_active || snapshot["resourceVersion"] != resource_version {
            return Err(CoreError::Forbidden);
        }
        let policy = Policy {
            bot_version: s.version,
            resource_version,
            local_active,
            local_snapshot,
            remember_disabled: snapshot["rememberDisabled"] == true,
            mismatch: snapshot["secretOriginMismatch"] == true,
            phone_allowed: s.private && s.grants.phone,
        };
        Ok((s, snapshot, policy))
    }
    pub(super) async fn verify_tool<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        op: &Operation,
    ) -> Result<Policy> {
        let (s, snapshot, policy) = self.inspect_tool(tx, op).await?;
        let live:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.tool_calls c JOIN app.tasks t ON (t.wid,t.id)=(c.wid,c.task_id)
            JOIN app.run_lease l ON (l.wid,l.task_id,l.generation)=(t.wid,t.id,t.run_generation)
            WHERE c.id=$1 AND (c.status='ready' OR (c.status='executing' AND c.delivery_run=l.run_id))
            AND t.status='running' AND l.deadline_ms>$2)",&op.call_id,now());
        if !live {
            return Err(CoreError::Forbidden);
        }
        if snapshot["requireApproval"] == true {
            if let Some(id) = snapshot["rule"].as_str() {
                if policy.mismatch
                    || policy.remember_disabled
                    || tx
                        .approval_rule_preview(&approval_facts(
                            &s,
                            &op.action,
                            &json!(op.args),
                            &op.hash,
                            policy.local_active,
                            policy.resource_version,
                        ))
                        .await?
                        .as_deref()
                        != Some(id)
                {
                    return Err(CoreError::Forbidden);
                }
            } else {
                // Only the same effect may reuse approval, and only after a
                // definite NotExecuted returned a read-only call to ready.
                let retryable = self.tools.rule(&op.action).is_some_and(|rule| rule.remote)
                    && effects::retryable_read(op);
                let approved:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.approvals a
                    JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id)
                    JOIN app.outbox o ON (o.wid,o.effect_key)=(c.wid,c.effect_key) AND o.payload_ref=c.id AND o.kind=$6
                    WHERE a.wid=app.current_wid() AND a.tool_call_id=$1 AND a.argument_hash=$2 AND a.bot_policy_version=$3
                    AND ((a.status='approved' AND a.expires_at>$4 AND c.status='ready' AND o.state='claimed' AND o.attempts=0)
                      OR (a.status='consumed' AND a.effect_key=c.effect_key AND
                        ((c.status='executing' AND o.state='sending') OR
                         ($5 AND c.status='ready' AND o.state='claimed' AND o.attempts>0)))))",
                    &op.call_id,&op.hash,s.version,now(),retryable,TOOLS);
                if !approved {
                    return Err(CoreError::Forbidden);
                }
            }
        }
        Ok(policy)
    }
    pub(super) async fn start_approved_tool(
        &self,
        tx: &mut PgWrite,
        op: &Operation,
        key: &EffectKey,
    ) -> Result<()> {
        let (s, snapshot, policy) = self.inspect_tool(tx, op).await?;
        if snapshot["requireApproval"] != true || !snapshot["rule"].is_null() {
            return Ok(());
        }
        let rule = self.tools.rule(&op.action).ok_or(CoreError::Forbidden)?;
        // The same transaction already verified the approval under lock_workflow.
        // Only a proven read retry may arrive here after the first sending attempt.
        let (device, retry): (bool, bool) = get!(
            tx,
            "SELECT c.target_kind='device',o.attempts>1
            FROM app.tool_calls c JOIN app.outbox o ON (c.wid,c.effect_key)=(o.wid,o.effect_key)
            WHERE c.wid=app.current_wid() AND c.id=$1 AND o.effect_key=$2 AND o.kind=$3
              AND c.status='executing' AND o.state='sending' AND o.payload_ref=c.id",
            &op.call_id,
            key.as_str(),
            TOOLS
        )
        .ok_or(CoreError::Forbidden)?;
        if retry {
            if !rule.remote || !effects::retryable_read(op) {
                return Err(CoreError::Forbidden);
            }
            return self.verify_tool(tx, op).await.map(|_| ());
        }
        let mut facts = approval_facts(
            &s,
            &op.action,
            &json!(op.args),
            &op.hash,
            policy.local_active,
            policy.resource_version,
        );
        facts.device = device;
        let effect = (rule.remote || device).then(|| Effect {
            wid: tx.context().wid(),
            key: key.clone(),
            kind: TOOLS.into(),
            payload_ref: op.call_id.clone(),
            due_ms: now(),
        });
        tx.consume_approval(&op.call_id, &facts, effect).await
    }

    pub(super) async fn local_tool(
        &self,
        tx: &mut PgWrite,
        op: &Operation,
    ) -> Result<Option<ToolResult>> {
        let (s, _, _) = self.inspect_tool(tx, op).await?;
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
        self.tools
            .local(
                self,
                tx,
                ToolContext {
                    operation: op,
                    source: s.grants.source,
                    public: s.public,
                    channel: s.channel,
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
    local: Option<i64>,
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
        device: local.is_some(),
        local_snapshot: local,
        local_active: local,
        mismatch: false,
        remember_disabled: matches!(tool, "plan.propose" | "user.avatar" | "memory.access")
            || (tool == "device.computer" && args["risk"] == "dangerous"),
    }
}

// The latest accepted input can be a system notification or come from a
// different client. Both sessions must still be signed-in owner clients.
pub(in crate::domains::runtime) async fn client_input<M: Send>(
    tx: &mut PgTx<M>,
    task: &str,
) -> Result<(bool, bool)> {
    Ok(get!(
        tx,
        "WITH input AS (
           SELECT t.wid,t.authorized_session_id AS auth,i.sender_session_id AS sender,i.content_json::jsonb AS body
           FROM app.tasks t JOIN app.conversation_inputs i
             ON (i.wid,i.task_id,i.bot_id,i.conversation_id)=(t.wid,t.id,t.bot_id,t.conversation_id)
           WHERE t.wid=app.current_wid() AND t.id=$1 AND i.status='accepted'
           ORDER BY i.input_seq DESC LIMIT 1)
         SELECT count(*) FILTER (WHERE client)=2, count(*) FILTER (WHERE client OR local_session)=2
         FROM input i CROSS JOIN LATERAL unnest(ARRAY[i.auth,i.sender]) AS required(id)
         CROSS JOIN LATERAL (SELECT required.id='external-bot' AS local_session, EXISTS(
           SELECT FROM app.user_sessions s
           JOIN app.client_sessions c ON (c.wid,c.session_id)=(s.wid,s.id)
           JOIN app.memberships m ON (m.wid,m.workspace_id,m.user_id)=(s.wid,s.workspace_id,s.user_id)
           JOIN app.users u ON (u.wid,u.id)=(s.wid,s.user_id)
           WHERE s.wid=i.wid AND s.id=required.id AND s.workspace_id='personal' AND s.user_id='local-owner'
             AND s.protocol='native-v1' AND s.revoked_at IS NULL AND s.expires_at>$2
             AND u.status='active' AND m.status='active' AND btrim(c.name)<>''
             AND NOT EXISTS(SELECT FROM app.stock_finance_sessions f WHERE (f.wid,f.session_id)=(s.wid,s.id))
         ) AS client) state WHERE i.body->>'role' IS DISTINCT FROM 'system'",
        task,
        now()
    ).unwrap_or_default())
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
            let (_, _, policy) = self.inspect_tool(tx, op).await?;
            if remember && policy.remember_disabled {
                return Err(CoreError::Forbidden);
            }
            Ok(policy)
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

fn valid_metadata(args: &Value, public: bool) -> bool {
    (args["action"] != "memory.delete" || args.get("purge").is_none_or(Value::is_boolean))
        && args
            .get("risk")
            .is_none_or(|risk| matches!(risk.as_str(), Some("standard" | "dangerous")))
        && args.get("riskReason").is_none_or(|reason| {
            reason
                .as_str()
                .is_some_and(|s| s.encode_utf16().count() <= 500)
        })
        && !(public
            && matches!(args["action"].as_str(), Some("cli.start" | "cli.send"))
            && args.get("team").is_some_and(|v| !v.is_null() && v != false))
        && !(public && args["action"] == "memory.core.update" && args["scope"] == "workspace")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_grant_pins_reject_ambiguous_or_malformed_versions() {
        assert_eq!(local_pin(&json!({})), Ok(None));
        assert_eq!(local_pin(&json!({"localVersion":null})), Ok(None));
        for snapshot in [
            json!({"localVersion":3}),
            json!({"localPolicyVersion":3}),
            json!({"localVersion":3,"localPolicyVersion":3}),
        ] {
            assert_eq!(local_pin(&snapshot), Ok(Some(3)));
        }
        for snapshot in [
            json!({"localVersion":3,"localPolicyVersion":4}),
            json!({"localVersion":null,"localPolicyVersion":3}),
            json!({"localVersion":3,"localPolicyVersion":null}),
            json!({"localPolicyVersion":"3"}),
            json!({"localVersion":false}),
        ] {
            assert_eq!(local_pin(&snapshot), Err(CoreError::Forbidden));
        }
    }

    #[test]
    fn purge_and_ordinary_deletion_do_not_share_approval_rules() {
        assert!(approvals::rememberable("memory.access", false).is_err());
        let mut args = json!({"action":"memory.delete","ref":"memory:doc"});
        assert_eq!(approvals::scope(&args).unwrap().action, "memory.delete");
        args["purge"] = json!(true);
        assert_eq!(approvals::scope(&args).unwrap().action, "memory.forget");
        assert!(!covered("memory.delete"));
        assert!(!covered("memory.forget"));
        args["purge"] = json!("true");
        assert!(!valid_metadata(&args, false));
    }

    #[test]
    fn public_team_and_workspace_updates_are_not_authorized_by_the_action_alone() {
        for action in ["cli.start", "cli.send"] {
            assert!(!valid_metadata(&json!({"action":action,"team":true}), true));
            assert!(valid_metadata(&json!({"action":action}), true));
        }
        assert!(!valid_metadata(
            &json!({"action":"memory.core.update","scope":"workspace"}),
            true
        ));
        assert!(valid_metadata(
            &json!({"action":"memory.core.update","scope":"bot"}),
            true
        ));
        assert!(!valid_metadata(&json!({"risk":"high"}), false));
        assert!(!valid_metadata(
            &json!({"riskReason":"a".repeat(501)}),
            false
        ));
        assert!(valid_metadata(
            &json!({"risk":"dangerous","riskReason":"required"}),
            false
        ));
    }

    #[test]
    fn effective_gate_aligns_with_risk_classifier_and_preserves_computer_guardrail() {
        let empty = Value::Null;
        // device.exec: ordinary read-only commands pass directly; risky commands require Standard.
        assert_eq!(
            effective_gate(
                "device.exec",
                &json!({"action":"device.exec","command":"ls -la"}),
                &empty,
                None,
                ToolGate::Standard,
            ),
            ToolGate::Direct
        );
        assert_eq!(
            effective_gate(
                "device.exec",
                &json!({"action":"device.exec","command":"rm -rf tmp","risk":"standard"}),
                &empty,
                None,
                ToolGate::Standard,
            ),
            ToolGate::Standard
        );
        assert_eq!(
            effective_gate(
                "device.exec",
                &json!({"action":"device.exec","command":"ls -la","risk":"dangerous"}),
                &empty,
                None,
                ToolGate::Standard,
            ),
            ToolGate::Standard
        );

        // device.computer: dangerous stays Always; read-only stays Direct; mutations stay Standard.
        assert_eq!(
            effective_gate(
                "device.computer",
                &json!({"action":"device.computer","operation":"click","risk":"dangerous"}),
                &empty,
                None,
                ToolGate::Standard,
            ),
            ToolGate::Always
        );
        assert_eq!(
            effective_gate(
                "device.computer",
                &json!({"action":"device.computer","operation":"get_window_state"}),
                &empty,
                None,
                ToolGate::Standard,
            ),
            ToolGate::Direct
        );
        assert_eq!(
            effective_gate(
                "device.computer",
                &json!({"action":"device.computer","operation":"click"}),
                &empty,
                None,
                ToolGate::Standard,
            ),
            ToolGate::Standard
        );

        // connector.call: readOnlyHint allows safe queries, while destructiveHint / verbs / SQL / dangerous gate.
        let read_tool = json!({"name":"search","annotations":{"readOnlyHint":true}});
        let destructive_tool =
            json!({"name":"search","annotations":{"readOnlyHint":true,"destructiveHint":true}});
        assert_eq!(
            effective_gate(
                "connector.call",
                &json!({"action":"connector.call","tool":"search"}),
                &empty,
                Some(&read_tool),
                ToolGate::Standard,
            ),
            ToolGate::Direct
        );
        assert_eq!(
            effective_gate(
                "connector.call",
                &json!({"action":"connector.call","tool":"search"}),
                &empty,
                Some(&destructive_tool),
                ToolGate::Standard,
            ),
            ToolGate::Standard
        );
        assert_eq!(
            effective_gate(
                "connector.call",
                &json!({"action":"connector.call","tool":"execute_query","parameters":{"sql":"DELETE FROM notes"},"risk":"standard"}),
                &empty,
                Some(&read_tool),
                ToolGate::Standard,
            ),
            ToolGate::Standard
        );
        assert_eq!(
            effective_gate(
                "connector.call",
                &json!({"action":"connector.call","tool":"sendEmail","risk":"standard"}),
                &empty,
                Some(&read_tool),
                ToolGate::Standard,
            ),
            ToolGate::Standard
        );

        // cli mutations, agent mutations, and both ordinary + purge memory.delete require Standard.
        for action in [
            "cli.start",
            "cli.send",
            "cli.interrupt",
            "agent.create",
            "agent.update",
            "memory.delete",
        ] {
            assert_eq!(
                effective_gate(
                    action,
                    &json!({"action": action}),
                    &empty,
                    None,
                    ToolGate::Direct,
                ),
                ToolGate::Standard,
                "{action}"
            );
        }
        assert_eq!(
            effective_gate(
                "memory.delete",
                &json!({"action":"memory.delete","purge":true}),
                &empty,
                None,
                ToolGate::Standard,
            ),
            ToolGate::Standard
        );
    }
}
