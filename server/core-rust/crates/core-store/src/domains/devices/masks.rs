use super::*;
use crate::postgres::PgRead;
use core_domain::domains::vault::{Masks, Values, VaultKey};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use zeroize::Zeroizing;

const EXPIRED: &str = "结果含已失效的密钥，未保存";
type Source = (String, String, String);

/// Never serialize or debug-print the actual material sent to the device.
pub struct DeviceInjection {
    values: Vec<Zeroizing<String>>,
}

struct Item {
    stamp: String,
    values: Values,
    updated: i64,
    version: i64,
    deleted: bool,
}

impl<M: Send> PgTx<M> {
    // Include tombstones. A soft delete leaves the encrypted value intact.
    async fn referenced_items(
        &mut self,
        key: &VaultKey,
        ids: &[&str],
    ) -> Result<BTreeMap<String, Item>> {
        let rows = sqlx::query_as::<_, (String, String, i64, i64, bool)>(
            "SELECT v.id,s.ciphertext,v.updated_at,v.version,v.deleted_at IS NOT NULL
             FROM app.vault_items v JOIN app.secrets s ON s.wid=v.wid AND s.id=v.secret_ref
             WHERE v.wid=$1 AND v.id=ANY($2)",
        )
        .bind(self.context().wid())
        .bind(ids)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|(id, cipher, updated, version, deleted)| {
                let values = key.open(&id, &cipher)?;
                Ok((
                    id,
                    Item {
                        stamp: hash(&cipher),
                        values,
                        updated,
                        version,
                        deleted,
                    },
                ))
            })
            .collect()
    }
}

impl PgWrite {
    /// Same transaction as begin_device_call. The durable hint identifies
    /// the referenced ciphertext, never the plaintext or a hash of it.
    pub async fn capture_device_injection(
        &mut self,
        op: &Operation,
        key: &VaultKey,
    ) -> Result<DeviceInjection> {
        let secret = op.secret.as_ref().ok_or(CoreError::Invalid)?;
        let mut values = Vec::new();
        let mut remember = |v: &Value| -> Result<()> {
            let text = v
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(CoreError::Invalid)?;
            values.push(Zeroizing::new(text.to_owned()));
            Ok(())
        };
        if let Some(env) = secret.get("env") {
            for v in env.as_object().ok_or(CoreError::Invalid)?.values() {
                remember(v)?;
            }
        }
        if let Some(text) = secret.get("text") {
            remember(text)?;
        }
        if values.is_empty() {
            return Err(CoreError::Invalid);
        }
        let refs = device_secret_refs(&op.args);
        let ids: Vec<_> = refs.iter().map(|(id, _)| id.as_str()).collect();
        let items = self.referenced_items(key, &ids).await?;
        let mut sources = Vec::<Source>::new();
        let mut found = BTreeSet::new();
        for (id, field) in refs {
            if let Some(item) = items.get(&id)
                && let Some(value) = item.values.field(&field)
                && values.iter().any(|v| v.as_str() == value)
            {
                found.insert(value);
                sources.push((id, field, item.stamp.clone()));
            }
        }
        // If a provider injected material without a matching public reference,
        // the memory copy can still mask it. Never guess after restart.
        if values.iter().any(|v| !found.contains(v.as_str())) {
            sources.clear();
        }
        let saved = sqlx::query(
            "UPDATE app.device_dispatch SET mask_refs=$5
            WHERE wid=$1 AND id=$2 AND device_id=$3 AND argument_hash=$4 AND mask_refs='[]'::jsonb",
        )
        .bind(self.context().wid())
        .bind(&op.id)
        .bind(&op.device)
        .bind(&op.digest)
        .bind(json!(sources))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if saved.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(DeviceInjection { values })
    }
}

/// The vault snapshot and dispatch references come from one repeatable read.
struct Revision {
    wid: Uuid,
    cut: Uuid,
    epoch: i64,
    binding: Option<(String, String, String, String, bool)>,
}

