//! One workflow transaction reserves the call, mutates team state and stages
//! device work. The adapter only sees that work after the transaction commits.
use crate::{
    ReadTx, WriteTx,
    events::{Effect, EffectKey},
    postgres::{Attempt, Decision, Outcome, PgRead, PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result, access::Principal, domains::teams::*, legacy_crypto::WorkspaceCipher,
};
use core_wire::domains::teams::TeamCall;
use serde_json::{Value as V, json};
use uuid::Uuid;

macro_rules! exec {
 ($tx:expr,$sql:expr $(,$p:expr)* $(,)?)=>{sqlx::query($sql)$(.bind($p))*.execute($tx.connection()).await.map_err(db_error)?.rows_affected()}
}
macro_rules! one {
 ($tx:expr,$sql:expr $(,$p:expr)* $(,)?)=>{sqlx::query_scalar::<_,V>($sql)$(.bind($p))*.fetch_optional($tx.connection()).await.map_err(db_error)?.unwrap_or_default()}
}
macro_rules! rows {
 ($tx:expr,$sql:expr $(,$p:expr)* $(,)?)=>{sqlx::query_scalar::<_,V>($sql)$(.bind($p))*.fetch_all($tx.connection()).await.map_err(db_error)?}
}
// Keep the mutable borrow local to each attempt. A lending async closure
// here prevents the callers' futures from satisfying Send. Only replay
// transaction-local work after end_item has rolled back SQL, staged effects
// and notifications. Never retry COMMIT or device IO.
macro_rules! team_retry_sql {
    ($tx:ident, $method:ident($($arg:expr),* $(,)?)) => {{
        // A burst can allocate up to 20 workers. Timeouts use more of the
        // transaction budget than a lost version check.
        let mut attempt = 0;
        loop {
            $tx.begin_item().await?;
            let result = $tx.$method($($arg),*).await;
            match $tx.end_item(result).await? {
                Err(CoreError::Conflict) if attempt < 20 => {}
                Err(CoreError::Busy) if attempt < 2 => {}
                result => break result,
            }
            attempt += 1;
        }
    }};
}
fn id() -> String {
    Uuid::new_v4().to_string()
}
fn s<'a>(v: &'a V, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}
fn parse(v: &V, key: &str) -> V {
    serde_json::from_str(s(v, key)).unwrap_or_default()
}
fn fail(error: impl Into<String>) -> V {
    json!({"ok":false,"error":error.into()})
}
fn retry(error: &str) -> V {
    json!({"ok":false,"error":error,"data":{"retryable":true}})
}
fn success(text: impl Into<String>, data: V) -> V {
    json!({"ok":true,"text":text.into(),"data":data})
}
fn unknown(request: &str) -> V {
    json!({"ok":false,"status":"unknown","uncertain":true,"error":format!("该请求（requestId: {request}）状态未确认，严禁重复执行；请运行 `nex status` 或 `nex inbox` 核对实际结果。")})
}
fn stored(row: &V, request: &str) -> V {
    let mut res = parse(row, "result_json");
    match s(row, "status") {
        "done" if res["ok"].is_boolean() => res,
        "unknown" if res["ok"] == false => {
            res["status"] = "unknown".into();
            res["uncertain"] = true.into();
            res
        }
        _ => unknown(request),
    }
}
fn field(args: &V, keys: &[&str], len: usize) -> String {
    keys.iter()
        .find_map(|k| args.get(*k).filter(|v| !v.is_null()))
        .and_then(V::as_str)
        .unwrap_or_default()
        .chars()
        .take(len)
        .collect::<String>()
        .trim()
        .into()
}
fn strings(value: &V, max: usize) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(V::as_str)
        .chain(value.as_str().into_iter().flat_map(|x| x.split(',')))
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .take(max)
        .map(|x| x.chars().take(400).collect())
        .collect()
}
fn body(a: &V) -> String {
    field(a, &["body", "text"], 64000)
}
fn compact(mut v: V) -> V {
    if let Some(o) = v.as_object_mut() {
        o.retain(|_, v| !v.is_null())
    }
    v
}
#[derive(Default)]
struct CallTarget {
    seat: Option<(String, String)>,
    assignment: Option<String>,
}

