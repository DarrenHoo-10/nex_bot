use super::*;

impl DueRun {
    pub(super) async fn discard_stale_digest(&self, tx: &mut PgWrite, at: i64) -> Result<bool> {
        if self.reason.as_deref() != Some("digest") {
            return Ok(false);
        }
        let obsolete: bool = val!(
            tx,
            "SELECT EXISTS(SELECT FROM app.tasks
             WHERE id=$1 AND conversation_id=$2 AND version=$3 AND ended_at IS NOT NULL
               AND (status <> 'succeeded' OR ended_at < $4))",
            &self.task,
            &self.conversation,
            self.version,
            at.saturating_sub(3 * DAY)
        );
        if obsolete {
            self.discard_maintenance(tx).await?;
        }
        Ok(obsolete)
    }

    pub(super) async fn discard_maintenance(&self, tx: &mut PgWrite) -> Result<()> {
        exec!(
            tx,
            "DELETE FROM app.runtime_maintenance_due WHERE conversation_id=$1
             AND generation=$2 AND due_ms=$3 AND reason=$4 AND estimate=$5",
            &self.conversation,
            self.generation,
            self.due,
            &self.reason,
            self.estimate
        );
        Ok(())
    }

    pub(super) async fn pause_model(
        &self,
        tx: &mut PgWrite,
        connection: Option<&str>,
    ) -> Result<()> {
        let changed = exec!(
            tx,
            "UPDATE app.runtime_maintenance_due
             SET due_ms=$6, paused_connection=$7
             WHERE conversation_id=$1 AND generation=$2 AND due_ms=$3 AND reason=$4 AND estimate=$5",
            &self.conversation,
            self.generation,
            self.due,
            &self.reason,
            self.estimate,
            i64::MAX,
            connection.unwrap_or_default()
        );
        if changed == 1 {
            eprintln!("runtime maintenance paused stage=model_selection category=invalid_config");
        }
        Ok(())
    }
}

impl PgWrite {
    /// Recheck only configuration pauses. Do not revive a retired conversation
    /// or reset a compaction failure's cooldown. A wake never rewrites the pin.
    pub(crate) async fn wake_model_maintenance(&mut self, connection: Option<&str>) -> Result<()> {
        let changed = exec!(
            self,
            "UPDATE app.runtime_maintenance_due
             SET paused_connection=NULL, due_ms=$2, generation=generation+1
             WHERE wid=app.current_wid() AND paused_connection IS NOT NULL AND due_ms=$3
               AND ($1::text IS NULL OR paused_connection='' OR paused_connection=$1)",
            connection,
            now(),
            i64::MAX
        );
        if changed > 0 {
            self.notify_on_commit(MAINTAIN);
        }
        Ok(())
    }
}