pub struct DeviceMasks {
    revision: Revision,
    masks: Arc<Masks>,
    expired: bool,
    legacy: bool,
}

pub struct PreparedDeviceResult {
    revision: Revision,
    pub(super) encoded: String,
    pub(super) digest: String,
    pub(super) legacy_digest: Option<String>,
    pub(super) read_media: Option<super::read_media::PreparedReadMedia>,
}

impl PgRead {
    /// Recheck one active dispatch on a post-commit lifecycle notification.
    pub async fn device_injection_active(&mut self, link: &Link, call: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.device_calls c
             JOIN app.device_dispatch p USING(wid,id,device_id)
             WHERE c.wid=$1 AND c.id=$2 AND c.device_id=$3 AND p.connection=$4
             AND c.status IN ('running','delivered') AND c.received_at IS NULL
             AND NOT EXISTS (SELECT FROM app.bots b
                WHERE b.wid=c.wid AND b.id=c.bot_id AND b.status IN ('archived','deleted')))",
        )
        .bind(self.context().wid())
        .bind(call)
        .bind(&link.device)
        .bind(link.socket)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    #[cfg(feature = "test-support")]
    pub async fn device_masks(&mut self, key: &VaultKey) -> Result<DeviceMasks> {
        self.base_masks(key).await
    }

    async fn base_masks(&mut self, key: &VaultKey) -> Result<DeviceMasks> {
        let (epoch, masks) = self.vault_mask_snapshot(key).await?;
        Ok(DeviceMasks {
            revision: Revision {
                wid: self.context().wid(),
                cut: self.cut_id(),
                epoch,
                binding: None,
            },
            masks,
            expired: false,
            legacy: false,
        })
    }

    pub async fn device_call_masks(
        &mut self,
        key: &VaultKey,
        proof: &ReceiptProof<'_>,
        injection: Option<&DeviceInjection>,
    ) -> Result<DeviceMasks> {
        let mut plan = self.base_masks(key).await?;
        plan.revision.binding = Some((
            proof.id.into(),
            proof.device.into(),
            proof.digest.into(),
            proof.wire_hash.into(),
            proof.failed,
        ));
        let row=sqlx::query_as::<_,(i64,Option<Value>,Option<String>,bool)>(
            "SELECT c.created_at,p.mask_refs,CASE WHEN p.mask_refs IS NULL THEN t.arguments_json END,
                c.received_at IS NOT NULL AND c.wire_hash IS NULL
             FROM app.device_calls c LEFT JOIN app.device_dispatch p USING(wid,id)
             LEFT JOIN app.tool_calls t ON t.wid=c.wid AND t.id=c.id AND t.target_kind='device'
               AND t.target_id=c.device_id AND t.argument_hash=$4
             WHERE c.wid=$1 AND c.id=$2 AND c.device_id=$3")
            .bind(self.context().wid()).bind(proof.id).bind(proof.device).bind(proof.digest)
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((created, saved, args, legacy)) = row else {
            return Ok(plan);
        };
        plan.legacy = legacy;
        if let Some(injection) = injection {
            for value in &injection.values {
                Arc::make_mut(&mut plan.masks).include_injected(value);
            }
            return Ok(plan);
        }
        if saved == Some(Value::Bool(false)) {
            return Ok(plan);
        }
        let sources = if let Some(saved) = saved {
            let refs: Vec<Source> =
                serde_json::from_value(saved).map_err(|_| CoreError::Invalid)?;
            if refs.is_empty() {
                plan.expired = true;
                return Ok(plan);
            }
            refs
        } else if let Some(args) = args {
            let args: Value = serde_json::from_str(&args).map_err(|_| CoreError::Invalid)?;
            device_secret_refs(&args)
                .into_iter()
                .map(|(id, field)| (id, field, String::new()))
                .collect()
        } else {
            return Ok(plan);
        };
        if sources.is_empty() {
            return Ok(plan);
        }
        let ids: Vec<_> = sources.iter().map(|(id, _, _)| id.as_str()).collect();
        let items = self.referenced_items(key, &ids).await?;
        for (id, field, stamp) in sources {
            let Some(item) = items.get(&id) else {
                plan.expired = true;
                break;
            };
            // Legacy calls have no stamp. A first soft deletion preserves
            // the value. Later edits cannot be inferred from the new value.
            let changed = if stamp.is_empty() {
                item.updated >= created && item.version > 1 && !(item.deleted && item.version == 2)
            } else {
                stamp != item.stamp
            };
            if !changed && let Some(value) = item.values.field(&field).filter(|s| !s.is_empty()) {
                Arc::make_mut(&mut plan.masks).include_injected(value);
            } else {
                plan.expired = true;
                break;
            }
        }
        Ok(plan)
    }
}

