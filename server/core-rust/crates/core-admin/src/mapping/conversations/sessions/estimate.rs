//! Offline estimate for two closed SQLite backup copies. No destination,
//! credentials, network, writable connection or row-level output.
use super::*;
use crate::Command;
use rusqlite::OpenFlags;
use std::{ffi::OsString, path::Path, process::ExitCode};

pub const ESTIMATE: Command = Command {
    name: "estimate-import-impact",
    run,
};

fn run(args: &[OsString]) -> ExitCode {
    let [core, runtime] = args else {
        return ExitCode::FAILURE;
    };
    match estimate(Path::new(core), Path::new(runtime)) {
        Ok(stats) => {
            println!("{}", json!(stats));
            ExitCode::SUCCESS
        }
        Err(_) => ExitCode::FAILURE,
    }
}

fn open(path: &Path) -> Result<Connection> {
    if !path.symlink_metadata()?.is_file() {
        return Err(Error::Source);
    }
    for suffix in ["-wal", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        if Path::new(&sidecar).try_exists()? {
            return Err(Error::Source);
        }
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.execute_batch(
        "PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; BEGIN",
    )?;
    Ok(conn)
}

#[derive(Default, serde::Serialize)]
struct Counts {
    sessions_total: u64,
    sessions: u64,
    skipped: u64,
    removed: u64,
    uncertain: u64,
    group_withdrawal_rebuilds: u64,
    dirty_sessions: u64,
    total_entries: u64,
    nex_input: u64,
    nex_history: u64,
    user_msg_total: u64,
    user_msg_unmatched: u64,
    user_msg_hidden_on_import: u64,
    compactions_total: u64,
    compactions_dropped_on_import: u64,
    compactions_at_risk_on_first_delete: u64,
}

#[derive(Default)]
struct Evidence {
    dirty: bool,
    // Keep digests, never a workspace-sized collection of message bodies.
    notices: HashMap<String, Option<(String, bool)>>,
}

fn evidence(
    core: &Connection,
    forgotten: &HashSet<String>,
) -> Result<HashMap<(String, String), Evidence>> {
    let mut result = HashMap::<(String, String), Evidence>::new();
    let mut tasks = core.prepare("SELECT id,bot_id,conversation_id FROM tasks")?;
    let mut rows = tasks.query([])?;
    while let Some(r) = rows.next()? {
        if forgotten.contains(&r.get::<_, String>(0)?) {
            result.entry((r.get(1)?, r.get(2)?)).or_default().dirty = true;
        }
    }
    let mut stmt=core.prepare("WITH by_input AS MATERIALIZED (
          SELECT bot_id,conversation_id,'agent-input:'||bot_id||':'||client_message_id AS source FROM conversation_inputs)
        SELECT m.bot_id,coalesce(m.conversation_id,t.conversation_id,i.conversation_id,a.conversation_id),
           m.id,m.role,m.content,m.deleted_at IS NOT NULL,m.task_id
        FROM agent_messages m LEFT JOIN tasks t ON t.id=m.task_id AND t.bot_id=m.bot_id
         LEFT JOIN by_input i ON i.bot_id=m.bot_id AND i.source=m.source_key
         LEFT JOIN assistant_conversations a ON a.bot_id=m.bot_id AND m.task_id IS NULL")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let Some(conv) = r.get::<_, Option<String>>(1)? else {
            continue;
        };
        let scope = result.entry((r.get(0)?, conv)).or_default();
        let id: String = r.get(2)?;
        let text: String = r.get(4)?;
        let hidden = r.get::<_, bool>(5)?
            || matches!(text.as_str(), "[已遗忘]" | "[已替换]")
            || r.get::<_, Option<String>>(6)?
                .is_some_and(|t| forgotten.contains(&t));
        if hidden {
            scope.dirty = true;
        }
        if matches!(r.get::<_, String>(3)?.as_str(), "user" | "peer") {
            scope
                .notices
                .entry(hash(&text))
                .and_modify(|id| *id = None)
                .or_insert(Some((id, hidden)));
        }
    }
    Ok(result)
}

