use super::*;
use crate::postgres::registration::{Registration, sealed};

/// Runtime is the same-transaction D08 repository. It must only use the
/// supplied transaction. Masking and the socket ACK stay outside the write.
pub struct DeviceReceipt<'a> {
    pub link: &'a Link,
    pub proof: &'a ReceiptProof<'a>,
    pub result: &'a PreparedDeviceResult,
    pub runtime: &'a dyn Runtime<PgWrite>,
}
impl sealed::Sealed for DeviceReceipt<'_> {}
impl Registration for DeviceReceipt<'_> {
    type Output = ReceiptStatus;
    async fn record(&self, tx: &mut PgWrite) -> Result<ReceiptStatus> {
        let proof = self.proof;
        let outcome = tx
            .accept_device_result(self.link, proof, self.result, self.runtime)
            .await?;
        if outcome == ReceiptStatus::Settled {
            return Ok(outcome);
        }
        // A lost COMMIT acknowledgement must still wake a pending caller.
        // Closed/retired operations only receive an ACK, never a settlement.
        let status=sqlx::query_scalar::<_,String>("SELECT status FROM app.device_calls WHERE wid=$1
            AND id=$2 AND device_id=$3 AND received_at IS NOT NULL AND wire_hash=$4 AND status IN ('succeeded','failed')")
            .bind(tx.context().wid()).bind(proof.id).bind(proof.device).bind(proof.wire_hash)
            .fetch_optional(tx.connection()).await.map_err(db_error)?;
        match status {
            Some(s) if (s == "failed") == proof.failed => Ok(ReceiptStatus::Settled),
            Some(_) => Err(CoreError::Conflict),
            None => Ok(ReceiptStatus::Duplicate),
        }
    }
}

pub struct DeviceUnknown<'a> {
    pub link: &'a Link,
    pub id: &'a str,
    pub runtime: &'a dyn Runtime<PgWrite>,
}
impl sealed::Sealed for DeviceUnknown<'_> {}
impl Registration for DeviceUnknown<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.guard_connection(self.link).await?;
        tx.mark_interrupted(Some(&self.link.device), Some(self.id), true, self.runtime)
            .await?;
        Ok(())
    }
}

/// The ordinary hello transaction identifies the exact upgrade being
/// confirmed. The retry must never target a concurrent replacement.
pub struct UpgradeReconnect<'a> {
    pub link: &'a Link,
    pub owner: &'a Owner,
    pub before: Value,
    pub after: Value,
}
impl sealed::Sealed for UpgradeReconnect<'_> {}
impl Registration for UpgradeReconnect<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.guard_connection(self.link).await?;
        let device = &self.link.device;
        let current = tx
            .devices(self.owner, Some(device))
            .await?
            .pop()
            .and_then(|d| d.upgrade);
        if current.as_ref() == Some(&self.after) {
            return Ok(());
        }
        if current.as_ref() != Some(&self.before)
            || self.before["requestId"] != self.after["requestId"]
        {
            return Err(CoreError::Conflict);
        }
        if self.after["phase"] == "succeeded"
            && let Some(request) = self.before["requestId"].as_str()
        {
            tx.upgrade_ack(device, request).await?;
        }
        tx.device_upgrade(device, Some(&self.after)).await
    }
}

pub struct UpgradeProgress<'a> {
    pub owner: &'a Owner,
    pub link: &'a Link,
    pub input: &'a Value,
    pub observed_ms: i64,
}
impl sealed::Sealed for UpgradeProgress<'_> {}
impl Registration for UpgradeProgress<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        use core_domain::domains::devices::upgrade_state::{active, current};
        let input = self.input;
        let device = &self.link.device;
        tx.guard_connection(self.link).await?;
        let prior = tx
            .devices(self.owner, Some(device))
            .await?
            .pop()
            .and_then(|d| d.upgrade);
        let Some(mut state) = current(prior, false) else {
            return Ok(());
        };
        if state["updatedAt"]
            .as_i64()
            .is_some_and(|at| at > self.observed_ms)
        {
            return Ok(());
        }
        let before = state.clone();
        if !active(&state)
            || (!active(input) && !matches!(input["phase"].as_str(), Some("failed" | "succeeded")))
            || input
                .get("requestId")
                .is_some_and(|id| id != &state["requestId"])
        {
            return Ok(());
        }
        if input["phase"] == "failed"
            && input["error"] == "registry_missing_on_used_install"
            && input["canRepairDefaultProfile"] == true
            && state["phase"] == "installing"
            && state["requestId"] == input["requestId"]
            && state["targetVersion"] == input["targetVersion"]
        {
            state["canRepairDefaultProfile"] = json!(true)
        }
        if let Some(id) = input["requestId"].as_str() {
            tx.upgrade_ack(device, id).await?
        }
        state["phase"] = input["phase"].clone();
        if let Some(n) = input["progress"].as_f64() {
            state["progress"] = json!((n.clamp(0., 1.) * 1000.).round() / 1000.)
        }
        if let Some(s) = input["error"].as_str() {
            state["error"] = json!(limited(s.trim(), 512))
        }
        if let Some(s) = input["output"].as_str() {
            state["output"] = json!(
                s.chars()
                    .rev()
                    .take(8192)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<String>()
            )
        }
        if before == state {
            return Ok(());
        }
        state["updatedAt"] = json!(self.observed_ms);
        tx.device_upgrade(device, Some(&state)).await
    }
}

/// Fallback for a lost disconnect commit or a failure in an unrelated
/// recovery callback. A replacement socket must never be cleared.
pub struct DeviceDisconnected<'a>(pub &'a Link);
impl sealed::Sealed for DeviceDisconnected<'_> {}
impl Registration for DeviceDisconnected<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        if tx.device_disconnect(self.0).await? {
            tx.defer_device_interrupt(&self.0.device).await?;
        }
        Ok(())
    }
}

// The D04 integration fixture uses the actual fenced transaction, tool table
// and constraints. D08 owns the production transition and reconciliation.
#[cfg(feature = "test-support")]
impl PgWrite {
    pub async fn fixture_store_tool_result(
        &mut self,
        proof: &ReceiptProof<'_>,
        masked: MaskedResult<'_>,
    ) -> Result<Settled> {
        let w = self.context().wid();
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.tool_calls WHERE wid=$1 AND id=$2 AND status <> 'ready')")
                .bind(w)
                .bind(proof.id)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
        if !exists {
            return Ok(Settled::Kept);
        }
        let stored = sqlx::query(
            "UPDATE app.tool_calls SET status=$5,result_hash=$6,result_json=$7,version=version+1
             WHERE wid=$1 AND id=$2 AND target_kind='device' AND target_id=$3 AND argument_hash=$4
               AND status IN ('executing','unknown') AND result_hash IS NULL AND retention_stage=0
               AND NOT EXISTS (SELECT FROM app.memory_forgotten_tasks f
                   WHERE f.wid=$1 AND f.task_id=tool_calls.task_id)",
        )
        .bind(w)
        .bind(proof.id)
        .bind(proof.device)
        .bind(proof.digest)
        .bind(if proof.failed { "failed" } else { "succeeded" })
        .bind(masked.digest)
        .bind(masked.json)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if stored.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(Settled::InTool)
    }
}
