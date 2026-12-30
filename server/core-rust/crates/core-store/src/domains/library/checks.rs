//! Dependency checks for read plans. Concurrent CLI output is unrelated to
//! a plan unless it changes one of its sources, permissions or privacy epoch.
use super::*;
use core_domain::legacy_digest::hash;
use std::collections::{BTreeMap, HashSet};

impl<M: Send> PgTx<M> {
    /// Recheck the selected rows, including deletions and changes in topic
    /// membership. xmin is used only as an equality token, never for ordering.
    /// No source text crosses this boundary. D27 can be installed after D26.
    pub async fn library_dependency_versions(
        &mut self,
        keys: &[String],
    ) -> Result<BTreeMap<String, String>> {
        let mut groups: HashMap<&str, Vec<&str>> = HashMap::new();
        for k in keys {
            if let Some((kind, id)) = k.split_once(':') {
                groups.entry(kind).or_default().push(id);
            }
        }
        let tables = [
            ("memory", "assistant_memories", "id"),
            ("memory", "assistant_topics", "topic_id"),
            ("memory", "assistant_topic_evidence", "topic_id"),
            ("memory", "user_topic_access", "topic_id"),
            ("document", "memory_documents", "id"),
            ("document", "memory_content", "document_id"),
            ("document", "matter_pages", "document_id"),
            ("book", "kb_books", "id"),
            ("bot", "bots", "id"),
            ("bot", "assistant_memory_settings", "bot_id"),
            ("message", "message", "id"),
            ("conversation", "conversations", "id"),
            ("episode", "conversation_episodes", "id"),
            ("turn", "cli_agent_turns", "turn_id"),
            ("cli_session", "cli_agent_sessions", "key"),
            ("cli_session", "group_cli_sessions", "session_key"),
            ("cli_session", "cli_team_workers", "session_key"),
            // A successful start can identify a group worker before the
            // worker row or the group session label has been updated.
            ("cli_session", "cli_agent_ops", "session_key"),
        ];
        let available:HashSet<String>=sqlx::query_scalar::<_,String>(
            "SELECT relname::text FROM pg_class WHERE relnamespace='app'::regnamespace AND relname::text=ANY($1)")
            .bind(tables.iter().map(|t|t.1).chain(["cli_current_conversation"]).collect::<Vec<_>>()).fetch_all(self.connection()).await.map_err(db_error)?.into_iter().collect();
        let mut changes = BTreeMap::<String, String>::new();
        // A turn can have the same ID in two different sessions. Resolve
        // qualified inputs through the D25 primary key. Keep the old "turn"
        // lookup below for flights issued before session IDs were available.
        if let Some(refs) = groups.get("cli_turn")
            && available.contains("cli_agent_turns")
            && available.contains("cli_current_conversation")
        {
            let mut sessions = Vec::with_capacity(refs.len());
            let mut turns = Vec::with_capacity(refs.len());
            for key in refs {
                let (session, turn): (String, String) =
                    serde_json::from_str(key).map_err(|_| CoreError::Invalid)?;
                sessions.push(session);
                turns.push(turn);
            }
            let versions: Vec<(String, String)> = sqlx::query_as(
                "SELECT k.ref,t.xmin::text || '/' || coalesce((
                      SELECT string_agg(encode(sha256(convert_to(to_jsonb(c)::text,'UTF8')),'hex'),
                                        ',' ORDER BY c.turn_id,c.item_id)
                        FROM app.cli_current_conversation c WHERE c.wid=t.wid
                         AND c.session_key=t.session_key AND c.turn_id IN (t.turn_id,t.turn_id||':started')),'')
                   FROM unnest($2::text[],$3::text[],$4::text[]) k(session_key,turn_id,ref)
                   JOIN app.cli_agent_turns t ON t.wid=$1 AND t.session_key=k.session_key
                     AND t.turn_id=k.turn_id",
            )
            .bind(self.context().wid())
            .bind(sessions)
            .bind(turns)
            .bind(refs)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for (key, version) in versions {
                changes.insert(format!("cli_turn:{key}"), version);
            }
        }
        for (kind, table, field) in tables {
            let Some(ids) = groups.get(kind) else {
                continue;
            };
            if !available.contains(table) {
                continue;
            }
            // Identifiers come only from the fixed table above.
            let version = match table {
                "conversations" => "status",
                // Unrelated output changes last_activity_at and state. Only
                // identity, visibility and folder ownership affect this turn.
                "cli_agent_sessions" => {
                    "jsonb_build_array(device_id,engine,native_id,cwd,repo_root,conversation_generation,hidden,account_id)::text"
                }
                _ => "xmin::text",
            };
            let filter = if table == "cli_agent_ops" {
                " AND op='start' AND status='succeeded'"
            } else {
                ""
            };
            let query = format!(
                "SELECT {field},string_agg({version},',' ORDER BY {version}) FROM app.{table} WHERE wid=$1 AND {field}=ANY($2){filter} GROUP BY {field}"
            );
            let rows: Vec<(String, String)> = sqlx::query_as(&query)
                .bind(self.context().wid())
                .bind(ids)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
            for (id, version) in rows {
                let entry = changes.entry(format!("{kind}:{id}")).or_default();
                entry.push_str(&format!("{table}={version};"));
            }
        }
        Ok(changes)
    }
    /// Verify that none of the source keys referenced by a composed draft have
    /// been deleted, emptied, retired, or staged for forgetting.
    pub async fn library_sources_not_forgotten(&mut self, keys: &[String]) -> Result<bool> {
        if keys.is_empty() {
            return Ok(true);
        }
        let mut groups: HashMap<&str, Vec<&str>> = HashMap::new();
        for k in keys {
            if let Some((kind, id)) = k.split_once(':') {
                let ids = groups.entry(kind).or_default();
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        if groups.is_empty() {
            return Ok(true);
        }
        let tables = vec![
            "memory_documents",
            "memory_content",
            "assistant_memories",
            "workspace_memories",
            "bots",
            "message",
            "conversations",
            "memory_pending_targets",
        ];
        let available: HashSet<String> = sqlx::query_scalar::<_, String>(
            "SELECT relname::text FROM pg_class
             WHERE relnamespace='app'::regnamespace AND relname::text=ANY($1)",
        )
        .bind(tables)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?
        .into_iter()
        .collect();
        let wid = self.context().wid();
        if let Some(ids) = groups.get("document")
            && available.contains("memory_documents")
            && available.contains("memory_content")
        {
            let invalid: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT FROM app.memory_documents d
                    LEFT JOIN app.memory_content c ON (c.wid, c.document_id) = (d.wid, d.id)
                    WHERE d.wid=$1 AND d.id=ANY($2)
                      AND (d.status<>'active' OR c.document_id IS NULL OR octet_length(c.content)=0)
                 )",
            )
            .bind(wid)
            .bind(ids)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if invalid {
                return Ok(false);
            }
        }
        if let Some(ids) = groups.get("memory")
            && available.contains("assistant_memories")
        {
            let invalid: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT FROM app.assistant_memories
                    WHERE wid=$1 AND id=ANY($2)
                      AND (status<>'active' OR octet_length(content)=0)
                 )",
            )
            .bind(wid)
            .bind(ids)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if invalid {
                return Ok(false);
            }
        }
        if let Some(ids) = groups.get("note")
            && available.contains("workspace_memories")
        {
            let invalid: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT FROM app.workspace_memories
                    WHERE wid=$1 AND id=ANY($2) AND status<>'active'
                 )",
            )
            .bind(wid)
            .bind(ids)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if invalid {
                return Ok(false);
            }
        }
        if let Some(ids) = groups.get("bot")
            && available.contains("bots")
        {
            let retired: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=ANY($2) AND status<>'active')",
            )
            .bind(wid)
            .bind(ids)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if retired {
                return Ok(false);
            }
        }
        if let Some(ids) = groups.get("message")
            && available.contains("message")
        {
            let deleted: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.message WHERE wid=$1 AND id=ANY($2) AND deleted_ms IS NOT NULL)",
            )
            .bind(wid)
            .bind(ids)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if deleted {
                return Ok(false);
            }
        }
        if let Some(ids) = groups.get("conversation")
            && available.contains("conversations")
        {
            let deleted: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.conversations WHERE wid=$1 AND id=ANY($2) AND status='deleted')",
            )
            .bind(wid)
            .bind(ids)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if deleted {
                return Ok(false);
            }
        }
        if available.contains("memory_pending_targets") {
            let mut kinds: Vec<&str> = Vec::new();
            let mut target_ids: Vec<&str> = Vec::new();
            for (group, target_kinds) in [
                ("document", &["documents", "mirrors"][..]),
                ("memory", &["memories"][..]),
                ("note", &["workspaceMemories"][..]),
                ("bot", &["bots"][..]),
                ("message", &["messages"][..]),
                ("episode", &["episodes"][..]),
                ("conversation", &["conversations"][..]),
            ] {
                if let Some(ids) = groups.get(group) {
                    for &id in ids {
                        for &kind in target_kinds {
                            kinds.push(kind);
                            target_ids.push(id);
                        }
                    }
                }
            }
            if !kinds.is_empty() {
                let pending: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT FROM app.memory_pending_targets p
                        JOIN unnest($2::text[], $3::text[]) k(kind, target_id)
                          ON p.kind = k.kind AND p.target_id = k.target_id
                        WHERE p.wid = $1
                    )",
                )
                .bind(wid)
                .bind(&kinds)
                .bind(&target_ids)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                if pending {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    pub async fn library_compose_sources_live(
        &mut self,
        keys: &[String],
        prior: &BTreeMap<String, String>,
    ) -> Result<bool> {
        let versions = self.library_dependency_versions(keys).await?;
        if keys.iter().any(|key| prior.get(key) != versions.get(key)) {
            return Ok(false);
        }
        self.library_sources_not_forgotten(keys).await
    }
    /// Aliases and project notes affect the destination of both existing
    /// and new pages. Include additions even for a folder without a book.
    pub async fn library_project_context_current(
        &mut self,
        inv: &Inventory,
        live: &Snapshot,
    ) -> Result<bool> {
        if inv.source.compose_bot != live.compose_bot
            || inv.source.repositories != live.repositories
        {
            return Ok(false);
        }
        fn notes(s: &Snapshot) -> BTreeMap<&str, &Value> {
            s.notes
                .iter()
                .filter(|v| v["scope"] == "project")
                .map(|n| (string(&n["id"]), n))
                .collect()
        }
        if notes(&inv.source) != notes(live) {
            return Ok(false);
        }
        let aliases: Vec<(String, String)> = sqlx::query_as(
            "SELECT project_key,target FROM app.matter_aliases WHERE wid=$1 ORDER BY project_key",
        )
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut targets = HashMap::<String, Vec<Value>>::new();
        for (key, target) in aliases {
            targets
                .entry(target)
                .or_default()
                .push(json!({"key":feed::project(&key),"name":key}));
        }
        Ok(targets == inv.merged)
    }
    /// Compare headers without loading bodies or rebuilding a whole inventory
    /// inside the write transaction.
    pub async fn library_changed_projects(
        &mut self,
        inv: &Inventory,
        live: &Snapshot,
    ) -> Result<HashSet<String>> {
        // A manual conclusion updates matter_pages without advancing the
        // underlying document. Compare the actual rows, not the sync head.
        let versions: HashMap<String, String> = sqlx::query_as::<_, (String, String)>(
            "SELECT document_id,xmin::text FROM app.matter_pages WHERE wid=$1",
        )
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?
        .into_iter()
        .collect();
        type BookRow = (
            String,
            String,
            i64,
            Option<String>,
            String,
            String,
            Option<String>,
        );
        let rows: Vec<BookRow> = sqlx::query_as(
            "SELECT id,project_key,version,cover,title,scope,bot_id FROM app.kb_books WHERE wid=$1 AND workspace_id=$2 AND owner_user_id=$3 AND status='active' AND project_key IS NOT NULL")
            .bind(self.context().wid()).bind(&live.workspace).bind(&live.owner_user_id)
            .fetch_all(self.connection()).await.map_err(db_error)?;
        // load_inventory hides the entire project when any document is
        // outside its scope. Normalize the live headers by the same rule.
        let scopes = rows
            .iter()
            .map(|(id, _, _, _, _, scope, bot)| (id, (scope, bot)))
            .collect::<HashMap<_, _>>();
        let mut hidden = live.hidden_books.clone();
        for doc in &live.documents {
            if let Some(id) = &doc.book_id
                && scopes
                    .get(id)
                    .is_some_and(|(scope, bot)| *scope != &doc.scope || *bot != &doc.bot_id)
            {
                hidden.insert(id.clone());
            }
        }
        let mut changed = HashSet::new();
        let mut books = HashMap::new();
        let docs = live
            .documents
            .iter()
            .map(|d| (d.page.id.as_str(), d))
            .collect::<HashMap<_, _>>();
        for b in &inv.books {
            let Some(key) = b.project_key.as_ref() else {
                continue;
            };
            if inv.source.hidden_books.contains(&b.id) && hidden.contains(&b.id) {
                continue;
            }
            books.insert(b.id.as_str(), b);
            if hidden.contains(&b.id) != inv.source.hidden_books.contains(&b.id)
                || b.pages.iter().any(|p| {
                    docs.get(p.id.as_str()).is_none_or(|d| {
                        d.book_id.as_ref() != Some(&b.id)
                            || d.scope != b.scope
                            || d.bot_id != b.bot_id
                            || d.page.version != p.version
                            || d.page.title != p.title
                            || d.page.summary != p.summary
                            || versions.get(&p.id) != inv.matter_versions.get(&p.id)
                            || d.page.slug != p.slug
                            || d.page.access_level != p.access_level
                    })
                })
            {
                changed.insert(key.clone());
            }
        }
        let prior = inv
            .books
            .iter()
            .flat_map(|b| b.pages.iter().map(|p| (p.id.as_str(), b.id.as_str())))
            .collect::<HashMap<_, _>>();
        for d in &live.documents {
            if let Some(b) = d.book_id.as_deref().and_then(|id| books.get(id))
                && prior.get(d.page.id.as_str()).copied() != Some(b.id.as_str())
            {
                changed.extend(b.project_key.clone());
            }
        }
        let visible = live
            .documents
            .iter()
            .filter_map(|d| d.book_id.as_deref())
            .collect::<HashSet<_>>();
        for (id, key, v, cover, title, scope, bot) in rows {
            if inv.source.hidden_books.contains(&id) && hidden.contains(&id) {
                continue;
            }
            if !books.contains_key(id.as_str()) && !visible.contains(id.as_str()) {
                continue;
            }
            match books.remove(id.as_str()) {
                Some(b)
                    if b.project_key.as_ref() == Some(&key)
                        && b.version == v
                        && b.cover == cover
                        && b.title == title
                        && b.scope == scope
                        && b.bot_id == bot => {}
                other => {
                    if let Some(b) = other {
                        changed.extend(b.project_key.clone())
                    }
                    changed.insert(key);
                }
            }
        }
        changed.extend(books.values().filter_map(|b| b.project_key.clone()));
        Ok(changed)
    }
}

pub fn dependency_stamp(keys: &[String], versions: &BTreeMap<String, String>) -> String {
    let deps = keys
        .iter()
        .map(|k| (k, versions.get(k)))
        .collect::<BTreeMap<_, _>>();
    hash(&json!(deps).to_string())
}
