use super::*;
use crate::postgres::PgRead;
use std::collections::HashMap;

impl PgRead {
    /// Fetch all overrides at once. Keep the credentials inside Book and only
    /// return the domain's public status and selection projections.
    pub async fn state_models(&mut self) -> Result<(Value, HashMap<String, Value>)> {
        let mut book = self.model_book(None).await?;
        let mut public = book.state();
        if public.get("config").is_none() {
            public["config"] = Value::Null;
        }
        public["usage"] = json!(self.model_totals().await?);
        let bots = sqlx::query_as::<_, (String, Option<String>, bool)>(
            "SELECT b.id,b.model_connection_id,e.bot_id IS NOT NULL FROM app.bots b
             LEFT JOIN app.external_bots e ON e.bot_id=b.id
             WHERE b.owner_user_id='local-owner' AND b.workspace_id='personal' AND b.status='active'
             ORDER BY b.created_at,b.legacy_seq",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut settings=sqlx::query_as::<_,(String,String,Value)>(
            "SELECT a.bot_id,c.id,jsonb_build_object('model',a.model,'reasoning',a.reasoning,'version',a.version)
             FROM app.agent_model_settings a JOIN app.model_connections c
             ON c.provider_id=a.provider AND c.endpoint=a.endpoint
             WHERE c.workspace_id='personal' AND c.owner_user_id='local-owner' AND c.status<>'revoked'")
            .fetch_all(self.connection()).await.map_err(db_error)?
            .into_iter().map(|(b,c,row)|((b,c),row)).collect::<HashMap<_,_>>();
        let mut status = serde_json::Map::new();
        let mut selected = HashMap::new();
        for (id, connection, external) in bots {
            let bot = Bot {
                id: &id,
                connection: connection.as_deref(),
                external,
            };
            if let Some(cid) = book.bot_connection(&bot).map(|c| c.id.clone()) {
                let conn = book
                    .0
                    .iter_mut()
                    .find(|c| c.id == cid)
                    .ok_or(CoreError::Internal)?;
                conn.selection = settings.remove(&(id.clone(), cid));
                selected.insert(id.clone(), conn.selected());
            }
            let entry = if external {
                json!({"ready":true})
            } else {
                book.status(&bot)
            };
            status.insert(id, entry);
        }
        public["modelStatus"] = Value::Object(status);
        Ok((public, selected))
    }
}
