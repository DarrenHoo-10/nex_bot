//! D03 delivery receipts. Reserve each result and apply its business
//! changes in one transaction, including outcomes that clear attempt_id.
use super::*;
use crate::{
    events::RequestHash,
    postgres::{
        Attempt, Outcome, PgRead,
        registration::{Registration, sealed},
    },
};
use core_domain::{
    CoreError,
    domains::sync_push::{Client, ProviderResult, Registration as Settings},
    legacy_crypto::WorkspaceCipher,
    legacy_digest::hash,
};
use core_wire::domains::sync_push::PushRef;

impl PgWrite {
    /// Shared by delivery queues. The receipt survives a move back to ready
    /// and distinguishes an observation from the initial transport result.
    pub(in crate::domains) async fn first_delivery_result(
        &mut self,
        source: &str,
        id: Uuid,
        input: &serde_json::Value,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        let key = id.to_string();
        let digest = RequestHash::of(&serde_json::to_vec(input).map_err(|_| CoreError::Invalid)?);
        Ok(self
            .accept_delivery(source, &key, digest, &format!("{source}:{id}"))
            .await?
            .is_none())
    }

    pub(in crate::domains) async fn first_attempt_result(
        &mut self,
        a: &Attempt,
        observation: bool,
        result: serde_json::Value,
    ) -> Result<bool> {
        let source = if observation {
            "delivery.probe"
        } else {
            "delivery.result"
        };
        let input = serde_json::json!([a.key.as_str(), a.kind, a.payload_ref, result]);
        if !self
            .first_delivery_result(source, a.attempt_id, &input)
            .await?
        {
            return Ok(false);
        }
        // Probe results may reconcile an older writer. Only the exact live
        // attempt from this epoch can register a direct transport outcome.
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Invalid)?;
        sqlx::query("SELECT 1 FROM app.outbox WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3
           AND kind=$4 AND payload_ref=$5 AND (($6 AND state='unknown') OR (NOT $6 AND state='sending' AND claim_epoch=$7)) FOR UPDATE")
            .bind(self.context().wid()).bind(a.key.as_str()).bind(a.attempt_id).bind(&a.kind).bind(&a.payload_ref)
            .bind(observation).bind(epoch).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::StaleFence)?;
        Ok(true)
    }
}

pub struct PushResult<'a>(pub &'a Attempt, pub ProviderResult);
impl sealed::Sealed for PushResult<'_> {}
impl Registration for PushResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let a = self.0;
        if a.kind != "push" {
            return Err(CoreError::Invalid);
        }
        let p: PushRef = serde_json::from_str(&a.payload_ref).map_err(|_| CoreError::Invalid)?;
        use ProviderResult::*;
        let (tag, outcome, status) = match self.1 {
            Accepted => ("accepted", Outcome::Sent("accepted"), Some(200)),
            Gone => ("gone", Outcome::Failed, Some(410)),
            Rejected(code) => ("rejected", Outcome::Failed, Some(code)),
            NotExecuted => ("not-executed", Outcome::RetryNotExecuted, None),
            Unknown => ("unknown", Outcome::Unknown, None),
        };
        if tx
            .first_attempt_result(a, false, serde_json::json!([tag, status]))
            .await?
        {
            tx.finish(a, outcome).await?;
            if let Some(status) = status {
                tx.push_result(&p, status).await?;
            }
        }
        Ok(())
    }
}

/// Snapshot the affected bindings before the remote ownership transfer.
/// A delayed registration must not restore an unregistered or newer token.
pub struct PushBindingResult<'a> {
    session: &'a str,
    client: &'a Client,
    settings: &'a Settings,
    cipher: &'a WorkspaceCipher,
    version: Uuid,
    prior: Vec<Uuid>,
}
impl<'a> PushBindingResult<'a> {
    pub async fn prepare(
        tx: &mut PgRead,
        session: &'a str,
        client: &'a Client,
        settings: &'a Settings,
        cipher: &'a WorkspaceCipher,
        version: Uuid,
    ) -> Result<Self> {
        let mut record = Self {
            session,
            client,
            settings,
            cipher,
            version,
            prior: vec![],
        };
        record.prior = record.bindings(tx).await?;
        Ok(record)
    }
    async fn bindings<M: Send>(&self, tx: &mut PgTx<M>) -> Result<Vec<Uuid>> {
        let r = self.settings;
        sqlx::query_scalar("SELECT binding FROM app.apns_devices WHERE wid=$1 AND
            (token_hash=$2 OR activity_hash=$3 OR (device_id=$4 AND bundle_id=$5 AND environment=$6)) ORDER BY binding")
            .bind(tx.context().wid()).bind(hash(&r.token)).bind(r.activity.as_deref().map(hash))
            .bind(&self.client.device_id).bind(&r.topic).bind(&r.environment)
            .fetch_all(tx.connection()).await.map_err(db_error)
    }
}
impl sealed::Sealed for PushBindingResult<'_> {}
impl Registration for PushBindingResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let c = self.client;
        let r = self.settings;
        let input = serde_json::json!([
            self.session,
            c.workspace_id,
            c.user_id,
            c.device_id,
            c.owner,
            hash(&r.token),
            r.activity.as_deref().map(hash),
            r.topic,
            r.environment,
            r.cli,
            r.reply,
            r.muted,
            r.all,
            r.alerts,
            r.live_bot,
            r.live_cli,
            r.appearance
        ]);
        if !tx
            .first_delivery_result("push.binding", self.version, &input)
            .await?
        {
            return Ok(());
        }
        if self.bindings(tx).await? != self.prior {
            return Err(CoreError::Conflict);
        }
        tx.register_push(self.session, c, r, self.cipher, self.version)
            .await?;
        if r.activity.is_some() {
            tx.notify_push_activity();
        }
        Ok(())
    }
}
