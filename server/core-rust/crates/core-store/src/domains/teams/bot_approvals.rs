use super::settings::{conflict, invalid};
use super::*;
use core_domain::domains::routines::trusted;
impl PgWrite {
    /// Called after worker routing, in the original request transaction. Never
    /// forward questions, group sessions or a core-owned permission to a bot.
    pub async fn team_bot_request_created(
        &mut self,
        port: &dyn BotInputs<PgWrite>,
        facts: &Snapshot,
        key: &str,
        req: &V,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        let now = self.team_time().await?;
        let Some(due) = approvals::deadline(req, now) else {
            return Ok(false);
        };
        let rid = s(req, "id");
        if !facts.synced
            || facts.automation_paused
            || rid.is_empty()
            || req["key"] != key
            || req["trust"] == true
        {
            return Ok(false);
        }
        let already = one!(
            self,
            "SELECT jsonb_build_object('held',state IN ('held','deciding') AND due_at>$3,'bot',bot_id) FROM app.bot_cli_approvals WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2",
            key,
            rid,
            now
        );
        if !already.is_null() {
            return Ok(already["held"] == true
                && !port.groups().bot(self, s(&already, "bot")).await?.external);
        }
        if one!(
            self,
            "SELECT to_jsonb(true) WHERE EXISTS(SELECT FROM app.group_cli_sessions WHERE wid=app.current_wid() AND session_key=$1) OR EXISTS(SELECT FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id) WHERE w.wid=app.current_wid() AND w.session_key=$1 AND r.status='active') OR EXISTS(SELECT FROM app.cli_team_approvals WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2)",
            key,
            rid
        ) == true
        {
            return Ok(false);
        }
        let owner=one!(self,"SELECT jsonb_build_object('botId',b.id,'dispatchId',d.id,'conversationId',d.conversation_id,'sessionId',d.session_id,'title',d.title) FROM app.bot_cli_dispatches d JOIN app.bots b ON (d.wid,d.bot_id)=(b.wid,b.id) WHERE d.wid=app.current_wid() AND d.session_key=$1 AND d.status='running' AND d.group_id IS NULL AND b.status='active' AND b.owner_user_id='local-owner'
 UNION ALL SELECT jsonb_build_object('botId',b.id,'conversationId',t.conversation_id,'sessionId',t.authorized_session_id,'title','NexAgent 会话') FROM (SELECT * FROM app.bot_cli_tool_records WHERE wid=app.current_wid() AND session_key=$1 AND sent_at>$2 ORDER BY sent_at DESC LIMIT 1) x JOIN app.tasks t ON (t.wid,t.id,t.bot_id)=(x.wid,x.task_id,x.bot_id) JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id) WHERE x.dispatch_id IS NULL AND x.action IN ('send','start') AND b.status='active' AND b.owner_user_id='local-owner' LIMIT 1",key,now-1800000);
        if owner.is_null() || port.groups().bot(self, s(&owner, "botId")).await?.external {
            return Ok(false);
        }
        let routed = port
            .approval(self, &json!({"owner":owner,"request":req,"dueAt":due}))
            .await?;
        if routed.is_empty() {
            return Ok(false);
        }
        exec!(
            self,
            "INSERT INTO app.bot_cli_approvals(wid,session_key,request_id,bot_id,conversation_id,dispatch_id,tool,allow_always,due_at,updated_at,state) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,'held')",
            key,
            rid,
            s(&owner, "botId"),
            owner["conversationId"].as_str(),
            owner["dispatchId"].as_str(),
            s(req, "tool"),
            req["always"] == true,
            due,
            now
        );
        self.team_changed(now).await?;
        Ok(true)
    }
    pub(super) async fn team_release_dispatch(
        &mut self,
        cipher: &WorkspaceCipher,
        dispatch: &str,
        now: i64,
    ) -> Result<()> {
        let held = rows!(
            self,
            "SELECT jsonb_build_object('key',session_key,'id',request_id)
            FROM app.bot_cli_approvals WHERE wid=app.current_wid() AND dispatch_id=$1
            AND state IN ('held','deciding') ORDER BY due_at,request_id FOR UPDATE",
            dispatch
        );
        for req in held {
            self.team_bot_handoff(
                cipher,
                s(&req, "key"),
                s(&req, "id"),
                "派活已暂停或取消，待审批请求已转交用户",
                now,
            )
            .await?;
        }
        Ok(())
    }
    pub(super) async fn team_bot_handoff(
        &mut self,
        cipher: &WorkspaceCipher,
        key: &str,
        rid: &str,
        reason: &str,
        now: i64,
    ) -> Result<()> {
        if exec!(
            self,
            "UPDATE app.bot_cli_approvals SET state='visible',updated_at=$3 WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND state IN ('held','deciding')",
            key,
            rid,
            now
        ) > 0
        {
            let op_id = format!(
                "bot-release:{}",
                core_domain::legacy_digest::hash(&json!([key, rid]).to_string())
            );
            self.team_stage(cipher,json!({"op":"publish-requests","id":op_id,"sessionKey":key,"requestId":rid,"reason":reason}),now).await?;
            self.team_changed(now).await?
        }
        Ok(())
    }
    pub(super) async fn team_bot_approval_tick(
        &mut self,
        cipher: &WorkspaceCipher,
        paused: bool,
        now: i64,
    ) -> Result<bool> {
        let rows = rows!(
            self,
            "SELECT to_jsonb(a) FROM app.bot_cli_approvals a WHERE a.wid=app.current_wid() AND a.state IN ('held','deciding') AND (a.due_at<=$1 OR $2 OR NOT EXISTS(SELECT FROM app.bots b WHERE (b.wid,b.id)=(a.wid,a.bot_id) AND b.status='active') OR (a.dispatch_id IS NOT NULL AND NOT EXISTS(SELECT FROM app.bot_cli_dispatches d WHERE (d.wid,d.id,d.bot_id,d.session_key)=(a.wid,a.dispatch_id,a.bot_id,a.session_key) AND d.status='running'))) ORDER BY a.due_at LIMIT 32 FOR UPDATE OF a SKIP LOCKED",
            now,
            paused
        );
        for row in &rows {
            if self.batch_full() {
                return Ok(true);
            }
            let reason = if row["due_at"].as_i64().unwrap_or_default() <= now {
                "Bot 超时未处理，已自动转交用户审批"
            } else {
                "派活已暂停或取消，待审批请求已转交用户"
            };
            self.team_bot_handoff(
                cipher,
                s(row, "session_key"),
                s(row, "request_id"),
                reason,
                now,
            )
            .await?;
        }
        Ok(rows.len() == 32)
    }
    pub(super) async fn team_bot_approve(
        &mut self,
        cipher: &WorkspaceCipher,
        port: &dyn BotInputs<PgWrite>,
        scope: &BotScope<'_>,
        call: &V,
        a: &V,
        now: i64,
    ) -> Result<V> {
        trusted(self.context())?;
        let key = scope.session;
        let rid = s(a, "requestId").trim();
        let verdict = s(a, "verdict");
        if !matches!(verdict, "allow" | "deny" | "escalate") || rid.is_empty() {
            return Err(invalid("无效的审批决定"));
        }
        let row = one!(
            self,
            "SELECT to_jsonb(a) FROM app.bot_cli_approvals a WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 FOR UPDATE",
            key,
            rid
        );
        if row["bot_id"] != scope.bot
            || row["conversation_id"] != scope.conversation
            || !call["group"].is_null()
        {
            return Err(conflict("找不到属于当前助手的待审批请求"));
        }
        if a.get("dispatchId").is_some() && row["dispatch_id"] != a["dispatchId"] {
            return Err(conflict("派活已变更，请重新确认 dispatchId"));
        }
        if row["state"] == "closed" {
            return Err(conflict(format!("审批请求 {rid} 已关闭或已过期")));
        }
        if row["state"] == "deciding" {
            return Err(conflict("该审批请求正在提交中，请勿重复调用"));
        }
        let caller = format!("bot:{}:{}", scope.bot, scope.conversation);
        let reason = field(a, &["text"], 1000);
        let result = if verdict == "escalate" {
            let reason = if reason.is_empty() {
                "判定为高危操作，请用户本人审批"
            } else {
                &reason
            };
            self.team_bot_handoff(cipher, key, rid, reason, now).await?;
            if row["state"] == "held"
                && let Some(dispatch) = row["dispatch_id"].as_str()
            {
                let title = one!(
                    self,
                    "SELECT to_jsonb(title) FROM app.bot_cli_dispatches WHERE wid=app.current_wid()
                    AND id=$1 AND session_key=$2 AND bot_id=$3 AND group_id IS NULL",
                    dispatch,
                    key,
                    scope.bot
                );
                if let Some(title) = title.as_str() {
                    port.notice(
                        self,
                        &json!({"botId":scope.bot,"conversationId":scope.conversation,
                        "key":format!("cli-dispatch-escalated:{dispatch}:{rid}"),
                        "text":format!("高危操作待审批（{title}）：{reason}")}),
                    )
                    .await?;
                }
            }
            success(
                "",
                compact(
                    json!({"approved":false,"escalated":true,"key":key,"requestId":rid,"dispatchId":row["dispatch_id"],"verdict":verdict}),
                ),
            )
        } else {
            if exec!(
                self,
                "UPDATE app.bot_cli_approvals SET state='deciding',updated_at=$3 WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND due_at>$3 AND state='held'",
                key,
                rid,
                now
            ) == 0
            {
                return Err(conflict("该请求已交给用户本人处理"));
            }
            self.team_stage(cipher,json!({"op":"approve","actor":format!("bot:{}",scope.bot),"botId":scope.bot,"toolCallId":scope.request,"id":format!("bot-approve:{}",scope.request),"requestId":rid,"sessionKey":key,"decision":verdict,"reason":reason,"tool":row["tool"],"dispatchId":row["dispatch_id"],"always":verdict=="allow"&&a["always"]==true&&row["allow_always"]==true,"receipt":{"caller":caller,"command":"bot-tool","request":scope.request}}),now).await?;
            unknown(scope.request)
        };
        exec!(
            self,
            "INSERT INTO app.bot_cli_tool_records(wid,tool_call_id,task_id,bot_id,dispatch_id,session_key,tool_name,action,sent_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,'cli.approve',$6,$7)",
            scope.request,
            s(call, "task"),
            scope.bot,
            row["dispatch_id"].as_str(),
            key,
            verdict,
            now
        );
        exec!(
            self,
            "INSERT INTO app.cli_team_call_receipts(wid,caller_key,command,request_id,status,result_json,created_at,updated_at) VALUES(app.current_wid(),$1,'bot-tool',$2,$3,$4,$5,$5)",
            caller,
            scope.request,
            if verdict == "escalate" {
                "done"
            } else {
                "in_progress"
            },
            result.to_string(),
            now
        );
        self.team_changed(now).await?;
        Ok(result)
    }
}

