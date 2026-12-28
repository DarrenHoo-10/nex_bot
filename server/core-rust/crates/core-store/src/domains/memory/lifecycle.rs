//! D27 paginated, idempotent bot lifecycle cleaner and verifier for D06.
//!
//! Runs in three D06 phases:
//! - `Phase::References`: strips references owned by the retiring bot from
//!   surviving `owner='user'` rows in `app.assistant_memories`.
//! - `Phase::Versions`: strips the same references from surviving `owner='user'`
//!   rows in `app.assistant_memory_versions`, detaches bot-private topic parent
//!   links, and scrubs topic-access quotes tied to the retiring bot's tasks.
//! - `Phase::Memories`: cancels background D27 work/queues so nothing can
//!   rebuild after retirement, scrubs bot-private documents/notes/memories/
//!   episodes and their derived postings/vectors/recalls in bounded pages,
//!   detaches retired `bot_id` attribution from surviving workspace-shared
//!   records, and elects replacement stewards for surviving user topics.
//!
//! Preserves other bots' private records, workspace-shared knowledge/notes,
//! surviving user-owned topics, and content-free idempotency receipts
//! (`core_memory_receipts`, `memory_write_receipts`).
use super::*;
use core_domain::domains::bots::{Cleaner, Cleanup, CleanupOwner, Page, Pending, Phase};
use std::collections::HashSet;

const OWNER: &str = "local-owner";
const PAGE_LIMIT: i64 = 64;
const EPISODE_LIMIT: i64 = 32;

pub struct MemoryCleanup;

impl MemoryCleanup {
    pub fn registration() -> (CleanupOwner, std::sync::Arc<dyn Cleaner<PgWrite>>) {
        (CleanupOwner::D27, std::sync::Arc::new(Self))
    }
}

fn parse_seq_cursor(cursor: &str) -> Result<i64> {
    if cursor.is_empty() {
        Ok(0)
    } else {
        cursor.parse::<i64>().map_err(|_| CoreError::Invalid)
    }
}

fn normalize_ref_id(raw: &str) -> &str {
    raw.strip_prefix("memory:")
        .or_else(|| raw.strip_prefix("personal:"))
        .unwrap_or(raw)
}

async fn filter_bot_refs(tx: &mut PgWrite, bot: &str, raw_json: &str) -> Result<Option<String>> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw_json) else {
        return Ok(None);
    };
    if items.is_empty() {
        return Ok(None);
    }
    let mut raw_ids = Vec::with_capacity(items.len());
    let mut bare_ids = Vec::with_capacity(items.len());
    for item in &items {
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            raw_ids.push(id.to_owned());
            bare_ids.push(normalize_ref_id(id).to_owned());
        }
    }
    if raw_ids.is_empty() {
        return Ok(None);
    }
    let owned: Vec<String> = vals!(
        tx,
        "WITH probes AS (
            SELECT raw_id, bare_id
            FROM unnest($2::text[], $3::text[]) AS p(raw_id, bare_id)
        )
        SELECT DISTINCT p.raw_id
        FROM probes p
        WHERE EXISTS(
            SELECT FROM app.message m
            WHERE m.wid=app.current_wid() AND m.id=p.bare_id AND m.bot_id=$1
        )
        OR EXISTS(
            SELECT FROM app.assistant_memories m
            WHERE m.wid=app.current_wid() AND m.id=p.bare_id AND m.bot_id=$1
              AND NOT EXISTS(
                SELECT FROM app.assistant_topics t
                WHERE t.wid=m.wid AND t.topic_id=m.id AND t.owner='user'
              )
        )
        OR EXISTS(
            SELECT FROM app.memory_documents d
            WHERE d.wid=app.current_wid() AND d.id=p.bare_id AND d.bot_id=$1 AND d.scope='bot'
        )
        OR (
            starts_with(p.raw_id, 'episode:')
            AND EXISTS(
                SELECT FROM app.conversation_episodes e
                WHERE e.wid=app.current_wid() AND e.id=substr(p.raw_id, 9) AND e.bot_id=$1
            )
        )",
        bot,
        &raw_ids,
        &bare_ids
    );
    if owned.is_empty() {
        return Ok(None);
    }
    let drop_set: HashSet<&str> = owned.iter().map(String::as_str).collect();
    let kept: Vec<Value> = items
        .into_iter()
        .filter(|item| {
            item.get("id")
                .and_then(Value::as_str)
                .is_none_or(|id| !drop_set.contains(id))
        })
        .collect();
    Ok(Some(Value::Array(kept).to_string()))
}

