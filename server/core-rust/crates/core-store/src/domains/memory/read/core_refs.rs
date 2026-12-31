//! Exact core references. Both scopes share one reader and one eligibility
//! snapshot. Only the original index entries are used for rendering.
use super::*;
use std::collections::{BTreeSet, HashSet};

fn exact_rows(seed: &str, columns: &str) -> String {
    let graph = automatic::exact_keys(seed);
    format!(
        "WITH RECURSIVE {SOURCES}, {graph}
         SELECT {columns} FROM winners w JOIN app.assistant_memories m
         ON m.wid=w.wid AND m.id=w.id"
    )
}

pub(super) fn headers() -> String {
    exact_rows(&keys("$4"), "m.id,m.title,m.version,m.updated_at")
}

pub(in crate::domains::memory) fn permitted_residents() -> String {
    exact_rows(
        "SELECT wid,topic_id AS id FROM app.assistant_topics WHERE wid=app.current_wid()
         AND owner='user' AND resident=1 AND special IS NULL",
        "m.id,m.title,m.content",
    )
}

#[derive(Default)]
struct References<'a> {
    memory: BTreeSet<&'a str>,
    episodes: BTreeSet<&'a str>,
}

impl<'a> References<'a> {
    fn collect(entries: &'a [Value], public: bool) -> Self {
        let mut refs = Self::default();
        for entry in entries {
            for topic in entry["content"]["topics"].as_array().into_iter().flatten() {
                match string(topic, "ref").split_once(':') {
                    Some(("memory", id)) if !id.is_empty() => {
                        refs.memory.insert(id);
                    }
                    Some(("episode", id)) if !public && !id.is_empty() => {
                        refs.episodes.insert(id);
                    }
                    _ => {}
                }
            }
        }
        refs
    }

    // Omit whole pools when possible, especially the recursive graph on
    // episode-only reads. An empty array never means "all" here.
    fn query(&self, reader: &Reader<'_>, principal: &Principal, has_books: bool) -> Option<String> {
        let external = matches!(principal, Principal::ExternalBot(_));
        let personal = reader.search_allowed && !reader.bot.is_empty() && !external;
        let documents = !reader.public && !self.memory.is_empty();
        let mut ctes = vec!["params AS (SELECT $4::text[], $5::text[])".to_owned()];
        let mut results = Vec::new();
        if documents {
            let mut docs =
                format!("SELECT d.id {DOCUMENT_FROM} {DOCUMENT_VISIBLE} AND d.id=ANY($4)");
            restrict_document(
                &mut docs,
                has_books,
                external || matches!(principal, Principal::Device(_)),
            );
            ctes.push(format!("documents AS MATERIALIZED ({docs})"));
            results.push("SELECT 'memory:'||id FROM documents");
        }
        if personal && (!self.memory.is_empty() || !self.episodes.is_empty()) {
            ctes.push(SOURCES.to_owned());
            if !self.memory.is_empty() {
                let mut seed = keys("$4");
                // A readable private document resolves the reference first.
                // A hidden/missing document must still allow a live memory.
                if documents {
                    seed.push_str(" EXCEPT SELECT app.current_wid(),id FROM documents");
                }
                ctes.push(automatic::exact_keys(&seed));
                results.push("SELECT 'memory:'||id FROM winners");
            }
            if !self.episodes.is_empty() {
                results.push("SELECT 'episode:'||id FROM episodes WHERE wid=app.current_wid() AND bot_id=$3 AND id=ANY($5)");
            }
        }
        if results.is_empty() {
            return None;
        }
        Some(format!(
            "WITH RECURSIVE {} SELECT ARRAY({}) FROM app.bots
             WHERE wid=app.current_wid() AND owner_user_id=$1 AND id=$3 AND status='active'",
            ctes.join(","),
            results.join(" UNION ALL ")
        ))
    }
}

