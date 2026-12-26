use super::*;
use std::time::Duration;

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
        if key.is_empty() {
            return Err(CoreError::Invalid);
        }
        self.lock_object_key(key).await?;
        if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.bot_object_reservations WHERE wid=app.current_wid() AND object_key=$1)")
            .bind(key).fetch_one(self.connection()).await.map_err(db_error)?{return Err(CoreError::Conflict)}
        sqlx::query("INSERT INTO app.bot_avatar_objects(wid,avatar_id,object_key) VALUES(app.current_wid(),$1,$2)")
            .bind(id).bind(key).execute(self.connection()).await.map_err(db_error)?;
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
    /// Returns true when a full page warrants an immediate follow-up.
    pub async fn recover_bot_objects(&mut self) -> Result<bool> {
        let boot = self.fence().owner_boot();
        let expired = sqlx::query("DELETE FROM app.bot_previews WHERE wid=app.current_wid() AND id IN
            (SELECT id FROM app.bot_previews WHERE wid=app.current_wid() AND (expires_at<=$1 OR owner_boot<>$2)
             ORDER BY expires_at LIMIT 64 FOR UPDATE SKIP LOCKED)")
            .bind(now()).bind(boot).execute(self.connection()).await.map_err(db_error)?.rows_affected();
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
        // Reconciliation may have confirmed an earlier unknown send.
        let done = sqlx::query_scalar::<_, i64>("WITH settled AS (
              SELECT c.token FROM app.bot_object_cleanup c JOIN app.outbox x ON (c.wid,c.effect_key)=(x.wid,x.effect_key)
              WHERE c.wid=app.current_wid() AND x.state='sent' LIMIT 64 FOR UPDATE OF c SKIP LOCKED
            ), removed AS (
              DELETE FROM app.bot_object_cleanup c USING settled s WHERE c.wid=app.current_wid() AND c.token=s.token
              RETURNING c.wid,c.token,c.operation_id,c.object_key
            ), released AS (
              DELETE FROM app.bot_object_reservations v USING removed r WHERE (v.wid,v.token)=(r.wid,r.token)
            ), forgotten AS (
              DELETE FROM app.bot_lifecycle_objects o USING removed r
              WHERE (o.wid,o.operation_id,o.object_key)=(r.wid,r.operation_id,r.object_key)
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
        let more = expired == 64 || stale == 64 || done == 64 || todo.len() == 32;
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
        Ok(self.claim_due(KIND, 1).await?.pop())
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
        self.sending_for(&a, Duration::from_secs(45)).await?;
        Ok(Some(ObjectClaim { key, attempt: a }))
    }
    pub async fn finish_bot_object(&mut self, claim: &ObjectClaim, result: Deleted) -> Result<()> {
        let outcome = match result {
            Deleted::Confirmed => Outcome::Sent("deleted"),
            Deleted::NotExecuted => Outcome::RetryNotExecuted,
            Deleted::Unknown => Outcome::Unknown,
        };
        self.finish(&claim.attempt, outcome).await?;
        if matches!(result, Deleted::Confirmed) {
            self.forget_object(&claim.attempt.payload_ref).await?;
        }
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
            DELETE FROM app.bot_lifecycle_objects o USING removed r WHERE (o.wid,o.operation_id,o.object_key)=(r.wid,r.operation_id,r.object_key)")
            .bind(token).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