async fn clean_references_page(
    tx: &mut PgWrite,
    bot: &str,
    cursor: &str,
) -> Result<Option<String>> {
    let after = parse_seq_cursor(cursor)?;
    let rows: Vec<(i64, String, i64, String)> = sqlx::query_as(
        "SELECT m.legacy_seq, m.id, m.version, m.refs_json
         FROM app.assistant_memories m
         JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
         WHERE m.wid=app.current_wid()
           AND t.owner='user'
           AND m.refs_json<>'[]'
           AND m.legacy_seq>$1
         ORDER BY m.legacy_seq LIMIT $2 FOR UPDATE OF m",
    )
    .bind(after)
    .bind(PAGE_LIMIT)
    .fetch_all(tx.connection())
    .await
    .map_err(db_error)?;
    let full = rows.len() == PAGE_LIMIT as usize;
    let last = rows.last().map(|r| r.0);
    let at = now();
    for (_, mem_id, version, refs_json) in rows {
        if let Some(updated) = filter_bot_refs(tx, bot, &refs_json).await? {
            exec!(
                tx,
                "UPDATE app.assistant_memories
                 SET refs_json=$3, version=version+1, updated_at=$4
                 WHERE wid=app.current_wid() AND id=$1 AND version=$2",
                &mem_id,
                version,
                &updated,
                at
            );
        }
    }
    Ok(if full {
        last.map(|seq| seq.to_string())
    } else {
        None
    })
}

async fn clean_versions_page(tx: &mut PgWrite, bot: &str, cursor: &str) -> Result<Option<String>> {
    let after = parse_seq_cursor(cursor)?;
    let rows: Vec<(i64, String, i64, String)> = sqlx::query_as(
        "SELECT v.legacy_seq, v.id, v.version, v.refs_json
         FROM app.assistant_memory_versions v
         JOIN app.assistant_topics t ON t.wid=v.wid AND t.topic_id=v.id
         WHERE v.wid=app.current_wid()
           AND t.owner='user'
           AND v.refs_json<>'[]'
           AND v.legacy_seq>$1
         ORDER BY v.legacy_seq LIMIT $2 FOR UPDATE OF v",
    )
    .bind(after)
    .bind(PAGE_LIMIT)
    .fetch_all(tx.connection())
    .await
    .map_err(db_error)?;
    let full = rows.len() == PAGE_LIMIT as usize;
    let last = rows.last().map(|r| r.0);
    for (_, mem_id, version, refs_json) in rows {
        if let Some(updated) = filter_bot_refs(tx, bot, &refs_json).await? {
            exec!(
                tx,
                "UPDATE app.assistant_memory_versions
                 SET refs_json=$3
                 WHERE wid=app.current_wid() AND id=$1 AND version=$2",
                &mem_id,
                version,
                &updated
            );
        }
    }
    if full {
        return Ok(last.map(|seq| seq.to_string()));
    }
    // Detach bot-private topic hierarchy links and scrub access quotes tied to
    // the retiring bot's tasks before D14/D08/D07 scrub tasks and messages.
    exec!(
        tx,
        "UPDATE app.assistant_topics
         SET parent_id=NULL, split_from=NULL
         WHERE wid=app.current_wid() AND bot_id=$1 AND owner='bot'
           AND (parent_id IS NOT NULL OR split_from IS NOT NULL)",
        bot
    );
    exec!(
        tx,
        "UPDATE app.user_topic_access
         SET quote='', task_id=''
         WHERE wid=app.current_wid()
           AND task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1)
           AND (quote<>'' OR task_id<>'')",
        bot
    );
    Ok(None)
}

