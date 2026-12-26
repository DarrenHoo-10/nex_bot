//! A call applies at most one bounded page in the caller's fenced write.
//! No cursor escapes the transaction that changed the corresponding rows.
use super::steps::STEPS;
use super::*;
use std::time::{Duration, Instant};

const ROWS: i64 = 96;
const SLICE: i64 = 24;
const VERIFY_AFTER: Duration = Duration::from_millis(350);

struct Progress {
    phase: String,
    cursor: String,
    pages: i64,
    rows: i64,
}

impl Progress {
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
        let started = Instant::now();
        self.lock_workflow().await?;
        self.check_manager(owner)?;
        let (raw, status): (String, String) = sqlx::query_as(
            "SELECT plan_json,status FROM app.memory_forget_rules WHERE id=$1 FOR NO KEY UPDATE",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::NotFound)?;
        let original: ForgetPlan = serde_json::from_str(&raw).map_err(|_| CoreError::Invalid)?;
        let mut response = json!({"id":key,"status":"completed","documents":original.documents.len(),"messages":original.messages.len(),
            "workspaceMemories":original.workspace_memories.len(),"kbBooks":original.kb_books.len()});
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
        exec!(self,"INSERT INTO app.memory_privacy_maintenance(wid,id,active,cleaning_xid) VALUES(app.current_wid(),1,1,pg_current_xact_id())
            ON CONFLICT(wid,id) DO UPDATE SET active=1,cleaning_xid=pg_current_xact_id()");
        let result = self
            .clean_page(owner, key, chat, hooks, &original, started)
            .await;
        // No committed page grants a subsequent transaction raw visibility.
        exec!(
            self,
            "UPDATE app.memory_privacy_maintenance SET active=0,cleaning_xid=NULL WHERE id=1"
        );
        let progress = result?;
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
        original: &ForgetPlan,
        started: Instant,
    ) -> Result<Option<Progress>> {
        let previous:Option<(String,String,i64)>=sqlx::query_as(
            "SELECT phase,cursor_key,pages FROM app.memory_erasure_progress WHERE rule_id=$1 FOR UPDATE")
            .bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        let (phase, cursor, pages) = if let Some(progress) = previous {
            progress
        } else {
            // Drain writers before freezing source edges and mirror histories.
            // Subsequent pages only hold the compatible NO KEY UPDATE lock.
            exec!(
                self,
                "SELECT id FROM app.memory_forget_rules WHERE id=$1 FOR UPDATE",
                key
            );
            exec!(self,"INSERT INTO app.memory_erasure_progress(wid,rule_id,targets,phase,updated_at)
                SELECT wid,rule_id,targets,'stop',$2 FROM app.memory_erasure_scope WHERE rule_id=$1",key,now());
            exec!(
                self,
                "UPDATE app.memory_forget_rules SET status='cleaning' WHERE id=$1",
                key
            );
            ("stop".into(), String::new(), 0)
        };
        let attempts: i32 = val!(
            self,
            "SELECT coalesce((SELECT attempts FROM app.memory_forget_retry WHERE rule_id=$1),0)",
            key
        );
        let budget = (ROWS >> attempts.min(6)).max(1);
        let mut p = Progress {
            phase,
            cursor,
            pages,
            rows: 0,
        };
        let mut scope = None;
        let mut moved = pages == 0;
        while p.rows < budget && !self.batch_full() {
            let limit = (budget - p.rows).min(SLICE);
            match p.phase.as_str() {
                "stop" => {
                    // D07 increments run_generation when fencing the run.
                    // Its worker writes ended_at later, once unblocked.
                    let active:Vec<String>=vals!(self,"SELECT id FROM app.tasks WHERE id IN
                        (SELECT jsonb_array_elements_text(targets->'tasks') FROM app.memory_erasure_progress WHERE rule_id=$1)
                        AND ended_at IS NULL AND status<>'cancelling' ORDER BY id LIMIT 1",key);
                    if active.is_empty() {
                        p.advance("routine")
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
                "routine" | "job" | "related" => {
                    let (stage, next) = match p.phase.as_str() {
                        "routine" => (ForgetStage::RoutineReceipts, "job"),
                        "job" => (ForgetStage::JobReceipts, "related"),
                        _ => (ForgetStage::Related, "mirrors"),
                    };
                    if scope.is_none() {
                        scope = Some(self.forget_scope(key, original).await?);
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
                        if batch.affected > limit as usize {
                            return Err(CoreError::Invalid);
                        }
                        if batch.affected > 0 {
                            exec!(
                                self,
                                "UPDATE app.memory_erasure_progress SET rescan_hooks=false WHERE rule_id=$1 AND rescan_hooks",
                                key
                            );
                        }
                        p.rows += batch.affected as i64;
                        if let Some(after) = batch.next {
                            if after.is_empty() || after == p.cursor || after.len() > 512 {
                                return Err(CoreError::Conflict);
                            }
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
                         (SELECT jsonb_array_elements_text(targets->'tasks') FROM app.memory_erasure_progress WHERE rule_id=$1)
                        AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)
                        ORDER BY t.id LIMIT $2 ON CONFLICT DO NOTHING",key,limit) as i64;
                    p.rows += count;
                    if count < limit {
                        p.advance(STEPS[0].name);
                    }
                }
                "stewards" => {
                    if !original.bots.is_empty() {
                        let count = exec!(
                            self,
                            concat!(
                                "INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at) ",
                                include_str!("stewards.sql"),
                                " ORDER BY t.topic_id LIMIT $4 ON CONFLICT(wid,topic_id,principal) DO UPDATE SET role='steward',granted_by_bot='system',quote='',task_id='',updated_at=excluded.updated_at"
                            ),
                            owner,
                            &original.bots,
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
                    // Give the final check its own deadline when this page
                    // already used most of its share.
                    if moved && started.elapsed() > VERIFY_AFTER {
                        break;
                    }
                    if scope.is_none() {
                        scope = Some(self.forget_scope(key, original).await?);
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
                    let i = STEPS
                        .iter()
                        .position(|s| s.name == name)
                        .ok_or(CoreError::Internal)?;
                    let (count, after) = STEPS[i].run(self, key, &p.cursor, limit).await?;
                    p.rows += count;
                    if count < limit {
                        p.advance(STEPS.get(i + 1).map_or("stewards", |s| s.name));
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
            processed=processed+$5,updated_at=$6 WHERE rule_id=$1",
            key,
            &p.phase,
            &p.cursor,
            p.pages,
            p.rows,
            now()
        );
        exec!(
            self,
            "DELETE FROM app.memory_forget_retry WHERE rule_id=$1",
            key
        );
        Ok(Some(p))
    }

    async fn forget_scope(&mut self, key: &str, original: &ForgetPlan) -> Result<ForgetPlan> {
        let mut plan = json!(original);
        let targets: Value = val!(
            self,
            "SELECT targets-'refs'-'identifiers'-'editors'-'conversations'-'mirrors'-'episodes'
            FROM app.memory_erasure_progress WHERE rule_id=$1",
            key
        );
        for (k, v) in targets.as_object().ok_or(CoreError::Internal)? {
            plan[k] = v.clone();
        }
        serde_json::from_value(plan).map_err(|_| CoreError::Internal)
    }

    async fn finish_forget(
        &mut self,
        owner: &str,
        key: &str,
        plan: &ForgetPlan,
        hooks: &Erasers,
        p: &mut Progress,
    ) -> Result<bool> {
        // Upgrade the per-rule lock before the last sweep. Writers sharing
        // this barrier must finish before the following READ COMMITTED query.
        exec!(
            self,
            "SELECT id FROM app.memory_forget_rules WHERE id=$1 FOR UPDATE",
            key
        );
        let expanded=exec!(self,"UPDATE app.memory_erasure_progress p SET targets=s.targets
             FROM app.memory_erasure_scope s WHERE s.rule_id=$1 AND s.wid=p.wid AND p.rule_id=s.rule_id AND p.targets<>s.targets",key);
        if expanded > 0 {
            p.advance("stop");
            return Ok(false);
        }
        let missing:bool=val!(self,"SELECT EXISTS(SELECT FROM app.tasks t WHERE id=ANY($1)
             AND ((ended_at IS NULL AND status<>'cancelling') OR NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)))",&plan.tasks);
        if missing {
            p.advance("stop");
            return Ok(false);
        }
        if (!plan.tasks.is_empty() && val!(self, include_str!("receipts.sql"), &plan.tasks))
            || !hooks.verify_forget(self, key, plan).await?
        {
            // A receipt may land after the provider cursor. Give the provider
            // a fresh scan. Repeated empty scans with dirty receipts must
            // back off instead of indefinitely appearing to make progress.
            if exec!(
                self,
                "UPDATE app.memory_erasure_progress SET rescan_hooks=true WHERE rule_id=$1 AND NOT rescan_hooks",
                key
            ) == 0
            {
                return Err(CoreError::Conflict);
            }
            p.advance("routine");
            return Ok(false);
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
            p.advance("stewards");
            return Ok(false);
        }
        for step in STEPS {
            let sql = format!("SELECT {}", step.probe());
            if val!(self, &sql, key) {
                p.advance(step.name);
                return Ok(false);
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
