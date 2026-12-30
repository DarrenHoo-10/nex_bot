use super::*;
use crate::domains::models::{Receipt, Reservation};
const DAY: i64 = 86_400_000;

pub fn day_start(now: i64) -> Result<i64> {
    REPORTING_ZONE.at(REPORTING_ZONE.local_date(now)?, "00:00")
}

const TOTAL:&str="
 SELECT count(*)::bigint,coalesce(sum(coalesce(input_tokens+output_tokens,reserved_tokens)),0)::bigint
 FROM (
  SELECT input_tokens,output_tokens,reserved_tokens FROM app.assistant_usage
   WHERE wid=app.current_wid() AND purpose=$1 AND created_at >= $2
  UNION ALL
  SELECT input_tokens,output_tokens,reserved_tokens FROM app.cli_next_step_usage
   WHERE wid=app.current_wid() AND purpose=$1 AND created_at >= $2
 ) daily";

#[derive(PartialEq, Eq, Debug)]
pub enum Booking {
    Reserved,
    Existing,
    Exhausted,
    NoBot,
}

impl<M> PgTx<M> {
    pub async fn cli_translation_usage_status(&mut self, id: &str) -> Result<Option<String>> {
        if id.is_empty() {
            return Err(CoreError::Invalid);
        }
        sqlx::query_scalar(
            "SELECT status FROM app.cli_next_step_usage
             WHERE wid=app.current_wid() AND id=$1 AND purpose='cli-translation'",
        )
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn cli_triage_usage_status(&mut self, id: &str) -> Result<Option<String>> {
        if id.is_empty() {
            return Err(CoreError::Invalid);
        }
        sqlx::query_scalar(
            "SELECT status FROM app.cli_next_step_usage
             WHERE wid=app.current_wid() AND id=$1 AND purpose='cli-triage'",
        )
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn cli_next_step_usage_status(&mut self, id: &str) -> Result<Option<String>> {
        if id.is_empty() {
            return Err(CoreError::Invalid);
        }
        sqlx::query_scalar(
            "SELECT status FROM app.cli_next_step_usage
             WHERE wid=app.current_wid() AND id=$1 AND purpose='cli-next-step'",
        )
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }

    /// Oldest active local non-external, non-finance bot for CLI triage model resolution.
    pub async fn cli_triage_bot(&mut self) -> Result<Option<(String, Option<String>)>> {
        sqlx::query_as(
            "SELECT b.id, b.model_connection_id
             FROM app.bots b
             WHERE b.wid=app.current_wid()
               AND b.status='active'
               AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=b.wid AND e.bot_id=b.id)
               AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE r.wid=b.wid AND r.bot_id=b.id AND r.role='finance_assistant')
             ORDER BY b.created_at, b.id
             LIMIT 1",
        )
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
    /// Reserve a single-attempt translation model call in the write transaction.
    /// False indicates this request id already exists and must never be sent again.
    pub async fn cli_reserve_translation_usage(
        &mut self,
        id: &str,
        key: &str,
        model: &str,
        reserve: i64,
    ) -> Result<bool> {
        if id.is_empty() || key.is_empty() || model.is_empty() || reserve < 1 {
            return Err(CoreError::Invalid);
        }
        let n = sqlx::query(
            "INSERT INTO app.cli_next_step_usage(wid,id,purpose,model,status,reserved_tokens,created_at,session_hash)
             VALUES(app.current_wid(),$1,'cli-translation',$2,'running',$3,$4,$5)
             ON CONFLICT(wid,id) DO NOTHING",
        )
        .bind(id)
        .bind(model)
        .bind(reserve)
        .bind(now_ms())
        .bind(hash(key))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(n.rows_affected() == 1)
    }

    /// Record the final usage and status receipt for a translation model call.
    /// Set `zero_reserved` only when the request was definitively not sent.
    pub async fn cli_finish_translation_usage(
        &mut self,
        id: &str,
        receipt: Receipt<'_>,
        zero_reserved: bool,
    ) -> Result<bool> {
        if id.is_empty()
            || !matches!(
                receipt.status,
                "succeeded" | "failed" | "invalid" | "unknown"
            )
            || [receipt.input, receipt.output, receipt.read, receipt.write]
                .into_iter()
                .flatten()
                .any(|n| !(0..=9_007_199_254_740_991).contains(&n))
        {
            return Err(CoreError::Invalid);
        }
        let n = sqlx::query(
            "UPDATE app.cli_next_step_usage
             SET status=$2,
                 reserved_tokens=CASE WHEN $8 THEN 0 ELSE reserved_tokens END,
                 input_tokens=$3,
                 output_tokens=$4,
                 cache_read=$5,
                 cache_write=$6,
                 finished_at=$7
             WHERE wid=app.current_wid()
               AND id=$1
               AND purpose='cli-translation'
               AND status IN ('running','unknown')",
        )
        .bind(id)
        .bind(receipt.status)
        .bind(receipt.input)
        .bind(receipt.output)
        .bind(receipt.read)
        .bind(receipt.write)
        .bind(now_ms())
        .bind(zero_reserved)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(n.rows_affected() == 1)
    }

    /// Retire pre-boot running translation usage rows to `unknown` on recovery.
    pub async fn cli_recover_translation_usage(&mut self, boot_ms: i64) -> Result<u64> {
        Ok(sqlx::query(
            "UPDATE app.cli_next_step_usage
             SET status='unknown', finished_at=$2
             WHERE wid=app.current_wid()
               AND purpose='cli-translation'
               AND status='running'
               AND created_at<$1",
        )
        .bind(boot_ms)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected())
    }

    /// Move an in-flight triage usage reservation to `unknown` on uncertain transport outcome.
    pub async fn cli_mark_triage_unknown(&mut self, id: &str) -> Result<bool> {
        if id.is_empty() {
            return Err(CoreError::Invalid);
        }
        let n = sqlx::query(
            "UPDATE app.cli_next_step_usage
             SET status='unknown', finished_at=$2
             WHERE wid=app.current_wid()
               AND id=$1
               AND purpose='cli-triage'
               AND status='running'",
        )
        .bind(id)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(n.rows_affected() == 1)
    }

    /// Retire pre-boot running triage usage rows to `unknown` on recovery.
    pub async fn cli_recover_triage_usage(&mut self, boot_ms: i64) -> Result<u64> {
        Ok(sqlx::query(
            "UPDATE app.cli_next_step_usage
             SET status='unknown', finished_at=$2
             WHERE wid=app.current_wid()
               AND purpose='cli-triage'
               AND status='running'
               AND created_at<$1",
        )
        .bind(boot_ms)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected())
    }

    /// Release a reserved next-step usage row when the outbound request was
    /// definitively never sent so daily quota is not consumed.
    pub async fn cli_cancel_unsent_next_step(&mut self, id: &str) -> Result<bool> {
        if id.is_empty() {
            return Err(CoreError::Invalid);
        }
        let n = sqlx::query(
            "UPDATE app.cli_next_step_usage
             SET status='failed', reserved_tokens=0, finished_at=$2
             WHERE wid=app.current_wid()
               AND id=$1
               AND purpose='cli-next-step'
               AND status='running'",
        )
        .bind(id)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(n.rows_affected() == 1)
    }

    /// Move an in-flight next-step usage reservation to `unknown` on uncertain transport outcome.
    pub async fn cli_mark_next_step_unknown(&mut self, id: &str) -> Result<bool> {
        if id.is_empty() {
            return Err(CoreError::Invalid);
        }
        let n = sqlx::query(
            "UPDATE app.cli_next_step_usage
             SET status='unknown', finished_at=$2
             WHERE wid=app.current_wid()
               AND id=$1
               AND purpose='cli-next-step'
               AND status='running'",
        )
        .bind(id)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(n.rows_affected() == 1)
    }

    /// Retire pre-boot running next-step usage rows to `unknown` on recovery.
    pub async fn cli_recover_next_step_usage(&mut self, boot_ms: i64) -> Result<u64> {
        Ok(sqlx::query(
            "UPDATE app.cli_next_step_usage
             SET status='unknown', finished_at=$2
             WHERE wid=app.current_wid()
               AND purpose='cli-next-step'
               AND status='running'
               AND created_at<$1",
        )
        .bind(boot_ms)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected())
    }

    // Each purpose has an independent budget. Validate the observed revision before reserving.
    pub async fn cli_book(&mut self, t: &Task, model: &str, reserve: i64) -> Result<Booking> {
        if reserve < 1 || model.is_empty() {
            return Err(CoreError::Invalid);
        }
        use crate::postgres::capacity::Budget;
        let (purpose, budget) = match t.kind.as_str() {
            "summary" => ("cli-session-summary", Budget::CliSummary),
            "next_step" => ("cli-next-step", Budget::CliNextStep),
            "triage" => ("cli-triage", Budget::CliTriage),
            _ => return Err(CoreError::Invalid),
        };
        let revision = budget.observe(self).await?;
        let now = now_ms();
        let (calls, used): (i64, i64) = sqlx::query_as(TOTAL)
            .bind(purpose)
            .bind(if t.kind == "triage" {
                now - DAY
            } else {
                day_start(now)?
            })
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        if t.kind == "triage" {
            if calls >= 300 || used.saturating_add(reserve) > 100_000 {
                return Ok(Booking::Exhausted);
            }
            let recent: Vec<(String, Option<String>, i64)> = sqlx::query_as(
                "SELECT status,session_hash,created_at FROM app.cli_next_step_usage
                 WHERE wid=app.current_wid() AND purpose=$1 AND created_at>$2 LIMIT 300",
            )
            .bind(purpose)
            .bind(now - 45_000)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            let session = hash(&t.key);
            let running = recent
                .iter()
                .filter(|(status, _, _)| status == "running")
                .count();
            let repeated = recent
                .iter()
                .any(|(_, key, at)| key.as_deref() == Some(&session) && *at > now - 30_000);
            if running >= 2 || repeated {
                return Ok(Booking::Exhausted);
            }
        } else if calls >= 600 || used.saturating_add(reserve) > 400_000 {
            return Ok(Booking::Exhausted);
        }
        let fresh = if t.kind == "summary" {
            let bot:Option<String>=sqlx::query_scalar("SELECT id FROM app.bots b WHERE wid=app.current_wid() AND status='active' AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=b.wid AND e.bot_id=b.id) ORDER BY created_at,id LIMIT 1").fetch_optional(self.connection()).await.map_err(db_error)?;
            let Some(bot) = bot else {
                return Ok(Booking::NoBot);
            };
            self.reserve_usage(Reservation {
                request: &t.source,
                bot: &bot,
                task: None,
                conversation: None,
                purpose,
                model,
                tokens: reserve,
            })
            .await?
        } else {
            let n=sqlx::query("INSERT INTO app.cli_next_step_usage(wid,id,purpose,model,status,reserved_tokens,created_at,session_hash)
                VALUES(app.current_wid(),$1,$2,$3,'running',$4,$5,$6) ON CONFLICT DO NOTHING").bind(&t.source).bind(purpose).bind(model).bind(reserve).bind(now).bind((t.kind=="triage").then(||hash(&t.key))).execute(self.connection()).await.map_err(db_error)?;
            n.rows_affected() == 1
        };
        Ok(if fresh {
            revision.reserve(self).await?;
            Booking::Reserved
        } else {
            Booking::Existing
        })
    }

    pub async fn cli_finish_triage(&mut self, t: &Task, res: &Result<Value>) -> Result<()> {
        if t.kind != "triage" {
            return Err(CoreError::Invalid);
        }
        self.settle(t, res).await
    }
    pub(super) async fn settle(&mut self, t: &Task, res: &Result<Value>) -> Result<()> {
        let status = match res {
            Ok(v) if v["invalid"] == true => "invalid",
            Ok(_) => "succeeded",
            Err(CoreError::Invalid) => "invalid",
            Err(_) => "unknown",
        };
        let count = |k: &str| {
            res.as_ref()
                .ok()
                .and_then(|v| v["usage"][k].as_i64())
                .filter(|&n| (0..=9_007_199_254_740_991).contains(&n))
        };
        let receipt = Receipt {
            status,
            input: count("inputTokens"),
            output: count("outputTokens"),
            read: count("cacheRead"),
            write: count("cacheWrite"),
        };
        if t.kind == "summary" {
            self.finish_usage(&t.source, receipt, None).await?;
        } else if matches!(t.kind.as_str(), "next_step" | "triage") {
            sqlx::query("UPDATE app.cli_next_step_usage SET status=$2,input_tokens=$3,output_tokens=$4,cache_read=$5,cache_write=$6,finished_at=$7
               WHERE wid=app.current_wid() AND id=$1 AND status IN ('running','unknown')")
                .bind(&t.source).bind(status).bind(receipt.input).bind(receipt.output).bind(receipt.read).bind(receipt.write).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
}
