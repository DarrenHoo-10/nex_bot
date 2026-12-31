use super::settings::{conflict, invalid, owner};
use super::*;
use crate::domains::groups::ToolPermission;
use core_domain::domains::routines::trusted;
use core_domain::legacy_digest::hash;

use shots::{prompt_hash, sender};
fn question(d: &V) -> String {
    d["question_id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| hash(&json!([d["id"], d["question"], d["updated_at"]]).to_string()))
}
fn decision_error(msg: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 409,
        message: msg.into(),
        code: None,
    }
}
const OPEN: &str = "SELECT to_jsonb(d)||jsonb_build_object('bot_name',b.name)
    FROM app.bot_cli_dispatches d JOIN app.bots b ON (d.wid,d.bot_id)=(b.wid,b.id)
    WHERE d.wid=app.current_wid() AND b.owner_user_id='local-owner' AND b.status<>'deleted'
    AND d.status IN ('running','needs_user')
    AND (d.group_id IS NULL OR EXISTS(SELECT FROM app.group_messages m WHERE
        (m.wid,m.id,m.group_id)=(d.wid,d.group_message_id,d.group_id) AND m.deleted_at IS NULL))
    ORDER BY d.updated_at DESC,d.legacy_seq DESC LIMIT $1";
// Static predicates let generic prepared plans use the matching history index.
macro_rules! history {
    ($scope:literal) => {
        concat!(
            "SELECT to_jsonb(d)||jsonb_build_object('bot_name',b.name)
    FROM app.bot_cli_dispatches d JOIN app.bots b ON (d.wid,d.bot_id)=(b.wid,b.id)
    WHERE d.wid=app.current_wid() AND b.owner_user_id='local-owner' AND b.status<>'deleted'
    AND d.status IN ('completed','failed','cancelled','accepted','reviewing') AND d.updated_at>=$1 ",
            $scope,
            "
    AND (d.group_id IS NULL OR EXISTS(SELECT FROM app.group_messages m WHERE
        (m.wid,m.id,m.group_id)=(d.wid,d.group_message_id,d.group_id) AND m.deleted_at IS NULL))
    ORDER BY d.updated_at DESC,d.legacy_seq DESC LIMIT $2"
        )
    };
}
pub(super) const HISTORY: &str = history!("");
pub(super) const HISTORY_BOT: &str = history!("AND d.bot_id=$3");
pub(super) const HISTORY_GROUP: &str = history!("AND d.group_id=$3");

fn result_status(reason: &str) -> &'static str {
    match reason {
        "error" => "failed",
        "interrupted" => "cancelled",
        _ => "completed",
    }
}

fn dispatch_status(d: &V) -> &str {
    match s(d, "status") {
        "accepted" => "completed",
        "reviewing" => result_status(s(d, "result_reason")),
        status => status,
    }
}

fn dispatch_summary(d: &V) -> V {
    let status = dispatch_status(d);
    let pending = d["status"] == "needs_user" && !d["answer_ref"].is_null();
    let mut v = json!({"id":d["id"],"botId":d["bot_id"],"sessionKey":d["session_key"],"title":d["title"],"status":if pending{"running"}else{status},"reworkCount":d["rework_count"],"createdAt":d["created_at"],"updatedAt":d["updated_at"]});
    v["endedAt"] = if matches!(status, "completed" | "failed" | "cancelled") {
        d["updated_at"].clone()
    } else {
        V::Null
    };
    if d["status"] == "needs_user" && !pending && !d["question"].is_null() {
        v["question"] = d["question"].clone();
        v["questionId"] = question(d).into();
        if d["options_json"].is_string() {
            v["options"] = parse(d, "options_json")
        }
    }
    if d["answer_text"].is_string() {
        v["answer"] = json!({"text":d["answer_text"],"at":d["answer_at"],"pending":pending})
    }
    if !d["group_id"].is_null() {
        v["group"] = json!({"id":d["group_id"],"messageId":d["group_message_id"]})
    }
    let links = parse(d, "team_runs_json");
    let ids: Vec<_> = links
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|link| link["id"].as_str())
        .collect();
    if let Some(last) = ids.last() {
        v["teamRunId"] = (*last).into();
        v["teamRunIds"] = json!(ids)
    }
    v
}

pub(super) fn dispatch_view_item(d: &V) -> V {
    let mut v = dispatch_summary(d);
    v["_dispatch"] = d.clone();
    v["_dispatch"]["status"] = dispatch_status(d).into();
    let mut shots = parse(d, "shots_json");
    if let Some(items) = shots.as_array_mut() {
        for item in items {
            if let Some(o) = item.as_object_mut()
                && let Some(at) = o.remove("at")
                && at.as_i64() < d["sent_at"].as_i64()
            {
                o.insert("outdated".into(), true.into());
            }
        }
        v["shots"] = shots
    }
    v
}

