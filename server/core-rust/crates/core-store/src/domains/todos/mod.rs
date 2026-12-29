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
    /// Whether an active owner todo references this attachment (optionally assigned to `bot`).
    pub async fn todo_has_attachment(
        &mut self,
        attachment_id: &str,
        bot: Option<&str>,
    ) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.todo_attachments ta
                JOIN app.todos td ON td.wid=ta.wid AND td.id=ta.todo_id
                WHERE ta.wid=$1 AND ta.attachment_id=$2
                  AND td.workspace_id='personal' AND td.owner_user_id=$3
                  AND td.deleted_at IS NULL
                  AND ($4::text IS NULL OR td.bot_id=$4)
            )",
        )
        .bind(self.context().wid())
        .bind(attachment_id)
        .bind(OWNER)
        .bind(bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub(in crate::domains) async fn todo_views(
        &mut self,
        today: &str,
        id: Option<&str>,
    ) -> Result<Vec<Value>> {
        let rows: Vec<String> = sqlx::query_scalar(include_str!("list.sql"))
            .bind(self.context().wid())
            .bind(OWNER)
            .bind(today)
            .bind(id)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        Self::todo_projection(rows)
    }
    fn todo_projection(rows: Vec<String>) -> Result<Vec<Value>> {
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

impl crate::postgres::PgRead {
    pub async fn nex_todo_list(
        &mut self,
        f: &nex::Filter<'_>,
        today: &str,
    ) -> Result<core_domain::domains::cli_environment::calls::Reply> {
        let stats: Value = sqlx::query_scalar(include_str!("nex.sql"))
            .bind(self.context().wid())
            .bind(today)
            .bind(&f.status)
            .bind(f.owner)
            .bind(&f.date)
            .bind(f.query)
            .bind(f.limit)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let page = stats["page"].as_array().ok_or(CoreError::Internal)?;
        let ids = page
            .iter()
            .map(|row| row["id"].as_str().ok_or(CoreError::Internal))
            .collect::<Result<Vec<_>>>()?;
        let query = include_str!("list.sql").replace(
            "ORDER BY t.created_at DESC,t.id",
            "AND t.id=ANY($5) ORDER BY array_position($5,t.id)",
        );
        let rows = sqlx::query_scalar(&query)
            .bind(self.context().wid())
            .bind(OWNER)
            .bind(today)
            .bind(Option::<&str>::None)
            .bind(ids)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let mut items = Self::todo_projection(rows)?;
        for (row, item) in page.iter().zip(&mut items) {
            if item["id"] != row["id"] {
                return Err(CoreError::Busy);
            }
            item["ownerName"] = row["owner_name"].clone();
            item["overdue"] = row["overdue"].clone();
        }
        if page.len() != items.len() {
            return Err(CoreError::Busy);
        }
        Ok(nex::list(f, today, stats, items))
    }
}

impl<M: Send> PgTx<M> {
    pub async fn nex_todo_item(&mut self, id: &str, today: &str) -> Result<Value> {
        let mut item = self.todo_view(id, today).await?;
        let owner = item["owner"].as_str().ok_or(CoreError::Internal)?;
        let name = if owner == "me" {
            "我".to_owned()
        } else {
            sqlx::query_scalar::<_, String>(
                "SELECT coalesce(nullif(trim(name),''),id) FROM app.bots WHERE wid=$1 AND id=$2",
            )
            .bind(self.context().wid())
            .bind(owner)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .unwrap_or_else(|| owner.to_owned())
        };
        item["ownerName"] = json!(name);
        item["overdue"] = json!(
            item["status"] != "done"
                && item["date"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s < today)
        );
        Ok(item)
    }
}

impl PgWrite {
    /// Record the lease, never the pairing code or installation command.
    pub async fn remember_linux_pairing(
        &mut self,
        receipt: &str,
        session: &str,
        generation: Uuid,
        expires: i64,
    ) -> Result<()> {
        self.lock_workflow().await?;
        sqlx::query("INSERT INTO app.todo_linux_receipts(wid,receipt,session_key,generation,expires_at) VALUES($1,$2,$3,$4,$5)")
            .bind(self.context().wid()).bind(receipt).bind(session).bind(generation).bind(expires)
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
impl crate::postgres::PgRead {
    pub async fn previous_linux_pairing(
        &mut self,
        receipt: &str,
        session: &str,
        generation: Uuid,
    ) -> Result<i64> {
        sqlx::query_scalar("SELECT expires_at FROM app.todo_linux_receipts WHERE wid=$1 AND receipt=$2 AND session_key=$3 AND generation=$4")
            .bind(self.context().wid()).bind(receipt).bind(session).bind(generation)
            .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)
    }
}
