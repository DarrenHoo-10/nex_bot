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
//!   records, elects replacement stewards for surviving user topics, and
//!   transfers surviving user-owned topics still attributed to the retired bot
//!   to their effective active steward.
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

/// Selects surviving active `owner='user'` topics still attributed to the
/// retiring bot (`$2`) that have an effective active steward under the
/// existing `TOPIC_CTES` ancestor-precedence rules (explicit principal over
/// `'*'`, nearest ancestor up to 3 hops). Prefers memory-enabled active
/// stewards, nearest grant depth, explicit steward over wildcard, then recent
/// user activity and bot id.
const USER_TOPIC_STEWARD_HANDOFF: &str = r#"
WITH RECURSIVE active_topics AS (
    SELECT t.wid, t.topic_id, t.parent_id
    FROM app.assistant_topics t
    JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id
    WHERE t.wid=app.current_wid() AND t.owner='user' AND m.status='active'
), ancestors AS (
    SELECT wid, topic_id AS leaf, topic_id, parent_id, ARRAY[topic_id] AS path
    FROM active_topics
    UNION ALL
    SELECT a.wid, a.leaf, p.topic_id, p.parent_id, a.path || p.topic_id
    FROM ancestors a
    JOIN active_topics p ON p.wid=a.wid AND p.topic_id=a.parent_id
    WHERE NOT p.topic_id=ANY(a.path)
)
SELECT t.topic_id, c.id AS steward_id
FROM app.assistant_topics t
JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id
CROSS JOIN LATERAL (
    SELECT b.id
    FROM app.bots b
    CROSS JOIN LATERAL (
        SELECT
            (array_agg(u.role ORDER BY cardinality(a.path), (u.principal=b.id) DESC)
                FILTER (WHERE u.role IS NOT NULL AND cardinality(a.path)<=3))[1] AS role,
            (array_agg(u.principal=b.id ORDER BY cardinality(a.path), (u.principal=b.id) DESC)
                FILTER (WHERE u.role IS NOT NULL AND cardinality(a.path)<=3))[1] AS explicit_grant,
            (array_agg(cardinality(a.path) ORDER BY cardinality(a.path), (u.principal=b.id) DESC)
                FILTER (WHERE u.role IS NOT NULL AND cardinality(a.path)<=3))[1] AS grant_depth
        FROM ancestors a
        LEFT JOIN app.user_topic_access u
          ON u.wid=a.wid AND u.topic_id=a.topic_id AND u.principal IN ('*', b.id)
        WHERE a.wid=t.wid AND a.leaf=t.topic_id
    ) eff
    WHERE b.wid=t.wid
      AND b.status='active'
      AND b.owner_user_id=$1
      AND b.id<>$2
      AND eff.role='steward'
    ORDER BY
      EXISTS(
        SELECT FROM app.assistant_memory_settings s
        WHERE s.wid=b.wid AND s.bot_id=b.id AND s.enabled=1
      ) DESC,
      eff.grant_depth ASC NULLS LAST,
      coalesce(eff.explicit_grant, false) DESC,
      (SELECT max(created_ms) FROM app.message WHERE wid=b.wid AND bot_id=b.id AND role='user') DESC NULLS LAST,
      b.id COLLATE "C"
    LIMIT 1
) c
WHERE t.wid=app.current_wid()
  AND t.owner='user'
  AND m.status='active'
  AND (t.bot_id=$2 OR m.bot_id=$2)
  AND t.topic_id COLLATE "C">$3
