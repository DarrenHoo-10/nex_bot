//! D06 owns the transaction. D19 disconnects after commit and reuses the
//! same bounded history drain as an application removed by its owner.
use super::*;
use core_domain::domains::bots::{Cleaner, Cleanup, CleanupOwner, Page, Pending, Phase};

pub struct FeishuCleanup;
impl FeishuCleanup {
    pub fn registration() -> (CleanupOwner, std::sync::Arc<dyn Cleaner<PgWrite>>) {
        (CleanupOwner::D19, std::sync::Arc::new(Self))
    }
}
impl Cleaner<PgWrite> for FeishuCleanup {
    fn clean<'a>(&'a self, tx: &'a mut PgWrite, page: Cleanup<'a>) -> Pending<'a, Page> {
        Box::pin(async move {
            if page.phase != Phase::Finish {
                return Err(CoreError::Invalid);
            }
            tx.lock_workflow().await?;
            let w = tx.context().wid();
            let bot = page.bot;
            if val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND status='active' FOR UPDATE)",
                w,
                bot
            ) {
                return Err(CoreError::Conflict);
            }
            exec!(
                tx,
                "DELETE FROM app.feishu_reply_cursors WHERE wid=$1 AND bot_id=$2",
                w,
                bot
            );
            exec!(tx,"DELETE FROM app.feishu_flows WHERE wid=$1 AND ((kind='register' AND owner_id=$2)
                OR (kind='user-auth' AND owner_id IN (SELECT connector_id FROM app.personal_feishu_apps WHERE wid=$1 AND bot_id=$2)))",w,bot);
            let results: Vec<String> = sqlx::query_scalar(
                "WITH chosen AS (
                    SELECT r.call_id FROM app.feishu_tool_results r
                    JOIN app.tool_calls t ON (t.wid,t.id)=(r.wid,r.call_id)
                    WHERE r.wid=$1 AND t.bot_id=$2
                    ORDER BY r.call_id LIMIT 64 FOR UPDATE OF r
                )
                DELETE FROM app.feishu_tool_results r USING chosen c
                WHERE r.wid=$1 AND r.call_id=c.call_id
                RETURNING r.call_id",
            )
            .bind(w)
            .bind(bot)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
            if results.len() == 64 {
                return Ok(Page {
                    next: results.last().map(|id| format!("results:{id}")),
                });
            }
            let removed:Vec<String>=sqlx::query_scalar("WITH chosen AS (
                SELECT connector_id FROM app.personal_feishu_apps WHERE wid=$1 AND bot_id=$2
                ORDER BY connector_id LIMIT 64 FOR UPDATE
            ), retired AS (
                DELETE FROM app.personal_feishu_apps a USING chosen c
                WHERE a.wid=$1 AND a.bot_id=$2 AND a.connector_id=c.connector_id RETURNING a.app_id,a.connector_id
            ), connectors AS (
                DELETE FROM app.personal_connectors WHERE wid=$1 AND kind='feishu' AND id IN (SELECT connector_id FROM retired)
            ), queued AS (
                INSERT INTO app.feishu_cleanup(wid,app_id) SELECT $1,app_id FROM retired ON CONFLICT DO NOTHING
            ) SELECT app_id FROM retired ORDER BY app_id")
                .bind(w).bind(bot).fetch_all(tx.connection()).await.map_err(db_error)?;
            if !removed.is_empty() {
                tx.notify_on_commit(PRIVATE);
                tx.notify_on_commit("feishu.maintenance");
            }
            if removed.len() == 64 {
                return Ok(Page {
                    next: removed.last().cloned(),
                });
            }
            // Revoke only this workspace's shared destinations. The control
            // plane application and other workspace bindings are untouched.
            let shared:Vec<String>=sqlx::query_scalar("WITH retired AS (
                DELETE FROM app.feishu_shared_apps WHERE wid=$1 AND bot_id=$2
                AND connector_id IN (SELECT connector_id FROM app.feishu_shared_apps
                   WHERE wid=$1 AND bot_id=$2 ORDER BY connector_id LIMIT 64) RETURNING app_id,connector_id
            ), connectors AS (
                DELETE FROM app.personal_connectors WHERE wid=$1 AND kind='feishu' AND id IN (SELECT connector_id FROM retired)
            ), queued AS (
                INSERT INTO app.feishu_cleanup(wid,app_id) SELECT $1,app_id FROM retired ON CONFLICT DO NOTHING
            ), revoked AS (
                DELETE FROM app.feishu_subscriptions WHERE wid=$1 AND app_id IN (SELECT app_id FROM retired)
            ), detached AS (
                DELETE FROM app.feishu_destinations WHERE wid=$1 AND app_id IN (SELECT app_id FROM retired)
            ) SELECT app_id FROM retired ORDER BY app_id")
                .bind(w).bind(bot).fetch_all(tx.connection()).await.map_err(db_error)?;
            if !shared.is_empty() {
                tx.notify_on_commit("feishu.maintenance");
            }
            Ok(Page {
                next: if shared.len() == 64 {
                    shared.last().map(|id| format!("shared:{id}"))
                } else {
                    None
                },
            })
        })
    }
    fn verify<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        _operation: &'a str,
        bot: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            let w = tx.context().wid();
            Ok(val!(tx,"SELECT NOT EXISTS(
                SELECT FROM app.personal_feishu_apps WHERE wid=$1 AND bot_id=$2
                UNION ALL SELECT FROM app.feishu_shared_apps WHERE wid=$1 AND bot_id=$2
                UNION ALL SELECT FROM app.feishu_reply_cursors WHERE wid=$1 AND bot_id=$2
                UNION ALL SELECT FROM app.feishu_flows WHERE wid=$1 AND kind='register' AND owner_id=$2
                UNION ALL SELECT FROM app.feishu_tool_results r JOIN app.tool_calls t ON (t.wid,t.id)=(r.wid,r.call_id)
                  WHERE r.wid=$1 AND t.bot_id=$2)",w,bot))
        })
    }
}
