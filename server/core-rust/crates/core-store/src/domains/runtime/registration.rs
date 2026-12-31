//! Dispatch, model permits and recovery must never run in a receipt retry.
//! Checkpoints can retry a rolled-back write only, never a COMMIT error.
use super::*;
use crate::postgres::registration::{Registration, sealed};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReceiptSource {
    Worker,
    Device,
}

pub struct ToolReceipt<'a> {
    pub attempt: &'a Attempt,
    pub operation: &'a Operation,
    pub result: &'a Dispatch,
    pub mask: &'a dyn ToolResultMask<PgWrite>,
}

impl sealed::Sealed for ToolReceipt<'_> {}
impl Registration for ToolReceipt<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.record_tool(self.attempt, self.operation, self.result, self.mask)
            .await
    }
}

/// Preserve the exact (pre-mask) digest and request across a failed write.
/// Keep the serialized preimage for a possible retry instead of cloning the
/// event tree on every successful checkpoint. Never persist or log this text.
pub struct CheckpointRegistration<'a> {
    run: &'a Run,
    key: &'a str,
    original: zeroize::Zeroizing<String>,
    digest: String,
    first: Option<Box<Snapshot>>,
    base: Option<String>,
}

impl<'a> CheckpointRegistration<'a> {
    pub fn new(run: &'a Run, key: &'a str, snapshot: Box<Snapshot>) -> Result<Self> {
        let original = serde_json::to_string(&snapshot).map_err(|_| CoreError::Invalid)?;
        Ok(Self {
            run,
            key,
            digest: hash(&original),
            original: zeroize::Zeroizing::new(original),
            first: Some(snapshot),
            base: None,
        })
    }

    // Deliberately not a Registration: that API can replay a lost COMMIT.
    pub async fn record(&mut self, tx: &mut PgWrite, ports: &Ports) -> Result<i64> {
        let mut delta = match self.first.take() {
            Some(delta) => delta,
            None => serde_json::from_str(&self.original).map_err(|_| CoreError::Invalid)?,
        };
        tx.record_checkpoint(
            self.run,
            self.key,
            &mut delta,
            ports,
            &self.digest,
            &mut self.base,
        )
        .await
    }
}

pub struct UsageReceipt<'a> {
    pub run: &'a Run,
    pub usage: &'a Usage,
}

impl sealed::Sealed for UsageReceipt<'_> {}
impl Registration for UsageReceipt<'_> {
    type Output = i64;
    async fn record(&self, tx: &mut PgWrite) -> Result<i64> {
        tx.record_usage(self.run, self.usage).await
    }
}

impl PgWrite {
    pub(super) async fn record_tool(
        &mut self,
        attempt: &Attempt,
        op: &Operation,
        result: &Dispatch,
        mask: &dyn ToolResultMask<PgWrite>,
    ) -> Result<()> {
        if attempt.kind != TOOLS
            || attempt.payload_ref != op.call_id
            || matches!(result, Dispatch::Delivered(value) if value.call_id!=op.call_id)
        {
            return Err(CoreError::Conflict);
        }
        // D04 can have settled a large result before this worker returns.
        // Compute a worker digest only if it is needed for its own receipt.
        let digest = || {
            // Compare the full observation, even when different raw results
            // would be redacted to the same public text. Persist only a digest.
            let observation = match result {
                Dispatch::Delivered(value) => json!(["delivered", value]),
                Dispatch::NotExecuted => json!(["not_executed"]),
                Dispatch::Unknown => json!(["unknown"]),
            };
            hash(
                &json!([
                    attempt.key.as_str(),
                    op.call_id,
                    op.version,
                    op.hash,
                    op.args,
                    observation
                ])
                .to_string(),
            )
        };
        if let Some((run, through, digest)) = self.check_tool_receipt(attempt, op, digest).await? {
            self.write_tool_outcome(attempt, op, &run, result, mask)
                .await?;
            self.save_tool_receipt(attempt, &run, through, &digest, ReceiptSource::Worker)
                .await?;
        }
        Ok(())
    }

