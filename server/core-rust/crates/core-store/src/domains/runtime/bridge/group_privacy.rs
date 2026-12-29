//! Group conversations are dedicated projections. A private initiating
//! task (execution = 0) never gives the group ownership of its history.
use super::*;

impl PgWrite {
    pub(super) async fn erase_group_history(
        &mut self,
        ws: &Workspace,
        group: &str,
        deleted: bool,
    ) -> Result<Vec<String>> {
        self.lock_workflow().await?;
        let scope:Vec<(String,Vec<String>)>=rows!(self,"WITH RECURSIVE roots(id) AS (
            SELECT conversation_id FROM app.group_conversations WHERE wid=app.current_wid() AND group_id=$1
            UNION SELECT t.conversation_id FROM app.group_task_origins o JOIN app.tasks t
              ON (t.wid,t.id)=(o.wid,o.task_id) WHERE o.wid=app.current_wid() AND o.group_id=$1 AND o.execution=1
          ), affected(id) AS (
            SELECT id FROM roots
            UNION
            SELECT child.id FROM affected a JOIN app.tasks t ON t.wid=app.current_wid() AND t.conversation_id=a.id
              CROSS JOIN LATERAL (
                SELECT child_conversation_id AS id FROM app.a2a_messages WHERE wid=t.wid AND parent_task_id=t.id
                UNION ALL SELECT conversation_id FROM app.agent_jobs WHERE wid=t.wid AND origin_task_id=t.id
              ) child WHERE $2)
          SELECT c.bot_id,array_agg(c.id ORDER BY c.id) FROM app.conversations c JOIN affected a ON a.id=c.id
          WHERE c.wid=app.current_wid() AND c.status<>'deleted'
          GROUP BY c.bot_id ORDER BY c.bot_id",group,deleted);
        let convs: Vec<_> = scope
            .iter()
            .flat_map(|(_, ids)| ids.iter().cloned())
            .collect();
        if deleted {
            // D13 stopped dispatch first. Retire the snippets and shot grants
            // as well, including on tasks that had already reached a result.
            exec!(self,"UPDATE app.bot_cli_dispatches SET title='[群已解散]',question=NULL,result_text=NULL,
              result_error=NULL,question_id=NULL,options_json=NULL,answered_id=NULL,answer_text=NULL,
              answer_at=NULL,answer_ref=NULL,git_base=NULL,git_changes_json=NULL,done_when_json='[]',
              checks_json='[]',shots_off=1,shots_json=NULL,shots_dir=NULL,shots_tasks_json='[]',
              result_reason=NULL,team_runs_json=NULL,relay_json=NULL
              WHERE wid=app.current_wid() AND group_id=$1",group);
        }
        if convs.is_empty() {
            return Ok(vec![]);
        }
        let runtimes: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM app.runtime_sessions
          WHERE wid=app.current_wid() AND conversation_id=ANY($1) ORDER BY id",
        )
        .bind(&convs)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        self.remove_chat_archives(&convs, None).await?;
        exec!(
            self,
            "DELETE FROM app.runtime_maintenance_due WHERE wid=app.current_wid() AND conversation_id=ANY($1)",
            &convs
        );
        if deleted {
            for (bot, ids) in scope {
                self.close_group_chats(&bot, &ids, ws).await?;
            }
        } else {
            // The next delivery uses through_seq=0 and will rebuild from
            // surviving group messages, never from the previous projection.
            let running: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM app.tasks
               WHERE wid=app.current_wid() AND conversation_id=ANY($1) AND ended_at IS NULL",
            )
            .bind(&convs)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            self.stop_tasks(&running, "群消息已撤回", ws).await?;
            for conv in &convs {
                self.reset_chat_projection(conv).await?;
            }
        }
        Ok(runtimes)
    }

    pub(super) async fn finish_group_projection(&mut self, runtime: &str) -> Result<bool> {
        self.lock_workflow().await?;
        let row: Option<(String, bool, bool)> = get!(
            self,
            "SELECT r.conversation_id,c.status='deleted',
            app.chat_group_execution(r.conversation_id) FROM app.group_projection_cleanup p
            JOIN app.runtime_sessions r ON (r.wid,r.id)=(p.wid,p.runtime_id)
            JOIN app.conversations c ON (c.wid,c.id)=(r.wid,r.conversation_id)
            WHERE p.wid=app.current_wid() AND p.runtime_id=$1",
            runtime
        );
        let Some((conv, deleted, group)) = row else {
            // A legacy projection may already have been removed.
            return Ok(!val!(
                self,
                "SELECT EXISTS(SELECT FROM app.runtime_sessions WHERE wid=app.current_wid() AND id=$1)",
                runtime
            ));
        };
        if !group {
            return Err(CoreError::Forbidden);
        }
        if val!(self,"SELECT EXISTS(SELECT FROM app.tasks WHERE wid=app.current_wid() AND conversation_id=$1 AND ended_at IS NULL)
          OR EXISTS(SELECT FROM app.run_lease WHERE wid=app.current_wid() AND conversation_id=$1)
          OR EXISTS(SELECT FROM app.chat_erase_batch WHERE wid=app.current_wid() AND kind='closed' AND scope=$1)",&conv) {
            return Ok(false);
        }
        // Includes an imported cleanup record, or late buffered writes that
        // raced the stop. D13 keeps new turns out until this commits.
        if !deleted
            && val!(
                self,
                "SELECT EXISTS(SELECT FROM app.session_event WHERE wid=app.current_wid()
            AND conversation_id=$1 AND kind NOT IN ('session_start','branch','redaction'))",
                &conv
            )
        {
            self.reset_chat_projection(&conv).await?;
        }
        exec!(
            self,
            "DELETE FROM app.compaction_failures WHERE wid=app.current_wid() AND runtime_id=$1",
            runtime
        );
        exec!(
            self,
            "DELETE FROM app.runtime_maintenance_due WHERE wid=app.current_wid() AND conversation_id=$1",
            &conv
        );
        Ok(true)
    }
}
