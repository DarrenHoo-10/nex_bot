//! Shared by D07 and D08 scoped PostgreSQL fixtures.
use super::*;
/// Only for fresh, isolated runtime fixtures while the shared 0010 change
/// is pending. Imports exercise the untouched production column definitions.
/// Drop this helper once the domain migrations call control.attach_legacy_seq.
pub async fn install_test_ordering(db: &crate::postgres::fixture::Database) {
    for table in [
        "message",
        "conversations",
        "transcript",
        "agent_topic_inputs",
        "runtime_sessions",
        "tasks",
        "tool_calls",
        "model_invocations",
        "audit_records",
        "maintenance_runs",
    ] {
        let column = if table == "agent_topic_inputs" {
            "position"
        } else {
            "legacy_seq"
        };
        let sql = format!(
            "ALTER TABLE app.{table} ALTER COLUMN {column}
                         ADD GENERATED ALWAYS AS IDENTITY (START WITH 1009 INCREMENT BY 7)"
        );
        sqlx::query(&sql)
            .execute(&db.admin)
            .await
            .expect("install isolated test counter");
    }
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
        source: &'a str,
        target: &'a str,
        content: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async move { Ok(content.into()) })
    }
}
