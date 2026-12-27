//! A call applies at most one bounded page in the caller's fenced write.
//! No cursor escapes the transaction that changed the corresponding rows.
use super::steps::STEPS;
use super::*;
const ROWS: i64 = 64;
const SLICE: i64 = 16;
const MAX_RESCANS: i32 = 3;

struct Progress {
    phase: String,
    cursor: String,
    pages: i64,
    rows: i64,
    rescans: i32,
}

impl Progress {
    fn rewind(&mut self, phase: &str) -> Result<bool> {
        if self.rescans >= MAX_RESCANS {
            return Err(CoreError::Conflict);
        }
        self.rescans += 1;
        self.advance(phase);
        Ok(false)
    }
    fn advance(&mut self, phase: &str) {
        self.phase = phase.to_owned();
        self.cursor.clear();
    }
}

impl PgWrite {
    pub async fn apply_forget(
        &mut self,
        owner: &str,
        key: &str,
        chat: Option<&Services>,
        erasers: Option<&Erasers>,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        self.check_manager(owner)?;
        let (raw,status):(Option<String>,String)=sqlx::query_as(
            "SELECT CASE WHEN f.status<>'cleaning' OR p.phase='verify' THEN f.plan_json END,f.status
            FROM app.memory_forget_rules f LEFT JOIN app.memory_erasure_progress p
             ON p.wid=f.wid AND p.rule_id=f.id WHERE f.id=$1")
            .bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let mut response = json!({"id":key,"status":"completed"});
        if let Some(raw) = raw {
            let original: ForgetPlan =
                serde_json::from_str(&raw).map_err(|_| CoreError::Invalid)?;
            response["documents"] = json!(original.documents.len());
            response["messages"] = json!(original.messages.len());
            response["workspaceMemories"] = json!(original.workspace_memories.len());
            response["kbBooks"] = json!(original.kb_books.len());
        }
        if status == "completed" {
            return Ok(response);
        }
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.memory_journal_intents WHERE rule_id=$1)",
            key
        ) {
            return Err(CoreError::Busy);
        }
        let hooks = erasers.ok_or(CoreError::MissingService)?;
        let progress = self.clean_page(owner, key, chat, hooks).await?;
        if let Some(page) = progress {
            response["status"] = json!("cleaning");
            response["phase"] = json!(page.phase);
            response["pages"] = json!(page.pages);
            self.notify_on_commit("memory.due");
        }
        Ok(response)
    }

    async fn clean_page(
        &mut self,
        owner: &str,
        key: &str,
        chat: Option<&Services>,
        hooks: &Erasers,
    ) -> Result<Option<Progress>> {
        let created = exec!(
            self,
            "INSERT INTO app.memory_erasure_progress(wid,rule_id,phase,updated_at)
            VALUES(app.current_wid(),$1,'stop',$2) ON CONFLICT DO NOTHING",
            key,
            now()
        );
        if created > 0 {
            // Imports may load the journal before tasks and note edits.
            // Bind their small projection keys before the first scrub,
            // not after the corresponding history has been destroyed.
            exec!(self,"INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
                SELECT s.wid,s.rule_id,s.kind,s.target_id FROM app.memory_erasure_scope s
                WHERE s.wid=app.current_wid() AND s.rule_id=$1 AND s.kind IN ('conversations','editors')
                ON CONFLICT DO NOTHING",key);
            exec!(
                self,
                "UPDATE app.memory_forget_rules SET status='cleaning' WHERE id=$1",
                key
            );
        }
        let (phase, cursor, pages, rescans, reduction): (String, String, i64, i32, i32) =
            sqlx::query_as(
                "SELECT phase,cursor_key,pages,rescan_count,greatest(reduction,
             coalesce((SELECT attempts FROM app.memory_forget_retry WHERE rule_id=$1),0))
             FROM app.memory_erasure_progress WHERE rule_id=$1",
            )
            .bind(key)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let mut p = Progress {
            phase,
            cursor,
            pages,
            rows: 0,
            rescans,
        };
        let mut scope = None;
        let mut moved = false;
        // Bound empty predicates too. A long series of empty relations
        // must not consume an entire transaction's time before the next
        // heavy update. Persist the first step not yet visited.
        let mut visits = 0;
        while visits < 20 && !self.batch_full() {
            visits += 1;
            let heavy = STEPS.iter().any(|s| s.name == p.phase && s.heavy());
            let budget = (ROWS >> (reduction.min(6) + i32::from(heavy))).max(1);
            if p.rows >= budget {
                break;
            }
            let limit = (budget - p.rows).min(if heavy { SLICE / 2 } else { SLICE });
            match p.phase.as_str() {
                "stop" => {
                    // D07 increments run_generation when fencing the run.
                    // Its worker writes ended_at later, once unblocked.
                    let active:Vec<String>=vals!(self,"SELECT id FROM app.tasks WHERE id IN
                        (SELECT target_id FROM app.memory_pending_targets WHERE rule_id=$1 AND kind='tasks')
                        AND ended_at IS NULL AND status<>'cancelling' ORDER BY id LIMIT 1",key);
                    if active.is_empty() {
                        p.advance(STEPS[0].name)
                    } else {
                        self.stop_tasks(
                            &active,
                            "消息已撤回",
                            chat.ok_or(CoreError::MissingService)?,
                        )
                        .await?;
                        p.rows += 1;
                    }
                }
                "freeze" => {
                    if moved {
                        break;
                    }
                    // The task mask already covers these messages. Page the
                    // secondary keys independently from destructive writes.
                    let limit = (1024_i64 >> reduction.min(6)).max(16);
                    let (count,last):(i64,Option<String>)=sqlx::query_as(r#"
                      WITH page AS MATERIALIZED (
                        SELECT m.id FROM app.message m WHERE m.wid=app.current_wid()
                        AND m.task_id IS NOT NULL AND m.content IS DISTINCT FROM '[已遗忘]' AND m.id COLLATE "C">$2
                        AND m.task_id IN (SELECT target_id FROM app.memory_pending_targets
                          WHERE wid=app.current_wid() AND rule_id=$1 AND kind='tasks')
                        ORDER BY m.id COLLATE "C" LIMIT $3
                      ), added AS (INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
                        SELECT app.current_wid(),$1,'messages',id FROM page ON CONFLICT DO NOTHING)
                      SELECT count(*),max(id COLLATE "C") FROM page"#)
                      .bind(key).bind(&p.cursor).bind(limit).fetch_one(self.connection()).await.map_err(db_error)?;
                    if count == limit {
                        let last = last.ok_or(CoreError::Internal)?;
                        if last <= p.cursor {
                            return Err(CoreError::Conflict);
                        }
                        p.cursor = last;
                    } else {
                        p.advance("expand");
                    }
                    moved = true;
                    break;
                }
                "expand" => {
                    self.expand_forget(key).await?;
                    p.advance("routine");
                    moved = true;
                    break;
                }
                "routine" | "job" | "related" => {
                    let (stage, next) = match p.phase.as_str() {
                        "routine" => (ForgetStage::RoutineReceipts, "job"),
                        "job" => (ForgetStage::JobReceipts, "related"),
                        _ => (ForgetStage::Related, "mirrors"),
                    };
                    if scope.is_none() {
                        scope = Some(self.forget_scope(key).await?);
                    }
                    let plan = scope.as_ref().ok_or(CoreError::Internal)?;
                    if plan.tasks.is_empty() && stage != ForgetStage::Related {
                        p.advance(next);
                    } else {
                        let batch = hooks
                            .redact_page(
                                self,
                                ForgetPage {
                                    rule_id: key,
                                    stage,
                                    plan,
                                    after: &p.cursor,
                                    limit: limit as usize,
                                },
                            )
                            .await?;
                        batch.validate(&p.cursor, limit as usize)?;
                        p.rows += batch.affected as i64;
                        if let Some(after) = batch.next {
                            p.cursor = after;
                            // Even a filtered provider page with no mutations
                            // advances exactly once per committed cursor.
                            moved = true;
                            break;
                        }
                        p.advance(next);
                    }
                }
                "mirrors" => match self.forget_mirror_page(key, &p.cursor, limit).await? {
                    Some((after, n)) => {
                        p.cursor = after;
                        p.rows += n.max(1);
                    }
                    None => p.advance("forgotten_tasks"),
                },
                "forgotten_tasks" => {
                    let count=exec!(self,"INSERT INTO app.memory_forgotten_tasks(wid,task_id)
                        SELECT t.wid,t.id FROM app.tasks t WHERE t.id IN
                         (SELECT target_id FROM app.memory_pending_targets WHERE rule_id=$1 AND kind='tasks')
                        AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)
                        ORDER BY t.id LIMIT $2 ON CONFLICT DO NOTHING",key,limit) as i64;
                    p.rows += count;
                    if count < limit {
                        p.advance("task_recall");
                    }
                }
                "stewards" => {
                    let bots: Vec<String> = vals!(
                        self,
                        "SELECT target_id FROM app.memory_pending_targets WHERE kind='bots' AND rule_id=$1",
                        key
                    );
                    if !bots.is_empty() {
                        let count = exec!(
                            self,
                            concat!(
                                "INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at) ",
                                include_str!("stewards.sql"),
                                " ORDER BY t.topic_id LIMIT $4 ON CONFLICT(wid,topic_id,principal) DO UPDATE SET role='steward',granted_by_bot='system',quote='',task_id='',updated_at=excluded.updated_at"
                            ),
                            owner,
                            &bots,
                            now(),
                            limit
                        ) as i64;
                        p.rows += count;
                        if count < limit {
                            p.advance("verify")
                        }
                    } else {
                        p.advance("verify");
                    }
                }
                "verify" => {
                    if moved {
                        break;
                    }
                    if scope.is_none() {
                        scope = Some(self.forget_scope(key).await?);
                    }
                    if self
                        .finish_forget(
                            owner,
                            key,
                            scope.as_ref().ok_or(CoreError::Internal)?,
                            hooks,
                            &mut p,
                        )
                        .await?
                    {
                        return Ok(None);
                    }
                    moved = true;
                    break;
                }
                name => {
                    if moved && name == "message" && p.rescans > 0 {
                        break;
                    }
                    let i = STEPS
                        .iter()
                        .position(|s| s.name == name)
                        .ok_or(CoreError::Internal)?;
                    let (count, after) = STEPS[i]
                        .run(self, key, &p.cursor, limit, p.rescans > 0)
                        .await?;
                    p.rows += count;
                    if count < limit {
                        let next = STEPS.get(i + 1).map_or("stewards", |s| s.name);
                        p.advance(if next == "task_recall" {
                            "freeze"
                        } else {
                            next
                        });
                    } else {
                        p.cursor = after;
                    }
                }
            }
            moved = true;
        }
        if !moved {
            return Err(CoreError::Busy);
        }
        p.pages += 1;
        exec!(
            self,
            "UPDATE app.memory_erasure_progress SET phase=$2,cursor_key=$3,pages=$4,
            processed=processed+$5,updated_at=$6,rescan_count=$7,
            reduction=CASE WHEN successes>=3 AND reduction=$8 THEN greatest(0,$8-1) ELSE $8 END,
            successes=CASE WHEN reduction<>$8 OR successes>=3 THEN 0 ELSE successes+1 END WHERE rule_id=$1",
            key,
            &p.phase,
            &p.cursor,
            p.pages,
            p.rows,
            now(),p.rescans,reduction.min(6)
        );
        exec!(
            self,
            "DELETE FROM app.memory_forget_retry WHERE rule_id=$1",
            key
        );
        Ok(Some(p))
    }

    async fn expand_forget(&mut self, key: &str) -> Result<u64> {
        Ok(exec!(
            self,
            "INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
          SELECT s.wid,s.rule_id,s.kind,s.target_id FROM app.memory_erasure_scope s
          WHERE s.rule_id=$1 AND NOT EXISTS(SELECT FROM app.memory_pending_targets p
            WHERE p.wid=s.wid AND p.rule_id=$1 AND p.kind=s.kind AND p.target_id=s.target_id)
          ON CONFLICT DO NOTHING",
            key
        ))
    }

    async fn forget_scope(&mut self, key: &str) -> Result<ForgetPlan> {
        let raw: String = val!(
            self,
            "SELECT plan_json FROM app.memory_forget_rules WHERE id=$1",
            key
        );
        let mut plan: ForgetPlan = serde_json::from_str(&raw).map_err(|_| CoreError::Internal)?;
        let targets:Vec<(String,Vec<String>)>=sqlx::query_as("SELECT kind,array_agg(target_id ORDER BY target_id COLLATE \"C\")
             FROM app.memory_pending_targets WHERE rule_id=$1 AND kind IN ('messages','documents','memories','workspaceMemories')
             GROUP BY kind").bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        for (kind, ids) in targets {
            match kind.as_str() {
                "messages" => plan.messages = ids,
                "memories" => plan.memories = ids,
                "documents" => plan.documents = ids,
                "workspaceMemories" => plan.workspace_memories = ids,
                _ => return Err(CoreError::Internal),
            }
        }
        Ok(plan)
    }

    async fn finish_forget(
        &mut self,
        owner: &str,
        key: &str,
        plan: &ForgetPlan,
        hooks: &Erasers,
        p: &mut Progress,
    ) -> Result<bool> {
        // lock_workflow covers this check and the terminal update. Task
        // cancellation already fenced the previous execution generation.
        // The indexed check already located the late rows. Remember a
        // small tail here rather than sweeping all message keys a second
        // time. Larger backlogs still go through the bounded freeze cursor.
        let late=exec!(self,"INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
            SELECT m.wid,$1,'messages',m.id FROM app.message m WHERE m.wid=app.current_wid()
            AND m.task_id IN (SELECT target_id FROM app.memory_pending_targets WHERE kind='tasks' AND rule_id=$1)
            AND m.content IS DISTINCT FROM '[已遗忘]' AND NOT EXISTS(SELECT FROM app.memory_pending_targets p
                WHERE p.wid=m.wid AND p.rule_id=$1 AND p.kind='messages' AND p.target_id=m.id)
            LIMIT 64 ON CONFLICT DO NOTHING",key);
        if late > 0 {
            return p.rewind(if late < 64 { "expand" } else { "freeze" });
        }
        if self.expand_forget(key).await? > 0 {
            return p.rewind("stop");
        }
        let missing:bool=val!(self,"SELECT EXISTS(SELECT FROM app.tasks t WHERE id=ANY($1)
             AND ((ended_at IS NULL AND status<>'cancelling') OR NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)))",&plan.tasks);
        if missing {
            return p.rewind("stop");
        }
        if (!plan.tasks.is_empty() && val!(self, include_str!("receipts.sql"), &plan.tasks))
            || !hooks.verify_forget(self, key, plan).await?
        {
            return p.rewind("routine");
        }
        // Mirror histories are sealed during all later phases. Every other
        // source must still satisfy the exact page predicate under the lock.
        if !plan.bots.is_empty()
            && val!(
                self,
                concat!("SELECT EXISTS(", include_str!("stewards.sql"), ")"),
                owner,
                &plan.bots,
                now()
            )
        {
            return p.rewind("stewards");
        }
        // Share round trips but keep each plan small. CASE stops at
        // the first outstanding step in the same deterministic order.
        for group in STEPS.chunks(8) {
            let mut sql = String::from("SELECT CASE");
            for (index, step) in group.iter().enumerate() {
                sql.push_str(&format!(" WHEN {} THEN {index}", step.probe()));
            }
            sql.push_str(" END");
            let first: Option<i32> = val!(self, &sql, key);
            if let Some(i) = first {
                return p.rewind(group[i as usize].name);
            }
        }
        exec!(
            self,
            "DELETE FROM app.memory_forget_retry WHERE rule_id=$1",
            key
        );
        exec!(
            self,
            "DELETE FROM app.memory_erasure_progress WHERE rule_id=$1",
            key
        );
        exec!(
            self,
            "UPDATE app.memory_forget_rules SET status='completed',completed_at=$2 WHERE id=$1",
            key,
            now()
        );
        Ok(true)
    }
}
