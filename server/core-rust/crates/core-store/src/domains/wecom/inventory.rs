use super::*;
use crate::WriteTx;
use std::collections::BTreeSet;

impl<M: Send> PgTx<M> {
    async fn check_wecom_account(&mut self, cut: Uuid, epoch: i64, target: Uuid) -> Result<()> {
        let state = one!(
            self,
            "SELECT jsonb_build_object(
                 'participant', EXISTS(
                     SELECT FROM control.wecom_participant
                     WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3 AND target_wid=$4
                 ),
                 'deleted', EXISTS(
                     SELECT FROM control.identity i
                     WHERE i.wid=$1 AND i.target_wid=$4 AND i.revoked_at IS NOT NULL
                 ) OR EXISTS(
                     SELECT FROM control.identity_effect d
                     WHERE d.wid=$1 AND d.kind='delete' AND d.ref=$4::text AND d.state='done'
                 ),
                 'deleting', EXISTS(
                     SELECT FROM control.identity_effect d
                     WHERE d.wid=$1 AND d.kind='delete' AND d.ref=$4::text AND d.state IN ('sending','unknown')
                 )
             )",
            cut,
            epoch,
            target
        )
        .ok_or(CoreError::Forbidden)?;
        if state["participant"] != true || state["deleted"] == true {
            return Err(CoreError::Forbidden);
        }
        if state["deleting"] == true {
            return Err(CoreError::Busy);
        }
        Ok(())
    }
}

impl PgWrite {
    /// G only. This consumes the writer so even a late conflict rolls back
    /// all owners and the readiness marker together. Do no external I/O here.
    pub async fn install_wecom_inventory(
        mut self,
        expected: &BTreeSet<Uuid>,
        snapshot: &Inventory,
    ) -> Result<()> {
        if self.fence().cut_id() != snapshot.cut_id
            || self.fence().cut_epoch() != snapshot.cut_epoch
        {
            return Err(CoreError::StaleFence);
        }
        let digest = snapshot.validate(expected)?;
        let epoch = snapshot.cut_epoch as i64;
        if run!(
            self,
            "INSERT INTO control.wecom_cutover(wid,cut_id,cut_epoch,fingerprint)
                       VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
            snapshot.cut_id,
            epoch,
            &digest
        ) == 0
        {
            let prior = one!(
                self,
                "SELECT to_jsonb(fingerprint) FROM control.wecom_cutover
                                      WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3",
                snapshot.cut_id,
                epoch
            );
            if prior != Some(Value::String(digest)) {
                return Err(CoreError::InputMismatch);
            }
            // Replaying the original manifest cannot resurrect a released bot.
            return Ok(());
        }
        let at = self.validate_wecom_write_and_clock().await?;
        snapshot.validate_live(expected, at)?;
        // The validated manifest is complete for this edge. Only a new cut
        // replaces its registry. A conflict below rolls back the deletion too.
        run!(self, "DELETE FROM control.wecom_registry WHERE wid=$1");
        for (target, rows) in &snapshot.accounts {
            self.wecom_enroll_empty(*target).await?;
            for row in rows {
                let expires = (!row.verified).then_some(row.created_at.saturating_add(WINDOW));
                // Permanently pin every cutover entity's bot binding and original
                // provisional deadline (including already-expired rows that are
                // skipped from control.wecom_registry so other new entities may
                // claim the BotID).
                self.upsert_connector_fence(
                    snapshot.cut_id,
                    epoch,
                    *target,
                    &row.connector,
                    at,
                    bridge::FenceUpdate {
                        wecom_bot_id: &row.bot,
                        provisional_expires_at: expires,
                        max_generation: 0,
                        released_generation: 0,
                        active_claim_op_id: None,
                    },
                )
                .await?;
                if expires.is_some_and(|t| t <= at) {
                    continue;
                }
                if run!(
                    self,
                    "INSERT INTO control.wecom_registry
                      (wid,wecom_bot_id,target_wid,connector_id,expires_at)
                     VALUES($1,$2,$3,$4,$5)
                     ON CONFLICT(wid,wecom_bot_id) DO NOTHING",
                    &row.bot,
                    target,
                    &row.connector,
                    expires
                ) != 1
                {
                    return Err(invalid(DUPLICATE));
                }
            }
        }
        self.commit().await?;
        Ok(())
    }

    /// Called by D02 in the creation transaction of a genuinely new account.
    /// The manifest FK closes this path before the initial snapshot commits.
    pub async fn wecom_enroll_empty(&mut self, target: Uuid) -> Result<()> {
        let cut = self.fence().cut_id();
        let epoch = self.fence().cut_epoch() as i64;
        run!(
            self,
            "INSERT INTO control.wecom_participant(wid,cut_id,cut_epoch,target_wid)
                    VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
            cut,
            epoch,
            target
        );
        Ok(())
    }

