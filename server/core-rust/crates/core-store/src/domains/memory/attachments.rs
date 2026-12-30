//! D14/D27 memory attachment references, permission boundaries, and reusable
//! ownership queries for retention and future D27 bot lifecycle cleanup.
//!
//! Never authorize an attachment merely because `session_id` starts with
//! `memory:` or names an existing target ID. Every grant requires live,
//! non-revoked, non-forgotten D27 evidence that actually references
//! `/api/attachments/<id>` within the caller's authorized scope.
use super::*;
use core_domain::domains::attachments::Record;
use core_domain::domains::identity::finance_capability_scope;

const OWNER: &str = "local-owner";

/// Caller scope for checking whether a D27 memory reference authorizes reading
/// an attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryAttachmentScope<'a> {
    /// Authenticated workspace owner HTTP session (non-finance).
    /// `bot` is `None` for `/api/attachments/{id}` and `Some(target)` for
    /// `/api/preview` / `/api/preview/raw` / annotations.
    Owner {
        bot: Option<&'a str>,
        external_bot: bool,
    },
    /// Active local assistant task (`attachment.read`), resolved from live
    /// `tool_caller`, `task_memory_reader`, and `memory_local_request`.
    Task {
        bot: &'a str,
        public: bool,
        search_allowed: bool,
        local_notes: bool,
    },
    /// Authenticated external bot (`Principal::ExternalBot`), restricted to
    /// non-private shared workspace memory (`L1`/`L2` non-decision workspace
    /// docs and normal workspace/project notes).
    ExternalBot { bot: &'a str },
}

/// Reusable ownership summary of live D27 memory records legitimately
/// referencing a single attachment. Used by D14 retention/sweep and reusable
/// by future D06/D27 bot lifecycle cleanup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryAttachmentOwnership {
    /// Live workspace-scoped memory documents (`scope='workspace'`).
    pub workspace_documents: Vec<String>,
    /// Live bot-private memory documents (`scope='bot'`): `(doc_id, bot_id)`.
    pub bot_documents: Vec<(String, String)>,
    /// Live shared workspace/project notes (`workspace_memories`).
    pub shared_notes: Vec<String>,
    /// Live bot-private notes (`workspace_memories.scope='bot'`): `(note_id, bot_id)`.
    pub bot_notes: Vec<(String, String)>,
    /// Live verified user-owned assistant topics (`assistant_topics.owner='user'`).
    pub user_topics: Vec<String>,
    /// Live verified bot-owned assistant memories (`assistant_memories`): `(memory_id, bot_id)`.
    pub bot_memories: Vec<(String, String)>,
    /// Live non-redacted conversation episodes: `(episode_id, bot_id)`.
    pub bot_episodes: Vec<(String, String)>,
}

impl MemoryAttachmentOwnership {
    pub fn has_any_live_reference(&self) -> bool {
        !self.workspace_documents.is_empty()
            || !self.bot_documents.is_empty()
            || !self.shared_notes.is_empty()
            || !self.bot_notes.is_empty()
            || !self.user_topics.is_empty()
            || !self.bot_memories.is_empty()
            || !self.bot_episodes.is_empty()
    }

    /// Whether at least one live D27 reference survives deleting/resetting `bot`.
    pub fn has_surviving_reference_without_bot(&self, bot: &str) -> bool {
        !self.workspace_documents.is_empty()
            || !self.shared_notes.is_empty()
            || !self.user_topics.is_empty()
            || self.bot_documents.iter().any(|(_, owner)| owner != bot)
            || self.bot_notes.iter().any(|(_, owner)| owner != bot)
            || self.bot_memories.iter().any(|(_, owner)| owner != bot)
            || self.bot_episodes.iter().any(|(_, owner)| owner != bot)
    }

    /// Whether `bot` itself owns any private D27 reference to this attachment.
    pub fn has_bot_private_reference(&self, bot: &str) -> bool {
        self.bot_documents.iter().any(|(_, owner)| owner == bot)
            || self.bot_notes.iter().any(|(_, owner)| owner == bot)
            || self.bot_memories.iter().any(|(_, owner)| owner == bot)
            || self.bot_episodes.iter().any(|(_, owner)| owner == bot)
    }
}

/// Reusable per-bot D27 ownership summary for future D06/D27 lifecycle
/// inspection, cleanup planning, and post-cleanup verification (read-only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BotMemoryOwnership {
    /// Active bot-private memory documents (`scope='bot'`).
    pub bot_documents: i64,
    /// Active bot-private automatic memories (excluding `user`-owned topics).
    pub bot_memories: i64,
    /// Active bot-private workspace notes (`scope='bot'`).
    pub bot_notes: i64,
    /// Conversation episodes owned by this bot.
    pub episodes: i64,
    /// Surviving shared `user`-owned topics maintained by or attributed to this bot.
    pub shared_user_topics: i64,
    /// Surviving active workspace documents authored by this bot.
    pub workspace_documents: i64,
}

