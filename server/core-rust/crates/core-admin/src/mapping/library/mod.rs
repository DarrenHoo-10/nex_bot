use crate::import::{Column, Disposition, Error, Kind, Mapping, Result, RowView, Value};

fn vector(row: RowView<'_>) -> Result<()> {
    let (Value::Integer(dims), Value::Blob(bytes)) = (row.get("dims")?, row.get("vector")?) else {
        return Err(Error::Invalid);
    };
    if *dims <= 0 || dims.checked_mul(4) != Some(bytes.len() as i64) {
        return Err(Error::Invalid);
    }
    let mut norm = 0.0;
    for chunk in bytes.as_chunks::<4>().0 {
        let x = f32::from_le_bytes(*chunk) as f64;
        norm += x * x;
    }
    if norm.is_finite() && norm > 0.0 {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

pub const TABLES: &[Mapping] = &[
    Mapping::copy(
        "kb_books",
        "app.kb_books",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("slug", Kind::Text),
            Column::new("title", Kind::Text),
            Column::new("description", Kind::Text),
            Column::new("scope", Kind::Text),
            Column {
                nullable: true,
                ..Column::new("bot_id", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("cover", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("index_document_id", Kind::Text)
            },
            Column::new("status", Kind::Text),
            Column::new("version", Kind::Integer),
            Column::new("created_at", Kind::Integer),
            Column::new("updated_at", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("project_key", Kind::Text)
            },
        ],
    ),
    Mapping::copy(
        "kb_links",
        "app.kb_links",
        &["from_document_id", "to_document_id", "kind"],
        &[
            Column::new("from_document_id", Kind::Text),
            Column::new("to_document_id", Kind::Text),
            Column::new("book_id", Kind::Text),
            Column::new("link_text", Kind::Text),
            Column::new("kind", Kind::Text),
        ],
    ),
    Mapping::copy(
        "library_settings",
        "app.library_settings",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("initialized", Kind::Boolean),
            Column::new("compose_enabled", Kind::Boolean),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "library_reading",
        "app.library_reading",
        &["chapter_id"],
        &[
            Column::new("chapter_id", Kind::Text),
            Column::new("book_id", Kind::Text),
            Column::new("saved", Kind::Boolean),
            Column {
                nullable: true,
                ..Column::new("seen_revision", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("seen_blocks", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("position_block", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("position_offset", Kind::Real)
            },
            Column {
                nullable: true,
                ..Column::new("opened_at", Kind::Integer)
            },
        ],
    ),
    Mapping {
        defaults: &["ticket"],
        ..Mapping::copy(
            "library_drafts",
            "app.library_drafts",
            &["chapter_id"],
            &[
                Column::new("chapter_id", Kind::Text),
                Column::new("fingerprint", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("ciphertext", Kind::Ciphertext)
                },
                Column::new("failures", Kind::Integer),
                Column::new("next_at", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "library_inputs",
        "app.library_inputs",
        &["source", "chapter_id"],
        &[
            Column::new("source", Kind::Text),
            Column::new("chapter_id", Kind::Text),
        ],
    ),
    Mapping::copy(
        "document_chunks",
        "app.document_chunks",
        &["document_id", "chunk_index"],
        &[
            Column::new("document_id", Kind::Text),
            Column::new("chunk_index", Kind::Integer),
            Column::new("heading_path", Kind::Text),
            Column::new("start_line", Kind::Integer),
            Column::new("end_line", Kind::Integer),
            Column::new("content", Kind::Text),
            Column::new("content_hash", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping {
        validate: vector,
        ..Mapping::copy(
            "document_chunk_vectors",
            "app.document_chunk_vectors",
            &["document_id", "chunk_index", "line_index", "model"],
            &[
                Column::new("document_id", Kind::Text),
                Column::new("chunk_index", Kind::Integer),
                Column::new("line_index", Kind::Integer),
                Column::new("model", Kind::Text),
                Column::new("dims", Kind::Integer),
                Column::new("vector", Kind::Bytes),
                Column::new("line_hash", Kind::Text),
                Column::new("updated_at", Kind::Integer),
            ],
        )
    },
    Mapping::copy(
        "matter_pages",
        "app.matter_pages",
        &["document_id"],
        &[
            Column::new("document_id", Kind::Text),
            Column::new("project_key", Kind::Text),
            Column::new("aliases_json", Kind::Text),
            Column::new("open", Kind::Text),
            Column::new("ongoing", Kind::Boolean),
            Column::new("concluded_at", Kind::Integer),
            Column::new("turns_json", Kind::Text),
            Column::new("absorbed_json", Kind::Text),
            Column::new("auto_version", Kind::Integer),
            Column::new("edits_json", Kind::Text),
            Column::new("updated_at", Kind::Integer),
        ],
    ),
    Mapping {
        defaults: &["inflight"],
        ..Mapping::copy(
            "matter_state",
            "app.matter_state",
            &["project_key"],
            &[
                Column::new("project_key", Kind::Text),
                Column::new("covered_until", Kind::Integer),
                Column::new("covered_turn", Kind::Text),
                Column::new("failures", Kind::Integer),
                Column::new("next_at", Kind::Integer),
                Column::new("retry_until", Kind::Integer),
                Column::new("retry_turn", Kind::Text),
                Column {
                    nullable: true,
                    ..Column::new("last_error", Kind::Text)
                },
                Column {
                    nullable: true,
                    ..Column::new("last_success", Kind::Integer)
                },
            ],
        )
    },
    Mapping {
        validate: vector,
        ..Mapping::copy(
            "matter_vectors",
            "app.matter_vectors",
            &["document_id", "piece", "model"],
            &[
                Column::new("document_id", Kind::Text),
                Column::new("piece", Kind::Integer),
                Column::new("model", Kind::Text),
                Column::new("dims", Kind::Integer),
                Column::new("vector", Kind::Bytes),
                Column::new("content_hash", Kind::Text),
            ],
        )
    },
    Mapping::copy(
        "matter_lookups",
        "app.matter_lookups",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("at", Kind::Integer),
            Column::new("session_key", Kind::Text),
            Column::new("project_key", Kind::Text),
            Column::new("kind", Kind::Text),
            Column::new("query", Kind::Ciphertext),
            Column::new("results_json", Kind::Text),
            Column::new("ms", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "matter_aliases",
        "app.matter_aliases",
        &["project_key"],
        &[
            Column::new("project_key", Kind::Text),
            Column::new("target", Kind::Text),
        ],
    ),
    Mapping {
        defaults: &["page_cursor", "inflight"],
        ..Mapping::copy(
            "matter_sorting",
            "app.matter_sorting",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column::new("since", Kind::Integer),
                Column::new("failures", Kind::Integer),
                Column::new("next_at", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("done_at", Kind::Integer)
                },
            ],
        )
    },
    Mapping::omit("document_chunk_search", Disposition::Rebuild),
    Mapping::omit("document_chunk_search_data", Disposition::Rebuild),
    Mapping::omit("document_chunk_search_idx", Disposition::Rebuild),
    Mapping::omit("document_chunk_search_content", Disposition::Rebuild),
    Mapping::omit("document_chunk_search_docsize", Disposition::Rebuild),
    Mapping::omit("document_chunk_search_config", Disposition::Rebuild),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Plan, Secrets, Snapshot};
    use core_domain::legacy_crypto::WorkspaceCipher;
    use core_store::postgres::fixture::{Database, isolated};
    #[tokio::test]
    async fn legacy_library_import_and_resume() {
        async fn run(db: Database) {
            let path = std::env::temp_dir().join(format!("d26-{}.db", uuid::Uuid::new_v4()));
            let key = [37; 32];
            let cipher = WorkspaceCipher::from_root(&key, None).unwrap();
            let encrypted = cipher.encrypt("synthetic").unwrap();
            {
                let source = rusqlite::Connection::open(&path).unwrap();
                source
                    .execute_batch(include_str!("../../../../../fixtures/D26/library.sql"))
                    .unwrap();
                source
                    .execute(
                        "INSERT INTO matter_lookups VALUES('l',1,'s','demo','find',?1,'[]',1)",
                        [&encrypted],
                    )
                    .unwrap();
                source
                    .execute(
                        "INSERT INTO library_drafts VALUES('other','f',?1,0,0)",
                        [&encrypted],
                    )
                    .unwrap();
            }
            db.phase("IMPORTING").await;
            let secrets = Secrets::from_root(&key, None).unwrap();
            let plan = Plan {
                wid: db.wid,
                version: "D26-1",
                chunk_size: 1,
                secrets: Some(&secrets),
                seal: false,
            };
            let files = [Snapshot {
                path: &path,
                tables: TABLES,
            }];
            for _ in 0..2 {
                let report = plan.run(&db.import, &files, |_| true).await.unwrap();
                assert_eq!(report.checked, 15);
                assert_eq!(report.verified_tables, 14);
            }
            let query: String = sqlx::query_scalar("SELECT query FROM app.matter_lookups")
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(query, encrypted);
            std::fs::remove_file(path).unwrap();
        }
        isolated(run).await
    }
}
