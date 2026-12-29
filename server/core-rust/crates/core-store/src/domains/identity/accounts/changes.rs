//! Unified G has one durable effect queue but no singleton session projection.
//! Keep the target in the generated key, never infer it from a local session ID.
use super::*;

impl PgWrite {
    pub(super) async fn queue_account_change(
        &mut self,
        account: Uuid,
        kind: &str,
        reference: &str,
    ) -> Result<()> {
        let id = format!("account:{account}:{}", Uuid::new_v4());
        sqlx::query(
            "INSERT INTO control.identity_effect(wid,id,kind,ref,state,updated_at)
             VALUES($1,$2,$3,$4,'ready',$5)",
        )
        .bind(self.unified_wid()?)
        .bind(id)
        .bind(kind)
        .bind(reference)
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit("identity.maintenance");
        Ok(())
    }

    /// Capture only this mutation's revocations for immediate delivery after
    /// commit. A dropped response leaves the ordinary maintenance wake intact.
    pub async fn new_account_revocations(&mut self) -> Result<Vec<(String, Uuid, String)>> {
        sqlx::query_as(
            "SELECT id,split_part(id,':',2)::uuid,ref FROM control.identity_effect
             WHERE wid=$1 AND state='ready' AND NOT paused
             AND kind='revoked' AND starts_with(id,'account:') AND xmin=pg_current_xact_id()::text::xid",
        )
        .bind(self.unified_wid()?)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }

    /// Never claim legacy RPCs or consult the primary's session facts.
    pub async fn claim_account_change(
        &mut self,
        attempt: Uuid,
        only: Option<&str>,
        deferred: &[String],
    ) -> Result<Option<Change>> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "WITH picked AS (
               SELECT id FROM control.identity_effect
               WHERE wid=$1 AND state='ready' AND NOT paused AND due_ms<=$2
                 AND kind IN ('login','profile','rotated','revoked') AND starts_with(id,'account:')
                 AND ($3::text IS NULL OR id=$3) AND NOT (id=ANY($4::text[]))
               ORDER BY (kind='revoked') DESC,updated_at,queue_no LIMIT 1 FOR UPDATE SKIP LOCKED
             )
             UPDATE control.identity_effect f SET state='sending',updated_at=$2,dispatch_id=$5,dispatch_result=NULL
             FROM picked WHERE f.wid=$1 AND f.id=picked.id RETURNING f.id,f.kind,f.ref",
        )
        .bind(self.unified_wid()?)
        .bind(now())
        .bind(only)
        .bind(deferred)
        .bind(attempt)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(row.map(|(id, kind, reference)| Change {
            id,
            kind,
            reference,
            facts: None,
            session_version: None,
            instance: None,
        }))
    }
}
