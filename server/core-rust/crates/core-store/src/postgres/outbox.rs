use super::{PgWrite, db_error, number};
use crate::events::{EffectKey, RequestHash};
use core_domain::{CoreError, Result};
use uuid::Uuid;

pub struct Attempt {
    pub key: EffectKey,
    pub attempt_id: Uuid,
    pub kind: String,
    pub payload_ref: String,
}
pub enum Outcome<'a> {
    Sent(&'a str),
    Failed,
    Unknown,
    /// The peer explicitly confirmed that nothing ran. Never infer from timeout.
    RetryNotExecuted,
}
pub enum Decision<'a> {
    ConfirmedSent(&'a str),
    ConfirmedNotExecuted { retry: bool },
}

impl PgWrite {
    /// Reserve inbound external deliveries in the business transaction.
    /// Replay returns the original receipt even if the ACK was lost.
    pub async fn accept_delivery(
        &mut self,
        source: &str,
        event_key: &str,
        hash: RequestHash,
        receipt_id: &str,
    ) -> Result<Option<String>> {
        let wid = self.context.wid();
        let inserted = sqlx::query(
            "INSERT INTO app.inbound_receipt(wid,source,event_key,request_hash,receipt_id)
            VALUES($1,$2,$3,$4,$5) ON CONFLICT(wid,source,event_key) DO NOTHING",
        )
        .bind(wid)
        .bind(source)
        .bind(event_key)
        .bind(hash.bytes().as_slice())
        .bind(receipt_id)
        .execute(&mut *self.sql)
        .await
        .map_err(db_error)?
        .rows_affected();
        if inserted == 1 {
            return Ok(None);
        }
        let original: Option<String> = sqlx::query_scalar(
            "SELECT receipt_id FROM app.inbound_receipt
            WHERE wid=$1 AND source=$2 AND event_key=$3 AND request_hash=$4",
        )
        .bind(wid)
        .bind(source)
        .bind(event_key)
        .bind(hash.bytes().as_slice())
        .fetch_optional(&mut *self.sql)
        .await
        .map_err(db_error)?;
        original.map(Some).ok_or(CoreError::InputMismatch)
    }

    pub async fn recover_effects(&mut self) -> Result<u64> {
        let epoch = number(self.fence().epoch())?;
        recover(&mut self.sql, self.context.wid(), epoch).await
    }
}

