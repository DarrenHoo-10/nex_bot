//! Trusted D23/D13 read and scope helpers for D08 `cli.*` broker tools.
//! Every query enforces workspace RLS and matches legacy ownership rules.
use super::settings::{conflict, invalid};
use super::*;
use crate::domains::groups::ToolPermission;
use core_domain::domains::{
    groups,
    routines::trusted,
    runtime::{catalog::Origin, source::Source},
};
use std::collections::{HashMap, HashSet};

pub const WAITING_SESSION_ERROR: &str =
    "该会话正在等待用户处理授权或提问，请先让用户在 Agent 区处理后再继续";

/// The evidence retained across the remote check contains no credential.
#[derive(Clone, PartialEq, Eq)]
pub struct BotFinance {
    pub task: String,
    pub session: String,
    pub instance: String,
    lineage: Vec<String>,
    stamp: String,
    version: i64,
    role: Origin,
    topic: Option<String>,
    public: bool,
    current_stamp: String,
}

impl BotFinance {
    pub fn binding_version(&self) -> (&str, i64) {
        (&self.stamp, self.version)
    }
}

impl<M: Send> PgTx<M> {
    pub async fn bot_finance(&mut self, task: &str) -> Result<Option<BotFinance>> {
        let caller = self.tool_caller(task).await?;
        if caller.source != Source::Finance {
            return Ok(None);
        }
        self.bot_finance_lineage(task, &caller).await.map(Some)
    }

