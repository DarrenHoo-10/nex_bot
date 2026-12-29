//! D07 and D08 use the same episode visibility fence as D27 search.
use super::read::SOURCES;
use super::*;

impl PgRead {
    pub(crate) async fn chat_episode(&mut self, bot: &str, id: &str) -> Result<Option<Value>> {
        let owner = core_domain::domains::conversations::user(self.context())?.to_owned();
        // Imported archives can have an empty open_items column. Never let
        // detail_json replace identity, bounds or the canonical summary.
        Ok(opt!(self,&format!("WITH {SOURCES}
          SELECT (CASE WHEN jsonb_typeof(e.detail_json::jsonb)='object'
                THEN e.detail_json::jsonb ELSE '{{}}'::jsonb END) ||
            jsonb_build_object('id',e.id,'ref','episode:'||e.id,'title',e.title,'content',e.summary,
              'openItems',CASE WHEN e.open_items IS JSON ARRAY THEN e.open_items::jsonb ELSE '[]'::jsonb END,
              'refs',e.refs_json::jsonb,'startedAt',e.started_at,'endedAt',e.ended_at,
              'conversationId',e.conversation_id,'firstEntry',e.first_entry,'lastEntry',e.last_entry)
          FROM episodes e WHERE e.wid=app.current_wid() AND e.bot_id=$3 AND e.id=$4
            AND NOT app.chat_group_execution(e.conversation_id)"),owner,false,bot,id))
    }
}

impl PgWrite {
    pub(crate) async fn archive_visible(&mut self, bot: &str, id: &str) -> Result<bool> {
        Ok(val!(
            self,
            &format!(
                "WITH {SOURCES} SELECT EXISTS(SELECT FROM episodes
            WHERE wid=app.current_wid() AND bot_id=$3 AND id=$4)"
            ),
            "local-owner",
            false,
            bot,
            id
        ))
    }

    // DELETE also invalidates the lexical index, vectors and task recalls.
    pub(crate) async fn remove_chat_archives(
        &mut self,
        conversations: &[String],
        last: Option<&str>,
    ) -> Result<()> {
        let ids: Vec<String> = vals!(
            self,
            "DELETE FROM app.conversation_episodes
           WHERE wid=app.current_wid() AND conversation_id=ANY($1)
             AND ($2::text IS NULL OR last_entry=$2) RETURNING id",
            conversations,
            last
        );
        if last.is_none() {
            exec!(
                self,
                "DELETE FROM app.memory_episode_requests WHERE wid=app.current_wid() AND conversation_id=ANY($1)",
                conversations
            );
            exec!(
                self,
                "DELETE FROM app.conversation_topic_marks WHERE wid=app.current_wid() AND conversation_id=ANY($1)",
                conversations
            );
        }
        if !ids.is_empty() {
            exec!(
                self,
                "DELETE FROM app.assistant_topic_members WHERE wid=app.current_wid() AND kind='episode' AND ref_id=ANY($1)",
                &ids
            );
            exec!(
                self,
                "DELETE FROM app.assistant_topic_member_scan WHERE wid=app.current_wid() AND kind='episode' AND ref_id=ANY($1)",
                &ids
            );
            let refs: Vec<_> = ids.iter().map(|id| format!("episode:{id}")).collect();
            self.drop_refs(&[], &refs).await?;
        }
        Ok(())
    }

    pub(crate) async fn remove_closed_topic(&mut self, bot: &str, root: &str) -> Result<Value> {
        self.lock_workflow().await?;
        self.lock_inbox(bot).await?;
        let closed:Vec<String>=vals!(self,"SELECT c.id FROM app.conversations c
            WHERE c.wid=app.current_wid() AND c.status='deleted' AND (c.id=$1 OR c.id IN
                (SELECT conversation_id FROM app.agent_topic_children WHERE wid=c.wid AND root_conversation_id=$1))
            AND EXISTS(SELECT FROM app.agent_topics p WHERE p.wid=c.wid AND p.conversation_id=$1 AND p.bot_id=$2)",
            root,bot);
        if !closed.iter().any(|v| v == root) {
            return Err(CoreError::StaleFence);
        }
        self.remove_chat_archives(&closed, None).await?;
        Ok(json!({"deleted":true,"conversationId":root}))
    }
}
