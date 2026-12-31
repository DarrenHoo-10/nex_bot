use super::*;
use crate::ReadTx;

pub const RECOVERY_PAGE: i64 = 64;
pub struct Reservation<'a> {
    pub request: &'a str,
    pub bot: &'a str,
    pub task: Option<&'a str>,
    pub conversation: Option<&'a str>,
    pub purpose: &'a str,
    pub model: &'a str,
    pub tokens: i64,
}
pub struct Receipt<'a> {
    pub status: &'a str,
    pub input: Option<i64>,
    pub output: Option<i64>,
    pub read: Option<i64>,
    pub write: Option<i64>,
}
impl PgWrite {
    /// Reserve in the same transaction as the caller's durable request.
    /// False indicates an existing request; the caller must not send again.
    pub async fn reserve_usage(&mut self, r: Reservation<'_>) -> Result<bool> {
        self.reserve_attributed(r, None, None).await
    }

    /// Record the source and selected platform version on the very first insert.
    pub async fn reserve_memory_usage(
        &mut self,
        r: Reservation<'_>,
        platform: Option<(&str, i64)>,
    ) -> Result<bool> {
        if r.task.is_some() || r.conversation.is_some() {
            return Err(CoreError::Invalid);
        }
        let provider = if platform.is_some() {
            "platform"
        } else {
            "custom"
        };
        self.reserve_attributed(r, Some(provider), platform).await
    }

