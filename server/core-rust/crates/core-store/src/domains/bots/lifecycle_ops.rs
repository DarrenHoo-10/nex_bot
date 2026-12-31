//! Cross-domain inspection, archive/retire coordination and resumable cleanup
//! pages for D06 bot lifecycle operations.
use super::*;
use core_domain::domains::bots::{Cleaner, Cleanup, CleanupOwner, Impact, Page, Pending};

const READ_ONLY_TOOLS: &[&str] = &[
    "tool.search",
    "skill.read",
    "skill.list",
    "memory.list",
    "memory.search",
    "memory.read",
    "kb.list",
    "kb.search",
    "kb.read",
    "group.get",
    "group.history",
    "group.file",
    "agent.directory",
    "device.inventory",
    "device.info",
    "device.list",
    "device.read",
    "image.models",
];

impl PgWrite {
    /// One snapshot for live blockers. Only sample the first open task, and
    /// leave unknown calls on closed tasks to the device review workflow.
    pub async fn inspect_bot(&mut self, bot: &str) -> Result<Impact> {
        let (status, objective, pending, unknown, attachments) =
            sqlx::query_as::<_, (Option<String>, Option<String>, bool, bool, bool)>(
                "SELECT work.status, work.objective,
                EXISTS (SELECT FROM app.agent_topic_inputs
                  WHERE wid=$1 AND bot_id=$2 AND status='pending'),
                EXISTS (SELECT FROM app.tool_calls tc
                  JOIN app.tasks t ON (t.wid,t.id)=(tc.wid,tc.task_id)
                  WHERE tc.wid=$1 AND tc.bot_id=$2 AND tc.status='unknown' AND t.ended_at IS NULL
                    AND NOT EXISTS(SELECT FROM app.call_reconciliations r
                      WHERE r.wid=tc.wid AND r.tool_call_id=tc.id)),
                EXISTS (SELECT FROM app.archive_upload
                  WHERE wid=$1 AND bot_id=$2 AND NOT complete)
                OR EXISTS (SELECT FROM app.pending_attachment_uploads p
                    JOIN app.chat_attachments c ON (c.wid,c.id)=(p.wid,p.attachment_id)
                    WHERE p.wid=$1 AND c.bot_id=$2)
             FROM (VALUES (1)) anchor(n)
             LEFT JOIN (SELECT status, objective FROM app.tasks
                        WHERE wid=$1 AND bot_id=$2 AND ended_at IS NULL
                        ORDER BY created_at,id LIMIT 1) work ON true",
            )
            .bind(self.context().wid())
            .bind(bot)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        Ok(Impact {
            open: status.map(|s| (s, objective.unwrap_or_default())),
            pending,
            unknown,
            attachments,
        })
    }
}

