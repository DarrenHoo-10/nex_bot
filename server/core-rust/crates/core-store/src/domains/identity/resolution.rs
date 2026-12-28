use super::*;
use crate::postgres::registration::{Registration, sealed};

const LINK_START: &str = "/v1/nexbot/account/link/start";
const LINK_CONFIRM: &str = "/v1/nexbot/account/link/confirm";

impl<M: Send> PgTx<M> {
    pub async fn binding_scope(&mut self, ticket_digest: &str) -> Result<String> {
        sqlx::query_scalar(
            "SELECT ref FROM control.identity_effect
            WHERE wid=app.current_wid() AND kind=$1 AND state='done' AND link_ticket_digest=$2
            ORDER BY queue_no DESC LIMIT 1",
        )
        .bind(LINK_START)
        .bind(ticket_digest)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(error(410, "验证已失效，请重试"))
    }
}

/// One interactive attempt has a unique ID. Completing the same attempt
/// twice must not apply a different result or replace its link ticket.
pub struct InteractiveReceipt<'a> {
    pub id: &'a str,
    pub kind: &'a str,
    pub state: &'static str,
    pub ticket: Option<&'a str>,
}
impl sealed::Sealed for InteractiveReceipt<'_> {}
impl Registration for InteractiveReceipt<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        if !matches!(self.state, "done" | "unknown" | "failed")
            || self.ticket.is_some() && (self.kind != LINK_START || self.state != "done")
        {
            return Err(CoreError::Invalid);
        }
        let signup_register_done = self.kind == super::signup::SIGNUP_REGISTER_KIND
            && self.state == "done"
            && tx.signup_slot.is_some();
        if self.kind == "delete" {
            // A positive deletion needs the tombstone and protection log.
            if self.state == "done" {
                return Err(CoreError::Invalid);
            }
            tx.lock_owner().await?;
        } else if signup_register_done {
            tx.lock_owner().await?;
        }
        let (prior, saved): (String, Option<String>) = sqlx::query_as(
            "SELECT state,link_ticket_digest FROM control.identity_effect
            WHERE wid=app.current_wid() AND id=$1 AND kind=$2 AND dispatch_id IS NULL FOR UPDATE",
        )
        .bind(self.id)
        .bind(self.kind)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Conflict)?;
        if prior == self.state && saved.as_deref() == self.ticket {
            if signup_register_done {
                tx.promote_signup_registered(Some(self.id)).await?;
            }
            return Ok(());
        }
        if prior != "sending" {
            return Err(CoreError::Conflict);
        }
        if self.kind == "register_login" && self.state == "unknown" {
            tx.release_auto_grant(self.id).await?;
        }
        if let Some(ticket) = self.ticket {
            sqlx::query("UPDATE control.identity_effect SET link_ticket_digest=$2 WHERE wid=app.current_wid() AND id=$1")
                .bind(self.id).bind(ticket).execute(tx.connection()).await.map_err(db_error)?;
        }
        tx.finish_identity_effect(self.id, self.state).await?;
        if signup_register_done {
            tx.promote_signup_registered(Some(self.id)).await?;
        }
        Ok(())
    }
}

