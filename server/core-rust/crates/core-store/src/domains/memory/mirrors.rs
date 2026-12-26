use super::*;
use std::collections::BTreeSet;

fn matches(line: &str, statement: &str) -> bool {
    let Some(rest) = line.strip_prefix("- ") else {
        return false;
    };
    let Some((date, body)) = rest.split_once(" · ") else {
        return false;
    };
    if date.len() != 10
        || !date.bytes().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let Some(suffix) = body.strip_prefix(statement) else {
        return false;
    };
    if suffix.is_empty() {
        return true;
    }
    if !suffix.starts_with('（') || !suffix.ends_with('）') {
        return false;
    }
    let mut depth = 0;
    for (i, c) in suffix.char_indices() {
        if c == '（' {
            depth += 1;
        }
        if c == '）' {
            depth -= 1;
            if depth <= 0 && i + c.len_utf8() != suffix.len() {
                return false;
            }
        }
    }
    depth == 0
}
fn scrub(content: &str, removed: &BTreeSet<String>, keep: &BTreeSet<String>) -> String {
    content
        .split('\n')
        .filter(|line| {
            !removed.iter().any(|s| matches(line, s)) || keep.iter().any(|s| matches(line, s))
        })
        .collect::<Vec<_>>()
        .join("\n")
}
impl PgWrite {
    pub(super) async fn prune_decisions(&mut self, ids: &[String], redact: bool) -> Result<()> {
        let docs: Vec<String> = vals!(
            self,
            "SELECT DISTINCT split_part(source_ref,':',2) FROM app.workspace_memories WHERE id=ANY($1) AND source_ref ~ '^doc:nexagent-[0-9A-Fa-f]+(:|$)' ORDER BY 1",
            ids
        );
        for doc in docs {
            let current:Option<(String,String,i64,String)>=sqlx::query_as("SELECT d.status,c.content,d.version,d.title FROM app.memory_documents d JOIN app.memory_content c ON c.document_id=d.id AND c.wid=d.wid WHERE d.id=$1 AND (d.status='active' OR $2) FOR UPDATE OF d,c").bind(&doc).bind(redact).fetch_optional(self.connection()).await.map_err(db_error)?;
            let Some((status, body, version, title)) = current else {
                continue;
            };
            let statements:Vec<(bool,String)>=sqlx::query_as("SELECT m.id=ANY($1),s.content FROM app.workspace_memories m
         CROSS JOIN LATERAL (SELECT m.content UNION SELECT content FROM app.workspace_memory_versions WHERE memory_id=m.id) s
         WHERE (m.id=ANY($1) OR m.status='active') AND (m.source_ref='doc:'||$2 OR starts_with(m.source_ref,'doc:'||$2||':'))")
         .bind(ids).bind(&doc).fetch_all(self.connection()).await.map_err(db_error)?;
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
            let after = scrub(&body, &removed, &keep);
            if after != body {
                if redact {
                    exec!(
                        self,
                        "UPDATE app.memory_content SET content=$2 WHERE document_id=$1",
                        &doc,
                        &after
                    );
                }
                let next = version + i64::from(status == "active");
                let digest = hash(&after);
                exec!(self,"UPDATE app.memory_documents SET version=$2,updated_at=$3,content_hash=$4,summary='',
           source_json=(source_json::jsonb||jsonb_build_object('generatedBy','nexagent-decisions','origin','nexagent-decisions'))::text WHERE id=$1",&doc,next,now(),&digest);
                if !redact {
                    exec!(
                        self,
                        "UPDATE app.memory_content SET content=$2 WHERE document_id=$1",
                        &doc,
                        &after
                    );
                }
                if status == "active" {
                    exec!(
                        self,
                        "INSERT INTO app.memory_document_versions VALUES(app.current_wid(),$1,$2,$3,$4,$5)",
                        &doc,
                        next,
                        &after,
                        title,
                        digest
                    );
                }
            }
            if redact {
                let versions: Vec<(i64, String)> = sqlx::query_as(
                    "SELECT version,content FROM app.memory_document_versions WHERE document_id=$1",
                )
                .bind(&doc)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
                for (v, old) in versions {
                    let clean = scrub(&old, &removed, &keep);
                    if clean != old {
                        exec!(
                            self,
                            "UPDATE app.memory_document_versions SET content=$3,content_hash=$4 WHERE document_id=$1 AND version=$2",
                            &doc,
                            v,
                            &clean,
                            hash(&clean)
                        );
                    }
                }
            }
        }
        Ok(())
    }
}