    async fn reserve_attributed(
        &mut self,
        r: Reservation<'_>,
        provider: Option<&str>,
        platform: Option<(&str, i64)>,
    ) -> Result<bool> {
        let (profile, version) = platform.unzip();
        let source = provider.map(|_| "memory");
        if r.tokens < 0 || r.request.is_empty() {
            return Err(CoreError::Invalid);
        }
        let boot = self.fence().owner_boot();
        let n=sqlx::query("INSERT INTO app.assistant_usage(wid,id,bot_id,task_id,conversation_id,purpose,model,status,reserved_tokens,created_at,owner_boot,provider_source,call_source,platform_profile,platform_version)
             VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,'running',$7,$8,$9,$10,$11,$12,$13) ON CONFLICT(wid,id) DO NOTHING")
            .bind(r.request).bind(r.bot).bind(r.task).bind(r.conversation).bind(r.purpose).bind(r.model).bind(r.tokens).bind(now()).bind(boot)
            .bind(provider).bind(source).bind(profile).bind(version)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n==0&&!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.assistant_usage WHERE wid=app.current_wid() AND id=$1 AND bot_id=$2 AND task_id IS NOT DISTINCT FROM $3 AND conversation_id IS NOT DISTINCT FROM $4 AND purpose=$5 AND model=$6 AND reserved_tokens=$7
                AND provider_source IS NOT DISTINCT FROM $8 AND call_source IS NOT DISTINCT FROM $9
                AND platform_profile IS NOT DISTINCT FROM $10 AND platform_version IS NOT DISTINCT FROM $11)")
            .bind(r.request).bind(r.bot).bind(r.task).bind(r.conversation).bind(r.purpose).bind(r.model).bind(r.tokens)
            .bind(provider).bind(source).bind(profile).bind(version).fetch_one(self.connection()).await.map_err(db_error)?{return Err(CoreError::InputMismatch)}
        if n == 1 {
            self.notify_on_commit("models.recover");
        }
        Ok(n == 1)
    }
    pub async fn recover_model_usage(&mut self) -> Result<u64> {
        let boot = self.fence().owner_boot();
        Ok(sqlx::query(
            "WITH stale AS (
            SELECT id FROM app.assistant_usage WHERE wid=app.current_wid()
              AND status='running' AND (owner_boot IS DISTINCT FROM $2 OR created_at<=$1::bigint-86400000)
              ORDER BY id LIMIT $3 FOR UPDATE SKIP LOCKED
        ) UPDATE app.assistant_usage u SET status='unknown',finished_at=$1
          FROM stale WHERE u.wid=app.current_wid() AND u.id=stale.id",
        )
        .bind(now())
        .bind(boot)
        .bind(RECOVERY_PAGE)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected())
    }
    pub async fn finish_usage(
        &mut self,
        id: &str,
        r: Receipt<'_>,
        calibration: Option<(&Scope, i64)>,
    ) -> Result<bool> {
        if !matches!(
            r.status,
            "succeeded"
                | "failed"
                | "unknown"
                | "invalid"
                | "cancelled"
                | "aborted"
                | "interrupted"
        ) || [r.input, r.output, r.read, r.write]
            .into_iter()
            .flatten()
            .any(|n| n < 0)
        {
            return Err(CoreError::Invalid);
        }
        let boot = self.fence().owner_boot();
        let applied=sqlx::query("UPDATE app.assistant_usage SET status=$2,input_tokens=$3,output_tokens=$4,cache_read=$5,cache_write=$6,finished_at=$7
            WHERE wid=app.current_wid() AND id=$1 AND
            ((status='running' AND owner_boot=$8) OR
             (status IN ('unknown','closed_unknown') AND $2 IN ('succeeded','failed','invalid')))")
            .bind(id).bind(r.status).bind(r.input).bind(r.output).bind(r.read).bind(r.write).bind(now()).bind(boot).execute(self.connection()).await.map_err(db_error)?.rows_affected()==1;
        if applied
            && r.status == "succeeded"
            && let (Some(input), Some((scope, estimate))) = (r.input, calibration)
        {
            self.calibrate_model(id, scope, input, estimate).await?;
        }
        Ok(applied)
    }
    /// D08 invokes this only on the first successful known-usage receipt,
    /// within the transaction that completes model_invocations.
    pub async fn calibrate_model(
        &mut self,
        id: &str,
        s: &Scope,
        real: i64,
        estimate: i64,
    ) -> Result<bool> {
        if real <= 0 || estimate < 2000 {
            return Ok(false);
        }
        if sqlx::query("INSERT INTO app.model_sample_receipts VALUES(app.current_wid(),$1) ON CONFLICT DO NOTHING").bind(id)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected()==0{return Ok(false)}
        sqlx::query("INSERT INTO app.model_calibration(wid,provider,endpoint,model,ratio,samples,updated_at)
            VALUES(app.current_wid(),$1,$2,$3,least(1.5,greatest(0.3,$4::float8)),1,$5)
            ON CONFLICT(wid,provider,endpoint,model) DO UPDATE SET ratio=least(1.5,greatest(0.3,model_calibration.ratio*0.8+$4*0.2)),samples=model_calibration.samples+1,updated_at=excluded.updated_at")
            .bind(&s.provider).bind(&s.endpoint).bind(&s.model).bind(real as f64/estimate as f64).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        Ok(true)
    }
}
impl<M: Send> PgTx<M> {
    pub async fn memory_usage(&mut self, bot: &str, midnight: i64) -> Result<i64> {
        sqlx::query_scalar("SELECT coalesce(sum(coalesce(input_tokens+output_tokens,CASE WHEN status='closed_unknown' THEN 0 ELSE reserved_tokens END)),0)::bigint FROM app.assistant_usage
            WHERE wid=app.current_wid() AND bot_id=$1 AND task_id IS NULL AND purpose NOT IN ('maintain','cli-session-summary','cli-next-step','embed','rerank','nexagent-decisions') AND created_at >= $2")
            .bind(bot).bind(midnight).fetch_one(self.connection()).await.map_err(db_error)
    }
}

impl PgWrite {
    pub async fn recover_model_effects(&mut self) -> Result<u64> {
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Internal)?;
        Ok(sqlx::query("WITH stale AS (
            SELECT effect_key FROM app.outbox WHERE wid=app.current_wid() AND kind LIKE 'models.%'
              AND state IN ('claimed','sending') AND (claim_epoch<>$1 OR claim_until<=clock_timestamp())
              ORDER BY claim_until,effect_key LIMIT $2 FOR UPDATE SKIP LOCKED
        ) UPDATE app.outbox x SET state=CASE WHEN state='sending' THEN 'unknown' ELSE 'ready' END,
          claim_epoch=CASE WHEN state='sending' THEN claim_epoch END,attempt_id=CASE WHEN state='sending' THEN attempt_id END,claim_until=NULL
          FROM stale WHERE x.wid=app.current_wid() AND x.effect_key=stale.effect_key")
            .bind(epoch).bind(RECOVERY_PAGE).execute(self.connection()).await.map_err(db_error)?.rows_affected())
    }
}

impl<M: Send> PgTx<M> {
    /// D08 owns both tables. Aggregate only successful chat invocations;
    /// assistant_usage is a separate ledger and is never added a second time.
    pub async fn model_totals(&mut self) -> Result<Vec<Value>> {
        sqlx::query_scalar("SELECT json_build_object('bot_id',r.bot_id,'calls',count(m.id),'input_tokens',coalesce(sum(m.input_tokens),0),'output_tokens',coalesce(sum(m.output_tokens),0))
            FROM app.model_invocations m JOIN app.task_runs r ON (r.wid,r.id)=(m.wid,m.run_id)
            WHERE m.wid=app.current_wid() AND m.status='succeeded' GROUP BY r.bot_id ORDER BY r.bot_id")
            .fetch_all(self.connection()).await.map_err(db_error)
    }
}

impl<M: Send> PgTx<M> {
    /// Return only receipt identifiers, never provider bodies, prompts or keys.
    pub async fn unknown_models(&mut self) -> Result<Vec<Value>> {
        sqlx::query_scalar("SELECT json_build_object('kind',u.kind,'id',u.id)
          FROM (
            (SELECT 'usage'::text AS kind,id FROM app.assistant_usage
               WHERE wid=app.current_wid() AND status='unknown' ORDER BY id LIMIT 64)
            UNION ALL
            (SELECT split_part(substring(x.kind FROM 8),':',1),x.attempt_id::text FROM app.outbox x
               WHERE x.wid=app.current_wid() AND x.state='unknown' AND x.kind LIKE 'models.%'
                 AND split_part(x.kind,':',1) IN ('models.image','models.list','models.refresh')
                 AND NOT EXISTS (SELECT FROM app.model_unknown_closures c WHERE c.wid=x.wid
                     AND c.kind=split_part(substring(x.kind FROM 8),':',1) AND c.operation_id=x.attempt_id::text)
               ORDER BY x.attempt_id LIMIT 64)
          ) u ORDER BY u.kind,u.id")
          .fetch_all(self.connection()).await.map_err(db_error)
    }
    pub async fn image_closed(&mut self, attempt: uuid::Uuid) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.model_unknown_closures
            WHERE wid=app.current_wid() AND kind='image' AND operation_id=$1::uuid::text)",
        )
        .bind(attempt)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
}
impl PgWrite {
    /// Call only before the associated provider send was attempted. A timeout
    /// after dispatch must instead use finish_usage(status="unknown").
    pub async fn cancel_unsent_usage(&mut self, request: &str) -> Result<bool> {
        let boot = self.fence().owner_boot();
        Ok(sqlx::query(
            "DELETE FROM app.assistant_usage WHERE wid=app.current_wid()
            AND id=$1 AND owner_boot=$2 AND status='running'",
        )
        .bind(request)
        .bind(boot)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected()
            == 1)
    }
    /// Scoped by a fresh owner check in the service. Keep the original outbox
    /// attempt as evidence: closing an operation is never permission to resend.
    pub async fn close_unknown_model(&mut self, kind: &str, id: &str) -> Result<()> {
        let core_domain::access::Principal::User(actor) = self.context().principal() else {
            return Err(CoreError::Forbidden);
        };
        let actor = actor.clone();
        let found = match kind {
            "usage" => {
                sqlx::query(
                    "UPDATE app.assistant_usage SET status='closed_unknown',finished_at=$2
                WHERE wid=app.current_wid() AND id=$1 AND status='unknown'",
                )
                .bind(id)
                .bind(now())
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected()
                    == 1
            }
            "image" | "list" | "refresh" => {
                let attempt = uuid::Uuid::parse_str(id).map_err(|_| CoreError::Invalid)?;
                if attempt.to_string() != id {
                    return Err(CoreError::Invalid);
                }
                sqlx::query("SELECT 1 FROM app.outbox WHERE wid=app.current_wid() AND state='unknown'
                    AND kind LIKE 'models.%' AND split_part(kind,':',1)=$1 AND attempt_id=$2 FOR UPDATE")
                    .bind(format!("models.{kind}")).bind(attempt).fetch_optional(self.connection()).await.map_err(db_error)?.is_some()
            }
            _ => return Err(CoreError::Invalid),
        };
        if !found {
            let closed: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.model_unknown_closures
                WHERE wid=app.current_wid() AND kind=$1 AND operation_id=$2)",
            )
            .bind(kind)
            .bind(id)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            return if closed {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            };
        }
        sqlx::query(
            "INSERT INTO app.model_unknown_closures(wid,kind,operation_id,actor)
            VALUES(app.current_wid(),$1,$2,$3) ON CONFLICT DO NOTHING",
        )
        .bind(kind)
        .bind(id)
        .bind(actor)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
}

/// Bound to a trusted tool operation, never to IDs in an image prompt.
#[derive(PartialEq, Eq)]
pub struct ImageTarget {
    pub bot: String,
    task: String,
    conversation: String,
    memory_epoch: i64,
    pub(super) run_generation: i64,
}
impl PgWrite {
    /// The run is alive while another call of the same turn waits for approval,
    /// and while a message the owner added meanwhile is queued for it.
    pub async fn image_target(&mut self, task: String) -> Result<ImageTarget> {
        let (bot, conversation, memory_epoch, run_generation) = sqlx::query_as::<_, (String, String, i64, i64)>(
            "SELECT b.id,c.id,b.memory_epoch,t.run_generation FROM app.tasks t
            JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
            JOIN app.conversations c ON (c.wid,c.bot_id,c.id)=(t.wid,t.bot_id,t.conversation_id)
            WHERE t.wid=app.current_wid() AND t.id=$1 AND t.status IN ('running','awaiting_approval','queued') AND t.ended_at IS NULL
              AND b.status='active' AND c.status<>'deleted'
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid,f.task_id)=(t.wid,t.id))
            FOR SHARE OF t,b,c",
        )
        .bind(&task)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Forbidden)?;
        Ok(ImageTarget {
            task,
            bot,
            conversation,
            memory_epoch,
            run_generation,
        })
    }

    /// Inspect the original task before asking D08 to resolve the operation
    /// again. A cancelled tool or deleted bot may already have lost that mapping.
    pub(super) async fn image_discard_reason(
        &mut self,
        target: &ImageTarget,
    ) -> Result<Option<&'static str>> {
        let Some((status, ended, generation, bot_inactive, conv_deleted, forgotten)) =
            sqlx::query_as::<_, (String, bool, i64, bool, bool, bool)>(
                "SELECT t.status,t.ended_at IS NOT NULL,t.run_generation,b.status<>'active',c.status='deleted',
                        EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid,f.task_id)=(t.wid,t.id))
                 FROM app.tasks t
                 JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
                 JOIN app.conversations c ON (c.wid,c.bot_id,c.id)=(t.wid,t.bot_id,t.conversation_id)
                 WHERE t.wid=app.current_wid() AND t.id=$1 FOR SHARE OF t,b,c",
            )
            .bind(&target.task)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
        else {
            // Absence alone does not prove cancellation. The full target
            // check still rejects the save, and mark_unsaved can immediately
            // record an uncertain outcome instead of stranding the claim.
            return Ok(None);
        };
        Ok(match status.as_str() {
            "cancelling" | "cancelled" => Some("cancelled"),
            _ if ended => Some("ended"),
            _ if generation != target.run_generation => Some("superseded"),
            _ if bot_inactive => Some("bot_deleted"),
            _ if conv_deleted => Some("conversation_deleted"),
            _ if forgotten => Some("forgotten"),
            "running" | "awaiting_approval" | "queued" => None,
            _ => Some("inactive"),
        })
    }
}

impl crate::postgres::PgRead {
    /// Previous owners are immediately recoverable. Same-owner requests keep
    /// their original lease and 24-hour usage-reservation window.
    pub async fn model_recovery_delay(
        &mut self,
        fence: &core_domain::access::WriteFence,
    ) -> Result<Option<i64>> {
        let epoch = i64::try_from(fence.epoch()).map_err(|_| CoreError::Internal)?;
        sqlx::query_scalar("SELECT least(
            (SELECT min(CASE WHEN owner_boot IS DISTINCT FROM $1 THEN 0::bigint
                             ELSE 86400000::bigint - ($2::bigint - created_at) END)
             FROM app.assistant_usage WHERE wid=app.current_wid() AND status='running'),
            (SELECT min(CASE WHEN claim_epoch<>$3 THEN 0::bigint
                             ELSE ceil(extract(epoch FROM (claim_until-clock_timestamp()))*1000)::bigint END)
             FROM app.outbox WHERE wid=app.current_wid() AND kind LIKE 'models.%'
               AND state IN ('claimed','sending')))")
            .bind(fence.owner_boot()).bind(now()).bind(epoch)
            .fetch_one(self.connection()).await.map_err(db_error)
    }
}
