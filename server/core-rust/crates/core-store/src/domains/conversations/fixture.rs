//! Shared synthetic chat ports for isolated PostgreSQL domain fixtures.
use super::*;
#[cfg(test)]
tokio::task_local! {
    pub(super) static REVOKED_TASKS: std::cell::Cell<(usize,usize)>;
}
pub struct Local;
#[allow(unused_variables)]
impl Hooks<PgRead, PgWrite> for Local {
    fn selection<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"model":"loopback","botDefault":true})) })
    }
    fn model<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Pending<'a, Option<BotModel>> {
        Box::pin(async move { Ok(None) })
    }
    fn sync<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"cursor":tx.cursor().await?.0})) })
    }
    fn references<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        ids: &'a [String],
    ) -> Pending<'a, String> {
        Box::pin(async move { Ok(String::new()) })
    }
    fn change<'a>(&'a self, tx: &'a mut PgWrite, change: Change<'a>) -> Pending<'a, ()> {
        if let Change::RevokeMessages { ids, tasks, .. } = change {
            assert_ne!(ids.is_empty(), tasks.is_empty());
            assert!(ids.len() <= 64);
            #[cfg(test)]
            if !tasks.is_empty() {
                let _ = REVOKED_TASKS.try_with(|counts| {
                    let (calls, keys) = counts.get();
                    counts.set((calls + 1, keys + tasks.len()));
                });
            }
        }
        Box::pin(async move { Ok(()) })
    }
    fn destinations<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Vec<Value>> {
        Box::pin(async move { Ok(vec![]) })
    }
    fn episode<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Value>> {
        Box::pin(async move { Ok(None) })
    }
    fn mark_topic<'a>(&'a self, tx: &'a mut PgWrite, conversation: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(true) })
    }
    fn remove_topic<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        conversation: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"deleted":true})) })
    }
    fn remove_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        message: &'a str,
        attachment: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Err(CoreError::MissingService) })
    }
    fn group_execution<'a>(&'a self, tx: &'a mut PgRead, conv: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external_input<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        content: &'a str,
        client: &'a str,
    ) -> Pending<'a, Sent> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn export_group<'a>(
        &'a self,
        tx: &'a mut PgRead,
        selection: &'a Selection,
    ) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn groups<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'a str,
        selection: &'a Selection,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Err(CoreError::MissingService) })
    }
    fn copy_files<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        target: &'a str,
        entries: &'a mut [(String, String)],
    ) -> Pending<'a, ()> {
        Box::pin(async move { Ok(()) })
    }
}

/// Same synthetic workspace for the importer and runtime plan checks.
/// Generate large sets through the restricted import writer in short pages.
pub async fn skew(db: &crate::postgres::fixture::Database) -> Uuid {
    use sqlx::Executor;
    db.phase("IMPORTING").await;
    let mut batch = None::<Uuid>;
    let sql = include_str!("../../../../../fixtures/D07/skew.sql");
    for (i, section) in sql.split("-- page ").enumerate() {
        let (size, statement) = if i == 0 {
            (1, section)
        } else {
            let (size, statement) = section.split_once('\n').unwrap();
            (size.trim().parse::<i32>().unwrap(), statement)
        };
        for first in (1..=size).step_by(2500) {
            let mut tx = db.import.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(db.wid.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            let id = if let Some(id) = batch {
                id
            } else {
                let id: Uuid = sqlx::query_scalar(
                    "SELECT control.start_batch(decode(repeat('ab',32),'hex'),'skew')",
                )
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                batch = Some(id);
                id
            };
            sqlx::query("SELECT control.bind_batch($1)")
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
            let page = statement
                .replace("@start", &first.to_string())
                .replace("@end", &(first + 2499).min(size).to_string());
            tx.execute(page.as_str()).await.unwrap();
            tx.commit().await.unwrap();
        }
    }
    for table in [
        "tasks",
        "message",
        "conversations",
        "conversation_inputs",
        "session_event",
        "group_task_origins",
        "group_deliveries",
        "chat_group_executions",
        "context_checkpoints",
        "assistant_conversations",
        "group_messages",
    ] {
        sqlx::query(&format!("ANALYZE app.{table}"))
            .execute(&db.admin)
            .await
            .unwrap();
    }
    batch.expect("skew fixture opened its import batch")
}
