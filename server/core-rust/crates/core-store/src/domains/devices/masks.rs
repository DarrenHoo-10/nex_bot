use super::*;
use crate::postgres::PgRead;
use core_domain::domains::vault::{Masks, VaultKey};

/// A repeatable-read view of the same active set used by D16. Individual
/// versions also change on deletion and restore. MAX(version) misses edits.
struct Revision {
    wid: Uuid,
    active: Vec<(String, i64)>,
}

pub struct DeviceMasks {
    revision: Revision,
    masks: Masks,
}

pub struct PreparedDeviceResult {
    revision: Revision,
    pub(super) masked: Value,
    pub(super) encoded: String,
    pub(super) digest: String,
}

impl<M: Send> PgTx<M> {
    async fn device_mask_versions(&mut self) -> Result<Vec<(String, i64)>> {
        sqlx::query_as(
            "SELECT id,version FROM app.vault_items
                       WHERE wid=$1 AND deleted_at IS NULL ORDER BY id",
        )
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgRead {
    pub async fn device_masks(&mut self, key: &VaultKey) -> Result<DeviceMasks> {
        Ok(DeviceMasks {
            revision: Revision {
                wid: self.context().wid(),
                active: self.device_mask_versions().await?,
            },
            masks: self.vault_masks(key).await?,
        })
    }
}

impl DeviceMasks {
    /// Consumed on a blocking worker after releasing the read snapshot.
    pub fn prepare(self, value: &Value) -> Result<PreparedDeviceResult> {
        let (masked, _) = self.masks.mask_deep(value);
        let encoded = masked_device_json(&masked)?;
        let digest = hash(&encoded);
        Ok(PreparedDeviceResult {
            revision: self.revision,
            masked,
            encoded,
            digest,
        })
    }
}

impl PreparedDeviceResult {
    pub(super) async fn verify(&self, tx: &mut PgWrite) -> Result<()> {
        if self.revision.wid != tx.context().wid() {
            return Err(CoreError::Forbidden);
        }
        // D16 edits take the same workflow lock before changing the active set.
        tx.lock_workflow().await?;
        if self.revision.active != tx.device_mask_versions().await? {
            return Err(CoreError::Vault {
                status: 409,
                code: Some("device_masks_changed"),
                message: "密钥版本已变化，请重新核对设备结果".into(),
            });
        }
        Ok(())
    }
}
