//! Single-use admission for the temporary edge probe listener only.
use super::{PgStore, db_error, number};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct Window {
    pub host_boot: Uuid,
    pub boot: Uuid,
    pub issued_ms: i64,
    pub probe_deadline_ms: i64,
}

impl PgStore {
    /// No lease acquisition, renewal, business event or registration retry.
    /// Only a definite commit of a *new* row can admit this process.
    pub async fn consume_probe(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        window: Window,
    ) -> Result<()> {
        if !self.edge {
            return Err(CoreError::Forbidden);
        }
        self.matches(ctx, fence)?;
        let mut tx = self.begin(ctx, false).await?;
        sqlx::query("SET LOCAL synchronous_commit=on")
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        sqlx::query("SELECT control.bind_writer($1,$2,$3,$4)")
            .bind(fence.cut_id())
            .bind(number(fence.cut_epoch())?)
            .bind(fence.owner_boot())
            .bind(number(fence.epoch())?)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        let fresh: bool =
            sqlx::query_scalar("SELECT control.consume_probe($1,$2,$3,$4,$5,$6,$7,$8)")
                .bind(fence.cut_id())
                .bind(number(fence.cut_epoch())?)
                .bind(window.host_boot)
                .bind(window.boot)
                .bind(window.issued_ms)
                .bind(window.probe_deadline_ms)
                .bind(fence.owner_boot())
                .bind(number(fence.epoch())?)
                .fetch_one(&mut *tx)
                .await
                .map_err(
                    |e| match e.as_database_error().and_then(|d| d.code()).as_deref() {
                        Some("22023") => CoreError::Invalid,
                        _ => db_error(e),
                    },
                )?;
        if !fresh {
            return Err(CoreError::Conflict);
        }
        self.check_scope(ctx)?;
        tx.commit().await.map_err(|_| CoreError::UnknownEffect)
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
