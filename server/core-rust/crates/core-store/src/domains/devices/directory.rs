use super::*;
use crate::{
    WriteTx,
    events::{Effect, EffectKey},
    postgres::Attempt,
};

const KIND: &str = "device.directory";
impl PgWrite {
    /// Only the device ID is durable here. Read the current credential digest
    /// just before sending so a delayed job never restores a revoked token.
    pub(super) async fn queue_directory(&mut self, device: &str) -> Result<()> {
        self.enqueue(Effect {
            wid: self.context().wid(),
            kind: KIND.into(),
            key: operation_key(KIND, &id(), device)?,
            payload_ref: device.into(),
            due_ms: now_ms(),
        })
        .await?;
        self.notify_on_commit("devices.directory");
        Ok(())
    }
    pub async fn take_directory(
        &mut self,
        device: Option<&str>,
    ) -> Result<Option<(Attempt, Auxiliary)>> {
        let w = self.context().wid();
        let key:Option<String>=sqlx::query_scalar("SELECT effect_key FROM app.outbox
            WHERE wid=$1 AND kind='device.directory' AND state='ready' AND due_at<=statement_timestamp()
            AND ($2::text IS NULL OR payload_ref=$2) ORDER BY due_at,effect_key LIMIT 1 FOR UPDATE SKIP LOCKED")
            .bind(w).bind(device).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(key) = key else { return Ok(None) };
        let attempt = self.device_claim(&EffectKey::from_stored(&key)?).await?;
        let r=sqlx::query("SELECT d.version,d.name,d.session_id,d.machine_id,
          (SELECT c.access_hash FROM app.device_credentials c WHERE c.wid=d.wid AND c.device_id=d.id AND
           d.status='bound' AND c.status='active' AND c.access_expires_at>$3) AS digest
          FROM app.devices d WHERE d.wid=$1 AND d.id=$2")
          .bind(w).bind(&attempt.payload_ref).bind(now_ms()).fetch_one(self.connection()).await.map_err(db_error)?;
        let op = Auxiliary::Directory {
            device: attempt.payload_ref.clone(),
            version: r.try_get("version").map_err(db_error)?,
            name: r.try_get("name").map_err(db_error)?,
            session: r.try_get("session_id").map_err(db_error)?,
            machine: r.try_get("machine_id").map_err(db_error)?,
            digest: r.try_get("digest").map_err(db_error)?,
        };
        self.sending_for(&attempt, std::time::Duration::from_secs(15))
            .await?;
        Ok(Some((attempt, op)))
    }
}
impl<M: Send> PgTx<M> {
    pub async fn next_directory_probe(
        &mut self,
        cursor: &str,
    ) -> Result<Option<(EffectKey, Uuid)>> {
        let row=sqlx::query_as::<_,(String,Uuid)>("SELECT effect_key,attempt_id FROM app.outbox WHERE wid=$1 AND kind='device.directory' AND state='unknown' AND effect_key>$2 ORDER BY effect_key LIMIT 1")
            .bind(self.context().wid()).bind(cursor).fetch_optional(self.connection()).await.map_err(db_error)?;
        row.map(|(k, a)| Ok((EffectKey::from_stored(&k)?, a)))
            .transpose()
    }
}