ORDER BY t.topic_id COLLATE "C"
LIMIT $4
"#;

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
        "DELETE FROM app.knowledge_attempts WHERE wid=app.current_wid() AND bot_id=$1",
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
    if !cursor.starts_with("handoff:") {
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
    }

    // 8. Reassign surviving active user-owned topics (and their matching
    //    assistant_memories rows) still attributed to `bot` to their effective
    //    active steward — covering both stewards that already held the role
    //    prior to deletion and newly elected stewards from step 7.
    let after = cursor.strip_prefix("handoff:").unwrap_or("");
    let handoffs: Vec<(String, String)> = sqlx::query_as(USER_TOPIC_STEWARD_HANDOFF)
        .bind(OWNER)
        .bind(bot)
        .bind(after)
        .bind(PAGE_LIMIT)
        .fetch_all(tx.connection())
        .await
        .map_err(db_error)?;
    if !handoffs.is_empty() {
        let topic_ids: Vec<String> = handoffs.iter().map(|(t, _)| t.clone()).collect();
        let steward_ids: Vec<String> = handoffs.iter().map(|(_, s)| s.clone()).collect();
        exec!(
            tx,
            "UPDATE app.assistant_memories m
             SET bot_id=h.steward_id
             FROM unnest($2::text[], $3::text[]) AS h(topic_id, steward_id)
             WHERE m.wid=app.current_wid()
               AND m.id=h.topic_id
               AND m.bot_id=$1
               AND EXISTS(
                 SELECT FROM app.assistant_topics t
                 WHERE t.wid=m.wid AND t.topic_id=m.id AND t.owner='user'
               )",
            bot,
            &topic_ids,
            &steward_ids
        );
        exec!(
            tx,
            "UPDATE app.assistant_topics t
             SET bot_id=h.steward_id,
                 maintainer=CASE
                   WHEN t.maintainer IS NULL OR t.maintainer=$1 THEN h.steward_id
                   ELSE t.maintainer
                 END
             FROM unnest($2::text[], $3::text[]) AS h(topic_id, steward_id)
             WHERE t.wid=app.current_wid()
               AND t.topic_id=h.topic_id
               AND t.owner='user'
               AND t.bot_id=$1",
            bot,
            &topic_ids,
            &steward_ids
        );
        if handoffs.len() == PAGE_LIMIT as usize {
            return Ok(handoffs
                .last()
                .map(|(topic_id, _)| format!("handoff:{topic_id}")));
        }
    }

    Ok(None)
}

