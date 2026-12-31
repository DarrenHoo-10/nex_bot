use super::*;

pub struct UnifiedSignup<'a> {
    pub provider: &'a Provider,
    pub subject: &'a str,
    pub email_sha256: Option<&'a str>,
    pub display_name: &'a str,
    pub runtime_login: &'a str,
    pub workspace_epoch: u64,
}

impl PgWrite {
    /// Commit this allocation before calling W. The signed admin endpoint
    /// resolves the winning cut from PG, including after an ambiguous commit.
    pub async fn provision_unified_signup(
        &mut self,
        signup: UnifiedSignup<'_>,
    ) -> Result<AccountRoute> {
        let edge = self.unified_wid()?;
        let wid: Uuid = sqlx::query_scalar(
            "SELECT control.provision_unified_signup($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        )
        .bind(edge)
        .bind(&signup.provider.base)
        .bind(signup.subject)
        .bind(signup.email_sha256)
        .bind(signup.runtime_login)
        .bind(Uuid::new_v4())
        .bind(i64::try_from(signup.workspace_epoch).map_err(|_| CoreError::Invalid)?)
        .bind(signup.display_name)
        .bind(signup.provider.version)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        // A concurrent withdrawal or tombstone can win between the function
        // call and this read. Never pass a replacement binding to activation.
        self.account_return_route(wid)
            .await?
            .filter(|route| route.issuer == signup.provider.base && route.subject == signup.subject)
            .ok_or(CoreError::Forbidden)
    }

    /// Called only after W has acknowledged readiness and session issuance
    /// has locked and revalidated the active subject binding in this tx.
    pub async fn finish_unified_signup(&mut self, wid: Uuid) -> Result<bool> {
        let changed = sqlx::query(
            "UPDATE control.account_route SET signup_state='ready', updated_at=$3
             WHERE wid=$1 AND account_wid=$2 AND state='active' AND signup_state='pending'",
        )
        .bind(self.unified_wid()?)
        .bind(wid)
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(changed.rows_affected() == 1)
    }
}
