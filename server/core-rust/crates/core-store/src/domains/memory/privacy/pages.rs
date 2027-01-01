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
        self.check_manager(owner)?;
        let (raw,status):(Option<String>,String)=sqlx::query_as(
            "SELECT CASE WHEN f.status<>'cleaning' OR p.phase IN ('verify','chat') THEN f.plan_json END,f.status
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
            if page.phase != "chat" {
                self.notify_on_commit("memory.due");
            }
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
            SELECT wid,id,'conversations',$2 FROM app.memory_forget_rules
            WHERE wid=app.current_wid() AND id=$1 AND status<>'completed'
            ON CONFLICT DO NOTHING",
            key,
            now()
        );
        if created > 0 {
            // Imports may load the journal before tasks and note edits.
            // Bind their small projection keys before the first scrub,
            // not after the corresponding history has been destroyed.
            exec!(
                self,
                "INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
                SELECT s.wid,s.rule_id,s.kind,s.target_id FROM app.memory_erasure_scope s
                WHERE s.wid=app.current_wid() AND s.rule_id=$1 AND s.kind IS NOT NULL
                ON CONFLICT DO NOTHING",
                key
            );
            if val!(self,"SELECT NOT chat_bound OR EXISTS(SELECT FROM app.tasks t JOIN app.memory_pending_targets p
                ON p.wid=t.wid AND p.kind='tasks' AND p.target_id=t.id WHERE p.rule_id=$1 AND NOT EXISTS(
                 SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id))
                 FROM app.memory_forget_rules WHERE id=$1",key){
                self.bind_forget_chat(key,chat,Some(hooks)).await?;
            }
            // A concurrent finish can remove its progress row before our
            // INSERT sees the conflict. Never reopen a completed generation.
            if exec!(
                self,
                "UPDATE app.memory_forget_rules SET status='cleaning'
                 WHERE id=$1 AND status IN ('pending','cleaning')",
                key
            ) != 1
            {
                return Err(CoreError::Busy);
            }
        }
        let (phase, cursor, pages, rescans, reduction): (String, String, i64, i32, i32) =
            sqlx::query_as(
                "SELECT phase,cursor_key,pages,rescan_count,greatest(reduction,
             coalesce((SELECT attempts FROM app.memory_forget_retry WHERE rule_id=$1),0))
             FROM app.memory_erasure_progress WHERE rule_id=$1",
            )
            .bind(key)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Busy)?;
        let mut p = Progress {
            phase,
            cursor,
            pages,
            rows: 0,
            rescans,
        };
        if p.phase == "chat" && self.chat_outstanding(key).await? {
            return Ok(Some(p));
        }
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
                "stop" => p.advance(STEPS[0].name),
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
                    None => p.advance("task_recall"),
                },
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
                "verify" | "chat" => {
                    if moved {
                        break;
                    }
                    if self.chat_outstanding(key).await? {
                        p.advance("chat");
                        moved = true;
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
                            chat,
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
                    // A frozen page can still be the only record of a
                    // withdrawal affecting a different owner's user topic.
                    if name == "memory_deletion_reviews" {
                        let bots: Vec<String> = vals!(
                            self,
                            "SELECT target_id FROM app.memory_pending_targets
                             WHERE wid=app.current_wid() AND rule_id=$1 AND kind='bots'",
                            key
                        );
                        if !bots.is_empty() {
                            let count = self.route_reviews(owner, Some(&bots)).await?;
                            if count > 0 {
                                p.rows += count;
                                moved = true;
                                break;
                            }
                        }
                    }
                    let i = STEPS
                        .iter()
                        .position(|s| s.name == name)
                        .ok_or(CoreError::Internal)?;
                    let (count, after) = STEPS[i].run(self, key, &p.cursor, limit).await?;
                    p.rows += count;
                    if count < limit {
                        let next = STEPS.get(i + 1).map_or("stewards", |s| s.name);
                        p.advance(if next == "task_recall" {
                            "expand"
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
        let previous_pages = p.pages;
        p.pages += 1;
        let advanced = exec!(
            self,
            "UPDATE app.memory_erasure_progress SET phase=$2,cursor_key=$3,pages=$4,
            processed=processed+$5,updated_at=$6,rescan_count=$7,
            reduction=CASE WHEN successes>=3 AND reduction=$8 THEN greatest(0,$8-1) ELSE $8 END,
            successes=CASE WHEN reduction<>$8 OR successes>=3 THEN 0 ELSE successes+1 END WHERE rule_id=$1 AND pages=$9",
            key,
            &p.phase,
            &p.cursor,
            p.pages,
            p.rows,
            now(),p.rescans,reduction.min(6),previous_pages
        );
        if advanced != 1 {
            return Err(CoreError::Busy);
        }
        exec!(
            self,
            "DELETE FROM app.memory_forget_retry WHERE rule_id=$1",
            key
        );
        Ok(Some(p))
    }

    async fn expand_forget(&mut self, key: &str) -> Result<u64> {
        // Use set differences so a fresh, large erasure does not perform a
        // per-message scan against stale pending-target statistics.
        // D07 may already have replaced the body. The identifier remains
        // necessary for dependent receipts and the frozen hook scope.
        let messages = exec!(
            self,
            "INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
          SELECT m.wid,$1,'messages',m.id FROM app.message m JOIN app.memory_pending_targets p
          ON p.wid=m.wid AND p.kind='tasks' AND p.target_id=m.task_id AND p.rule_id=$1
          WHERE m.wid=app.current_wid()
          EXCEPT SELECT h.wid,h.rule_id,h.kind,h.target_id FROM app.memory_pending_targets h
            WHERE h.wid=app.current_wid() AND h.rule_id=$1 AND h.kind='messages'
          ON CONFLICT DO NOTHING",
            key
        );
        Ok(messages
            + exec!(
                self,
                "INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
          SELECT s.wid,s.rule_id,s.kind,s.target_id FROM app.memory_erasure_scope s
          WHERE s.wid=app.current_wid() AND s.rule_id=$1
          EXCEPT SELECT p.wid,p.rule_id,p.kind,p.target_id FROM app.memory_pending_targets p
            WHERE p.wid=app.current_wid() AND p.rule_id=$1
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
             FROM app.memory_pending_targets WHERE rule_id=$1 AND kind IN ('messages','tasks','bots','kbBooks','matchedKbBooks','documents','memories','workspaceMemories')
             GROUP BY kind").bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        for (kind, ids) in targets {
            let set = match kind.as_str() {
                "messages" => &mut plan.messages,
                "memories" => &mut plan.memories,
                "documents" => &mut plan.documents,
                "workspaceMemories" => &mut plan.workspace_memories,
                "bots" => &mut plan.bots,
                "tasks" => &mut plan.tasks,
                "kbBooks" => &mut plan.kb_books,
                "matchedKbBooks" => plan
                    .matched_kb_books
                    .get_or_insert_with(|| plan.kb_books.clone()),
                _ => return Err(CoreError::Internal),
            };
            set.extend(ids);
            set.sort_unstable();
            set.dedup();
        }
        Ok(plan)
    }

    async fn finish_forget(
        &mut self,
        owner: &str,
        key: &str,
        plan: &ForgetPlan,
        hooks: &Erasers,
        chat: Option<&Services>,
        p: &mut Progress,
    ) -> Result<bool> {
        // D07 owns both the fence and the bytes. Only rebind once every
        // prior receipt has settled. A late row cannot be covered by the
        // old immutable job, even if it sorts before the original cursor.
        let late=exec!(self,"INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
            SELECT m.wid,$1,'messages',m.id FROM app.message m WHERE m.wid=app.current_wid()
            AND m.task_id IN (SELECT target_id FROM app.memory_pending_targets WHERE kind='tasks' AND rule_id=$1)
            AND m.content IS DISTINCT FROM '[已遗忘]' AND m.deleted_ms IS NULL
            LIMIT 64 ON CONFLICT DO NOTHING",key);
        let missing:bool=val!(self,"SELECT EXISTS(SELECT FROM app.tasks t WHERE id=ANY($1)
             AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id))",&plan.tasks);
        if late > 0
            || missing
            || val!(
                self,
                "SELECT EXISTS(SELECT FROM app.message m WHERE m.id IN
            (SELECT target_id FROM app.memory_pending_targets WHERE rule_id=$1 AND kind='messages')
            AND m.deleted_ms IS NULL AND m.content IS DISTINCT FROM '[已遗忘]')",
                key
            )
        {
            self.bind_forget_chat(key, chat, Some(hooks)).await?;
            return p.rewind("expand");
        }
        if self.expand_forget(key).await? > 0 {
            return p.rewind("stop");
        }
        if (!plan.tasks.is_empty() && val!(self, include_str!("receipts.sql"), &plan.tasks))
            || !hooks.verify_forget(self, key, plan).await?
        {
            return p.rewind("routine");
        }
        // Mirror histories are sealed during all later phases. Every other
        // source must still satisfy its page predicate before the final CAS.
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
        // Finishing and advancing a page compete on the same token. A
        // losing transaction must roll back its changes and inspect anew.
        if exec!(
            self,
            "DELETE FROM app.memory_erasure_progress WHERE rule_id=$1 AND pages=$2",
            key,
            p.pages
        ) != 1
            || exec!(
                self,
                "UPDATE app.memory_forget_rules SET status='completed',completed_at=$2
             WHERE id=$1 AND status='cleaning'",
                key,
                now()
            ) != 1
        {
            return Err(CoreError::Busy);
        }
        Ok(true)
    }
}
