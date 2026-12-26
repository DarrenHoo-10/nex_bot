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
        let w = self.context().wid();
        // A new version from the owner resumes receipt discovery only for
        // this device. Never resend an uncertain directory mutation.
        sqlx::query(
            "DELETE FROM app.device_directory_probe p USING app.outbox o
          WHERE p.wid=$1 AND o.wid=p.wid AND o.effect_key=p.effect_key AND o.payload_ref=$2
          AND o.kind='device.directory' AND o.state='unknown' AND p.checks>=8",
        )
        .bind(w)
        .bind(device)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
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
        owner_boot: Uuid,
    ) -> Result<Option<(EffectKey, Uuid)>> {
        let row = sqlx::query_as::<_, (String, Uuid)>(
            "SELECT o.effect_key,o.attempt_id FROM app.outbox o
          LEFT JOIN app.device_directory_probe p USING(wid,effect_key)
          WHERE o.wid=$1 AND o.kind='device.directory' AND o.state='unknown' AND o.effect_key>$2
          AND (p.attempt_id IS DISTINCT FROM o.attempt_id OR p.owner_boot IS DISTINCT FROM $3
               OR (p.checks<8 AND p.next_check<=statement_timestamp()))
          ORDER BY o.effect_key LIMIT 1",
        )
        .bind(self.context().wid())
        .bind(cursor)
        .bind(owner_boot)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        row.map(|(k, a)| Ok((EffectKey::from_stored(&k)?, a)))
            .transpose()
    }
}

impl PgWrite {
    pub async fn defer_directory_probe(&mut self, key: &EffectKey, attempt: Uuid) -> Result<()> {
        let w = self.context().wid();
        let boot = self.fence().owner_boot();
        sqlx::query("INSERT INTO app.device_directory_probe AS p(wid,effect_key,attempt_id,checks,next_check,owner_boot)
          SELECT wid,effect_key,attempt_id,1,clock_timestamp()+interval '5 seconds',$4 FROM app.outbox
          WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND state='unknown' AND kind='device.directory'
          ON CONFLICT(wid,effect_key) DO UPDATE SET attempt_id=$3,owner_boot=$4,
          checks=CASE WHEN p.attempt_id=$3 AND p.owner_boot=$4 THEN least(p.checks+1,8) ELSE 1 END,
          next_check=clock_timestamp()+(1<<CASE WHEN p.attempt_id=$3 AND p.owner_boot=$4 THEN least(p.checks,7) ELSE 0 END)*interval '5 seconds'")
            .bind(w).bind(key.as_str()).bind(attempt).bind(boot).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn directory_can_retry(&mut self, key: &EffectKey, attempt: Uuid) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar("SELECT attempts<8 FROM app.outbox WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND state='unknown' AND kind='device.directory' FOR UPDATE")
            .bind(w).bind(key.as_str()).bind(attempt).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn clear_directory_probe(&mut self, key: &EffectKey, attempt: Uuid) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("DELETE FROM app.device_directory_probe WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3")
            .bind(w).bind(key.as_str()).bind(attempt).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}

use crate::postgres::{
    Decision,
    registration::{Registration, sealed},
};

pub struct DirectoryObservation<'a> {
    pub key: &'a EffectKey,
    pub attempt: Uuid,
    pub applied: bool,
}
impl sealed::Sealed for DirectoryObservation<'_> {}
impl Registration for DirectoryObservation<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let Self {
            key,
            attempt,
            applied,
        } = *self;
        if !tx
            .first_delivery_result(
                "device.directory.probe",
                attempt,
                &json!([key.as_str(), applied]),
            )
            .await?
        {
            return Ok(());
        }
        let retry = tx.directory_can_retry(key, attempt).await?;
        let decision = if applied {
            Decision::ConfirmedSent("directory")
        } else {
            Decision::ConfirmedNotExecuted { retry }
        };
        tx.reconcile(key, attempt, "device-directory", key.as_str(), decision)
            .await?;
        tx.clear_directory_probe(key, attempt).await
    }
}