struct Command<'a> {
    call: &'a TeamCall,
    key: String,
    device: String,
    request: String,
    retry: Option<String>,
    worker: V,
    run: V,
    now: i64,
    cipher: &'a WorkspaceCipher,
    facts: &'a Snapshot,
}
impl Command<'_> {
    fn args(&self) -> &V {
        &self.call.args
    }
    fn run_id(&self) -> &str {
        s(&self.run, "id")
    }
    fn receipt(&self) -> V {
        if self.retry.is_some() {
            return V::Null;
        }
        json!({"caller":self.key,"command":self.call.command,"request":self.request})
    }
}
pub(super) enum DepState {
    Ready,
    Waiting(Vec<String>),
    Failed { dep: String, phase: String },
    Missing(String),
}
impl<M> PgTx<M> {
    async fn team_time(&mut self) -> Result<i64> {
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    async fn team_cache(&mut self, key: &str, cmd: &str, req: &str) -> Result<V> {
        Ok(one!(
            self,
            "SELECT to_jsonb(c) FROM app.cli_team_call_receipts c WHERE wid=app.current_wid() AND caller_key=$1 AND command=$2 AND request_id=$3",
            key,
            cmd,
            req
        ))
    }
    async fn team_settings(&mut self) -> Result<V> {
        Ok(self.team_settings_snapshot().await?.1)
    }
    async fn team_settings_snapshot(&mut self) -> Result<(Option<String>, V)> {
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT settings_json FROM app.cli_team_settings WHERE wid=app.current_wid() AND id=1",
        )
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let mut saved: V = raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| CoreError::Internal)?
            .unwrap_or_default();
        let mut v = settings();
        if let (Some(dst), Some(src)) = (v.as_object_mut(), saved.as_object_mut()) {
            // New runs take the current defaults. Existing runs own their snapshots.
            src.remove("limits");
            dst.append(src);
        }
        Ok((raw, v))
    }
    async fn team_run(&mut self, key: &str) -> Result<V> {
        Ok(one!(
            self,
            "SELECT to_jsonb(r)||jsonb_build_object('_version',r.xmin::text) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND lead_key=$1 AND status IN ('active','paused') LIMIT 1",
            key
        ))
    }
    async fn team_worker(&mut self, run: &str, name: &str) -> Result<V> {
        Ok(one!(
            self,
            "SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid() AND run_id=$1 AND name=$2",
            run,
            name
        ))
    }
    async fn team_task(&mut self, worker: &str) -> Result<V> {
        Ok(one!(
            self,
            "SELECT to_jsonb(t)||jsonb_build_object('assignment_id',d.id,'assignment_status',d.status,'followup_spec',d.followup_spec) FROM app.cli_team_tasks t LEFT JOIN app.cli_team_dispatches d ON (d.wid,d.task_id,d.worker_id)=(t.wid,t.id,t.worker_id) WHERE t.wid=app.current_wid() AND t.worker_id=$1 ORDER BY (d.status IN ('starting','running','unknown')) DESC NULLS LAST,t.legacy_seq DESC,d.legacy_seq DESC LIMIT 1",
            worker
        ))
    }
    async fn team_gate(&mut self, w: &str) -> Result<V> {
        Ok(one!(
            self,
            "SELECT to_jsonb(g) FROM app.cli_team_reviews g WHERE wid=app.current_wid() AND (implementer=$1 OR reviewer=$1) LIMIT 1",
            w
        ))
    }
    async fn team_dependency(&mut self, worker: &V) -> Result<String> {
        let w = s(worker, "id");
        Ok(acceptance(
            s(worker, "status"),
            s(&self.team_task(w).await?, "status"),
            self.team_gate(w).await?["phase"].as_str(),
        ))
    }
    pub(super) async fn team_dependencies(
        &mut self,
        run: &str,
        after: &[String],
    ) -> Result<DepState> {
        let mut pending = Vec::new();
        for dep in after {
            let w = self.team_worker(run, dep).await?;
            if w.is_null() {
                return Ok(DepState::Missing(dep.clone()));
            }
            let phase = self.team_dependency(&w).await?;
            match phase.as_str() {
                "accepted" => {}
                "failed" | "cancelled" => {
                    return Ok(DepState::Failed {
                        dep: dep.clone(),
                        phase,
                    });
                }
                _ => pending.push(dep.clone()),
            }
        }
        if pending.is_empty() {
            Ok(DepState::Ready)
        } else {
            Ok(DepState::Waiting(pending))
        }
    }
}
impl PgRead {
    pub async fn team_result(&mut self, call: &TeamCall, facts: &Snapshot) -> Result<Option<V>> {
        if !matches!(self.context().principal(),Principal::Device(d) if *d==facts.device)
            || facts.key
                != format!(
                    "{}:{}",
                    facts.device,
                    call.r#ref.as_deref().unwrap_or_default()
                )
        {
            return Err(CoreError::Forbidden);
        }
        if !facts.current_link || !self.team_binding_allows(call, &facts.key).await? {
            return Err(CoreError::Forbidden);
        }
        let req = call.request().unwrap_or_else(|| call.call_id.clone());
        let cache = self.team_cache(&facts.key, &call.command, &req).await?;
        Ok((!cache.is_null()).then(|| stored(&cache, &req)))
    }
}
impl PgWrite {
    async fn team_changed(&mut self, _now: i64) -> Result<()> {
        // D23's state triggers feed the batched sync outbox. The scheduler
        // needs a commit wakeup, not an ordered cursor for every team write.
        self.notify_on_commit(TOPIC);
        Ok(())
    }

