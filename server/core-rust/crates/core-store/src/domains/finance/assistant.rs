use super::*;
use core_domain::domains::{bots::Links, models::Bot};

const ROLE: &str = "SELECT b.id,b.version,b.model_connection_id
    FROM app.agent_roles r JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
      AND b.workspace_id=r.workspace_id AND b.owner_user_id=r.owner_user_id
    WHERE r.wid=$1 AND r.workspace_id='personal' AND r.owner_user_id='local-owner'
      AND r.role='finance_assistant' AND b.status='active'";

impl<M: Send> PgTx<M> {
    async fn finance_profile(&mut self) -> Result<Option<(String, i64, Option<String>)>> {
        sqlx::query_as(ROLE)
            .bind(self.context().wid())
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)
    }

    pub async fn finance_bot(&mut self) -> Result<Option<String>> {
        Ok(self.finance_profile().await?.map(|p| p.0))
    }

    /// A delegated session without a bound assistant must remain restricted.
    pub async fn session_finance_bot(&mut self, id: &str) -> Result<Option<String>> {
        use core_domain::domains::devices::FinanceSessions as _;
        if FinanceSessions.has_session(self, id).await? {
            return Ok(Some(self.finance_bot().await?.unwrap_or_default()));
        }
        Ok(None)
    }
}
impl PgRead {
    /// Read the selected connection and the public directory in one snapshot.
    pub async fn finance_models(&mut self, expected: &str) -> Result<Value> {
        let (id, version, connection) = self
            .finance_profile()
            .await?
            .filter(|p| p.0 == expected)
            .ok_or(error(404, "金融助手尚未连接"))?;
        let book = self.model_book(Some(&id)).await?;
        let bot = Bot {
            id: &id,
            connection: connection.as_deref(),
            external: false,
        };
        let connections = book.0.iter().map(|c| c.public_view()).collect::<Vec<_>>();
        let mut response = json!({"botId":id, "version":version, "connections":connections});
        if let Some(c) = book.bot_connection(&bot) {
            response["selection"] = c.selected();
        }
        Ok(response)
    }
}

impl PgWrite {
    /// Only an exchange may create a role. Serialize with bot lifecycle changes
    /// and never reset an existing assistant's approval preference.
    pub async fn finance_ensure(
        &mut self,
        links: &(dyn Links<PgWrite> + 'static),
    ) -> Result<String> {
        self.lock_workflow().await?;
        let bound: Option<String> = sqlx::query_scalar(
            "SELECT bot_id FROM app.agent_roles WHERE wid=$1 AND workspace_id='personal'
             AND owner_user_id='local-owner' AND role='finance_assistant' FOR SHARE",
        )
        .bind(self.context().wid())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some(id) = bound {
            let profile = self.lock_bot(&id).await?;
            if profile.status != "active" {
                return Err(error(404, "助手不存在"));
            }
            return Ok(id);
        }

        let id = self.create_bot(
            links,
            &json!({
                "name": "金融助手",
                "instructions": "研究金融市场、证券与策略，基于证据回答。来源对象只是研究起点，可以跨标的查证。"
            }),
            false,
        ).await?;
        run!(
            self,
            "INSERT INTO app.agent_roles(wid,workspace_id,owner_user_id,role,bot_id)
             VALUES($1,'personal','local-owner','finance_assistant',$2)",
            &id
        );
        if self.approval_mode(&id).await?.is_none() {
            self.set_approval_mode(&id, "full", 0).await?;
        }
        Ok(id)
    }
}
