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
    // A duplicate body must stay ambiguous, even when one copy is deleted.
    pub notices: HashMap<String, Option<String>>,
    pub message_tasks: HashSet<String>,
    pub matched_inputs: HashSet<String>,
    pub hidden_inputs: HashSet<String>,
    pub dirty: bool,
}

#[derive(Default)]
pub(super) struct Groups {
    sessions: HashMap<String, HashSet<String>>,
    deleted: HashSet<String>,
    remaining: Option<HashSet<String>>,
}

#[derive(Default)]
pub(super) struct Scope {
    pub group: bool,
    pub uncertain: bool,
    pub removed: bool,
    pub withdrawals: bool,
}

impl Groups {
    // Read the frozen facts, not today's roster. Departed members can
    // retain a binding, and a dissolved group may leave only task origins.
    fn read(core: &Connection, tables: &HashSet<String>) -> Result<Self> {
        let mut groups = Self::default();
        let mut collect = |query: &str| -> Result<()> {
            let mut stmt = core.prepare(query)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                groups
                    .sessions
                    .entry(row.get(0)?)
                    .or_default()
                    .insert(row.get(1)?);
            }
            Ok(())
        };
        if tables.contains("group_conversations") {
            collect("SELECT conversation_id,group_id FROM group_conversations")?;
        }
        if tables.contains("tasks") {
            // An owner's private task can initiate a handoff (execution=0).
            // Follow only executions and their delegated work, never back
            // from a group to the owner's initiating conversation.
            let mut origins = Vec::new();
            if tables.contains("group_conversations") {
                origins.push("SELECT t.id,c.group_id FROM group_conversations c JOIN tasks t ON t.conversation_id=c.conversation_id");
            }
            if tables.contains("group_task_origins") {
                origins.push("SELECT task_id,group_id FROM group_task_origins WHERE execution=1");
            }
            if tables.contains("group_deliveries") {
                origins.push(
                    "SELECT task_id,group_id FROM group_deliveries WHERE task_id IS NOT NULL",
                );
            }
            if !origins.is_empty() {
                if tables.contains("a2a_messages") {
                    origins.push("SELECT a.child_task_id,o.group_id FROM origin o JOIN a2a_messages a ON a.parent_task_id=o.task_id");
                }
                if tables.contains("agent_jobs") {
                    origins.push("SELECT t.id,o.group_id FROM origin o JOIN agent_jobs j ON j.origin_task_id=o.task_id JOIN tasks t ON t.conversation_id=j.conversation_id");
                }
                collect(&format!("WITH RECURSIVE origin(task_id,group_id) AS ({})
                    SELECT t.conversation_id,o.group_id FROM origin o JOIN tasks t ON t.id=o.task_id",
                    origins.join(" UNION ")))?;
            }
        }
        if tables.contains("group_messages") {
            groups.deleted = core
                .prepare(
                    "SELECT DISTINCT group_id FROM group_messages WHERE deleted_at IS NOT NULL",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
        }
        if tables.contains("native_groups") {
            groups.remaining = Some(
                core.prepare("SELECT id FROM native_groups")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?,
            );
        }
        Ok(groups)
    }

    pub async fn remember(&self, conn: &mut PgConnection) -> Result<()> {
        let ids: Vec<_> = self.sessions.keys().collect();
        sqlx::query(
            "INSERT INTO app.chat_group_executions
            SELECT app.current_wid(),unnest($1::text[]) ON CONFLICT DO NOTHING",
        )
        .bind(ids)
        .execute(conn)
        .await?;
        Ok(())
    }

    pub fn scope(&self, conv: &str, private: bool, cleanup: bool, removed: bool) -> Scope {
        let ids = self.sessions.get(conv);
        let missing = ids.is_some_and(|all| {
            self.remaining
                .as_ref()
                .is_some_and(|live| all.iter().any(|id| !live.contains(id)))
        });
        let uncertain = ids.map_or(!private && !cleanup, |all| all.len() != 1);
        Scope {
            group: cleanup || ids.is_some() || uncertain,
            uncertain,
            removed: removed || missing,
            withdrawals: ids.is_some_and(|all| all.iter().any(|id| self.deleted.contains(id))),
        }
    }
}

/// Use the same frozen lineage and decisions on copy and verification.
/// The import writer is append-only: never stage the private body and
/// attempt to erase it after the destination has already been verified.
#[derive(Default)]
pub(crate) struct GroupPrivacy {
    blocked_notes: HashSet<String>,
    unfinished: HashSet<String>,
}

