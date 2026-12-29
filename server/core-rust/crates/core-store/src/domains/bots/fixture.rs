//! Transaction-local domain adapters for the lifecycle integration fixture.
use super::*;

pub struct FixtureCleaner(pub CleanupOwner);
impl Cleaner<PgWrite> for FixtureCleaner {
    fn clean<'a>(&'a self, tx: &'a mut PgWrite, page: Cleanup<'a>) -> Pending<'a, Page> {
        Box::pin(async move {
            let statements: &[&str] = match self.0 {
                CleanupOwner::D27 if page.phase == Phase::Memories => &[
                    "WITH anchors AS (
                        UPDATE app.memory_documents SET status='deleted', title='', summary='', page_slug=NULL,
                          book_id=NULL, page_order=0, source_json='{}', storage_key='', content_hash=repeat('0',64), access_level='L3'
                        WHERE wid=app.current_wid() AND scope='bot' AND bot_id=$1 RETURNING wid,id
                    ), bodies AS (
                        DELETE FROM app.memory_content c USING anchors d WHERE (c.wid,c.document_id)=(d.wid,d.id)
                    ), versions AS (
                        DELETE FROM app.memory_document_versions v USING anchors d WHERE (v.wid,v.document_id)=(d.wid,d.id)
                    ), postings AS (
                        DELETE FROM app.memory_posting p USING anchors d WHERE (p.wid,p.ref)=(d.wid,d.id)
                          AND p.kind IN ('document','body','summary')
                    ) DELETE FROM app.memory_vectors v USING anchors d WHERE (v.wid,v.ref_id)=(d.wid,d.id) AND v.kind='document'",
                ],
                CleanupOwner::D27 => &[],
                CleanupOwner::D08 => &[
                    "DELETE FROM app.runtime_input_deliveries WHERE wid=app.current_wid() AND bot_id=$1",
                    "DELETE FROM app.runtime_sessions WHERE wid=app.current_wid() AND bot_id=$1",
                    "DELETE FROM app.agent_task_links WHERE wid=app.current_wid() AND bot_id=$1",
                    "UPDATE app.tool_calls SET arguments_json='{}',canonical_envelope='{}',result_json='null',retention_stage=2 WHERE wid=app.current_wid() AND bot_id=$1",
                    "DELETE FROM app.chat_dispatch WHERE wid=app.current_wid() AND task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1)",
                    "UPDATE app.tasks SET objective='[已遗忘]',result_summary=NULL WHERE wid=app.current_wid() AND bot_id=$1",
                ],
                CleanupOwner::D11 => &[
                    "UPDATE app.agent_routines SET enabled=0,deleted_at=1,name='[已遗忘]',prompt='[已遗忘]' WHERE wid=app.current_wid() AND bot_id=$1",
                ],
                CleanupOwner::D12 => &[
                    "DELETE FROM app.agent_job_reports WHERE wid=app.current_wid()
                      AND job_id IN (SELECT id FROM app.agent_jobs WHERE wid=app.current_wid() AND bot_id=$1)",
                    "DELETE FROM app.agent_jobs WHERE wid=app.current_wid() AND bot_id=$1",
                    "DELETE FROM app.job_splits WHERE wid=app.current_wid() AND bot_id=$1",
                    "DELETE FROM app.job_archive_batches WHERE wid=app.current_wid() AND bot_id=$1",
                ],
                CleanupOwner::D10 => &[
                    "DELETE FROM app.todo_events WHERE wid=app.current_wid()
                      AND todo_id IN (SELECT id FROM app.todos WHERE wid=app.current_wid() AND bot_id=$1)",
                    "DELETE FROM app.todos WHERE wid=app.current_wid() AND bot_id=$1",
                ],
                CleanupOwner::D07 => &[
                    "DELETE FROM app.conversation_inputs WHERE wid=app.current_wid() AND bot_id=$1",
                    "DELETE FROM app.conversation_note_items WHERE wid=app.current_wid() AND bot_id=$1",
                    "DELETE FROM app.transcript WHERE wid=app.current_wid() AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=app.current_wid() AND bot_id=$1)",
                    "DELETE FROM app.assistant_conversations WHERE wid=app.current_wid() AND bot_id=$1",
                    "UPDATE app.inbox SET active_task_id=NULL WHERE wid=app.current_wid() AND bot_id=$1",
                    "UPDATE app.conversations SET title='[已遗忘]',status='deleted' WHERE wid=app.current_wid() AND bot_id=$1",
                ],
                _ => return Err(CoreError::Invalid),
            };
            for stmt in statements {
                sqlx::query(stmt)
                    .bind(page.bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
            }
            Ok(Page { next: None })
        })
    }
    fn verify<'a>(&'a self, tx: &'a mut PgWrite, _: &'a str, bot: &'a str) -> Pending<'a, bool> {
        Box::pin(async move {
            sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.runtime_input_deliveries WHERE wid=app.current_wid() AND bot_id=$1)
               AND NOT EXISTS(SELECT FROM app.conversation_inputs WHERE wid=app.current_wid() AND bot_id=$1)")
               .bind(bot).fetch_one(tx.connection()).await.map_err(db_error)
        })
    }
}