impl Cleaner<PgWrite> for MemoryCleanup {
    fn clean<'a>(&'a self, tx: &'a mut PgWrite, page: Cleanup<'a>) -> Pending<'a, Page> {
        Box::pin(async move {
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
                    SELECT FROM app.knowledge_attempts WHERE wid=app.current_wid() AND bot_id=$1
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
            if missing_steward {
                return Ok(false);
            }
            let pending_handoff = sqlx::query_as::<_, (String, String)>(USER_TOPIC_STEWARD_HANDOFF)
                .bind(OWNER)
                .bind(bot)
                .bind("")
                .bind(1_i64)
                .fetch_optional(tx.connection())
                .await
                .map_err(db_error)?
                .is_some();
            Ok(!pending_handoff)
        })
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::{
        Store, WriteTx,
        domains::memory::tests::organizer_flow::context,
        postgres::fixture::{call, isolated},
    };

    async fn run_cleanup_phase(
        store: &crate::postgres::PgStore,
        ctx: &core_domain::access::WorkspaceContext,
        fence: &core_domain::access::WriteFence,
        op_id: &str,
        bot: &str,
        phase: Phase,
    ) {
        let cleaner = MemoryCleanup;
        let mut cursor = String::new();
        for _ in 0..16 {
            let mut tx = store.write(ctx, fence).await.unwrap();
            sqlx::query("SELECT set_config('app.bot_cleanup_operation',$1,true)")
                .bind(op_id)
                .execute(tx.connection())
                .await
                .unwrap();
            let page = cleaner
                .clean(
                    &mut tx,
                    Cleanup {
                        operation: op_id,
                        bot,
                        phase,
                        cursor: &cursor,
                    },
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            match page.next {
                Some(next) => cursor = next,
                None => return,
            }
        }
        panic!("cleanup phase {:?} did not converge", phase);
    }

    #[tokio::test]
    async fn ordinary_bot_deletion_hands_off_user_topics_to_existing_and_elected_stewards() {
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = context(db.wid, Principal::User(OWNER.into())).await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let op_id = "op-delete-bot-a";

            db.seed(
                &store,
                &ctx,
                &fence,
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,owner_user_id,name,status) VALUES
                   (app.current_wid(),'bot-a','local-owner','Bot A','active'),
                   (app.current_wid(),'bot-b','local-owner','Bot B','active'),
                   (app.current_wid(),'bot-c','local-owner','Bot C','active');
                 INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
                 INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES
                   (app.current_wid(),'bot-a',1,1),
                   (app.current_wid(),'bot-b',1,1),
                   (app.current_wid(),'bot-c',1,1);
                 INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES
                   (app.current_wid(),'bot-a','local-owner'),
                   (app.current_wid(),'bot-b','local-owner'),
                   (app.current_wid(),'bot-c','local-owner');
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES
                   (app.current_wid(),'conv-a','bot-a','local-owner','open'),
                   (app.current_wid(),'conv-b','bot-b','local-owner','open');
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES
                   (app.current_wid(),'task-b','bot-b','local-owner','conv-b','running',1,100);
                 INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms) VALUES
                   (app.current_wid(),'msg-a','bot-a','local-owner',1,'conv-a','user','message','s-a','A 的原始记录',10),
                   (app.current_wid(),'msg-b','bot-b','local-owner',1,'conv-b','user','message','s-b','B 的有效来源',20);
                 -- t-elected: B was reader, elected steward on deleting A (container + child).
                 -- t-existing: B was already steward before deleting A.
                 -- t-orphan: no active bot has access -> must NOT leak to B or C.
                 -- m-private: bot-a private memory -> must be deleted, never transferred.
                 INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at) VALUES
                   (app.current_wid(),'t-elected','bot-a','topic','选举接任容器','容器摘要',
                    jsonb_build_array(
                      jsonb_build_object('id','msg-a','hash',encode(sha256(convert_to('A 的原始记录','UTF8')),'hex')),
                      jsonb_build_object('id','msg-b','hash',encode(sha256(convert_to('B 的有效来源','UTF8')),'hex'))
                    )::text,1,1),
                   (app.current_wid(),'t-elected-child','bot-a','topic','选举接任子主题','子主题内容',
                    jsonb_build_array(
                      jsonb_build_object('id','msg-b','hash',encode(sha256(convert_to('B 的有效来源','UTF8')),'hex'))
                    )::text,1,1),
                   (app.current_wid(),'t-existing','bot-a','topic','既有维护者主题','已有维护者内容',
                    jsonb_build_array(
                      jsonb_build_object('id','msg-a','hash',encode(sha256(convert_to('A 的原始记录','UTF8')),'hex')),
                      jsonb_build_object('id','msg-b','hash',encode(sha256(convert_to('B 的有效来源','UTF8')),'hex'))
                    )::text,1,1),
                   (app.current_wid(),'t-orphan','bot-a','topic','无接任者主题','受限内容',
                    jsonb_build_array(
                      jsonb_build_object('id','msg-b','hash',encode(sha256(convert_to('B 的有效来源','UTF8')),'hex'))
                    )::text,1,1),
                   (app.current_wid(),'m-private','bot-a','topic','A 私有记忆','绝不外泄',
                    jsonb_build_array(
                      jsonb_build_object('id','msg-a','hash',encode(sha256(convert_to('A 的原始记录','UTF8')),'hex'))
                    )::text,1,1);
                 INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner,role,parent_id,maintainer,overview_stale) VALUES
                   (app.current_wid(),'t-elected','bot-a','容器摘要','user','container',NULL,'bot-a',0),
                   (app.current_wid(),'t-elected-child','bot-a','子主题摘要','user','leaf','t-elected','bot-a',0),
                   (app.current_wid(),'t-existing','bot-a','已有维护者摘要','user','leaf',NULL,'bot-a',0),
                   (app.current_wid(),'t-orphan','bot-a','无接任者摘要','user','leaf',NULL,'bot-a',0),
                   (app.current_wid(),'m-private','bot-a','私有摘要','bot','leaf',NULL,NULL,0);
                 INSERT INTO app.user_topic_access(wid,topic_id,principal,role,granted_by_bot,task_id,quote,updated_at) VALUES
                   (app.current_wid(),'t-elected','bot-a','steward','bot-a','','',1),
                   (app.current_wid(),'t-elected','bot-b','reader','bot-a','','',1),
                   (app.current_wid(),'t-elected','bot-c','none','bot-a','','',1),
                   (app.current_wid(),'t-existing','bot-a','steward','bot-a','','',1),
                   (app.current_wid(),'t-existing','bot-b','steward','bot-a','','',1),
                   (app.current_wid(),'t-existing','bot-c','none','bot-a','','',1),
                   (app.current_wid(),'t-orphan','bot-a','steward','bot-a','','',1),
                   (app.current_wid(),'t-orphan','bot-c','none','bot-a','','',1);",
            )
            .await;

            // Mark bot-a deleted under an active ordinary-deletion lifecycle op.
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase)
                     VALUES(app.current_wid(),'{op_id}','prev-1','bot-a',30,'memories');
                     UPDATE app.bots SET status='deleted', version=version+1 WHERE id='bot-a';"
                ),
            )
            .await;

            // Before cleanup finishes, verify must report incomplete (stewards & handoffs pending).
            {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                assert!(
                    !MemoryCleanup
                        .verify(&mut tx, op_id, "bot-a")
                        .await
                        .unwrap()
                );
            }

            run_cleanup_phase(&store, &ctx, &fence, op_id, "bot-a", Phase::References).await;
            run_cleanup_phase(&store, &ctx, &fence, op_id, "bot-a", Phase::Versions).await;
            run_cleanup_phase(&store, &ctx, &fence, op_id, "bot-a", Phase::Memories).await;

            {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                assert!(
                    MemoryCleanup
                        .verify(&mut tx, op_id, "bot-a")
                        .await
                        .unwrap()
                );
                tx.commit().await.unwrap();
            }

            // Verify ownership handoff and private-memory deletion in DB.
            {
                let mut read = store.read(&ctx).await.unwrap();
                for tid in ["t-elected", "t-elected-child", "t-existing"] {
                    let (m_bot, t_bot, maint): (String, String, Option<String>) = sqlx::query_as(
                        "SELECT m.bot_id, t.bot_id, t.maintainer
                         FROM app.assistant_memories m
                         JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
                         WHERE m.id=$1",
                    )
                    .bind(tid)
                    .fetch_one(read.connection())
                    .await
                    .unwrap();
                    assert_eq!(m_bot, "bot-b", "{tid}");
                    assert_eq!(t_bot, "bot-b", "{tid}");
                    assert_eq!(maint.as_deref(), Some("bot-b"), "{tid}");
                }
                // Orphan user topic without any eligible active steward stays un-transferred.
                let (orphan_m_bot, orphan_t_bot, orphan_maint): (String, String, Option<String>) =
                    sqlx::query_as(
                        "SELECT m.bot_id, t.bot_id, t.maintainer
                         FROM app.assistant_memories m
                         JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
                         WHERE m.id='t-orphan'",
                    )
                    .fetch_one(read.connection())
                    .await
                    .unwrap();
                assert_eq!(orphan_m_bot, "bot-a");
                assert_eq!(orphan_t_bot, "bot-a");
                assert_eq!(orphan_maint, None);

                // Bot A's private memory was deleted.
                let private_exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM app.assistant_memories WHERE id='m-private')",
                )
                .fetch_one(read.connection())
                .await
                .unwrap();
                assert!(!private_exists);

                // Bot B can read both newly-elected and pre-existing steward topics,
                // and cannot see the orphan topic or Bot A's private memory.
                let reader_b = Reader {
                    owner: OWNER,
                    bot: "bot-b",
                    public: false,
                    search_allowed: true,
                };
                let rows_b = read
                    .memory_rows(
                        &reader_b,
                        Pool::Memory,
                        &Filter {
                            all: true,
                            exact: true,
                            ..Default::default()
                        },
                        20,
                    )
                    .await
                    .unwrap();
                let ids_b: HashSet<&str> = rows_b.iter().map(|r| r.id.as_str()).collect();
                assert!(ids_b.contains("t-elected"));
                assert!(ids_b.contains("t-elected-child"));
                assert!(ids_b.contains("t-existing"));
                assert!(!ids_b.contains("t-orphan"));
                assert!(!ids_b.contains("m-private"));

                // Unauthorized Bot C cannot read any of the topics.
                let reader_c = Reader {
                    owner: OWNER,
                    bot: "bot-c",
                    public: false,
                    search_allowed: true,
                };
                let rows_c = read
                    .memory_rows(
                        &reader_c,
                        Pool::Memory,
                        &Filter {
                            all: true,
                            exact: true,
                            ..Default::default()
                        },
                        20,
                    )
                    .await
                    .unwrap();
                assert!(rows_c.is_empty());
            }

            // Bot B can also inspect and manage the handed-off topics via memory_topic_tool.
            let reader_b = Reader {
                owner: OWNER,
                bot: "bot-b",
                public: false,
                search_allowed: true,
            };
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let catalog = tx
                .memory_topic_tool(&reader_b, "task-b", &json!({"op":"tree"}))
                .await
                .unwrap();
            let catalog_str = catalog.to_string();
            assert!(catalog_str.contains("t-elected"));
            assert!(catalog_str.contains("t-elected-child"));
            assert!(catalog_str.contains("t-existing"));
            assert!(!catalog_str.contains("t-orphan"));
            assert!(!catalog_str.contains("m-private"));
            let access_existing = tx
                .memory_topic_tool(
                    &reader_b,
                    "task-b",
                    &json!({"op":"access","topic":"t-existing"}),
                )
                .await
                .unwrap();
            assert_eq!(access_existing["you"], "steward");
            let access_elected = tx
                .memory_topic_tool(
                    &reader_b,
                    "task-b",
                    &json!({"op":"access","topic":"t-elected"}),
                )
                .await
                .unwrap();
            assert_eq!(access_elected["you"], "steward");
            tx.commit().await.unwrap();
        })
        .await;
    }
}
