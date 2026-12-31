//! A library read is one statement snapshot. Reuse current reference and
//! coverage decisions within it, never across a withdrawal or a change of
//! principal. Only winners and their distinct evidence need bodies.
use super::*;
use std::collections::HashMap;

enum Selection {
    All,
    Bound,
    One,
}

// A single edit needs every possible covering topic, including its other
// evidence. A topic missing even one valid sibling cannot hide the target.
// D22 instead defines its own closed set: an unbound sibling must stay
// absent, invalidating the topic without loading the sibling's body.
fn visibility(selection: Selection) -> String {
    let (targets, filter, output) = match selection {
        Selection::All => ("", "", ""),
        Selection::Bound => (
            "",
            r#"AND m.id=ANY(ARRAY(SELECT substr(k,8) FROM unnest($3::text[]) k WHERE starts_with(k,'memory:')))
               AND m.sensitivity='normal' AND t.sensitivity IS DISTINCT FROM 'restricted'
               AND NOT EXISTS (
                 SELECT FROM app.assistant_memory_refs r
                 WHERE r.wid=m.wid AND r.memory_id=m.id AND r.history_version IS NULL
                   AND (('message:'||r.ref_id) IN (SELECT unnest($3::text[]))) IS NOT TRUE
                 OFFSET 0)"#,
            "",
        ),
        Selection::One => (
            r#"targets AS MATERIALIZED (
                 SELECT $3::text AS id
                 UNION SELECT topic_id FROM app.assistant_topic_evidence
                 WHERE wid=app.current_wid() AND memory_id=$3
               ),"#,
            r#"AND m.id=ANY(ARRAY(
                 SELECT id FROM targets
                 UNION SELECT e.memory_id FROM targets t JOIN app.assistant_topic_evidence e
                   ON e.wid=app.current_wid() AND e.topic_id=t.id))"#,
            "WHERE id=$3",
        ),
    };
    let verified = owner_verified_refs();
    format!(
        r#"WITH {SOURCES}, {targets}
        candidates AS MATERIALIZED (
          SELECT m.wid,m.id,m.bot_id,m.kind,m.sensitivity,t.owner AS topic_owner,t.sensitivity AS topic_sensitivity
          FROM app.assistant_memories m
          JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id
          LEFT JOIN app.assistant_topics t ON t.wid=m.wid AND t.topic_id=m.id
          WHERE m.wid=app.current_wid() AND m.status='active'
            AND b.status<>'deleted' AND b.owner_user_id=$1
            AND m.kind IN ('topic','fact','experience') AND t.role IS DISTINCT FROM 'container'
            {filter}
            AND NOT EXISTS(SELECT FROM hidden h WHERE h.kind='memories' AND h.ids ? m.id)
        ), {verified}, leaf_keys AS MATERIALIZED (
          SELECT coalesce(jsonb_object_agg(id,true),'{{}}'::jsonb) AS ids FROM leaves
        ), valid AS MATERIALIZED (
          SELECT c.* FROM candidates c WHERE (SELECT ids FROM leaf_keys) ? c.id
        ), valid_map AS MATERIALIZED (
          SELECT coalesce(jsonb_object_agg(id,jsonb_build_object(
            'bot_id',bot_id,'kind',kind,'sensitivity',sensitivity,
            'topic_owner',topic_owner,'topic_sensitivity',topic_sensitivity
          )),'{{}}'::jsonb) AS items FROM valid
        ), edges AS MATERIALIZED (
          SELECT e.wid,e.topic_id,e.memory_id,e.added_at,e.legacy_seq,
            vf.f->>'sensitivity'='restricted' AS restricted,
            (vf.f IS NULL OR vf.f->>'kind'='topic' OR (t.topic_owner='bot' AND t.bot_id<>vf.f->>'bot_id')
             OR (vf.f->>'kind'='experience' AND (t.bot_id<>vf.f->>'bot_id' OR t.topic_owner='user'))) AS invalid
          FROM valid t JOIN app.assistant_topic_evidence e ON e.wid=t.wid AND e.topic_id=t.id
          CROSS JOIN LATERAL (SELECT (SELECT items FROM valid_map) -> e.memory_id AS f) vf
        ), complete AS MATERIALIZED (
          SELECT wid,id FROM valid
          EXCEPT SELECT wid,topic_id FROM edges WHERE invalid
        ), complete_keys AS MATERIALIZED (
          SELECT coalesce(jsonb_object_agg(id,true),'{{}}'::jsonb) AS ids FROM complete
        ), winners AS MATERIALIZED (
          SELECT wid,id FROM complete {output}
          EXCEPT
          SELECT e.wid,e.memory_id FROM edges e WHERE (SELECT ids FROM complete_keys) ? e.topic_id
        )"#
    )
}

