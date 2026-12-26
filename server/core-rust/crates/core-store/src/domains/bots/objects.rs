use super::*;
use crate::postgres::Decision;
use std::time::Duration;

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
        if key.is_empty() {
            return Err(CoreError::Invalid);
        }
        // Each operation has a waiter, but only the first one owns a send.
        self.lock_object_key(key).await?;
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
    /// Returns true when a full page warrants an immediate follow-up.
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
        let done = sqlx::query_scalar::<_, i64>("WITH settled AS (
              SELECT c.token FROM app.bot_object_cleanup c JOIN app.outbox x ON (c.wid,c.effect_key)=(x.wid,x.effect_key)
              WHERE c.wid=app.current_wid() AND x.state IN ('sent','cancelled') LIMIT 64 FOR UPDATE OF c SKIP LOCKED
            ), removed AS (
              DELETE FROM app.bot_object_cleanup c USING settled s WHERE c.wid=app.current_wid() AND c.token=s.token
              RETURNING c.wid,c.token,c.operation_id,c.object_key
            ), released AS (
              DELETE FROM app.bot_object_reservations v USING removed r WHERE (v.wid,v.token)=(r.wid,r.token)
            ), forgotten AS (
              DELETE FROM app.bot_lifecycle_objects o USING removed r
              WHERE (o.wid,o.object_key)=(r.wid,r.object_key)
            ) SELECT count(*) FROM removed")
            .fetch_one(self.connection()).await.map_err(db_error)?;
        // Isolate individual imported keys, including database errors during enqueue.
        let todo = sqlx::query_as::<_, (String, String)>(
            "SELECT operation_id,object_key FROM app.bot_lifecycle_objects
          WHERE wid=app.current_wid() AND enqueue_at<=$1 ORDER BY enqueue_at,operation_id,object_key
          LIMIT 32 FOR UPDATE SKIP LOCKED",
        )
        .bind(now())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let more = released == 64 || expired == 64 || stale == 64 || done == 64 || todo.len() == 32;
        for (op, key) in todo {
            sqlx::query("SAVEPOINT queue_bot_object")
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            if let Err(error) = self.queue_object(Some(&op), &op, &key).await {
                if error == CoreError::StaleFence {
                    return Err(error);
                }
                sqlx::query("ROLLBACK TO SAVEPOINT queue_bot_object")
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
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
            sqlx::query("RELEASE SAVEPOINT queue_bot_object")
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        Ok(more)
    }
    pub async fn claim_bot_object(&mut self) -> Result<Option<Attempt>> {
        // A different token may refer to the same immutable object. Skip
        // that key without starving later work for other bots or avatars.
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Internal)?;
        let row=sqlx::query_as::<_, (String,Uuid,String)>("WITH due AS (
            SELECT x.wid,x.effect_key FROM app.outbox x JOIN app.bot_object_cleanup c USING(wid,effect_key)
            WHERE x.wid=app.current_wid() AND x.kind=$1 AND x.state='ready' AND (x.due_at<=clock_timestamp() OR c.check_at='-infinity')
              AND c.check_at<=clock_timestamp() AND NOT EXISTS (
                SELECT FROM app.bot_object_reservations r WHERE r.wid=c.wid AND r.object_key=c.object_key AND r.token<>c.token)
            ORDER BY x.due_at,x.effect_key LIMIT 1 FOR UPDATE OF x SKIP LOCKED)
            UPDATE app.outbox x SET state='claimed',attempt_id=gen_random_uuid(),claim_epoch=$2,
                claim_until=clock_timestamp()+interval '15 seconds'
            FROM due WHERE (x.wid,x.effect_key)=(due.wid,due.effect_key)
            RETURNING x.effect_key,x.attempt_id,x.payload_ref")
            .bind(KIND).bind(epoch).fetch_optional(self.connection()).await.map_err(db_error)?;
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
        let row=sqlx::query_as::<_,(String,String,String,Uuid,bool)>("SELECT c.object_key,c.token,c.effect_key,x.attempt_id,c.retry_after<=clock_timestamp()
            FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
            WHERE c.wid=app.current_wid() AND x.kind=$1 AND x.state='unknown' AND c.check_at<=clock_timestamp()
            ORDER BY c.check_at,c.token LIMIT 1 FOR UPDATE OF c SKIP LOCKED")
            .bind(KIND).fetch_optional(self.connection()).await.map_err(db_error)?;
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
        let row = sqlx::query_as::<_, (String, String, String)>(
            "SELECT c.token,c.object_key,x.effect_key
            FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
            WHERE c.wid=app.current_wid() AND x.attempt_id=$1 AND x.kind=$2 AND x.state='unknown'
            FOR UPDATE OF c,x",
        )
        .bind(attempt)
        .bind(KIND)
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
        let rows = sqlx::query_as::<_,(String,String)>(
            "SELECT c.token,x.state FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
            WHERE c.wid=app.current_wid() AND (c.operation_id IS NOT DISTINCT FROM $1 OR EXISTS(
                SELECT FROM app.bot_lifecycle_objects o WHERE (o.wid,o.object_key)=(c.wid,c.object_key)
                AND o.operation_id=$1))
              AND x.kind=$2 AND (x.state='failed' OR (x.state IN ('unknown','ready')
                  AND (c.check_at IS NULL OR c.check_at>clock_timestamp() OR x.due_at>clock_timestamp() AND c.check_at<>'-infinity')))
            ORDER BY c.token LIMIT 32 FOR UPDATE OF c,x SKIP LOCKED")
            .bind(op).bind(KIND).fetch_all(self.connection()).await.map_err(db_error)?;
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
        sqlx::query_scalar(
            "SELECT jsonb_build_object('attemptId',x.attempt_id,'requestId',c.operation_id)
            FROM app.bot_object_cleanup c JOIN app.outbox x USING(wid,effect_key)
            WHERE c.wid=app.current_wid() AND x.kind=$1 AND x.state='unknown'
            ORDER BY c.token LIMIT 64",
        )
        .bind(KIND)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
}
