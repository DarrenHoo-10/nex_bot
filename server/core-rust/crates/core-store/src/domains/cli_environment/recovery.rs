use super::journal::EFFECT;
use super::*;
use crate::{
    domains::devices::operation_key,
    postgres::{Attempt, Decision, Outcome},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Resolution {
    Completed(Option<Code>),
    Unavailable,
    NotExecuted,
}

pub(super) const REARM: &str = "UPDATE app.cli_environment_ops SET checks=0,due_at=$3
 WHERE wid=$1 AND device_id=$2 AND state IN ('sending','unknown') AND checks>=8
 AND op_id=ANY(ARRAY(SELECT op_id FROM app.cli_environment_ops WHERE wid=$1 AND device_id=$2
 AND state IN ('sending','unknown') AND checks>=8 ORDER BY op_id LIMIT 64 FOR UPDATE SKIP LOCKED))";

impl PgWrite {
    /// Receive a ready notification only after D25 has finished syncing.
    /// This schedules evidence lookups, never another device operation.
    pub async fn cli_rearm(&mut self, dev: &str, socket: Uuid) -> Result<bool> {
        self.cli_environment_link(dev, socket).await?;
        let n = sqlx::query(REARM)
            .bind(self.context().wid())
            .bind(dev)
            .bind(now_ms())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(n.rows_affected() == 64)
    }
    pub async fn cli_lock_current(&mut self, dev: &str, socket: Uuid) -> Result<bool> {
        Ok(sqlx::query("SELECT id FROM app.devices WHERE wid=$1 AND id=$2 AND connection=$3 AND status='bound' FOR UPDATE")
            .bind(self.context().wid()).bind(dev).bind(socket).fetch_optional(self.connection()).await.map_err(db_error)?.is_some())
    }
    pub async fn cli_settle(
        &mut self,
        dev: &str,
        source: Uuid,
        code: Option<Code>,
    ) -> Result<bool> {
        let decision = if code == Some(Code::Unknown) {
            Resolution::Unavailable
        } else {
            Resolution::Completed(code)
        };
        self.resolve_cli(dev, source, decision, None).await
    }
    /// Only for an interrupted pre-send reservation, or explicit evidence
    /// from an online synchronized peer for this exact operation.
    pub async fn cli_not_executed(&mut self, dev: &str, source: Uuid) -> Result<bool> {
        self.resolve_cli(dev, source, Resolution::NotExecuted, None)
            .await
    }
    pub(super) async fn resolve_cli(
        &mut self,
        dev: &str,
        source: Uuid,
        mut decision: Resolution,
        registration: Option<(&str, &Recorded)>,
    ) -> Result<bool> {
        let wid = self.context().wid();
        let Some((checks,name,flow))=sqlx::query_as::<_,(i32,String,Option<String>)>(
            "SELECT checks,op,flow_id FROM app.cli_environment_ops WHERE wid=$1 AND device_id=$2 AND op_id=$3 AND state IN ('sending','unknown') FOR UPDATE")
            .bind(wid).bind(dev).bind(source).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(false)};
        let evidence = source.to_string();
        let key = operation_key(EFFECT, &evidence, dev)?;
        let (state, attempt) = sqlx::query_as::<_, (String, Option<Uuid>)>(
            "SELECT state,attempt_id FROM app.outbox WHERE wid=$1 AND effect_key=$2 FOR UPDATE",
        )
        .bind(wid)
        .bind(key.as_str())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Internal)?;
        match (state.as_str(), attempt) {
            ("claimed" | "ready", _) => {
                // The sending transition never committed. No payload can be
                // reconstructed or resent, so release the unused reservation.
                decision = Resolution::NotExecuted;
                sqlx::query("UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=$1 AND effect_key=$2")
                    .bind(wid).bind(key.as_str()).execute(self.connection()).await.map_err(db_error)?;
            }
            ("sending" | "unknown", Some(id)) => {
                if state == "sending" {
                    let a = Attempt {
                        key: key.clone(),
                        attempt_id: id,
                        kind: EFFECT.into(),
                        payload_ref: evidence.clone(),
                    };
                    let outcome = match decision {
                        Resolution::Completed(None) => Outcome::Sent(&evidence),
                        Resolution::Completed(Some(_)) => Outcome::Failed,
                        _ => Outcome::Unknown,
                    };
                    self.finish(&a, outcome).await?;
                }
                if state == "unknown" || decision == Resolution::NotExecuted {
                    let outcome = match decision {
                        Resolution::Unavailable => None,
                        Resolution::Completed(_) => Some(Decision::ConfirmedSent(&evidence)),
                        Resolution::NotExecuted => {
                            Some(Decision::ConfirmedNotExecuted { retry: false })
                        }
                    };
                    if let Some(outcome) = outcome {
                        self.reconcile(&key, id, "cli-receipt", &evidence, outcome)
                            .await?;
                    }
                }
            }
            _ => return Err(CoreError::StaleFence),
        }
        let now = now_ms();
        let (next, error, finished, due, checks) = match decision {
            Resolution::Unavailable => {
                let count = checks.saturating_add(1);
                let due = if count >= 8 {
                    i64::MAX
                } else {
                    now + (30000_i64 << checks.clamp(0, 6))
                };
                ("unknown", Some("unknown"), None, due, count)
            }
            Resolution::NotExecuted => ("failed", Some("not_executed"), Some(now), now, checks),
            Resolution::Completed(code) => (
                if code.is_none() {
                    "succeeded"
                } else {
                    "failed"
                },
                code.map(|v| v.details().1),
                Some(now),
                now,
                checks,
            ),
        };
        sqlx::query("UPDATE app.cli_environment_ops SET state=$3,error_code=$4,finished_at=$5,due_at=$6,checks=$7,result_hash=$8,result_id=$9,result_projected=$10,result_flow_until=$11 WHERE wid=$1 AND op_id=$2")
            .bind(wid).bind(source).bind(next).bind(error).bind(finished).bind(due).bind(checks)
            .bind(registration.map(|(digest,_)|digest)).bind(registration.map(|(_,r)|r.id))
            .bind(registration.is_some_and(|(_,r)|r.projected)).bind(registration.and_then(|(_,r)|r.flow_until)).execute(self.connection()).await.map_err(db_error)?;
        if decision == Resolution::NotExecuted
            && let Some(flow) = flow
        {
            if name == "auth_start" {
                sqlx::query("UPDATE app.cli_environment_flows SET closed=true WHERE wid=$1 AND device_id=$2 AND flow_id=$3 AND NOT closed AND NOT terminal")
                    .bind(wid).bind(dev).bind(&flow).execute(self.connection()).await.map_err(db_error)?;
            } else if name == "auth_submit" {
                sqlx::query("UPDATE app.cli_environment_flows SET submitted=false WHERE wid=$1 AND device_id=$2 AND flow_id=$3 AND phase='code_input' AND NOT closed AND NOT terminal")
                    .bind(wid).bind(dev).bind(&flow).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        Ok(true)
    }
}