impl GroupPrivacy {
    pub(crate) fn read(db: &Connection, mappings: &[Mapping]) -> Result<Self> {
        let tables: HashSet<String> = mappings.iter().map(|m| m.source.to_owned()).collect();
        if !tables.contains("group_messages")
            || !mappings.iter().any(|m| {
                Self::notes(m)
                    || matches!(m.source, "conversation_inputs" | "runtime_input_deliveries")
            })
        {
            return Ok(Self::default());
        }
        let groups = Groups::read(db, &tables)?;
        let mut scope = Self::default();
        let mut withdrawn = HashSet::new();
        for (conv, ids) in groups.sessions {
            let removed = groups
                .remaining
                .as_ref()
                .is_some_and(|live| ids.iter().any(|id| !live.contains(id)));
            let dirty = ids.iter().any(|id| groups.deleted.contains(id));
            // Dissolution cascades away the messages, including deletion markers.
            if dirty || removed {
                withdrawn.insert(conv.clone());
                scope.blocked_notes.insert(conv);
            }
        }
        if withdrawn.is_empty() || !tables.contains("conversation_inputs") {
            return Ok(scope);
        }
        // A pending prompt or an applied steer may still contain quotes
        // from the previous group projection. Even a terminal task can
        // have an incomplete delivery. Missing delivery is not a receipt.
        let query = if tables.contains("runtime_input_deliveries") {
            "SELECT i.id,i.conversation_id FROM conversation_inputs i
             LEFT JOIN runtime_input_deliveries d ON d.input_id=i.id
             WHERE d.status IN ('pending','applied','blocked')
                OR (d.input_id IS NULL AND i.status='accepted')"
        } else {
            "SELECT id,conversation_id FROM conversation_inputs WHERE status='accepted'"
        };
        let mut statement = db.prepare(query)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if withdrawn.contains(&row.get::<_, String>(1)?) {
                scope.unfinished.insert(row.get(0)?);
            }
        }
        Ok(scope)
    }

    fn notes(mapping: &Mapping) -> bool {
        matches!(
            mapping.source,
            "conversation_note_items" | "conversation_note_item_history"
        )
    }

    pub(crate) fn keep(&self, mapping: &Mapping, row: crate::import::RowView<'_>) -> Result<bool> {
        if self.blocked_notes.is_empty() || !Self::notes(mapping) {
            return Ok(true);
        }
        let rusqlite::types::Value::Text(id) = row.get("conversation_id")? else {
            return Err(Error::Invalid);
        };
        Ok(!self.blocked_notes.contains(id))
    }

    pub(crate) fn discard_input(
        &self,
        mapping: &Mapping,
        row: crate::import::RowView<'_>,
        values: &mut [rusqlite::types::Value],
    ) -> Result<()> {
        use rusqlite::types::Value as Cell;
        if self.unfinished.is_empty() {
            return Ok(());
        }
        let key = match mapping.source {
            "conversation_inputs" => "id",
            "runtime_input_deliveries" => "input_id",
            _ => return Ok(()),
        };
        let Cell::Text(id) = row.get(key)? else {
            return Err(Error::Invalid);
        };
        if !self.unfinished.contains(id) {
            return Ok(());
        }
        let mut set = |field: &str, value: Cell| -> Result<()> {
            let idx = mapping
                .columns
                .iter()
                .position(|c| c.target == field)
                .ok_or(Error::Mapping)?;
            values[idx] = value;
            Ok(())
        };
        set("status", Cell::Text("discarded".into()))?;
        if mapping.source == "conversation_inputs" {
            set("content_json", Cell::Text("{}".into()))?;
            set("discarded_reason", Cell::Text("privacy".into()))?;
        } else {
            set("runtime_entry_id", Cell::Null)?;
            set("applied_at", Cell::Null)?;
            set("consumed_at", Cell::Null)?;
        }
        Ok(())
    }
}

