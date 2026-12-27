//! Only persist responses that have already been observed. No transport,
//! timer or task scheduling is part of a registration. The receipt and every
//! mutation it covers share the caller's fenced transaction.
use super::*;
use crate::postgres::registration::{Registration, sealed};
use core_domain::legacy_digest::canonical;

fn proof(value: &Value) -> String {
    hash(&canonical(value))
}
fn replay(stored: Option<&str>, expected: &str) -> Result<bool> {
    match stored {
        None => Ok(false),
        Some(v) if v == expected => Ok(true),
        _ => Err(CoreError::Conflict),
    }
}

pub struct SendResult<'a> {
    pub attempt: &'a Attempt,
    pub outcome: &'a Outcome,
}
impl sealed::Sealed for SendResult<'_> {}
impl Registration for SendResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let w = tx.context().wid();
        let a = self.attempt;
        // A successful upload replaces the part's UUID and payload. Compare
        // the immutable attempt and its original input before looking at state.
        let key = proof(&json!([a.part, self.outcome]));
        let stored: Option<Option<String>> = opt!(
            tx,
            "SELECT send_receipt FROM app.feishu_delivery_parts WHERE wid=$1 AND id=$2 AND attempt=$3 AND claim_epoch=$4 FOR UPDATE",
            w,
            &a.part.id,
            a.attempt,
            tx.fence().epoch() as i64
        );
        if replay(stored.ok_or(CoreError::StaleFence)?.as_deref(), &key)? {
            return Ok(());
        }
        tx.settle_feishu(a, self.outcome).await?;
        exec!(
            tx,
            "UPDATE app.feishu_delivery_parts SET send_receipt=$3 WHERE wid=$1 AND id=$2",
            w,
            &a.part.id,
            key
        );
        Ok(())
    }
}

/// A terminal lookup and an acknowledged owner decision both settle exactly
/// one old part. The previous result is returned even after a UUID rotation.
pub enum Confirmation<'a> {
    Lookup(&'a Part, &'a Outcome),
    Decision {
        part: &'a Part,
        decision: &'a Reconcile,
        actor: &'a str,
        replacement: Option<&'a str>,
    },
}
impl sealed::Sealed for Confirmation<'_> {}
impl Registration for Confirmation<'_> {
    type Output = Value;
    async fn record(&self, tx: &mut PgWrite) -> Result<Value> {
        let w = tx.context().wid();
        let (p, key) = match *self {
            Self::Lookup(p, o) => (p, proof(&json!(["lookup", p, o]))),
            Self::Decision {
                part,
                decision,
                actor,
                replacement,
            } => (
                part,
                proof(&json!(["decision", part, decision, actor, replacement])),
            ),
        };
        let (uuid,state,stored): (String,String,Option<Value>)=row!(tx,
            "SELECT uuid,state,confirmation FROM app.feishu_delivery_parts WHERE wid=$1 AND id=$2 FOR UPDATE",w,&p.id)
            .ok_or(CoreError::StaleFence)?;
        if let Some(v) = stored {
            if v["hash"] != key {
                return Err(CoreError::Conflict);
            }
            return Ok(v["response"].clone());
        }
        if uuid != p.uuid || !matches!(state.as_str(), "unknown" | "needs_reconciliation") {
            return Err(CoreError::StaleFence);
        }
        let result = match *self {
            Self::Lookup(_, o) => {
                if !matches!(o.state.as_str(), "sent" | "failed" | "cancelled") {
                    return Ok(json!({"id":p.id,"state":state}));
                }
                tx.feishu_accept_lookup(p, o).await?;
                let after: String = val!(
                    tx,
                    "SELECT state FROM app.feishu_delivery_parts WHERE wid=$1 AND id=$2",
                    w,
                    &p.id
                );
                if after == state {
                    return Err(CoreError::StaleFence);
                }
                json!({"id":p.id,"state":after})
            }
            Self::Decision {
                decision,
                actor,
                replacement,
                ..
            } => {
                tx.reconcile_feishu_decision(p, decision, actor, replacement.map(str::to_owned))
                    .await?
            }
        };
        exec!(
            tx,
            "UPDATE app.feishu_delivery_parts SET confirmation=$3 WHERE wid=$1 AND id=$2",
            w,
            &p.id,
            json!({"hash":key,"response":result})
        );
        Ok(result)
    }
}

pub struct RefreshResult<'a> {
    pub app: &'a str,
    pub attempt: Uuid,
    pub cipher: &'a WorkspaceCipher,
    pub grant: Result<&'a Value>,
}
impl sealed::Sealed for RefreshResult<'_> {}
impl Registration for RefreshResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.lock_application_bot(Some(self.app), None).await?;
        let w = tx.context().wid();
        let stored: Option<Option<String>> = opt!(
            tx,
            "SELECT refresh_receipt FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND refresh_attempt=$3 AND refresh_epoch=$4 FOR UPDATE",
            w,
            self.app,
            self.attempt,
            tx.fence().epoch() as i64
        );
        let key = match &self.grant {
            Ok(grant) => proof(grant),
            Err(e) => hash(&format!("{e:?}")),
        };
        if replay(stored.ok_or(CoreError::StaleFence)?.as_deref(), &key)? {
            return Ok(());
        }
        tx.feishu_refresh_result(self.app, self.attempt, self.cipher, self.grant.clone())
            .await?;
        exec!(
            tx,
            "UPDATE app.personal_feishu_apps SET refresh_receipt=$3 WHERE wid=$1 AND app_id=$2",
            w,
            self.app,
            key
        );
        Ok(())
    }
}

