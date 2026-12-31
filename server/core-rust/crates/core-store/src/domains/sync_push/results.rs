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

/// The read transaction snapshots all three kinds of change together. A
/// device replacement also matching the activity is deleted, never detached.
#[derive(Default)]
pub(super) struct PriorBindings {
    pub token: Option<Uuid>,
    pub replaced: Vec<Uuid>,
    pub detached: Vec<Uuid>,
    pub detached_start: Vec<Uuid>,
    session: (String, i64),
    activity: Option<(String, i64)>,
    start: Option<(String, i64)>,
}

pub(super) fn session_key(session: &str) -> String {
    format!("apns-session:{}", hash(session))
}

// A logged-out session id is never reissued. Explicit APNs unregister, in
// contrast, only invalidates operations already in flight.
pub(super) const REVOKED: i64 = i64::MAX;

impl<M: Send> PgTx<M> {
    pub async fn push_session_revision(&mut self, session: &str) -> Result<i64> {
        let revision = self.push_revision(&session_key(session)).await?;
        if revision == REVOKED {
            return Err(CoreError::Unauthorized);
        }
        Ok(revision)
    }

    async fn push_revision(&mut self, key: &str) -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT revision FROM app.capacity_revisions WHERE wid=$1 AND budget=$2",
        )
        .bind(self.context().wid())
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .unwrap_or(0))
    }
}

impl PriorBindings {
    pub(super) async fn read<M: Send>(
        tx: &mut PgTx<M>,
        session: &str,
        c: &Client,
        r: &Settings,
    ) -> Result<Self> {
        let device = c
            .device_id
            .as_deref()
            .filter(|_| c.owner)
            .ok_or(CoreError::Forbidden)?;
        let mut prior = Self {
            session: (
                session_key(session),
                tx.push_session_revision(session).await?,
            ),
            ..Self::default()
        };
        let activity = r.activity.as_deref().map(hash);
        let start = r.start_token.as_deref().map(hash);
        // There is no UNIQUE constraint on activity_hash or start_hash in legacy imports.
        // Two first claims on different devices must not both succeed.
        if let Some(digest) = &activity {
            let key = format!("apns-activity:{digest}");
            let revision = tx.push_revision(&key).await?;
            prior.activity = Some((key, revision));
        }
        if let Some(digest) = &start {
            let key = format!("apns-start:{digest}");
            let revision = tx.push_revision(&key).await?;
            prior.start = Some((key, revision));
        }
        let rows = sqlx::query_as::<_, (Uuid, bool, bool, bool, bool, bool)>(
            "SELECT binding,
                    token_hash=$2,
                    device_id=$5 AND bundle_id=$6 AND environment=$7,
                    workspace_id=$8 AND owner_user_id=$9,
                    activity_hash IS NOT DISTINCT FROM $3 AND $3 IS NOT NULL,
                    start_hash IS NOT DISTINCT FROM $4 AND $4 IS NOT NULL
             FROM app.apns_devices WHERE wid=$1 AND
             (token_hash=$2 OR activity_hash=$3 OR start_hash=$4 OR (device_id=$5 AND bundle_id=$6 AND environment=$7))",
        )
        .bind(tx.context().wid())
        .bind(hash(&r.token))
        .bind(activity)
        .bind(start)
        .bind(device)
        .bind(&r.topic)
        .bind(&r.environment)
        .bind(&c.workspace_id)
        .bind(&c.user_id)
        .fetch_all(tx.connection()).await.map_err(db_error)?;
        for (binding, same_token, same_device, same_owner, same_activity, same_start) in rows {
            if !same_owner {
                return Err(CoreError::Forbidden);
            }
            if same_token {
                prior.token = Some(binding);
            } else if same_device {
                prior.replaced.push(binding);
            } else {
                if same_activity {
                    prior.detached.push(binding);
                }
                if same_start {
                    prior.detached_start.push(binding);
                }
            }
        }
        Ok(prior)
    }

    pub(super) async fn advance(&self, tx: &mut PgWrite) -> Result<()> {
        for (key, expected) in std::iter::once(&self.session)
            .chain(&self.activity)
            .chain(&self.start)
        {
            let result = if *expected == 0 {
                sqlx::query(
                    "INSERT INTO app.capacity_revisions(wid,budget,revision)
                             VALUES ($1,$2,1) ON CONFLICT (wid,budget) DO NOTHING",
                )
                .bind(tx.context().wid())
                .bind(key)
                .execute(tx.connection())
                .await
            } else {
                sqlx::query(
                    "UPDATE app.capacity_revisions SET revision=revision+1
                             WHERE wid=$1 AND budget=$2 AND revision=$3",
                )
                .bind(tx.context().wid())
                .bind(key)
                .bind(expected)
                .execute(tx.connection())
                .await
            };
            if result.map_err(db_error)?.rows_affected() != 1 {
                return Err(CoreError::Conflict);
            }
        }
        Ok(())
    }
}

/// Capture the expected rows before transferring ownership. Database retries
/// always use this same snapshot, even if the first COMMIT lost its reply.
pub struct PushBindingResult<'a> {
    session: &'a str,
    client: &'a Client,
    settings: &'a Settings,
    cipher: &'a WorkspaceCipher,
    version: Uuid,
    prior: PriorBindings,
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
        Ok(Self {
            session,
            client,
            settings,
            cipher,
            version,
            prior: PriorBindings::read(tx, session, client, settings).await?,
        })
    }

    pub fn session_revision(&self) -> i64 {
        self.prior.session.1
    }
}
impl sealed::Sealed for PushBindingResult<'_> {}
impl Registration for PushBindingResult<'_> {
    type Output = ();
    // A successful device registration must already have a visible cursor.
    // Ordinary provider delivery receipts can use the batched publisher.
    const IMMEDIATE_SYNC: bool = true;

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
            r.start_token.as_deref().map(hash),
            r.topic,
            r.environment,
            r.cli,
            r.reply,
            r.muted,
            r.all,
            r.alerts,
            r.live_bot,
            r.live_cli,
            r.appearance,
            r.rules,
            r.features
        ]);
        if !tx
            .first_delivery_result("push.binding", self.version, &input)
            .await?
        {
            return Ok(());
        }
        tx.apply_push(self.session, c, r, self.cipher, self.version, &self.prior)
            .await?;
        if r.activity.is_some() || r.start_token.is_some() {
            tx.notify_push_activity();
        }
        Ok(())
    }
}