impl DeviceMasks {
    /// Re-mask the original input on retry, keeping even the values removed
    /// since the first attempt. Never put call-specific material in the cache.
    pub fn retain_previous(&mut self, previous: &mut Option<(Arc<Masks>, bool)>) {
        if let Some((old, expired)) = previous.take() {
            self.expired |= expired;
            if !self.expired && !Arc::ptr_eq(&old, &self.masks) {
                Arc::make_mut(&mut self.masks).merge(&old);
            }
        }
        *previous = Some((self.masks.clone(), self.expired));
    }

    /// Consumed on a blocking worker after releasing the read snapshot.
    pub fn prepare(self, value: &Value) -> Result<PreparedDeviceResult> {
        self.prepare_value(value).map(|(prepared, _)| prepared)
    }

    /// Variant of [`Self::prepare`] that also returns the masked `Value` so
    /// `device.read` media preparation can inspect already-masked data without
    /// reparsing large JSON payloads.
    pub fn prepare_value(self, value: &Value) -> Result<(PreparedDeviceResult, Value)> {
        let (mut masked, count) = if self.expired {
            (Value::String(EXPIRED.into()), 0)
        } else {
            core_domain::domains::devices::computer::mask_device_value(value, &self.masks)
        };
        let legacy_digest = if self.legacy && count > 0 && masked.is_object() {
            Some(hash(&masked_device_json(&masked)?))
        } else {
            None
        };
        if count > 0
            && let Some(object) = masked.as_object_mut()
        {
            // Match the device's JSON number semantics and preserve key order.
            let prior = object.get("masked").and_then(Value::as_f64).unwrap_or(0.0);
            object.insert("masked".into(), json!(prior + count as f64));
        }
        let encoded = masked_device_json(&masked)?;
        let digest = hash(&encoded);
        Ok((
            PreparedDeviceResult {
                revision: self.revision,
                encoded,
                digest,
                legacy_digest,
                read_media: None,
            },
            masked,
        ))
    }
}

impl PreparedDeviceResult {
    pub fn set_read_media(&mut self, media: super::read_media::PreparedReadMedia) {
        self.read_media = Some(media);
    }

    pub(super) fn read_media(&self) -> Option<&super::read_media::PreparedReadMedia> {
        self.read_media.as_ref()
    }
    pub(super) fn verify(&self, tx: &PgWrite, proof: &ReceiptProof<'_>) -> Result<()> {
        if let Some((id, device, digest, wire, failed)) = &self.revision.binding
            && (id != proof.id
                || device != proof.device
                || digest != proof.digest
                || wire != proof.wire_hash
                || *failed != proof.failed)
        {
            return Err(CoreError::InputMismatch);
        }
        if self.revision.wid != tx.context().wid() || self.revision.cut != tx.cut_id() {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }

    pub(super) async fn verify_masks(&self, tx: &mut PgWrite) -> Result<()> {
        match tx.check_vault_mask_epoch(self.revision.epoch).await {
            Err(CoreError::Conflict) => Err(CoreError::Vault {
                status: 409,
                code: Some("device_masks_changed"),
                message: "密钥版本已变化，请重新核对设备结果".into(),
            }),
            outcome => outcome,
        }
    }
}
