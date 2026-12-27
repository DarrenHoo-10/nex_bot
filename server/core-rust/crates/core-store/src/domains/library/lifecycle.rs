//! D06 owns the transaction. D26 scrubs bot-private books and derived state in
//! bounded pages while keeping workspace-shared books intact (detaching bot_id).
use super::*;
use core_domain::domains::bots::{Cleaner, Cleanup, CleanupOwner, Page, Pending, Phase};

pub struct LibraryCleanup;
impl LibraryCleanup {
    pub fn registration() -> (CleanupOwner, std::sync::Arc<dyn Cleaner<PgWrite>>) {
        (CleanupOwner::D26, std::sync::Arc::new(Self))
    }
}

impl Cleaner<PgWrite> for LibraryCleanup {
    fn clean<'a>(&'a self, tx: &'a mut PgWrite, page: Cleanup<'a>) -> Pending<'a, Page> {
        Box::pin(async move {
            if page.phase != Phase::Memories {
                return Err(CoreError::Invalid);
            }
            tx.lock_workflow().await?;
            let w = tx.context().wid();
            let bot = page.bot;
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND status='active' FOR UPDATE)",
            )
            .bind(w)
            .bind(bot)
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)?;
            if active {
                return Err(CoreError::Conflict);
            }

            // Release any open external organizer requests/tasks owned by this bot.
            tx.organizer_release(bot).await?;
            let at = tx.library_action_time().await?;

            // 1. Scrub private bot books (scope='bot') and their derived links,
            // reading state, cached command results, and index-doc staged actions.
            let retired: Vec<String> = sqlx::query_scalar(
                "WITH chosen AS (
                    SELECT id, index_document_id FROM app.kb_books
                    WHERE wid=$1 AND scope='bot' AND bot_id=$2
                      AND (status<>'deleted'
                           OR title NOT IN ('','[已遗忘]')
                           OR description<>''
                           OR index_document_id IS NOT NULL
                           OR cover IS NOT NULL
                           OR slug NOT LIKE 'redacted-%')
                    ORDER BY id LIMIT 64 FOR UPDATE
                ), retired AS (
                    UPDATE app.kb_books b SET
                      status='deleted',
                      title='[已遗忘]',
                      description='',
                      slug='redacted-' || left(b.id, 12),
                      cover=NULL,
                      index_document_id=NULL,
                      version=b.version+1,
                      updated_at=$3
                    FROM chosen c
                    WHERE b.wid=$1 AND b.id=c.id
                    RETURNING b.id, c.index_document_id
                ), links AS (
                    DELETE FROM app.kb_links
                    WHERE wid=$1 AND book_id IN (SELECT id FROM retired)
                ), reading AS (
                    DELETE FROM app.library_reading
                    WHERE wid=$1 AND book_id IN (SELECT id FROM retired)
                ), commands AS (
                    DELETE FROM app.library_command_results r USING app.library_command_refs x
                    WHERE r.wid=$1 AND x.wid=$1 AND r.receipt=x.receipt
                      AND x.book_id IN (SELECT id FROM retired)
                ), actions AS (
                    DELETE FROM app.library_actions
                    WHERE wid=$1 AND documents && ARRAY(
                        SELECT index_document_id FROM retired WHERE index_document_id IS NOT NULL
                    )
                )
                SELECT id FROM retired ORDER BY id",
            )
            .bind(w)
            .bind(bot)
            .bind(at)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
            if retired.len() == 64 {
                return Ok(Page {
                    next: retired.last().cloned(),
                });
            }

            // 2. Drain any residual links, reading records, or staged actions for
            // private books (including books already soft-deleted prior to retirement).
            let links: Vec<String> = sqlx::query_scalar(
                "WITH chosen AS (
                    SELECT from_document_id, to_document_id, kind FROM app.kb_links
                    WHERE wid=$1 AND book_id IN (
                        SELECT id FROM app.kb_books WHERE wid=$1 AND scope='bot' AND bot_id=$2
                    )
                    ORDER BY from_document_id, to_document_id, kind LIMIT 64 FOR UPDATE
                )
                DELETE FROM app.kb_links k USING chosen c
                WHERE k.wid=$1 AND k.from_document_id=c.from_document_id
                  AND k.to_document_id=c.to_document_id AND k.kind=c.kind
                RETURNING k.from_document_id || ':' || k.to_document_id || ':' || k.kind",
            )
            .bind(w)
            .bind(bot)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
            if links.len() == 64 {
                return Ok(Page {
                    next: links.last().map(|k| format!("links:{k}")),
                });
            }

            let reading: Vec<String> = sqlx::query_scalar(
                "WITH chosen AS (
                    SELECT chapter_id FROM app.library_reading
                    WHERE wid=$1 AND book_id IN (
                        SELECT id FROM app.kb_books WHERE wid=$1 AND scope='bot' AND bot_id=$2
                    )
                    ORDER BY chapter_id LIMIT 64 FOR UPDATE
                )
                DELETE FROM app.library_reading r USING chosen c
                WHERE r.wid=$1 AND r.chapter_id=c.chapter_id
                RETURNING r.chapter_id",
            )
            .bind(w)
            .bind(bot)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
            if reading.len() == 64 {
                return Ok(Page {
                    next: reading.last().map(|k| format!("reading:{k}")),
                });
            }

            let has_docs: bool =
                sqlx::query_scalar("SELECT to_regclass('app.memory_documents') IS NOT NULL")
                    .fetch_one(tx.connection())
                    .await
                    .map_err(db_error)?;
            if has_docs {
                sqlx::query(
                    "DELETE FROM app.library_actions
                     WHERE wid=$1 AND documents && ARRAY(
                         SELECT id FROM app.memory_documents
                         WHERE wid=$1 AND scope='bot' AND bot_id=$2
                     )",
                )
                .bind(w)
                .bind(bot)
                .execute(tx.connection())
                .await
                .map_err(db_error)?;
            }

            // Clear any in-flight author binding belonging exclusively to this bot;
            // library_drop_actions removes unreferenced staged library_actions.
            for sql in [
                "UPDATE app.matter_state SET inflight='{}',next_at=0,last_error=NULL
                 WHERE wid=$1 AND inflight<>'{}' AND inflight->'binding'->>'author'=$2",
                "UPDATE app.matter_sorting SET inflight='{}',next_at=0
                 WHERE wid=$1 AND inflight<>'{}' AND inflight->'binding'->>'author'=$2",
                "DELETE FROM app.library_sort_wait
                 WHERE wid=$1 AND inflight<>'{}' AND inflight->'binding'->>'author'=$2",
            ] {
                sqlx::query(sql)
                    .bind(w)
                    .bind(bot)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
            }

            // 3. Workspace-shared books keep their content; detach only the retired bot_id.
            let shared: Vec<String> = sqlx::query_scalar(
                "WITH chosen AS (
                    SELECT id FROM app.kb_books
                    WHERE wid=$1 AND scope='workspace' AND bot_id=$2
                    ORDER BY id LIMIT 64 FOR UPDATE
                )
                UPDATE app.kb_books b SET bot_id=NULL, version=b.version+1, updated_at=$3
                FROM chosen c WHERE b.wid=$1 AND b.id=c.id
                RETURNING b.id",
            )
            .bind(w)
            .bind(bot)
            .bind(at)
            .fetch_all(tx.connection())
            .await
            .map_err(db_error)?;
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
            let clean: bool = sqlx::query_scalar(
                "SELECT NOT EXISTS(
                    SELECT FROM app.kb_books WHERE wid=$1 AND bot_id=$2
                      AND (scope<>'bot' OR status<>'deleted' OR title NOT IN ('','[已遗忘]')
                           OR description<>'' OR index_document_id IS NOT NULL
                           OR cover IS NOT NULL OR slug NOT LIKE 'redacted-%')
                    UNION ALL
                    SELECT FROM app.kb_links WHERE wid=$1 AND book_id IN (
                        SELECT id FROM app.kb_books WHERE wid=$1 AND scope='bot' AND bot_id=$2)
                    UNION ALL
                    SELECT FROM app.library_reading WHERE wid=$1 AND book_id IN (
                        SELECT id FROM app.kb_books WHERE wid=$1 AND scope='bot' AND bot_id=$2)
                    UNION ALL
                    SELECT FROM app.organizer_tasks WHERE wid=$1 AND bot_id=$2 AND outcome IS NULL
                    UNION ALL
                    SELECT FROM app.organizer_requests WHERE wid=$1 AND bot_id=$2 AND status IN ('waiting','open')
                )",
            )
            .bind(w)
            .bind(bot)
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)?;
            if !clean {
                return Ok(false);
            }
            let has_docs: bool =
                sqlx::query_scalar("SELECT to_regclass('app.memory_documents') IS NOT NULL")
                    .fetch_one(tx.connection())
                    .await
                    .map_err(db_error)?;
            if has_docs {
                let actions_clean: bool = sqlx::query_scalar(
                    "SELECT NOT EXISTS(
                        SELECT FROM app.library_actions
                        WHERE wid=$1 AND documents && ARRAY(
                            SELECT id FROM app.memory_documents
                            WHERE wid=$1 AND scope='bot' AND bot_id=$2
                        )
                    )",
                )
                .bind(w)
                .bind(bot)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?;
                if !actions_clean {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}
