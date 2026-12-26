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
    pub async fn wecom_inventory_ready(&mut self, cut: Uuid, epoch: u64) -> Result<bool> {
        Ok(one!(self,"SELECT to_jsonb(cut_id) FROM control.wecom_cutover WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3",cut,epoch as i64).is_some())
    }

    pub async fn wecom_releases(&mut self, through: i64) -> Result<Vec<(String, String)>> {
        sqlx::query_as(
            "SELECT connector_id,wecom_bot_id FROM app.wecom_releases WHERE wid=$1 AND due_at<=$2
             ORDER BY due_at,connector_id LIMIT 32",
        )
        .bind(self.context().wid())
        .bind(through)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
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
                "UPDATE app.wecom_releases SET due_at=$4 WHERE wid=$1 AND connector_id=$2 AND wecom_bot_id=$3",
                connector,
                bot,
                now() + 15000
            );
        }
        Ok(())
    }
}