impl PgWrite {
    /// D06 archives the bot only after its pending work and hidden approvals
    /// have been closed or returned to the owner in this transaction.
    pub(crate) async fn archive_team_bot(
        &mut self,
        cipher: &WorkspaceCipher,
        bot: &str,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let now = self.team_time().await?;
        let open = rows!(
            self,
            "SELECT to_jsonb(id) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND bot_id=$1 AND status IN ('running','reviewing','needs_user') ORDER BY id FOR UPDATE",
            bot
        );
        for row in open {
            let dispatch = row.as_str().ok_or(CoreError::Internal)?;
            self.team_close_scope(closure::Scope::Dispatch(dispatch), now)
                .await?;
            exec!(
                self,
                "UPDATE app.bot_cli_dispatches SET status='cancelled',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                dispatch,
                now
            );
        }
        let held = rows!(
            self,
            "SELECT jsonb_build_object('key',session_key,'id',request_id) FROM app.bot_cli_approvals WHERE wid=app.current_wid() AND bot_id=$1 AND state IN ('held','deciding') ORDER BY due_at,request_id FOR UPDATE",
            bot
        );
        for row in held {
            self.team_bot_handoff(
                cipher,
                s(&row, "key"),
                s(&row, "id"),
                "助手已归档，待审批请求已转交用户",
                now,
            )
            .await?;
        }
        self.team_changed(now).await
    }
}