pub(super) async fn recover(sql: &mut sqlx::PgConnection, wid: Uuid, epoch: i64) -> Result<u64> {
    Ok(sqlx::query("UPDATE app.outbox SET
                state=CASE state WHEN 'sending' THEN 'unknown' ELSE 'ready' END,
                attempt_id=CASE WHEN state='sending' THEN attempt_id END,
                claim_epoch=CASE WHEN state='sending' THEN claim_epoch END,claim_until=NULL
             WHERE wid=$1 AND state IN ('claimed','sending') AND (claim_epoch<>$2 OR claim_until<=clock_timestamp())").bind(wid).bind(epoch).execute(sql).await.map_err(db_error)?.rows_affected())
}

impl PgWrite {
    pub async fn claim_due(&mut self, kind: &str, limit: u16) -> Result<Vec<Attempt>> {
        let epoch = number(self.fence().epoch())?;
        let rows=sqlx::query_as::<_,(String,Uuid,String,String)>("WITH due AS (
            SELECT wid,effect_key FROM app.outbox WHERE wid=$1 AND state='ready' AND kind=$2 AND due_at<=clock_timestamp()
            ORDER BY due_at,effect_key LIMIT $3 FOR UPDATE SKIP LOCKED)
            UPDATE app.outbox o SET state='claimed',attempt_id=gen_random_uuid(),claim_epoch=$4,
              claim_until=clock_timestamp()+interval '15 seconds' FROM due
            WHERE o.wid=due.wid AND o.effect_key=due.effect_key RETURNING o.effect_key,o.attempt_id,o.kind,o.payload_ref")
            .bind(self.context.wid()).bind(kind).bind(i64::from(limit)).bind(epoch)
            .fetch_all(&mut *self.sql).await.map_err(db_error)?;
        rows.into_iter()
            .map(|(key, attempt_id, kind, payload_ref)| {
                Ok(Attempt {
                    key: EffectKey::from_stored(&key)?,
                    attempt_id,
                    kind,
                    payload_ref,
                })
            })
            .collect()
    }

    /// Commit this transition before opening the external connection.
    pub async fn sending(&mut self, attempt: &Attempt) -> Result<()> {
        self.sending_for(attempt, std::time::Duration::from_secs(120))
            .await
    }

    pub async fn sending_for(
        &mut self,
        attempt: &Attempt,
        lease: std::time::Duration,
    ) -> Result<()> {
        let ms = i64::try_from(lease.as_millis()).map_err(|_| CoreError::Invalid)?;
        if !(1..=86_400_000).contains(&ms) {
            return Err(CoreError::Invalid);
        }
        let count = sqlx::query(
            "UPDATE app.outbox SET state='sending', attempts=attempts+1,
            claim_until=clock_timestamp()+$5::bigint*interval '1 millisecond'
            WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND claim_epoch=$4
              AND state='claimed' AND claim_until>clock_timestamp()",
        )
        .bind(self.context.wid())
        .bind(attempt.key.as_str())
        .bind(attempt.attempt_id)
        .bind(number(self.fence().epoch())?)
        .bind(ms)
        .execute(&mut *self.sql)
        .await
        .map_err(db_error)?
        .rows_affected();
        if count == 1 {
            Ok(())
        } else {
            Err(CoreError::StaleFence)
        }
    }

    /// A late reply is valid until recovery actually fences this attempt.
    pub async fn finish(&mut self, attempt: &Attempt, outcome: Outcome<'_>) -> Result<()> {
        let (next, reference) = match outcome {
            Outcome::Sent(id) => ("sent", Some(id)),
            Outcome::Unknown => ("unknown", None),
            Outcome::Failed => ("failed", None),
            Outcome::RetryNotExecuted => ("ready", None),
        };
        let count=sqlx::query("UPDATE app.outbox SET
            state=CASE WHEN $5='ready' AND attempts>=5 THEN 'failed' ELSE $5 END,receipt_ref=$6,
            due_at=CASE WHEN $5='ready' AND attempts<5 THEN clock_timestamp()+(1<<(attempts-1))*interval '1 second' ELSE due_at END,
            claim_epoch=CASE WHEN $5<>'ready' OR attempts>=5 THEN claim_epoch END,
            attempt_id=CASE WHEN $5<>'ready' OR attempts>=5 THEN attempt_id END,claim_until=NULL
            WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND claim_epoch=$4 AND state='sending'")
            .bind(self.context.wid()).bind(attempt.key.as_str()).bind(attempt.attempt_id).bind(number(self.fence().epoch())?)
            .bind(next).bind(reference).execute(&mut *self.sql).await.map_err(db_error)?.rows_affected();
        if count == 1 {
            Ok(())
        } else {
            Err(CoreError::StaleFence)
        }
    }

    pub async fn unknown_attempt(&mut self, key: &EffectKey) -> Result<Option<Uuid>> {
        sqlx::query_scalar(
            "SELECT attempt_id FROM app.outbox WHERE wid=$1 AND effect_key=$2 AND state='unknown'",
        )
        .bind(self.context.wid())
        .bind(key.as_str())
        .fetch_optional(&mut *self.sql)
        .await
        .map_err(db_error)
    }

    /// No decision is possible without evidence. Callers with inconclusive
    /// checks leave the original unknown row untouched.
    pub async fn reconcile(
        &mut self,
        key: &EffectKey,
        attempt: Uuid,
        actor: &str,
        evidence_ref: &str,
        decision: Decision<'_>,
    ) -> Result<()> {
        if actor.trim().is_empty() || evidence_ref.trim().is_empty() {
            return Err(CoreError::Invalid);
        }
        let (state, receipt) = match decision {
            Decision::ConfirmedSent(id) if id.trim().is_empty() => return Err(CoreError::Invalid),
            Decision::ConfirmedSent(id) => ("sent", Some(id)),
            Decision::ConfirmedNotExecuted { retry } => {
                (if retry { "ready" } else { "failed" }, None)
            }
        };
        sqlx::query("SELECT control.reconcile_effect($1,$2,$3,$4,$5,$6)")
            .bind(key.as_str())
            .bind(attempt)
            .bind(actor)
            .bind(evidence_ref)
            .bind(state)
            .bind(receipt)
            .execute(&mut *self.sql)
            .await
            .map_err(db_error)?;
        Ok(())
    }
}
