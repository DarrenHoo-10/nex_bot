use super::*;
use crate::domains::teams::Work;

impl crate::postgres::PgRead {
    /// A live workspace alone cannot authorize the next registration.
    /// Recovery may already have settled the first image's operation.
    pub async fn cli_check_registering(
        &mut self,
        op: &str,
        socket: Uuid,
        boot: Uuid,
    ) -> Result<()> {
        let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_bridge_images b
            JOIN app.cli_op_receipts r USING(wid,op_id,socket)
            JOIN app.cli_agent_ops d ON (d.wid,d.id)=(b.wid,b.op_id)
            JOIN app.outbox o ON (o.wid,o.effect_key,o.attempt_id)=(b.wid,b.effect_key,b.attempt_id)
            WHERE b.wid=app.current_wid() AND b.op_id=$1 AND b.socket=$2 AND b.owner_boot=$3
            AND b.phase='registering' AND b.next_check>$4 AND r.deadline>$4 AND r.reply IS NULL
            AND d.status='sent' AND o.kind='cli.team' AND o.state='sending' AND o.claim_until>clock_timestamp())")
            .bind(op).bind(socket).bind(boot).bind(now_ms()).fetch_one(self.connection()).await.map_err(db_error)?;
        if !live {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

impl PgWrite {
    // Only inserts can acquire this ownership. A path from an existing image
    // can never be attached to a new attempt and then removed on a rejection.
    pub async fn cli_stage_bridge(
        &mut self,
        work: &Work,
        op: &str,
        socket: Uuid,
        copies: &[(String, Image)],
        producer_deadline: i64,
    ) -> Result<()> {
        let (effect, attempt) = work.bot_send_attempt()?;
        let boot = self.fence().owner_boot();
        let now = now_ms();
        // This deadline belongs to one actual producer, receipt and outbox
        // attempt. Neither a slow registration nor recovery can extend it.
        let until: i64 = sqlx::query_scalar(
            "SELECT least($5::bigint, r.deadline,
                    floor(extract(epoch FROM o.claim_until)*1000)::bigint)
                FROM app.cli_op_receipts r JOIN app.outbox o ON o.wid=r.wid
                WHERE r.wid=app.current_wid() AND r.op_id=$1 AND r.socket=$2 AND r.reply IS NULL
                AND o.effect_key=$3 AND o.attempt_id=$4 AND o.kind='cli.team'
                AND o.state='sending' AND o.claim_until IS NOT NULL",
        )
        .bind(op)
        .bind(socket)
        .bind(effect)
        .bind(attempt)
        .bind(producer_deadline)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Conflict)?;
        if until <= now {
            return Err(CoreError::Timeout);
        }
        for (source, image) in copies {
            self.cli_save_image(image).await?;
            sqlx::query("INSERT INTO app.cli_bridge_images
                (wid,id,source_id,op_id,socket,owner_boot,effect_key,attempt_id,phase,next_check,expires_at)
                VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,'registering',$8,$9)")
                .bind(&image.id).bind(source).bind(op).bind(socket).bind(boot)
                .bind(effect).bind(attempt).bind(until).bind(now+3_900_000)
                .execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }

    // The only transition that permits entering the socket writer. The
    // local copies remain private until it accepts (or may have accepted).
    pub async fn cli_arm_bridge(
        &mut self,
        op: &str,
        socket: Uuid,
        copies: &[(String, Image)],
    ) -> Result<()> {
        let boot = self.fence().owner_boot();
        for (source, image) in copies {
            let changed = sqlx::query("UPDATE app.cli_bridge_images b SET phase='armed'
                FROM app.cli_agent_ops o JOIN app.cli_op_receipts r ON (r.wid,r.op_id)=(o.wid,o.id)
                JOIN app.cli_team_deliveries d ON (d.wid,d.op_id)=(o.wid,o.id) AND d.operation='bot-send'
                WHERE b.wid=app.current_wid() AND b.id=$1 AND b.source_id=$2 AND b.op_id=$3
                AND b.socket=$4 AND b.owner_boot=$5 AND b.phase='registering'
                AND (o.wid,o.id)=(b.wid,b.op_id) AND o.status='sent' AND r.socket=b.socket
                AND r.reply IS NULL AND r.deadline>$6 AND b.next_check>$6
                AND EXISTS(SELECT FROM app.outbox x WHERE x.wid=b.wid AND x.effect_key=b.effect_key
                    AND x.attempt_id=b.attempt_id AND x.state='sending')")
                .bind(&image.id).bind(source).bind(op).bind(socket).bind(boot).bind(now_ms())
                .execute(self.connection()).await.map_err(db_error)?;
            if changed.rows_affected() != 1 {
                return Err(CoreError::Conflict);
            }
        }
        Ok(())
    }

    pub async fn cli_admit_bridge(&mut self, op: &str, socket: Uuid) -> Result<()> {
        self.lock_workflow().await?;
        sqlx::query("WITH used AS (DELETE FROM app.cli_bridge_images
            WHERE wid=app.current_wid() AND op_id=$1 AND socket=$2 AND phase='armed' RETURNING wid,id)
            UPDATE app.cli_agent_images i SET published=1 FROM used
            WHERE (i.wid,i.id)=(used.wid,used.id)")
            .bind(op).bind(socket).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }

    pub(crate) async fn cli_discard_bridge(&mut self, op: &str, socket: Uuid) -> Result<()> {
        // Called only after the matching producer and both receipts have
        // established non-delivery. The G debt is atomic with W denial.
        sqlx::query("WITH rejected AS (UPDATE app.cli_bridge_images SET phase='revoke',next_check=0
            WHERE wid=app.current_wid() AND op_id=$1 AND socket=$2 AND phase IN ('registering','armed')
            RETURNING wid,id)
            DELETE FROM app.cli_agent_images i USING rejected b
            WHERE (i.wid,i.id)=(b.wid,b.id) AND i.published=0 AND i.object_key IS NULL
            AND NOT EXISTS(SELECT FROM app.cli_history_images h WHERE h.wid=i.wid AND h.file_id=i.id)")
            .bind(op).bind(socket).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }

    pub async fn cli_bridge_revocations(&mut self, op: Option<&str>) -> Result<Vec<String>> {
        self.lock_workflow().await?;
        let now = now_ms();
        // Keep retrying until G confirms a terminal revocation, or until
        // registration can no longer produce a usable ticket.
        sqlx::query(
            "DELETE FROM app.cli_bridge_images WHERE wid=app.current_wid()
            AND id IN(SELECT id FROM app.cli_bridge_images WHERE wid=app.current_wid()
            AND phase='revoke' AND expires_at<=$1 LIMIT 32)",
        )
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query_scalar(
            "SELECT id FROM app.cli_bridge_images
            WHERE wid=app.current_wid() AND phase='revoke' AND next_check<=$1 AND expires_at>$1
            AND ($2::text IS NULL OR op_id=$2) ORDER BY next_check,id LIMIT 5",
        )
        .bind(now)
        .bind(op)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn cli_finish_revocations(
        &mut self,
        ids: &[String],
        failed: &[String],
    ) -> Result<()> {
        self.lock_workflow().await?;
        // Selection alone is not an attempt. Advance only actual failed RPCs.
        sqlx::query(
            "UPDATE app.cli_bridge_images SET next_check=$2 WHERE wid=app.current_wid()
           AND phase='revoke' AND id=ANY($1)",
        )
        .bind(failed)
        .bind(now_ms() + 60_000)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "DELETE FROM app.cli_bridge_images WHERE wid=app.current_wid()
            AND phase='revoke' AND id=ANY($1)",
        )
        .bind(ids)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub(crate) async fn cli_recover_bridge(&mut self, c: &WorkspaceCipher) -> Result<bool> {
        self.lock_workflow().await?;
        let boot = self.fence().owner_boot();
        let now = now_ms();
        let due: Vec<(String, Uuid, String, Uuid, String)> = sqlx::query_as(
            "SELECT DISTINCT op_id,socket,effect_key,attempt_id,phase
            FROM app.cli_bridge_images WHERE wid=app.current_wid() AND phase<>'revoke'
            AND (owner_boot<>$1 OR (phase='registering' AND next_check<=$2)) LIMIT 4",
        )
        .bind(boot)
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (op, socket, effect, attempt, phase) in &due {
            if phase == "armed" {
                // Only takeover fences a possibly live producer. An elapsed
                // registration deadline cannot overrule a later FIFO rejection.
                self.cli_admit_bridge(op, *socket).await?;
            } else {
                self.team_recover_bridge(c, op, *socket, effect, *attempt)
                    .await?;
            }
        }
        Ok(due.len() == 4)
    }
}
