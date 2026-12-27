use super::*;
use crate::postgres::PgRead;

impl PgRead {
    /// Only fetch the facts consumed by the public card. Tool permissions
    /// and job mutations continue to require the full Reader.
    pub async fn state_jobs(&mut self) -> Result<Value> {
        trusted(self.context())?;
        let (rows, history): (Vec<Value>, Vec<String>) = sqlx::query_as(&snapshot_query())
            .bind(self.context().wid())
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let mut jobs = Vec::with_capacity(rows.len());
        if !rows.is_empty() {
            let facts=sqlx::query_as::<_,(bool,bool,bool,Option<String>)>(
                "SELECT EXISTS(SELECT FROM app.run_lease l WHERE l.conversation_id=x.conversation_id AND l.task_id=x.task_id),
                 EXISTS(SELECT FROM app.device_resource_leases l WHERE l.task_id=x.task_id),
                 EXISTS(SELECT FROM app.group_conversations g WHERE g.conversation_id=x.conversation_id)
                 OR EXISTS(SELECT FROM app.group_task_origins g WHERE g.task_id=x.task_id),
                 (SELECT id FROM app.chat_visible_transcript m WHERE m.conversation_id=x.conversation_id
                    AND m.task_id=x.task_id AND source_key LIKE 'visual:%'
                    ORDER BY created_at DESC,legacy_seq DESC LIMIT 1)
                 FROM unnest($1::text[],$2::text[]) WITH ORDINALITY x(conversation_id,task_id,n) ORDER BY n")
                .bind(rows.iter().map(|r|r["conversation_id"].as_str()).collect::<Vec<_>>())
                .bind(rows.iter().map(|r|r["task_id"].as_str()).collect::<Vec<_>>())
                .fetch_all(self.connection()).await.map_err(db_error)?;
            if facts.len() != rows.len() {
                return Err(CoreError::Internal);
            }
            for (row, (worker, leased, external_group, visual)) in rows.into_iter().zip(facts) {
                let pending = row["stage"] == "approval";
                jobs.push(
                    project(
                        row,
                        Facts {
                            pending,
                            worker,
                            leased,
                            external_group,
                            visual,
                            ..Default::default()
                        },
                    )?
                    .view,
                );
            }
        }
        Ok(json!({"jobs":jobs,"jobHistoryBotIds":history}))
    }
}
