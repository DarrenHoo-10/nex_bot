use super::*;
use core_domain::legacy_digest::hash;

mod mobile;
mod registration;
pub use registration::{CliResult, Completion};
mod suggestion;
mod summary;
mod supervise;
mod translation;
pub use translation::TranslationPart;
mod usage;
pub use usage::{Booking, day_start};

pub(super) const ELIGIBLE:&str="SELECT EXISTS(SELECT FROM app.cli_agent_sessions s JOIN app.cli_session_attention a ON a.wid=s.wid AND a.session_key=s.key
 WHERE s.wid=app.current_wid() AND s.key=$1 AND s.state='idle' AND a.turn_device_ended_at=$2
 AND coalesce(s.live_in,'') NOT IN ('terminal','desktop')
 AND NOT EXISTS(SELECT FROM app.cli_agent_requests WHERE wid=s.wid AND session_key=s.key AND status='pending')
 AND NOT EXISTS(SELECT FROM app.cli_turn_wait t WHERE t.wid=s.wid AND t.session_key=s.key)
 AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w JOIN app.cli_board_changes g ON g.wid=w.wid AND g.workbench_id=w.id
    WHERE w.wid=s.wid AND w.session_key=s.key)
 AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w JOIN app.cli_agent_outbox q ON q.wid=w.wid AND q.workbench_id=w.id
    WHERE w.wid=s.wid AND w.session_key=s.key AND q.status IN ('pending','claimed','uncertain'))
 AND NOT EXISTS(SELECT FROM app.cli_agent_queue_state WHERE wid=s.wid AND session_key=s.key AND paused=1)
 AND NOT EXISTS(SELECT FROM app.cli_agent_workbench WHERE wid=s.wid AND session_key=s.key AND (archived=1 OR deleted_at IS NOT NULL OR pending_handoff_json IS NOT NULL))
 AND NOT EXISTS(SELECT FROM app.cli_team_workers w WHERE w.wid=s.wid AND w.session_key=s.key
    AND (w.status='stopped' OR w.review_replaced_by IS NOT NULL
      OR EXISTS(SELECT FROM app.cli_team_handoffs h WHERE h.wid=w.wid AND h.old_worker_id=w.id
        AND h.status IN ('requested','stopping')))))";

pub struct Task {
    pub attempt: i64,
    pub kind: String,
    pub source: String,
    pub key: String,
    pub input: Value,
    pub reconcile: bool,
}
pub enum State {
    Ready,
    Pending,
    Done(Value),
    Failed,
}

impl<M> PgTx<M> {
    /// Match cli_take_task's strict stale-running cutoff. This is a hint only:
    /// claiming still rechecks the row atomically in a separate transaction.
    pub async fn cli_task_deadline(&mut self, kind: &str) -> Result<Option<i64>> {
        sqlx::query_scalar("SELECT least(
            (SELECT min(due_at) FROM app.cli_tasks WHERE wid=app.current_wid() AND kind=$1 AND state='pending'),
            (SELECT min(due_at) FROM app.cli_tasks WHERE wid=app.current_wid() AND kind=$1 AND state='unknown'),
            (SELECT min(updated_at)+120001 FROM app.cli_tasks WHERE wid=app.current_wid() AND kind=$1 AND state='running'))")
            .bind(kind).fetch_one(self.connection()).await.map_err(db_error)
    }

