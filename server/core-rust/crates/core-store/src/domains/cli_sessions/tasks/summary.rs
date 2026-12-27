use super::*;

fn failure(mut invalid: i64, mut transient: i64, parse: bool) -> (i64, i64, i64) {
    if parse {
        invalid += 1;
        transient = 0
    } else {
        transient += 1
    }
    let power = if parse { invalid } else { transient };
    (
        invalid,
        transient,
        (600_000_i64 << power.clamp(0, 6)).min(21_600_000),
    )
}

impl PgWrite {
    pub(super) async fn summary_failure(
        &mut self,
        t: &Task,
        invalid: bool,
        exhausted: bool,
    ) -> Result<()> {
        let v = &t.input;
        let version = counter(&v["settings"]["version"])?;
        let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_summary_settings WHERE wid=app.current_wid() AND version=$1)").bind(version).fetch_one(self.connection()).await.map_err(db_error)?;
        if !current {
            return Ok(());
        }
        let now = now_ms();
        if exhausted {
            let tomorrow = REPORTING_ZONE
                .local_date(now)?
                .tomorrow()
                .map_err(|_| CoreError::CLI_INVALID_RANGE)?;
            sqlx::query("INSERT INTO app.cli_agent_summaries(wid,session_key,retry_at) VALUES(app.current_wid(),$1,$2)
                ON CONFLICT(wid,session_key) DO UPDATE SET retry_at=excluded.retry_at")
                .bind(&t.key).bind(REPORTING_ZONE.at(tomorrow,"00:00")?).execute(self.connection()).await.map_err(db_error)?;
            return Ok(());
        }
        let batch = v["batch"].to_string();
        let (a,b):(i64,i64)=sqlx::query_as("SELECT parse_failures,transient_failures FROM app.cli_agent_summaries WHERE wid=app.current_wid() AND session_key=$1 AND failed_batch=$2")
            .bind(&t.key).bind(&batch).fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or_default();
        let (a, b, delay) = failure(a, b, invalid);
        if invalid && a >= 3 {
            sqlx::query("UPDATE app.cli_agent_summaries SET covered_until=$2,covered_turn_id=$3,parse_failures=0,transient_failures=0,failed_batch=NULL,retry_at=0
                WHERE wid=app.current_wid() AND session_key=$1 AND (covered_until,covered_turn_id)<($2,$3)")
                .bind(&t.key).bind(counter(&v["until"])?).bind(field(v,"turn")?).execute(self.connection()).await.map_err(db_error)?;
        } else {
            sqlx::query("INSERT INTO app.cli_agent_summaries(wid,session_key,parse_failures,transient_failures,failed_batch,retry_at)
             VALUES(app.current_wid(),$1,$2,$3,$4,$5) ON CONFLICT(wid,session_key) DO UPDATE SET parse_failures=$2,transient_failures=$3,failed_batch=$4,retry_at=$5")
             .bind(&t.key).bind(a).bind(b).bind(batch).bind(now+delay).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failure_classes() {
        assert_eq!(failure(0, 0, false), (0, 1, 1200000));
        assert_eq!(failure(1, 8, true), (2, 0, 2400000));
        assert_eq!(failure(2, 5, false), (2, 6, 21600000));
        assert_eq!(failure(2, 0, true).0, 3);
        assert_eq!(day_start(57600000), Ok(57600000));
        assert_eq!(day_start(646845000000), Ok(646844400000));
    }
}
