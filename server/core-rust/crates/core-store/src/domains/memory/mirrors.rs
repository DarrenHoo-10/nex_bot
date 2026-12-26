use super::*;
use std::collections::BTreeSet;

impl PgWrite {
    pub(super) async fn prune_decisions(&mut self, ids: &[String], redact: bool) -> Result<()> {
        let docs: Vec<String> = vals!(
            self,
            "SELECT DISTINCT split_part(source_ref,':',2) FROM app.workspace_memories WHERE id=ANY($1) AND source_ref ~ '^doc:nexagent-[0-9A-Fa-f]+(:|$)' ORDER BY 1",
            ids
        );
        for doc in docs {
            self.scrub_one_mirror(ids, redact, &doc, -1, None).await?;
        }
        Ok(())
    }

    pub(super) async fn forget_mirror_page(
        &mut self,
        key: &str,
        cursor: &str,
        limit: i64,
    ) -> Result<Option<(String, i64)>> {
        let (last, version): (String, Option<i64>) = if cursor.is_empty() {
            (String::new(), None)
        } else {
            serde_json::from_str(cursor).map_err(|_| CoreError::Internal)?
        };
        let doc = if version.is_some() {
            last
        } else {
            let next: Option<String> = opt!(
                self,
                "SELECT k FROM app.memory_erasure_progress p
                 CROSS JOIN LATERAL jsonb_array_elements_text(p.targets->'mirrors') k
                 WHERE p.rule_id=$1 AND k COLLATE \"C\">$2 ORDER BY k COLLATE \"C\" LIMIT 1",
                key,
                last
            );
            let Some(doc) = next else { return Ok(None) };
            doc
        };
        let ids: Vec<String> = vals!(
            self,
            "SELECT jsonb_array_elements_text(targets->'workspaceMemories') FROM app.memory_erasure_progress WHERE rule_id=$1",
            key
        );
        let (n, next) = self
            .scrub_one_mirror(&ids, true, &doc, version.unwrap_or(-1), Some(limit))
            .await?;
        Ok(Some((json!([doc, next]).to_string(), n)))
    }
    async fn scrub_one_mirror(
        &mut self,
        ids: &[String],
        redact: bool,
        doc: &str,
        after_version: i64,
        limit: Option<i64>,
    ) -> Result<(i64, Option<i64>)> {
        let current:Option<(String,String,i64,String)>=sqlx::query_as("SELECT d.status,c.content,d.version,d.title FROM app.memory_documents d JOIN app.memory_content c ON c.document_id=d.id AND c.wid=d.wid WHERE d.id=$1 AND (d.status='active' OR $2) FOR UPDATE OF d,c").bind(doc).bind(redact).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((status, body, version, title)) = current else {
            return Ok((0, None));
        };
        let statements:Vec<(bool,String)>=sqlx::query_as("SELECT m.id=ANY($1),s.content FROM app.workspace_memories m
         CROSS JOIN LATERAL (SELECT m.content UNION SELECT content FROM app.workspace_memory_versions WHERE memory_id=m.id) s
         WHERE (m.id=ANY($1) OR m.status='active') AND (m.source_ref='doc:'||$2 OR starts_with(m.source_ref,'doc:'||$2||':'))")
         .bind(ids).bind(doc).fetch_all(self.connection()).await.map_err(db_error)?;
        let (mut removed, mut keep) = (BTreeSet::new(), BTreeSet::new());
        for (gone, statement) in statements {
            let s = statement.split_whitespace().collect::<Vec<_>>().join(" ");
            if !s.is_empty() {
                if gone {
                    removed.insert(s);
                } else {
                    keep.insert(s);
                }
            }
        }
        let after = scrub_decisions(&body, &removed, &keep);
        if after != body {
            if redact {
                exec!(
                    self,
                    "UPDATE app.memory_content SET content=$2 WHERE document_id=$1",
                    doc,
                    &after
                );
            }
            let next = version + i64::from(status == "active");
            let digest = hash(&after);
            exec!(self,"UPDATE app.memory_documents SET version=$2,updated_at=$3,content_hash=$4,summary='',
           source_json=(source_json::jsonb||jsonb_build_object('generatedBy','nexagent-decisions','origin','nexagent-decisions'))::text WHERE id=$1",doc,next,now(),&digest);
            if !redact {
                exec!(
                    self,
                    "UPDATE app.memory_content SET content=$2 WHERE document_id=$1",
                    doc,
                    &after
                );
            }
            if status == "active" {
                exec!(
                    self,
                    "INSERT INTO app.memory_document_versions VALUES(app.current_wid(),$1,$2,$3,$4,$5)",
                    doc,
                    next,
                    &after,
                    title,
                    digest
                );
            }
        }
        if redact {
            let versions: Vec<(i64, String)> = sqlx::query_as(
                    "SELECT version,content FROM app.memory_document_versions WHERE document_id=$1 AND version>$2 ORDER BY version LIMIT $3",
                )
                .bind(doc).bind(after_version).bind(limit)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
            let mut consumed = 0;
            let mut last = after_version;
            for (v, old) in versions {
                if limit.is_some() && self.batch_full() {
                    return Ok((consumed, Some(last)));
                }
                let clean = scrub_decisions(&old, &removed, &keep);
                if clean != old {
                    exec!(
                        self,
                        "UPDATE app.memory_document_versions SET content=$3,content_hash=$4 WHERE document_id=$1 AND version=$2",
                        doc,
                        v,
                        &clean,
                        hash(&clean)
                    );
                }
                consumed += 1;
                last = v;
            }
            return Ok((consumed, (Some(consumed) == limit).then_some(last)));
        }
        Ok((0, None))
    }
}