impl PgRead {
    pub(super) async fn team_dispatch_views(
        &mut self,
        params: &V,
        now: i64,
        board: bool,
    ) -> Result<Vec<V>> {
        let mut list = rows!(self, OPEN, board.then_some(50_i64));
        let limit = if board { 50 - list.len() as i64 } else { 20 };
        if limit > 0 {
            let since = if board { now - 86400000 } else { 0 };
            list.extend(if let Some(group) = params["groupId"].as_str() {
                rows!(self, HISTORY_GROUP, since, limit, group)
            } else if let Some(bot) = params["botId"].as_str() {
                rows!(self, HISTORY_BOT, since, limit, bot)
            } else {
                rows!(self, HISTORY, since, limit)
            });
        }
        let mut result = vec![];
        for d in list {
            if !board {
                result.push(dispatch_view_item(&d));
                continue;
            }
            let mut v = dispatch_summary(&d);
            v["botName"] = d["bot_name"].clone();
            v["doneWhen"] = parse(&d, "done_when_json");
            v["checks"] = parse(&d, "checks_json");
            if d["team_runs_json"].is_null() {
                let legacy = one!(
                    self,
                    "SELECT to_jsonb(r.id) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND lead_key=$1 AND (status IN ('active','paused') OR coalesce(finished_at,updated_at)>=$2) AND (NOT $3 OR created_at<=$4) AND NOT EXISTS(SELECT FROM app.bot_cli_dispatches b WHERE b.wid=r.wid AND b.session_key=r.lead_key AND b.team_runs_json::jsonb @> jsonb_build_array(jsonb_build_object('id',r.id))) ORDER BY created_at DESC,legacy_seq DESC LIMIT 1",
                    s(&d, "session_key"),
                    d["created_at"].as_i64(),
                    !v["endedAt"].is_null(),
                    d["updated_at"].as_i64()
                );
                if !legacy.is_null() {
                    v["teamRunId"] = legacy
                }
            }
            result.push(v)
        }
        Ok(result)
    }
}
impl PgWrite {
    /// D08 checks group scope before invoking D25. Bind only the actual
    /// confirmed session on success, including a replay after a reconnect.
    pub async fn team_bot_started(&mut self, request: &str, session: &str) -> Result<()> {
        trusted(self.context())?;
        let Some((device, _)) = session.split_once(':') else {
            return Err(CoreError::Invalid);
        };
        if !panel::valid_key(session) {
            return Err(CoreError::Invalid);
        }
        self.team_can_use_key(session).await?;
        let call = one!(
            self,
            "SELECT jsonb_build_object('task',c.task_id,'bot',c.bot_id,'group',g.group_id) FROM app.tool_calls c JOIN app.tasks t ON (c.wid,c.task_id,c.bot_id,c.conversation_id)=(t.wid,t.id,t.bot_id,t.conversation_id) LEFT JOIN app.group_task_origins g ON (c.wid,c.task_id)=(g.wid,g.task_id) AND g.execution=1 WHERE c.wid=app.current_wid() AND c.id=$1 AND c.owner_user_id='local-owner' AND c.tool_name='cli.start' AND c.target_kind='device' AND c.target_id IN ($2,'cli.start') AND c.status IN ('executing','succeeded')",
            request,
            device
        );
        if call.is_null() {
            return Err(CoreError::Forbidden);
        }
        let now = self.team_time().await?;
        if let Some(group) = call["group"].as_str() {
            self.bind_group_session(session, group).await?;
        }
        if one!(
            self,
            "SELECT to_jsonb(group_id) FROM app.group_cli_sessions WHERE wid=app.current_wid() AND session_key=$1",
            session
        ) != call["group"]
        {
            return Err(conflict("会话不属于本群"));
        }
        if exec!(
            self,
            "INSERT INTO app.bot_cli_tool_records(wid,tool_call_id,task_id,bot_id,session_key,tool_name,action,sent_at) VALUES(app.current_wid(),$1,$2,$3,$4,'cli.start','start',$5) ON CONFLICT DO NOTHING",
            request,
            s(&call, "task"),
            s(&call, "bot"),
            session,
            now
        ) == 0
            && one!(
                self,
                "SELECT to_jsonb(session_key) FROM app.bot_cli_tool_records WHERE wid=app.current_wid() AND tool_call_id=$1",
                request
            ) != session
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    /// The destination calls this when the exact input has drained, even when
    /// the bot stopped without issuing another cli.send.
    pub async fn team_answer_completed(&mut self, bot: &str, reference: &str) -> Result<()> {
        trusted(self.context())?;
        let now = self.team_time().await?;
        if exec!(
            self,
            "UPDATE app.bot_cli_dispatches SET answer_ref=NULL,updated_at=$3 WHERE wid=app.current_wid() AND bot_id=$1 AND answer_ref=$2 AND status='needs_user'",
            bot,
            reference,
            now
        ) > 0
        {
            self.team_changed(now).await?
        }
        Ok(())
    }
    pub(super) async fn team_expire_bots(&mut self, facts: &Snapshot, now: i64) -> Result<bool> {
        let list = rows!(
            self,
            "SELECT to_jsonb(d) FROM app.bot_cli_dispatches d WHERE d.wid=app.current_wid() AND d.next_check<=$1 AND NOT d.send_uncertain AND NOT EXISTS(SELECT FROM app.cli_team_effects e WHERE e.wid=d.wid AND e.bot_dispatch_id=d.id AND e.operation='bot-send') AND d.status='running' AND d.updated_at<=$1-1800000 ORDER BY d.next_check,d.legacy_seq LIMIT 10 FOR UPDATE SKIP LOCKED",
            now
        );
        for d in &list {
            if self.batch_full() {
                return Ok(true);
            }
            let session = facts.sessions.get(s(d, "session_key")).unwrap_or(&V::Null);
            let key = s(d, "id");
            let skip = session["online"] != true
                || matches!(s(session, "state"), "waiting" | "running")
                || one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_runs WHERE wid=app.current_wid() AND lead_key=$1 AND status IN ('active','paused') LIMIT 1",
                    s(d, "session_key")
                ) == true;
            if skip {
                exec!(
                    self,
                    "UPDATE app.bot_cli_dispatches SET next_check=$2 WHERE wid=app.current_wid() AND id=$1",
                    key,
                    now + 60000
                );
            } else {
                exec!(
                    self,
                    "UPDATE app.bot_cli_dispatches SET status='cancelled',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                    key,
                    now
                );
                self.team_changed(now).await?
            }
        }
        Ok(list.len() == 10)
    }

