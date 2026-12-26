use super::*;
use crate::postgres::{
    Decision,
    registration::{Registration, sealed},
};
use std::time::Duration;

#[cfg(all(test, feature = "test-support"))]
mod plans;
mod queries;

// Materialize the limited page once. An IN-subquery with row locks
// can be rescanned during deletion, defeating the 64-row page boundary.
pub(super) const DISCARD_OLD_PREVIEWS: &str = "DELETE FROM app.bot_previews
    WHERE wid=app.current_wid() AND id=ANY(ARRAY(
        SELECT id FROM app.bot_previews WHERE wid=app.current_wid()
          AND (owner_boot<$1 OR owner_boot>$1)
        ORDER BY owner_boot,id LIMIT 64 FOR UPDATE SKIP LOCKED))";

const KIND: &str = "bots.object.delete";
pub struct ObjectClaim {
    pub key: String,
    pub attempt: Attempt,
}

/// Only a completed storage observation crosses the retry boundary.
/// The reference adapter is transaction-local. Never pass the object client.
pub enum ObjectResult<'a> {
    Finished(&'a ObjectClaim, Deleted),
    Present {
        claim: &'a ObjectClaim,
        elapsed: bool,
        links: &'a Ports,
    },
}

impl sealed::Sealed for ObjectResult<'_> {}
impl Registration for ObjectResult<'_> {
    type Output = ();

    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        // Both paths lock the matching attempt and token. Completion
        // removes or replaces that token, making a lost ACK safe to replay.
        match *self {
            Self::Finished(claim, result) => tx.finish_bot_object(claim, result).await,
            Self::Present {
                claim,
                elapsed,
                links,
            } => tx.present_bot_object(links, claim, elapsed).await,
        }
    }
}

