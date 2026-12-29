use super::*;
use crate::{
    WriteTx,
    events::{Effect, EffectKey},
    postgres::{Attempt, PgRead},
};

const KIND: &str = "device.directory";
/// The raw one-time code lives only with the issuing request. Never put it
/// into the outbox, CLI receipt or a recoverable work item.
pub struct PendingPairing {
    pub(super) code: String,
    pub(super) expires: i64,
    pub(super) key: EffectKey,
    pub(super) issuer: core_domain::access::WorkspaceContext,
    pub(super) fence: core_domain::access::WriteFence,
}
impl PendingPairing {
    pub fn expires(&self) -> i64 {
        self.expires
    }
    /// Consume the ticket only after a final, fresh authorization check.
    /// No caller can get the raw code from a stale PgRead or from a prior boot.
    pub async fn disclose(
        self,
        store: &crate::postgres::PgStore,
        ctx: &core_domain::access::WorkspaceContext,
    ) -> Result<String> {
        use crate::Store;
        store.validate(ctx, &self.fence).await?;
        self.confirmed(&mut store.read(ctx).await?)
            .await?
            .ok_or(CoreError::Busy)?;
        Ok(self.code)
    }
    pub fn fence(&self) -> &core_domain::access::WriteFence {
        &self.fence
    }
    /// A receipt is meaningful only for this issuer, attempt and exact code.
    pub async fn confirmed(&self, tx: &mut PgRead) -> Result<Option<()>> {
        let ctx = tx.context();
        if ctx.wid() != self.issuer.wid()
            || ctx.cut_epoch() != self.issuer.cut_epoch()
            || ctx.principal() != self.issuer.principal()
            || ctx.request_id() != self.issuer.request_id()
            || ctx.session() != self.issuer.session()
            || ctx.capabilities() != self.issuer.capabilities()
        {
            return Err(CoreError::Forbidden);
        }
        let wid = ctx.wid();
        if self.expires <= now_ms() {
            return Err(CoreError::Timeout);
        }
        let digest = hash(&normalize(&self.code));
        let (state, attempt, receipt): (String, Option<Uuid>, Option<String>) = sqlx::query_as(
            "SELECT o.state,o.attempt_id,o.receipt_ref FROM app.outbox o
             JOIN app.device_pair_codes c ON c.wid=o.wid AND c.digest=$3 AND c.expires_at=$4
             WHERE o.wid=$1 AND o.effect_key=$2 AND o.kind='device.directory' AND o.payload_ref=$5
               AND c.expires_at>floor(extract(epoch FROM clock_timestamp())*1000)",
        )
        .bind(wid)
        .bind(self.key.as_str())
        .bind(&digest)
        .bind(self.expires)
        .bind(PairRegistration::locator(&digest, self.expires))
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Conflict)?;
        match state.as_str() {
            "ready" | "claimed" | "sending" | "unknown" => Ok(None),
            "sent" => {
                let registration = PairRegistration {
                    digest,
                    expires: self.expires,
                    attempt: attempt.ok_or(CoreError::Conflict)?,
                };
                if receipt.as_deref()
                    != Some(registration.receipt(wid, self.key.as_str(), true).as_str())
                {
                    return Err(CoreError::Conflict);
                }
                Ok(Some(()))
            }
            _ => Err(CoreError::Busy),
        }
    }
}
impl<M: Send> PgTx<M> {
    async fn pair_registration(
        &mut self,
        locator: &str,
        attempt: Uuid,
    ) -> Result<Option<PairRegistration>> {
        // The issuer caps active codes at twenty. The outbox holds neither
        // a usable code nor its raw routing digest.
        let rows=sqlx::query_as::<_,(String,i64)>("SELECT digest,expires_at FROM app.device_pair_codes WHERE wid=$1 AND expires_at>$2 LIMIT 20")
            .bind(self.context().wid()).bind(now_ms()).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(rows
            .into_iter()
            .find(|(d, e)| PairRegistration::locator(d, *e) == locator)
            .map(|(digest, expires)| PairRegistration {
                digest,
                expires,
                attempt,
            }))
    }
    pub async fn pair_probe(
        &mut self,
        key: &EffectKey,
        attempt: Uuid,
    ) -> Result<Option<PairRegistration>> {
        let locator: String = sqlx::query_scalar(
            "SELECT payload_ref FROM app.outbox WHERE wid=$1 AND effect_key=$2
            AND attempt_id=$3 AND kind='device.directory' AND state='unknown'",
        )
        .bind(self.context().wid())
        .bind(key.as_str())
        .bind(attempt)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !locator.starts_with("pair:") {
            return Ok(None);
        }
        self.pair_registration(&locator, attempt).await
    }
}
impl PgWrite {
    /// Only a device ID or opaque pairing locator is durable here. Read the current digest
    /// just before sending so a delayed job never restores a revoked token.
    pub(super) async fn queue_directory(&mut self, device: &str) -> Result<EffectKey> {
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
        let key = self
            .enqueue(Effect {
                wid: self.context().wid(),
                kind: KIND.into(),
                key: operation_key(KIND, &id(), device)?,
                payload_ref: device.into(),
                due_ms: now_ms(),
            })
            .await?;
        self.notify_on_commit("devices.directory");
        Ok(key)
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
        if attempt.payload_ref.starts_with("pair:") {
            let registration = self
                .pair_registration(&attempt.payload_ref, attempt.attempt_id)
                .await?;
            self.sending_for(&attempt, std::time::Duration::from_secs(15))
                .await?;
            let Some(registration) = registration else {
                self.finish(&attempt, crate::postgres::Outcome::Failed)
                    .await?;
                return Ok(None);
            };
            return Ok(Some((
                attempt,
                Auxiliary::PairDirectory {
                    registration,
                    probe: false,
                },
            )));
        }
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
    pub receipt: Option<&'a str>,
}
impl sealed::Sealed for DirectoryObservation<'_> {}
impl Registration for DirectoryObservation<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let Self {
            key,
            attempt,
            applied,
            receipt,
        } = *self;
        let record = match receipt {
            Some(proof) => json!([key.as_str(), applied, proof]),
            None => json!([key.as_str(), applied]),
        };
        if !tx
            .first_delivery_result("device.directory.probe", attempt, &record)
            .await?
        {
            return Ok(());
        }
        let retry = tx.directory_can_retry(key, attempt).await?;
        let decision = if applied {
            Decision::ConfirmedSent(receipt.unwrap_or("directory"))
        } else {
            Decision::ConfirmedNotExecuted { retry }
        };
        tx.reconcile(key, attempt, "device-directory", key.as_str(), decision)
            .await?;
        tx.clear_directory_probe(key, attempt).await
    }
}