async fn clear_bot_background_and_aux(tx: &mut PgWrite, bot: &str) -> Result<()> {
    // Stop and purge all background memory work, queues, cursors, and derived
    // per-bot caches first so no stale worker can rebuild after retirement.
    for stmt in [
        "DELETE FROM app.memory_work WHERE wid=app.current_wid() AND (bot_id=$1 OR organizer=$1)",
        "DELETE FROM app.memory_model_results WHERE wid=app.current_wid() AND author=$1",
        "UPDATE app.workspace_memory_settings SET organizer_bot_id=NULL, version=version+1
         WHERE wid=app.current_wid() AND organizer_bot_id=$1",
        "DELETE FROM app.memory_episode_requests WHERE wid=app.current_wid()
         AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=app.current_wid() AND bot_id=$1)",
        "DELETE FROM app.conversation_topic_marks WHERE wid=app.current_wid()
         AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=app.current_wid() AND bot_id=$1)",
        "DELETE FROM app.memory_deletion_reviews WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.memory_document_reviews WHERE wid=app.current_wid()
         AND task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1)",
        "DELETE FROM app.assistant_memory_imports WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.assistant_memory_migrations WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.assistant_memory_steps WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.assistant_memory_settings WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.assistant_topic_organize WHERE wid=app.current_wid() AND (bot_id=$1 OR bot_id='user:'||$1)",
        "DELETE FROM app.assistant_topic_state WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.assistant_working_notes WHERE wid=app.current_wid()
         AND (bot_id=$1 OR task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1))",
        "DELETE FROM app.assistant_core_memory WHERE wid=app.current_wid() AND scope='bot' AND bot_id=$1",
        "DELETE FROM app.assistant_topic_member_scan WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.assistant_topic_members WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.resident_shortened WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.user_topic_indexed WHERE wid=app.current_wid() AND bot_id=$1",
        "DELETE FROM app.topic_delegations WHERE wid=app.current_wid()
         AND (target_bot_id=$1 OR task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1))",
        "DELETE FROM app.user_topic_access WHERE wid=app.current_wid() AND principal=$1",
        "UPDATE app.assistant_topics SET maintainer=NULL
         WHERE wid=app.current_wid() AND owner='user' AND maintainer=$1",
        "DELETE FROM app.assistant_memory_uses WHERE wid=app.current_wid()
         AND (task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1)
              OR message_id IN (SELECT id FROM app.message WHERE wid=app.current_wid() AND bot_id=$1))",
        "DELETE FROM app.memory_task_dependencies WHERE wid=app.current_wid()
         AND (task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1)
              OR parent_task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1))",
        "DELETE FROM app.task_recall WHERE wid=app.current_wid()
         AND (bot_id=$1 OR task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1))",
        "DELETE FROM app.assistant_topic_moves WHERE wid=app.current_wid() AND bot_id=$1
         AND topic_id NOT IN (SELECT topic_id FROM app.assistant_topics WHERE wid=app.current_wid() AND owner='user')",
    ] {
        exec!(tx, stmt, bot);
    }
    Ok(())
}

