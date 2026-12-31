use super::*;

impl PgWrite {
    /// One page per due transaction. Claim the
    /// queue row before applying the erasure.
    pub async fn drain_erasure(&mut self) -> Result<bool> {
        let next: Option<(String,)> = get!(
            self,
            "SELECT job_id FROM app.chat_erase_batch
            ORDER BY job_id,part LIMIT 1 FOR UPDATE"
        );
        let Some((job,)) = next else {
            // A frozen import can contain an already deleted message whose
            // transcript was never scrubbed by the old runtime.
            return Ok(self.scrub_transcripts(None).await? > 0);
        };
        self.erase_page(&job).await?;
        self.finish_erasure(&job).await?;
        Ok(true)
    }

    async fn scrub_transcripts(&mut self, messages: Option<&[String]>) -> Result<u64> {
        // The read fence only disappears in the same commit as the bytes.
        let n:i64=val!(self,"WITH targets AS (
                SELECT transcript_id FROM app.chat_transcript_erase
                 WHERE $1::text[] IS NULL OR message_id=ANY($1) LIMIT $2),
             taken AS (DELETE FROM app.chat_transcript_erase WHERE transcript_id IN (SELECT transcript_id FROM targets)
                      RETURNING transcript_id),
             scrubbed AS (UPDATE app.transcript SET content='[已遗忘]',stream_progress=NULL
                      WHERE id IN (SELECT transcript_id FROM taken))
             SELECT count(*) FROM taken",messages,PAGE as i64);
        Ok(n as u64)
    }

    /// D27 observes completed_at as the durable "all pages scrubbed" receipt.
    /// Write it atomically with removal of the final page, never on scheduling.
    pub(super) async fn finish_erasure(&mut self, job: &str) -> Result<bool> {
        Ok(exec!(self,"UPDATE app.message_deletion_jobs SET completed_at=$2
          WHERE id=$1 AND completed_at IS NULL AND NOT EXISTS(SELECT FROM app.chat_erase_batch WHERE job_id=$1)",
          job,now())==1)
    }