    // Identify the original session only. The D21 proof is still required for
    // the actual task (including a job with a distinct internal session).
    async fn bot_finance_lineage(
        &mut self,
        task: &str,
        caller: &crate::domains::runtime::bridge::Caller,
    ) -> Result<BotFinance> {
        use crate::domains::runtime::bridge::origin;
        if caller.external || caller.channel.is_some() || caller.role == Origin::Group {
            return Err(CoreError::Forbidden);
        }
        let (trace, lineage) = origin::lineage(self, None, task, true).await?;
        if trace != origin::Origin::Local {
            return Err(CoreError::Forbidden);
        }
        // Count all roots, including those with no Stock credential. Filtering
        // by grant first would let a mixed delegation hide a second root.
        let roots:Vec<String>=sqlx::query_scalar(
            "SELECT t.id FROM app.tasks t WHERE t.wid=app.current_wid() AND t.id=ANY($1)
               AND NOT EXISTS(SELECT FROM app.a2a_messages a WHERE (a.wid,a.child_task_id)=(t.wid,t.id))
               AND NOT EXISTS(SELECT FROM app.agent_jobs j WHERE (j.wid,j.conversation_id)=(t.wid,t.conversation_id)
                   AND j.origin_task_id IS NOT NULL)")
            .bind(&lineage).fetch_all(self.connection()).await.map_err(db_error)?;
        let [root] = roots.as_slice() else {
            return Err(CoreError::Forbidden);
        };
        let row:Option<(String,String,String)>=sqlx::query_as(
            "SELECT f.session_id,f.instance_id,f.grant_id FROM app.tasks t
             JOIN app.stock_finance_sessions f ON (f.wid,f.session_id)=(t.wid,t.authorized_session_id)
             JOIN app.agent_roles r ON (r.wid,r.workspace_id,r.owner_user_id,r.bot_id)=(t.wid,t.workspace_id,t.owner_user_id,t.bot_id)
             WHERE t.wid=app.current_wid() AND t.id=$1 AND r.role='finance_assistant'
               AND f.history_active AND f.session_id NOT IN ('','desktop-owner')
               AND NOT EXISTS(SELECT FROM app.chat_erase_batch a WHERE a.wid=t.wid AND a.kind='task' AND a.ids && $2)
               AND NOT EXISTS(SELECT FROM app.tasks d WHERE d.wid=t.wid AND d.id=ANY($2) AND
                 (d.workspace_id<>'personal' OR d.owner_user_id<>'local-owner'
                  OR coalesce(d.authorized_session_id,'') IN ('','desktop-owner','external-bot')
                  OR EXISTS(SELECT FROM app.memory_forgotten_tasks z WHERE (z.wid,z.task_id)=(d.wid,d.id))
                  OR (d.authorized_session_id<>f.session_id AND
                      (EXISTS(SELECT FROM app.user_sessions u WHERE (u.wid,u.id)=(d.wid,d.authorized_session_id))
                       OR EXISTS(SELECT FROM app.stock_finance_sessions s WHERE (s.wid,s.session_id)=(d.wid,d.authorized_session_id))))))")
            .bind(root).bind(&lineage).fetch_optional(self.connection()).await.map_err(db_error)?;
        let (session, instance, grant) = row.ok_or(CoreError::Forbidden)?;
        if root == task
            && self
                .finance_task_session(task, &instance, &grant)
                .await?
                .as_ref()
                != Some(&session)
        {
            return Err(CoreError::Forbidden);
        }
        let original = self.finance_session(&session).await?;
        let current = self
            .finance_binding(&instance)
            .await?
            .ok_or(CoreError::Forbidden)?;
        let stamp = core_domain::legacy_digest::hash(&original.to_string());
        let current_stamp =
            core_domain::legacy_digest::hash(&core_domain::legacy_digest::canonical(&current));
        let version = current["version"].as_i64().ok_or(CoreError::Forbidden)?;
        Ok(BotFinance {
            task: task.to_owned(),
            session,
            instance,
            lineage,
            stamp,
            current_stamp,
            role: caller.role,
            topic: caller.topic.clone(),
            public: caller.public,
            version,
        })
    }
}

pub struct BotCallInfo {
    pub delivery_run: String,
    pub generation: i64,
    pub bot_id: String,
    pub bot_name: String,
    pub conversation_id: String,
    pub task_id: String,
    pub session_id: String,
    pub group_id: Option<String>,
    pub public_topic: bool,
    pub job_title: Option<String>,
    pub task_objective: String,
    pub defaults: V,
    pub team_settings: V,
    pub replay: Option<V>,
}

pub struct BotListDevice {
    pub id: String,
    pub name: String,
    pub wakeable: bool,
}

pub struct BotListScope {
    pub group_id: Option<String>,
    pub scoped_keys: HashSet<String>,
    pub open_dispatches: HashMap<String, V>,
    pub defaults: V,
    pub devices: Vec<BotListDevice>,
}

pub struct BotStatusItem {
    pub card: V,
    pub source: String,
}

impl PgWrite {
    async fn bot_group_origin(
        &mut self,
        port: &(dyn groups::Runtime<PgWrite> + 'static),
        task: &str,
    ) -> Result<Option<String>> {
        let mut lineage = vec![task.to_owned()];
        lineage.extend(port.ancestors(self, task).await?);
        let row: Option<(String, i64)> = sqlx::query_as(
            "SELECT group_id,execution FROM app.group_task_origins WHERE wid=app.current_wid()
             AND task_id=ANY($1) ORDER BY execution DESC,array_position($1,task_id) LIMIT 1",
        )
        .bind(&lineage)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.and_then(|(group, exec)| (exec == 1).then_some(group)))
    }

    // The source matrix is the outer gate. A financial grant is historical
    // evidence, so also check the current session and connector before use.
    async fn bot_audience(
        &mut self,
        task: &str,
        session: &str,
        action: &str,
        in_group: bool,
        proof: Option<&BotFinance>,
    ) -> Result<bool> {
        let caller = self.tool_caller(task).await?;
        if caller.source == Source::Group && action == "cli.approve" {
            return Err(invalid("群协作的权限请求只能由主人处理"));
        }
        if caller.external
            || caller.source == Source::Unknown
            || !caller.permits(action)
            || (caller.role == Origin::Group) != in_group
            || (caller.source == Source::Group) != in_group
        {
            return Err(CoreError::Forbidden);
        }
        if matches!(
            caller.source,
            Source::OwnerChat | Source::PrivateTopic | Source::PublicTopic
        ) && caller.role == Origin::Owner
            && self.projected_version(session).await?.is_none()
        {
            return Err(CoreError::Forbidden);
        }
        if caller.source == Source::Finance {
            if caller.channel.is_some()
                || proof != Some(&self.bot_finance_lineage(task, &caller).await?)
            {
                return Err(CoreError::Forbidden);
            }
        } else if proof.is_some() {
            return Err(CoreError::Forbidden);
        }
        Ok(caller.public)
    }

    pub async fn team_cli_device(&mut self, device: &str, socket: Uuid) -> Result<()> {
        self.lock_workflow().await?;
        self.cli_connected(device, socket).await?;
        if one!(self,"SELECT to_jsonb(true) FROM app.devices WHERE wid=app.current_wid()
            AND id=$1 AND workspace_id='personal' AND owner_user_id='local-owner' AND status='bound' AND connection=$2",device,socket)!=true {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }

    /// Load authoritative call, bot, conversation, group, topic and finance context.
    pub async fn team_bot_call_info(
        &mut self,
        port: &(dyn groups::Runtime<PgWrite> + 'static),
        call_id: &str,
        proof: Option<&BotFinance>,
    ) -> Result<BotCallInfo> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::StaleFence)?;
        let row = one!(
            self,
            "SELECT jsonb_build_object(
                'botId',c.bot_id,'botName',b.name,'conversationId',c.conversation_id,
                'taskId',c.task_id,'sessionId',t.authorized_session_id,
                'deliveryRun',l.run_id,'generation',l.generation,
                'objective',t.objective,'jobTitle',j.title,
                'callStatus',c.status,'action',c.tool_name,'taskStatus',t.status,'endedAt',t.ended_at
             )
             FROM app.tool_calls c
             JOIN app.tasks t ON (t.wid,t.id,t.bot_id,t.conversation_id)=(c.wid,c.task_id,c.bot_id,c.conversation_id)
             JOIN app.run_lease l ON (l.wid,l.task_id,l.run_id,l.generation,l.conversation_id)
                =(c.wid,c.task_id,c.delivery_run,t.run_generation,c.conversation_id)
             JOIN app.task_runs r ON (r.wid,r.id,r.run_no,r.task_id,r.bot_id,r.conversation_id,r.runtime_session_id,r.owner_user_id,r.workspace_id)
                =(c.wid,l.run_id,l.generation,t.id,t.bot_id,t.conversation_id,l.runtime_id,t.owner_user_id,t.workspace_id)
             JOIN app.runtime_sessions x ON (x.wid,x.id,x.conversation_id,x.bot_id,x.owner_user_id,x.workspace_id)
                =(r.wid,r.runtime_session_id,r.conversation_id,r.bot_id,r.owner_user_id,r.workspace_id)
             JOIN app.conversations v ON (v.wid,v.id,v.bot_id,v.owner_user_id,v.workspace_id)
                =(t.wid,t.conversation_id,t.bot_id,t.owner_user_id,t.workspace_id)
             JOIN app.users u ON (u.wid,u.id)=(t.wid,t.owner_user_id) AND u.status='active'
             JOIN app.memberships m ON (m.wid,m.user_id,m.workspace_id)=(t.wid,t.owner_user_id,t.workspace_id) AND m.status='active'
             JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
             LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id,j.bot_id)=(t.wid,t.conversation_id,t.bot_id)
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.retention_stage=0 AND NOT c.interrupted
               AND t.workspace_id='personal' AND (c.workspace_id,c.owner_user_id)=(t.workspace_id,t.owner_user_id)
               AND l.owner_epoch=$2 AND l.deadline_ms>floor(extract(epoch FROM clock_timestamp())*1000)::bigint
               AND r.status='active' AND r.ended_at IS NULL AND x.status='active'
               AND NOT EXISTS(SELECT FROM app.chat_erase_batch e WHERE e.wid=t.wid AND e.kind='task' AND t.id=ANY(e.ids))
               AND b.status='active' AND b.owner_user_id='local-owner' AND b.workspace_id='personal'
               AND v.status='open' AND t.owner_user_id='local-owner'
               AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id))
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid,f.task_id)=(t.wid,t.id))",
            call_id,epoch
        );
        if row.is_null()
            || !row["endedAt"].is_null()
            || s(&row, "taskStatus") != "running"
            || s(&row, "callStatus") != "executing"
        {
            return Err(CoreError::Forbidden);
        }
        let task_id = s(&row, "taskId").to_owned();
        let conversation_id = s(&row, "conversationId").to_owned();
        let session_id = s(&row, "sessionId").to_owned();
        let group_id = self.bot_group_origin(port, &task_id).await?;
        let public_topic = self
            .bot_audience(
                &task_id,
                &session_id,
                s(&row, "action"),
                group_id.is_some(),
                proof,
            )
            .await?;
        // Do not rebuild or upload media to answer a replay. A previously
        // staged but unclaimed effect still needs the normal claim checks.
        let replay = if matches!(s(&row, "action"), "cli.send" | "cli.review") {
            let caller = format!("bot:{}:{}", s(&row, "botId"), conversation_id);
            let receipt = self.team_cache(&caller, "bot-tool", call_id).await?;
            if receipt.is_null() || receipt["status"]=="in_progress" && one!(self,
                "SELECT to_jsonb(true) FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
                 WHERE e.wid=app.current_wid() AND e.caller_key=$1 AND e.command='bot-tool'
                 AND e.request_id=$2 AND e.operation='bot-send' AND o.state='ready' LIMIT 1",
                 &caller,call_id)==true {
                None
            } else {
                Some(stored(&receipt,call_id))
            }
        } else {
            None
        };
        let defaults = self.team_defaults().await?;
        let team_settings = self.team_settings().await?;
        Ok(BotCallInfo {
            delivery_run: s(&row, "deliveryRun").to_owned(),
            generation: row["generation"].as_i64().ok_or(CoreError::Forbidden)?,
            bot_id: s(&row, "botId").to_owned(),
            bot_name: s(&row, "botName").to_owned(),
            conversation_id,
            task_id,
            session_id,
            group_id,
            public_topic,
            job_title: row["jobTitle"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            task_objective: s(&row, "objective").to_owned(),
            defaults,
            team_settings,
            replay,
        })
    }

    /// D25 may publish the directory before the start receipt. Exclude
    /// candidates first seen since a pending launch on that device/engine,
    /// without blocking previously known sessions or trusting device time.
    pub(super) async fn team_private_exclusions(
        &mut self,
        key: Option<&str>,
    ) -> Result<Vec<String>> {
        sqlx::query_scalar(
                "WITH candidates AS (
                    SELECT key,first_seen_at FROM app.cli_agent_sessions
                    WHERE wid=app.current_wid() AND ($1::text IS NULL OR key=$1)
                    UNION ALL SELECT $1::text,NULL::bigint WHERE $1 IS NOT NULL
                      AND NOT EXISTS(SELECT FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1)
                 ), scoped AS (
                 SELECT session_key FROM app.group_cli_sessions WHERE wid=app.current_wid()
                 UNION
                 SELECT session_key FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND group_id IS NOT NULL
                 UNION
                 SELECT x.key FROM candidates x JOIN app.cli_agent_ops o
                   ON o.device_id=split_part(x.key,':',1) AND (x.first_seen_at IS NULL OR x.first_seen_at>=o.created_at)
                   WHERE o.wid=app.current_wid() AND o.op='start' AND o.group_id IS NOT NULL
                     AND (o.status IN ('sent','unknown') OR o.error_code='unknown')
                     AND (o.args_json::jsonb->>'engine' IS NULL OR o.args_json::jsonb->>'engine'=split_part(x.key,':',2))
                 UNION
                 SELECT w.session_key FROM app.cli_team_workers w
                   JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
                   JOIN app.group_cli_sessions g ON (g.wid,g.session_key)=(r.wid,r.lead_key)
                   WHERE w.wid=app.current_wid() AND w.session_key IS NOT NULL
                 UNION
                 SELECT op.session_key FROM app.cli_agent_ops op
                   JOIN app.cli_team_dispatches d ON (d.wid,d.start_op_id)=(op.wid,op.id)
                   JOIN app.cli_team_workers w ON (w.wid,w.id)=(d.wid,d.worker_id)
                   JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
                   JOIN app.group_cli_sessions g ON (g.wid,g.session_key)=(r.wid,r.lead_key)
                   WHERE op.wid=app.current_wid() AND op.status='succeeded' AND op.session_key IS NOT NULL)
                 SELECT session_key FROM scoped WHERE $1::text IS NULL OR session_key=$1",
            )
            .bind(key).fetch_all(self.connection())
            .await
            .map_err(db_error)
    }

    pub async fn team_bind_group_start(&mut self, id: &str, task: &str, group: &str) -> Result<()> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        if exec!(self, "UPDATE app.cli_agent_ops o SET group_id=d.group_id
            FROM app.group_deliveries d JOIN app.tool_calls c
              ON (c.wid,c.task_id,c.bot_id)=(d.wid,d.task_id,d.bot_id)
            JOIN app.cli_op_receipts r ON r.wid=c.wid AND r.source_key IN ('bot:start:'||c.id,'bot:start:'||c.id||':fb')
            WHERE o.wid=app.current_wid() AND o.wid=r.wid AND o.id=$1 AND r.op_id=o.id
              AND o.status='sent' AND o.op='start' AND o.group_id IS NULL
              AND c.status='executing' AND c.tool_name='cli.start' AND d.status='running'
              AND d.task_id=$2 AND d.group_id=$3",id,task,group) != 1 {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }

    /// Enforce `cli.list` scope (group vs private) and load open dispatches + devices.
    pub async fn team_bot_list_scope(
        &mut self,
        port: &(dyn groups::Runtime<PgWrite> + 'static),
        task: &str,
        session_id: &str,
        device_filter: Option<&str>,
        proof: Option<&BotFinance>,
    ) -> Result<BotListScope> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        let input = match device_filter {
            Some(d) => json!({"deviceId": d}),
            None => json!({}),
        };
        if let ToolPermission::ConsentRequired(reason) = self
            .check_group_tool(port, task, "cli.list", &input)
            .await?
        {
            return Err(invalid(reason));
        }
        let group_id = self.bot_group_origin(port, task).await?;
        self.bot_audience(task, session_id, "cli.list", group_id.is_some(), proof)
            .await?;
        let keys: Vec<String> = if let Some(group) = group_id.as_deref() {
            sqlx::query_scalar(
                "SELECT session_key FROM app.group_cli_sessions WHERE wid=app.current_wid() AND group_id=$1",
            )
            .bind(group)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
        } else {
            self.team_private_exclusions(None).await?
        };
        let mut open_dispatches = HashMap::new();
        for row in rows!(
            self,
            "SELECT jsonb_build_object(
                'sessionKey',d.session_key,'dispatchId',d.id,'botId',d.bot_id,
                'botName',CASE WHEN e.bot_id IS NULL AND b.status='active' THEN b.name ELSE '' END,
                'title',d.title,'status',d.status,'reworks',d.rework_count
             )
             FROM app.bot_cli_dispatches d
             LEFT JOIN app.bots b ON (b.wid,b.id)=(d.wid,d.bot_id)
             LEFT JOIN app.external_bots e ON (e.wid,e.bot_id)=(d.wid,d.bot_id)
             WHERE d.wid=app.current_wid() AND d.status IN ('running','reviewing','needs_user')
             ORDER BY d.updated_at DESC,d.legacy_seq DESC LIMIT 500"
        ) {
            let key = s(&row, "sessionKey").to_owned();
            open_dispatches.entry(key).or_insert_with(|| {
                json!({
                    "dispatchId": row["dispatchId"],
                    "by": {"botId": row["botId"], "name": row["botName"]},
                    "title": row["title"],
                    "status": row["status"],
                    "reworks": row["reworks"],
                })
            });
        }
        let defaults = self.team_defaults().await?;
        let device_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,name FROM app.devices
             WHERE wid=app.current_wid() AND workspace_id='personal' AND owner_user_id='local-owner'
               AND status='bound' AND ($1::text IS NULL OR id=$1)
             ORDER BY created_at,id",
        )
        .bind(device_filter)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut devices = Vec::with_capacity(device_rows.len());
        for (id, name) in device_rows {
            let wakeable = self
                .external_device_wake_info(&id)
                .await?
                .is_some_and(|w| w.wakeable);
            devices.push(BotListDevice { id, name, wakeable });
        }
        Ok(BotListScope {
            group_id,
            scoped_keys: keys.into_iter().collect(),
            open_dispatches,
            defaults,
            devices,
        })
    }

    /// Enforce legacy `DispatchStatusReader::snapshots` ownership and project cards via D23.
    pub async fn team_bot_status(
        &mut self,
        cipher: &WorkspaceCipher,
        port: &(dyn groups::Runtime<PgWrite> + 'static),
        facts: &Snapshot,
        task: &str,
        args: &V,
    ) -> Result<Vec<BotStatusItem>> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        let meta = one!(
            self,
            "SELECT jsonb_build_object(
                'botId',t.bot_id,'conversationId',t.conversation_id,'sessionId',t.authorized_session_id,
                'origin',l.origin,'main',a.conversation_id,'topic',p.conversation_id,
                'job',j.id,'child',c.child_task_id,
                'externalBot',EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(t.wid,t.bot_id))
             )
             FROM app.tasks t
             JOIN app.memberships m ON (m.wid,m.user_id,m.workspace_id)=(t.wid,t.owner_user_id,t.workspace_id) AND m.status='active'
             JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id) AND b.status='active'
             LEFT JOIN app.agent_task_links l ON (l.wid,l.task_id,l.bot_id)=(t.wid,t.id,t.bot_id)
             LEFT JOIN app.assistant_conversations a ON (a.wid,a.bot_id)=(t.wid,t.bot_id)
             LEFT JOIN app.agent_topics p ON (p.wid,p.conversation_id,p.bot_id)=(t.wid,t.conversation_id,t.bot_id)
             LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id,j.bot_id)=(t.wid,t.conversation_id,t.bot_id)
             LEFT JOIN app.a2a_messages c ON (c.wid,c.child_task_id,c.receiver_bot_id,c.child_conversation_id)=(t.wid,t.id,t.bot_id,t.conversation_id)
             WHERE t.wid=app.current_wid() AND t.id=$1 AND t.ended_at IS NULL
               AND t.workspace_id='personal' AND t.owner_user_id='local-owner'",
            task
        );
        if meta.is_null() || meta["externalBot"] == true {
            return Ok(vec![]);
        }
        let bot_id = s(&meta, "botId");
        let conv = s(&meta, "conversationId");
        let caller = self.tool_caller(task).await?;
        if caller.external
            || caller.channel.is_some()
            || matches!(caller.source, Source::Unknown | Source::Finance)
            || caller.role == Origin::Routine
            || !caller.permits("cli.status")
        {
            return Ok(vec![]);
        }
        if let ToolPermission::ConsentRequired(reason) = self
            .check_group_tool(port, task, "cli.status", args)
            .await?
        {
            return Err(invalid(reason));
        }
        let group = self.bot_group_origin(port, task).await?;
        if (caller.role == Origin::Group) != group.is_some()
            || (caller.source == Source::Group) != group.is_some()
        {
            return Err(CoreError::Forbidden);
        }
        let origin = s(&meta, "origin");
        let main = group.is_none() && origin == "owner" && meta["main"].as_str() == Some(conv);
        let topic = meta["topic"].is_string() && origin == "owner";
        let job = meta["job"].is_string() && origin == "job";
        let child = meta["child"].is_string();
        if !main && group.is_none() && !topic && !job && !child {
            return Ok(vec![]);
        }
        let dispatch_id = args["dispatchId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let key = args["key"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let detail = dispatch_id.is_some() || key.is_some();
        let ended_limit: i64 = if detail { 1 } else { 6 };
        let rows: Vec<V> = if let Some(group_id) = group.as_deref() {
            rows!(
                self,
                "WITH visible AS (
                    SELECT d.id,d.updated_at,d.legacy_seq,d.status IN ('accepted','cancelled') AS ended
                    FROM app.bot_cli_dispatches d
                    WHERE d.wid=app.current_wid() AND d.bot_id=$1 AND d.group_id=$2
                      AND EXISTS(SELECT FROM app.group_messages m WHERE (m.wid,m.group_id,m.id)=(d.wid,d.group_id,d.group_message_id) AND m.deleted_at IS NULL)
                      AND EXISTS(SELECT FROM app.group_cli_sessions s WHERE (s.wid,s.group_id,s.session_key)=(d.wid,d.group_id,d.session_key))
                      AND ($3::text IS NULL OR d.id=$3)
                      AND ($4::text IS NULL OR d.session_key=$4)
                ), selected AS (
                    SELECT * FROM visible WHERE NOT ended
                    UNION ALL
                    SELECT * FROM (SELECT * FROM visible WHERE ended ORDER BY updated_at DESC,legacy_seq DESC LIMIT $5) e
                )
                SELECT to_jsonb(d)||jsonb_build_object('source',
                    CASE WHEN j.id IS NOT NULL THEN '后台任务'
                         WHEN p.conversation_id IS NOT NULL THEN '话题'
                         WHEN c.child_task_id IS NOT NULL THEN '委派'
                         ELSE '' END)
                FROM selected v
                JOIN app.bot_cli_dispatches d ON d.wid=app.current_wid() AND d.id=v.id
                LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id)=(d.wid,d.conversation_id)
                LEFT JOIN app.agent_topics p ON (p.wid,p.conversation_id)=(d.wid,d.conversation_id)
                LEFT JOIN app.a2a_messages c ON (c.wid,c.child_conversation_id)=(d.wid,d.conversation_id)
                ORDER BY v.ended,v.updated_at DESC,v.legacy_seq DESC
                LIMIT $6",
                bot_id,
                group_id,
                dispatch_id,
                if dispatch_id.is_some() { None } else { key },
                ended_limit,
                if detail { 1_i64 } else { 100_i64 }
            )
        } else {
            let conv_filter = (!main).then_some(conv);
            rows!(
                self,
                "WITH visible AS (
                    SELECT d.id,d.updated_at,d.legacy_seq,d.status IN ('accepted','cancelled') AS ended
                    FROM app.bot_cli_dispatches d
                    WHERE d.wid=app.current_wid() AND d.bot_id=$1 AND d.group_id IS NULL
                      AND NOT EXISTS(SELECT FROM app.group_task_origins o JOIN app.tasks g ON (g.wid,g.id)=(o.wid,o.task_id)
                          WHERE o.wid=d.wid AND g.conversation_id=d.conversation_id AND o.execution=1)
                      AND ($2::text IS NULL OR d.conversation_id=$2)
                      AND ($3::text IS NULL OR d.id=$3)
                      AND ($4::text IS NULL OR d.session_key=$4)
                ), selected AS (
                    SELECT * FROM visible WHERE NOT ended
                    UNION ALL
                    SELECT * FROM (SELECT * FROM visible WHERE ended ORDER BY updated_at DESC,legacy_seq DESC LIMIT $5) e
                )
                SELECT to_jsonb(d)||jsonb_build_object('source',
                    CASE WHEN j.id IS NOT NULL THEN '后台任务'
                         WHEN p.conversation_id IS NOT NULL THEN '话题'
                         WHEN c.child_task_id IS NOT NULL THEN '委派'
                         ELSE '' END)
                FROM selected v
                JOIN app.bot_cli_dispatches d ON d.wid=app.current_wid() AND d.id=v.id
                LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id)=(d.wid,d.conversation_id)
                LEFT JOIN app.agent_topics p ON (p.wid,p.conversation_id)=(d.wid,d.conversation_id)
                LEFT JOIN app.a2a_messages c ON (c.wid,c.child_conversation_id)=(d.wid,d.conversation_id)
                ORDER BY v.ended,v.updated_at DESC,v.legacy_seq DESC
                LIMIT $6",
                bot_id,
                conv_filter,
                dispatch_id,
                if dispatch_id.is_some() { None } else { key },
                ended_limit,
                if detail { 1_i64 } else { 100_i64 }
            )
        };
        if let (Some(_), Some(expected_key)) = (dispatch_id, key)
            && rows.first().and_then(|r| r["session_key"].as_str()) != Some(expected_key)
        {
            return Err(invalid("单号与会话不匹配或不可见"));
        }
        let sources: Vec<String> = rows.iter().map(|r| s(r, "source").to_owned()).collect();
        let mut items: Vec<V> = rows.iter().map(bots::dispatch_view_item).collect();
        self.team_project_dispatches(cipher, facts, &mut items)
            .await?;
        Ok(items
            .into_iter()
            .zip(sources)
            .map(|(card, source)| BotStatusItem { card, source })
            .collect())
    }

    /// Reject sending into a session that has a bot-held approval or user-waiting request.
    pub async fn team_bot_assert_not_waiting(
        &mut self,
        key: &str,
        live_waiting: bool,
    ) -> Result<()> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        let now = self.team_time().await?;
        let held = one!(
            self,
            "SELECT to_jsonb(true) FROM app.bot_cli_approvals
             WHERE wid=app.current_wid() AND session_key=$1 AND state IN ('held','deciding') AND due_at>$2 LIMIT 1",
            key,
            now
        );
        if held == true {
            return Err(conflict(
                "该会话有待你审核的权限审批请求，请先调用 cli.approve 处理后再继续",
            ));
        }
        let pending = one!(
            self,
            "SELECT to_jsonb(true) FROM app.cli_agent_requests
             WHERE wid=app.current_wid() AND session_key=$1 AND status='pending' AND expires_at>$2 AND tool NOT LIKE 'nexbot:%' LIMIT 1",
            key,
            now
        );
        if live_waiting || pending == true {
            return Err(conflict(WAITING_SESSION_ERROR));
        }
        Ok(())
    }

    /// Verify workspace team dispatch is enabled and `key` is not already a worker.
    pub async fn team_bot_assert_team_allowed(&mut self, key: Option<&str>) -> Result<V> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        if let Some(session) = key {
            let worker = one!(
                self,
                "SELECT to_jsonb(true) WHERE EXISTS(SELECT FROM app.cli_team_workers WHERE wid=app.current_wid() AND session_key=$1)
                 OR EXISTS(SELECT FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND session_key=$1 AND deleted_at IS NULL AND kind='worker')",
                session
            );
            if worker == true {
                return Err(conflict("该会话已是协作工人，不能带队"));
            }
        }
        let cfg = self.team_settings().await?;
        if cfg["dispatchMode"] == "off" {
            return Err(conflict("协作派活已关闭，无法安排把关和工人"));
        }
        Ok(cfg)
    }

    /// Check group ownership and team/board exclusivity before interrupting a CLI session.
    pub async fn team_bot_can_interrupt(
        &mut self,
        port: &(dyn groups::Runtime<PgWrite> + 'static),
        task: &str,
        key: &str,
    ) -> Result<()> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        self.team_can_use_key(key).await?;
        if let ToolPermission::ConsentRequired(reason) = self
            .check_group_tool(port, task, "cli.interrupt", &json!({"key": key}))
            .await?
        {
            return Err(invalid(reason));
        }
        Ok(())
    }

    /// Read latest device turn end timestamp for `BotScope.base_ended_at`.
    pub async fn team_bot_turn_ended_at(&mut self, key: &str) -> Result<Option<i64>> {
        trusted(self.context())?;
        sqlx::query_scalar(
            "SELECT turn_device_ended_at FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
        .map(Option::flatten)
    }
}