    /// Atomically enroll a newly created legacy account into the active WeCom
    /// cutover roster when `control.wecom_cutover` has already been installed.
    /// In isolated fixtures without a WeCom cutover this is a clean no-op.
    pub async fn wecom_enroll_if_cutover(&mut self, target: Uuid) -> Result<bool> {
        let cut = self.fence().cut_id();
        let epoch = self.fence().cut_epoch() as i64;
        run!(
            self,
            "INSERT INTO control.wecom_participant(wid,cut_id,cut_epoch,target_wid)
             SELECT wid,cut_id,cut_epoch,$4 FROM control.wecom_cutover
             WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3
             ON CONFLICT DO NOTHING",
            cut,
            epoch,
            target
        );
        self.wecom_has_participant(target).await
    }

    pub async fn wecom_has_participant(&mut self, target: Uuid) -> Result<bool> {
        let cut = self.fence().cut_id();
        let epoch = self.fence().cut_epoch() as i64;
        Ok(one!(
            self,
            "SELECT to_jsonb(target_wid) FROM control.wecom_participant
             WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3 AND target_wid=$4",
            cut,
            epoch,
            target
        )
        .is_some())
    }

    /// Release all global WeCom registry leases held by a legacy account ONLY
    /// when deletion is confirmed (`delete='done'`, `identity.revoked_at`, and
    /// `deleted_subjects`). Callers must only invoke this after N has confirmed
    /// stopping/quarantining the workspace for `deletion_id`.
    pub async fn wecom_release_deleted_account(
        &mut self,
        target: Uuid,
        deletion_id: Uuid,
    ) -> Result<u64> {
        Ok(run!(
            self,
            "DELETE FROM control.wecom_registry r
             WHERE r.wid=$1 AND r.target_wid=$2
               AND EXISTS (
                 SELECT FROM control.identity_effect d
                 WHERE d.wid=r.wid AND d.id=$3 AND d.kind='delete'
                   AND d.ref=r.target_wid::text AND d.state='done'
               )
               AND EXISTS (
                 SELECT FROM control.identity i
                 JOIN control.deleted_subjects ds
                   ON ds.wid=i.wid AND ds.issuer=i.issuer AND ds.subject=i.subject
                 WHERE i.wid=r.wid AND i.target_wid=r.target_wid AND i.revoked_at IS NOT NULL
               )",
            target,
            deletion_id.to_string()
        ))
    }

    pub(super) async fn require_wecom_account(&mut self, target: Uuid) -> Result<()> {
        let cut = self.fence().cut_id();
        let epoch = self.fence().cut_epoch() as i64;
        self.check_wecom_account(cut, epoch, target).await
    }
}

impl crate::postgres::PgRead {
    pub async fn wecom_require_participant(&mut self, target: Uuid) -> Result<()> {
        let cut = self.cut_id();
        let epoch = self.context().cut_epoch() as i64;
        self.check_wecom_account(cut, epoch, target).await
    }

    pub async fn wecom_has_registry_rows(&mut self, target: Uuid) -> Result<bool> {
        Ok(one!(
            self,
            "SELECT to_jsonb(wecom_bot_id) FROM control.wecom_registry
             WHERE wid=$1 AND target_wid=$2 LIMIT 1",
            target
        )
        .is_some())
    }