    pub async fn team_bot_command(
        &mut self,
        cipher: &WorkspaceCipher,
        port: Option<&dyn BotInputs<PgWrite>>,
        op: &str,
        a: &V,
    ) -> Result<V> {
        owner(self.context(), true)?;
        let now = self.team_time().await?;
        let token = field(a, &["id"], 128);
        let key = s(a, "key").trim();
        if token.is_empty() && (op != "cancel" || key.is_empty()) {
            return Err(invalid("请提供派活 id 或会话 key"));
        }
        if !key.is_empty() && !panel::valid_key(key) {
            return Err(invalid("会话 key 无效"));
        }
        let d = one!(
            self,
            "SELECT to_jsonb(d) FROM app.bot_cli_dispatches d JOIN app.bots b ON (d.wid,d.bot_id)=(b.wid,b.id) WHERE d.wid=app.current_wid() AND b.owner_user_id='local-owner' AND b.status='active' AND (($1<>'' AND d.id=$1) OR ($1='' AND d.session_key=$2 AND d.status IN ('running','needs_user'))) ORDER BY d.created_at DESC,d.legacy_seq DESC LIMIT 1 FOR UPDATE OF d",
            &token,
            key
        );
        let dispatch = s(&d, "id");
        let session = s(&d, "session_key");
        if op == "decide" {
            if d.is_null() {
                return Err(decision_error("这段对话已经结束，请直接在对话里回复"));
            }
            let port = port.ok_or(CoreError::MissingService)?;
            if port.groups().bot(self, s(&d, "bot_id")).await?.external {
                return Err(CoreError::Forbidden);
            }
            let q = field(a, &["questionId"], 128);
            let answer = field(a, &["answer"], 1000);
            if answer.is_empty() || q.is_empty() {
                return Err(CoreError::Invalid);
            }
            if d["answered_id"] == q && (!d["answer_ref"].is_null() || d["status"] != "needs_user")
            {
                return if d["answer_text"] == answer {
                    Ok(json!({"ok":true}))
                } else {
                    Err(decision_error("已经答过了"))
                };
            }
            if d["status"] != "needs_user" || !d["answer_ref"].is_null() || question(&d) != q {
                return Err(decision_error("问题已经更新，请看最新的"));
            }
            let request = compact(
                json!({"id":dispatch,"clientId":id(),"botId":d["bot_id"],"conversationId":d["conversation_id"],"groupId":d["group_id"],"quoteId":d["group_message_id"],"title":d["title"],"answer":answer}),
            );
            let reference = port.answer(self, &request).await?;
            exec!(
                self,
                "UPDATE app.bot_cli_dispatches SET answered_id=$2,answer_text=$3,answer_at=$4,answer_ref=$5,question_id=$6,updated_at=$4 WHERE wid=app.current_wid() AND id=$1",
                dispatch,
                q,
                answer,
                now,
                reference,
                id()
            );
            self.team_changed(now).await?;
            return Ok(json!({"ok":true}));
        }
        let accept = op == "accept";
        let changed = if accept {
            d["status"] == "needs_user" && d["answer_ref"].is_null()
        } else {
            matches!(s(&d, "status"), "running" | "needs_user")
        };
        let mut res = json!({"ok":true});
        res[match op {
            "stop" => "stopped",
            "cancel" => "cancelled",
            "accept" => "accepted",
            _ => return Err(CoreError::NotFound),
        }] = changed.into();
        if changed {
            self.team_close_scope(closure::Scope::Dispatch(dispatch), now)
                .await?;
            self.team_release_dispatch(cipher, dispatch, now).await?;
            exec!(
                self,
                "UPDATE app.bot_cli_dispatches SET status=$2,question=CASE WHEN $2='completed' THEN NULL ELSE question END,updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
                dispatch,
                if accept { "completed" } else { "cancelled" },
                now
            );
            if op == "stop" {
                for link in parse(&d, "team_runs_json").as_array().into_iter().flatten() {
                    if one!(
                        self,
                        "SELECT to_jsonb(true) FROM app.cli_team_runs WHERE wid=app.current_wid() AND id=$1 AND lead_key=$2",
                        s(link, "id"),
                        session
                    ) == true
                    {
                        self.team_cancel(cipher, s(link, "id"), now).await?
                    }
                }
                self.team_stage(
                    cipher,
                    json!({"op":"stop","id":format!("bot-stop:{dispatch}"),"sessionKey":session}),
                    now,
                )
                .await?
            } else {
                res["id"] = dispatch.into();
                res["key"] = session.into()
            }
            self.team_changed(now).await?
        }
        Ok(res)
    }
    // D07 can reuse a task for multiple inputs. The input receipt at the time
    // of the call narrows the binding, but only delivery_task_id can grant it.
    // Legacy tasks without an input receipt still have that durable binding.
    async fn private_dispatch_callback(&mut self, scope: &BotScope<'_>, call: &V) -> Result<V> {
        let bound = one!(
            self,
            "WITH latest AS (
                SELECT regexp_replace(client_message_id,':r[0-9]+$','') AS source,status,created_at
                FROM app.conversation_inputs
                WHERE wid=app.current_wid() AND task_id=$1 AND bot_id=$2 AND conversation_id=$3
                ORDER BY (created_at<=$5) DESC,input_seq DESC LIMIT 1
             )
             SELECT jsonb_build_object('id',d.id,'valid',d.delivery_task_id=$1 AND
                 (i.source IS NULL OR (i.status='accepted' AND i.created_at<=$5 AND
                    i.source='cli-dispatch:'||d.id||':'||d.sent_at::text)))
             FROM app.bot_cli_dispatches d LEFT JOIN latest i ON true
             WHERE d.wid=app.current_wid() AND d.session_key=$4 AND d.group_id IS NULL
               AND d.bot_id=$2 AND d.conversation_id=$3
               AND ((i.source IS NULL AND d.delivery_task_id=$1)
                 OR regexp_replace(i.source,':[0-9]+$','')='cli-dispatch:'||d.id)
             ORDER BY d.created_at DESC,d.legacy_seq DESC LIMIT 1",
            s(call, "task"),
            scope.bot,
            scope.conversation,
            scope.session,
            call["created"].as_i64()
        );
        if !bound.is_null() && bound["valid"] != true {
            return Err(conflict("派活已变更，请重新确认 dispatchId"));
        }
        Ok(bound["id"].clone())
    }

    /// A D08 tool call is admitted only for its already bound bot, conversation
    /// and session. The tool runner supplies these values, never model arguments.
    pub async fn team_bot_tool(
        &mut self,
        cipher: &WorkspaceCipher,
        port: &dyn BotInputs<PgWrite>,
        scope: &BotScope<'_>,
        a: &V,
    ) -> Result<V> {
        self.team_bot_tool_body(cipher, port, scope, a, None).await
    }

    /// Compare the original arguments to the tool ledger. Only the privately
    /// prepared prompt is staged in the encrypted effect.
    pub async fn team_bot_tool_body(
        &mut self,
        cipher: &WorkspaceCipher,
        port: &dyn BotInputs<PgWrite>,
        scope: &BotScope<'_>,
        a: &V,
        prepared: Option<(&str, usize)>,
    ) -> Result<V> {
        let now = self.team_time().await?;
        trusted(self.context())?;
        let BotScope {
            bot,
            session,
            conversation,
            request,
            turn,
            ..
        } = *scope;
        if request.trim().is_empty() || !panel::valid_key(session) || a["key"] != session {
            return Err(CoreError::Forbidden);
        }
        let call = one!(
            self,
            "SELECT jsonb_build_object('task',t.id,'group',g.group_id,'root',g.root_id,'name',b.name,
                'session',t.authorized_session_id,'action',c.tool_name,'state',c.status,'taskStatus',t.status,
                'created',c.created_at,'bound',g.dispatch_id,'boundSent',g.dispatch_sent_at)
             FROM app.tool_calls c JOIN app.tasks t ON (t.wid,t.id,t.bot_id,t.conversation_id)=(c.wid,c.task_id,c.bot_id,c.conversation_id)
             JOIN app.conversations v ON (v.wid,v.id,v.bot_id)=(t.wid,t.conversation_id,t.bot_id)
             JOIN app.bots b ON (b.wid,b.id)=(v.wid,v.bot_id)
             LEFT JOIN app.group_deliveries g ON (g.wid,g.task_id,g.bot_id)=(t.wid,t.id,t.bot_id) AND g.status='running'
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.bot_id=$2 AND c.conversation_id=$3 AND v.status='open'
               AND b.status='active' AND b.owner_user_id='local-owner' AND c.arguments_json::jsonb=$4
               AND c.target_kind='device' AND c.target_id=$5 AND c.owner_user_id='local-owner'",
            request,
            bot,
            conversation,
            a,
            session.split_once(':').map(|(d, _)| d)
        );
        let task = s(&call, "task");
        let action = s(&call, "action");
        let verdict = s(a, "verdict");
        if task.is_empty()
            || action != "cli.approve"
                && action
                    != if verdict.is_empty() {
                        "cli.send"
                    } else {
                        "cli.review"
                    }
        {
            return Err(CoreError::Forbidden);
        }
        if port.groups().bot(self, bot).await?.external {
            return Err(CoreError::Forbidden);
        }
        // Lock the session before checking receipts or selecting its latest
        // dispatch. Row locks alone cannot exclude a concurrent new dispatch.
        if action != "cli.approve" {
            exec!(
                self,
                "SELECT pg_advisory_xact_lock(hashtextextended('bot-dispatch:'||app.current_wid()::text||$1,0))",
                session
            );
        }
        let caller = format!("bot:{bot}:{conversation}");
        let cached = self.team_cache(&caller, "bot-tool", request).await?;
        if !cached.is_null() {
            return Ok(
                if cached["status"] == "in_progress" && action != "cli.approve" {
                    parse(&cached, "result_json")
                } else {
                    stored(&cached, request)
                },
            );
        }
        if call["state"] != "executing" || call["taskStatus"] != "running" {
            return Err(CoreError::Forbidden);
        }
        self.team_can_use_key(session).await?;
        if let ToolPermission::ConsentRequired(reason) = self
            .check_group_tool(port.groups(), task, action, a)
            .await?
        {
            return Ok(fail(reason));
        }
        if action == "cli.approve" {
            return self
                .team_bot_approve(cipher, port, scope, &call, a, now)
                .await;
        }
        let title = field(a, &["title"], 40);
        let text = prepared.map_or_else(|| s(a, "text"), |v| v.0).trim();
        if !title.is_empty() && (a.get("dispatchId").is_some() || !verdict.is_empty()) {
            return Err(invalid("新派活不能指定 dispatchId"));
        }
        // Pick the newest dispatch across all owners and states first. Even
        // a cancelled replacement supersedes the previous dispatch forever.
        let latest = one!(
            self,
            "SELECT to_jsonb(d) FROM app.bot_cli_dispatches d WHERE wid=app.current_wid() AND session_key=$1
             ORDER BY created_at DESC,legacy_seq DESC LIMIT 1 FOR UPDATE",
            session
        );
        let previous = latest["sent_at"].as_i64().unwrap_or_default();
        let now = now.max(previous.checked_add(1).ok_or(CoreError::Conflict)?);
        let open = matches!(s(&latest, "status"), "running" | "needs_user");
        let mut linked = open;
        // A new title may replace a pending question. A delayed callback for
        // another dispatch must not cancel that newer question either.
        if title.is_empty() || latest["status"] == "needs_user" {
            let bound = if call["group"].is_null() {
                self.private_dispatch_callback(scope, &call).await?
            } else {
                if !call["bound"].is_null() && call["boundSent"] != latest["sent_at"] {
                    return Err(conflict("派活轮次已变更，请核对最新结果"));
                }
                call["bound"].clone()
            };
            let explicit = a.get("dispatchId");
            if explicit.is_some_and(|id| !id.is_string() || id != &latest["id"])
                || !bound.is_null() && bound != latest["id"]
            {
                return Err(conflict("派活已变更，请重新确认 dispatchId"));
            }
            // Preserve supplements to ongoing private work. Never infer a
            // historical target just from the session key.
            linked |= explicit.is_some() || !bound.is_null();
            if !linked && (!verdict.is_empty() || call["group"].is_string()) {
                return Err(conflict("请提供原派活的 dispatchId"));
            }
            if linked && !open && !matches!(dispatch_status(&latest), "completed" | "failed") {
                return Err(conflict("派活不存在或已取消，请核对 dispatchId"));
            }
        }
        let active = if linked { latest } else { V::Null };
        if !active.is_null()
            && (active["bot_id"] != bot
                || active["group_id"] != call["group"]
                || (call["group"].is_null() && active["conversation_id"] != conversation))
        {
            return Err(CoreError::Forbidden);
        }
        let dispatch = if title.is_empty() {
            s(&active, "id").to_owned()
        } else {
            id()
        };
        let resume = linked && !open;
        if resume
            && (active["result_at"].as_i64().is_some_and(|at| at < previous)
                || active["result_turn"]
                    .as_i64()
                    .is_some_and(|turn| turn <= active["after_turn"].as_i64().unwrap_or_default()))
        {
            return Err(conflict("派活结果已过期，请核对最新结果"));
        }
        if open && !matches!(verdict, "" | "cancelled") {
            return Err(conflict(if active["status"] == "running" {
                "这一单还在进行中，请等本轮结果返回"
            } else {
                "这一单正等用户决定，用户答复后不带 title 用 cli.send 继续"
            }));
        }
        if !active.is_null() {
            let prior = s(&active, "id");
            if verdict == "cancelled" || (!title.is_empty() && active["status"] == "needs_user") {
                self.team_close_scope(closure::Scope::Dispatch(prior), now)
                    .await?;
                self.team_release_dispatch(cipher, prior, now).await?;
            } else if active["send_uncertain"] == true
                || active["status"] == "running"
                    && one!(
                        self,
                        "SELECT to_jsonb(true) FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key) WHERE e.wid=app.current_wid() AND e.bot_dispatch_id=$1 AND e.operation='bot-send' AND o.state IN ('sending','unknown') LIMIT 1",
                        prior
                    ) == true
            {
                return Err(conflict("派活投递未确认，请核对会话或先取消这单派活"));
            }
        }
        let dir = if !title.is_empty() {
            shots::wants(&a["shots"], &title, text).then(shots::folder)
        } else {
            active["shots_dir"]
                .as_str()
                .filter(|_| active["shots_off"] == 0)
                .map(str::to_owned)
        };
        let prompt = if let Some(dir) = dir.as_deref()
            && (!title.is_empty() || resume)
        {
            shots::prompt(text, dir, !title.is_empty())
        } else {
            text.to_owned()
        };
        let digest = prompt_hash(&prompt);
        let mut output = if !title.is_empty() {
            if !active.is_null() && active["status"] != "needs_user" {
                return Err(conflict(format!(
                    "该会话已有进行中的派活「{}」，补充说明请带 dispatchId 且不带 title",
                    s(&active, "title")
                )));
            }
            if active["status"] == "needs_user" {
                exec!(
                    self,
                    "UPDATE app.bot_cli_dispatches SET status='cancelled',updated_at=$2 WHERE wid=app.current_wid() AND id=$1 AND status='needs_user'",
                    s(&active, "id"),
                    now
                );
            }
            exec!(
                self,
                "INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,title,done_when_json,checks_json,team_runs_json,status,after_turn,prompt_hash,sent_at,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,'[]','running',$8,$9,$10,$10,$10)",
                &dispatch,
                bot,
                session,
                conversation,
                &title,
                json!(strings(&a["doneWhen"], 6)).to_string(),
                a.get("checks").map_or_else(|| "[]".into(), V::to_string),
                turn,
                &digest,
                now
            );
            let message = if call["group"].is_string() {
                let card = json!({"id":dispatch,"groupId":call["group"],"rootId":call["root"],"botId":bot,"taskId":task,"title":title});
                Some(port.group_card(self, &card).await?)
            } else {
                None
            };
            exec!(
                self,
                "UPDATE app.bot_cli_dispatches SET git_base=$2,shots_dir=$3,session_id=$4,group_id=$5,group_root_id=$6,group_message_id=$7 WHERE wid=app.current_wid() AND id=$1",
                &dispatch,
                scope.git_base,
                dir.as_deref(),
                call["session"].as_str(),
                call["group"].as_str(),
                call["root"].as_str(),
                message
            );
            json!({"sent":true,"key":session,"dispatchId":dispatch})
        } else if verdict.is_empty() || verdict == "rework" {
            if linked {
                // Keep the old round in the timeline and leave its tool records
                // and receipts intact. Only the new sent_at can settle this send.
                exec!(
                    self,
                    "UPDATE app.bot_cli_dispatches SET status='running',after_turn=$2,prompt_hash=$3,
                        sent_at=$4,updated_at=$4,next_check=0,send_uncertain=false,
                        relay_json=CASE WHEN $5 THEN (coalesce(relay_json::jsonb,'[]') ||
                            jsonb_build_array(jsonb_build_object('round',rework_count+1,'at',$4::bigint,
                                'previous',result_at,'reason',result_reason,'followup',$6::boolean)))::text ELSE relay_json END,
                        rework_count=rework_count+CASE WHEN $5 THEN 1 ELSE 0 END,
                        pending_result_due=NULL,pending_result_turn=NULL,pending_result_sent=NULL,pending_result_end=NULL,
                        result_turn=NULL,result_at=NULL,result_reason=NULL,result_text=NULL,result_error=NULL,
                        checks_json=CASE WHEN status='running' THEN checks_json ELSE '[]' END,git_changes_json=NULL,
                        delivered_at=NULL,delivery_task_id=NULL,delivery_attempts=0,
                        question=NULL,question_id=NULL,options_json=NULL,
                        answer_ref=NULL,answered_id=NULL,answer_at=NULL,answer_text=NULL
                     WHERE wid=app.current_wid() AND id=$1",
                    &dispatch,
                    turn,
                    &digest,
                    now,
                    resume,
                    verdict.is_empty()
                );
            }
            if verdict.is_empty() {
                compact(json!({"sent":true,"key":session,"dispatchId":active["id"]}))
            } else {
                json!({"reviewed":true,"key":session,"dispatchId":dispatch,"status":"running",
                    "reworks":active["rework_count"].as_i64().unwrap_or_default()+1})
            }
        } else {
            let status = match verdict {
                "needs_user" => {
                    exec!(
                        self,
                        "UPDATE app.bot_cli_dispatches SET question=$2,question_id=$3,options_json=$4,
                            answer_ref=NULL,answered_id=NULL,answer_text=NULL,answer_at=NULL
                         WHERE wid=app.current_wid() AND id=$1",
                        &dispatch,
                        field(a, &["text"], 1000),
                        id(),
                        a.get("options").map(V::to_string)
                    );
                    "needs_user"
                }
                "cancelled" => "cancelled",
                "accepted" => dispatch_status(&active),
                _ => return Err(invalid("无效的派活决定")),
            };
            // Acknowledgement records a receipt without rewriting the outcome
            // or moving a historical result to the top of the board.
            if verdict != "accepted" {
                exec!(
                    self,
                    "UPDATE app.bot_cli_dispatches SET status=$2,updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
                    &dispatch,
                    status,
                    now
                );
            }
            json!({"reviewed":true,"key":session,"dispatchId":dispatch,"status":status})
        };
        if call["group"].is_null() && (!title.is_empty() || verdict == "needs_user") {
            let (key, text) = if verdict == "needs_user" {
                (
                    format!("cli-dispatch-question:{dispatch}:{}", active["sent_at"]),
                    format!(
                        "需要你决定（{}）：{}",
                        s(&active, "title"),
                        field(a, &["text"], 1000)
                    ),
                )
            } else {
                (
                    format!("cli-dispatch-start:{dispatch}"),
                    format!("已派发到 NexAgent：{title}"),
                )
            };
            port.notice(
                self,
                &json!({"botId":bot,"conversationId":conversation,"key":key,"text":text}),
            )
            .await?;
        }
        if verdict.is_empty() || verdict == "rework" {
            if !dispatch.is_empty() {
                exec!(
                    self,
                    "UPDATE app.bot_cli_dispatches SET base_turn=$2,base_ended_at=$3,shots_tasks_json=CASE WHEN shots_off=1 OR shots_dir IS NULL OR shots_tasks_json::jsonb ? $4 THEN shots_tasks_json ELSE (shots_tasks_json::jsonb || jsonb_build_array($4::text))::text END WHERE wid=app.current_wid() AND id=$1",
                    &dispatch,
                    scope.base_turn,
                    scope.base_ended_at,
                    task
                );
            }
            if let Some((_, count)) = prepared
                && count > 0
            {
                if call["group"].is_string() {
                    return Err(CoreError::Forbidden);
                }
                output["attachedImages"] = json!(count);
            }
            self.team_stage(cipher,json!({"id":format!("bot:{}",hash(&json!([bot,conversation,request]).to_string())),"op":"bot-send","sessionKey":session,"text":sender(s(&call,"name"),&prompt),"actor":format!("bot:{bot}"),"toolCallId":request,"dispatchId":dispatch,"sentAt":now,"receipt":{"caller":caller,"command":"bot-tool","request":request},"completion":output}),now).await?;
            output["queued"] = true.into()
        }
        exec!(
            self,
            "INSERT INTO app.bot_cli_tool_records(wid,tool_call_id,task_id,bot_id,dispatch_id,session_key,tool_name,action,sent_at) VALUES(app.current_wid(),$1,$2,$3,nullif($4,''),$5,$6,$7,$8)",
            request,
            task,
            bot,
            &dispatch,
            session,
            action,
            if !verdict.is_empty() {
                verdict
            } else if !title.is_empty() {
                "dispatch"
            } else {
                "send"
            },
            now
        );
        let pending = output["queued"] == true;
        let result = if pending {
            json!({"ok":false,"uncertain":true,"data":output})
        } else {
            success("", output)
        };
        exec!(
            self,
            "INSERT INTO app.cli_team_call_receipts(wid,caller_key,command,request_id,status,result_json,created_at,updated_at) VALUES(app.current_wid(),$1,'bot-tool',$2,$5,$3,$4,$4)",
            caller,
            request,
            result.to_string(),
            now,
            if pending { "in_progress" } else { "done" }
        );
        self.team_changed(now).await?;
        Ok(result)
    }
}
impl<M: Send> PgTx<M> {
    /// Re-read the durable result after a claim (including stale cancellation).
    pub async fn team_bot_outcome(&mut self, scope: &BotScope<'_>) -> Result<V> {
        trusted(self.context())?;
        let caller = format!("bot:{}:{}", scope.bot, scope.conversation);
        let row = self.team_cache(&caller, "bot-tool", scope.request).await?;
        if row.is_null() {
            return Err(CoreError::Conflict);
        }
        Ok(stored(&row, scope.request))
    }
}
impl PgWrite {
    /// D25 calls this on a completed turn, including replay after sync.
    pub async fn team_bot_result(
        &mut self,
        port: &dyn BotInputs<PgWrite>,
        session: &str,
        turn: i64,
        sent: i64,
        result: &V,
        captures: Option<shots::Batch>,
    ) -> Result<bool> {
        trusted(self.context())?;
        let now = self.team_time().await?.max(sent);
        let mut d = one!(
            self,
            "UPDATE app.bot_cli_dispatches d SET status=$10,send_uncertain=false,
                pending_result_due=NULL,pending_result_turn=NULL,pending_result_sent=NULL,pending_result_end=NULL,
                result_turn=$2,result_reason=coalesce($4,'end'),result_text=$5,result_at=$6,updated_at=$6,
                result_error=$7,checks_json=$8,git_changes_json=coalesce($9,git_changes_json),
                delivered_at=NULL,delivery_task_id=NULL,delivery_attempts=0
             WHERE wid=app.current_wid() AND session_key=$1 AND sent_at=$3 AND status='running' AND after_turn<$2
               AND NOT EXISTS(SELECT FROM app.cli_team_runs r WHERE r.wid=d.wid AND r.lead_key=d.session_key AND r.status IN ('active','paused') AND d.team_runs_json::jsonb @> jsonb_build_array(jsonb_build_object('id',r.id)))
               AND NOT EXISTS(SELECT FROM app.cli_team_handoffs h JOIN app.cli_team_runs r ON (r.wid,r.id)=(h.wid,h.run_id)
                 WHERE h.wid=d.wid AND r.lead_key=d.session_key AND h.status IN ('requested','stopping','launching')
                   AND d.team_runs_json::jsonb @> jsonb_build_array(jsonb_build_object('id',r.id))) RETURNING to_jsonb(d)",
            session,
            turn,
            sent,
            result["reason"].as_str(),
            result["text"].as_str(),
            now,
            result["error"].as_str(),
            result["checks"]
                .as_array()
                .map_or_else(|| "[]".to_owned(), |v| json!(v).to_string()),
            result["changes"].as_object().map(|v| json!(v).to_string()),
            result_status(s(result, "reason"))
        );
        if d.is_null() {
            return Ok(false);
        }
        if d["group_id"].is_string() && !self.queue_group_dispatch(port.groups(), &d).await? {
            // The original group card may have been withdrawn during the
            // device read. Settle the turn without retaining or forwarding
            // the reply. Actual delivery errors still abort the transaction.
            exec!(
                self,
                "UPDATE app.bot_cli_dispatches SET result_text=NULL,result_error=NULL,
                    git_changes_json=NULL,checks_json='[]',shots_off=1,shots_json=NULL
                 WHERE wid=app.current_wid() AND id=$1",
                s(&d, "id")
            );
            self.team_changed(now).await?;
            return Ok(true);
        }
        if let Some(dir) = d["shots_dir"].as_str() {
            let (clean, _) = shots::split(s(&d, "result_text"), dir);
            let saved = if let Some(batch) = captures {
                self.team_save_pictures(port, &d, batch).await?
            } else {
                None
            };
            d = one!(
                self,
                "UPDATE app.bot_cli_dispatches d SET result_text=$2,shots_json=coalesce($3,shots_json) WHERE wid=app.current_wid() AND id=$1 RETURNING to_jsonb(d)",
                s(&d, "id"),
                clean,
                saved
            );
        }
        if d["group_id"].is_string() {
            self.team_changed(now).await?;
            return Ok(true);
        }
        let reference = port.result(self, &d).await?;
        exec!(
            self,
            "UPDATE app.bot_cli_dispatches SET delivered_at=$2,delivery_task_id=$3,delivery_attempts=delivery_attempts+1 WHERE wid=app.current_wid() AND id=$1",
            s(&d, "id"),
            now,
            reference
        );
        self.team_changed(now).await?;
        Ok(true)
    }
}
