use super::*;

/// No clear bearer is written. The old digest remains authoritative until
/// the client proves delivery by presenting the replacement.
pub struct Receipt {
    pub previous: String,
    pub replacement: String,
    pub target: Uuid,
    pub session: Session,
    pub expires: i64,
    pub reply: String,
}
impl<M: Send> PgTx<M> {
    pub async fn refresh_receipt(
        &mut self,
        digest: &str,
        presented: bool,
    ) -> Result<Option<Receipt>> {
        let sql = "SELECT previous,replacement,target_wid,session_id,version,expires,reply
                 FROM control.refresh_receipt WHERE wid=$1 AND expires>$3 AND
                 (($4 AND replacement=$2) OR (NOT $4 AND previous=$2))";
        let row = sqlx::query_as::<_, (String, String, Uuid, String, i64, i64, String)>(sql)
            .bind(self.context().wid())
            .bind(digest)
            .bind(now())
            .bind(presented)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        Ok(row.map(
            |(previous, replacement, target, id, v, expires, reply)| Receipt {
                previous,
                replacement,
                target,
                session: Session {
                    id,
                    version: v as u64,
                },
                expires,
                reply,
            },
        ))
    }
    pub async fn require_available(&mut self, wid: Uuid) -> Result<()> {
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.identity_effect
            WHERE wid=$1 AND kind='delete' AND ref=$2 AND state IN ('sending','unknown'))",
        )
        .bind(self.context().wid())
        .bind(wid.to_string())
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if held { Err(CoreError::Busy) } else { Ok(()) }
    }

    pub async fn legacy_deleted(&mut self, target: Uuid) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.identity
            WHERE wid=$1 AND target_wid=$2 AND revoked_at IS NOT NULL)
            OR EXISTS(SELECT FROM control.identity_effect WHERE wid=$1
                AND kind='delete' AND ref=$2::uuid::text AND state='done')",
        )
        .bind(self.context().wid())
        .bind(target)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
}
impl PgWrite {
    pub async fn stage_receipt(&mut self, r: &Receipt) -> Result<()> {
        sqlx::query(
            "INSERT INTO control.refresh_receipt VALUES($1,$2,$3,$4,$5,$6,$7,$8)
            ON CONFLICT(wid,previous) DO NOTHING",
        )
        .bind(self.context().wid())
        .bind(&r.previous)
        .bind(&r.replacement)
        .bind(r.target)
        .bind(&r.session.id)
        .bind(r.session.version as i64)
        .bind(r.expires)
        .bind(&r.reply)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    pub async fn consume_receipt(&mut self, r: &Receipt) -> Result<bool> {
        let n=sqlx::query("DELETE FROM control.refresh_receipt WHERE wid=$1 AND previous=$2 AND replacement=$3 AND expires>$4")
            .bind(self.context().wid()).bind(&r.previous).bind(&r.replacement).bind(now())
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        Ok(n == 1)
    }
}

impl<M: Send> PgTx<M> {
    pub async fn revoked_digest(&mut self, digest: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.revocation WHERE wid=$1 AND kind='session' AND digest=decode($2,'hex'))")
            .bind(self.context().wid()).bind(digest).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn enrolled(&mut self, target: Uuid) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.identity_effect WHERE wid=$1 AND id='enroll:'||$2 AND kind='enroll' AND state='done')")
            .bind(self.context().wid()).bind(target.to_string()).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    pub async fn enroll_legacy(
        &mut self,
        issuer: &str,
        subject: &str,
        primary: Uuid,
    ) -> Result<Uuid> {
        if self.signup_slot.is_some() {
            return Err(CoreError::Forbidden);
        }
        self.lock_owner().await?;
        match self.session_owner(issuer, subject, primary).await {
            Err(CoreError::NotFound) => {}
            other => return other,
        }
        let key = hash(&serde_json::to_string(&(issuer, subject)).map_err(|_| CoreError::Invalid)?);
        let target: Uuid = sqlx::query_scalar("SELECT control.allocate_legacy($1)")
            .bind(key)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let n = sqlx::query(
            "INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
            SELECT wid,$2,$3,$4,clock_timestamp(),1 FROM control.identity_provider
            WHERE wid=$1 AND connected AND base_url=$2",
        )
        .bind(self.context().wid())
        .bind(issuer)
        .bind(subject)
        .bind(target)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if n != 1 {
            return Err(CoreError::Forbidden);
        }
        let id = format!("enroll:{target}");
        self.start_identity_effect(&id, "enroll", &target.to_string())
            .await?;
        self.finish_identity_effect(&id, "done").await?;
        self.wecom_enroll_if_cutover(target).await?;
        Ok(target)
    }
}

impl<M: Send> PgTx<M> {
    pub async fn deletion_status(&mut self, id: Uuid, target: Uuid) -> Result<String> {
        sqlx::query_scalar("SELECT state FROM control.identity_effect WHERE wid=$1 AND id=$2 AND kind='delete' AND ref=$3")
            .bind(self.context().wid()).bind(id.to_string()).bind(target.to_string())
            .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)
    }
}
impl PgWrite {
    pub async fn release_isolation(&mut self, id: Uuid, wid: Uuid, evidence: &str) -> Result<()> {
        let n=sqlx::query("UPDATE control.identity_effect SET state='failed',updated_at=$4
              WHERE wid=$1 AND id=$2 AND ref=$3 AND kind='delete' AND state='unknown'
              AND EXISTS(SELECT FROM control.identity i WHERE i.wid=$1 AND i.target_wid::text=$3 AND i.revoked_at IS NULL)")
            .bind(self.context().wid()).bind(id.to_string()).bind(wid.to_string()).bind(now())
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        sqlx::query("UPDATE control.identity_effect SET state='done' WHERE wid=$1 AND id=$2 AND state='ready'")
            .bind(self.context().wid()).bind(format!("legacy_hold:{id}")).execute(self.connection()).await.map_err(db_error)?;
        let audit = format!("release:{id}");
        self.start_identity_effect(&audit, "release", &hash(evidence))
            .await?;
        self.finish_identity_effect(&audit, "done").await
    }
}
