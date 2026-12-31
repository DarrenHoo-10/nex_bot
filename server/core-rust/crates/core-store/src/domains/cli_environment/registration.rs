use super::*;
use crate::postgres::registration::{Registration, sealed};
use core_domain::{
    domains::cli_environment::Pending,
    legacy_digest::{canonical, hash},
};

/// D08 audit repository. Implementations only write the supplied projection
/// through this transaction. No network or independently committed audit.
pub trait Audit: Send + Sync {
    fn record<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'static str,
        entity: &'static str,
        id: &'a str,
        info: Value,
    ) -> Pending<'a, ()>;
}

#[derive(Clone, Copy)]
pub enum Evidence<'a> {
    Answer(&'a Value),
    Negative(Code),
    Absent(Uuid),
    Unsent,
    Unknown,
}

pub struct DeviceResult<'a> {
    pub row: &'a Receipt,
    pub proof: Evidence<'a>,
    pub current: Option<Uuid>,
    pub audit: &'a dyn Audit,
    pub id: Uuid,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Recorded {
    pub id: Uuid,
    pub projected: bool,
    pub evidence_only: bool,
    pub flow_until: Option<i64>,
}

impl sealed::Sealed for DeviceResult<'_> {}
impl Registration for DeviceResult<'_> {
    type Output = Recorded;

    async fn record(&self, tx: &mut PgWrite) -> Result<Recorded> {
        let row = self.row;
        let dev = &row.device;
        let wid = tx.context().wid();
        let answer = match self.proof {
            Evidence::Answer(v) => Some(v),
            _ => None,
        };
        let accounts = answer
            .and_then(|v| v.get("accounts"))
            .filter(|v| v.is_array())
            .map(|v| super::AccountSnapshot::parse(dev, v));
        let flow = answer.and_then(|v| v.get("flow"));
        let fingerprint = hash(&canonical(&match self.proof {
            Evidence::Answer(v) => json!(["answer", v]),
            Evidence::Negative(code) => json!(["failed", code]),
            Evidence::Absent(_) | Evidence::Unsent => json!(["not_executed"]),
            Evidence::Unknown => return Err(CoreError::Invalid),
        }));
        // Match the D04 order even if the socket changed during backoff.
        let connected = if let Some(socket) = self.current {
            tx.cli_lock_current(dev, socket).await?
        } else {
            false
        };
        let current = connected && self.current == Some(row.socket);
        let op = sqlx::query(
            "SELECT state,error_code,flow_id,result_hash,result_id,result_projected,result_flow_until
            FROM app.cli_environment_ops WHERE wid=$1 AND op_id=$2 AND device_id=$3 AND socket=$4
            AND actor=$5 AND op=$6 AND engine IS NOT DISTINCT FROM $7 FOR UPDATE",
        )
        .bind(wid)
        .bind(row.source)
        .bind(dev)
        .bind(row.socket)
        .bind(&row.actor)
        .bind(&row.name)
        .bind(&row.engine)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::StaleFence)?;
        let state = op.try_get::<&str, _>("state").map_err(db_error)?;
        let closed = state == "failed"
            && op
                .try_get::<Option<&str>, _>("error_code")
                .map_err(db_error)?
                == Some("closed_unknown");
        if let Some(previous) = op
            .try_get::<Option<String>, _>("result_hash")
            .map_err(db_error)?
        {
            if previous != fingerprint {
                return Err(CoreError::Conflict);
            }
            return Ok(Recorded {
                id: op.try_get("result_id").map_err(db_error)?,
                evidence_only: closed,
                projected: op.try_get("result_projected").map_err(db_error)?,
                flow_until: op.try_get("result_flow_until").map_err(db_error)?,
            });
        }
        if !closed && !matches!(state, "sending" | "unknown") {
            return Err(CoreError::StaleFence);
        }
        let code = match self.proof {
            Evidence::Negative(Code::Unknown) => return Err(CoreError::Invalid),
            Evidence::Negative(code) => Some(code),
            _ => None,
        };
        let absent = matches!(self.proof, Evidence::Absent(_) | Evidence::Unsent);
        if let Evidence::Absent(socket) = self.proof
            && !(self.current == Some(socket) && connected)
        {
            return Err(CoreError::StaleFence);
        }
        if closed {
            // An exact late receipt can supply evidence but cannot resurrect
            // the operation, update capabilities or release a newer reservation.
            sqlx::query("UPDATE app.cli_environment_ops SET result_hash=$3,result_id=$4 WHERE wid=$1 AND op_id=$2")
                .bind(wid).bind(row.source).bind(&fingerprint).bind(self.id)
                .execute(tx.connection()).await.map_err(db_error)?;
            return Ok(Recorded {
                id: self.id,
                projected: false,
                evidence_only: true,
                flow_until: None,
            });
        }
        let mut result = Recorded {
            id: self.id,
            evidence_only: false,
            projected: current && accounts.is_some(),
            flow_until: None,
        };
        if let Some(flow) = flow {
            let expected: Option<&str> = op.try_get("flow_id").map_err(db_error)?;
            if expected.is_none() || expected != flow["flowId"].as_str() {
                return Err(CoreError::InputMismatch);
            }
            let mut normalized = flow.clone();
            if current && tx.cli_update_flow(dev, row.socket, &mut normalized).await? {
                result.flow_until = normalized["expiresAt"].as_i64();
            }
        }
        let decision = if absent {
            recovery::Resolution::NotExecuted
        } else {
            recovery::Resolution::Completed(code)
        };
        if !tx
            .resolve_cli(dev, row.source, decision, Some((&fingerprint, &result)))
            .await?
        {
            return Err(CoreError::StaleFence);
        }
        if row.name == "harness_install" {
            let mut info = json!({"sessionId":row.actor,"engine":row.engine,"ok":answer.is_some()});
            if absent {
                info["code"] = json!("not_executed")
            } else if let Some(v) = answer {
                info["version"] = v["version"].clone()
            } else {
                info["code"] = json!(code)
            }
            self.audit
                .record(tx, "cli.harness_install_result", "device", dev, info)
                .await?;
        }
        if result.projected
            && let Some(accounts) = accounts
        {
            // current above was established by cli_lock_current in this transaction.
            tx.apply_accounts_locked(accounts?).await?;
        }
        Ok(result)
    }
}