impl PgWrite {
    async fn lock_object_key(&mut self, key: &str) -> Result<()> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended(app.current_wid()::text||$1,607))",
        )
        .bind(key)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    /// The storage adapter registers keys on upload, before publishing a
    /// reference. An avatar without an object stays encrypted in PostgreSQL.
    pub async fn attach_avatar_object(&mut self, id: &str, key: &str) -> Result<()> {
        self.guard_bot_object_reference(key).await?;
        sqlx::query("INSERT INTO app.bot_avatar_objects(wid,avatar_id,object_key) VALUES(app.current_wid(),$1,$2)")
            .bind(id).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn guard_bot_object_reference(&mut self, key: &str) -> Result<()> {
        if key.is_empty() {
            return Err(CoreError::Invalid);
        }
        self.lock_object_key(key).await?;
        if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.bot_object_reservations WHERE wid=app.current_wid() AND object_key=$1) OR EXISTS(SELECT FROM app.bot_object_closures WHERE wid=app.current_wid() AND object_key=$1 AND reason='owner_closed')")
            .bind(key).fetch_one(self.connection()).await.map_err(db_error)?{return Err(CoreError::Conflict)}
        Ok(())
    }
    pub(super) async fn queue_object(
        &mut self,
        operation: Option<&str>,
        source: &str,
        key: &str,
    ) -> Result<()> {
        self.lock_object_key(key).await?;
        self.queue_locked_object(operation, source, key).await
    }

    async fn queue_imported_object(&mut self, op: &str, key: &str) -> Result<()> {
        // Recovery already holds the waiter row. Live writers take the key
        // first, so never wait for it in the opposite order.
        let acquired: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(hashtextextended(app.current_wid()::text||$1,607))",
        )
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !acquired {
            return Err(CoreError::Busy);
        }
        self.queue_locked_object(Some(op), op, key).await
    }

    // Each operation has a waiter, but only the first one owns a send.
    async fn queue_locked_object(
        &mut self,
        operation: Option<&str>,
        source: &str,
        key: &str,
    ) -> Result<()> {
        if key.is_empty() {
            return Err(CoreError::Invalid);
        }
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.bot_object_closures
            WHERE wid=app.current_wid() AND object_key=$1 AND reason='owner_closed')",
        )
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?
        {
            sqlx::query("DELETE FROM app.bot_lifecycle_objects WHERE wid=app.current_wid() AND object_key=$1")
                .bind(key).execute(self.connection()).await.map_err(db_error)?;
            return Ok(());
        }
        let token = hash(&canonical(&json!([operation, source, key])));
        let effect = EffectKey::new(KIND, &token, "objects", 0)?;
        if let Some(op) = operation {
            sqlx::query("INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key,enqueue_at)
                VALUES(app.current_wid(),$1,$2,NULL) ON CONFLICT(wid,operation_id,object_key) DO UPDATE SET enqueue_at=NULL")
                .bind(op).bind(key).execute(self.connection()).await.map_err(db_error)?;
        }
        let inserted = sqlx::query(
            "INSERT INTO app.bot_object_cleanup(wid,token,operation_id,object_key,effect_key)
            VALUES(app.current_wid(),$1,$2,$3,$4) ON CONFLICT DO NOTHING",
        )
        .bind(&token)
        .bind(operation)
        .bind(key)
        .bind(effect.as_str())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if inserted == 1 {
            self.enqueue(Effect {
                wid: self.context().wid(),
                kind: KIND.into(),
                key: effect,
                payload_ref: token,
                due_ms: now(),
            })
            .await?;
            self.notify_on_commit(SWEEP);
        }
        Ok(())
    }
    /// Only recovery needs the boot comparison. Keep it off the tick hot path.
    pub async fn discard_old_bot_previews(&mut self) -> Result<bool> {
        let boot = self.fence().owner_boot();
        let n = sqlx::query(DISCARD_OLD_PREVIEWS)
            .bind(boot)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        Ok(n == 64)
    }
    /// Returns true when a full or interrupted page needs another tick.
    pub async fn recover_bot_objects(&mut self) -> Result<bool> {
        let expired = sqlx::query(
            "DELETE FROM app.bot_previews WHERE wid=app.current_wid() AND id=ANY(ARRAY(
                SELECT id FROM app.bot_previews WHERE wid=app.current_wid() AND expires_at<=$1
                ORDER BY expires_at LIMIT 64 FOR UPDATE SKIP LOCKED))",
        )
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        // An interrupted send must be reconciled before any retry.
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Internal)?;
        let stale = sqlx::query("WITH stale AS (
            SELECT effect_key FROM app.outbox WHERE wid=app.current_wid() AND kind=$1
              AND state IN ('claimed','sending') AND (claim_epoch<>$2 OR claim_until<=clock_timestamp())
              ORDER BY claim_until LIMIT 64 FOR UPDATE SKIP LOCKED
        ) UPDATE app.outbox x SET state=CASE WHEN state='claimed' THEN 'ready' ELSE 'unknown' END,
          claim_epoch=CASE WHEN state='sending' THEN claim_epoch END,attempt_id=CASE WHEN state='sending' THEN attempt_id END,claim_until=NULL
          FROM stale WHERE x.wid=app.current_wid() AND x.effect_key=stale.effect_key")
            .bind(KIND).bind(epoch).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        // The shared evidence API may also settle an attempt outside this
        // worker. guard_effect increments attempts on entry to sending,
        // and reconciliation preserves it. A fresh ready intent (zero
        // attempts) still owns the reservation transferred by a probe.
        let released=sqlx::query("WITH proved AS (
            SELECT c.token FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
            JOIN app.bot_object_reservations r ON (r.wid,r.token)=(c.wid,c.token)
            WHERE c.wid=app.current_wid() AND x.kind=$1
              AND (x.state IN ('failed','cancelled') OR (x.state='ready' AND x.attempts>0))
            LIMIT 64 FOR UPDATE OF c,x SKIP LOCKED
        ), reset AS (
            UPDATE app.bot_object_cleanup c SET checks=0,check_at='-infinity' FROM proved p
            WHERE c.wid=app.current_wid() AND c.token=p.token
        ) DELETE FROM app.bot_object_reservations r USING proved p WHERE r.wid=app.current_wid() AND r.token=p.token")
          .bind(KIND).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        // Reconciliation may have confirmed an earlier unknown send.
        let done = sqlx::query_scalar::<_, i64>(queries::SETTLED)
            .bind(KIND)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        // enqueue_at is the durable cursor. Only lock the next waiter:
        // success clears it, a failed item moves into the future, and
        // unvisited rows stay due even when the page stops early.
        let due = now();
        for _ in 0..32 {
            if self.batch_full() {
                return Ok(true);
            }
            let Some((op, key)) = sqlx::query_as::<_, (String, String)>(
                "SELECT operation_id,object_key FROM app.bot_lifecycle_objects
                 WHERE wid=app.current_wid() AND enqueue_at<=$1
                 ORDER BY enqueue_at,operation_id,object_key LIMIT 1 FOR UPDATE SKIP LOCKED",
            )
            .bind(due)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            else {
                return Ok(released == 64 || expired == 64 || stale == 64 || done == 64);
            };
            self.begin_item().await?;
            let result = self.queue_imported_object(&op, &key).await;
            if let Err(error) = self.end_item(result).await? {
                sqlx::query("UPDATE app.bot_lifecycle_objects SET enqueue_at=$3 WHERE wid=app.current_wid() AND operation_id=$1 AND object_key=$2")
                    .bind(&op).bind(&key).bind(now()+15_000).execute(self.connection()).await.map_err(db_error)?;
                // No object key, provider payload or SQL error text in logs.
                let reason = match error {
                    CoreError::Invalid => "invalid object",
                    CoreError::Busy => "busy",
                    CoreError::Conflict => "conflict",
                    _ => "enqueue failed",
                };
                eprintln!("WARN: bots.lifecycle deferred object ({reason})");
            }
        }
        Ok(true)
    }
    pub async fn claim_bot_object(&mut self) -> Result<Option<Attempt>> {
        // A different token may refer to the same immutable object. Skip
        // that key without starving later work for other bots or avatars.
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Internal)?;
        let row = sqlx::query_as::<_, (String, Uuid, String)>(queries::CLAIM)
            .bind(KIND)
            .bind(epoch)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        row.map(|(key, attempt_id, payload_ref)| {
            Ok(Attempt {
                key: EffectKey::from_stored(&key)?,
                attempt_id,
                payload_ref,
                kind: KIND.into(),
            })
        })
        .transpose()
    }
    pub async fn start_bot_object(
        &mut self,
        links: &Ports,
        a: Attempt,
        stop: &tokio_util::sync::CancellationToken,
    ) -> Result<Option<ObjectClaim>> {
        if a.kind != KIND {
            return Err(CoreError::Invalid);
        }
        let key=sqlx::query_scalar::<_,String>("SELECT object_key FROM app.bot_object_cleanup WHERE wid=app.current_wid() AND token=$1 AND effect_key=$2 FOR UPDATE")
            .bind(&a.payload_ref).bind(a.key.as_str()).fetch_one(self.connection()).await.map_err(db_error)?;
        self.lock_object_key(&key).await?;
        let in_use=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.bot_avatar_objects WHERE wid=app.current_wid() AND object_key=$1)")
            .bind(&key).fetch_one(self.connection()).await.map_err(db_error)?;
        if in_use || !links.reserve_object(self, &key, &a.payload_ref).await? {
            let n=sqlx::query("UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=app.current_wid() AND effect_key=$1 AND state='claimed' AND attempt_id=$2")
                .bind(a.key.as_str()).bind(a.attempt_id).execute(self.connection()).await.map_err(db_error)?.rows_affected();
            if n != 1 {
                return Err(CoreError::Conflict);
            }
            self.forget_object(&a.payload_ref).await?;
            return Ok(None);
        }
        let available=sqlx::query("INSERT INTO app.bot_object_reservations(wid,object_key,token) VALUES(app.current_wid(),$1,$2)
           ON CONFLICT(wid,object_key) DO UPDATE SET token=excluded.token WHERE bot_object_reservations.token=excluded.token")
            .bind(&key).bind(&a.payload_ref).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if available != 1 {
            return Err(CoreError::Busy);
        }
        // Allow 30s for dispatch, 30s for DELETE, and another full minute
        // for late delivery. A new probe must start after that window.
        sqlx::query("UPDATE app.bot_object_cleanup SET checks=0,check_at='-infinity',
            retry_after=clock_timestamp()+interval '2 minutes' WHERE wid=app.current_wid() AND token=$1")
            .bind(&a.payload_ref).execute(self.connection()).await.map_err(db_error)?;
        // The caller rolls back this whole claim if shutdown arrived
        // during the transaction-local reference check.
        if stop.is_cancelled() {
            return Err(CoreError::Busy);
        }
        self.sending_for(&a, Duration::from_secs(45)).await?;
        Ok(Some(ObjectClaim { key, attempt: a }))
    }
    pub async fn finish_bot_object(&mut self, claim: &ObjectClaim, result: Deleted) -> Result<()> {
        let a = &claim.attempt;
        let state = sqlx::query_as::<_, (String, i32)>(
            "SELECT x.state,x.attempts FROM app.outbox x JOIN app.bot_object_cleanup c USING(wid,effect_key)
            WHERE x.wid=app.current_wid() AND x.kind=$1 AND x.effect_key=$2 AND x.attempt_id=$3
              AND x.payload_ref=$4 AND c.token=x.payload_ref AND c.object_key=$5 FOR UPDATE OF x,c",
        )
        .bind(KIND)
        .bind(a.key.as_str())
        .bind(a.attempt_id)
        .bind(&a.payload_ref)
        .bind(&claim.key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((state, attempts)) = state else {
            return Ok(());
        };
        match state.as_str() {
            "sending" if result == Deleted::NotExecuted => {
                // The common helper stops at five. For a positively unsent
                // object deletion keep its identity, with capped backoff.
                let n=sqlx::query("UPDATE app.outbox SET state='ready',claim_epoch=NULL,attempt_id=NULL,claim_until=NULL,
                    due_at=clock_timestamp()+interval '1 second'*least(3600,(1<<least(12,attempts-1)))
                    WHERE wid=app.current_wid() AND effect_key=$1 AND state='sending' AND attempt_id=$2 AND claim_epoch=$3")
                    .bind(a.key.as_str()).bind(a.attempt_id).bind(i64::try_from(self.fence().epoch()).map_err(|_|CoreError::Internal)?)
                    .execute(self.connection()).await.map_err(db_error)?.rows_affected();
                if n != 1 {
                    return Err(CoreError::StaleFence);
                }
            }
            "sending" => {
                let outcome = if result == Deleted::Confirmed {
                    Outcome::Sent("deleted")
                } else {
                    Outcome::Unknown
                };
                self.finish(a, outcome).await?;
            }
            "unknown" => {
                let (proof, decision) = match result {
                    Deleted::Unknown | Deleted::Present => return Ok(()),
                    Deleted::Confirmed => ("deleted", Decision::ConfirmedSent("deleted")),
                    Deleted::NotExecuted => (
                        "not-executed",
                        Decision::ConfirmedNotExecuted { retry: true },
                    ),
                };
                let evidence = format!("{}:{}:{proof}", a.payload_ref, a.attempt_id);
                self.reconcile(&a.key, a.attempt_id, "bots.lifecycle", &evidence, decision)
                    .await?;
            }
            _ => return Ok(()),
        }
        match result {
            Deleted::Confirmed => self.forget_object(&a.payload_ref).await?,
            Deleted::NotExecuted => {
                // A retry must repeat the reference check. Even the fifth
                // failed attempt may not keep ownership of the object key.
                sqlx::query("DELETE FROM app.bot_object_reservations WHERE wid=app.current_wid() AND token=$1")
                    .bind(&a.payload_ref).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("UPDATE app.bot_object_cleanup SET checks=0,
                    check_at=clock_timestamp()+interval '1 second'*least(3600,(1<<least(12,$2::int-1)))
                    WHERE wid=app.current_wid() AND token=$1")
                    .bind(&a.payload_ref).bind(attempts).execute(self.connection()).await.map_err(db_error)?;
            }
            Deleted::Unknown | Deleted::Present => self.notify_on_commit(SWEEP),
        }
        Ok(())
    }
    /// Mark a read-only probe due later before going offline. A crash or
    /// transport failure consumes a probe, never another DELETE.
    pub async fn claim_bot_probe(&mut self) -> Result<Option<(ObjectClaim, bool)>> {
        let row = sqlx::query_as::<_, (String, String, String, Uuid, bool)>(queries::PROBE)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        let Some((key, payload_ref, effect, attempt_id, elapsed)) = row else {
            return Ok(None);
        };
        sqlx::query("UPDATE app.bot_object_cleanup SET checks=checks+1,
            check_at=CASE WHEN checks<4 THEN clock_timestamp()+interval '15 seconds'*(1<<(2*checks)) END
            WHERE wid=app.current_wid() AND token=$1 AND checks<5")
            .bind(&payload_ref).execute(self.connection()).await.map_err(db_error)?;

        Ok(Some((
            ObjectClaim {
                key,
                attempt: Attempt {
                    key: EffectKey::from_stored(&effect)?,
                    attempt_id,
                    payload_ref,
                    kind: KIND.into(),
                },
            },
            elapsed,
        )))
    }
    /// A stop between committing the probe claim and dispatch must not
    /// consume the final probe. Never wake a replaced or settled attempt.
    pub async fn release_unstarted_bot_probe(&mut self, claim: &ObjectClaim) -> Result<()> {
        let a = &claim.attempt;
        sqlx::query(
            "UPDATE app.bot_object_cleanup c SET checks=checks-1,check_at='-infinity'
            FROM app.outbox x WHERE c.wid=app.current_wid()
              AND (x.wid,x.effect_key)=(c.wid,c.effect_key)
              AND c.token=$1 AND x.attempt_id=$2 AND x.kind=$3 AND x.state='unknown'
              AND c.checks>0 AND c.check_at IS DISTINCT FROM '-infinity'::timestamptz",
        )
        .bind(&a.payload_ref)
        .bind(a.attempt_id)
        .bind(KIND)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    /// Keep the reservation continuously through the replacement. A stale
    /// observation, including one taken before the grace period, is useless.
    pub async fn present_bot_object(
        &mut self,
        links: &Ports,
        claim: &ObjectClaim,
        elapsed: bool,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let a = &claim.attempt;
        let row=sqlx::query_scalar::<_,bool>("SELECT c.retry_after<=clock_timestamp()
            FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
            JOIN app.bot_object_reservations r ON (r.wid,r.object_key,r.token)=(c.wid,c.object_key,c.token)
            WHERE c.wid=app.current_wid() AND c.token=$1 AND c.object_key=$2 AND x.attempt_id=$3
            AND x.state='unknown' AND x.kind=$4 AND x.effect_key=$5 FOR UPDATE OF x,c")
            .bind(&a.payload_ref).bind(&claim.key).bind(a.attempt_id).bind(KIND).bind(a.key.as_str())
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(due) = row else { return Ok(()) };
        if !elapsed || !due {
            sqlx::query(
                "UPDATE app.bot_object_cleanup SET checks=0,check_at=retry_after
                WHERE wid=app.current_wid() AND token=$1",
            )
            .bind(&a.payload_ref)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            return Ok(());
        }
        self.lock_object_key(&claim.key).await?;
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.bot_avatar_objects
            WHERE wid=app.current_wid() AND object_key=$1)",
        )
        .bind(&claim.key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?
            || !links
                .reserve_object(self, &claim.key, &a.payload_ref)
                .await?
        {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO app.bot_object_closures(wid,attempt_id,object_key,effect_key,reason,actor)
            VALUES(app.current_wid(),$1,$2,$3,'still_present','bots.lifecycle')",
        )
        .bind(a.attempt_id)
        .bind(&claim.key)
        .bind(a.key.as_str())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.replace_delete_intent(&a.payload_ref).await?;
        self.notify_on_commit(SWEEP);
        Ok(())
    }
    pub async fn close_bot_object(&mut self, attempt: Uuid) -> Result<()> {
        self.lock_workflow().await?;
        let row = sqlx::query_as::<_, (String, String, String)>(queries::CLOSE)
            .bind(attempt)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        let Some((token, key, effect)) = row else {
            return if sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM app.bot_object_closures WHERE wid=app.current_wid()
                AND attempt_id=$1 AND reason='owner_closed')",
            )
            .bind(attempt)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?
            {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            };
        };
        self.lock_object_key(&key).await?;
        sqlx::query(
            "INSERT INTO app.bot_object_closures(wid,attempt_id,object_key,effect_key,reason,actor)
            VALUES(app.current_wid(),$1,$2,$3,'owner_closed','local-owner')",
        )
        .bind(attempt)
        .bind(key)
        .bind(effect)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.forget_object(&token).await
    }
    pub async fn defer_bot_check(&mut self, token: &str) -> Result<()> {
        // No outbound call yet. A failed reference lookup can safely retry.
        sqlx::query(
            "UPDATE app.bot_object_cleanup SET checks=least(8,checks+1),
            check_at=clock_timestamp()+interval '1 second'*least(3600,15*(1<<checks))
            WHERE wid=app.current_wid() AND token=$1",
        )
        .bind(token)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    /// Wake even backed-off attempts. The shared outbox forbids failed ->
    /// ready, so replace the terminal intent without erasing its evidence.
    pub async fn recheck_bot_objects(&mut self, op: Option<&str>) -> Result<u64> {
        let query = match op {
            Some(id) => sqlx::query_as(queries::RECHECK_OPERATION).bind(id),
            None => sqlx::query_as(queries::RECHECK_AVATARS),
        };
        let rows: Vec<(String, String)> =
            query.fetch_all(self.connection()).await.map_err(db_error)?;
        for (token, state) in &rows {
            if state == "failed" {
                self.replace_delete_intent(token).await?;
            } else {
                sqlx::query(
                    "UPDATE app.bot_object_cleanup SET checks=0,check_at='-infinity'
                    WHERE wid=app.current_wid() AND token=$1",
                )
                .bind(token)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
        }
        if !rows.is_empty() {
            self.notify_on_commit(SWEEP);
        }
        Ok(rows.len() as u64)
    }
    async fn replace_delete_intent(&mut self, token: &str) -> Result<()> {
        let next = hash(&canonical(&json!([KIND, token, "retry"])));
        let key = EffectKey::new(KIND, &next, "objects", 0)?;
        sqlx::query(
            "UPDATE app.bot_object_cleanup SET token=$2,effect_key=$3,checks=0,check_at='-infinity'
            WHERE wid=app.current_wid() AND token=$1",
        )
        .bind(token)
        .bind(&next)
        .bind(key.as_str())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query("UPDATE app.bot_object_reservations SET token=$2 WHERE wid=app.current_wid() AND token=$1")
            .bind(token).bind(&next).execute(self.connection()).await.map_err(db_error)?;
        self.enqueue(Effect {
            wid: self.context().wid(),
            kind: KIND.into(),
            key,
            payload_ref: next,
            due_ms: now(),
        })
        .await?;
        Ok(())
    }
    async fn forget_object(&mut self, token: &str) -> Result<()> {
        sqlx::query(
            "DELETE FROM app.bot_object_reservations WHERE wid=app.current_wid() AND token=$1",
        )
        .bind(token)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query("WITH removed AS (DELETE FROM app.bot_object_cleanup WHERE wid=app.current_wid() AND token=$1 RETURNING wid,operation_id,object_key)
            DELETE FROM app.bot_lifecycle_objects o USING removed r WHERE (o.wid,o.object_key)=(r.wid,r.object_key)")
            .bind(token).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}

impl crate::postgres::PgRead {
    pub async fn unknown_bot_objects(&mut self) -> Result<Vec<Value>> {
        sqlx::query_scalar(queries::UNKNOWN)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
}
