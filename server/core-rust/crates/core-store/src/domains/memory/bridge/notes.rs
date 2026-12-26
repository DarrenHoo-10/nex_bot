use super::*;

/// Repository projection for the D26 note index. Never contains the rest
/// of the note, source receipts or previous versions.
pub struct NoteIndexInput {
    pub id: String,
    pub version: i64,
    pub title: String,
    pub first_line: String,
    pub aliases: Vec<String>,
    pub sensitivity: String,
}

// Check the source again in this statement. A catalog from a previous
// transaction cannot authorize indexing a now-withdrawn document.
fn visible_note() -> String {
    let doc = page_visibility(false);
    format!(
        r#"n.wid=app.current_wid() AND n.owner_user_id=$1 AND n.workspace_id='personal'
       AND n.scope IN ('workspace','project') AND n.status='active' AND n.source_ref NOT LIKE 'forgotten:%'
       AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='workspaceMemories' AND h.id=n.id)
       AND (n.source_ref NOT LIKE 'doc:%' OR EXISTS(
          SELECT FROM app.memory_documents d JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
          WHERE d.wid=n.wid AND d.id=split_part(n.source_ref,':',2) AND {doc}))"#
    )
}

fn aliases(tags: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for s in tags
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
    {
        if !s.is_empty() && !out.iter().any(|item| item == s) {
            out.push(s.to_owned());
        }
    }
    out
}

type InputRow = (String, i64, String, String, Value, String);
impl LibraryBridge {
    pub async fn note_index_input<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        id: &str,
    ) -> Result<Option<NoteIndexInput>> {
        let owner = match self.authorize(tx.context()) {
            Err(
                CoreError::Forbidden
                | CoreError::Unauthorized
                | CoreError::Legacy {
                    status: 401 | 403, ..
                },
            ) => return Ok(None),
            other => other?,
        };
        if matches!(tx.context().principal(), Principal::Device(_)) || id.is_empty() {
            return Ok(None);
        }
        let sql = format!(
            r#"SELECT n.id,n.version,n.title,split_part(n.content,E'\n',1),n.tags_json::jsonb,n.sensitivity
            FROM app.workspace_memories n WHERE n.id=$3 AND n.sensitivity='normal' AND {}"#,
            visible_note()
        );
        let row: Option<InputRow> = sqlx::query_as(&sql)
            .bind(&owner)
            .bind(false)
            .bind(id)
            .fetch_optional(tx.connection())
            .await
            .map_err(db_error)?;
        Ok(row.map(
            |(id, version, title, first, tags, sensitivity)| NoteIndexInput {
                id,
                version,
                title,
                first_line: first.strip_suffix('\r').unwrap_or(&first).to_owned(),
                aliases: aliases(&tags),
                sensitivity,
            },
        ))
    }

    pub(super) async fn notes<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        owner: &str,
        headers: bool,
    ) -> Result<Vec<Value>> {
        let projection = if headers {
            "jsonb_build_object('id',n.id,'version',n.version,'scope',n.scope,'project_key',n.project_key,
             'title',n.title,'kind',n.kind,'sensitivity',n.sensitivity,'status',n.status,
             'created_at',n.created_at,'updated_at',n.updated_at)"
        } else {
            "to_jsonb(n)-'wid'"
        };
        let sql = format!(
            "SELECT {projection} FROM app.workspace_memories n WHERE {}
            AND ($3::text IS NULL OR n.id>$3) ORDER BY n.id LIMIT 256",
            visible_note()
        );
        let mut notes = Vec::new();
        let mut after = None::<String>;
        loop {
            let mut rows: Vec<Value> = vals!(tx, &sql, owner, false, &after);
            if !headers {
                for note in &mut rows {
                    let tags: Value =
                        serde_json::from_str(string(note, "tags_json")).unwrap_or_default();
                    note["aliases"] = json!(aliases(&tags));
                }
            }
            let more = rows.len() == 256;
            after = rows.last().map(|v| string(v, "id").to_owned());
            notes.extend(rows);
            if !more {
                return Ok(notes);
            }
        }
    }
}
