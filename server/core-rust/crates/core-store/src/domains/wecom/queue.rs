use super::*;

const ANSWERS:&str="SELECT m.id,m.task_id,m.created_ms,m.legacy_seq,
           m.source_key LIKE 'job-report:%' AS follow,
           m.content<>'[已遗忘]'
             AND (m.conversation_id IS NULL OR NOT EXISTS(SELECT FROM app.conversations c WHERE c.wid=m.wid AND c.id=m.conversation_id AND c.status='deleted'))
             AND (m.task_id IS NULL OR NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=m.wid AND f.task_id=m.task_id))
             AND NOT EXISTS(SELECT FROM app.chat_hidden_messages h WHERE h.id=m.id) AS visible
    FROM app.message m WHERE m.wid=$1 AND m.legacy_seq>$2 AND m.deleted_ms IS NULL
      AND m.role IN ('assistant','system')
      AND (m.source_key LIKE 'answer:%' OR m.source_key LIKE 'job-report:%' OR (m.role='system' AND m.kind='error'))
    ORDER BY m.legacy_seq LIMIT 128";
const APPROVALS: &str =
    "SELECT a.id,(SELECT task_id FROM app.tool_calls t WHERE t.wid=$1 AND t.id=a.tool_call_id),
          a.created_at,a.legacy_seq,true,true
    FROM app.approvals a WHERE a.wid=$1 AND a.legacy_seq>$2 AND a.status='pending'
    ORDER BY a.legacy_seq LIMIT 128";
fn input(approvals: bool) -> (&'static str, &'static str) {
    if approvals {
        ("approval", APPROVALS)
    } else {
        ("answer", ANSWERS)
    }
}

impl<M: Send> PgTx<M> {
    async fn wecom_through(&mut self, kind: &str) -> Result<i64> {
        Ok(one!(
            self,
            "SELECT to_jsonb(through) FROM app.wecom_progress WHERE wid=$1 AND kind=$2",
            kind
        )
        .and_then(|n| n.as_i64())
        .unwrap_or(i64::MIN))
    }
    #[cfg(all(test, feature = "test-support"))]
    pub async fn wecom_new_candidates(&mut self, approvals: bool) -> Result<bool> {
        let (kind, page) = input(approvals);
        let after = self.wecom_through(kind).await?;
        sqlx::query_scalar(&format!("SELECT EXISTS({page})"))
            .bind(self.context().wid())
            .bind(after)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}
impl PgWrite {
    /// Called by the producing transaction. Do not route a delegated
    /// answer to its parent. Only job reports and approvals follow ancestry.
    pub(crate) async fn queue_wecom_answer(
        &mut self,
        id: &str,
        task: &str,
        report: bool,
    ) -> Result<()> {
        let source = if report {
            let Some(origin) = self.wecom_origin(task).await? else {
                return Ok(());
            };
            s(&origin["task_id"]).to_owned()
        } else {
            task.to_owned()
        };
        let queued = run!(self,
            "INSERT INTO app.wecom_queue(wid,kind,id,connector_id,generation,created_at,position)
             SELECT m.wid,'answer',m.id,o.connector_id,o.receiver_generation,m.created_ms,m.legacy_seq
               FROM app.personal_wecom_task_origins o
               JOIN app.personal_wecom_apps a ON (a.wid,a.connector_id,a.receiver_generation,a.bot_id)
                    =(o.wid,o.connector_id,o.receiver_generation,o.bot_id)
               JOIN app.message m ON m.wid=o.wid AND m.id=$2 AND m.task_id=$3
              WHERE o.wid=$1 AND o.task_id=$4 AND m.deleted_ms IS NULL
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id IN ($3,$4))
                AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=$1 AND p.kind='tasks' AND p.target_id IN ($3,$4))
                AND NOT EXISTS(SELECT FROM app.personal_wecom_outbound x WHERE x.wid=$1 AND x.source_key='answer:'||m.id AND x.state IN ('sent','closed'))
             ON CONFLICT (wid,kind,id) DO NOTHING",id,task,source);
        if queued != 0 {
            self.notify_on_commit(crate::postgres::topics::WECOM);
        }
        Ok(())
    }

