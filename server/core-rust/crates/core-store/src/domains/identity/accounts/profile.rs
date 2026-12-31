use super::*;

impl<M: Send> PgTx<M> {
    async fn account_is_local_owner(&mut self, account_wid: Uuid) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM control.account_route a
                JOIN control.identity_provider p
                  ON p.wid=a.wid AND p.id=1 AND p.connected AND p.base_url=a.issuer
                JOIN control.external_identities e
                  ON e.wid=p.wid AND e.id=p.external_identity_id
                 AND e.issuer=a.issuer AND e.subject=a.subject AND e.user_id='local-owner'
                WHERE a.wid=$1 AND a.account_wid=$2
            )",
        )
        .bind(self.unified_wid()?)
        .bind(account_wid)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn account_subject_deleted(&mut self, issuer: &str, subject: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM control.deleted_subjects
                WHERE wid=$1 AND issuer=$2 AND subject=$3
            )",
        )
        .bind(self.unified_wid()?)
        .bind(issuer)
        .bind(subject)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn account_profile(
        &mut self,
        account_wid: Uuid,
        fallback_display: &str,
        fallback_email: Option<&str>,
    ) -> Result<Profile> {
        let is_local_owner = self.account_is_local_owner(account_wid).await?;
        let user_id = if is_local_owner {
            "local-owner".to_owned()
        } else {
            format!("account:{account_wid}")
        };
        self.account_profile_for(
            account_wid,
            &user_id,
            is_local_owner,
            fallback_display,
            fallback_email,
        )
        .await
    }

    async fn account_profile_for(
        &mut self,
        account_wid: Uuid,
        user_id: &str,
        is_local_owner: bool,
        fallback_display: &str,
        fallback_email: Option<&str>,
    ) -> Result<Profile> {
        let w = self.unified_wid()?;
        let row: Option<(String, Option<String>, Option<String>, i64)> = sqlx::query_as(
            "SELECT display_name,nickname,email,version FROM control.users
             WHERE wid=$1 AND id=$2",
        )
        .bind(w)
        .bind(user_id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let (display, nick, mail, version) = match row {
            Some((display, nick, mail, version)) => (
                display,
                nick,
                mail.or_else(|| fallback_email.map(str::to_owned)),
                version,
            ),
            None => (
                fallback_display.to_owned(),
                None,
                fallback_email.map(str::to_owned),
                1,
            ),
        };
        let (n, first): (i64, Option<i64>) = sqlx::query_as(
            "SELECT count(*),min(changed_at) FROM control.user_nickname_changes
             WHERE wid=$1 AND user_id=$2 AND changed_at>$3",
        )
        .bind(w)
        .bind(user_id)
        .bind(now() - MONTH)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let nick = nick.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let onboarding = if is_local_owner && nick.is_none() {
            let raw: Option<String> = sqlx::query_scalar(
                "SELECT value_json FROM control.user_preferences
                 WHERE wid=$1 AND key='user.nickname.onboarding'",
            )
            .bind(w)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .filter(|v| v["pending"] == true)
        } else if !is_local_owner
            && nick.is_none()
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM control.account_route a
                   WHERE wid=$1 AND account_wid=$2 AND to_jsonb(a)->>'signup_state' IS NOT NULL)",
            )
            .bind(w)
            .bind(account_wid)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?
        {
            // Per-account onboarding ends with the first custom nickname.
            // The singleton preference belongs to G's original local owner.
            Some(serde_json::json!({"suggestedNickname":display}))
        } else {
            None
        };
        let used = n as u32;
        Ok(Profile {
            nickname: nick
                .map(str::to_owned)
                .unwrap_or_else(|| default_name(&display, mail.as_deref().unwrap_or_default())),
            is_custom: nick.is_some(),
            needs_nickname: onboarding.is_some(),
            suggested_nickname: onboarding
                .and_then(|v| v["suggestedNickname"].as_str().and_then(suggested_nickname)),
            version,
            quota: NicknameQuota {
                used,
                limit: 3,
                remaining: 3u32.saturating_sub(used),
                reset_at: first.filter(|_| used >= 3).map(|t| t + MONTH),
                window: QuotaWindow::Month,
            },
        })
    }
}