impl<M: Send> PgTx<M> {
    pub(in crate::domains::memory) async fn core_entries(
        &mut self,
        reader: &Reader<'_>,
    ) -> Result<([Value; 2], HashSet<String>, bool)> {
        self.check_owner(reader.owner)?;
        let (mut raw, has_books, has_residents): (Value, bool, bool) = sqlx::query_as(
            "SELECT coalesce(jsonb_object_agg(c.scope,jsonb_build_object(
                'version',c.version,'updatedAt',c.updated_at,'content',c.content::jsonb))
                FILTER (WHERE c.scope IS NOT NULL),'{}'::jsonb),
                to_regclass('app.kb_books') IS NOT NULL,
                NOT $3 AND EXISTS(SELECT 1 FROM app.assistant_topics
                    WHERE wid=app.current_wid() AND owner='user' AND resident=1 AND special IS NULL)
             FROM app.bots b LEFT JOIN app.assistant_core_memory c ON c.wid=b.wid
                AND ((c.scope='bot' AND c.bot_id=b.id) OR (c.scope='workspace' AND c.bot_id=''))
                AND c.bot_id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='bots')
             WHERE b.wid=app.current_wid() AND b.id=$1 AND b.owner_user_id=$2 AND b.status='active'
             GROUP BY b.wid,b.id",
        )
        .bind(reader.bot)
        .bind(reader.owner)
        .bind(reader.public)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or_else(|| error("助手不存在"))?;
        let entries = ["bot", "workspace"].map(|scope| {
            if raw[scope].is_null() {
                json!({"version":0,"updatedAt":0,"content":{"about":[],"topics":[]}})
            } else {
                raw[scope].take()
            }
        });
        let refs = References::collect(&entries, reader.public);
        let Some(query) = refs.query(reader, self.context().principal(), has_books) else {
            return Ok((entries, HashSet::new(), has_residents));
        };
        let allowed: Vec<String> = opt!(
            self,
            &query,
            reader.owner,
            reader.public,
            reader.bot,
            refs.memory.into_iter().collect::<Vec<_>>(),
            refs.episodes.into_iter().collect::<Vec<_>>()
        )
        .ok_or_else(|| error("助手不存在"))?;
        Ok((entries, allowed.into_iter().collect(), has_residents))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_keys_deduplicate_across_scopes_and_keep_audience_boundaries() {
        let entries = [
            json!({"content":{"topics":[{"ref":"memory:x"},{"ref":"episode:archive"}]}}),
            json!({"content":{"topics":[{"ref":" memory:x "},{"ref":"memory:"},{"ref":"note:other"}]}}),
        ];
        let mut reader = Reader {
            owner: "fixture",
            bot: "a",
            public: false,
            search_allowed: true,
        };
        let actor = Principal::User("fixture".into());
        let refs = References::collect(&entries, false);
        assert_eq!(refs.memory, BTreeSet::from(["x"]));
        assert_eq!(refs.episodes, BTreeSet::from(["archive"]));
        let external = Principal::ExternalBot("ext".into());
        let docs = refs.query(&reader, &external, true).unwrap();
        assert!(docs.contains("d.scope='workspace' AND d.id NOT LIKE"));
        assert!(docs.contains("k.scope='workspace'"));
        assert!(!docs.contains("assistant_memories") && !docs.contains("conversation_episodes"));

        reader.public = true;
        let refs = References::collect(&entries, true);
        assert!(refs.episodes.is_empty());
        assert!(refs.query(&reader, &external, true).is_none());
        let public = refs.query(&reader, &actor, true).unwrap();
        assert!(
            !public.contains("memory_documents")
                && !public.contains("SELECT 'episode:'||id FROM episodes")
        );
        assert!(References::default().query(&reader, &actor, true).is_none());
    }

    #[test]
    fn exact_checks_keep_the_shared_acl_scoped_to_related_keys() {
        // Guard against silently losing the key probes if TOPIC_CTES changes.
        let sql = headers();
        assert!(sql.contains("active_topics AS NOT MATERIALIZED"));
        assert!(sql.contains("FROM active_topics WHERE topic_id=ANY"));
        assert!(sql.contains("WHERE wid=n.wid AND memory_id=n.id"));
        assert!(sql.contains("p.topic_id=a.parent_id LIMIT 1"));
        assert!(sql.contains("e.memory_id=ANY(ARRAY(SELECT id FROM needed))"));
        assert!(!sql.contains("SELECT m.*,t.owner") && !sql.contains("to_jsonb(b)"));
    }
}