impl BotMemoryOwnership {
    /// Total bot-private memory records owned exclusively by this bot
    /// (matches legacy `AssistantLifecycle.counts.memories`).
    pub fn bot_private_total(&self) -> i64 {
        self.bot_documents + self.bot_memories + self.bot_notes
    }
}

/// Validate an attachment ID before interpolating it into a boundary regex.
pub fn valid_attachment_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Extract the bound target identifier from a `memory:<target>` session tag.
/// Returns `None` for non-memory sessions or malformed/empty `memory:` tags.
pub fn memory_session_target(session: &str) -> Option<&str> {
    let target = session.strip_prefix("memory:")?;
    if target.is_empty() || target.len() > 100 || target.chars().any(char::is_whitespace) {
        return None;
    }
    Some(target)
}

enum TargetBinding<'a> {
    Any,
    Exact(&'a str),
    Invalid,
}

fn target_binding(session: &str) -> TargetBinding<'_> {
    if !session.starts_with("memory:") {
        TargetBinding::Any
    } else if let Some(target) = memory_session_target(session) {
        TargetBinding::Exact(target)
    } else {
        TargetBinding::Invalid
    }
}

fn attachment_pattern(id: &str) -> (String, String) {
    (
        format!("/api/attachments/{id}"),
        format!("/api/attachments/{id}([^A-Za-z0-9_-]|$)"),
    )
}

fn memory_ref_evidence(refs: &Value) -> Vec<String> {
    refs.as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["id"].as_str().map(str::to_owned))
        .collect()
}

