use crate::postgres::PgWrite;
use crate::{
    ReadTx,
    postgres::{PgTx, db_error},
};
use core_domain::domains::todos::*;
use core_domain::{CoreError, Result, error::task_failure};
use serde_json::{Value, json};
use uuid::Uuid;
mod tool;
mod writes;
const OWNER: &str = "local-owner";
const MISSING: &str = "待办不存在或已删除";

impl<M: Send> PgTx<M> {
    /// One snapshot includes the forgetting marker and all projections.
    pub async fn list_todos(&mut self, owner: &str, today: &str) -> Result<Vec<Value>> {
        if core_domain::domains::todos::owner(self.context())? != owner {
            return Err(CoreError::Forbidden);
        }
        self.todo_views(today, None).await
    }
    async fn todo_views(&mut self, today: &str, id: Option<&str>) -> Result<Vec<Value>> {
        let rows: Vec<String> = sqlx::query_scalar(include_str!("list.sql"))
            .bind(self.context().wid())
            .bind(OWNER)
            .bind(today)
            .bind(id)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        rows.into_iter()
            .map(|row| {
                let mut item: Value =
                    serde_json::from_str(&row).map_err(|_| CoreError::Internal)?;
                if matches!(item["taskStatus"].as_str(), Some("failed" | "rejected"))
                    && let Some(raw) = item["result"].as_str()
                {
                    item["result"] = Value::String(task_failure(raw));
                }
                if item["result"].is_null() {
                    item["result"] = Value::String(String::new());
                }
                Ok(item)
            })
            .collect()
    }
}