// Sort narrow keys only. Shared facts cross the wire once even when
// several topics cite them. Both evidence orders are part of the API.
const BODIES: &str = r#"
 , winner_keys AS MATERIALIZED (
    SELECT coalesce(jsonb_object_agg(id,true),'{}'::jsonb) AS ids FROM winners
 ), links AS MATERIALIZED (
    SELECT e.wid,e.topic_id,
      array_agg(e.memory_id ORDER BY e.added_at DESC,e.legacy_seq DESC) AS display_ids,
      array_agg(e.memory_id ORDER BY e.legacy_seq DESC) AS raw_ids,
      bool_or(e.restricted) AS restricted
    FROM edges e
    WHERE (SELECT ids FROM winner_keys) ? e.topic_id
    GROUP BY e.wid,e.topic_id
 ), link_map AS MATERIALIZED (
    SELECT coalesce(jsonb_object_agg(topic_id,jsonb_build_object(
      'display_ids',to_jsonb(display_ids),
      'raw_ids',to_jsonb(raw_ids),
      'restricted',restricted
    )),'{}'::jsonb) AS items FROM links
 ), needed AS MATERIALIZED (
    SELECT wid,id,true AS root FROM winners
    UNION SELECT wid,unnest(raw_ids),false FROM links
 )
 SELECT m.id,
   CASE WHEN lk.l IS NOT NULL THEN ARRAY(SELECT jsonb_array_elements_text(lk.l->'display_ids')) END AS display_ids,
   CASE WHEN lk.l IS NOT NULL THEN ARRAY(SELECT jsonb_array_elements_text(lk.l->'raw_ids')) END AS raw_ids,
   CASE WHEN n.root THEN
     jsonb_build_object('item',jsonb_build_object('id','memory:'||m.id,'kind',m.kind,'title',m.title,
       'content',m.content,'updatedAt',m.updated_at,
       'scope',CASE WHEN m.sensitivity='restricted' OR v.item->>'topic_sensitivity'='restricted' OR (lk.l->>'restricted')::boolean
                  THEN 'restricted' WHEN v.item->>'topic_owner'='user' THEN 'workspace' ELSE 'bot' END,
       'assistants',jsonb_build_array(b.name),
       'origin',CASE WHEN m.kind='topic' THEN 'summary' WHEN m.asserted_by='user' THEN 'user' ELSE 'assistant' END,
       'evidence','[]'::jsonb),
       'botId',m.bot_id,'contributor',b.name,'aboutUser',coalesce(m.about='user',false),
       'createdAt',m.created_at,'version',m.version,'refs',m.refs_json::jsonb,'evidence','[]'::jsonb)
   ELSE
     jsonb_build_object('item',jsonb_build_object('id','memory:'||m.id,'title',m.title,'kind',m.kind,
       'content',m.content,'updatedAt',m.updated_at),'refs',m.refs_json::jsonb,
       'botId',m.bot_id,'version',m.version,'evidence','[]'::jsonb)
   END,
   CASE WHEN NOT n.root THEN
     jsonb_build_object('content',NULL,'updatedAt',m.updated_at,'assistant',b.name,
       'origin',CASE WHEN m.asserted_by='user' THEN 'user' ELSE 'assistant' END)
   END
 FROM needed n
 CROSS JOIN LATERAL (SELECT (SELECT items FROM valid_map) -> n.id AS item) v
 CROSS JOIN LATERAL (SELECT (SELECT items FROM link_map) -> n.id AS l) lk
 JOIN app.assistant_memories m ON m.wid=n.wid AND m.id=n.id
 JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id
 WHERE v.item IS NOT NULL
 ORDER BY m.updated_at DESC,m.id