impl<M: Send> PgTx<M> {
    /// Check whether an attachment must be retained during D14 sweep or D06 cleanup.
    ///
    /// - Surviving owner-level references (live todos, live non-revoked D27
    ///   memory references that survive any retired bot) and live non-deleted
    ///   bot references (messages, transcripts, jobs/reports, live groups, CLI
    ///   dispatches) always retain.
    /// - For a live (non-deleted) bot, unexpired chat draft uploads (excluding
    ///   `memory:` rows, which require live memory reference evidence) and
    ///   bound visible messages retain; expired drafts without references are
    ///   released. Shared `cli_agent_images` objects are protected by `cli_object`
    ///   rather than retaining the whole `chat_attachments` row.
    /// - For a deleted bot (D06 cleanup), its own messages, transcripts, jobs,
    ///   bot-private memories, and recent drafts do not retain so private
    ///   attachments can be removed.
    pub async fn attachment_retained(
        &mut self,
        record: &core_domain::domains::attachments::Record,
    ) -> Result<bool> {
        let wid = self.context().wid();
        let id = record.file.id.as_str();
        let todo_retained: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.todo_attachments ta
                JOIN app.todos td ON (td.wid,td.id)=(ta.wid,ta.todo_id)
                WHERE ta.wid=$1 AND ta.attachment_id=$2
                  AND td.workspace_id='personal' AND td.owner_user_id='local-owner'
                  AND td.deleted_at IS NULL
            )",
        )
        .bind(wid)
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if todo_retained {
            return Ok(true);
        }

        if self.memory_attachment_retained(record).await? {
            return Ok(true);
        }

        let live_bot = self.attachment_bot(&record.file.bot_id, false).await?;
        if live_bot {
            if let Some(msg) = &record.message {
                let bound: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT FROM app.chat_visible m
                        WHERE m.id=$1 AND m.bot_id=$2
                          AND m.content NOT IN ('[已遗忘]','[已替换]')
                    )",
                )
                .bind(msg)
                .bind(&record.file.bot_id)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                if bound {
                    return Ok(true);
                }
            } else if !record.session.starts_with("memory:")
                && !self.attachment_expired(id, now()).await?
            {
                return Ok(true);
            }
        }

        let needle = format!("/api/attachments/{id}");
        sqlx::query_scalar(
            "SELECT
                EXISTS(
                    SELECT FROM app.chat_visible m
                    JOIN app.bots b ON (b.wid,b.id)=($1,m.bot_id)
                    WHERE b.status<>'deleted'
                      AND m.content NOT IN ('[已遗忘]','[已替换]')
                      AND strpos(m.content,$2)>0
                )
                OR EXISTS(
                    SELECT FROM app.chat_visible_transcript t
                    JOIN app.conversations c ON (c.wid,c.id)=(t.wid,t.conversation_id)
                    JOIN app.bots b ON (b.wid,b.id)=(c.wid,c.bot_id)
                    WHERE b.status<>'deleted'
                      AND (t.source_key LIKE 'image:%' OR t.source_key LIKE 'attachment:%' OR t.source_key LIKE 'visual:%')
                      AND strpos(t.content,$2)>0
                )
                OR EXISTS(
                    SELECT FROM app.agent_jobs j
                    JOIN app.bots b ON (b.wid,b.id)=(j.wid,j.bot_id)
                    WHERE j.wid=$1 AND b.status<>'deleted'
                      AND (
                        strpos(j.brief_json,$2)>0
                        OR strpos(coalesce(j.progress,''),$2)>0
                        OR EXISTS(
                            SELECT FROM app.agent_job_reports r
                            WHERE r.wid=j.wid AND r.job_id=j.id
                              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=r.wid AND f.task_id=r.task_id)
                              AND (
                                strpos(r.summary,$2)>0
                                OR strpos(coalesce(r.question,''),$2)>0
                                OR strpos(coalesce(r.detail,''),$2)>0
                              )
                        )
                      )
                )
                OR EXISTS(
                    SELECT FROM app.group_messages gm
                    JOIN app.native_groups g ON (g.wid,g.id)=(gm.wid,gm.group_id)
                    WHERE gm.wid=$1 AND gm.deleted_at IS NULL AND g.archived=0
                      AND strpos(gm.content,$2)>0
                )
                OR EXISTS(
                    SELECT FROM app.bot_cli_dispatches d
                    JOIN app.bots b ON (b.wid,b.id)=(d.wid,d.bot_id)
                    WHERE d.wid=$1 AND b.status<>'deleted'
                      AND (strpos(coalesce(d.result_text,''),$2)>0 OR strpos(coalesce(d.question,''),$2)>0)
                )",
        )
        .bind(wid)
        .bind(&needle)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
    /// Stop all open tasks, queued inputs, leases, approvals, jobs, routines and
    /// group lead responsibilities for `bot` before archiving or retiring it.
    /// Respects lock order: bots (already held) -> inbox.
    async fn stop_bot_work(&mut self, bot: &str, reason: &str, at: i64) -> Result<()> {
        self.lock_inbox(bot).await?;
        let wid = self.context().wid();

        self.invalidate_runtime();
        // 1. Cancel pending topic inputs and open tasks (including delegated children).
        sqlx::query(
            "UPDATE app.agent_topic_inputs SET status='cancelled'
             WHERE wid=$1 AND bot_id=$2 AND status='pending'",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        let tasks: Vec<String> = sqlx::query_scalar(
            "WITH RECURSIVE tree(id) AS (
                SELECT id FROM app.tasks WHERE wid=$1 AND bot_id=$2 AND ended_at IS NULL
                UNION
                SELECT a.child_task_id FROM app.a2a_messages a
                JOIN tree ON a.parent_task_id=tree.id
                WHERE a.wid=$1
            )
            UPDATE app.tasks SET status='cancelled', ended_at=$3, result_summary=$4,
                run_generation=run_generation+1, version=version+1
            WHERE wid=$1 AND id IN (SELECT id FROM tree) AND ended_at IS NULL
            RETURNING id",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .bind(reason)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;

        if !tasks.is_empty() {
            sqlx::query(
                "UPDATE app.tool_calls
                 SET status=CASE WHEN status='executing' AND NOT tool_name=ANY($3) THEN 'unknown' ELSE 'cancelled' END,
                     version=version+1
                 WHERE wid=$1 AND task_id=ANY($2) AND status IN ('ready','proposed','awaiting_approval','executing')",
            )
            .bind(wid)
            .bind(&tasks)
            .bind(READ_ONLY_TOOLS)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            sqlx::query(
                "UPDATE app.approvals SET status='cancelled', version=version+1
                 WHERE wid=$1 AND status IN ('pending','approved')
                   AND tool_call_id IN (SELECT id FROM app.tool_calls WHERE wid=$1 AND task_id=ANY($2))",
            )
            .bind(wid)
            .bind(&tasks)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            sqlx::query(
                "UPDATE app.runtime_input_deliveries SET status='discarded'
                 WHERE wid=$1 AND status IN ('pending','applied')
                   AND input_id IN (SELECT id FROM app.conversation_inputs WHERE wid=$1 AND task_id=ANY($2))",
            )
            .bind(wid)
            .bind(&tasks)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            sqlx::query(
                "UPDATE app.task_runs SET status='interrupted', ended_at=$3
                 WHERE wid=$1 AND task_id=ANY($2) AND ended_at IS NULL",
            )
            .bind(wid)
            .bind(&tasks)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            sqlx::query(
                "UPDATE app.model_invocations SET status='cancelled', finished_at=$3
                 WHERE wid=$1 AND status='in_flight'
                   AND run_id IN (SELECT id FROM app.task_runs WHERE wid=$1 AND task_id=ANY($2))",
            )
            .bind(wid)
            .bind(&tasks)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            sqlx::query(
                "UPDATE app.a2a_messages SET status='cancelled', finished_at=$3
                 WHERE wid=$1 AND parent_task_id=ANY($2) AND status IN ('queued','running')",
            )
            .bind(wid)
            .bind(&tasks)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            sqlx::query("DELETE FROM app.run_lease WHERE wid=$1 AND task_id=ANY($2)")
                .bind(wid)
                .bind(&tasks)
                .execute(self.connection())
                .await
                .map_err(db_error)?;

            sqlx::query(
                "DELETE FROM app.device_resource_leases l
                 WHERE l.wid=$1 AND l.task_id=ANY($2)
                   AND NOT EXISTS(
                       SELECT FROM app.device_calls c
                       LEFT JOIN app.device_dispatch p ON (p.wid,p.id)=(c.wid,c.id)
                       LEFT JOIN app.tool_calls tc ON (tc.wid,tc.id)=(c.wid,c.id)
                       WHERE c.wid=l.wid AND c.device_id=l.device_id
                         AND c.status IN ('delivered','running','unknown')
                         AND (
                             p.task_id=l.task_id
                             OR tc.task_id=l.task_id
                             OR (p.id IS NULL AND tc.id IS NULL
                                 AND c.bot_id=(SELECT t.bot_id FROM app.tasks t WHERE t.wid=l.wid AND t.id=l.task_id))
                         )
                   )",
            )
            .bind(wid)
            .bind(&tasks)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            sqlx::query(
                "UPDATE app.chat_dispatch SET stream_text='', due_ms=$3 WHERE wid=$1 AND task_id=ANY($2)",
            )
            .bind(wid)
            .bind(&tasks)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }

        // Clear any maintenance lease, pending auto-event batches, or active inbox pointer for this bot.
        sqlx::query(
            "UPDATE app.maintenance_runs SET status='interrupted', outcome='interrupted', ended_at=$3
             WHERE wid=$1 AND bot_id=$2 AND status='active'",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        sqlx::query(
            "UPDATE app.auto_event_batches SET status='cancelled', updated_at=$3, version=version+1
             WHERE wid=$1 AND bot_id=$2 AND status='pending'",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        sqlx::query(
            "DELETE FROM app.run_lease WHERE wid=$1
             AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        sqlx::query("UPDATE app.inbox SET active_task_id=NULL WHERE wid=$1 AND bot_id=$2")
            .bind(wid)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

        // 2. Stop open jobs and disable routines / pending occurrences.
        sqlx::query(
            "UPDATE app.agent_jobs SET stopped_at=$3
             WHERE wid=$1 AND bot_id=$2 AND stopped_at IS NULL",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        sqlx::query(
            "UPDATE app.agent_routines SET enabled=0, version=version+1
             WHERE wid=$1 AND bot_id=$2 AND deleted_at IS NULL AND enabled=1",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        sqlx::query(
            "UPDATE app.routine_occurrences
             SET status='cancelled', reason=$3, retry_at=NULL, finished_at=$4
             WHERE wid=$1 AND status IN ('pending','retrying')
               AND routine_id IN (SELECT id FROM app.agent_routines WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .bind(reason)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        // 3. Transfer pending group summaries before group_bot_inactive stops deliveries,
        // and clear open group dispatch waits and deliveries for this bot.
        self.retire_bot_groups(bot).await?;
        Ok(())
    }

    async fn retire_bot_groups(&mut self, bot: &str) -> Result<()> {
        let wid = self.context().wid();
        let groups: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM app.native_groups WHERE wid=$1 AND lead_bot_id=$2 ORDER BY id FOR UPDATE",
        )
        .bind(wid)
        .bind(bot)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut changed = false;
        for group in &groups {
            let next_lead: Option<String> = sqlx::query_scalar(
                "SELECT m.bot_id FROM app.group_members m
                 JOIN app.bots b ON (b.wid,b.id)=(m.wid,m.bot_id)
                 LEFT JOIN app.external_bots e ON (e.wid,e.bot_id)=(m.wid,m.bot_id)
                 WHERE m.wid=$1 AND m.group_id=$2 AND m.bot_id<>$3 AND b.status='active'
                 ORDER BY (e.bot_id IS NOT NULL OR m.external_join>=0), m.position, m.bot_id
                 LIMIT 1",
            )
            .bind(wid)
            .bind(group)
            .bind(bot)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            if let Some(lead) = &next_lead {
                sqlx::query(
                    "UPDATE app.group_deliveries d SET bot_id=$4
                     WHERE d.wid=$1 AND d.group_id=$2 AND d.bot_id=$3
                       AND d.stage='summary' AND d.status IN ('waiting','queued')
                       AND NOT EXISTS(
                         SELECT FROM app.group_deliveries x
                         WHERE x.wid=d.wid AND x.message_id=d.message_id AND x.stage=d.stage AND x.bot_id=$4
                       )",
                )
                .bind(wid)
                .bind(group)
                .bind(bot)
                .bind(lead)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            sqlx::query(
                "UPDATE app.native_groups SET lead_bot_id=$3, version=version+1
                 WHERE wid=$1 AND id=$2 AND lead_bot_id=$4",
            )
            .bind(wid)
            .bind(group)
            .bind(next_lead)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            changed = true;
        }
        let stopped = sqlx::query(
            "UPDATE app.group_deliveries SET status='stopped'
             WHERE wid=$1 AND bot_id=$2 AND status IN ('waiting','queued','running')",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        let waits = sqlx::query("DELETE FROM app.group_dispatch_waits WHERE wid=$1 AND bot_id=$2")
            .bind(wid)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if changed || stopped > 0 || waits > 0 {
            self.notify_on_commit(core_domain::domains::groups::DRAIN);
        }
        Ok(())
    }

    async fn pause_bot_wecom(&mut self, bot: &str) -> Result<()> {
        let wid = self.context().wid();
        let paused = sqlx::query(
            "UPDATE app.personal_connectors c SET enabled=0, version=c.version+1
             FROM app.personal_wecom_apps a
             WHERE c.wid=$1 AND a.wid=c.wid AND a.connector_id=c.id
               AND a.bot_id=$2 AND c.kind='wecom' AND c.enabled=1",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if paused > 0 {
            self.notify_on_commit("wecom.manage");
        }
        Ok(())
    }

    /// D06 `Update::Retire`: stop active work, revoke external credentials,
    /// transfer settings on `reset_memory` (or unbind todos / pause channels on `delete`),
    /// and expire pending vault requests/wakeups before `bots.status` becomes `deleted`.
    pub async fn retire_bot_links(
        &mut self,
        bot: &str,
        _operation: &str,
        replacement: Option<&str>,
    ) -> Result<()> {
        let at = now();
        let wid = self.context().wid();
        if let Some(fresh) = replacement {
            // Preserve enabled routines & pending unstarted occurrences before `stop_bot_work`
            // disables the retiring bot's routines and cancels its remaining occurrences.
            let old_routines: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM app.agent_routines WHERE wid=$1 AND bot_id=$2 AND deleted_at IS NULL",
            )
            .bind(wid)
            .bind(bot)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for old_id in old_routines {
                let new_id = Uuid::new_v4().to_string();
                sqlx::query(
                    "INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,local_time,time_zone,enabled,next_due_at,version,created_at,task_kind,run_at,deleted_at)
                     SELECT wid,$3,$4,name,prompt,schedule_kind,interval_ms,local_time,time_zone,enabled,next_due_at,1,created_at,task_kind,run_at,NULL
                     FROM app.agent_routines WHERE wid=$1 AND id=$2",
                )
                .bind(wid)
                .bind(&old_id)
                .bind(&new_id)
                .bind(fresh)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                sqlx::query(
                    "UPDATE app.routine_occurrences SET routine_id=$3
                     WHERE wid=$1 AND routine_id=$2 AND status='pending' AND task_id IS NULL",
                )
                .bind(wid)
                .bind(&old_id)
                .bind(&new_id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }

            // Preserve group memberships, lead role, and pending summary deliveries on
            // replacement before `stop_bot_work` retires the old bot's remaining work.
            let members_moved =
                sqlx::query("UPDATE app.group_members SET bot_id=$3 WHERE wid=$1 AND bot_id=$2")
                    .bind(wid)
                    .bind(bot)
                    .bind(fresh)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?
                    .rows_affected();
            let summaries_moved = sqlx::query(
                "UPDATE app.group_deliveries d SET bot_id=$3
                 WHERE d.wid=$1 AND d.bot_id=$2
                   AND d.stage='summary' AND d.status IN ('waiting','queued')
                   AND d.group_id IN (SELECT id FROM app.native_groups WHERE wid=$1 AND lead_bot_id=$2)
                   AND NOT EXISTS(
                     SELECT FROM app.group_deliveries x
                     WHERE x.wid=d.wid AND x.message_id=d.message_id AND x.stage=d.stage AND x.bot_id=$3
                   )",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            let leads_moved = sqlx::query(
                "UPDATE app.native_groups SET lead_bot_id=$3, version=version+1
                 WHERE wid=$1 AND lead_bot_id=$2",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if members_moved > 0 || summaries_moved > 0 || leads_moved > 0 {
                self.notify_on_commit(core_domain::domains::groups::DRAIN);
            }
        }
        self.stop_bot_work(bot, "助手已删除", at).await?;

        // Immediate external bot credential & delegation teardown (no credentials survive retirement).
        let is_external: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.external_bots WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if is_external {
            sqlx::query(
                "DELETE FROM app.external_bot_pairing_codes
                 WHERE wid=$1 AND (paired_bot_id=$2 OR rebind_bot_id=$2)",
            )
            .bind(wid)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query("DELETE FROM app.external_bots WHERE wid=$1 AND bot_id=$2")
                .bind(wid)
                .bind(bot)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            sqlx::query(
                "UPDATE app.external_bot_delegations SET closed_at=$3
                 WHERE wid=$1 AND bot_id=$2 AND closed_at IS NULL",
            )
            .bind(wid)
            .bind(bot)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            self.close_bot_organizer(bot).await?;
        }

        if let Some(fresh) = replacement {
            // Transfer peer-domain settings to the replacement bot (`reset_memory`).
            for table in ["agent_approval_settings", "agent_approval_rules"] {
                sqlx::query(&format!(
                    "DELETE FROM app.{table} WHERE wid=$1 AND bot_id=$2"
                ))
                .bind(wid)
                .bind(fresh)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                sqlx::query(&format!(
                    "UPDATE app.{table} SET bot_id=$3 WHERE wid=$1 AND bot_id=$2"
                ))
                .bind(wid)
                .bind(bot)
                .bind(fresh)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            sqlx::query(
                "UPDATE app.agent_approval_rules SET target_id=$3
                 WHERE wid=$1 AND bot_id=$3 AND action='agent.update' AND target_id=$2",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            let feishu_moved = sqlx::query(
                "UPDATE app.personal_feishu_apps SET bot_id=$3 WHERE wid=$1 AND bot_id=$2",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected()
                + sqlx::query(
                    "UPDATE app.feishu_shared_apps SET bot_id=$3 WHERE wid=$1 AND bot_id=$2",
                )
                .bind(wid)
                .bind(bot)
                .bind(fresh)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected();
            if feishu_moved > 0 {
                self.notify_on_commit("feishu.private");
            }
            let wecom_moved = sqlx::query(
                "UPDATE app.personal_wecom_apps SET bot_id=$3 WHERE wid=$1 AND bot_id=$2",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if wecom_moved > 0 {
                self.notify_on_commit("wecom.manage");
            }

            // Copy active non-expired device grants to replacement, then revoke old grants.
            sqlx::query(
                "INSERT INTO app.device_grants(wid,id,workspace_id,owner_user_id,bot_id,device_id,local_grant_id,local_policy_version,scope_json,status,created_at,expires_at,version)
                 SELECT wid,gen_random_uuid()::text,workspace_id,owner_user_id,$3,device_id,local_grant_id,local_policy_version,scope_json,'active',created_at,expires_at,1
                 FROM app.device_grants
                 WHERE wid=$1 AND bot_id=$2 AND status='active' AND expires_at>$4",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query(
                "UPDATE app.device_grants SET status='revoked', version=version+1
                 WHERE wid=$1 AND bot_id=$2 AND status='active'",
            )
            .bind(wid)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            // Unfinished dispatches stay with the replacement; waiting results are re-delivered.
            sqlx::query(
                "UPDATE app.bot_cli_dispatches
                 SET bot_id=$3, conversation_id=NULL, session_id=NULL, delivered_at=NULL, updated_at=$4
                 WHERE wid=$1 AND bot_id=$2 AND status IN ('running','reviewing','needs_user')",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query(
                "UPDATE app.todos SET bot_id=$3, task_id=NULL, version=version+1
                 WHERE wid=$1 AND bot_id=$2",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

            // Preserve D27 memory settings (with reset cursors), topic access grants,
            // and user-owned topic stewardship/attribution on the replacement bot.
            sqlx::query("DELETE FROM app.assistant_memory_settings WHERE wid=$1 AND bot_id=$2")
                .bind(wid)
                .bind(fresh)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            sqlx::query(
                "INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,model,daily_budget,updated_at)
                 SELECT wid,$3,enabled,model,daily_budget,$4
                 FROM app.assistant_memory_settings
                 WHERE wid=$1 AND bot_id=$2",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query(
                "DELETE FROM app.user_topic_access
                 WHERE wid=$1 AND principal=$3
                   AND topic_id IN (SELECT topic_id FROM app.user_topic_access WHERE wid=$1 AND principal=$2)",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query(
                "UPDATE app.user_topic_access SET principal=$3
                 WHERE wid=$1 AND principal=$2",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query(
                "UPDATE app.assistant_topics SET maintainer=$3
                 WHERE wid=$1 AND owner='user' AND maintainer=$2",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query(
                "UPDATE app.assistant_memories SET bot_id=$3
                 WHERE wid=$1 AND bot_id=$2
                   AND id IN (SELECT topic_id FROM app.assistant_topics WHERE wid=$1 AND owner='user')",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query(
                "UPDATE app.assistant_topics SET bot_id=$3
                 WHERE wid=$1 AND bot_id=$2 AND owner='user'",
            )
            .bind(wid)
            .bind(bot)
            .bind(fresh)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        } else {
            // Preserve user todos by unbinding the deleted bot.
            sqlx::query(
                "UPDATE app.todos SET bot_id=NULL, task_id=NULL, version=version+1
                 WHERE wid=$1 AND bot_id=$2",
            )
            .bind(wid)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            self.pause_bot_wecom(bot).await?;
        }

        // Immediately stop D27 background memory work and disable old bot scheduling
        // so no in-flight memory or library worker can rebuild data after retirement.
        sqlx::query(
            "UPDATE app.assistant_memory_settings SET enabled=0, version=version+1, updated_at=$3
             WHERE wid=$1 AND bot_id=$2 AND enabled=1",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query("DELETE FROM app.memory_work WHERE wid=$1 AND (bot_id=$2 OR organizer=$2)")
            .bind(wid)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.memory_model_results SET status='dropped', reply=NULL
             WHERE wid=$1 AND author=$2 AND status IN ('queued','sending')",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "DELETE FROM app.memory_episode_requests
             WHERE wid=$1 AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.workspace_memory_settings SET organizer_bot_id=NULL, version=version+1
             WHERE wid=$1 AND organizer_bot_id=$2",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        // Remove old bot's finished/remaining dispatches and transfer live CLI approvals to user.
        sqlx::query(
            "UPDATE app.bot_cli_approvals SET state='visible', updated_at=$3
             WHERE wid=$1 AND bot_id=$2 AND state IN ('held','deciding')",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query("DELETE FROM app.bot_cli_dispatches WHERE wid=$1 AND bot_id=$2")
            .bind(wid)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;

        // Soft-delete finance history aliases and expire pending vault requests/wakeups.
        sqlx::query(
            "UPDATE app.stock_history_aliases SET deleted_at=coalesce(deleted_at,$3)
             WHERE wid=$1 AND bot_id=$2",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.expire_bot_vault(bot, at).await
    }

    async fn expire_bot_vault(&mut self, bot: &str, at: i64) -> Result<()> {
        let wid = self.context().wid();
        sqlx::query(
            "UPDATE app.vault_requests
             SET status=CASE WHEN status='pending' THEN 'expired' ELSE status END,
                 decided_at=CASE WHEN status='pending' THEN coalesce(decided_at,$3) ELSE decided_at END,
                 message_id=CASE WHEN message_id IN (SELECT id FROM app.message WHERE wid=$1 AND bot_id=$2) THEN NULL ELSE message_id END
             WHERE wid=$1 AND (
                 (status='pending' AND (requester=$4
                   OR conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)))
                 OR message_id IN (SELECT id FROM app.message WHERE wid=$1 AND bot_id=$2)
             )",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .bind(format!("bot:{bot}"))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.vault_wakeups SET status='dead'
             WHERE wid=$1 AND status='pending' AND target_kind='bot' AND target_id=$2",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn close_bot_organizer(&mut self, bot: &str) -> Result<()> {
        let wid = self.context().wid();
        sqlx::query(
            "UPDATE app.organizer_requests SET status='failed'
             WHERE wid=$1 AND bot_id=$2 AND status IN ('waiting','open')",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.organizer_tasks
             SET outcome='dropped', report=jsonb_build_object('outcome','dropped')
             WHERE wid=$1 AND bot_id=$2 AND outcome IS NULL",
        )
        .bind(wid)
        .bind(bot)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
}

/// Paginated, idempotent domain cleaner used by `compose/bot_lifecycle.rs` for
/// every `CleanupOwner` outside D14 (`AttachmentLifecycle`) and D19 (`FeishuCleanup`).
pub struct DomainCleaner(pub CleanupOwner);

impl Cleaner<PgWrite> for DomainCleaner {
    fn clean<'a>(&'a self, tx: &'a mut PgWrite, page: Cleanup<'a>) -> Pending<'a, Page> {
        Box::pin(async move {
            let wid = tx.context().wid();
            let bot = page.bot;
            let at = now();
            let next = match self.0 {
                CleanupOwner::D03 => None,
                CleanupOwner::D04 => {
                    sqlx::query(
                        "UPDATE app.device_grants SET status='revoked', version=version+1
                         WHERE wid=$1 AND bot_id=$2 AND status='active'",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query(
                        "DELETE FROM app.device_resource_leases l
                         WHERE l.wid=$1
                           AND l.task_id IN (SELECT id FROM app.tasks WHERE wid=$1 AND bot_id=$2)
                           AND NOT EXISTS(
                               SELECT FROM app.device_calls c
                               LEFT JOIN app.device_dispatch p ON (p.wid,p.id)=(c.wid,c.id)
                               LEFT JOIN app.tool_calls tc ON (tc.wid,tc.id)=(c.wid,c.id)
                               WHERE c.wid=l.wid AND c.device_id=l.device_id
                                 AND c.status IN ('delivered','running','unknown')
                                 AND (
                                     p.task_id=l.task_id
                                     OR tc.task_id=l.task_id
                                     OR (p.id IS NULL AND tc.id IS NULL AND c.bot_id=$2)
                                 )
                           )",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    None
                }
                CleanupOwner::D07 => clean_d07_page(tx, wid, bot, page.cursor, at).await?,
                CleanupOwner::D08 => clean_d08_page(tx, wid, bot, page.cursor, at).await?,
                CleanupOwner::D09 => {
                    sqlx::query(
                        "UPDATE app.approvals SET status='cancelled', version=version+1
                         WHERE wid=$1 AND status IN ('pending','approved')
                           AND tool_call_id IN (SELECT id FROM app.tool_calls WHERE wid=$1 AND bot_id=$2)",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query("DELETE FROM app.agent_approval_rules WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    sqlx::query(
                        "DELETE FROM app.agent_approval_settings WHERE wid=$1 AND bot_id=$2",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    None
                }
                CleanupOwner::D10 => {
                    sqlx::query(
                        "UPDATE app.todos SET bot_id=NULL, task_id=NULL, version=version+1
                         WHERE wid=$1 AND bot_id=$2",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    None
                }
                CleanupOwner::D11 => {
                    sqlx::query(
                        "UPDATE app.routine_occurrences
                         SET status='cancelled', reason='助手已删除', retry_at=NULL, finished_at=coalesce(finished_at,$3)
                         WHERE wid=$1 AND status IN ('pending','retrying','running')
                           AND routine_id IN (SELECT id FROM app.agent_routines WHERE wid=$1 AND bot_id=$2)",
                    )
                    .bind(wid)
                    .bind(bot)
                    .bind(at)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query(
                        "UPDATE app.agent_routines
                         SET enabled=0, deleted_at=coalesce(deleted_at,$3), name='[已遗忘]', prompt='[已遗忘]'
                         WHERE wid=$1 AND bot_id=$2 AND (enabled=1 OR deleted_at IS NULL OR name<>'[已遗忘]' OR prompt<>'[已遗忘]')",
                    )
                    .bind(wid)
                    .bind(bot)
                    .bind(at)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    None
                }
                CleanupOwner::D12 => {
                    sqlx::query(
                        "DELETE FROM app.agent_job_reports
                         WHERE wid=$1 AND job_id IN (SELECT id FROM app.agent_jobs WHERE wid=$1 AND bot_id=$2)",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query(
                        "UPDATE app.agent_jobs SET kept_bot_id=NULL
                         WHERE wid=$1 AND kept_bot_id=$2",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query("DELETE FROM app.agent_jobs WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    sqlx::query("DELETE FROM app.job_splits WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    sqlx::query("DELETE FROM app.job_archive_batches WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    None
                }
                CleanupOwner::D13 => {
                    tx.retire_bot_groups(bot).await?;
                    sqlx::query("DELETE FROM app.group_conversations WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    sqlx::query("DELETE FROM app.group_members WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    None
                }
                CleanupOwner::D16 => {
                    tx.expire_bot_vault(bot, at).await?;
                    None
                }
                CleanupOwner::D17 => {
                    sqlx::query(
                        "DELETE FROM app.auto_event_batches WHERE wid=$1 AND bot_id=$2",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query(
                        "DELETE FROM app.personal_connector_monitors WHERE wid=$1 AND bot_id=$2",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    None
                }
                CleanupOwner::D20 => {
                    let removed: Vec<String> = sqlx::query_scalar(
                        "DELETE FROM app.personal_wecom_apps
                         WHERE wid=$1 AND bot_id=$2 RETURNING connector_id",
                    )
                    .bind(wid)
                    .bind(bot)
                    .fetch_all(tx.connection())
                    .await
                    .map_err(db_error)?;
                    if !removed.is_empty() {
                        sqlx::query(
                            "DELETE FROM app.personal_connectors
                             WHERE wid=$1 AND kind='wecom' AND id=ANY($2)",
                        )
                        .bind(wid)
                        .bind(&removed)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                        tx.notify_on_commit("wecom.manage");
                    }
                    // Wipe reply destination even if the connector was already detached or reassigned;
                    // trigger `wecom_forget_destination` keeps the immutable origin row intact.
                    sqlx::query(
                        "UPDATE app.personal_wecom_task_origins
                         SET connector_id=NULL, chat_id=NULL, chat_type=NULL, sender_userid=NULL
                         WHERE wid=$1 AND bot_id=$2
                           AND (connector_id IS NOT NULL OR chat_id IS NOT NULL OR chat_type IS NOT NULL OR sender_userid IS NOT NULL)",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    None
                }
                CleanupOwner::D21 => {
                    sqlx::query(
                        "UPDATE app.stock_history_aliases SET deleted_at=coalesce(deleted_at,$3)
                         WHERE wid=$1 AND bot_id=$2 AND deleted_at IS NULL",
                    )
                    .bind(wid)
                    .bind(bot)
                    .bind(at)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query(
                        "UPDATE app.stock_history_messages
                         SET message_id=NULL, deleted_at=coalesce(deleted_at,$3)
                         WHERE wid=$1 AND message_id IN (SELECT id FROM app.message WHERE wid=$1 AND bot_id=$2)",
                    )
                    .bind(wid)
                    .bind(bot)
                    .bind(at)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query(
                        "DELETE FROM app.stock_history_compactions
                         WHERE wid=$1 AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    None
                }
                CleanupOwner::D22 => {
                    sqlx::query(
                        "DELETE FROM app.external_bot_pairing_codes
                         WHERE wid=$1 AND (paired_bot_id=$2 OR rebind_bot_id=$2)",
                    )
                    .bind(wid)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    sqlx::query("DELETE FROM app.external_bots WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    sqlx::query(
                        "UPDATE app.external_bot_delegations SET closed_at=$3
                         WHERE wid=$1 AND bot_id=$2 AND closed_at IS NULL",
                    )
                    .bind(wid)
                    .bind(bot)
                    .bind(at)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                    tx.close_bot_organizer(bot).await?;
                    None
                }
                CleanupOwner::D23 => {
                    sqlx::query("DELETE FROM app.bot_cli_tool_records WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    sqlx::query("DELETE FROM app.bot_cli_approvals WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    sqlx::query("DELETE FROM app.bot_cli_dispatches WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    None
                }
                CleanupOwner::D24 => None,
                CleanupOwner::D25 => {
                    sqlx::query("DELETE FROM app.bot_cli_sessions WHERE wid=$1 AND bot_id=$2")
                        .bind(wid)
                        .bind(bot)
                        .execute(tx.connection())
                        .await
                        .map_err(db_error)?;
                    None
                }
                CleanupOwner::D14 | CleanupOwner::D19 | CleanupOwner::D26 | CleanupOwner::D27 => {
                    return Err(CoreError::Invalid);
                }
            };
            Ok(Page { next })
        })
    }

    fn verify<'a>(&'a self, tx: &'a mut PgWrite, _: &'a str, bot: &'a str) -> Pending<'a, bool> {
        Box::pin(async move {
            let wid = tx.context().wid();
            let ok = match self.0 {
                CleanupOwner::D03 | CleanupOwner::D24 => true,
                CleanupOwner::D04 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.device_grants WHERE wid=$1 AND bot_id=$2 AND status='active')
                        AND NOT EXISTS(
                            SELECT FROM app.device_resource_leases l
                            WHERE l.wid=$1
                              AND l.task_id IN (SELECT id FROM app.tasks WHERE wid=$1 AND bot_id=$2)
                              AND NOT EXISTS(
                                  SELECT FROM app.device_calls c
                                  LEFT JOIN app.device_dispatch p ON (p.wid,p.id)=(c.wid,c.id)
                                  LEFT JOIN app.tool_calls tc ON (tc.wid,tc.id)=(c.wid,c.id)
                                  WHERE c.wid=l.wid AND c.device_id=l.device_id
                                    AND c.status IN ('delivered','running','unknown')
                                    AND (
                                        p.task_id=l.task_id
                                        OR tc.task_id=l.task_id
                                        OR (p.id IS NULL AND tc.id IS NULL AND c.bot_id=$2)
                                    )
                              )
                        )",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D07 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.message WHERE wid=$1 AND bot_id=$2 AND (deleted_ms IS NULL OR content<>'[已遗忘]'))
                        AND NOT EXISTS(SELECT FROM app.conversation_inputs WHERE wid=$1 AND bot_id=$2 AND (status<>'discarded' OR content_json<>'{}'))
                        AND NOT EXISTS(SELECT FROM app.conversations WHERE wid=$1 AND bot_id=$2 AND (status<>'deleted' OR title NOT IN ('','[已遗忘]')))
                        AND NOT EXISTS(SELECT FROM app.session_event e JOIN app.conversations c ON (c.wid,c.id)=(e.wid,e.conversation_id)
                            WHERE c.wid=$1 AND c.bot_id=$2 AND e.kind NOT IN ('session_start','branch','redaction'))
                        AND NOT EXISTS(SELECT FROM app.transcript r JOIN app.conversations c ON (c.wid,c.id)=(r.wid,r.conversation_id)
                            WHERE c.wid=$1 AND c.bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.agent_topics WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.agent_topic_inputs WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.agent_topic_edits WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.agent_topic_children WHERE wid=$1
                            AND (conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)
                                 OR root_conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)))
                        AND NOT EXISTS(SELECT FROM app.assistant_conversations WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.agent_journal WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.conversation_note_items WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.conversation_note_item_history WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.conversation_note_counters WHERE wid=$1
                            AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.conversation_handovers WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.pending_tool WHERE wid=$1
                            AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.message_deletion_jobs WHERE wid=$1 AND bot_id=$2 AND completed_at IS NULL)
                        AND NOT EXISTS(SELECT FROM app.inbox WHERE wid=$1 AND bot_id=$2 AND active_task_id IS NOT NULL)",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D08 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.tasks WHERE wid=$1 AND bot_id=$2 AND (ended_at IS NULL OR objective NOT IN ('','[已遗忘]') OR result_summary IS NOT NULL))
                        AND NOT EXISTS(SELECT FROM app.tool_calls WHERE wid=$1 AND bot_id=$2
                            AND (arguments_json<>'{}' OR canonical_envelope<>'{}' OR authorization_snapshot_json IS NOT NULL
                                 OR result_artifact_id IS NOT NULL OR (result_json IS NOT NULL AND result_json<>'null')
                                 OR media<>'[]' OR retention_stage<2))
                        AND NOT EXISTS(SELECT FROM app.a2a_messages WHERE wid=$1 AND (sender_bot_id=$2 OR receiver_bot_id=$2)
                            AND (payload<>'{}' OR result IS NOT NULL))
                        AND NOT EXISTS(SELECT FROM app.task_runs WHERE wid=$1 AND bot_id=$2 AND ended_at IS NULL)
                        AND NOT EXISTS(SELECT FROM app.maintenance_runs WHERE wid=$1 AND bot_id=$2 AND status='active')
                        AND NOT EXISTS(SELECT FROM app.model_invocations WHERE wid=$1 AND status='in_flight'
                            AND run_id IN (SELECT id FROM app.task_runs WHERE wid=$1 AND bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.run_lease WHERE wid=$1
                            AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.runtime_maintenance_due WHERE wid=$1
                            AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.compaction_failures WHERE wid=$1
                            AND runtime_id IN (SELECT id FROM app.runtime_sessions WHERE wid=$1 AND bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.agent_task_links WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.chat_dispatch WHERE wid=$1
                            AND task_id IN (SELECT id FROM app.tasks WHERE wid=$1 AND bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.runtime_input_deliveries WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.runtime_sessions WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.context_checkpoints WHERE wid=$1 AND bot_id=$2)",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D09 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.agent_approval_rules WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.agent_approval_settings WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.approvals a JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id)
                            WHERE a.wid=$1 AND c.bot_id=$2 AND a.status IN ('pending','approved'))",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D10 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.todos WHERE wid=$1 AND bot_id=$2)",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D11 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.agent_routines WHERE wid=$1 AND bot_id=$2
                            AND (deleted_at IS NULL OR enabled=1 OR name<>'[已遗忘]' OR prompt<>'[已遗忘]'))
                        AND NOT EXISTS(SELECT FROM app.routine_occurrences o JOIN app.agent_routines r ON (r.wid,r.id)=(o.wid,o.routine_id)
                            WHERE o.wid=$1 AND r.bot_id=$2 AND o.status IN ('pending','retrying','running'))",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D12 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.agent_jobs WHERE wid=$1 AND (bot_id=$2 OR kept_bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.job_splits WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.job_archive_batches WHERE wid=$1 AND bot_id=$2)",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D13 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.group_members WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.group_dispatch_waits WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.native_groups WHERE wid=$1 AND lead_bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.group_conversations WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.group_deliveries WHERE wid=$1 AND bot_id=$2 AND status IN ('waiting','queued','running'))",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D16 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.vault_wakeups WHERE wid=$1 AND target_kind='bot' AND target_id=$2 AND status='pending')
                        AND NOT EXISTS(SELECT FROM app.vault_requests WHERE wid=$1 AND (
                            (status='pending' AND (requester=$3
                              OR conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)))
                            OR message_id IN (SELECT id FROM app.message WHERE wid=$1 AND bot_id=$2)
                        ))",
                )
                .bind(wid)
                .bind(bot)
                .bind(format!("bot:{bot}"))
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D17 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.personal_connector_monitors WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.auto_event_batches WHERE wid=$1 AND bot_id=$2)",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D20 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.personal_wecom_apps WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.personal_wecom_task_origins WHERE wid=$1 AND bot_id=$2
                            AND (connector_id IS NOT NULL OR chat_id IS NOT NULL OR chat_type IS NOT NULL OR sender_userid IS NOT NULL))",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D21 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.stock_history_aliases WHERE wid=$1 AND bot_id=$2 AND deleted_at IS NULL)
                        AND NOT EXISTS(SELECT FROM app.stock_history_messages WHERE wid=$1
                            AND message_id IN (SELECT id FROM app.message WHERE wid=$1 AND bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.stock_history_compactions WHERE wid=$1
                            AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2))",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D22 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.external_bots WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.external_bot_pairing_codes WHERE wid=$1 AND (paired_bot_id=$2 OR rebind_bot_id=$2))
                        AND NOT EXISTS(SELECT FROM app.external_bot_delegations WHERE wid=$1 AND bot_id=$2 AND closed_at IS NULL)
                        AND NOT EXISTS(SELECT FROM app.organizer_requests WHERE wid=$1 AND bot_id=$2 AND status IN ('waiting','open'))
                        AND NOT EXISTS(SELECT FROM app.organizer_tasks WHERE wid=$1 AND bot_id=$2 AND outcome IS NULL)",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D23 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.bot_cli_dispatches WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.bot_cli_tool_records WHERE wid=$1 AND bot_id=$2)
                        AND NOT EXISTS(SELECT FROM app.bot_cli_approvals WHERE wid=$1 AND bot_id=$2)",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D25 => sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM app.bot_cli_sessions WHERE wid=$1 AND bot_id=$2)",
                )
                .bind(wid)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?,
                CleanupOwner::D14 | CleanupOwner::D19 | CleanupOwner::D26 | CleanupOwner::D27 => {
                    return Err(CoreError::Invalid);
                }
            };
            Ok(ok)
        })
    }
}

async fn clean_d08_page(
    tx: &mut PgWrite,
    wid: Uuid,
    bot: &str,
    cursor: &str,
    at: i64,
) -> Result<Option<String>> {
    const LIMIT: i64 = 24;
    if cursor.is_empty() {
        tx.invalidate_runtime();
        // Ensure no open task or lease survives before scrubbing payloads.
        sqlx::query(
            "UPDATE app.tasks SET status='cancelled', ended_at=$3, result_summary=NULL
             WHERE wid=$1 AND bot_id=$2 AND ended_at IS NULL",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.task_runs SET status='interrupted', ended_at=coalesce(ended_at,$3)
             WHERE wid=$1 AND bot_id=$2 AND ended_at IS NULL",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.maintenance_runs SET status='interrupted', ended_at=coalesce(ended_at,$3)
             WHERE wid=$1 AND bot_id=$2 AND status='active'",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.model_invocations SET status='cancelled', finished_at=coalesce(finished_at,$3)
             WHERE wid=$1 AND status='in_flight'
               AND run_id IN (SELECT id FROM app.task_runs WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "DELETE FROM app.run_lease WHERE wid=$1
             AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "DELETE FROM app.runtime_maintenance_due WHERE wid=$1
             AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "DELETE FROM app.compaction_failures WHERE wid=$1
             AND runtime_id IN (SELECT id FROM app.runtime_sessions WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        sqlx::query("DELETE FROM app.runtime_input_deliveries WHERE wid=$1 AND bot_id=$2")
            .bind(wid)
            .bind(bot)
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("DELETE FROM app.runtime_sessions WHERE wid=$1 AND bot_id=$2")
            .bind(wid)
            .bind(bot)
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("DELETE FROM app.agent_task_links WHERE wid=$1 AND bot_id=$2")
            .bind(wid)
            .bind(bot)
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("DELETE FROM app.context_checkpoints WHERE wid=$1 AND bot_id=$2")
            .bind(wid)
            .bind(bot)
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
        sqlx::query(
            "DELETE FROM app.chat_dispatch WHERE wid=$1
             AND task_id IN (SELECT id FROM app.tasks WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.a2a_messages SET payload='{}', result=NULL
             WHERE wid=$1 AND (sender_bot_id=$2 OR receiver_bot_id=$2)
               AND (payload<>'{}' OR result IS NOT NULL)",
        )
        .bind(wid)
        .bind(bot)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
        sqlx::query("UPDATE app.inbox SET active_task_id=NULL WHERE wid=$1 AND bot_id=$2")
            .bind(wid)
            .bind(bot)
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
    }

    if cursor.is_empty() || cursor.starts_with("tool:") {
        let after = cursor.strip_prefix("tool:").unwrap_or("");
        let scrubbed: Vec<String> = sqlx::query_scalar(
            "WITH page AS MATERIALIZED (
                SELECT id FROM app.tool_calls
                WHERE wid=$1 AND bot_id=$2 AND id>$3
                  AND (arguments_json<>'{}' OR canonical_envelope<>'{}'
                       OR authorization_snapshot_json IS NOT NULL
                       OR result_artifact_id IS NOT NULL
                       OR (result_json IS NOT NULL AND result_json<>'null')
                       OR media<>'[]' OR retention_stage<2)
                ORDER BY id LIMIT $4 FOR UPDATE
            )
            UPDATE app.tool_calls t
            SET arguments_json='{}', canonical_envelope='{}', result_json='null',
                authorization_snapshot_json=NULL, result_artifact_id=NULL,
                media='[]', retention_stage=2
            FROM page WHERE t.wid=$1 AND t.id=page.id
            RETURNING t.id",
        )
        .bind(wid)
        .bind(bot)
        .bind(after)
        .bind(LIMIT)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
        if scrubbed.len() == LIMIT as usize {
            return Ok(scrubbed.into_iter().max().map(|id| format!("tool:{id}")));
        }
    }

    let after = cursor.strip_prefix("task:").unwrap_or("");
    let tasks: Vec<String> = sqlx::query_scalar(
        "WITH page AS MATERIALIZED (
            SELECT id FROM app.tasks
            WHERE wid=$1 AND bot_id=$2 AND id>$3
              AND (objective NOT IN ('','[已遗忘]') OR result_summary IS NOT NULL)
            ORDER BY id LIMIT $4 FOR UPDATE
        )
        UPDATE app.tasks t SET objective='[已遗忘]', result_summary=NULL
        FROM page WHERE t.wid=$1 AND t.id=page.id
        RETURNING t.id",
    )
    .bind(wid)
    .bind(bot)
    .bind(after)
    .bind(LIMIT)
    .fetch_all(tx.connection())
    .await
    .map_err(db_error)?;
    if tasks.len() == LIMIT as usize {
        return Ok(tasks.into_iter().max().map(|id| format!("task:{id}")));
    }
    Ok(None)
}

async fn clean_d07_page(
    tx: &mut PgWrite,
    wid: Uuid,
    bot: &str,
    cursor: &str,
    at: i64,
) -> Result<Option<String>> {
    const LIMIT: i64 = 256;
    if cursor.is_empty() {
        for stmt in [
            "DELETE FROM app.agent_topic_inputs WHERE wid=$1 AND bot_id=$2",
            "DELETE FROM app.agent_topic_edits WHERE wid=$1 AND bot_id=$2",
            "DELETE FROM app.agent_topics WHERE wid=$1 AND bot_id=$2",
            "DELETE FROM app.agent_topic_children WHERE wid=$1
             AND (conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)
                  OR root_conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2))",
            "DELETE FROM app.assistant_conversations WHERE wid=$1 AND bot_id=$2",
            "DELETE FROM app.agent_journal WHERE wid=$1 AND bot_id=$2",
            "DELETE FROM app.conversation_note_item_history WHERE wid=$1 AND bot_id=$2",
            "DELETE FROM app.conversation_note_items WHERE wid=$1 AND bot_id=$2",
            "DELETE FROM app.conversation_note_counters WHERE wid=$1
             AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)",
            "DELETE FROM app.conversation_handovers WHERE wid=$1 AND bot_id=$2",
            "DELETE FROM app.pending_tool WHERE wid=$1
             AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=$1 AND bot_id=$2)",
        ] {
            sqlx::query(stmt)
                .bind(wid)
                .bind(bot)
                .execute(tx.connection())
                .await
                .map_err(db_error)?;
        }
        sqlx::query(
            "UPDATE app.message_deletion_jobs SET completed_at=coalesce(completed_at,$3)
             WHERE wid=$1 AND bot_id=$2 AND completed_at IS NULL",
        )
        .bind(wid)
        .bind(bot)
        .bind(at)
        .execute(tx.connection())
        .await
        .map_err(db_error)?;
    }

    if cursor.is_empty() || cursor.starts_with("input:") {
        let after = cursor.strip_prefix("input:").unwrap_or("");
        let deleted: Vec<String> = sqlx::query_scalar(
            "WITH page AS MATERIALIZED (
                SELECT id FROM app.conversation_inputs
                WHERE wid=$1 AND bot_id=$2 AND id>$3
                ORDER BY id LIMIT $4 FOR UPDATE
            )
            DELETE FROM app.conversation_inputs c USING page p
            WHERE c.wid=$1 AND c.id=p.id RETURNING c.id",
        )
        .bind(wid)
        .bind(bot)
        .bind(after)
        .bind(LIMIT)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
        if deleted.len() == LIMIT as usize {
            return Ok(deleted.into_iter().max().map(|id| format!("input:{id}")));
        }
    }

    if cursor.is_empty() || cursor.starts_with("input:") || cursor.starts_with("transcript:") {
        let after = cursor.strip_prefix("transcript:").unwrap_or("");
        let deleted: Vec<String> = sqlx::query_scalar(
            "WITH page AS MATERIALIZED (
                SELECT r.id FROM app.transcript r
                JOIN app.conversations c ON (c.wid,c.id)=(r.wid,r.conversation_id)
                WHERE c.wid=$1 AND c.bot_id=$2 AND r.id>$3
                ORDER BY r.id LIMIT $4 FOR UPDATE OF r
            )
            DELETE FROM app.transcript t USING page p
            WHERE t.wid=$1 AND t.id=p.id RETURNING t.id",
        )
        .bind(wid)
        .bind(bot)
        .bind(after)
        .bind(LIMIT)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
        if deleted.len() == LIMIT as usize {
            return Ok(deleted
                .into_iter()
                .max()
                .map(|id| format!("transcript:{id}")));
        }
    }

    if cursor.is_empty()
        || cursor.starts_with("input:")
        || cursor.starts_with("transcript:")
        || cursor.starts_with("event:")
    {
        let (after_conv, after_event) = match cursor.strip_prefix("event:") {
            Some(raw) if !raw.is_empty() => {
                serde_json::from_str::<(String, String)>(raw).map_err(|_| CoreError::Invalid)?
            }
            _ => (String::new(), String::new()),
        };
        let epoch: i64 = sqlx::query_scalar("SELECT privacy_epoch FROM app.sync_head WHERE wid=$1")
            .bind(wid)
            .fetch_optional(tx.connection())
            .await
            .map_err(db_error)?
            .unwrap_or(1);
        let redacted: Vec<(String, String)> = sqlx::query_as(
            "WITH page AS MATERIALIZED (
                SELECT e.conversation_id, e.event_id FROM app.session_event e
                JOIN app.conversations c ON (c.wid,c.id)=(e.wid,e.conversation_id)
                WHERE c.wid=$1 AND c.bot_id=$2
                  AND e.kind NOT IN ('session_start','branch','redaction')
                  AND (e.conversation_id, e.event_id) > ($3, $4)
                ORDER BY e.conversation_id, e.event_id LIMIT $5 FOR UPDATE OF e
            ),
            updated AS (
                UPDATE app.session_event e
                SET source_ref=NULL, work_tokens=0, kind='redaction',
                    payload=jsonb_build_object('event_ids',jsonb_build_array(e.event_id),'reason','deleted','privacy_epoch',$6::bigint)
                FROM page p
                WHERE e.wid=$1 AND e.conversation_id=p.conversation_id AND e.event_id=p.event_id
                RETURNING e.conversation_id, e.event_id
            )
            SELECT conversation_id, event_id FROM updated
            ORDER BY conversation_id, event_id",
        )
        .bind(wid)
        .bind(bot)
        .bind(&after_conv)
        .bind(&after_event)
        .bind(LIMIT)
        .bind(epoch)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
        if redacted.len() == LIMIT as usize {
            let last = redacted.last().ok_or(CoreError::Internal)?;
            let encoded = serde_json::to_string(last).map_err(|_| CoreError::Internal)?;
            return Ok(Some(format!("event:{encoded}")));
        }
    }

    let since = cursor
        .strip_prefix("msg:")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let scrubbed: Vec<i64> = sqlx::query_scalar(
        "WITH page AS MATERIALIZED (
            SELECT wid, id, seq FROM app.message
            WHERE wid=$1 AND bot_id=$2 AND seq>$3
              AND (deleted_ms IS NULL OR content<>'[已遗忘]')
            ORDER BY seq LIMIT $4 FOR UPDATE
        )
        UPDATE app.message m SET content='[已遗忘]', deleted_ms=coalesce(m.deleted_ms,$5)
        FROM page p WHERE (m.wid,m.id)=(p.wid,p.id)
        RETURNING p.seq",
    )
    .bind(wid)
    .bind(bot)
    .bind(since)
    .bind(LIMIT)
    .bind(at)
    .fetch_all(tx.connection())
    .await
    .map_err(db_error)?;
    if scrubbed.len() == LIMIT as usize {
        return Ok(scrubbed.into_iter().max().map(|seq| format!("msg:{seq}")));
    }

    sqlx::query(
        "UPDATE app.inbox SET active_task_id=NULL, read_seq=next_seq-1 WHERE wid=$1 AND bot_id=$2",
    )
    .bind(wid)
    .bind(bot)
    .execute(tx.connection())
    .await
    .map_err(db_error)?;
    sqlx::query(
        "UPDATE app.conversations SET status='deleted', title='[已遗忘]'
         WHERE wid=$1 AND bot_id=$2 AND (status<>'deleted' OR title NOT IN ('','[已遗忘]'))",
    )
    .bind(wid)
    .bind(bot)
    .execute(tx.connection())
    .await
    .map_err(db_error)?;
    Ok(None)
}