pub struct FlowResult<'a> {
    pub flow: &'a Flow,
    pub step: Result<Step>,
    pub token: Option<&'a str>,
    pub cipher: &'a WorkspaceCipher,
    pub shared: Option<&'a str>,
    /// Transaction-only connector repository. No HTTP or channel adapter.
    pub hooks: &'a Services,
}
impl sealed::Sealed for FlowResult<'_> {}
impl Registration for FlowResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.lock_workflow().await?;
        let f = self.flow;
        let w = tx.context().wid();
        let (stage,stored):(String,Option<String>)=row!(tx,
            "SELECT stage,step_receipt FROM app.feishu_flows WHERE wid=$1 AND kind=$2 AND generation=$3 AND owner_id=$4 AND step_attempt=$5 AND step_epoch=$6 FOR UPDATE",
            w,&f.kind,f.generation,&f.owner,f.attempt,tx.fence().epoch() as i64).ok_or(CoreError::StaleFence)?;
        // Store just the digest. Codes, credentials and QR tokens stay in
        // their existing encrypted columns.
        let key = match &self.step {
            Ok(Step::Registered {
                app,
                secret,
                brand,
                owner,
            }) => proof(&json!(["registered", app, secret, brand, owner])),
            Ok(Step::Authorized { actor, grant }) => proof(&json!(["authorized", actor, grant])),
            Ok(Step::Wait {
                payload,
                url,
                until,
                delay,
            }) => proof(&json!(["wait", payload, url, until, delay, self.token])),
            Err(e) => hash(&format!("{e:?}")),
        };
        if replay(stored.as_deref(), &key)? {
            return Ok(());
        }
        if stage != "sending"
            && !(stage == "unknown"
                && matches!(
                    &self.step,
                    Ok(Step::Registered { .. } | Step::Authorized { .. })
                ))
        {
            return Err(CoreError::StaleFence);
        }
        tx.settle_feishu_flow(
            f,
            self.step.clone(),
            self.token,
            self.cipher,
            self.shared,
            self.hooks,
        )
        .await?;
        exec!(
            tx,
            "UPDATE app.feishu_flows SET step_receipt=$3 WHERE wid=$1 AND kind=$2",
            w,
            &f.kind,
            key
        );
        Ok(())
    }
}

pub struct ProfileResult<'a> {
    pub connector: &'a str,
    pub revision: i64,
    pub response: Result<i64>,
}
impl sealed::Sealed for ProfileResult<'_> {}
impl Registration for ProfileResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.lock_application_bot(None, Some(self.connector)).await?;
        let w = tx.context().wid();
        let (stage,stored):(String,Option<String>)=row!(tx,
            "SELECT profile_status,profile_receipt FROM app.personal_feishu_apps WHERE wid=$1 AND connector_id=$2 AND profile_revision=$3 AND profile_epoch=$4 FOR UPDATE",
            w,self.connector,self.revision,tx.fence().epoch() as i64).ok_or(CoreError::StaleFence)?;
        let key = hash(&format!("{:?}", self.response));
        if replay(stored.as_deref(), &key)? {
            return Ok(());
        }
        if stage != "sending" && !(stage == "unknown" && self.response == Ok(0)) {
            return Err(CoreError::StaleFence);
        }
        let status = match self.response {
            Ok(0) => "publication",
            Ok(210021) => "unsupported",
            Err(CoreError::UnknownEffect) => "unknown",
            _ => "error",
        };
        tx.feishu_profile_finish(self.connector, self.revision, status)
            .await?;
        exec!(
            tx,
            "UPDATE app.personal_feishu_apps SET profile_receipt=$3 WHERE wid=$1 AND connector_id=$2",
            w,
            self.connector,
            key
        );
        Ok(())
    }
}

pub struct PrivateSocketResult<'a> {
    pub app: &'a str,
    pub attempt: Uuid,
    pub status: &'a str,
    pub bot: Option<&'a Value>,
}
impl sealed::Sealed for PrivateSocketResult<'_> {}
impl Registration for PrivateSocketResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.lock_application_bot(Some(self.app), None).await?;
        let w = tx.context().wid();
        let (state,stored):(String,Option<String>)=row!(tx,
            "SELECT connection,socket_receipt FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2 AND socket_attempt=$3 AND socket_epoch=$4 FOR UPDATE",
            w,self.app,self.attempt,tx.fence().epoch() as i64).ok_or(CoreError::StaleFence)?;
        let key = proof(&json!([self.status, self.bot]));
        if state == self.status && replay(stored.as_deref(), &key)? {
            return Ok(());
        }
        if !matches!(
            (state.as_str(), self.status),
            ("busy", "connected" | "idle" | "error") | ("connected", "idle" | "error")
        ) {
            return Err(CoreError::StaleFence);
        }
        tx.feishu_connect_state(self.app, self.status, self.bot)
            .await?;
        exec!(
            tx,
            "UPDATE app.personal_feishu_apps SET socket_receipt=$3 WHERE wid=$1 AND app_id=$2",
            w,
            self.app,
            key
        );
        Ok(())
    }
}
