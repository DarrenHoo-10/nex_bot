use super::*;

impl PgRead {
    pub async fn prepared(&mut self, conv: &str) -> Result<Option<PreparedHandover>> {
        let data:Option<(Value,)>=get!(self,"SELECT jsonb_build_object('firstEntry',h.first_entry,'lastEntry',h.last_entry,'startedAt',h.started_at,
          'endedAt',h.ended_at,'createdAt',h.created_at,'body',h.body,'historyThrough',p.history_through,
          'privacyEpoch',p.privacy_epoch,'branchHead',p.branch_head)
          FROM app.conversation_handovers h JOIN app.runtime_handover_proof p USING(wid,conversation_id)
          WHERE h.conversation_id=$1 AND p.privacy_epoch=(SELECT privacy_epoch FROM app.session_checkpoint
            WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1)",conv);
        data.map(|(v,)| serde_json::from_value(v).map_err(|_| CoreError::Invalid))
            .transpose()
    }
    pub async fn blocked(&mut self, runtime: &str) -> Result<Vec<BlockedRange>> {
        let rows: Vec<(String,)> = rows!(
            self,
            "SELECT target FROM app.compaction_failures WHERE runtime_id=$1 AND next_at>$2 AND target LIKE 'range:%'",
            runtime,
            now()
        );
        Ok(rows
            .into_iter()
            .filter_map(|(target,)| {
                let (first, last) = target.strip_prefix("range:")?.split_once("..")?;
                Some(BlockedRange {
                    first_entry: first.into(),
                    last_entry: last.into(),
                })
            })
            .collect())
    }
}
impl PgWrite {
    pub(super) async fn maintenance_target(
        &mut self,
        work: &mut Candidate,
        plan: &StartRun,
    ) -> Result<bool> {
        if matches!(work.reason, Some(MaintainReason::Budget)) {
            return Ok(true);
        }
        let (total,fresh,ended):(i64,i64,i64)=get!(self,"WITH cp AS (
            SELECT first_kept,through,privacy_epoch FROM app.session_checkpoint WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1),
          mark AS (SELECT greatest(
              (SELECT max(seq) FROM app.session_event WHERE conversation_id=$1 AND kind IN ('handover','summary')),
              (SELECT history_through FROM app.runtime_handover_proof WHERE conversation_id=$1 AND privacy_epoch=(SELECT privacy_epoch FROM cp)),0) AS last)
          SELECT coalesce(sum(work_tokens),0)::bigint,coalesce(sum(work_tokens) FILTER(WHERE e.seq>mark.last),0)::bigint,
            (SELECT coalesce(ended_at,created_at) FROM app.tasks WHERE conversation_id=$1 ORDER BY created_at DESC,legacy_seq DESC LIMIT 1)
          FROM cp,mark,app.session_event e WHERE e.conversation_id=$1 AND e.seq BETWEEN cp.first_kept AND cp.through",
          &work.conversation).ok_or(CoreError::Conflict)?;
        let factor = plan
            .calibration
            .filter(|x| x.is_finite() && *x > 0.)
            .unwrap_or(1.);
        let raw = total
            + 2500
            + estimate_text(&plan.system_prompt)
            + estimate_text(&plan.volatile_prompt)
            + estimate_text(&json!(plan.tools).to_string());
        work.estimate = (raw as f64 * factor).round() as i64;
        if work.estimate > working_budget(plan)
            || (!plan.calibration_trusted && raw >= i64::from(plan.context_window) * 9 / 10)
        {
            work.reason = Some(MaintainReason::Budget);
        } else if fresh as f64 * factor <= 8000. || now() - ended > 3 * DAY {
            exec!(
                self,
                "DELETE FROM app.runtime_maintenance_due WHERE conversation_id=$1",
                &work.conversation
            );
            return Ok(false);
        }
        Ok(true)
    }

    pub async fn schedule_maintenance(
        &mut self,
        conv: &str,
        budget: bool,
        estimate: i64,
    ) -> Result<()> {
        let reason = if budget { "budget" } else { "digest" };
        exec!(
            self,
            "INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
          VALUES(app.current_wid(),$1,$2,$3,$4) ON CONFLICT(wid,conversation_id) DO UPDATE SET
          due_ms=excluded.due_ms,reason=excluded.reason,estimate=excluded.estimate",
            conv,
            now() + 3_000_000,
            reason,
            estimate
        );
        self.notify_on_commit(MAINTAIN);
        Ok(())
    }
    pub async fn discard_prepared(&mut self, run: &Run) -> Result<i64> {
        let through = self.assert_run(run).await?;
        exec!(
            self,
            "DELETE FROM app.conversation_handovers WHERE conversation_id=$1",
            &run.conversation
        );
        Ok(through)
    }
    pub async fn compact_run(
        &mut self,
        run: &Run,
        c: &Compact,
        seq: u64,
        ports: &Ports,
    ) -> Result<Message> {
        let through = self.assert_run(run).await?;
        let target = range(&c.first_entry, &c.last_entry);
        let ack = Message::Ack {
            seq,
            committed_through: through as u64,
        };
        if matches!(c.compact_mode, CompactMode::RecordFailure) {
            let last: Option<(i64,)> = get!(
                self,
                "SELECT attempts FROM app.compaction_failures WHERE runtime_id=$1 AND target=$2 FOR UPDATE",
                &run.runtime,
                &target
            );
            let count = last.map_or(1, |(n,)| n.saturating_add(1));
            exec!(self,"INSERT INTO app.compaction_failures(wid,runtime_id,target,attempts,next_at,last_error,updated_at)
              VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6) ON CONFLICT(wid,runtime_id,target) DO UPDATE SET attempts=excluded.attempts,
              next_at=excluded.next_at,last_error=excluded.last_error,updated_at=excluded.updated_at",
              &run.runtime,target,count,backoff(now(),count),failure_text(c.failure.unwrap_or(FailureCode::CompactionFailed)),now());
            return Ok(ack);
        }
        let epoch: i64 = val!(
            self,
            "SELECT privacy_epoch FROM app.session_checkpoint WHERE conversation_id=$1 AND through=$2",
            &run.conversation,
            through
        );
        if number(c.privacy_epoch)? != epoch || number(c.history_through)? > through {
            return Err(CoreError::StaleFence);
        }
        let summary = if matches!(c.compact_mode, CompactMode::ActivatePrepared) {
            let prepared:Option<(String,)>=get!(self,"SELECT h.body FROM app.conversation_handovers h JOIN app.runtime_handover_proof p USING(wid,conversation_id)
              WHERE h.conversation_id=$1 AND h.first_entry=$2 AND h.last_entry=$3 AND p.history_through=$4 AND p.privacy_epoch=$5 AND p.branch_head=$6 FOR UPDATE",
              &run.conversation,&c.first_entry,&c.last_entry,number(c.history_through)?,number(c.privacy_epoch)?,&c.branch_head);
            prepared.ok_or(CoreError::StaleFence)?.0
        } else {
            let Some((model,input,output,read,write))=get!(self,"SELECT coalesce(r.model_id,m.model_id),i.input_tokens,i.output_tokens,coalesce(i.cache_read,0),coalesce(i.cache_write,0)
               FROM app.model_invocations i LEFT JOIN app.task_runs r ON r.id=i.run_id LEFT JOIN app.maintenance_runs m ON m.id=i.run_id
               WHERE i.id=$1 AND i.run_id=$2 AND i.purpose='compact' AND i.status='succeeded' AND i.usage_known=1",&c.invoke_id,&run.id)
               as Option<(String,i64,i64,i64,i64)> else{return Err(CoreError::Conflict)};
            let raw = c
                .text
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or(CoreError::Invalid)?;
            let safe = ports.visible(self, run, raw).await?;
            if matches!(c.compact_mode, CompactMode::Prepare) {
                exec!(
                    self,
                    "DELETE FROM app.conversation_handovers WHERE conversation_id=$1",
                    &run.conversation
                );
                exec!(self,"INSERT INTO app.conversation_handovers(wid,conversation_id,bot_id,first_entry,last_entry,started_at,ended_at,body,model,
                  input_tokens,output_tokens,cache_read,cache_write,duration_ms,notes_snapshot_json,gathered_at,created_at)
                  VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",
                  &run.conversation,&run.bot,&c.first_entry,&c.last_entry,c.started_at.ok_or(CoreError::Invalid)?,c.ended_at.ok_or(CoreError::Invalid)?,
                  &safe,model,input,output,read,write,number(c.duration_ms.unwrap_or_default())?,json!(c.notes_snapshot).to_string(),c.gathered_at.unwrap_or_else(now),now());
                exec!(
                    self,
                    "INSERT INTO app.runtime_handover_proof(wid,conversation_id,history_through,privacy_epoch,branch_head) VALUES(app.current_wid(),$1,$2,$3,$4)",
                    &run.conversation,
                    number(c.history_through)?,
                    epoch,
                    &c.branch_head,
                );
            }
            safe
        };
        exec!(
            self,
            "DELETE FROM app.compaction_failures WHERE runtime_id=$1 AND target=$2",
            &run.runtime,
            target
        );
        if matches!(c.compact_mode, CompactMode::Prepare) {
            return Ok(ack);
        }
        let episode = ports.activate(self, run, c, &summary).await?;
        let checkpoint = id();
        exec!(self,"INSERT INTO app.context_checkpoints(wid,id,bot_id,task_id,conversation_id,summary,first_entry,last_entry,tokens_before,created_at)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9)",&checkpoint,&run.bot,run.task.as_ref().unwrap_or(&run.id),
            &run.conversation,&summary,&c.first_entry,&c.last_entry,number(c.original_tokens.or(c.context_tokens).unwrap_or_default())?,now());
        exec!(
            self,
            "DELETE FROM app.conversation_handovers WHERE conversation_id=$1",
            &run.conversation
        );
        Ok(Message::Activated {
            summary,
            checkpoint,
            episode,
        })
    }
}