fn user_text(e: &Value) -> Option<String> {
    let body = &e["message"]["content"];
    if let Some(s) = body.as_str() {
        return Some(s.to_owned());
    }
    body.as_array()?
        .iter()
        .map(|p| {
            if p["type"] == "text" {
                p["text"].as_str()
            } else {
                None
            }
        })
        .collect()
}

fn user(e: &Value) -> bool {
    e["type"] == "message" && e["message"]["role"] == "user"
}

fn inspect(entries: &[Value], scope: &Evidence, out: &mut Counts) {
    let mut frequencies = HashMap::new();
    let mut reserved = HashSet::new();
    for e in entries {
        if user(e)
            && let Some(s) = user_text(e)
        {
            *frequencies.entry(hash(&s)).or_insert(0usize) += 1;
        }
        if e["customType"] == "nex.history"
            && let Some(body) = e["content"].as_str()
            && let Ok(data) = serde_json::from_str::<Value>(body)
            && let Some(id) = data["ref"]
                .as_str()
                .and_then(|v| v.strip_prefix("message:"))
        {
            reserved.insert(id.to_owned());
        }
    }
    out.total_entries += entries.len() as u64;
    let mut unmatched = false;
    let mut erased = false;
    for e in entries {
        if user(e) {
            out.user_msg_total += 1;
            let matched = user_text(e)
                .map(|s| hash(&s))
                .filter(|h| frequencies.get(h) == Some(&1))
                .and_then(|h| scope.notices.get(&h)?.as_ref())
                .filter(|(id, _)| !reserved.contains(id));
            let hidden = match matched {
                Some((_, hidden)) => *hidden,
                None => {
                    out.user_msg_unmatched += 1;
                    unmatched = true;
                    scope.dirty
                }
            };
            erased |= hidden;
            out.user_msg_hidden_on_import += u64::from(hidden);
        } else if e["type"] == "custom_message" {
            match e["customType"].as_str() {
                Some("nex.input") => out.nex_input += 1,
                Some("nex.history") => out.nex_history += 1,
                _ => {}
            }
        } else if e["type"] == "compaction" {
            out.compactions_total += 1;
            out.compactions_at_risk_on_first_delete += u64::from(unmatched);
            out.compactions_dropped_on_import += u64::from(erased);
        }
    }
}