    pub async fn cli_task_state(
        &mut self,
        kind: &str,
        source: &str,
        c: &WorkspaceCipher,
    ) -> Result<State> {
        let row:Option<(String,Option<String>)>=sqlx::query_as("SELECT state,result FROM app.cli_tasks WHERE wid=app.current_wid() AND kind=$1 AND source_key=$2")
 .bind(kind).bind(source).fetch_optional(self.connection()).await.map_err(db_error)?;
        match row {
            Some((state, result)) => match state.as_str() {
                "done" => Ok(State::Done(
                    c.decrypt_json(&result.ok_or(CoreError::Internal)?)?,
                )),
                "failed" => Ok(State::Failed),
                _ => Ok(State::Pending),
            },
            None => Ok(State::Ready),
        }
    }
    pub async fn cli_task_input(
        &mut self,
        kind: &str,
        source: &str,
        c: &WorkspaceCipher,
    ) -> Result<Option<(String, Value)>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT session_key, input FROM app.cli_tasks
             WHERE wid=app.current_wid() AND kind=$1 AND source_key=$2",
        )
        .bind(kind)
        .bind(source)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        row.map(|(key, input)| Ok((key, c.decrypt_json(&input)?)))
            .transpose()
    }
    pub async fn cli_summary_keys(&mut self) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT s.key FROM app.cli_agent_sessions s LEFT JOIN app.cli_agent_summaries m ON s.wid=m.wid AND m.session_key=s.key
 WHERE s.wid=app.current_wid() AND s.summary_attempt_at<=$1::bigint-600000 AND coalesce(m.retry_at,0)<=$1
 AND EXISTS(SELECT FROM app.cli_agent_turns t WHERE t.wid=s.wid AND t.session_key=s.key AND (t.ended_at,t.turn_id)>(coalesce(m.covered_until,0),coalesce(m.covered_turn_id,'')))
 AND NOT EXISTS(SELECT FROM app.cli_tasks q WHERE q.wid=s.wid AND q.kind='summary' AND q.session_key=s.key AND q.state IN ('pending','running','unknown'))
 ORDER BY s.summary_attempt_at,s.key LIMIT 32")
 .bind(now_ms()).fetch_all(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_eligible(&mut self, key: &str, ended: i64) -> Result<bool> {
        sqlx::query_scalar(ELIGIBLE)
            .bind(key)
            .bind(ended)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn cli_attention(&mut self) -> Result<Value> {
        let mut rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_strip_nulls(jsonb_build_object('key',a.session_key,'phase',a.phase,'rank',CASE a.phase WHEN 'error' THEN 0 WHEN 'needs_you' THEN 10 WHEN 'decide' THEN 11 WHEN 'done' THEN 20 WHEN 'working' THEN 30 WHEN 'dispatched' THEN 31 WHEN 'reviewing' THEN 32 ELSE 40 END,'counted',a.phase IN ('error','needs_you','decide'),'since',coalesce(a.phase_since,0),'seenAt',a.seen_at,'turnEndedAt',a.turn_ended_at,'turnReason',a.turn_reason,'turnByBot',a.turn_by_bot=1,'isChild',coalesce(s.derived,false) OR EXISTS(SELECT FROM app.cli_agent_workbench w WHERE w.wid=a.wid AND w.session_key=a.session_key AND (w.kind<>'main' OR w.parent_id IS NOT NULL)) OR EXISTS(SELECT FROM app.cli_team_workers tw WHERE tw.wid=a.wid AND tw.session_key=a.session_key))) FROM app.cli_session_attention a LEFT JOIN app.cli_agent_sessions s ON s.wid=a.wid AND s.key=a.session_key WHERE a.wid=app.current_wid() AND a.phase IS NOT NULL ORDER BY a.phase_since DESC,a.session_key LIMIT 5000")
 .fetch_all(self.connection()).await.map_err(db_error)?;
        let now = now_ms();
        for row in &mut rows {
            let is_child = row
                .as_object_mut()
                .and_then(|map| map.remove("isChild"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if is_child && matches!(row["phase"].as_str(), Some("done" | "asked")) {
                row["phase"] = json!("idle");
                row["rank"] = json!(40);
                row["counted"] = json!(false);
                continue;
            }
            if matches!(row["phase"].as_str(), Some("error" | "done")) {
                let ended = row["turnEndedAt"].as_i64().unwrap_or_default();
                let seen = ended <= row["seenAt"].as_i64().unwrap_or_default();
                let pending = ended.saturating_add(20000) > now;
                if seen || pending || row["turnReason"] == "interrupted" {
                    row["phase"] = json!("idle");
                    row["rank"] = json!(40);
                    row["counted"] = json!(false);
                    if !seen && pending && !is_child {
                        row["pendingResult"] = json!(true)
                    }
                }
            }
        }
        let needs = rows.iter().filter(|v| v["counted"] == true).count();
        let unread = rows
            .iter()
            .filter(|v| matches!(v["phase"].as_str(), Some("done" | "asked")))
            .count();
        Ok(json!({"type":"attention","sessions":rows,"needsYou":needs,"unread":unread}))
    }
}
impl PgWrite {
    pub(super) fn wake_cli_task(&mut self, kind: &str) {
        let topic = match kind {
            "attention" => "cli.attention",
            "supervision" => "cli.supervision",
            "translation" => "cli.translation",
            "fork" => "cli.fork",
            _ => return,
        };
        self.notify_on_commit(topic);
    }

    pub async fn cli_schedule(
        &mut self,
        kind: &str,
        key: &str,
        source: &str,
        input: &Value,
        due: i64,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let inserted = sqlx::query("INSERT INTO app.cli_tasks(wid,kind,session_key,source_key,input,state,due_at,updated_at)
 VALUES(app.current_wid(),$1,$2,$3,$4,'pending',$5,$6) ON CONFLICT DO NOTHING")
 .bind(kind).bind(key).bind(source).bind(c.encrypt_json(input)?).bind(due).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        if inserted.rows_affected() > 0 {
            self.wake_cli_task(kind);
        }
        Ok(())
    }
    pub async fn cli_plan_summary(
        &mut self,
        key: &str,
        settings: &Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let row:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('title',s.title,'branch',s.git_branch,'until',coalesce(m.covered_until,0),'turn',coalesce(m.covered_turn_id,''),'previous',m.summary_json,'failed',m.failed_batch,'retry',coalesce(m.retry_at,0),'attempt',s.summary_attempt_at,'seen',s.first_seen_at)
 FROM app.cli_agent_sessions s LEFT JOIN app.cli_agent_summaries m ON m.wid=s.wid AND m.session_key=s.key
 WHERE s.wid=app.current_wid() AND s.key=$1 FOR UPDATE OF s").bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(mut input) = row else { return Ok(()) };
        let now = now_ms();
        if counter(&input["retry"])? > now || counter(&input["attempt"])? > now - 600000 {
            return Ok(());
        }
        let mut failed: Option<Vec<String>> = input["failed"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok());
        let rows = loop {
            let rows:Vec<(i64,String,String)>=sqlx::query_as("SELECT ended_at,turn_id,digest_json FROM app.cli_agent_turns
 WHERE wid=app.current_wid() AND session_key=$1 AND ended_at IS NOT NULL AND (ended_at,turn_id)>($2,$3)
 AND ($4::text[] IS NULL OR turn_id=ANY($4)) ORDER BY ended_at,turn_id LIMIT 5")
 .bind(key).bind(counter(&input["until"])?).bind(field(&input,"turn")?).bind(&failed).fetch_all(self.connection()).await.map_err(db_error)?;
            if !rows.is_empty() || failed.take().is_none() {
                break rows;
            }
        };
        input["batch"] = json!(rows.iter().map(|(_, id, _)| id).collect::<Vec<_>>());
        let Some((end, id, _)) = rows.last() else {
            return Ok(());
        };
        if let Some(prev) = input["previous"].as_str() {
            input["previous"] = c.decrypt_json(prev)?
        }
        input["settings"] = settings.clone();
        input["until"] = json!(end);
        input["turn"] = json!(id);
        input["turns"] = json!(
            rows.iter()
                .map(|(_, _, body)| c.decrypt_json::<Value>(body))
                .collect::<Result<Vec<_>>>()?
        );
        sqlx::query("UPDATE app.cli_agent_sessions SET summary_attempt_at=$2 WHERE wid=app.current_wid() AND key=$1").bind(key).bind(now).execute(self.connection()).await.map_err(db_error)?;
        let src = hash(&json!([key, end, id, settings["version"], now]).to_string());
        self.cli_schedule("summary", key, &src, &input, now, c)
            .await
    }
    pub async fn cli_plan_turn(&mut self, key: &str, v: &Value, c: &WorkspaceCipher) -> Result<()> {
        let end = counter(&v["endedAt"])?;
        let turn = counter(&v["turn"])?;
        let src = hash(&json!([key, turn, end]).to_string());
        let now = now_ms();
        if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.cli_tasks WHERE wid=app.current_wid() AND kind='attention' AND source_key=$1)").bind(&src).fetch_one(self.connection()).await.map_err(db_error)?{
            return Ok(())
        }
        self.mobile_pending(key, v, c).await?;
        self.cli_schedule("attention", key, &src, v, now + 300, c)
            .await?;
        self.plan_supervision(key, v, c).await
    }
    pub async fn cli_restore_actions(&mut self, c: &WorkspaceCipher) -> Result<bool> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',a.id,'key',a.session_key,'endedAt',a.ended_at,'turn',a.turn,'due',a.due_at,'kind',a.kind,'error',e.turn_error,'reason',e.turn_reason) FROM app.cli_agent_supervision_actions a
 LEFT JOIN app.cli_session_attention e ON e.wid=a.wid AND e.session_key=a.session_key AND e.turn_device_ended_at=a.ended_at
 JOIN app.cli_agent_sessions s ON s.wid=a.wid AND s.key=a.session_key WHERE a.wid=app.current_wid() AND a.status='pending'
 AND NOT EXISTS(SELECT FROM app.cli_tasks t WHERE t.wid=a.wid AND t.kind='supervision' AND t.source_key=a.id)
 ORDER BY a.due_at,a.legacy_seq LIMIT 64").fetch_all(self.connection()).await.map_err(db_error)?;
        for v in &rows {
            self.cli_schedule(
                "supervision",
                field(v, "key")?,
                field(v, "id")?,
                v,
                counter(&v["due"])?,
                c,
            )
            .await?
        }
        Ok(rows.len() == 64)
    }
    pub async fn cli_take_task(
        &mut self,
        kind: &str,
        source: Option<&str>,
        c: &WorkspaceCipher,
    ) -> Result<Option<Task>> {
        let row:Option<(String,String,String,String,i64)>=sqlx::query_as("WITH pick AS (SELECT * FROM app.cli_tasks WHERE wid=app.current_wid() AND kind=$1 AND ($2::text IS NULL OR source_key=$2)
 AND ((state IN ('pending','unknown') AND due_at<=$3) OR (state='running' AND updated_at<$3::bigint-120000))
 ORDER BY due_at,source_key LIMIT 1 FOR UPDATE SKIP LOCKED)
 UPDATE app.cli_tasks t SET state='running',attempts=t.attempts+1,updated_at=$3 FROM pick p WHERE t.wid=p.wid AND t.source_key=p.source_key AND t.kind=p.kind
 RETURNING t.session_key,t.source_key,t.input,p.state,t.attempts")
 .bind(kind).bind(source).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((key, source, payload, previous, attempt)) = row else {
            return Ok(None);
        };
        let input = match c.decrypt_json(&payload) {
            Ok(v) => v,
            Err(_) => {
                sqlx::query("UPDATE app.cli_tasks SET state='failed' WHERE wid=app.current_wid() AND kind=$1 AND source_key=$2").bind(kind).bind(&source).execute(self.connection()).await.map_err(db_error)?;
                return Ok(None);
            }
        };
        Ok(Some(Task {
            attempt,
            kind: kind.into(),
            source,
            key,
            input,
            reconcile: previous != "pending",
        }))
    }
    pub async fn cli_finish(
        &mut self,
        t: &Task,
        result: &Result<Value>,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let now = now_ms();
        if t.attempt < 1 {
            return Err(CoreError::Conflict);
        }
        let state = match result {
            Ok(_) => "done",
            Err(CoreError::UnknownEffect | CoreError::Timeout | CoreError::Busy) => "unknown",
            Err(_) => "failed",
        };
        let body = result
            .as_ref()
            .ok()
            .filter(|v| !(t.kind == "next_step" && v.is_null()))
            .map(|v| c.encrypt_json(v))
            .transpose()?;
        let n=sqlx::query("UPDATE app.cli_tasks SET state=$3,result=$4,updated_at=$5,due_at=CASE WHEN $6::bigint>=10 THEN 9223372036854775807 ELSE $5::bigint+least(3600000,30000*(1::bigint<<least(7,$6::int-1))) END WHERE wid=app.current_wid() AND kind=$1 AND source_key=$2 AND state='running' AND attempts=$6::bigint AND session_key=$7")
 .bind(&t.kind).bind(&t.source).bind(state).bind(body).bind(now).bind(t.attempt).bind(&t.key).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() == 0 {
            return Err(CoreError::Conflict);
        }
        if state == "unknown" {
            self.wake_cli_task(&t.kind);
        }
        if t.kind == "summary" && result.as_ref().is_ok_and(|v| v["skipped"] == true) {
            return Ok(());
        }
        self.settle(t, result).await?;
        if t.kind == "summary" && state != "unknown" {
            let invalid = result.as_ref().is_ok_and(|v| v["invalid"] == true);
            let exhausted = result.as_ref().is_ok_and(|v| v["budgetSpent"] == true);
            if result.is_err() || invalid || exhausted {
                return self.summary_failure(t, invalid, exhausted).await;
            }
        }
        let input = &t.input;
        let key = &t.key;
        if t.kind == "supervision" && state != "unknown" {
            return self.finish_supervision(t, result, c).await;
        }
        let Ok(v) = result else { return Ok(()) };
        match t.kind.as_str() {
            "summary" => {
                sqlx::query("INSERT INTO app.cli_agent_summaries AS old(wid,session_key,summary_json,covered_until,covered_turn_id,model,generated_at)
 SELECT app.current_wid(),$1,$2,$3,$4,model,$5 FROM app.cli_summary_settings WHERE wid=app.current_wid() AND version=$6 AND EXISTS(SELECT FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 AND first_seen_at=$7)
 ON CONFLICT(wid,session_key) DO UPDATE SET summary_json=$2,covered_until=$3,covered_turn_id=$4,model=excluded.model,generated_at=$5,retry_at=0,parse_failures=0,transient_failures=0,failed_batch=NULL
 WHERE (old.covered_until,old.covered_turn_id)<(excluded.covered_until,excluded.covered_turn_id)")
 .bind(key).bind(c.encrypt_json(&v["summary"])?).bind(counter(&input["until"])?).bind(field(input,"turn")?).bind(now).bind(counter(&input["settings"]["version"])?).bind(counter(&input["seen"])?).execute(self.connection()).await.map_err(db_error)?;
            }
            "translation" => {
                let item = field(input, "itemId")?;
                if self.cli_source(key, item, c).await?["text"] != input["source"] {
                    return Err(CoreError::Conflict);
                }
                let Some(cache) = v["_cache"].as_str() else {
                    return Ok(());
                };
                let data = v["translation"]
                    .as_str()
                    .map(|s| c.encrypt(s))
                    .transpose()?;
                sqlx::query("INSERT INTO app.cli_agent_translations(wid,session_key,item_id,cache_key,ciphertext,updated_at) SELECT app.current_wid(),$1,$2,$3,$4,$5 FROM app.cli_translation_settings WHERE wid=app.current_wid() AND version=$6
 ON CONFLICT(wid,session_key,item_id,cache_key) DO UPDATE SET ciphertext=$4,updated_at=$5")
 .bind(key).bind(item).bind(cache).bind(data).bind(now).bind(counter(&input["settings"]["version"])?).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("DELETE FROM app.cli_agent_translations WHERE wid=app.current_wid() AND legacy_seq=ANY(ARRAY(
                    SELECT legacy_seq FROM app.cli_agent_translations WHERE wid=app.current_wid() ORDER BY updated_at DESC,legacy_seq DESC OFFSET 4000 LIMIT 64))")
                    .execute(self.connection()).await.map_err(db_error)?;
            }
            _ => {}
        }
        Ok(())
    }
}
#[cfg(all(test, feature = "test-support"))]
mod tests;
