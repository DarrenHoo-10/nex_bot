//! The D04 gateway verifies the connection and the wire proof before it
//! calls these helpers. A prepared receipt never exposes the vault policy.
use super::*;
use crate::domains::runtime::registration::ReceiptSource;
use core_domain::domains::{
    devices::{ReceiptProof, device_result_json},
    vault::{Masks, VaultKey},
};

/// The whole ordered live set is the version. A max(version) or an item
/// count alone misses replacements, restores and changes on another item.
type Revision = Vec<(String, i64, String)>;

async fn revision<M: Send>(tx: &mut PgTx<M>) -> Result<Revision> {
    Ok(rows!(
        tx,
        "SELECT v.id,v.version,s.xmin::text FROM app.vault_items v
        JOIN app.secrets s ON s.wid=v.wid AND s.id=v.secret_ref
        WHERE v.wid=app.current_wid() AND v.deleted_at IS NULL ORDER BY v.id"
    ))
}

fn binding(wid: Uuid, proof: &ReceiptProof<'_>) -> String {
    hash(
        &json!([
            wid,
            proof.device,
            proof.id,
            proof.digest,
            proof.wire_hash,
            proof.failed
        ])
        .to_string(),
    )
}

/// Non-serializable and single-use. Drop PgRead before sending the plan to
/// a blocking worker. The caller retains its original raw result for refresh.
pub struct DeviceMaskPlan {
    caller: Principal,
    binding: String,
    version: Revision,
    wire: String,
    masks: Masks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum DeviceSettlement {
    /// Roll back the whole D04 transaction. For one inbound frame the
    /// gateway may reload the policy and remask the original bytes at
    /// most three times after the initial attempt. On further churn return
    /// CoreError::Busy without ACK so the device can resend the receipt.
    /// This never permits reissuing the device operation.
    RefreshPolicy,
    /// The tool ledger owns the body. Commit D04 with result_in_tool=true.
    Shared,
}

pub struct MaskedDeviceResult {
    caller: Principal,
    binding: String,
    version: Revision,
    encoded: String,
    digest: String,
}

impl DeviceMaskPlan {
    /// Only the composition root needs the D16 key. No secret or mask is
    /// copied into a job, a durable receipt or a response.
    pub async fn load(read: &mut PgRead, key: &VaultKey, proof: &ReceiptProof<'_>) -> Result<Self> {
        if proof.wire_hash.trim().is_empty()
            || proof.digest.is_empty()
            || proof.id.is_empty()
            || proof.device.is_empty()
        {
            return Err(CoreError::Invalid);
        }
        let caller = read.context().principal().clone();
        let owner = match &caller {
            Principal::User(user) if read.context().session().is_some() => Some(user.as_str()),
            Principal::Device(device) if device == proof.device => None,
            _ => return Err(CoreError::NotFound),
        };
        let permitted: bool = val!(
            read,
            "SELECT EXISTS(SELECT FROM app.tool_calls c WHERE c.id=$1 AND c.target_kind='device'
            AND c.target_id=$2 AND c.argument_hash=$3 AND c.retention_stage=0
            AND ($4::text IS NULL OR c.owner_user_id=$4)
            AND control.allowed(app.current_wid(),ARRAY['runtime'])
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=c.task_id))",
            proof.id,
            proof.device,
            proof.digest,
            owner
        );
        if !permitted {
            return Err(CoreError::NotFound);
        }
        let version = revision(read).await?;
        let masks = read.vault_masks(key).await?;
        Ok(Self {
            caller,
            binding: binding(read.context().wid(), proof),
            version,
            wire: proof.wire_hash.into(),
            masks,
        })
    }

    /// Raw JSON is needed for the D04 wire hash, including JS number rules.
    pub fn apply(self, raw_result: &str) -> Result<MaskedDeviceResult> {
        if hash(&device_result_json(raw_result)?) != self.wire {
            return Err(CoreError::InputMismatch);
        }
        let body = serde_json::from_str(raw_result).map_err(|_| CoreError::Invalid)?;
        let (masked, _) = self.masks.mask_deep(&body);
        let encoded = device_result_json(&masked.to_string())?;
        let digest = hash(&encoded);
        Ok(MaskedDeviceResult {
            caller: self.caller,
            binding: self.binding,
            version: self.version,
            encoded,
            digest,
        })
    }
}

impl MaskedDeviceResult {
    /// Required for D04's legacy duplicate check too. A false result
    /// consumes the same refresh budget as DeviceSettlement::RefreshPolicy.
    /// Never ACK a result checked against an obsolete policy.
    pub async fn current(&self, tx: &mut PgWrite, proof: &ReceiptProof<'_>) -> Result<bool> {
        tx.lock_workflow().await?;
        if &self.caller != tx.context().principal()
            || self.binding != binding(tx.context().wid(), proof)
        {
            return Err(CoreError::InputMismatch);
        }
        Ok(revision(tx).await? == self.version)
    }

    pub fn result_hash(&self) -> &str {
        &self.digest
    }

    /// Run after D04 checks its locked connection, call and review.
    pub async fn settle(
        &self,
        tx: &mut PgWrite,
        proof: &ReceiptProof<'_>,
    ) -> Result<DeviceSettlement> {
        if !self.current(tx, proof).await? {
            return Ok(DeviceSettlement::RefreshPolicy);
        }
        let op = tx.operation(proof.id).await?;
        if op.target != proof.device || op.hash != proof.digest {
            return Err(CoreError::Forbidden);
        }
        let state: Option<(String,)> = get!(
            tx,
            "SELECT status FROM app.tool_calls WHERE id=$1 AND target_kind='device'",
            proof.id
        );
        let status = state.ok_or(CoreError::NotFound)?.0;
        let outcome = if proof.failed {
            ToolOutcome::Failed
        } else {
            ToolOutcome::Succeeded
        };
        if status == "unknown" {
            let decision = tx.start_reconciliation(&op, proof.wire_hash).await?;
            tx.store_result(proof.id, outcome, &self.encoded, &self.digest, json!([]))
                .await?;
            tx.complete_reconciliation(&op, proof.wire_hash, &decision, !proof.failed)
                .await?;
        } else {
            let attempt = super::calls::device_attempt(tx, proof.id).await?;
            let digest =
                hash(&json!(["device", self.binding, self.digest, op.version]).to_string());
            if let Some(receipt) = tx
                .check_tool_receipt(&attempt, &op, &digest, ReceiptSource::Device)
                .await?
            {
                tx.store_result(proof.id, outcome, &self.encoded, &self.digest, json!([]))
                    .await?;
                tx.finish(&attempt, Outcome::Sent(proof.id)).await?;
                tx.save_tool_receipt(&attempt, &receipt, &digest, ReceiptSource::Device)
                    .await?;
            }
        }
        Ok(DeviceSettlement::Shared)
    }
}