"#;

type Material = (
    String,
    Option<Vec<String>>,
    Option<Vec<String>>,
    Value,
    Option<Value>,
);

fn assemble(rows: Vec<Material>) -> Result<Vec<Value>> {
    let mut evidence = HashMap::new();
    let mut roots = Vec::new();
    for (id, display_ids, raw_ids, body, display) in rows {
        if let Some(mut display) = display {
            // Keep the JSONB field order while transmitting the text once.
            display["content"] = body["item"]["content"].clone();
            evidence.insert(id, (display, body));
        } else {
            roots.push((body, display_ids, raw_ids));
        }
    }
    let mut results = Vec::with_capacity(roots.len());
    for (mut body, display_ids, raw_ids) in roots {
        if let (Some(display), Some(raw)) = (display_ids, raw_ids) {
            let get = |id: &String| evidence.get(id).ok_or(CoreError::Internal);
            body["item"]["evidence"] = Value::Array(
                display
                    .iter()
                    .map(|id| Ok(get(id)?.0.clone()))
                    .collect::<Result<_>>()?,
            );
            body["evidence"] = Value::Array(
                raw.iter()
                    .map(|id| Ok(get(id)?.1.clone()))
                    .collect::<Result<_>>()?,
            );
        }
        results.push(body);
    }
    Ok(results)
}

impl<M: Send> PgTx<M> {
    /// D26's owner-only bookshelf receives no unverified or stale quotation.
    pub async fn library_materials(&mut self, owner: &str) -> Result<(bool, Vec<Value>)> {
        self.check_manager(owner)?;
        self.library_visible_materials(owner, None).await
    }

    // Called only after the public library check or the scoped D22 check.
    pub(in crate::domains::memory) async fn library_visible_materials(
        &mut self,
        owner: &str,
        bound: Option<&[String]>,
    ) -> Result<(bool, Vec<Value>)> {
        let enabled = self.memory_settings(owner).await?["enabled"] == 1;
        if bound.is_some_and(|keys| !keys.iter().any(|k| k.starts_with("memory:"))) {
            return Ok((enabled, Vec::new()));
        }
        let selection = if bound.is_some() {
            Selection::Bound
        } else {
            Selection::All
        };
        let sql = visibility(selection) + BODIES;
        let mut query = sqlx::query_as::<_, Material>(&sql).bind(owner).bind(false);
        if let Some(keys) = bound {
            query = query.bind(keys);
        }
        let rows = query.fetch_all(self.connection()).await.map_err(db_error)?;
        Ok((enabled, assemble(rows)?))
    }

    pub(in crate::domains::memory) async fn library_edit_target(
        &mut self,
        owner: &str,
        id: &str,
        correction: bool,
    ) -> Result<Option<(i64, String, String, String)>> {
        self.check_manager(owner)?;
        let sql = visibility(Selection::One)
            + r#"
          SELECT m.version,m.kind,CASE WHEN $4 THEN m.title ELSE '' END,
                 CASE WHEN $4 THEN m.content ELSE '' END
          FROM winners w JOIN app.assistant_memories m USING(wid,id)"#;
        sqlx::query_as(&sql)
            .bind(owner)
            .bind(false)
            .bind(id)
            .bind(correction)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)
    }
}

#[cfg(all(test, feature = "test-support"))]
#[path = "library_tests.rs"]
mod tests;
