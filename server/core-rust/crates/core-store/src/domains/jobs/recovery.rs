use super::*;
pub(super) const BACKFILL:&str="WITH page AS MATERIALIZED (
   SELECT id,legacy_seq,conversation_id,status FROM app.tasks WHERE wid=$1 AND ended_at IS NOT NULL AND ($2::bigint IS NULL OR legacy_seq>$2)
   ORDER BY legacy_seq LIMIT 256
), pending AS (
   INSERT INTO app.job_pending(wid,task_id)
    SELECT $1,t.id FROM page t JOIN app.agent_jobs j ON j.wid=$1 AND j.conversation_id=t.conversation_id
    WHERE NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=t.id)
      AND ((t.status IN ('failed','succeeded') AND NOT EXISTS(SELECT FROM app.agent_job_reports r WHERE r.wid=$1 AND r.task_id=t.id
        AND (r.message_id IS NOT NULL OR (t.status='succeeded' AND r.state='dropped' AND j.todo_id IS NULL))))
      OR (t.status='cancelled' AND j.stopped_at IS NULL AND t.id=(SELECT x.id FROM app.tasks x WHERE x.wid=$1 AND x.conversation_id=j.conversation_id ORDER BY x.created_at DESC,x.legacy_seq DESC LIMIT 1)))
    ON CONFLICT DO NOTHING
) SELECT count(*),max(legacy_seq) FROM page";
pub(super) const RECOVERY: &str = "SELECT task_id FROM app.job_pending WHERE wid=$1 AND due_at<=$2 ORDER BY due_at,task_id LIMIT 32 FOR UPDATE";
impl PgWrite {
    pub(super) async fn scan_position(&mut self, name: &str) -> Result<(Option<i64>, bool)> {
        Ok(
            sqlx::query_as("SELECT cursor_seq,complete FROM app.job_scan WHERE wid=$1 AND name=$2")
                .bind(self.context().wid())
                .bind(name)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?
                .unwrap_or_default(),
        )
    }
    pub(super) async fn advance_scan(
        &mut self,
        name: &str,
        last: Option<i64>,
        more: bool,
        once: bool,
    ) -> Result<()> {
        if !more && !once {
            sqlx::query("DELETE FROM app.job_scan WHERE wid=$1 AND name=$2")
                .bind(self.context().wid())
                .bind(name)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        } else {
            sqlx::query("INSERT INTO app.job_scan VALUES($1,$2,$3,$4) ON CONFLICT(wid,name) DO UPDATE SET cursor_seq=$3,complete=$4").bind(self.context().wid()).bind(name).bind(last).bind(!more).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
    pub(super) async fn record_job_issue(&mut self, kind: &str, id: &str, now: i64) -> Result<()> {
        sqlx::query("INSERT INTO app.job_issues VALUES($1,$2,$3,$4) ON CONFLICT(wid,kind,object_id) DO UPDATE SET failed_at=$4")
            .bind(self.context().wid()).bind(kind).bind(id).bind(now).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn recover_jobs(&mut self, port: &dyn Runtime<Self>, key: &VaultKey) -> Result<bool> {
        let now = self.job_lock().await?;
        let wid = self.context().wid();
        let (after, complete) = self.scan_position("backfill").await?;
        let mut more = false;
        if !complete {
            let (count, last): (i64, Option<i64>) = sqlx::query_as(BACKFILL)
                .bind(wid)
                .bind(after)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
            more = count == 256;
            self.advance_scan("backfill", last, more, true).await?;
        }
        let tasks: Vec<String> = sqlx::query_scalar(RECOVERY)
            .bind(wid)
            .bind(now)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        more |= tasks.len() == 32;
        let mut masks = None;
        for task in tasks {
            self.begin_workflow_item().await?;
            let outcome=async{
                let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.tasks t JOIN app.agent_jobs j ON j.wid=t.wid AND j.conversation_id=t.conversation_id
                    JOIN app.bots b ON b.wid=j.wid AND b.id=j.bot_id AND b.status<>'deleted'
                    WHERE t.wid=$1 AND t.id=$2 AND t.ended_at IS NOT NULL AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id))")
                    .bind(wid).bind(&task).fetch_one(self.connection()).await.map_err(db_error)?;
                if live && port.context(self,&task).await?.job {self.settle_job_in_batch(port,key,&task,&mut masks).await?;}
                sqlx::query("DELETE FROM app.job_pending WHERE wid=$1 AND task_id=$2").bind(wid).bind(&task).execute(self.connection()).await.map_err(db_error)?;
                Ok(())
            }.await;
            if self.finish_workflow_item(outcome).await?.failed() {
                sqlx::query("UPDATE app.job_pending SET reason='作业结算失败',due_at=$3 WHERE wid=$1 AND task_id=$2").bind(wid).bind(&task).bind(now+60000).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        more |= self.wake_jobs(port, now).await?;
        more |= self.merge_jobs(port, now).await?;
        Ok(more)
    }
}
