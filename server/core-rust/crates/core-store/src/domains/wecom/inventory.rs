use super::*;
use crate::WriteTx;
use std::collections::BTreeSet;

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
        // The validated manifest is complete for this edge. Only a new cut
        // replaces its registry. A conflict below rolls back the deletion too.
        run!(self, "DELETE FROM control.wecom_registry WHERE wid=$1");
        let now = now();
        for (target, rows) in &snapshot.accounts {
            self.wecom_enroll_empty(*target).await?;
            for row in rows {
                let expires = (!row.verified).then_some(row.created_at + WINDOW);
                if expires.is_some_and(|t| t <= now) {
                    continue;
                }
                if run!(self, "INSERT INTO control.wecom_registry AS r
                      (wid,wecom_bot_id,target_wid,connector_id,expires_at) VALUES($1,$2,$3,$4,$5)
                      ON CONFLICT(wid,wecom_bot_id) DO UPDATE SET
                        target_wid=excluded.target_wid,connector_id=excluded.connector_id,
                        expires_at=CASE WHEN r.expires_at IS NULL THEN NULL ELSE excluded.expires_at END
                      WHERE (r.target_wid=excluded.target_wid AND r.connector_id=excluded.connector_id) OR r.expires_at<=$6",
                    &row.bot,target,&row.connector,expires,now) != 1 {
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

    pub(super) async fn require_wecom_account(&mut self, target: Uuid) -> Result<()> {
        let cut = self.fence().cut_id();
        let epoch = self.fence().cut_epoch() as i64;
        one!(
            self,
            "SELECT to_jsonb(target_wid) FROM control.wecom_participant
                   WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3 AND target_wid=$4",
            cut,
            epoch,
            target
        )
        .ok_or(CoreError::Forbidden)?;
        Ok(())
    }
}

impl crate::postgres::PgRead {
    pub async fn wecom_verified(
        &mut self,
        fence: &core_domain::access::WriteFence,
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
        .bind(fence.cut_id())
        .bind(fence.cut_epoch() as i64)
        .bind(target)
        .bind(after)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn wecom_check_registry(
        &mut self,
        fence: &core_domain::access::WriteFence,
        target: Uuid,
        op: &str,
        account: &str,
        id: &str,
    ) -> Result<()> {
        one!(
            self,
            "SELECT to_jsonb(target_wid) FROM control.wecom_participant
                   WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3 AND target_wid=$4",
            fence.cut_id(),
            fence.cut_epoch() as i64,
            target
        )
        .ok_or(CoreError::Forbidden)?;
        self.wecom_check_owner(target, op, account, id).await
    }

    pub async fn wecom_inventory_ready(&mut self, cut: Uuid, epoch: u64) -> Result<bool> {
        Ok(one!(self,"SELECT to_jsonb(cut_id) FROM control.wecom_cutover WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3",cut,epoch as i64).is_some())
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
