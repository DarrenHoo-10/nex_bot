//! Privacy evidence comes from the frozen workspace, never the engine.
//! Load keys once, then only one conversation's message evidence at a time.
use super::*;

pub(super) struct Message {
    pub task: Option<String>,
    pub deleted: bool,
    pub hidden: bool,
}

#[derive(Default)]
pub(super) struct SessionPrivacy {
    pub messages: HashMap<String, Message>,
    pub message_tasks: HashSet<String>,
    pub matched_inputs: HashSet<String>,
    pub hidden_inputs: HashSet<String>,
    pub dirty: bool,
}

pub(super) struct Sources<'a> {
    core: &'a mut Connection,
    pub cleanup: HashSet<String>,
    pub forgotten: HashSet<String>,
    tables: HashSet<String>,
}
impl<'a> Sources<'a> {
    pub fn read(core: &'a mut Connection) -> Result<Self> {
        let tables = core
            .prepare("SELECT name FROM sqlite_schema WHERE type='table'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<HashSet<String>>>()?;
        let ids = |name: &str, query: &str| -> Result<HashSet<String>> {
            if !tables.contains(name) {
                return Ok(HashSet::new());
            }
            Ok(core
                .prepare(query)?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        };
        Ok(Self {
            cleanup: ids(
                "group_projection_cleanup",
                "SELECT runtime_id FROM group_projection_cleanup",
            )?,
            forgotten: ids(
                "memory_forgotten_tasks",
                "SELECT task_id FROM memory_forgotten_tasks",
            )?,
            core,
            tables,
        })
    }

    pub async fn populate(
        &mut self,
        conn: &mut PgConnection,
        conv: &str,
        facts: &mut Facts,
    ) -> Result<()> {
        let p = &mut facts.privacy;
        type Evidence = (String, Option<String>, bool, bool, Option<String>);
        let rows:Vec<Evidence>=sqlx::query_as(
          "SELECT m.id,m.task_id,m.deleted_ms IS NOT NULL,
           m.content IN ('[已遗忘]','[已替换]') OR EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id),
           i.id FROM app.message m JOIN app.conversations c ON c.id=$1 AND c.bot_id=m.bot_id
           LEFT JOIN app.conversation_inputs i ON i.conversation_id=c.id AND m.source_key='agent-input:'||i.bot_id||':'||i.client_message_id
           WHERE m.conversation_id=c.id OR (m.conversation_id IS NULL AND
             (i.id IS NOT NULL OR EXISTS(SELECT FROM app.tasks t WHERE t.id=m.task_id AND t.conversation_id=c.id)))")
            .bind(conv).fetch_all(&mut *conn).await?;
        for (id, task, deleted, masked, input) in rows {
            let hidden =
                deleted || masked || task.as_ref().is_some_and(|id| self.forgotten.contains(id));
            p.dirty |= hidden;
            if let Some(t) = &task {
                p.message_tasks.insert(t.clone());
                if hidden {
                    facts.forgotten.insert(t.clone());
                }
            }
            if let Some(input) = input {
                p.matched_inputs.insert(input.clone());
                if hidden {
                    p.hidden_inputs.insert(input);
                }
            }
            p.messages.insert(
                id,
                Message {
                    task,
                    deleted,
                    hidden,
                },
            );
        }
        // Older inputs may predate the receipt source key. Resolve the
        // association by task as well, including non-chat background turns.
        let tasks: Vec<(String, bool)> = sqlx::query_as(
            "SELECT t.id,EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)
             FROM app.tasks t WHERE t.conversation_id=$1",
        )
        .bind(conv)
        .fetch_all(conn)
        .await?;
        for (task, erased) in tasks {
            if erased || self.forgotten.contains(&task) {
                p.dirty = true;
                facts.forgotten.insert(task);
            }
        }
        Ok(())
    }

    // Rebuild only clean rows, with the same primary keys and column names.
    // PostgreSQL compares every column on a replay, including the accounting
    // fields. A divergent batch cannot acquire a new preparation proof.
    pub async fn restore(
        &mut self,
        conn: &mut PgConnection,
        conv: &str,
        aliases: &HashMap<String, String>,
        report: &mut SessionReport,
    ) -> Result<()> {
        for (table, select, insert, check, count) in [
            (
                "conversation_handovers",
                "SELECT * FROM conversation_handovers WHERE conversation_id=?",
                "INSERT INTO app.conversation_handovers SELECT (jsonb_populate_record(NULL::app.conversation_handovers,$1::jsonb||jsonb_build_object('wid',app.current_wid()))).* ON CONFLICT DO NOTHING",
                "SELECT to_jsonb(h)-'wid'=$1 FROM app.conversation_handovers h WHERE conversation_id=$2",
                &mut report.kept_preparations,
            ),
            (
                "context_checkpoints",
                "SELECT * FROM context_checkpoints WHERE conversation_id=?",
                "INSERT INTO app.context_checkpoints SELECT (jsonb_populate_record(NULL::app.context_checkpoints,$1::jsonb||jsonb_build_object('wid',app.current_wid()))).* ON CONFLICT DO NOTHING",
                "SELECT to_jsonb(h)-'wid'=$1 FROM app.context_checkpoints h WHERE conversation_id=$2 AND id=$1::jsonb->>'id'",
                &mut report.kept_checkpoints,
            ),
        ] {
            if !self.tables.contains(table) {
                continue;
            }
            let values = {
                let mut stmt = self.core.prepare(select)?;
                stmt.query_map([conv], |row| {
                    let mut value = json!({});
                    for (i, key) in row.as_ref().column_names().iter().enumerate() {
                        value[*key] = match row.get::<_, rusqlite::types::Value>(i)? {
                            rusqlite::types::Value::Text(v) => Value::String(v),
                            rusqlite::types::Value::Integer(n) => Value::from(n),
                            _ => return Err(rusqlite::Error::InvalidQuery),
                        };
                    }
                    Ok(value)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            };
            for mut data in values {
                if table == "conversation_handovers" {
                    // nex.input event IDs become their durable intake IDs.
                    for key in ["first_entry", "last_entry"] {
                        if let Some(mapped) = data[key].as_str().and_then(|id| aliases.get(id)) {
                            data[key] = Value::String(mapped.clone());
                        }
                    }
                }
                sqlx::query(insert).bind(&data).execute(&mut *conn).await?;
                let exact: Option<bool> = sqlx::query_scalar(check)
                    .bind(&data)
                    .bind(conv)
                    .fetch_optional(&mut *conn)
                    .await?;
                if exact != Some(true) {
                    return Err(Error::Integrity);
                }
                *count += 1;
            }
        }
        Ok(())
    }

    pub fn finish(&self, report: &mut SessionReport) -> Result<()> {
        for (table, query, kept, dropped) in [
            (
                "conversation_handovers",
                "SELECT count(*) FROM conversation_handovers",
                report.kept_preparations,
                &mut report.dropped_preparations,
            ),
            (
                "context_checkpoints",
                "SELECT count(*) FROM context_checkpoints",
                report.kept_checkpoints,
                &mut report.dropped_checkpoints,
            ),
        ] {
            if self.tables.contains(table) {
                let total: u64 = self.core.query_row(query, [], |r| r.get(0))?;
                *dropped = total.checked_sub(kept).ok_or(Error::Integrity)?;
            }
        }
        Ok(())
    }
}