async fn clean_memories_page(tx: &mut PgWrite, bot: &str, cursor: &str) -> Result<Option<String>> {
    let at = now();
    if cursor.is_empty() {
        clear_bot_background_and_aux(tx, bot).await?;
    }

    // 1. Scrub bot-private memory_documents (preserving receipt anchor rows
    //    with redacted fields so app.memory_write_receipts FK stays intact).
    if cursor.is_empty() || cursor.starts_with("doc:") {
        let after = cursor.strip_prefix("doc:").unwrap_or("");
        let ids: Vec<String> = vals!(
            tx,
            "SELECT d.id FROM app.memory_documents d
             WHERE d.wid=app.current_wid() AND d.scope='bot' AND d.bot_id=$1
               AND d.id COLLATE \"C\">$2
               AND (
                 d.status<>'deleted'
                 OR d.title NOT IN ('','[已遗忘]')
                 OR d.summary<>''
                 OR d.storage_key<>''
                 OR d.content_hash NOT IN (repeat('0',64), encode(sha256(''::bytea),'hex'))
                 OR d.source_json<>'{}'
                 OR d.book_id IS NOT NULL
                 OR d.page_slug IS NOT NULL
                 OR d.page_order<>0
                 OR d.access_level<>'L3'
                 OR EXISTS(SELECT FROM app.memory_content c WHERE c.wid=d.wid AND c.document_id=d.id)
                 OR EXISTS(SELECT FROM app.memory_document_versions v WHERE v.wid=d.wid AND v.document_id=d.id)
                 OR EXISTS(SELECT FROM app.memory_document_reviews r WHERE r.wid=d.wid AND r.document_id=d.id)
                 OR EXISTS(SELECT FROM app.memory_posting p WHERE p.wid=d.wid AND p.ref=d.id
                     AND p.kind IN ('document','body','summary','matter'))
                 OR EXISTS(SELECT FROM app.memory_vectors v WHERE v.wid=d.wid AND v.kind='document' AND v.ref_id=d.id)
               )
             ORDER BY d.id COLLATE \"C\" LIMIT $3 FOR UPDATE OF d",
            bot,
            after,
            PAGE_LIMIT
        );
        if !ids.is_empty() {
            let doc_uses: Vec<String> = ids.iter().map(|id| format!("document:{id}")).collect();
            exec!(
                tx,
                "DELETE FROM app.memory_content WHERE wid=app.current_wid() AND document_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_document_versions WHERE wid=app.current_wid() AND document_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_document_reviews WHERE wid=app.current_wid() AND document_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_posting WHERE wid=app.current_wid() AND ref=ANY($1)
                 AND kind IN ('document','body','summary','matter')",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_vectors WHERE wid=app.current_wid() AND kind='document' AND ref_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.assistant_topic_members WHERE wid=app.current_wid() AND kind='document' AND ref_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.assistant_topic_member_scan WHERE wid=app.current_wid() AND kind='document' AND ref_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.assistant_memory_uses WHERE wid=app.current_wid() AND message_id=ANY($1)",
                &doc_uses
            );
            exec!(
                tx,
                "DELETE FROM app.memory_project_merges WHERE wid=app.current_wid() AND history->'documents' ?| $1",
                &ids
            );
            if val!(tx, "SELECT to_regclass('app.kb_links') IS NOT NULL") {
                exec!(
                    tx,
                    "DELETE FROM app.kb_links WHERE wid=app.current_wid()
                     AND (from_document_id=ANY($1) OR to_document_id=ANY($1))",
                    &ids
                );
            }
            if val!(tx, "SELECT to_regclass('app.document_chunks') IS NOT NULL") {
                exec!(
                    tx,
                    "DELETE FROM app.document_chunks WHERE wid=app.current_wid() AND document_id=ANY($1)",
                    &ids
                );
            }
            exec!(
                tx,
                "UPDATE app.memory_documents
                 SET status='deleted',
                     title='',
                     summary='',
                     storage_key='',
                     content_hash=repeat('0',64),
                     source_json='{}',
                     book_id=NULL,
                     page_slug=NULL,
                     page_order=0,
                     access_level='L3',
                     version=version+1,
                     updated_at=$2
                 WHERE wid=app.current_wid() AND id=ANY($1)",
                &ids,
                at
            );
            tx.drop_refs(&ids, &[]).await?;
            if ids.len() == PAGE_LIMIT as usize {
                return Ok(ids.last().map(|id| format!("doc:{id}")));
            }
        }
    }

    // 2. Detach retired bot attribution from surviving workspace-shared
    //    documents where safe (active workspace docs belonging to a workspace
    //    book still attributed to `bot` are detached automatically by trigger
    //    `memory_release_book_pages` when D26 runs next in Phase::Memories).
    if cursor.is_empty() || cursor.starts_with("doc:") || cursor.starts_with("wsdoc:") {
        let after = cursor.strip_prefix("wsdoc:").unwrap_or("");
        let has_books: bool = val!(tx, "SELECT to_regclass('app.kb_books') IS NOT NULL");
        let book_guard = if has_books {
            "AND (d.book_id IS NULL OR d.status<>'active' OR NOT EXISTS(
                SELECT FROM app.kb_books k
                WHERE k.wid=d.wid AND k.id=d.book_id AND k.status='active' AND k.bot_id=$1
            ))"
        } else {
            ""
        };
        let sql = format!(
            "WITH page AS (
                SELECT d.id FROM app.memory_documents d
                WHERE d.wid=app.current_wid() AND d.scope='workspace' AND d.bot_id=$1
                  AND d.id COLLATE \"C\">$2 {book_guard}
                ORDER BY d.id COLLATE \"C\" LIMIT $3 FOR UPDATE OF d
            )
            UPDATE app.memory_documents d SET bot_id=NULL
            FROM page p WHERE d.wid=app.current_wid() AND d.id=p.id
            RETURNING d.id"
        );
        let detached: Vec<String> = vals!(tx, &sql, bot, after, PAGE_LIMIT);
        if detached.len() == PAGE_LIMIT as usize {
            return Ok(detached.into_iter().max().map(|id| format!("wsdoc:{id}")));
        }
    }

    // 3. Scrub bot-private workspace_memories (and their versions/indexes/vectors).
    if cursor.is_empty()
        || cursor.starts_with("doc:")
        || cursor.starts_with("wsdoc:")
        || cursor.starts_with("note:")
    {
        let after = cursor.strip_prefix("note:").unwrap_or("");
        let ids: Vec<String> = vals!(
            tx,
            "SELECT n.id FROM app.workspace_memories n
             WHERE n.wid=app.current_wid() AND n.scope='bot' AND n.bot_id=$1
               AND n.id COLLATE \"C\">$2
               AND (
                 n.status<>'deleted'
                 OR n.title<>'[已遗忘]'
                 OR n.content<>''
                 OR n.tags_json<>'[]'
                 OR (n.source_ref<>'' AND n.source_ref NOT LIKE 'forgotten:%')
                 OR EXISTS(
                   SELECT FROM app.workspace_memory_versions v
                   WHERE v.wid=n.wid AND v.memory_id=n.id
                     AND (v.title<>'[已遗忘]' OR v.content<>'' OR v.tags_json<>'[]')
                 )
                 OR EXISTS(
                   SELECT FROM app.memory_posting p
                   WHERE p.wid=n.wid AND p.kind='workspace_memory' AND p.ref=n.id
                 )
                 OR EXISTS(
                   SELECT FROM app.memory_vectors v
                   WHERE v.wid=n.wid AND v.kind='workspace_memory' AND v.ref_id=n.id
                 )
               )
             ORDER BY n.id COLLATE \"C\" LIMIT $3 FOR UPDATE OF n",
            bot,
            after,
            PAGE_LIMIT
        );
        if !ids.is_empty() {
            exec!(
                tx,
                "UPDATE app.workspace_memory_versions
                 SET title='[已遗忘]', content='', tags_json='[]'
                 WHERE wid=app.current_wid() AND memory_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "UPDATE app.workspace_memories
                 SET title='[已遗忘]',
                     content='',
                     tags_json='[]',
                     status='deleted',
                     version=version+1,
                     updated_at=$2,
                     source_ref=CASE
                       WHEN source_ref='' OR source_ref LIKE 'forgotten:%' THEN source_ref
                       ELSE 'forgotten:'||encode(sha256(convert_to(source_ref,'UTF8')),'hex')
                     END
                 WHERE wid=app.current_wid() AND id=ANY($1)",
                &ids,
                at
            );
            exec!(
                tx,
                "DELETE FROM app.memory_vectors WHERE wid=app.current_wid() AND kind='workspace_memory' AND ref_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_posting WHERE wid=app.current_wid() AND kind='workspace_memory' AND ref=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_project_merges WHERE wid=app.current_wid() AND history->'notes' ?| $1",
                &ids
            );
            tx.drop_refs(&ids, &[]).await?;
            if ids.len() == PAGE_LIMIT as usize {
                return Ok(ids.last().map(|id| format!("note:{id}")));
            }
        }
    }

    // 4. Detach retired bot attribution from surviving workspace/project notes
    //    without altering shared content or visibility.
    if cursor.is_empty()
        || cursor.starts_with("doc:")
        || cursor.starts_with("wsdoc:")
        || cursor.starts_with("note:")
        || cursor.starts_with("wsnote:")
    {
        let after = cursor.strip_prefix("wsnote:").unwrap_or("");
        let detached: Vec<String> = vals!(
            tx,
            "WITH page AS (
                SELECT id FROM app.workspace_memories
                WHERE wid=app.current_wid() AND scope IN ('workspace','project')
                  AND bot_id=$1 AND id COLLATE \"C\">$2
                ORDER BY id COLLATE \"C\" LIMIT $3 FOR UPDATE
            )
            UPDATE app.workspace_memories n SET bot_id=NULL
            FROM page p WHERE n.wid=app.current_wid() AND n.id=p.id
            RETURNING n.id",
            bot,
            after,
            PAGE_LIMIT
        );
        if detached.len() == PAGE_LIMIT as usize {
            return Ok(detached.into_iter().max().map(|id| format!("wsnote:{id}")));
        }
    }

    // 5. Delete bot-private assistant_memories & assistant_topics (never delete
    //    surviving `owner='user'` topics).
    if cursor.is_empty()
        || cursor.starts_with("doc:")
        || cursor.starts_with("wsdoc:")
        || cursor.starts_with("note:")
        || cursor.starts_with("wsnote:")
        || cursor.starts_with("mem:")
    {
        let after = cursor.strip_prefix("mem:").unwrap_or("");
        let ids: Vec<String> = vals!(
            tx,
            "SELECT m.id FROM app.assistant_memories m
             WHERE m.wid=app.current_wid() AND m.bot_id=$1
               AND m.id COLLATE \"C\">$2
               AND NOT EXISTS(
                 SELECT FROM app.assistant_topics t
                 WHERE t.wid=m.wid AND t.topic_id=m.id AND t.owner='user'
               )
             ORDER BY m.id COLLATE \"C\" LIMIT $3 FOR UPDATE OF m",
            bot,
            after,
            PAGE_LIMIT
        );
        if !ids.is_empty() {
            tx.drop_refs(&ids, &[]).await?;
            exec!(
                tx,
                "DELETE FROM app.topic_pairs_judged WHERE wid=app.current_wid() AND (a=ANY($1) OR b=ANY($1))",
                &ids
            );
            for table in [
                "assistant_topic_members",
                "assistant_topic_moves",
                "user_topic_indexed",
                "user_topic_access",
                "resident_shortened",
                "topic_delegations",
            ] {
                exec!(
                    tx,
                    &format!(
                        "DELETE FROM app.{table} WHERE wid=app.current_wid() AND topic_id=ANY($1)"
                    ),
                    &ids
                );
            }
            exec!(
                tx,
                "DELETE FROM app.assistant_topic_evidence WHERE wid=app.current_wid() AND (topic_id=ANY($1) OR memory_id=ANY($1))",
                &ids
            );
            exec!(
                tx,
                "UPDATE app.assistant_topics SET parent_id=NULL, overview_stale=1
                 WHERE wid=app.current_wid() AND parent_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "UPDATE app.assistant_topics SET split_from=NULL
                 WHERE wid=app.current_wid() AND split_from=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.assistant_topics WHERE wid=app.current_wid() AND topic_id=ANY($1) AND owner<>'user'",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.assistant_memory_versions WHERE wid=app.current_wid() AND id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_vectors WHERE wid=app.current_wid() AND kind='memory' AND ref_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_posting WHERE wid=app.current_wid() AND ref=ANY($1) AND kind IN ('memory','topic-alias')",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.assistant_memories WHERE wid=app.current_wid() AND id=ANY($1)",
                &ids
            );
            if ids.len() == PAGE_LIMIT as usize {
                return Ok(ids.last().map(|id| format!("mem:{id}")));
            }
        }
        // Clean any orphaned bot-owned assistant_topics without a parent memory row.
        exec!(
            tx,
            "DELETE FROM app.assistant_topics
             WHERE wid=app.current_wid() AND bot_id=$1 AND owner<>'user'",
            bot
        );
    }

    // 6. Delete bot-owned conversation_episodes and their derived postings/vectors/refs.
    if cursor.is_empty()
        || cursor.starts_with("doc:")
        || cursor.starts_with("wsdoc:")
        || cursor.starts_with("note:")
        || cursor.starts_with("wsnote:")
        || cursor.starts_with("mem:")
        || cursor.starts_with("ep:")
    {
        let after = cursor.strip_prefix("ep:").unwrap_or("");
        let ids: Vec<String> = vals!(
            tx,
            "SELECT id FROM app.conversation_episodes
             WHERE wid=app.current_wid() AND bot_id=$1 AND id COLLATE \"C\">$2
             ORDER BY id COLLATE \"C\" LIMIT $3 FOR UPDATE",
            bot,
            after,
            EPISODE_LIMIT
        );
        if !ids.is_empty() {
            let ep_refs: Vec<String> = ids.iter().map(|id| format!("episode:{id}")).collect();
            exec!(
                tx,
                "DELETE FROM app.assistant_topic_members WHERE wid=app.current_wid() AND kind='episode' AND ref_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.assistant_topic_member_scan WHERE wid=app.current_wid() AND kind='episode' AND ref_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_vectors WHERE wid=app.current_wid() AND kind='episode' AND ref_id=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.memory_posting WHERE wid=app.current_wid() AND kind='episode' AND ref=ANY($1)",
                &ids
            );
            exec!(
                tx,
                "DELETE FROM app.assistant_memory_uses WHERE wid=app.current_wid() AND message_id=ANY($1)",
                &ep_refs
            );
            exec!(
                tx,
                "DELETE FROM app.conversation_episodes WHERE wid=app.current_wid() AND id=ANY($1)",
                &ids
            );
            tx.drop_refs(&[], &ep_refs).await?;
            if ids.len() == EPISODE_LIMIT as usize {
                return Ok(ids.last().map(|id| format!("ep:{id}")));
            }
        }
    }

    // 7. Elect replacement stewards for surviving user-owned topics that lost
    //    their steward when `bot` was retired.
    let excluded = [bot];
    let elected: Vec<String> = vals!(
        tx,
        concat!(
            "INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at) ",
            include_str!("privacy/stewards.sql"),
            " ORDER BY t.topic_id COLLATE \"C\" LIMIT $4
              ON CONFLICT(wid,topic_id,principal) DO UPDATE
                SET role='steward', granted_by_bot='system', quote='', task_id='', updated_at=excluded.updated_at
              RETURNING topic_id"
        ),
        OWNER,
        &excluded[..],
        at,
        PAGE_LIMIT
    );
    if elected.len() == PAGE_LIMIT as usize {
        return Ok(elected.into_iter().max().map(|id| format!("steward:{id}")));
    }

    Ok(None)
}