impl PgWrite {
    pub async fn account_rename(
        &mut self,
        account_wid: Uuid,
        session: &Session,
        value: &Value,
        fallback_display: &str,
        fallback_email: Option<&str>,
    ) -> Result<Profile> {
        let name = nickname(value)?;
        let w = self.unified_wid()?;
        let route_state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM control.account_route
             WHERE wid=$1 AND account_wid=$2 FOR UPDATE",
        )
        .bind(w)
        .bind(account_wid)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        match route_state.as_deref() {
            Some("active") => {}
            Some("draining") => return Err(CoreError::Busy),
            Some("disabled") => return Err(CoreError::Forbidden),
            Some(_) => return Err(CoreError::Internal),
            None => return Err(CoreError::Unauthorized),
        }
        let live = self
            .lookup_account_session_by_id(account_wid, session)
            .await?
            .ok_or(CoreError::Unauthorized)?;
        match live.state {
            AccountRouteState::Active => {}
            AccountRouteState::Draining => return Err(CoreError::Busy),
            AccountRouteState::Disabled => return Err(CoreError::Forbidden),
        }
        let is_local_owner = self.account_is_local_owner(account_wid).await?;
        let user_id = if is_local_owner {
            "local-owner".to_owned()
        } else {
            format!("account:{account_wid}")
        };
        let initial_display = default_name(fallback_display, fallback_email.unwrap_or_default());
        sqlx::query(
            "INSERT INTO control.users(wid,id,display_name,status,created_at,version,nickname,email)
             VALUES($1,$2,$3,'active',$4,1,NULL,$5)
             ON CONFLICT(wid,id) DO NOTHING",
        )
        .bind(w)
        .bind(&user_id)
        .bind(&initial_display)
        .bind(now())
        .bind(fallback_email)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "SELECT 1 FROM control.users
             WHERE wid=$1 AND id=$2 AND status='active' FOR UPDATE",
        )
        .bind(w)
        .bind(&user_id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Busy)?;
        let p = self
            .account_profile_for(
                account_wid,
                &user_id,
                is_local_owner,
                fallback_display,
                fallback_email,
            )
            .await?;
        if p.needs_nickname {
            if is_local_owner {
                self.nickname_onboarding(None).await?;
            }
            let audit = Uuid::new_v4().to_string();
            let metadata = serde_json::json!({
                "version": p.version + 1,
                "used": p.quota.used,
                "limit": p.quota.limit,
                "onboarding": true
            });
            self.start_identity_effect(&audit, "user.nickname.update", &metadata.to_string())
                .await?;
            self.finish_identity_effect(&audit, "done").await?;
        } else {
            if name == p.nickname {
                return Ok(p);
            }
            if p.quota.used >= 3 {
                return Err(CoreError::NicknameRateLimited(p.quota));
            }
            sqlx::query(
                "INSERT INTO control.user_nickname_changes(wid,id,user_id,nickname,changed_at)
                 VALUES($1,$2,$3,$4,$5)",
            )
            .bind(w)
            .bind(Uuid::new_v4().to_string())
            .bind(&user_id)
            .bind(name)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        sqlx::query(
            "UPDATE control.users SET nickname=$3,display_name=$3,version=version+1
             WHERE wid=$1 AND id=$2",
        )
        .bind(w)
        .bind(&user_id)
        .bind(name)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.queue_account_change(account_wid, "profile", &(p.version + 1).to_string())
            .await?;
        self.account_profile_for(
            account_wid,
            &user_id,
            is_local_owner,
            fallback_display,
            fallback_email,
        )
        .await
    }
}