pub(super) struct Sources<'a> {
    core: &'a mut Connection,
    pub groups: Groups,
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
            groups: Groups::read(core, &tables)?,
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
        entries: &[Value],
        input_ids: &[&str],
    ) -> Result<()> {
        let p = &mut facts.privacy;
        let mut history = HashSet::new();
        let mut notices = HashSet::new();
        for row in entries {
            if row["type"] == "custom_message" && row["customType"] == "nex.history" {
                let data: Value =
                    serde_json::from_str(string(row, "content")?).map_err(|_| Error::Invalid)?;
                if let Some(id) = string(&data, "ref")?.strip_prefix("message:") {
                    history.insert(id.to_owned());
                }
            } else if row["type"] == "message"
                && row["message"]["role"] == "user"
                && let Some(body) = notice_text(&blocks(&row["message"]["content"])?)
            {
                notices.insert(body);
            }
        }
        type Evidence = (
            String,
            Option<String>,
            bool,
            bool,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Evidence> = sqlx::query_as(include_str!("evidence.sql"))
            .bind(conv)
            .bind(history.into_iter().collect::<Vec<_>>())
            .bind(notices.into_iter().collect::<Vec<_>>())
            .bind(input_ids)
            .fetch_all(&mut *conn)
            .await?;
        for (id, task, deleted, masked, input, body) in rows {
            if let Some(body) = body {
                p.notices
                    .entry(body)
                    .and_modify(|candidate| *candidate = None)
                    .or_insert_with(|| Some(id.clone()));
            }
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
        // A hidden task or discarded input need not have any message.
        let forgotten: Vec<String> = sqlx::query_scalar(
            "WITH keys AS (SELECT task_id FROM app.memory_forgotten_tasks UNION SELECT unnest($2::text[]))
             SELECT t.id FROM keys k CROSS JOIN LATERAL (
                 SELECT id FROM app.tasks WHERE id=k.task_id AND conversation_id=$1 LIMIT 1) t",
        ).bind(conv).bind(self.forgotten.iter().collect::<Vec<_>>()).fetch_all(&mut *conn).await?;
        p.dirty |= !forgotten.is_empty() || sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT FROM app.conversation_inputs WHERE conversation_id=$1 AND discarded_reason='privacy')"
        ).bind(conv).fetch_one(conn).await?;
        facts.forgotten.extend(forgotten);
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

// Keep the verified source row intact. Membership can lapse across the
// cut. The first delivery after rejoining must still reset this cursor.
pub(super) async fn restart_group(conn: &mut PgConnection, conv: &str) -> Result<()> {
    let group: Option<String> = sqlx::query_scalar(
        "SELECT c.group_id FROM app.group_conversations c
         JOIN app.native_groups g ON g.wid=c.wid AND g.id=c.group_id WHERE c.conversation_id=$1",
    )
    .bind(conv)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(group) = group else { return Ok(()) };
    sqlx::query(
        "INSERT INTO app.chat_group_restart(wid,conversation_id,group_id)
        VALUES(app.current_wid(),$1,$2) ON CONFLICT DO NOTHING",
    )
    .bind(conv)
    .bind(&group)
    .execute(&mut *conn)
    .await?;
    let valid: bool = sqlx::query_scalar(
        "SELECT group_id=$2 FROM app.chat_group_restart WHERE conversation_id=$1",
    )
    .bind(conv)
    .bind(group)
    .fetch_one(conn)
    .await?;
    if !valid {
        return Err(Error::Integrity);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_lineage_survives_departure_and_does_not_absorb_the_private_initiator() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "
            CREATE TABLE native_groups(id);
            INSERT INTO native_groups VALUES('live');
            CREATE TABLE tasks(id,conversation_id);
            INSERT INTO tasks VALUES('owner','p'),('run','c'),('peer','child'),('nested','job');
            CREATE TABLE group_task_origins(task_id,group_id,execution);
            INSERT INTO group_task_origins VALUES('owner','live',0),('run','live',1);
            CREATE TABLE group_messages(group_id,deleted_at);
            INSERT INTO group_messages VALUES('live',101);
            CREATE TABLE group_deliveries(task_id,group_id);
            INSERT INTO group_deliveries VALUES('run','live');
            CREATE TABLE a2a_messages(parent_task_id,child_task_id);
            INSERT INTO a2a_messages VALUES('run','peer');
            CREATE TABLE agent_jobs(origin_task_id,conversation_id);
            INSERT INTO agent_jobs VALUES('peer','job');
        ",
        )
        .unwrap();
        let facts = Sources::read(&mut db).unwrap();
        for conv in ["c", "child", "job"] {
            let scope = facts.groups.scope(conv, true, false, false);
            assert!(scope.group && scope.withdrawals && !scope.removed);
        }
        assert!(!facts.groups.scope("p", true, false, false).group);
        let unknown = facts.groups.scope("missing", false, false, false);
        assert!(unknown.group && unknown.uncertain);
    }
}
