use super::*;
pub(super) const BACKFILL:&str="WITH page AS MATERIALIZED (
   SELECT id,legacy_seq,conversation_id,status FROM app.tasks WHERE wid=$1 AND ended_at IS NOT NULL AND ($2::bigint IS NULL OR legacy_seq>$2)
   ORDER BY legacy_seq LIMIT 256
), pending AS (
   INSERT INTO app.job_pending(wid,task_id)
    SELECT $1,t.id FROM page t JOIN app.agent_jobs j ON j.wid=$1 AND j.conversation_id=t.conversation_id
    WHERE (
      (NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=t.id)
        AND t.status IN ('failed','succeeded') AND NOT EXISTS(SELECT FROM app.agent_job_reports r WHERE r.wid=$1 AND r.task_id=t.id
          AND (r.message_id IS NOT NULL OR (t.status='succeeded' AND r.state='dropped' AND j.todo_id IS NULL))))
      OR (j.stopped_at IS NULL AND (t.status='cancelled' OR EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=t.id))
        AND t.id=(SELECT x.id FROM app.tasks x WHERE x.wid=$1 AND x.conversation_id=j.conversation_id ORDER BY x.created_at DESC,x.legacy_seq DESC LIMIT 1))
    )
    ON CONFLICT DO NOTHING
) SELECT count(*),max(legacy_seq) FROM page";
pub(super) const RECOVERY: &str = "SELECT task_id,due_at FROM app.job_pending WHERE wid=$1 AND due_at<=$2 AND ($3::bigint IS NULL OR (due_at,task_id)>($3,$4)) ORDER BY due_at,task_id LIMIT 32";
impl PgWrite {
    pub(super) async fn record_job_issue(&mut self, kind: &str, id: &str, now: i64) -> Result<()> {
        sqlx::query("INSERT INTO app.job_issues VALUES($1,$2,$3,$4) ON CONFLICT(wid,kind,object_id) DO UPDATE SET failed_at=$4")
            .bind(self.context().wid()).bind(kind).bind(id).bind(now).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn recover_jobs(&mut self, port: &dyn Runtime<Self>, key: &VaultKey) -> Result<bool> {
        let now = self.job_lock().await?;
        let wid = self.context().wid();
        if self.batch_full() {
            return Ok(true);
        }
        // Backfill is the only one-shot scan. Unlike workflow_page it must
        // keep a completion marker after reaching the end of imported history.
        let (after, complete): (Option<i64>, bool) = sqlx::query_as(
            "SELECT cursor_seq,complete FROM app.job_scan WHERE wid=$1 AND name='backfill'",
        )
        .bind(wid)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .unwrap_or_default();
        let mut more = false;
        if !complete {
            let (count, last): (i64, Option<i64>) = sqlx::query_as(BACKFILL)
                .bind(wid)
                .bind(after)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
            more = count == 256;
            sqlx::query(
                "INSERT INTO app.job_scan(wid,name,cursor_seq,complete) VALUES($1,'backfill',$2,$3)
                ON CONFLICT(wid,name) DO UPDATE SET cursor_seq=$2,complete=$3",
            )
            .bind(wid)
            .bind(last)
            .bind(!more)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        if self.batch_full() {
            return Ok(true);
        }
        let mut page = self.workflow_page("jobs.pending").await?;
        let tasks: Vec<(String, i64)> = sqlx::query_as(RECOVERY)
            .bind(wid)
            .bind(now)
            .bind(page.after[0].as_i64())
            .bind(page.after[1].as_str())
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let full = tasks.len() == 32;
        let mut masks = None;
        for (task, due) in tasks {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let outcome=async{
                let row: Option<(bool,)> = sqlx::query_as(
                    "SELECT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)
                     FROM app.tasks t JOIN app.agent_jobs j ON j.wid=t.wid AND j.conversation_id=t.conversation_id
                     JOIN app.bots b ON b.wid=j.wid AND b.id=j.bot_id AND b.status<>'deleted'
                     WHERE t.wid=$1 AND t.id=$2 AND t.ended_at IS NOT NULL",
                )
                .bind(wid)
                .bind(&task)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?;
                if let Some((forgotten,)) = row
                    && (forgotten || port.context(self, &task).await?.job)
                {
                    self.settle_job_in_batch(port, key, &task, &mut masks)
                        .await?;
                }
                sqlx::query("DELETE FROM app.job_pending WHERE wid=$1 AND task_id=$2").bind(wid).bind(&task).execute(self.connection()).await.map_err(db_error)?;
                Ok(())
            }.await;
            let item = self.finish_workflow_item(outcome).await?;
            page.advance(json!([due, task]), &item);
            if item.failed() {
                sqlx::query("UPDATE app.job_pending SET reason='作业结算失败',due_at=$3 WHERE wid=$1 AND task_id=$2").bind(wid).bind(&task).bind(now+60000).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        more |= page.finish(self, full).await?;
        more |= self.wake_jobs(port, now).await?;
        more |= self.merge_jobs(port, now).await?;
        Ok(more)
    }
}