    async fn check_tool_receipt(
        &mut self,
        attempt: &Attempt,
        op: &Operation,
        digest: impl FnOnce() -> String,
    ) -> Result<Option<(String, i64, String)>> {
        // An explicit NotExecuted may have returned the outbox to ready
        // and cleared its attempt. In that state allow only a proven replay.
        // Read the proof and its ledger state from one snapshot. A concurrent
        // device settlement must not look like a mismatched worker replay.
        type Saved = (String, bool, bool, Option<String>, Option<bool>);
        let (run,sending,device_settled,saved,from_device): Saved=get!(self,"SELECT c.delivery_run,o.state='sending',
          c.target_kind='device' AND c.status IN ('succeeded','failed') AND o.state='sent'
            AND o.receipt_ref IS NOT DISTINCT FROM c.id AND c.version-1=$10 AND c.arguments_json::jsonb=$11,
          r.digest,r.device_receipt
          FROM app.tool_calls c JOIN app.outbox o ON o.effect_key=c.effect_key
          LEFT JOIN app.runtime_receipt r ON r.run_id=c.delivery_run AND r.kind='tool' AND r.request_id=$12
          WHERE c.id=$1 AND c.task_id=$2 AND c.argument_hash=$3 AND c.tool_name=$4 AND c.target_id=$5
            AND o.effect_key=$6 AND o.kind=$7 AND o.payload_ref=c.id AND c.delivery_run IS NOT NULL
            AND ((o.attempt_id=$8 AND o.claim_epoch=$9) OR (o.state='ready' AND o.attempt_id IS NULL))",
          &op.call_id,&op.task,&op.hash,&op.action,&op.target,attempt.key.as_str(),TOOLS,
          attempt.attempt_id,number(self.fence().epoch())?,op.version,json!(op.args),attempt.attempt_id.to_string())
          .ok_or(CoreError::StaleFence)?;
        if let Some(saved) = saved {
            let from_device = from_device.ok_or(CoreError::Internal)?;
            // D04 has already persisted and acknowledged this attempt. The
            // worker's later transport outcome (including timeout) adds no fact.
            if from_device && device_settled {
                return Ok(None);
            }
            return if !from_device && saved == digest() {
                Ok(None)
            } else {
                Err(CoreError::InputMismatch)
            };
        }
        if !sending {
            return Err(CoreError::StaleFence);
        }
        let (through,): (i64,) = get!(
            self,
            "SELECT l.through FROM app.tool_calls c JOIN app.tasks t ON t.id=c.task_id
            JOIN app.run_lease l ON l.task_id=t.id AND l.generation=t.run_generation
            WHERE c.id=$1 AND c.version=$2 AND c.status='executing' AND t.status='running'
            AND l.owner_epoch=$3 AND l.run_id=$4 AND c.arguments_json::jsonb=$5
            AND c.delivery_run=l.run_id AND c.retention_stage=0 AND t.ended_at IS NULL
            AND l.deadline_ms>$6 AND l.conversation_id=c.conversation_id AND l.runtime_id=c.runtime_session_id
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=c.task_id)",
            &op.call_id,
            op.version,
            number(self.fence().epoch())?,
            &run,
            json!(op.args),
            now()
        )
        .ok_or(CoreError::StaleFence)?;
        Ok(Some((run, through, digest())))
    }

    pub(super) async fn save_tool_receipt(
        &mut self,
        attempt: &Attempt,
        run: &str,
        through: i64,
        digest: &str,
        source: ReceiptSource,
    ) -> Result<()> {
        self.audit_run(
            "tool.receipt",
            "tool_call",
            &attempt.payload_ref,
            json!({"attempt":attempt.attempt_id}),
        )
        .await?;
        exec!(
            self,
            "INSERT INTO app.runtime_receipt(wid,run_id,request_id,through,digest,kind,device_receipt)
              VALUES(app.current_wid(),$1,$2,$3,$4,'tool',$5)",
            run,
            attempt.attempt_id.to_string(),
            through,
            digest,
            source == ReceiptSource::Device
        );
        self.notify_on_commit("runtime.result");
        Ok(())
    }

    pub(super) async fn record_usage(&mut self, run: &Run, u: &Usage) -> Result<i64> {
        let through = self.assert_run(run).await?;
        let digest = hash(&serde_json::to_string(u).map_err(|_| CoreError::Invalid)?);
        let prior: Option<(String, i64)> = get!(
            self,
            "SELECT digest,through FROM app.runtime_receipt
            WHERE run_id=$1 AND kind='usage' AND request_id=$2",
            &run.id,
            &u.invoke_id
        );
        if let Some((saved, original)) = prior {
            return if digest == saved {
                Ok(original)
            } else {
                Err(CoreError::InputMismatch)
            };
        }
        let status = match u.status {
            ModelStatus::Succeeded => "succeeded",
            ModelStatus::Failed => "failed",
            ModelStatus::Cancelled => "cancelled",
        };
        let first_valid_text_ms = u
            .first_valid_text_ms
            .map(number)
            .transpose()?
            .map(|v| v.clamp(0, 600_000));
        let context_prep_ms = u
            .context_prep_ms
            .map(number)
            .transpose()?
            .map(|v| v.clamp(0, 600_000));
        let purpose_str = if u.purpose == Purpose::Answer {
            "answer"
        } else {
            "compact"
        };
        if exec!(self,"WITH settled AS (UPDATE app.model_invocations
          SET input_tokens=$3,output_tokens=$4,cache_read=$5,cache_write=$6,status=$7,usage_known=1,finished_at=$8,
              first_valid_text_ms=$12,context_prep_ms=$13
          WHERE run_id=$1 AND id=$2 AND purpose=$9 AND status='in_flight' RETURNING wid,run_id,id)
          INSERT INTO app.runtime_receipt(wid,run_id,request_id,through,digest,kind)
          SELECT wid,run_id,id,$10,$11,'usage' FROM settled",
          &run.id,&u.invoke_id,number(u.input_tokens)?,number(u.output_tokens)?,number(u.cache_read)?,number(u.cache_write)?,
          status,now(),purpose_str,through,digest,first_valid_text_ms,context_prep_ms)!=1{
            return Err(CoreError::Conflict)
        }
        // Record staged context preparation & model first-valid-text latency once per answer run.
        if u.purpose == Purpose::Answer
            && run.task.is_some()
            && (context_prep_ms.is_some() || first_valid_text_ms.is_some())
        {
            exec!(
                self,
                "UPDATE app.task_runs
                 SET context_ms = coalesce(context_ms, $2),
                     model_first_text_ms = coalesce(model_first_text_ms, $3)
                 WHERE id=$1 AND (context_ms IS NULL OR model_first_text_ms IS NULL)",
                &run.id,
                context_prep_ms,
                first_valid_text_ms
            );
        }
        Ok(through)
    }
}