impl Cleaner<PgWrite> for MemoryCleanup {
    fn clean<'a>(&'a self, tx: &'a mut PgWrite, page: Cleanup<'a>) -> Pending<'a, Page> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let status: Option<String> = opt!(
                tx,
                "SELECT status FROM app.bots WHERE wid=app.current_wid() AND id=$1 FOR UPDATE",
                page.bot
            );
            if status.as_deref() != Some("deleted") {
                return Err(CoreError::Conflict);
            }
            let next = match page.phase {
                Phase::References => clean_references_page(tx, page.bot, page.cursor).await?,
                Phase::Versions => clean_versions_page(tx, page.bot, page.cursor).await?,
                Phase::Memories => clean_memories_page(tx, page.bot, page.cursor).await?,
                _ => return Err(CoreError::Invalid),
            };
            Ok(Page { next })
        })
    }

    fn verify<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        _operation: &'a str,
        bot: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            let clean: bool = val!(
                tx,
                "SELECT NOT EXISTS(
                    SELECT FROM app.memory_documents d
                    WHERE d.wid=app.current_wid() AND d.scope='bot' AND d.bot_id=$1
                      AND (
                        d.status<>'deleted'
                        OR d.title NOT IN ('','[已遗忘]')
                        OR d.summary<>''
                        OR d.storage_key<>''
                        OR d.content_hash NOT IN (repeat('0',64), encode(sha256(''::bytea),'hex'))
                        OR d.source_json<>'{}'
                        OR d.book_id IS NOT NULL
                        OR d.page_slug IS NOT NULL
                        OR d.page_order<>0
                        OR d.access_level<>'L3'
                        OR EXISTS(SELECT FROM app.memory_content c WHERE c.wid=d.wid AND c.document_id=d.id)
                        OR EXISTS(SELECT FROM app.memory_document_versions v WHERE v.wid=d.wid AND v.document_id=d.id)
                        OR EXISTS(SELECT FROM app.memory_document_reviews r WHERE r.wid=d.wid AND r.document_id=d.id)
                        OR EXISTS(SELECT FROM app.memory_posting p WHERE p.wid=d.wid AND p.ref=d.id
                            AND p.kind IN ('document','body','summary','matter'))
                        OR EXISTS(SELECT FROM app.memory_vectors v WHERE v.wid=d.wid AND v.kind='document' AND v.ref_id=d.id)
                      )
                    UNION ALL
                    SELECT FROM app.memory_documents d
                    WHERE d.wid=app.current_wid() AND d.scope='workspace' AND d.bot_id=$1
                    UNION ALL
                    SELECT FROM app.workspace_memories n
                    WHERE n.wid=app.current_wid() AND n.scope='bot' AND n.bot_id=$1
                      AND (
                        n.status<>'deleted'
                        OR n.title<>'[已遗忘]'
                        OR n.content<>''
                        OR n.tags_json<>'[]'
                        OR (n.source_ref<>'' AND n.source_ref NOT LIKE 'forgotten:%')
                        OR EXISTS(
                          SELECT FROM app.workspace_memory_versions v
                          WHERE v.wid=n.wid AND v.memory_id=n.id
                            AND (v.title<>'[已遗忘]' OR v.content<>'' OR v.tags_json<>'[]')
                        )
                        OR EXISTS(SELECT FROM app.memory_posting p WHERE p.wid=n.wid AND p.kind='workspace_memory' AND p.ref=n.id)
                        OR EXISTS(SELECT FROM app.memory_vectors v WHERE v.wid=n.wid AND v.kind='workspace_memory' AND v.ref_id=n.id)
                      )
                    UNION ALL
                    SELECT FROM app.workspace_memories n
                    WHERE n.wid=app.current_wid() AND n.scope IN ('workspace','project') AND n.bot_id=$1
                    UNION ALL
                    SELECT FROM app.assistant_memories m
                    WHERE m.wid=app.current_wid() AND m.bot_id=$1
                      AND NOT EXISTS(
                        SELECT FROM app.assistant_topics t
                        WHERE t.wid=m.wid AND t.topic_id=m.id AND t.owner='user'
                      )
                    UNION ALL
                    SELECT FROM app.assistant_topics t
                    WHERE t.wid=app.current_wid()
                      AND ((t.bot_id=$1 AND t.owner<>'user') OR (t.owner='user' AND t.maintainer=$1))
                    UNION ALL
                    SELECT FROM app.conversation_episodes e
                    WHERE e.wid=app.current_wid() AND e.bot_id=$1
                    UNION ALL
                    SELECT FROM app.assistant_core_memory c
                    WHERE c.wid=app.current_wid() AND c.scope='bot' AND c.bot_id=$1
                    UNION ALL
                    SELECT FROM app.assistant_working_notes w
                    WHERE w.wid=app.current_wid()
                      AND (w.bot_id=$1 OR w.task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1))
                    UNION ALL
                    SELECT FROM app.assistant_memory_imports WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.assistant_memory_migrations WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.assistant_memory_settings WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.assistant_memory_steps WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.assistant_topic_members WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.assistant_topic_member_scan WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.assistant_topic_moves WHERE wid=app.current_wid() AND bot_id=$1
                      AND topic_id NOT IN (SELECT topic_id FROM app.assistant_topics WHERE wid=app.current_wid() AND owner='user')
                    UNION ALL
                    SELECT FROM app.assistant_topic_organize WHERE wid=app.current_wid() AND (bot_id=$1 OR bot_id='user:'||$1)
                    UNION ALL
                    SELECT FROM app.assistant_topic_state WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.memory_deletion_reviews WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.memory_work WHERE wid=app.current_wid() AND (bot_id=$1 OR organizer=$1)
                    UNION ALL
                    SELECT FROM app.memory_model_results WHERE wid=app.current_wid() AND author=$1
                    UNION ALL
                    SELECT FROM app.memory_episode_requests WHERE wid=app.current_wid()
                      AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=app.current_wid() AND bot_id=$1)
                    UNION ALL
                    SELECT FROM app.conversation_topic_marks WHERE wid=app.current_wid()
                      AND conversation_id IN (SELECT id FROM app.conversations WHERE wid=app.current_wid() AND bot_id=$1)
                    UNION ALL
                    SELECT FROM app.resident_shortened WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.task_recall WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.topic_delegations WHERE wid=app.current_wid()
                      AND (target_bot_id=$1 OR task_id IN (SELECT id FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1))
                    UNION ALL
                    SELECT FROM app.user_topic_indexed WHERE wid=app.current_wid() AND bot_id=$1
                    UNION ALL
                    SELECT FROM app.user_topic_access WHERE wid=app.current_wid() AND principal=$1
                    UNION ALL
                    SELECT FROM app.workspace_memory_settings WHERE wid=app.current_wid() AND organizer_bot_id=$1
                )",
                bot
            );
            if !clean {
                return Ok(false);
            }
            if val!(tx, "SELECT to_regclass('app.document_chunks') IS NOT NULL") {
                let chunks_clean: bool = val!(
                    tx,
                    "SELECT NOT EXISTS(
                        SELECT FROM app.document_chunks ch
                        JOIN app.memory_documents d ON d.wid=ch.wid AND d.id=ch.document_id
                        WHERE ch.wid=app.current_wid() AND d.scope='bot' AND d.bot_id=$1
                    )",
                    bot
                );
                if !chunks_clean {
                    return Ok(false);
                }
            }
            let excluded = [bot];
            let missing_steward: bool = val!(
                tx,
                concat!("SELECT EXISTS(", include_str!("privacy/stewards.sql"), ")"),
                OWNER,
                &excluded[..],
                now()
            );
            Ok(!missing_steward)
        })
    }
}