    pub(crate) async fn queue_wecom_approval(&mut self, id: &str, call: &str) -> Result<()> {
        let Some(task) = sqlx::query_scalar::<_, String>(
            "SELECT task_id FROM app.tool_calls WHERE wid=$1 AND id=$2
             AND EXISTS(SELECT FROM app.personal_wecom_apps WHERE wid=$1)",
        )
        .bind(self.context().wid())
        .bind(call)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        else {
            return Ok(());
        };
        let Some(origin) = self.wecom_origin(&task).await? else {
            return Ok(());
        };
        let queued = run!(self,
            "INSERT INTO app.wecom_queue(wid,kind,id,connector_id,generation,created_at,position)
             SELECT p.wid,'approval',p.id,o.connector_id,o.receiver_generation,p.created_at,p.legacy_seq
               FROM app.approvals p JOIN app.personal_wecom_task_origins o ON o.wid=p.wid AND o.task_id=$3
               JOIN app.personal_wecom_apps a ON (a.wid,a.connector_id,a.receiver_generation,a.bot_id)
                    =(o.wid,o.connector_id,o.receiver_generation,o.bot_id)
              WHERE p.wid=$1 AND p.id=$2 AND p.status='pending' AND p.tool_call_id=$5
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id IN ($3,$4))
                AND NOT EXISTS(SELECT FROM app.memory_pending_targets d WHERE d.wid=$1 AND d.kind='tasks' AND d.target_id IN ($3,$4))
                AND NOT EXISTS(SELECT FROM app.personal_wecom_outbound x WHERE x.wid=$1 AND x.source_key='approval:'||p.id AND x.state IN ('sent','closed'))
             ON CONFLICT (wid,kind,id) DO NOTHING",id,s(&origin["task_id"]),task,call);
        if queued != 0 {
            self.notify_on_commit(crate::postgres::topics::WECOM);
        }
        Ok(())
    }

    /// Recover a bounded page from an older build or import. Once sealed,
    /// all producers register directly, including late commits. No publisher
    /// touches the legacy cursor. The page and its CAS commit together.
    pub async fn wecom_collect(&mut self, approvals: bool) -> Result<bool> {
        let (kind, page) = input(approvals);
        let after = self.wecom_through(kind).await?;
        if after == i64::MAX {
            return Ok(false);
        }
        let sql=format!("WITH RECURSIVE page(id,task,created,seq,follow,visible) AS MATERIALIZED ({page}),
            links(id,task) AS (
                SELECT id,task FROM page
                UNION
                SELECT l.id,parent FROM links l JOIN page p ON p.id=l.id AND p.follow
                  JOIN app.tasks t ON t.wid=$1 AND t.id=l.task
                  LEFT JOIN app.a2a_messages a ON a.wid=$1 AND a.child_task_id=l.task
                  LEFT JOIN app.agent_jobs j ON j.wid=$1 AND j.conversation_id=t.conversation_id
                  CROSS JOIN LATERAL unnest(ARRAY[a.parent_task_id,a.root_task_id,j.origin_task_id]) parent
                  WHERE parent IS NOT NULL AND NOT EXISTS(SELECT FROM app.personal_wecom_task_origins o
                        WHERE o.wid=$1 AND o.task_id=l.task)
            ), queued AS (
                INSERT INTO app.wecom_queue(wid,kind,id,connector_id,generation,created_at,position)
                SELECT $1,$3,p.id,o.connector_id,o.receiver_generation,p.created,p.seq FROM page p
                  JOIN links l ON l.id=p.id
                  CROSS JOIN LATERAL (
                    SELECT o.connector_id,o.receiver_generation FROM app.personal_wecom_task_origins o
                    JOIN app.personal_wecom_apps w ON w.wid=$1 AND w.connector_id=o.connector_id
                      AND w.receiver_generation=o.receiver_generation AND w.bot_id=o.bot_id
                    WHERE o.wid=$1 AND o.task_id=l.task LIMIT 1
                  ) o
                  WHERE p.visible
                    AND (p.task IS NULL OR NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=p.task))
                    AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=$1 AND f.task_id=l.task)
                    AND coalesce((SELECT x.state NOT IN ('sent','closed') FROM app.personal_wecom_outbound x
                       WHERE x.wid=$1 AND x.source_key=$3||':'||p.id),true)
                ON CONFLICT DO NOTHING
            ) SELECT max(seq),count(*) FROM page");
        let (through, count): (Option<i64>, i64) = sqlx::query_as(&sql)
            .bind(self.context().wid())
            .bind(after)
            .bind(kind)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let more = count == 128;
        let next = if more {
            through.ok_or(CoreError::Internal)?
        } else {
            i64::MAX
        };
        let changed = run!(
            self,
            "INSERT INTO app.wecom_progress AS p(wid,kind,through) VALUES($1,$2,$3)
             ON CONFLICT(wid,kind) DO UPDATE SET through=excluded.through WHERE p.through=$4",
            kind,
            next,
            after
        );
        if changed != 1 {
            return Err(CoreError::Busy);
        }
        if count != 0 {
            self.notify_on_commit(crate::postgres::topics::WECOM);
        }
        Ok(more)
    }
}