impl PgWrite {
    /// One precommitted auto-login attempt owns at most one revoke attempt.
    /// A lost commit reply can be reconciled without sending another logout.
    pub async fn begin_registration_revoke(&mut self, login: &str, expires: i64) -> Result<()> {
        self.withdraw_grant_cleanup(login, "grant_refused").await?;
        sqlx::query("UPDATE control.identity_effect SET state='failed',updated_at=$2,resolution='auto_login_failed'
          WHERE wid=app.current_wid() AND id=$1 AND kind='register_login' AND state='sending'")
            .bind(login).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query(
            "INSERT INTO control.identity_effect(wid,id,kind,ref,state,updated_at,valid_until)
          VALUES(app.current_wid(),$1,'register_revoke',$2,'sending',$3,$4) ON CONFLICT DO NOTHING",
        )
        .bind(format!("register_revoke:{login}"))
        .bind(login)
        .bind(now())
        .bind(expires)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    // A new, user-initiated attempt supersedes only its own object. No worker
    // calls this method to replay requests. Never supersede an account deletion.
    pub async fn begin_interactive(&mut self, id: &str, kind: &str, object: &str) -> Result<()> {
        // A repeated N accept retrieves the same grant. It cannot settle
        // the previous attempt until its receipt and locator commit.
        if kind != "accept" {
            self.supersede_interactive(id, kind, object).await?;
        }
        if kind == LINK_START {
            self.supersede_interactive(id, LINK_CONFIRM, object).await?;
        }
        self.start_identity_effect(id, kind, object).await
    }

    pub async fn supersede_interactive(
        &mut self,
        id: &str,
        kind: &str,
        object: &str,
    ) -> Result<()> {
        if kind == "delete" || object.is_empty() {
            return Err(CoreError::Invalid);
        }
        sqlx::query("UPDATE control.identity_effect f SET state='closed',updated_at=$4,resolution='superseded:'||$1
          WHERE f.wid=app.current_wid() AND f.kind=$2 AND f.ref=$3 AND f.state='unknown'
          AND (f.kind<>'register_login' OR NOT EXISTS(
            SELECT FROM control.identity_effect g WHERE g.wid=f.wid AND g.id='grant_logout:'||f.id
              AND g.state IN ('ready','sending','unknown')))")
          .bind(id).bind(kind).bind(object).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }

    pub async fn cancel_unsent(&mut self, id: &str, claim: Option<&PendingLogin>) -> Result<()> {
        let cancelled=sqlx::query("UPDATE control.identity_effect SET state='failed',resolution='not_dispatched',updated_at=$2
         WHERE wid=app.current_wid() AND id=$1 AND state='sending'").bind(id).bind(now())
         .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if cancelled == 1
            && let Some(p) = claim
        {
            sqlx::query("UPDATE control.login_transactions SET attempts=attempts-1,version=version+1
               WHERE wid=app.current_wid() AND id=$1 AND status='pending' AND version=$2 AND attempts>0")
               .bind(&p.id).bind(p.version+1).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }

    /// Resume one idempotent internal delivery or one read-only deletion probe.
    /// Never make an uncertain external mutation eligible for execution.
    pub async fn resume_identity_check(&mut self, id: &str) -> Result<()> {
        let n=sqlx::query("UPDATE control.identity_effect SET paused=false,attempts=0,due_ms=$2,rejection=NULL
          WHERE wid=app.current_wid() AND id=$1 AND paused AND
          ((kind='delete' AND state='unknown') OR (state='ready' AND kind IN
          ('login','rotated','revoked','profile','legacy_hold','legacy_logout','rotation_log','isolate','deleted')))")
          .bind(id).bind(now()).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n == 0 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    /// Contact failures leave the original operation and quarantine untouched.
    /// Charge one probe before I/O, even if the caller subsequently crashes.
    pub async fn next_deletion_probe(&mut self) -> Result<Option<(Uuid, Uuid)>> {
        let row:Option<(String,String)>=sqlx::query_as("WITH probe AS (
           SELECT id FROM control.identity_effect WHERE wid=app.current_wid() AND kind='delete'
           AND state='unknown' AND NOT paused AND due_ms<=$1 ORDER BY due_ms,id LIMIT 1 FOR UPDATE SKIP LOCKED)
           UPDATE control.identity_effect AS e SET attempts=e.attempts+1,paused=e.attempts>=9,
           due_ms=$1+5000*(1 << least(9,e.attempts)) FROM probe
           WHERE e.wid=app.current_wid() AND e.id=probe.id RETURNING e.id,e.ref")
            .bind(now()).fetch_optional(self.connection()).await.map_err(db_error)?;
        match row {
            None => Ok(None),
            Some((id, target)) => match (Uuid::parse_str(&id), Uuid::parse_str(&target)) {
                (Ok(id), Ok(target)) => Ok(Some((id, target))),
                _ => {
                    sqlx::query("UPDATE control.identity_effect SET paused=true WHERE wid=app.current_wid() AND id=$1")
                        .bind(id).execute(self.connection()).await.map_err(db_error)?;
                    Ok(None)
                }
            },
        }
    }

    pub async fn confirm_deleted(&mut self, id: Uuid, wid: Uuid, reference: &str) -> Result<()> {
        if reference.trim().is_empty() {
            return Err(CoreError::Invalid);
        }
        let n=sqlx::query("UPDATE control.identity_effect SET state='done',updated_at=$3,resolution='confirmed:'||$4
         WHERE wid=app.current_wid() AND id=$1 AND ref=$2 AND kind='delete' AND state='unknown'")
         .bind(id.to_string()).bind(wid.to_string()).bind(now()).bind(hash(reference))
         .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        let (issuer,subject):(String,String)=sqlx::query_as("UPDATE control.identity SET revoked_at=clock_timestamp(),version=version+1
            WHERE wid=app.current_wid() AND target_wid=$1 AND revoked_at IS NULL RETURNING issuer,subject")
            .bind(wid).fetch_one(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO control.deleted_subjects VALUES(app.current_wid(),$1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(&issuer).bind(&subject).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        self.purge_feishu(&issuer, &subject).await?;
        self.queue_identity("isolate", &wid.to_string()).await?;
        self.queue_identity("deleted", &wid.to_string()).await
    }
}