    /// Confirmed-deleted legacy accounts that still retain entries in
    /// `control.wecom_registry`, keyset-paginated by `target_wid > after` so
    /// failing accounts at the front cannot starve later accounts. Excludes
    /// `sending`, `unknown`, and `failed` deletions so isolated/unconfirmed
    /// accounts are never released early.
    pub async fn wecom_deleted_pending(
        &mut self,
        after: Uuid,
        limit: i64,
    ) -> Result<Vec<(Uuid, Uuid)>> {
        let limit = limit.clamp(1, 64);
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT target_wid, id FROM (
                 SELECT DISTINCT ON (r.target_wid) r.target_wid, d.id
                 FROM control.wecom_registry r
                 JOIN control.identity_effect d
                   ON d.wid=r.wid AND d.kind='delete' AND d.state='done'
                  AND d.ref=r.target_wid::text
                 JOIN control.identity i
                   ON i.wid=r.wid AND i.target_wid=r.target_wid AND i.revoked_at IS NOT NULL
                 JOIN control.deleted_subjects ds
                   ON ds.wid=i.wid AND ds.issuer=i.issuer AND ds.subject=i.subject
                 WHERE r.wid=$1 AND r.target_wid>$2
                 ORDER BY r.target_wid, d.updated_at DESC, d.id
             ) pending
             ORDER BY target_wid
             LIMIT $3",
        )
        .bind(self.context().wid())
        .bind(after)
        .bind(limit)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .filter_map(|(target, id)| Uuid::parse_str(&id).ok().map(|del| (target, del)))
            .collect())
    }

    pub async fn wecom_verified(
        &mut self,
        target: Uuid,
        after: &str,
    ) -> Result<Vec<(String, String)>> {
        sqlx::query_as(
            "SELECT r.wecom_bot_id,r.connector_id FROM control.wecom_registry r
            JOIN control.wecom_participant p ON p.wid=r.wid AND p.target_wid=r.target_wid
            WHERE r.wid=$1 AND p.cut_id=$2 AND p.cut_epoch=$3 AND r.target_wid=$4
            AND r.expires_at IS NULL AND r.wecom_bot_id>$5 ORDER BY r.wecom_bot_id LIMIT 64",
        )
        .bind(self.context().wid())
        .bind(self.cut_id())
        .bind(self.context().cut_epoch() as i64)
        .bind(target)
        .bind(after)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn wecom_check_registry(
        &mut self,
        target: Uuid,
        op: &str,
        account: &str,
        id: &str,
    ) -> Result<()> {
        self.wecom_require_participant(target).await?;
        let cut = self.cut_id();
        let epoch = self.context().cut_epoch() as i64;
        self.wecom_check_owner(cut, epoch, target, op, account, id)
            .await
    }

    pub async fn wecom_inventory_ready(&mut self, cut: Uuid, epoch: u64) -> Result<bool> {
        Ok(one!(self,"SELECT to_jsonb(cut_id) FROM control.wecom_cutover WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3",cut,epoch as i64).is_some())
    }

    pub async fn wecom_idle_delay(&mut self, at: i64) -> Result<u64> {
        let due: Option<i64> =
            sqlx::query_scalar("SELECT min(due_at) FROM app.wecom_releases WHERE wid=$1")
                .bind(self.context().wid())
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
        Ok(due.map_or(300_000, |t| {
            t.saturating_sub(at).clamp(1000, 300_000) as u64
        }))
    }

    pub async fn wecom_releases(
        &mut self,
        through: i64,
        running: &[String],
    ) -> Result<Vec<(String, String)>> {
        sqlx::query_as(
            "SELECT connector_id,wecom_bot_id FROM app.wecom_releases WHERE wid=$1 AND due_at<=$2
             AND connector_id <> ALL($3) ORDER BY due_at,connector_id LIMIT 32",
        )
        .bind(self.context().wid())
        .bind(through)
        .bind(running)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
    /// Include disabled apps and apps whose assistant has been removed.
    /// Use the existing stop-before-release queue and its backoff.
    pub async fn wecom_reconcile(&mut self, bot: &str, connector: &str) -> Result<bool> {
        Ok(run!(
            self,
            "INSERT INTO app.wecom_releases(wid,connector_id,wecom_bot_id)
                   SELECT $1,$2,$3 WHERE NOT EXISTS(SELECT FROM app.personal_wecom_apps
                   WHERE wid=$1 AND connector_id=$2 AND wecom_bot_id=$3)
                   ON CONFLICT DO NOTHING",
            connector,
            bot
        ) == 1)
    }
    // A new save is an explicit request to finish a previously abandoned
    // release. Never bypass the supervisor's receiver shutdown barrier.
    pub async fn wecom_retry_release(&mut self, bot: &str) -> Result<bool> {
        Ok(run!(
            self,
            "UPDATE app.wecom_releases SET failures=0,due_at=0
                      WHERE wid=$1 AND wecom_bot_id=$2 AND failures>=6",
            bot
        ) > 0)
    }

    pub async fn wecom_release_result(
        &mut self,
        connector: &str,
        bot: &str,
        acknowledged: bool,
    ) -> Result<()> {
        if acknowledged {
            run!(
                self,
                "DELETE FROM app.wecom_releases WHERE wid=$1 AND connector_id=$2 AND wecom_bot_id=$3",
                connector,
                bot
            );
        } else {
            run!(
                self,
                "UPDATE app.wecom_releases SET failures=failures+1,
                 due_at=CASE WHEN failures>=5 THEN 9223372036854775807
                             ELSE $4::bigint+(15000::bigint << failures) END
                 WHERE wid=$1 AND connector_id=$2 AND wecom_bot_id=$3 AND failures<6",
                connector,
                bot,
                now()
            );
        }
        Ok(())
    }
}
