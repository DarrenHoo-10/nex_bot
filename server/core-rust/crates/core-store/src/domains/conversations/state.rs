//! D03 reads, sharing chat visibility and the caller's repeatable snapshot.
use super::*;

impl PgRead {
    pub async fn state_conversations(&mut self) -> Result<Vec<Value>> {
        let owner = user(self.context())?.to_owned();
        sqlx::query_scalar(
            "SELECT jsonb_build_object('id',c.id,'bot_id',c.bot_id,'title',c.title,'created_at',c.created_at,
                       'task_id',t.id,'task_status',t.status)
             FROM app.conversations c JOIN app.bots b ON b.id=c.bot_id
             LEFT JOIN app.tasks t ON t.conversation_id=c.id AND t.ended_at IS NULL
             WHERE c.owner_user_id=$1 AND c.status='open' AND b.status<>'deleted'
               AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(b.wid,b.id) AND r.role='finance_assistant')
               AND NOT EXISTS(SELECT FROM app.stock_history_aliases h WHERE (h.wid,h.conversation_id)=(c.wid,c.id))
               AND NOT EXISTS (SELECT FROM app.tasks g JOIN app.group_task_origins o ON o.task_id=g.id
                               WHERE g.conversation_id=c.id AND o.execution=1)
             ORDER BY c.created_at DESC,c.legacy_seq")
            .bind(owner).fetch_all(self.connection()).await.map_err(db_error)
    }

    pub async fn state_history_seq(&mut self, bot: &str, conversation: &str) -> Result<i64> {
        let owner = user(self.context())?.to_owned();
        sqlx::query_scalar(
            "SELECT coalesce(max(m.seq),0) FROM app.chat_inbox m JOIN app.bots b ON b.id=m.bot_id
             WHERE b.owner_user_id=$1 AND b.status<>'deleted' AND m.bot_id=$2 AND
             CASE WHEN $3='' THEN NOT EXISTS(SELECT FROM app.agent_topics p WHERE p.conversation_id=m.conversation_id)
                  ELSE m.conversation_id=$3 END")
            .bind(owner).bind(bot).bind(conversation).fetch_one(self.connection()).await.map_err(db_error)
    }

    pub async fn state_journal(&mut self) -> Result<Vec<Value>> {
        let owner = user(self.context())?.to_owned();
        sqlx::query_scalar(
            "SELECT jsonb_build_object('task_id',j.task_id,'bot_id',j.bot_id,'objective',j.objective,
                       'result',j.result,'created_at',j.created_at)
             FROM app.agent_journal j JOIN app.bots b ON b.id=j.bot_id
             WHERE b.owner_user_id=$1 AND b.status<>'deleted'
               AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(b.wid,b.id) AND r.role='finance_assistant') ORDER BY j.created_at DESC,j.task_id LIMIT 100")
            .bind(owner).fetch_all(self.connection()).await.map_err(db_error)
    }

    pub async fn state_inboxes(
        &mut self,
        compact: bool,
    ) -> Result<std::collections::HashMap<String, (Value, Option<Value>)>> {
        let owner = user(self.context())?.to_owned();
        let rows =
            sqlx::query_as::<_, (String, Value, Option<Value>)>(include_str!("state_inbox.sql"))
                .bind(owner)
                .bind(compact)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|(id, fields, alert)| (id, (fields, alert)))
            .collect())
    }
}
