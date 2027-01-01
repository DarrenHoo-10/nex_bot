use crate::import::{Column, Disposition, Error, Kind, Mapping, Value};
mod snapshot;
pub use snapshot::{MemoryPreparation, prepare_memory_snapshot};

/// Use only with a snapshot prepared by prepare_memory_snapshot. The generic
/// mapping filter can inspect one row, never its owner, journal or evidence.
pub const TABLES: &[Mapping] = &[
    Mapping {
        ignored: &["storage_key"],
        ..Mapping::copy(
            "memory_documents",
            "app.memory_documents",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("workspace_id", Kind::Text),
                Column::new("owner_user_id", Kind::Text),
                Column::new("scope", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("bot_id", Kind::Text)
                },
                Column::new("title", Kind::Text),
                Column::derived("storage_key", Kind::Text, |row| {
                    match row.get("status")? {
                        Value::Text(status) if status == "deleted" => {
                            Ok(Value::Text(String::new()))
                        }
                        _ => Ok(row.get("storage_key")?.clone()),
                    }
                }),
                Column::new("content_hash", Kind::Text),
                Column::new("source_json", Kind::Text),
                Column::new("status", Kind::Text),
                Column::new("created_at", Kind::Integer),
                Column::new("updated_at", Kind::Integer),
                Column::new("version", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("book_id", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("page_slug", Kind::Text)
                },
                Column::new("page_order", Kind::Integer),
                Column::new("summary", Kind::Text),
                Column::new("access_level", Kind::Text),
                Column::legacy_seq(),
            ],
        )
    },
    Mapping::copy(
        "assistant_core_memory",
        "app.assistant_core_memory",
        &["scope", "bot_id"],
        &[
            Column::new("scope", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("content", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "assistant_memories",
        "app.assistant_memories",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("kind", Kind::Text),
            Column::new("title", Kind::Text),
            Column::new("content", Kind::Text),
            Column::new("refs_json", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("status", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("asserted_by", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("about", Kind::Text)
            },
            Column::new("sensitivity", Kind::Text),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "assistant_memory_imports",
        "app.assistant_memory_imports",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("from_seq", Kind::Integer),
            Column::new("to_seq", Kind::Integer),
            Column::new("offset", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "assistant_memory_migrations",
        "app.assistant_memory_migrations",
        &["bot_id", "name"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("name", Kind::Text),
            Column::new("state", Kind::Text),
            Column::new("snapshot_rowid", Kind::Integer),
            Column::new("triaged_rowid", Kind::Integer),
            Column::new("retired", Kind::Integer),
            Column::new("started_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("completed_at", Kind::Integer)
            },
        ],
    ),
    Mapping::omit("assistant_memory_search", Disposition::Rebuild),
    Mapping::omit("assistant_memory_search_data", Disposition::Rebuild),
    Mapping::omit("assistant_memory_search_idx", Disposition::Rebuild),
    Mapping::omit("assistant_memory_search_content", Disposition::Rebuild),
    Mapping::omit("assistant_memory_search_docsize", Disposition::Rebuild),
    Mapping::omit("assistant_memory_search_config", Disposition::Rebuild),
    Mapping {
        ignored: &["enabled"],
        ..Mapping::copy(
            "assistant_memory_settings",
            "app.assistant_memory_settings",
            &["bot_id"],
            &[
                Column::new("bot_id", Kind::Text),
                Column::new("model", Kind::Text),
                Column::new("daily_budget", Kind::Integer),
                Column::new("cursor_seq", Kind::Integer),
                Column::new("cursor_offset", Kind::Integer),
                Column::new("version", Kind::Integer),
                Column::new("updated_at", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("last_success", Kind::Integer)
                },
                Column {
                    nullable: true,
                    ..Column::new("last_error", Kind::Text)
                },
                Column::new("next_attempt", Kind::Integer),
                Column::new("consolidated_at", Kind::Integer),
                Column::new("profile_at", Kind::Integer),
                Column::new("episode_cursor", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "assistant_memory_steps",
        "app.assistant_memory_steps",
        &["bot_id", "step"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("step", Kind::Text),
            Column::new("failures", Kind::Integer),
            Column::new("next_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("error", Kind::Text)
            },
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "assistant_memory_uses",
        "app.assistant_memory_uses",
        &["task_id", "message_id"],
        &[
            Column::new("task_id", Kind::Text),
            Column::new("message_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "assistant_memory_versions",
        "app.assistant_memory_versions",
        &["id", "version"],
        &[
            Column::new("id", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("content", Kind::Text),
            Column::new("refs_json", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "assistant_topic_evidence",
        "app.assistant_topic_evidence",
        &["topic_id", "memory_id"],
        &[
            Column::new("topic_id", Kind::Text),
            Column::new("memory_id", Kind::Text),
            Column::new("added_at", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "assistant_topic_member_scan",
        "app.assistant_topic_member_scan",
        &["bot_id", "kind", "ref_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("kind", Kind::Text),
            Column::new("ref_id", Kind::Text),
            Column::new("scanned_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "assistant_topic_members",
        "app.assistant_topic_members",
        &["topic_id", "kind", "ref_id"],
        &[
            Column::new("topic_id", Kind::Text),
            Column::new("kind", Kind::Text),
            Column::new("ref_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("placed_by", Kind::Text),
            Column::new("added_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "assistant_topic_moves",
        "app.assistant_topic_moves",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("topic_id", Kind::Text),
            Column::new("action", Kind::Text),
            Column::new("before_json", Kind::Text),
            Column::new("after_json", Kind::Text),
            Column::new("actor", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("reverted_by", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "assistant_topic_organize",
        "app.assistant_topic_organize",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("checked_at", Kind::Integer),
            Column::new("rejected_json", Kind::Text),
        ],
    ),
    Mapping::copy(
        "assistant_topic_state",
        "app.assistant_topic_state",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("core_patched_at", Kind::Integer),
            Column::new("facts_since_patch", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "assistant_topics",
        "app.assistant_topics",
        &["topic_id"],
        &[
            Column::new("topic_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("summary", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("indexed_title", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("indexed_summary", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("indexed_at", Kind::Integer)
            },
            Column::new("owner", Kind::Text),
            Column::new("role", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("parent_id", Kind::Text)
            },
            Column::new("anchor", Kind::Text),
            Column::new("aliases_json", Kind::Text),
            Column::new("placed_by", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("split_from", Kind::Text)
            },
            Column::new("overview_stale", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("overview_at", Kind::Integer)
            },
            Column {
                nullable: true,
                ..Column::new("special", Kind::Text)
            },
            Column::new("resident", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("maintainer", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("resident_at", Kind::Integer)
            },
            Column::new("sensitivity", Kind::Text),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "assistant_working_notes",
        "app.assistant_working_notes",
        &["bot_id"],
        &[
            Column::new("bot_id", Kind::Text),
            Column::new("content", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "cli_memory_state",
        "app.cli_memory_state",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("covered_until", Kind::Integer),
            Column::new("covered_turn", Kind::Text),
            Column::new("failures", Kind::Integer),
            Column::new("next_at", Kind::Integer),
        ],
    ),
    Mapping::omit("conversation_episode_search", Disposition::Rebuild),
    Mapping::omit("conversation_episode_search_data", Disposition::Rebuild),
    Mapping::omit("conversation_episode_search_idx", Disposition::Rebuild),
    Mapping::omit("conversation_episode_search_content", Disposition::Rebuild),
    Mapping::omit("conversation_episode_search_docsize", Disposition::Rebuild),
    Mapping::omit("conversation_episode_search_config", Disposition::Rebuild),
    Mapping::copy(
        "conversation_episodes",
        "app.conversation_episodes",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("conversation_id", Kind::Text),
            Column::new("first_entry", Kind::Text),
            Column::new("last_entry", Kind::Text),
            Column::new("started_at", Kind::Integer),
            Column::new("ended_at", Kind::Integer),
            Column::new("title", Kind::Text),
            Column::new("summary", Kind::Text),
            Column::new("open_items", Kind::Text),
            Column::new("refs_json", Kind::Text),
            Column::new("tokens", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("brief", Kind::Text),
            Column::new("detail_json", Kind::Text),
            Column::legacy_seq(),
        ],
    ),
    Mapping::copy(
        "conversation_topic_marks",
        "app.conversation_topic_marks",
        &["conversation_id"],
        &[
            Column::new("conversation_id", Kind::Text),
            Column::new("input_seq", Kind::Integer),
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "core_memory_receipts",
        "app.core_memory_receipts",
        &["tool_call_id"],
        &[
            Column::new("tool_call_id", Kind::Text),
            Column::new("scope", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("expected_version", Kind::Integer),
            Column::new("committed_version", Kind::Integer),
            Column::new("result_json", Kind::Text),
            Column::new("committed_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "memory_alerts",
        "app.memory_alerts",
        &["key"],
        &[
            Column::new("key", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("todo_id", Kind::Text)
            },
            Column::new("raised_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("cleared_at", Kind::Integer)
            },
        ],
    ),
    Mapping::copy(
        "memory_content",
        "app.memory_content",
        &["document_id"],
        &[
            Column::new("document_id", Kind::Text),
            Column::new("content", Kind::Text),
        ],
    ),
    Mapping::copy(
        "memory_document_versions",
        "app.memory_document_versions",
        &["document_id", "version"],
        &[
            Column::new("document_id", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("content", Kind::Text),
            Column::new("title", Kind::Text),
            Column::new("content_hash", Kind::Text),
        ],
    ),
    Mapping {
        // Also fail closed for callers using these mappings without
        // the workspace-wide journal preflight.
        validate: |row| match (row.get("status")?, row.get("completed_at")?) {
            (Value::Text(status), Value::Integer(_)) if status == "completed" => Ok(()),
            _ => Err(Error::Integrity),
        },
        ..Mapping::copy(
            "memory_forget_rules",
            "app.memory_forget_rules",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("selector_hash", Kind::Text),
                Column::new("plan_json", Kind::Text),
                Column::new("status", Kind::Text),
                Column::new("created_at", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("completed_at", Kind::Integer)
                },
            ],
        )
    },
    Mapping::copy(
        "memory_forgotten_tasks",
        "app.memory_forgotten_tasks",
        &["task_id"],
        &[Column::new("task_id", Kind::Text)],
    ),
    Mapping::copy(
        "memory_privacy_maintenance",
        "app.memory_privacy_maintenance",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("active", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "memory_retrieval_settings",
        "app.memory_retrieval_settings",
        &["kind"],
        &[
            Column::new("kind", Kind::Text),
            Column::new("enabled", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("format", Kind::Text)
            },
            Column::new("base_url", Kind::Text),
            Column::new("model", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("dimensions", Kind::Integer)
            },
            Column::new("version", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::omit("memory_search", Disposition::Rebuild),
    Mapping::omit("memory_search_data", Disposition::Rebuild),
    Mapping::omit("memory_search_idx", Disposition::Rebuild),
    Mapping::omit("memory_search_content", Disposition::Rebuild),
    Mapping::omit("memory_search_docsize", Disposition::Rebuild),
    Mapping::omit("memory_search_config", Disposition::Rebuild),
    Mapping::copy(
        "memory_task_dependencies",
        "app.memory_task_dependencies",
        &["task_id", "parent_task_id"],
        &[
            Column::new("task_id", Kind::Text),
            Column::new("parent_task_id", Kind::Text),
        ],
    ),
    Mapping {
        validate: |row| match (row.get("dims")?, row.get("vector")?) {
            (Value::Integer(n), Value::Blob(b))
                if *n > 0
                    && usize::try_from(*n).ok().and_then(|d| d.checked_mul(4)) == Some(b.len())
                    && b.as_chunks::<4>()
                        .0
                        .iter()
                        .all(|v| f32::from_le_bytes(*v).is_finite())
                    && b.as_chunks::<4>()
                        .0
                        .iter()
                        .any(|v| f32::from_le_bytes(*v) != 0.) =>
            {
                Ok(())
            }
            _ => Err(Error::Invalid),
        },
        ..Mapping::copy(
            "memory_vectors",
            "app.memory_vectors",
            &["kind", "ref_id"],
            &[
                Column::new("kind", Kind::Text),
                Column::new("ref_id", Kind::Text),
                Column::new("model", Kind::Text),
                Column::new("dims", Kind::Integer),
                Column::new("vector", Kind::Bytes),
                Column::new("content_hash", Kind::Text),
                Column::new("updated_at", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "memory_write_receipts",
        "app.memory_write_receipts",
        &["tool_call_id"],
        &[
            Column::new("tool_call_id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("target_kind", Kind::Text),
            Column::new("memory_document_id", Kind::Text),
            Column::new("expected_version", Kind::Integer),
            Column::new("committed_version", Kind::Integer),
            Column::new("content_hash", Kind::Text),
            Column::new("storage_key", Kind::Text),
            Column::new("result_hash", Kind::Text),
            Column::new("committed_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "resident_shortened",
        "app.resident_shortened",
        &["topic_id", "bot_id"],
        &[
            Column::new("topic_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("since", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "task_recall",
        "app.task_recall",
        &["task_id"],
        &[
            Column::new("task_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column::new("input_seq", Kind::Integer),
            Column::new("status", Kind::Text),
            Column::new("block", Kind::Text),
            Column::new("tokens", Kind::Integer),
            Column::new("refs_json", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("topic_ids", Kind::Text),
            Column::new("hints_json", Kind::Text),
        ],
    ),
    Mapping::copy(
        "topic_delegations",
        "app.topic_delegations",
        &["task_id", "topic_id"],
        &[
            Column::new("task_id", Kind::Text),
            Column::new("topic_id", Kind::Text),
            Column::new("target_bot_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("call_id", Kind::Text)
            },
            Column::new("created_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "topic_pairs_judged",
        "app.topic_pairs_judged",
        &["a", "b"],
        &[
            Column::new("a", Kind::Text),
            Column::new("b", Kind::Text),
            Column::new("verdict", Kind::Text),
            Column::new("judged_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "user_topic_access",
        "app.user_topic_access",
        &["topic_id", "principal"],
        &[
            Column::new("topic_id", Kind::Text),
            Column::new("principal", Kind::Text),
            Column::new("role", Kind::Text),
            Column::new("granted_by_bot", Kind::Text),
            Column::new("task_id", Kind::Text),
            Column::new("quote", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "user_topic_indexed",
        "app.user_topic_indexed",
        &["topic_id", "bot_id"],
        &[
            Column::new("topic_id", Kind::Text),
            Column::new("bot_id", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("title", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("summary", Kind::Text)
            },
            Column::new("indexed_at", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "workspace_memories",
        "app.workspace_memories",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("scope", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("project_key", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("bot_id", Kind::Text)
            },
            Column::new("kind", Kind::Text),
            Column::new("title", Kind::Text),
            Column::new("content", Kind::Text),
            Column::new("tags_json", Kind::Text),
            Column::new("source_kind", Kind::Text),
            Column::new("source_ref", Kind::Text),
            Column::new("sensitivity", Kind::Text),
            Column::new("status", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("superseded_by", Kind::Text)
            },
            Column::new("version", Kind::Integer),
            Column::new("content_hash", Kind::Text),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping::omit("workspace_memory_search", Disposition::Rebuild),
    Mapping::omit("workspace_memory_search_data", Disposition::Rebuild),
    Mapping::omit("workspace_memory_search_idx", Disposition::Rebuild),
    Mapping::omit("workspace_memory_search_content", Disposition::Rebuild),
    Mapping::omit("workspace_memory_search_docsize", Disposition::Rebuild),
    Mapping::omit("workspace_memory_search_config", Disposition::Rebuild),
    Mapping::copy(
        "workspace_memory_settings",
        "app.workspace_memory_settings",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("enabled", Kind::Integer),
            Column::new("version", Kind::Integer),
            Column::new("model", Kind::Text),
            Column::new("fallback_model", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("model_connection_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("fallback_connection_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("organizer_bot_id", Kind::Text)
            },
        ],
    ),
    Mapping::copy(
        "workspace_memory_versions",
        "app.workspace_memory_versions",
        &["memory_id", "version"],
        &[
            Column::new("memory_id", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("title", Kind::Text),
            Column::new("content", Kind::Text),
            Column::new("tags_json", Kind::Text),
            Column::new("content_hash", Kind::Text),
            Column::new("actor", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Snapshot};
    use core_store::postgres::fixture::isolated;

    #[tokio::test]
    async fn memory_import_resume() {
        isolated(|db|async move{
    let dir=std::env::temp_dir().join(format!("test_memory_{}",uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let path=dir.join("core.db");
    {
      let c=rusqlite::Connection::open_in_memory().unwrap();
      c.execute_batch(include_str!("../../../../../fixtures/D27/legacy.sql")).unwrap();
      c.execute_batch(r#"INSERT INTO memory_forget_rules VALUES('f','digest','{"documents":["d"],"messages":[],"tasks":[],"bots":[],"selectorHash":"digest","revision":"r"}','completed',1,2);
         INSERT INTO memory_forgotten_tasks VALUES('task');
         INSERT INTO memory_vectors VALUES('memory','m','test',1,x'0000803f','hash',0);
         INSERT INTO memory_search VALUES('d','old','body');
         INSERT INTO memory_documents VALUES('d','personal','local-owner','workspace',NULL,'old','key',printf('%064d',0),'{}','active',1,1,1,NULL,NULL,0,'','L3');
         INSERT INTO memory_content VALUES('d','body');
         INSERT INTO memory_vectors VALUES('document','d','test',1,x'0000803f','blocked',0);
         INSERT INTO memory_documents VALUES('kept','personal','local-owner','workspace',NULL,'keep','k2',printf('%064d',0),'{}','active',1,1,1,NULL,NULL,0,'','L3');
         INSERT INTO memory_content VALUES('kept','unchanged');
         INSERT INTO memory_vectors VALUES('document','kept','test',1,x'0000803f','kept',0);
         INSERT INTO workspace_memory_settings VALUES(1,1,0,'','',NULL,NULL,NULL);"#).unwrap();
      let mut staging=rusqlite::Connection::open(&path).unwrap();
      let prep=prepare_memory_snapshot(&c,&mut staging,&[]).unwrap();
      assert_eq!((prep.documents,prep.vectors),(1,2));
      let original:String=c.query_row("SELECT content FROM memory_content WHERE document_id='d'",[],|r|r.get(0)).unwrap();
      assert_eq!(original,"body");
    }
    let secrets = crate::import::Secrets::from_root(&[27;32],None).unwrap();
    let cipher = core_domain::legacy_crypto::WorkspaceCipher::from_root(&[27;32],None).unwrap();
    let journal = dir.join("forget-journal.json");
    std::fs::write(&journal,cipher.encrypt_json(&serde_json::json!([{"id":"f","plan":{
        "documents":["d"],"messages":[],"tasks":[],"bots":[],"selectorHash":"digest","revision":"r"
    }}])).unwrap()).unwrap();
    db.phase("IMPORTING").await;
    let plan=Plan{wid:db.wid,version:"memory.2",chunk_size:1,secrets:Some(&secrets),seal:false};
    for _ in 0..2{
       let result=plan.run(&db.import,&[Snapshot{path:&path,tables:TABLES}],|_|true).await.unwrap();
       assert_eq!(result.checked,8);
       let rule:(String,i64)=sqlx::query_as("SELECT status,completed_at FROM app.memory_forget_rules WHERE wid=$1 AND id='f'")
           .bind(db.wid).fetch_one(&db.admin).await.unwrap();
       assert_eq!(rule,("completed".into(),2));
       let keys:Vec<String>=sqlx::query_scalar("SELECT storage_key FROM app.memory_documents WHERE wid=$1 ORDER BY id")
            .bind(db.wid).fetch_all(&db.admin).await.unwrap();
       assert_eq!(keys,["","k2"]);
       let rows:Vec<(String,String,Option<Vec<u8>>)>=sqlx::query_as("SELECT c.document_id,c.content,v.vector FROM app.memory_content c LEFT JOIN app.memory_vectors v ON v.wid=c.wid AND v.kind='document' AND v.ref_id=c.document_id WHERE c.wid=$1 ORDER BY c.document_id")
          .bind(db.wid).fetch_all(&db.admin).await.unwrap();
       assert_eq!(rows,vec![("d".into(),String::new(),None),("kept".into(),"unchanged".into(),Some(1f32.to_le_bytes().to_vec()))]);
    }
    std::fs::remove_file(journal).unwrap();
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
   }).await;
    }

    #[tokio::test]
    async fn memory_import_rejects_unfinished_forget() {
        for state in ["pending", "cleaning"] {
            isolated(move |db| async move {
                let dir=std::env::temp_dir().join(format!("test_memory_{}",uuid::Uuid::new_v4()));
                std::fs::create_dir(&dir).unwrap();
                let path=dir.join("core.db");
                {
                    let source=rusqlite::Connection::open_in_memory().unwrap();
                    source.execute_batch(include_str!("../../../../../fixtures/D27/legacy.sql")).unwrap();
                    source.execute(r#"INSERT INTO memory_forget_rules VALUES('f','digest','{"documents":[],"messages":[],"tasks":[],"bots":[],"selectorHash":"digest","revision":"r"}',?,1,NULL)"#,[state]).unwrap();
                    let mut staging=rusqlite::Connection::open(&path).unwrap();
                    prepare_memory_snapshot(&source,&mut staging,&[]).unwrap();
                }
                db.phase("IMPORTING").await;
                let plan=Plan{wid:db.wid,version:"memory.2",chunk_size:1,secrets:None,seal:false};
                let result=plan.run(&db.import,&[Snapshot{path:&path,tables:TABLES}],|_|true).await;
                assert!(matches!(result,Err(Error::Integrity)),"{state}");
                let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.memory_forget_rules WHERE wid=$1")
                    .bind(db.wid).fetch_one(&db.admin).await.unwrap();
                assert_eq!(count,0);
                std::fs::remove_file(path).unwrap();
                std::fs::remove_dir(dir).unwrap();
            }).await;
        }
    }
}