impl<M: Send> PgTx<M> {
    async fn hard_forgotten_message(&mut self, record: &Record) -> Result<bool> {
        let Some(message_id) = record.message.as_deref() else {
            return Ok(false);
        };
        Ok(val!(
            self,
            "SELECT EXISTS(
                SELECT FROM app.message m
                JOIN app.memory_forgotten_tasks f ON f.wid=m.wid AND f.task_id=m.task_id
                WHERE m.wid=app.current_wid() AND m.id=$1 AND NOT f.ordinary_deletion
            )",
            message_id
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn matching_memory_documents(
        &mut self,
        record: &Record,
        exact_target: Option<&str>,
        public: bool,
        workspace_only: bool,
        target_bot: Option<&str>,
        exclude_bot: Option<&str>,
    ) -> Result<Vec<(String, String, Option<String>)>> {
        let (needle, regex) = attachment_pattern(&record.file.id);
        if !val!(
            self,
            "SELECT EXISTS(SELECT 1 FROM app.memory_documents d
             JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
             WHERE d.wid=app.current_wid() AND d.workspace_id='personal'
               AND d.owner_user_id=$1 AND d.status='active'
               AND strpos(c.content, $2) > 0 AND c.content ~ $3
               AND ($4::text IS NULL OR d.id = $4))",
            OWNER,
            &needle,
            &regex,
            exact_target
        ) {
            return Ok(vec![]);
        }
        let has_books: bool = val!(self, "SELECT to_regclass('app.kb_books') IS NOT NULL");
        let book_clause = if has_books {
            "(d.book_id IS NULL OR EXISTS(
                SELECT FROM app.kb_books k
                WHERE k.wid=d.wid AND k.id=d.book_id
                  AND k.owner_user_id=$1 AND k.workspace_id='personal' AND k.status='active'
                  AND k.scope=d.scope AND k.bot_id IS NOT DISTINCT FROM d.bot_id
                  AND k.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind IN ('kbBooks','matchedKbBooks'))
                  AND (NOT $6::boolean OR k.scope='workspace')
            ))"
        } else {
            "d.book_id IS NULL"
        };
        let sql = format!(
            "SELECT d.id, d.scope, d.bot_id
            FROM app.memory_documents d
            JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
            WHERE {DOCUMENT_VISIBLE}
              AND strpos(c.content, $3) > 0
              AND c.content ~ $4
              AND ($5::text IS NULL OR d.id = $5)
              AND {book_clause}
              AND (NOT $6::boolean OR (
                d.scope='workspace'
                AND d.id NOT LIKE 'nexagent-%'
                AND coalesce(d.source_json::jsonb->>'origin','')<>'nexagent-decisions'
                AND coalesce(d.source_json::jsonb->>'generatedBy','')<>'nexagent-decisions'
              ))
              AND (
                (d.scope='bot'
                  AND d.bot_id=$7
                  AND ($8::text IS NULL OR d.bot_id=$8)
                  AND ($9::text IS NULL OR d.bot_id<>$9)
                  AND EXISTS(
                    SELECT FROM app.bots b
                    WHERE b.wid=d.wid AND b.id=d.bot_id AND b.owner_user_id=$1 AND b.status<>'deleted'
                      AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=b.id)
                  ))
                OR (d.scope='workspace'
                  AND (
                    ($5::text IS NOT NULL AND d.id=$5)
                    OR (d.source_json::jsonb->>'callId' IS NULL
                        AND (coalesce(d.source_json::jsonb->>'actor','owner')<>'agent' OR d.bot_id=$7))
                    OR EXISTS(
                      SELECT FROM app.tool_calls tc
                      WHERE tc.wid=d.wid AND tc.id=d.source_json::jsonb->>'callId' AND tc.bot_id=$7
                    )
                  ))
              )
            ORDER BY d.id COLLATE \"C\""
        );
        sqlx::query_as(&sql)
            .bind(OWNER)
            .bind(public)
            .bind(&needle)
            .bind(&regex)
            .bind(exact_target)
            .bind(workspace_only)
            .bind(&record.file.bot_id)
            .bind(target_bot)
            .bind(exclude_bot)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }

    #[allow(clippy::too_many_arguments)]
    async fn matching_workspace_notes(
        &mut self,
        record: &Record,
        exact_target: Option<&str>,
        public: bool,
        workspace_only: bool,
        normal_only: bool,
        allow_project: bool,
        target_bot: Option<&str>,
        exclude_bot: Option<&str>,
    ) -> Result<Vec<(String, String, Option<String>)>> {
        let (needle, regex) = attachment_pattern(&record.file.id);
        if !val!(
            self,
            "SELECT EXISTS(SELECT 1 FROM app.workspace_memories n
             WHERE n.wid=app.current_wid() AND n.workspace_id='personal'
               AND n.owner_user_id=$1 AND n.status='active'
               AND n.source_ref NOT LIKE 'forgotten:%'
               AND strpos(n.content, $2) > 0 AND n.content ~ $3
               AND ($4::text IS NULL OR n.id = $4))",
            OWNER,
            &needle,
            &regex,
            exact_target
        ) {
            return Ok(vec![]);
        }
        let sql = format!(
            "SELECT n.id, n.scope, n.bot_id
            FROM app.workspace_memories n
            WHERE n.wid=app.current_wid()
              AND n.workspace_id='personal'
              AND n.owner_user_id=$1
              AND n.status='active'
              AND n.source_ref NOT LIKE 'forgotten:%'
              AND n.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='workspaceMemories')
              AND strpos(n.content, $3) > 0
              AND n.content ~ $4
              AND ($5::text IS NULL OR n.id = $5)
              AND (NOT $10::boolean OR n.sensitivity='normal')
              AND (NOT $6::boolean OR n.scope IN ('workspace','project'))
              AND ($11::boolean OR n.scope<>'project')
              AND (n.source_ref NOT LIKE 'doc:%' OR EXISTS(
                SELECT FROM app.memory_documents d
                WHERE (n.source_ref='doc:'||d.id OR starts_with(n.source_ref,'doc:'||d.id||':'))
                  AND {DOCUMENT_VISIBLE}
                  AND (NOT $6::boolean OR (
                    d.scope='workspace'
                    AND d.id NOT LIKE 'nexagent-%'
                    AND coalesce(d.source_json::jsonb->>'origin','')<>'nexagent-decisions'
                    AND coalesce(d.source_json::jsonb->>'generatedBy','')<>'nexagent-decisions'
                  ))
              ))
              AND (
                (n.scope='bot'
                  AND n.bot_id=$7
                  AND ($8::text IS NULL OR n.bot_id=$8)
                  AND ($9::text IS NULL OR n.bot_id<>$9)
                  AND EXISTS(
                    SELECT FROM app.bots b
                    WHERE b.wid=n.wid AND b.id=n.bot_id AND b.owner_user_id=$1 AND b.status<>'deleted'
                      AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=b.id)
                  ))
                OR (n.scope IN ('workspace','project')
                  AND (
                    ($5::text IS NOT NULL AND n.id=$5)
                    OR (
                      (n.bot_id IS NULL OR n.bot_id=$7 OR n.source_kind IN ('owner','user','ui','import','cli'))
                      AND NOT EXISTS(
                        SELECT FROM app.workspace_memory_versions v
                        WHERE v.wid=n.wid AND v.memory_id=n.id AND v.version=n.version
                          AND v.actor LIKE 'bot:%' AND v.actor<>'bot:'||$7
                      )
                    )
                  ))
              )
            ORDER BY n.id COLLATE \"C\""
        );
        sqlx::query_as(&sql)
            .bind(OWNER)
            .bind(public)
            .bind(&needle)
            .bind(&regex)
            .bind(exact_target)
            .bind(workspace_only)
            .bind(&record.file.bot_id)
            .bind(target_bot)
            .bind(exclude_bot)
            .bind(normal_only)
            .bind(allow_project)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }

    async fn matching_bot_automatic_memories(
        &mut self,
        record: &Record,
        exact_target: Option<&str>,
        target_bot: &str,
        public: bool,
    ) -> Result<Vec<(String, Value)>> {
        let (needle, regex) = attachment_pattern(&record.file.id);
        if !val!(
            self,
            "SELECT EXISTS(SELECT 1 FROM app.assistant_memories m
             WHERE m.wid=app.current_wid() AND m.status='active'
               AND m.kind IN ('topic','fact','experience')
               AND strpos(m.content, $1) > 0 AND m.content ~ $2
               AND ($3::text IS NULL OR m.id = $3))",
            &needle,
            &regex,
            exact_target
        ) {
            return Ok(vec![]);
        }
        let seed = "SELECT m.wid, m.id FROM app.assistant_memories m
            WHERE m.wid=app.current_wid()
              AND m.status='active'
              AND m.kind IN ('topic','fact','experience')
              AND strpos(m.content, $4) > 0
              AND m.content ~ $5
              AND ($6::text IS NULL OR m.id = $6)
              AND (
                m.bot_id = $7
                OR ($6::text IS NOT NULL AND m.id = $6)
                OR EXISTS(
                  SELECT FROM jsonb_array_elements(m.refs_json::jsonb) r
                  LEFT JOIN app.message msg ON msg.wid=m.wid AND msg.id=r->>'id' AND msg.bot_id=$7
                  LEFT JOIN app.conversation_episodes ep ON ep.wid=m.wid
                    AND starts_with(r->>'id','episode:') AND ep.id=substr(r->>'id',9) AND ep.bot_id=$7
                  WHERE msg.id IS NOT NULL OR ep.id IS NOT NULL
                )
              )";
        let live = read::authorized(seed, read::Access::Bot, "true");
        let sql = format!(
            "SELECT allowed.id, coalesce(allowed.extra->'refs', '[]'::jsonb)
            FROM ({live}) allowed
            ORDER BY allowed.id COLLATE \"C\""
        );
        sqlx::query_as(&sql)
            .bind(OWNER)
            .bind(public)
            .bind(target_bot)
            .bind(&needle)
            .bind(&regex)
            .bind(exact_target)
            .bind(&record.file.bot_id)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }

    async fn matching_owner_automatic_memories(
        &mut self,
        record: &Record,
        exact_target: Option<&str>,
        exclude_bot: Option<&str>,
    ) -> Result<Vec<(String, String, String)>> {
        let (needle, regex) = attachment_pattern(&record.file.id);
        if !val!(
            self,
            "SELECT EXISTS(SELECT 1 FROM app.assistant_memories m
             WHERE m.wid=app.current_wid() AND m.status='active'
               AND m.kind IN ('topic','fact','experience')
               AND strpos(m.content, $1) > 0 AND m.content ~ $2
               AND ($3::text IS NULL OR m.id = $3))",
            &needle,
            &regex,
            exact_target
        ) {
            return Ok(vec![]);
        }
        let sources = read::SOURCES.replace(
            "b.status<>'deleted'",
            "b.status<>'deleted' AND ($7::text IS NULL OR b.id<>$7)",
        );
        let sql = format!(
            "WITH {sources},
            matched AS MATERIALIZED (
              SELECT m.wid, m.id
              FROM app.assistant_memories m
              JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id
              LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
              WHERE m.wid=app.current_wid()
                AND m.status='active'
                AND b.owner_user_id=$1
                AND (
                  (b.status<>'deleted' AND ($7::text IS NULL OR b.id<>$7))
                  OR t.owner='user'
                )
                AND m.kind IN ('topic','fact','experience')
                AND t.role IS DISTINCT FROM 'container'
                AND strpos(m.content, $3) > 0
                AND m.content ~ $4
                AND ($5::text IS NULL OR m.id = $5)
                AND (
                  m.bot_id = $6
                  OR ($5::text IS NOT NULL AND m.id = $5)
                  OR EXISTS(
                    SELECT FROM jsonb_array_elements(m.refs_json::jsonb) r
                    LEFT JOIN app.message msg ON msg.wid=m.wid AND msg.id=r->>'id' AND msg.bot_id=$6
                    LEFT JOIN app.conversation_episodes ep ON ep.wid=m.wid
                      AND starts_with(r->>'id','episode:') AND ep.id=substr(r->>'id',9) AND ep.bot_id=$6
                    WHERE msg.id IS NOT NULL OR ep.id IS NOT NULL
                  )
                )
            ),
            needed AS MATERIALIZED (
              SELECT wid, id FROM matched
              UNION
              SELECT e.wid, e.memory_id AS id
              FROM matched m
              JOIN app.assistant_topic_evidence e ON e.wid=m.wid AND e.topic_id=m.id
            ),
            candidates AS MATERIALIZED (
              SELECT m.wid, m.id, m.bot_id, m.kind, m.content, m.refs_json, t.owner AS topic_owner
              FROM needed n
              JOIN app.assistant_memories m ON m.wid=n.wid AND m.id=n.id
              JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id
              LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
              WHERE m.wid=app.current_wid()
                AND m.status='active'
                AND b.owner_user_id=$1
                AND (
                  (b.status<>'deleted' AND ($7::text IS NULL OR b.id<>$7))
                  OR t.owner='user'
                )
                AND m.kind IN ('topic','fact','experience')
                AND t.role IS DISTINCT FROM 'container'
                AND NOT EXISTS(
                  SELECT FROM hidden h
                  WHERE (h.kind='memories' AND h.ids ? m.id) OR (h.kind='bots' AND h.ids ? m.bot_id)
                )
                AND jsonb_array_length(m.refs_json::jsonb)>0
            ),
            source_ids AS MATERIALIZED (
              SELECT DISTINCT ref->>'id' AS id
              FROM candidates m CROSS JOIN LATERAL jsonb_array_elements(m.refs_json::jsonb) ref
            ),
            source_hashes AS MATERIALIZED (
              SELECT
                (SELECT jsonb_object_agg(s.id,jsonb_build_array(s.bot_id,encode(sha256(convert_to(s.content,'UTF8')),'hex')))
                 FROM originals s WHERE s.id=ANY(ARRAY(SELECT id FROM source_ids))) AS msgs,
                (SELECT jsonb_object_agg('episode:'||e.id,jsonb_build_array(e.bot_id,encode(sha256(convert_to(e.body,'UTF8')),'hex')))
                 FROM episodes e WHERE e.id=ANY(ARRAY(SELECT substr(id,9) FROM source_ids WHERE starts_with(id,'episode:')))) AS briefs
            ),
            valid AS MATERIALIZED (
              SELECT m.* FROM candidates m
              WHERE NOT EXISTS(
                SELECT FROM jsonb_array_elements(m.refs_json::jsonb) ref
                WHERE (
                  ((SELECT msgs FROM source_hashes)->(ref->>'id')->>1=ref->>'hash'
                   AND ((SELECT msgs FROM source_hashes)->(ref->>'id')->>0=m.bot_id OR m.topic_owner='user'))
                  OR
                  ((SELECT briefs FROM source_hashes)->(ref->>'id')->>1=ref->>'hash'
                   AND ((SELECT briefs FROM source_hashes)->(ref->>'id')->>0=m.bot_id OR m.topic_owner='user'))
                ) IS NOT TRUE
              )
            ),
            complete AS (
              SELECT v.* FROM valid v
              JOIN matched mt ON mt.wid=v.wid AND mt.id=v.id
              WHERE NOT EXISTS(
                SELECT FROM app.assistant_topic_evidence e
                LEFT JOIN valid f ON f.wid=e.wid AND e.memory_id=f.id
                WHERE e.wid=v.wid AND e.topic_id=v.id
                  AND (f.id IS NULL OR f.kind='topic'
                    OR (v.topic_owner='bot' AND v.bot_id<>f.bot_id)
                    OR (f.kind='experience' AND (v.bot_id<>f.bot_id OR v.topic_owner='user')))
              )
            )
            SELECT c.id, c.bot_id, coalesce(c.topic_owner, 'bot')
            FROM complete c
            ORDER BY c.id COLLATE \"C\""
        );
        sqlx::query_as(&sql)
            .bind(OWNER)
            .bind(false)
            .bind(&needle)
            .bind(&regex)
            .bind(exact_target)
            .bind(&record.file.bot_id)
            .bind(exclude_bot)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }

    async fn matching_episodes(
        &mut self,
        record: &Record,
        exact_target: Option<&str>,
        public: bool,
        target_bot: Option<&str>,
        exclude_bot: Option<&str>,
    ) -> Result<Vec<(String, String)>> {
        let (needle, regex) = attachment_pattern(&record.file.id);
        if !val!(
            self,
            "SELECT EXISTS(SELECT 1 FROM app.conversation_episodes e
             WHERE e.wid=app.current_wid()
               AND e.bot_id=$1
               AND ($2::text IS NULL OR e.id=$2 OR 'episode:'||e.id=$2)
               AND ($3::text IS NULL OR e.bot_id=$3)
               AND ($4::text IS NULL OR e.bot_id<>$4)
               AND strpos(concat_ws(E'\n',e.title,e.summary,e.open_items,e.refs_json,e.detail_json), $5) > 0
               AND concat_ws(E'\n',e.title,e.summary,e.open_items,e.refs_json,e.detail_json) ~ $6)",
            &record.file.bot_id,
            exact_target,
            target_bot,
            exclude_bot,
            &needle,
            &regex
        ) {
            return Ok(vec![]);
        }
        let sql = format!(
            "WITH {}
            SELECT e.id, e.bot_id
            FROM episodes e
            WHERE strpos(e.body, $3) > 0
              AND e.body ~ $4
              AND ($5::text IS NULL OR e.id = $5 OR 'episode:' || e.id = $5)
              AND e.bot_id = $6
              AND ($7::text IS NULL OR e.bot_id = $7)
              AND ($8::text IS NULL OR e.bot_id <> $8)
            ORDER BY e.id COLLATE \"C\"",
            read::SOURCES
        );
        sqlx::query_as(&sql)
            .bind(OWNER)
            .bind(public)
            .bind(&needle)
            .bind(&regex)
            .bind(exact_target)
            .bind(&record.file.bot_id)
            .bind(target_bot)
            .bind(exclude_bot)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }

    async fn external_memory_attachment_visible(
        &mut self,
        record: &Record,
        exact_target: Option<&str>,
        bot: &str,
    ) -> Result<bool> {
        if !self.attachment_bot(bot, false).await? {
            return Ok(false);
        }
        // External bots never see L3 private docs, bot-scoped docs/notes,
        // restricted notes, decision docs, automatic memories, or episodes.
        let docs = self
            .matching_memory_documents(record, exact_target, true, true, Some(bot), None)
            .await?;
        if !docs.is_empty() {
            return Ok(true);
        }
        let notes = self
            .matching_workspace_notes(
                record,
                exact_target,
                true,
                true,
                true,
                true,
                Some(bot),
                None,
            )
            .await?;
        Ok(!notes.is_empty())
    }

    /// Check whether a live, non-revoked D27 memory record authorizes `scope`
    /// to read `record`. Fails closed on malformed IDs, finance sessions,
    /// missing references, revoked/forgotten records, and unauthorized scopes.
    pub async fn memory_attachment_visible(
        &mut self,
        record: &Record,
        scope: MemoryAttachmentScope<'_>,
    ) -> Result<bool> {
        if !valid_attachment_id(&record.file.id) {
            return Ok(false);
        }
        let exact_target = match target_binding(&record.session) {
            TargetBinding::Any => None,
            TargetBinding::Exact(t) => Some(t),
            TargetBinding::Invalid => return Ok(false),
        };
        if self.hard_forgotten_message(record).await? {
            return Ok(false);
        }
        match scope {
            MemoryAttachmentScope::Owner { bot, external_bot } => {
                if !matches!(self.context().principal(), Principal::User(u) if u == OWNER) {
                    return Err(CoreError::Forbidden);
                }
                let sid = self
                    .context()
                    .session()
                    .ok_or(CoreError::Forbidden)?
                    .id
                    .clone();
                if finance_capability_scope(self.context()).is_some()
                    || self.is_finance_session(&sid).await?
                {
                    return Ok(false);
                }
                if let Some(target) = bot {
                    if !self.attachment_bot(target, false).await? {
                        return Ok(false);
                    }
                    if external_bot {
                        return self
                            .external_memory_attachment_visible(record, exact_target, target)
                            .await;
                    }
                    if !self
                        .matching_memory_documents(
                            record,
                            exact_target,
                            false,
                            false,
                            Some(target),
                            None,
                        )
                        .await?
                        .is_empty()
                    {
                        return Ok(true);
                    }
                    if !self
                        .matching_workspace_notes(
                            record,
                            exact_target,
                            false,
                            false,
                            false,
                            true,
                            Some(target),
                            None,
                        )
                        .await?
                        .is_empty()
                    {
                        return Ok(true);
                    }
                    if !self
                        .matching_bot_automatic_memories(record, exact_target, target, false)
                        .await?
                        .is_empty()
                    {
                        return Ok(true);
                    }
                    return Ok(!self
                        .matching_episodes(record, exact_target, false, Some(target), None)
                        .await?
                        .is_empty());
                }
                if !self
                    .matching_memory_documents(record, exact_target, false, false, None, None)
                    .await?
                    .is_empty()
                {
                    return Ok(true);
                }
                if !self
                    .matching_workspace_notes(
                        record,
                        exact_target,
                        false,
                        false,
                        false,
                        true,
                        None,
                        None,
                    )
                    .await?
                    .is_empty()
                {
                    return Ok(true);
                }
                if !self
                    .matching_owner_automatic_memories(record, exact_target, None)
                    .await?
                    .is_empty()
                {
                    return Ok(true);
                }
                Ok(!self
                    .matching_episodes(record, exact_target, false, None, None)
                    .await?
                    .is_empty())
            }
            MemoryAttachmentScope::Task {
                bot,
                public,
                search_allowed,
                local_notes,
            } => Ok(self
                .memory_attachment_task_evidence(record, bot, public, search_allowed, local_notes)
                .await?
                .is_some()),
            MemoryAttachmentScope::ExternalBot { bot } => {
                if !matches!(self.context().principal(), Principal::ExternalBot(id) if id == bot) {
                    return Err(CoreError::Forbidden);
                }
                self.external_memory_attachment_visible(record, exact_target, bot)
                    .await
            }
        }
    }

    /// Evaluate task-scoped D27 visibility and return the authorizing evidence
    /// identifiers (for `memory_tool_evidence` recording) when permitted.
    pub async fn memory_attachment_task_evidence(
        &mut self,
        record: &Record,
        bot: &str,
        public: bool,
        search_allowed: bool,
        local_notes: bool,
    ) -> Result<Option<Vec<String>>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        if !valid_attachment_id(&record.file.id) {
            return Ok(None);
        }
        let exact_target = match target_binding(&record.session) {
            TargetBinding::Any => None,
            TargetBinding::Exact(t) => Some(t),
            TargetBinding::Invalid => return Ok(None),
        };
        if self.hard_forgotten_message(record).await? {
            return Ok(None);
        }
        if !self.attachment_bot(bot, true).await? || self.attachment_bot_is_external(bot).await? {
            return Ok(None);
        }
        let docs = self
            .matching_memory_documents(record, exact_target, public, false, Some(bot), None)
            .await?;
        if !docs.is_empty() {
            return Ok(Some(
                docs.into_iter()
                    .map(|(id, _, _)| format!("document:{id}"))
                    .collect(),
            ));
        }
        if !search_allowed {
            return Ok(None);
        }
        if !public {
            let notes = self
                .matching_workspace_notes(
                    record,
                    exact_target,
                    false,
                    false,
                    !local_notes,
                    local_notes,
                    Some(bot),
                    None,
                )
                .await?;
            if !notes.is_empty() {
                return Ok(Some(Vec::new()));
            }
        }
        let memories = self
            .matching_bot_automatic_memories(record, exact_target, bot, public)
            .await?;
        if !memories.is_empty() {
            let mut refs = Vec::new();
            for (_, raw_refs) in memories {
                refs.extend(memory_ref_evidence(&raw_refs));
            }
            return Ok(Some(refs));
        }
        let episodes = self
            .matching_episodes(record, exact_target, public, Some(bot), None)
            .await?;
        if !episodes.is_empty() {
            return Ok(Some(
                episodes
                    .into_iter()
                    .map(|(id, _)| format!("episode:{id}"))
                    .collect(),
            ));
        }
        Ok(None)
    }

    /// Reusable query returning every live, non-revoked D27 memory owner
    /// referencing `record`. Pass `exclude_bot = Some(bot)` when evaluating
    /// what survives deleting/resetting `bot`.
    pub async fn memory_attachment_ownership(
        &mut self,
        record: &Record,
        exclude_bot: Option<&str>,
    ) -> Result<MemoryAttachmentOwnership> {
        self.check_manager(OWNER)?;
        if !valid_attachment_id(&record.file.id) {
            return Ok(MemoryAttachmentOwnership::default());
        }
        let exact_target = match target_binding(&record.session) {
            TargetBinding::Any => None,
            TargetBinding::Exact(t) => Some(t),
            TargetBinding::Invalid => return Ok(MemoryAttachmentOwnership::default()),
        };
        if self.hard_forgotten_message(record).await? {
            return Ok(MemoryAttachmentOwnership::default());
        }
        let mut ownership = MemoryAttachmentOwnership::default();
        for (id, scope, bot_id) in self
            .matching_memory_documents(record, exact_target, false, false, None, exclude_bot)
            .await?
        {
            if scope == "workspace" {
                ownership.workspace_documents.push(id);
            } else if let Some(bot) = bot_id {
                ownership.bot_documents.push((id, bot));
            }
        }
        for (id, scope, bot_id) in self
            .matching_workspace_notes(
                record,
                exact_target,
                false,
                false,
                false,
                true,
                None,
                exclude_bot,
            )
            .await?
        {
            if scope == "bot" {
                if let Some(bot) = bot_id {
                    ownership.bot_notes.push((id, bot));
                }
            } else {
                ownership.shared_notes.push(id);
            }
        }
        for (id, bot_id, topic_owner) in self
            .matching_owner_automatic_memories(record, exact_target, exclude_bot)
            .await?
        {
            if topic_owner == "user" {
                ownership.user_topics.push(id);
            } else {
                ownership.bot_memories.push((id, bot_id));
            }
        }
        ownership.bot_episodes = self
            .matching_episodes(record, exact_target, false, None, exclude_bot)
            .await?;
        Ok(ownership)
    }

    /// Whether a live D27 memory reference retains `record` during D14 sweep or
    /// D06 bot cleanup. For a deleted bot, only references surviving without
    /// that bot retain the attachment.
    pub async fn memory_attachment_retained(&mut self, record: &Record) -> Result<bool> {
        let live_bot = self.attachment_bot(&record.file.bot_id, false).await?;
        let exclude_bot = (!live_bot).then_some(record.file.bot_id.as_str());
        let ownership = self
            .memory_attachment_ownership(record, exclude_bot)
            .await?;
        Ok(if let Some(dead) = exclude_bot {
            ownership.has_surviving_reference_without_bot(dead)
        } else {
            ownership.has_any_live_reference()
        })
    }

    /// Reusable read-only per-bot D27 ownership summary for future D06/D27
    /// lifecycle preview, cleanup planning, and verification.
    pub async fn bot_memory_ownership(&mut self, bot: &str) -> Result<BotMemoryOwnership> {
        self.check_manager(OWNER)?;
        let (
            bot_documents,
            bot_memories,
            bot_notes,
            episodes,
            shared_user_topics,
            workspace_documents,
        ): (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT
                (SELECT count(*) FROM app.memory_documents d
                  WHERE d.wid=app.current_wid() AND d.workspace_id='personal'
                    AND d.owner_user_id=$1 AND d.scope='bot' AND d.bot_id=$2
                    AND d.status<>'deleted'),
                (SELECT count(*) FROM app.assistant_memories m
                  WHERE m.wid=app.current_wid() AND m.bot_id=$2 AND m.status='active'
                    AND NOT EXISTS(
                      SELECT FROM app.assistant_topics t
                      WHERE t.wid=m.wid AND t.topic_id=m.id AND t.owner='user'
                    )),
                (SELECT count(*) FROM app.workspace_memories n
                  WHERE n.wid=app.current_wid() AND n.workspace_id='personal'
                    AND n.owner_user_id=$1 AND n.scope='bot' AND n.bot_id=$2
                    AND n.status<>'deleted'),
                (SELECT count(*) FROM app.conversation_episodes e
                  WHERE e.wid=app.current_wid() AND e.bot_id=$2),
                (SELECT count(*) FROM app.assistant_topics t
                  JOIN app.assistant_memories m ON m.wid=t.wid AND m.id=t.topic_id
                  WHERE t.wid=app.current_wid() AND t.owner='user' AND m.status='active'
                    AND (t.bot_id=$2 OR t.maintainer=$2)),
                (SELECT count(*) FROM app.memory_documents d
                  WHERE d.wid=app.current_wid() AND d.workspace_id='personal'
                    AND d.owner_user_id=$1 AND d.scope='workspace' AND d.status='active'
                    AND (d.bot_id=$2 OR EXISTS(
                      SELECT FROM app.tool_calls tc
                      WHERE tc.wid=d.wid AND tc.id=d.source_json::jsonb->>'callId' AND tc.bot_id=$2
                    )))",
        )
        .bind(OWNER)
        .bind(bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        Ok(BotMemoryOwnership {
            bot_documents,
            bot_memories,
            bot_notes,
            episodes,
            shared_user_topics,
            workspace_documents,
        })
    }

    /// Reusable paginated query returning attachment IDs currently owned by
    /// `bot` that have surviving D27 memory references without `bot`.
    pub async fn bot_memory_retained_attachment_ids(
        &mut self,
        bot: &str,
        after: &str,
        limit: i64,
    ) -> Result<Vec<String>> {
        self.check_manager(OWNER)?;
        let limit = limit.clamp(1, 64);
        let rows: Vec<(String, String, String, i64, String, Option<String>)> = sqlx::query_as(
            "SELECT id, name, mime, size, coalesce(session_id, ''), message_id
            FROM app.chat_attachments
            WHERE wid=app.current_wid() AND bot_id=$1 AND id COLLATE \"C\">$2
            ORDER BY id COLLATE \"C\" LIMIT $3",
        )
        .bind(bot)
        .bind(after)
        .bind(limit)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut retained = Vec::new();
        for (id, name, mime, size, session, message) in rows {
            let record = Record {
                file: core_wire::domains::attachments::File {
                    id: id.clone(),
                    bot_id: bot.to_owned(),
                    name,
                    mime,
                    size,
                },
                session,
                message,
            };
            if self
                .memory_attachment_ownership(&record, Some(bot))
                .await?
                .has_surviving_reference_without_bot(bot)
            {
                retained.push(id);
            }
        }
        Ok(retained)
    }
}