    // xmin is an opaque equality token local to this transaction. The
    // notification revision can disappear on ACK and timestamps can tie.
    async fn team_apply_run(&mut self, run: &V, now: i64, clear_limit: bool) -> Result<()> {
        if exec!(
            self,
            "UPDATE app.cli_team_runs SET updated_at=greatest(updated_at,$2),
             limit_hit=CASE WHEN $4 THEN NULL ELSE limit_hit END
             WHERE wid=app.current_wid() AND id=$1 AND xmin::text=$3 AND status=$5",
            s(run, "id"),
            now,
            s(run, "_version"),
            clear_limit,
            s(run, "status")
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    async fn team_discard_call(&mut self, key: &str, cmd: &str, req: &str) -> Result<()> {
        exec!(
            self,
            "DELETE FROM app.cli_team_call_receipts WHERE wid=app.current_wid() AND caller_key=$1 AND command=$2 AND request_id=$3 AND status='in_progress'",
            key,
            cmd,
            req
        );
        Ok(())
    }
    async fn team_finish_call(&mut self, receipt: &V, res: &V, now: i64) -> Result<()> {
        let status = if res["uncertain"] == true {
            "unknown"
        } else {
            "done"
        };
        if exec!(
            self,
            "UPDATE app.cli_team_call_receipts SET status=$4,result_json=$5,updated_at=$6 WHERE wid=app.current_wid() AND caller_key=$1 AND command=$2 AND request_id=$3 AND status IN ('in_progress','unknown')",
            s(receipt, "caller"),
            s(receipt, "command"),
            s(receipt, "request"),
            status,
            res.to_string(),
            now
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    /// Snapshot comes from the current DCP link, never from command arguments.
    pub async fn team_call(
        &mut self,
        call: &TeamCall,
        facts: &Snapshot,
        cipher: &WorkspaceCipher,
    ) -> Result<V> {
        if read_only(&call.command) {
            return Err(CoreError::Invalid);
        }
        if let Some(v) = team_identity(self.context().principal(), call, facts)? {
            return Ok(v);
        }
        let mut target = CallTarget::default();
        team_retry_sql!(self, team_attempt(call, facts, cipher, &mut target))
    }
    async fn team_attempt(
        &mut self,
        call: &TeamCall,
        facts: &Snapshot,
        cipher: &WorkspaceCipher,
        target: &mut CallTarget,
    ) -> Result<V> {
        let key = facts.key.clone();
        if !self.team_binding_allows(call, &key).await? {
            return Ok(fail("原工人指派已失效，请在当前工人会话中执行"));
        }
        let device = facts.device.clone();
        let cmd = call.command.as_str();
        let req = call.request().unwrap_or_else(|| call.call_id.clone());
        let track = mutating(cmd) && !(cmd == "pool" && call.args["action"] == "list");
        if track && req.is_empty() {
            return Ok(unknown(&req));
        }
        if track {
            let cache = self.team_cache(&key, cmd, &req).await?;
            if !cache.is_null() {
                if matches!(s(&cache, "status"), "unknown" | "in_progress")
                    && let Some(res) = self.team_evidence(cipher, &key, cmd, &req).await?
                {
                    let at = self.team_time().await?;
                    self.team_finish_call(
                        &json!({"caller":key,"command":cmd,"request":req}),
                        &res,
                        at,
                    )
                    .await?;
                    self.team_changed(at).await?;
                    return Ok(res);
                }
                return Ok(stored(&cache, &req));
            }
        }
        // A lost acknowledgment is a lookup only. The prior receipt might
        // have expired, or another run may already own the short name.
        if call.args["_receiptOnly"] == true {
            return Ok(unknown(&req));
        }
        let now = self.team_time().await?;
        if track && exec!(
            self,
            "INSERT INTO app.cli_team_call_receipts(wid,caller_key,command,request_id,status,created_at,updated_at)
             VALUES(app.current_wid(),$1,$2,$3,'in_progress',$4,$4)
             ON CONFLICT(wid,caller_key,command,request_id) DO NOTHING",
            &key,cmd,&req,now
        ) == 0 {
            // The winner may also have finished the call while we waited.
            return Err(CoreError::Conflict);
        }
        // A board lookup or replay must never reopen a failed assignment.
        if !matches!(cmd, "board" | "pool" | "park") {
            self.team_revive_self(call, facts).await?;
        }
        let (worker, run) = match self.team_actor(call, facts).await? {
            Ok(v) => v,
            Err(v) => {
                if track {
                    self.team_discard_call(&key, cmd, &req).await?;
                }
                return Ok(v);
            }
        };
        // A retry may join a concurrently created run, but an operation on an
        // existing run must never switch to another run or recycled seat.
        if let Some((run_id, worker_id)) = target.seat.as_ref() {
            if run_id != s(&run, "id") || worker_id != s(&worker, "id") {
                let result = fail("协作已变更，请确认当前任务");
                if track {
                    self.team_finish_call(
                        &json!({"caller":key,"command":cmd,"request":req}),
                        &result,
                        now,
                    )
                    .await?;
                }
                return Ok(result);
            }
        } else if !run.is_null() {
            target.seat = Some((s(&run, "id").to_owned(), s(&worker, "id").to_owned()));
        }
        let c = Command {
            call,
            key,
            device,
            request: req,
            retry: None,
            worker,
            run,
            now,
            cipher,
            facts,
        };
        let mut result = if !c.worker.is_null()
            && matches!(cmd, "ask" | "escalate" | "note")
            && !self.team_gate(s(&c.worker, "id")).await?.is_null()
            && self.team_task(s(&c.worker, "id")).await?["assignment_status"] != "running"
        {
            fail("该指派已结束")
        } else if let Some(error) = deny(cmd, !c.worker.is_null(), call.native) {
            fail(error)
        } else if matches!(
            cmd,
            "park" | "stop" | "send" | "reply" | "done" | "approve" | "decide"
        ) && c
            .args()
            .get("runId")
            .is_some_and(|requested| requested != &c.run["id"])
        {
            fail("协作已变更，请核对当前指派")
        } else {
            match cmd {
                "stop" => {
                    if !c.run.is_null() {
                        self.team_apply_run(&c.run, c.now, false).await?;
                    }
                    self.team_stop_with_facts(
                        cipher,
                        c.run_id(),
                        &field(c.args(), &["worker", "target"], 64),
                        c.args()["reason"].as_str().unwrap_or("主会话停止"),
                        false,
                        now,
                        Some(c.facts),
                    )
                    .await?
                }
                "done" => self.team_done(&c).await?,
                "park" if c.worker.is_null() => self.team_park(&c).await?,
                "pool" if c.worker.is_null() && c.args()["action"] == "list" => {
                    return self.team_pool_list(&c).await;
                }
                "pool" if c.worker.is_null() => self.team_pool(&c).await?,
                "approve" => self.team_approve(&c).await?,
                "decide" => self.team_decide(&c).await?,
                "board" => return self.team_board(&c).await,
                "task" => self.team_task_details(&c).await?,
                "ask" | "note" | "escalate" => self.team_worker_message(&c).await?,
                "inbox" | "pull-ack" => self.team_inbox(&c).await?,
                "send" | "reply" => self.team_lead_message(&c).await?,
                "report" => self.team_report(&c, &mut target.assignment).await?,
                "start" => self.team_start(&c).await?,
                "handoff" => {
                    if c.run.is_null() {
                        fail("当前没有进行中的协作")
                    } else {
                        let target = field(c.args(), &["worker", "target"], 64);
                        if target.is_empty() {
                            fail("缺少工人名称：`nex handoff <工人> --to <agent>`")
                        } else {
                            match self
                                .team_worker_handoff(
                                    c.cipher,
                                    c.facts,
                                    &c.run,
                                    &target,
                                    c.args(),
                                    Some(&c.request),
                                    now,
                                )
                                .await
                            {
                                Ok(v) => v,
                                Err(CoreError::NotFound) => fail(format!("找不到工人 {target}")),
                                Err(err @ CoreError::Cli { .. }) => fail(err.public().message),
                                Err(err) => return Err(err),
                            }
                        }
                    }
                }
                "wake" => self.team_devices(&c).await?,
                _ => fail(format!("未知命令：{cmd}。运行 `nex guide` 查看完整用法。")),
            }
        };
        if result["ok"] == true && c.worker.is_null() && cmd == "start" && c.run.is_null() {
            self.team_script(&c.key, cmd, &mut result, now).await?;
        }
        if result["ok"] == true
            && matches!(cmd, "report" | "ask" | "escalate")
            && !c.worker.is_null()
        {
            // This action belongs to the open turn, one past the durable end.
            exec!(self,"UPDATE app.cli_team_dispatches SET last_action_turn=greatest(last_action_turn,
                coalesce((SELECT turn FROM app.cli_turn_end WHERE wid=app.current_wid() AND session_key=$2),0)+1),nudge_due=NULL
              WHERE wid=app.current_wid() AND worker_id=$1 AND status='running'",s(&c.worker,"id"),&c.key);
        }
        self.team_pending_hint(&c, &mut result).await?;
        if matches!(cmd, "task" | "inbox") && result["ok"] == true {
            self.team_changed(now).await?;
        }
        if track {
            if result["data"]["retryable"] == true {
                self.team_discard_call(&c.key, cmd, &c.request).await?;
            } else {
                self.team_finish_call(&c.receipt(), &result, now).await?
            }
            self.team_changed(now).await?;
        }
        Ok(result)
    }
}
fn team_identity(principal: &Principal, call: &TeamCall, facts: &Snapshot) -> Result<Option<V>> {
    let Principal::Device(device) = principal.clone() else {
        return Err(CoreError::Forbidden);
    };
    if !call.valid() || device != facts.device {
        return Err(CoreError::Invalid);
    }
    if call.command == "open" {
        return Ok(Some(fail(
            "nex open 已移除，请用 nex start（跨设备加 --device）",
        )));
    }
    let Some(reference) = call.r#ref.as_deref() else {
        return Ok(Some(fail(
            "无法确认调用会话身份，请在活跃会话内执行协作命令",
        )));
    };
    let key = format!("{device}:{reference}");
    if key != facts.key || !facts.current_link {
        return Err(CoreError::Forbidden);
    }

    Ok(None)
}
impl<M> PgTx<M> {
    async fn team_actor(
        &mut self,
        call: &TeamCall,
        facts: &Snapshot,
    ) -> Result<std::result::Result<(V, V), V>> {
        let cmd = call.command.as_str();
        let key = facts.key.as_str();
        let task = if matches!(cmd, "task" | "report") {
            call.args.get("taskId")
        } else {
            None
        };
        let matches=rows!(self,"SELECT to_jsonb(w)||jsonb_build_object('live',r.status IN ('active','paused'),'run',to_jsonb(r)||jsonb_build_object('_version',r.xmin::text)) FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id)
 WHERE w.wid=app.current_wid() AND w.session_key=$1 AND ($2::text IS NULL OR EXISTS(SELECT FROM app.cli_team_tasks t WHERE (t.wid,t.worker_id,t.run_id,t.id)=(w.wid,w.id,r.id,$2)))
 ORDER BY (r.status IN ('active','paused')) DESC,w.created_at DESC,w.legacy_seq DESC LIMIT 2",key,task.and_then(V::as_str));
        let worker = matches.first().cloned().unwrap_or_default();
        // A reservation can settle while a receipt is being claimed. Check
        // the actual seat selected by this statement as well as the caller.
        if worker["parked"] == true || worker["binding_id"] != call.args["_teamBinding"] {
            return Ok(Err(fail("原工人指派已失效，请在当前工人会话中执行")));
        }
        if matches.get(1).is_some_and(|v| v["live"] == true)
            || task.is_some() && worker["live"] != true
        {
            return Ok(Err(fail("无法确定当前工人任务，请确认 taskId")));
        }
        if worker["live"] == true && !self.team_run(key).await?.is_null() {
            return Err(CoreError::Conflict);
        }
        if !worker["review_replaced_by"].is_null() {
            return Ok(Err(json!({
                "ok": false,
                "error": "该任务已交接给其他工人，当前指派已失效，请勿继续执行",
                "data": {"code": "stale_assignment"}
            })));
        }
        if call.native && !worker.is_null() {
            return Ok(Err(fail("协作工人不能通过原生入口执行协作命令")));
        }
        if worker.is_null() {
            if !facts.synced {
                return Ok(Err(retry("当前电脑的会话尚未同步，请稍后重试")));
            }
            if facts.detached_worker {
                return Ok(Err(fail("工人不能执行主会话命令")));
            }
            if call.native {
                if !facts.active {
                    return Ok(Err(fail(
                        "未在当前设备同步到该活跃原生会话，或会话已停止/归档",
                    )));
                }
                if facts.managed {
                    return Ok(Err(fail("托管会话不能通过原生入口执行协作命令")));
                }
            } else if !facts.active || !facts.managed {
                return Ok(Err(fail(
                    "只能在活跃的 NexBot 托管会话中执行该命令；原生会话请通过原生入口调用",
                )));
            }
        }
        let mut run = if worker.is_null() {
            self.team_run(key).await?
        } else {
            worker["run"].clone()
        };
        if run.is_null() && cmd == "inbox" {
            run = one!(
                self,
                "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND lead_key=$1 ORDER BY created_at DESC, legacy_seq DESC LIMIT 1",
                key
            )
        }

        Ok(Ok((worker, run)))
    }
    async fn team_pending_hint(&mut self, c: &Command<'_>, result: &mut V) -> Result<()> {
        let call = c.call;
        let cmd = call.command.as_str();
        if call.native && result["ok"] == true && !matches!(cmd, "inbox" | "pull" | "pull-ack") {
            let pending=one!(self,"SELECT to_jsonb(count(*)) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient='lead' AND status='pending' AND read_at IS NULL",c.run_id()).as_i64().unwrap_or_default();
            if pending > 0 {
                let text = s(result, "text");
                result["text"] =
                    format!("{text}\n\n另有 {pending} 条待拉取汇报，运行 `nex inbox` 查看。")
                        .into();
                result["data"]["unread"] = pending.into()
            }
        }

        Ok(())
    }
}
impl PgRead {
    pub async fn team_read(
        &mut self,
        call: &TeamCall,
        facts: &Snapshot,
        cipher: &WorkspaceCipher,
        boot: Uuid,
    ) -> Result<V> {
        if !read_only(&call.command) {
            return Err(CoreError::Invalid);
        }
        if let Some(v) = team_identity(self.context().principal(), call, facts)? {
            return Ok(v);
        }
        let cmd = call.command.as_str();
        if !self.team_binding_allows(call, &facts.key).await? {
            return Ok(fail("原工人指派已失效，请在当前工人会话中执行"));
        }
        let (worker, run) = match self.team_actor(call, facts).await? {
            Ok(v) => v,
            Err(v) => return Ok(v),
        };
        let key = facts.key.clone();
        let device = facts.device.clone();
        let req = call.request().unwrap_or_else(|| call.call_id.clone());
        let now = self.team_time().await?;
        let c = Command {
            call,
            key,
            device,
            request: req,
            retry: None,
            worker,
            run,
            now,
            cipher,
            facts,
        };

        if let Some(error) = deny(cmd, !c.worker.is_null(), call.native) {
            return Ok(fail(error));
        }
        let mut result = match cmd {
            "devices" => dispatch::devices(&c)?,
            "status" if c.args()["pool"] == true && c.worker.is_null() => {
                self.team_pool_list(&c).await?
            }
            "pull" => self.team_pull(&c).await?,
            "guide" | "models" | "agents" | "read" | "status" => self.team_query(&c).await?,
            _ => fail(format!("未知命令：{cmd}。运行 `nex guide` 查看完整用法。")),
        };
        if result["ok"] == true && c.worker.is_null() && matches!(cmd, "guide" | "agents") {
            self.team_read_script(boot, &c.key, cmd, &mut result)
                .await?;
        }
        self.team_pending_hint(&c, &mut result).await?;
        Ok(result)
    }
}

mod approvals;
mod authorize;
mod batch;
mod board;
mod bot_approvals;
mod bot_tools;
mod bots;
pub use bot_tools::{BotCallInfo, BotFinance, BotListDevice, BotListScope, BotStatusItem};
pub use effects::Work;
mod cards;
mod closure;
mod delivery;
mod dispatch;
mod groups;
mod models;
mod notifications;
mod pictures;
mod probes;
mod pull;
mod relay;
mod scripts;
#[cfg(test)]
fn legacy_cases() -> V {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/D23/legacy.json"
    )))
    .unwrap()
}
mod effects;
mod handoff;
mod help;
mod life;
mod lifecycle;
mod mail;
mod panel;
mod pool;
mod worker_history;
pub use worker_history::WorkerHistory;
mod receipts;
mod recover;
mod report;
mod retirement;
mod reuse;
mod review;
mod revive;
mod settings;
#[cfg(all(test, feature = "test-support"))]
pub(crate) mod tests;
mod turn;
mod turn_results;
mod views;