    // A page is its own durable cursor. Its removal, body scrubbing and
    // progress advance commit together. A crash leaves either all or none.
    pub(super) async fn erase_page(&mut self, job: &str) -> Result<bool> {
        type Page = (i64, String, String, Vec<String>, i64, bool, Option<String>);
        let (part, kind, scope, ids, epoch, hard, tail): Page = get!(
            self,
            "SELECT part,kind,scope,ids,epoch,hard,tail_id
            FROM app.chat_erase_batch WHERE job_id=$1 ORDER BY part LIMIT 1 FOR UPDATE",
            job
        )
        .ok_or(CoreError::Invalid)?;
        let more = match kind.as_str() {
            "message" => {
                exec!(
                    self,
                    "UPDATE app.message SET content='[已遗忘]',archive_redaction=$2
                     WHERE id=ANY($1) AND archive_redaction IS DISTINCT FROM $2",
                    &ids,
                    job
                );
                exec!(
                    self,
                    "UPDATE app.agent_topic_inputs SET content='[已遗忘]' WHERE message_id=ANY($1) AND content<>'[已遗忘]'",
                    &ids
                );
                self.scrub_transcripts(Some(&ids)).await? == PAGE as u64
            }
            "task" => self.scrub_tasks(&ids).await?,
            "closed" => {
                let events: Vec<String> = val!(
                    self,
                    "SELECT ARRAY(SELECT event_id FROM app.session_event
                    WHERE conversation_id=$1 AND kind NOT IN ('session_start','branch','redaction')
                    ORDER BY seq LIMIT $2)",
                    &scope,
                    PAGE as i64
                );
                self.scrub_events(&scope, &events, epoch, true).await?;
                let transcripts=exec!(self,"UPDATE app.transcript SET content='[已遗忘]',stream_progress=NULL WHERE id IN
                    (SELECT id FROM app.transcript WHERE conversation_id=$1 AND (content<>'[已遗忘]' OR stream_progress IS NOT NULL) LIMIT $2)",&scope,PAGE as i64);
                let pending=exec!(self,"UPDATE app.agent_topic_inputs SET content='[已遗忘]' WHERE message_id IN
                    (SELECT message_id FROM app.agent_topic_inputs WHERE conversation_id=$1 AND content<>'[已遗忘]' LIMIT $2)",&scope,PAGE as i64);
                events.len() == PAGE || transcripts == PAGE as u64 || pending == PAGE as u64
            }
            "event" => {
                self.scrub_events(&scope, &ids, epoch, hard).await?;
                // All previous parts committed in order. Every affected row
                // now has an in-place redaction of its own. Keep the tail and
                // its privacy epoch for branch continuity, without the ID list.
                if let Some(tail) = tail {
                    exec!(
                        self,
                        "UPDATE app.session_event SET payload=jsonb_set(payload,'{event_ids}','[]')
                          WHERE conversation_id=$1 AND event_id=$2 AND kind='redaction'
                          AND (payload->>'privacy_epoch')::bigint=$3",
                        &scope,
                        tail,
                        epoch
                    );
                }
                false
            }
            _ => return Err(CoreError::Invalid),
        };
        if !more {
            exec!(
                self,
                "DELETE FROM app.chat_erase_batch WHERE job_id=$1 AND part=$2",
                job,
                part
            );
            exec!(
                self,
                "UPDATE app.message_deletion_jobs SET cursor=$2 WHERE id=$1",
                job,
                part
            );
        }
        Ok(!more)
    }

    pub(super) async fn scrub_events(
        &mut self,
        conv: &str,
        ids: &[String],
        epoch: i64,
        hard: bool,
    ) -> Result<()> {
        exec!(self,"UPDATE app.session_event SET source_ref=NULL,work_tokens=0,kind='redaction',
            payload=jsonb_build_object('event_ids',jsonb_build_array(event_id),
              'reason',CASE WHEN $3 OR kind IN ('excerpt','handover','summary','tool_request','tool_result') THEN 'deleted' ELSE 'forgotten' END,
              'privacy_epoch',$4::bigint)
            WHERE conversation_id=$1 AND event_id=ANY($2) AND kind NOT IN ('session_start','branch','redaction')",conv,ids,hard,epoch);
        exec!(
            self,
            "DELETE FROM app.pending_tool WHERE conversation_id=$1 AND event_id=ANY($2)",
            conv,
            ids
        );
        Ok(())
    }

    async fn scrub_tasks(&mut self, tasks: &[String]) -> Result<bool> {
        // A single task may have an arbitrary number of projections, tools,
        // inputs and revisions. Stop on a full page, including inside a task.
        macro_rules! page {
            ($statement:expr) => {
                if exec!(self, $statement, tasks, PAGE as i64) == PAGE as u64 {
                    return Ok(true);
                }
            };
        }
        page!("UPDATE app.agent_topic_inputs SET content='[已遗忘]' WHERE message_id IN
          (SELECT message_id FROM app.agent_topic_inputs WHERE task_id=ANY($1) AND content<>'[已遗忘]' LIMIT $2)");
        page!("UPDATE app.runtime_input_deliveries SET status='discarded',consumed_at=NULL WHERE input_id IN
          (SELECT d.input_id FROM app.conversation_inputs i JOIN app.runtime_input_deliveries d ON d.input_id=i.id
           WHERE i.task_id=ANY($1) AND (d.status<>'discarded' OR d.consumed_at IS NOT NULL) LIMIT $2)");
        page!("UPDATE app.conversation_inputs SET content_json='{}',status='discarded',discarded_reason='privacy' WHERE id IN
          (SELECT id FROM app.conversation_inputs WHERE task_id=ANY($1) AND (content_json<>'{}' OR discarded_reason IS DISTINCT FROM 'privacy') LIMIT $2)");
        page!("UPDATE app.transcript SET content='[已遗忘]',stream_progress=NULL WHERE id IN
          (SELECT id FROM app.transcript WHERE task_id=ANY($1) AND (content<>'[已遗忘]' OR stream_progress IS NOT NULL) LIMIT $2)");
        page!("UPDATE app.a2a_messages SET payload='{}',result=NULL WHERE id IN
          (SELECT id FROM app.a2a_messages WHERE (parent_task_id=ANY($1) OR child_task_id=ANY($1)) AND (payload<>'{}' OR result IS NOT NULL) LIMIT $2)");
        page!("UPDATE app.tool_calls SET arguments_json='{}',canonical_envelope='{}',result_json='null',authorization_snapshot_json=NULL,
              result_artifact_id=NULL,media='[]',retention_stage=2 WHERE id IN
          (SELECT id FROM app.tool_calls WHERE task_id=ANY($1) AND (retention_stage<2 OR arguments_json<>'{}' OR canonical_envelope<>'{}'
             OR result_json IS DISTINCT FROM 'null' OR authorization_snapshot_json IS NOT NULL OR result_artifact_id IS NOT NULL OR media<>'[]') LIMIT $2)");
        page!(include_str!("note_history.sql"));
        page!("DELETE FROM app.conversation_note_items WHERE (conversation_id,id) IN
            (SELECT conversation_id,id FROM app.conversation_note_items
             WHERE task_id=ANY($1)
                OR source IN (
                  SELECT 'message:' || m.id FROM app.message m WHERE m.task_id=ANY($1)
                  UNION ALL
                  SELECT 'entry:' || p.event_id FROM app.chat_provenance p WHERE p.task_id=ANY($1)
                )
             LIMIT $2)");
        exec!(
            self,
            "UPDATE app.chat_dispatch SET stream_text='' WHERE task_id=ANY($1)",
            tasks
        );
        exec!(
            self,
            "UPDATE app.tasks SET objective='[已遗忘]',result_summary=NULL WHERE id=ANY($1)",
            tasks
        );
        exec!(
            self,
            "UPDATE app.agent_journal SET objective='[已遗忘]',result='[已遗忘]' WHERE task_id=ANY($1)",
            tasks
        );
        Ok(false)
    }
}
