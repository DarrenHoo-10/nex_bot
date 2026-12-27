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
        ];
        let available:HashSet<String>=sqlx::query_scalar::<_,String>(
            "SELECT relname::text FROM pg_class WHERE relnamespace='app'::regnamespace AND relname::text=ANY($1)")
            .bind(tables.iter().map(|t|t.1).collect::<Vec<_>>()).fetch_all(self.connection()).await.map_err(db_error)?.into_iter().collect();
        let mut changes = BTreeMap::<String, String>::new();
        for (kind, table, field) in tables {
            let Some(ids) = groups.get(kind) else {
                continue;
            };
            if !available.contains(table) {
                continue;
            }
            // Identifiers come only from the fixed table above.
            let version = if table == "conversations" {
                "status"
            } else {
                "xmin::text"
            };
            let query = format!(
                "SELECT {field},string_agg({version},',' ORDER BY {version}) FROM app.{table} WHERE wid=$1 AND {field}=ANY($2) GROUP BY {field}"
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
    /// Compare headers without loading bodies or rebuilding a whole inventory
    /// while the writer holds the workflow lock.
    pub async fn library_changed_projects(
        &mut self,
        inv: &Inventory,
        live: &Snapshot,
    ) -> Result<HashSet<String>> {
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
            books.insert(b.id.as_str(), b);
            if live.hidden_books.contains(&b.id) != inv.source.hidden_books.contains(&b.id)
                || b.pages.iter().any(|p| {
                    docs.get(p.id.as_str()).is_none_or(|d| {
                        d.book_id.as_ref() != Some(&b.id)
                            || d.scope != b.scope
                            || d.bot_id != b.bot_id
                            || d.page.version != p.version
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
        let rows:Vec<(String,String,i64,Option<String>,String,String)>=sqlx::query_as(
            "SELECT id,project_key,version,cover,title,scope FROM app.kb_books WHERE wid=$1 AND workspace_id=$2 AND owner_user_id=$3 AND status='active' AND project_key IS NOT NULL")
            .bind(self.context().wid()).bind(&live.workspace).bind(&live.owner_user_id)
            .fetch_all(self.connection()).await.map_err(db_error)?;
        let visible = live
            .documents
            .iter()
            .filter_map(|d| d.book_id.as_deref())
            .collect::<HashSet<_>>();
        for (id, key, v, cover, title, scope) in rows {
            if !books.contains_key(id.as_str()) && !visible.contains(id.as_str()) {
                continue;
            }
            match books.remove(id.as_str()) {
                Some(b)
                    if b.project_key.as_ref() == Some(&key)
                        && b.version == v
                        && b.cover == cover
                        && b.title == title
                        && b.scope == scope => {}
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