fn estimate(core: &Path, runtime: &Path) -> Result<Counts> {
    let mut db = open(core)?;
    let rt = open(runtime)?;
    let Sources {
        groups,
        cleanup,
        forgotten,
        ..
    } = Sources::read(&mut db)?;
    let mut evidence = evidence(&db, &forgotten)?;
    let mut stats = Counts::default();
    let mut stmt=db.prepare("WITH known(id) AS (
         SELECT conversation_id FROM agent_topics UNION SELECT conversation_id FROM assistant_conversations
         UNION SELECT conversation_id FROM agent_messages WHERE conversation_id IS NOT NULL
         UNION SELECT t.conversation_id FROM tasks t JOIN agent_task_links l ON l.task_id=t.id)
       SELECT r.id,r.bot_id,r.conversation_id,c.id IS NULL OR b.id IS NULL,
          c.status='deleted' OR b.status='deleted' OR root.status IS 'deleted',k.id IS NOT NULL
       FROM runtime_sessions r LEFT JOIN conversations c ON c.id=r.conversation_id AND c.bot_id=r.bot_id
       LEFT JOIN bots b ON b.id=r.bot_id LEFT JOIN agent_topic_children ch ON ch.conversation_id=c.id
       LEFT JOIN conversations root ON root.id=ch.root_conversation_id LEFT JOIN known k ON k.id=c.id
       WHERE r.status='active'")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        stats.sessions_total += 1;
        if row.get(3)? {
            stats.skipped += 1;
            continue;
        }
        stats.sessions += 1;
        let (runtime, bot, conv): (String, String, String) =
            (row.get(0)?, row.get(1)?, row.get(2)?);
        let pending = cleanup.contains(&runtime);
        let scope = groups.scope(&conv, row.get(5)?, pending, row.get(4)?);
        stats.removed += u64::from(scope.removed);
        stats.uncertain += u64::from(scope.uncertain);
        stats.group_withdrawal_rebuilds +=
            u64::from(scope.withdrawals && !scope.uncertain && !scope.removed);
        if scope.removed || scope.uncertain || pending || scope.withdrawals {
            let (summary, handover) = discarded_counts(&rt, &runtime)?;
            stats.compactions_total += summary + handover;
            stats.compactions_dropped_on_import += summary + handover;
            continue;
        }
        let facts = evidence.remove(&(bot, conv)).unwrap_or_default();
        stats.dirty_sessions += u64::from(facts.dirty);
        inspect(&projection(&rt, &runtime)?, &facts, &mut stats);
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_only_counts_both_projection_formats_and_never_emits_rows() {
        let dir = std::env::temp_dir().join(format!("estimate-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let core = dir.join("core.db");
        let runtime = dir.join("runtime.db");
        {
            let db = Connection::open(&core).unwrap();
            db.execute_batch(include_str!("../../../../../../fixtures/D07/chat.sql"))
                .unwrap();
            db.execute_batch(include_str!("../../../../../../fixtures/D08/legacy.sql"))
                .unwrap();
            db.execute_batch("INSERT INTO assistant_conversations VALUES('b','c');
                UPDATE agent_messages SET conversation_id=NULL,task_id=NULL,source_key='forward:q',content='SECRET' WHERE id='x';
                UPDATE agent_messages SET deleted_at=12 WHERE id='a';
                INSERT INTO runtime_sessions VALUES('orphan','personal','fixture','missing','b','orphan','1','1','active',100,1);
                INSERT INTO conversations VALUES('g','personal','fixture','b','g','open',NULL,1,100,1);
                INSERT INTO runtime_sessions VALUES('group','personal','fixture','g','b','group','1','1','active',100,1);
                CREATE TABLE group_conversations(conversation_id,group_id);
                INSERT INTO group_conversations VALUES('g','group1');
                CREATE TABLE group_messages(group_id,deleted_at);
                INSERT INTO group_messages VALUES('group1',9);").unwrap();
            let rt = Connection::open(&runtime).unwrap();
            rt.execute_batch(r#"CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
                CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));
                INSERT INTO projections VALUES('group','[{"type":"compaction","summary":"SECRET"}]');
                INSERT INTO projections VALUES('r','[{"type":"message","message":{"role":"user","content":[{"type":"text","text":"SECRET"}]}},
                  {"type":"message","message":{"role":"user","content":"missing"}},
                  {"type":"custom_message","customType":"nex.input"},{"type":"custom_message","customType":"nex.history"},
                  {"type":"compaction","summary":"SECRET"}]');"#).unwrap();
        }
        let read = || {
            (
                std::fs::read(&core).unwrap(),
                std::fs::read(&runtime).unwrap(),
            )
        };
        let before = read();
        let stats = estimate(&core, &runtime).unwrap();
        assert_eq!(
            (
                stats.sessions_total,
                stats.sessions,
                stats.skipped,
                stats.dirty_sessions
            ),
            (3, 2, 1, 1)
        );
        assert_eq!(
            (
                stats.user_msg_total,
                stats.user_msg_unmatched,
                stats.user_msg_hidden_on_import
            ),
            (2, 1, 1)
        );
        assert_eq!(
            (
                stats.nex_input,
                stats.nex_history,
                stats.group_withdrawal_rebuilds
            ),
            (1, 1, 1)
        );
        assert_eq!(
            (
                stats.compactions_total,
                stats.compactions_dropped_on_import,
                stats.compactions_at_risk_on_first_delete
            ),
            (2, 2, 1)
        );
        assert!(
            json!(stats)
                .as_object()
                .unwrap()
                .values()
                .all(Value::is_u64)
        );
        let command = crate::commands()
            .find(|cmd| cmd.name == ESTIMATE.name)
            .unwrap();
        assert_eq!(
            (command.run)(&[core.clone().into(), runtime.clone().into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(read(), before);
        assert!(
            open(&core)
                .unwrap()
                .execute("DELETE FROM agent_messages", [])
                .is_err()
        );
        Connection::open(&runtime).unwrap().execute_batch(r#"INSERT INTO projection_entries VALUES('r',0,'root','{"type":"session","id":"root"}');"#).unwrap();
        assert_eq!(estimate(&core, &runtime).unwrap().total_entries, 1);
        assert!(estimate(&core, &dir.join("missing")).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_file(core).unwrap();
        std::fs::remove_file(runtime).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
