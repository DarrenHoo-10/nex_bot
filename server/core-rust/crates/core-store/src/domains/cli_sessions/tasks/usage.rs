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

impl PgWrite {
    // A workflow lock serializes the check and reservation across workers.
    // Both purposes have their own workspace cap. No memory usage is counted.
    pub async fn cli_book(&mut self, t: &Task, model: &str, reserve: i64) -> Result<Booking> {
        self.lock_workflow().await?;
        if reserve < 1 || model.is_empty() {
            return Err(CoreError::Invalid);
        }
        let purpose = match t.kind.as_str() {
            "summary" => "cli-session-summary",
            "next_step" => "cli-next-step",
            "triage" => "cli-triage",
            _ => return Err(CoreError::Invalid),
        };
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
            let limited:bool=sqlx::query_scalar("SELECT count(*) FILTER(WHERE status='running')>=2 OR count(*) FILTER(WHERE session_hash=$1 AND created_at>$2)>0
                FROM app.cli_next_step_usage WHERE wid=app.current_wid() AND purpose='cli-triage' AND created_at>$3")
                .bind(hash(&t.key)).bind(now-30000).bind(now-45000).fetch_one(self.connection()).await.map_err(db_error)?;
            if limited || calls >= 300 || used.saturating_add(reserve) > 100000 {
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
