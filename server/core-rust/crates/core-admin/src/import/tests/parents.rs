use super::*;
use core_store::postgres::fixture::Database;
use source::Source;

const SOURCE: &str = "
    CREATE TABLE document_chunks(document_id TEXT,chunk_index INTEGER,keep INTEGER,
        PRIMARY KEY(document_id,chunk_index));
    CREATE TABLE vector_models(id TEXT PRIMARY KEY);
    CREATE TABLE document_chunk_vectors(document_id TEXT,chunk_index INTEGER,line_index INTEGER,model TEXT,
        PRIMARY KEY(document_id,chunk_index,line_index,model));
    INSERT INTO document_chunks VALUES('a',1,1),('a',2,0),('a',4,1);
    INSERT INTO vector_models VALUES('m');
    INSERT INTO document_chunk_vectors VALUES('a',1,1,'m'),('a',4,1,'m');";
const ORPHANS: &str = "
    INSERT INTO document_chunk_vectors VALUES
        ('a',1,2,'missing'),('a',2,1,'m'),('a',3,1,'m'),('b',1,1,'m'),('a',4,0,'m');";

const CHUNKS: Mapping = Mapping {
    domain: Some("D26"),
    ignored: &["keep"],
    filter: |r| Ok(r.get("keep")? == &Value::Integer(1)),
    filter_reason: Some("disabled"),
    ..Mapping::copy(
        "document_chunks",
        "app.import_chunks",
        &["document_id", "chunk_index"],
        &[
            Column::new("document_id", Kind::Text),
            Column::new("chunk_index", Kind::Integer),
        ],
    )
};
const MODELS: Mapping = Mapping {
    domain: Some("D26"),
    ..Mapping::copy(
        "vector_models",
        "app.import_models",
        &["id"],
        &[Column::new("id", Kind::Text)],
    )
};
const VECTORS: Mapping = Mapping {
    domain: Some("D26"),
    rebuildable: Some(Rebuildable::Vector(&[
        RequiredParent {
            table: "document_chunks",
            columns: &[
                ("document_id", "document_id"),
                ("chunk_index", "chunk_index"),
            ],
        },
        RequiredParent {
            table: "vector_models",
            columns: &[("model", "id")],
        },
    ])),
    filter_reason: Some("excluded_line"),
    filter: |r| Ok(r.get("line_index")? != &Value::Integer(0)),
    ..Mapping::copy(
        "document_chunk_vectors",
        "app.import_vectors",
        &["document_id", "chunk_index", "line_index", "model"],
        &[
            Column::new("document_id", Kind::Text),
            Column::new("chunk_index", Kind::Integer),
            Column::new("line_index", Kind::Integer),
            Column::new("model", Kind::Text),
        ],
    )
};
const MAPS: &[Mapping] = &[VECTORS, CHUNKS, MODELS];

async fn target(db: &Database) {
    db.phase("IMPORTING").await;
    db.admin.execute(format!("
        CREATE TABLE app.import_chunks(wid uuid,document_id text,chunk_index bigint,
            PRIMARY KEY(wid,document_id,chunk_index));
        CREATE TABLE app.import_models(wid uuid,id text,PRIMARY KEY(wid,id));
        CREATE TABLE app.import_vectors(wid uuid,document_id text,chunk_index bigint,line_index bigint,model text,
            PRIMARY KEY(wid,document_id,chunk_index,line_index,model),
            FOREIGN KEY(wid,document_id,chunk_index) REFERENCES app.import_chunks,
            FOREIGN KEY(wid,model) REFERENCES app.import_models);
        SELECT control.protect('app.import_chunks'), control.guard('app.import_chunks');
        SELECT control.protect('app.import_models'), control.guard('app.import_models');
        SELECT control.protect('app.import_vectors'), control.guard('app.import_vectors');
        {PROVISION}").as_str()).await.unwrap();
}

#[tokio::test]
async fn missing_parents_and_filtered_parents_survive_empty_pages_and_resume() {
    async fn scenario(db: Database) {
        target(&db).await;
        let copy = CopyDb::new(&format!("{SOURCE}{ORPHANS}"));
        let before = source::fingerprint(&copy.0).unwrap();
        let mut plan = plan(db.wid);
        plan.chunk_size = 2;
        let snapshot = Snapshot {
            path: &copy.0,
            tables: MAPS,
        };
        // Page 2 contains only the filtered and the missing chunk. Its key
        // must still advance, and the good row in page 1 is already durable.
        assert!(matches!(
            plan.run(&db.import, &[snapshot], |r| r.mappings[0].scanned < 4)
                .await,
            Err(Error::Interrupted)
        ));
        for seal in [false, true] {
            plan.seal = seal;
            let report = run(&db, &copy, MAPS, &plan).await.unwrap();
            assert_eq!(report.inserted, if seal { 0 } else { 1 });
            assert_eq!((report.checked, report.filtered), (5, 6));
            let vectors = &report.mappings[0];
            assert_eq!(
                (vectors.scanned, vectors.filtered, vectors.missing_parent),
                (7, 5, 4)
            );
            let source = report
                .sources
                .iter()
                .find(|s| s.source == VECTORS.source)
                .unwrap();
            assert_eq!(
                (
                    source.matched_unique_rows,
                    source.dropped_rows,
                    source.missing_parent
                ),
                (2, 5, 4)
            );
            let domain = &report.domains["D26"];
            assert_eq!(
                (
                    domain.source_rows,
                    domain.written_rows,
                    domain.filtered_rows
                ),
                (11, 5, 6)
            );
            assert_eq!(
                domain.filter_reasons,
                BTreeMap::from([("missing_parent", 4), ("disabled", 1), ("excluded_line", 1)])
            );
        }
        let kept: Vec<i64> =
            sqlx::query_scalar("SELECT chunk_index FROM app.import_vectors ORDER BY chunk_index")
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(kept, [1, 4]);
        assert_eq!(source::fingerprint(&copy.0).unwrap(), before);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn complete_parents_do_not_filter_any_vectors() {
    isolated(|db| async move {
        target(&db).await;
        let copy = CopyDb::new(SOURCE);
        let report = run(&db, &copy, MAPS, &plan(db.wid)).await.unwrap();
        assert_eq!(report.mappings[0].filtered, 0);
        assert_eq!(report.mappings[0].missing_parent, 0);
        assert_eq!(
            report.domains["D26"].filter_reasons,
            BTreeMap::from([("disabled", 1)])
        );
        assert_eq!(report.checked, 5);
    })
    .await;
}

#[tokio::test]
async fn missing_parent_without_a_rebuildable_declaration_still_fails() {
    isolated(|db| async move {
        target(&db).await;
        let copy = CopyDb::new(&format!("{SOURCE}{ORPHANS}"));
        let maps = [
            Mapping {
                rebuildable: None,
                ..VECTORS
            },
            CHUNKS,
            MODELS,
        ];
        assert!(matches!(
            run(&db, &copy, &maps, &plan(db.wid)).await,
            Err(Error::Integrity)
        ));
    })
    .await;
}

#[test]
fn parent_rules_are_validated_and_filter_errors_are_not_absence() {
    let copy = CopyDb::new(SOURCE);
    const INVALID: &[&[RequiredParent]] = &[
        &[],
        &[RequiredParent {
            table: "missing",
            columns: &[("model", "id")],
        }],
        &[RequiredParent {
            table: "vector_models",
            columns: &[],
        }],
        &[RequiredParent {
            table: "vector_models",
            columns: &[("typo", "id")],
        }],
        &[RequiredParent {
            table: "vector_models",
            columns: &[("model", "typo")],
        }],
        &[RequiredParent {
            table: "document_chunk_vectors",
            columns: &[("model", "model")],
        }],
    ];
    for &rules in INVALID {
        let invalid = Mapping {
            rebuildable: Some(Rebuildable::Index(rules)),
            ..VECTORS
        };
        assert!(matches!(
            Source::open(&copy.0, &[invalid, CHUNKS, MODELS]),
            Err(Error::Mapping)
        ));
    }
    let broken = Mapping {
        filter: |_| Err(Error::Invalid),
        ..CHUNKS
    };
    let src = Source::open(&copy.0, &[VECTORS, broken, MODELS]).unwrap();
    assert!(src.page(&VECTORS, &[], 10, None).is_err());
}

#[test]
fn ancestor_filter_and_parent_membership_are_bound_to_the_page_hash() {
    let copy = CopyDb::new(SOURCE);
    let src = Source::open(&copy.0, MAPS).unwrap();
    let full = src.page(&VECTORS, &[], 10, None).unwrap();
    let models = Mapping {
        rebuildable: Some(Rebuildable::Index(&[RequiredParent {
            table: "document_chunks",
            columns: &[("id", "document_id")],
        }])),
        ..MODELS
    };
    let changed = Source::open(&copy.0, &[VECTORS, CHUNKS, models]).unwrap();
    let none = changed.page(&VECTORS, &[], 10, None).unwrap();
    assert!(none.rows.is_empty() && none.routes.iter().all(|r| r.missing_parent));
    assert_eq!(full.last, none.last);
    assert_ne!(full.hash, none.hash);
}

#[tokio::test]
async fn a_parent_miss_that_another_projection_accepts_is_only_routed_away() {
    const SECOND: Mapping = Mapping {
        disposition: Disposition::Split,
        target: "app.other_vectors",
        rebuildable: None,
        ..VECTORS
    };
    isolated(|db| async move {
        target(&db).await;
        db.admin.execute(format!("CREATE TABLE app.other_vectors(LIKE app.import_vectors INCLUDING ALL);
            SELECT control.protect('app.other_vectors'),control.guard('app.other_vectors');{PROVISION}").as_str()).await.unwrap();
        let copy = CopyDb::new(&format!("{SOURCE}{ORPHANS}"));
        let maps = [Mapping{disposition:Disposition::Split,..VECTORS},SECOND,CHUNKS,MODELS];
        let report = run(&db,&copy,&maps,&plan(db.wid)).await.unwrap();
        assert_eq!(report.filtered,2); // disabled chunk and excluded line
        let domain = &report.domains["D26"];
        assert_eq!(domain.routing_reasons["missing_parent"],4);
        assert!(!domain.filter_reasons.contains_key("missing_parent"));
        assert_eq!(domain.filter_reasons["no_projection_matched"],1);
    }).await;
}

#[test]
fn large_chunk_lookup_uses_indexed_probes_in_one_read_only_page() {
    let copy = CopyDb::new(&format!("{SOURCE}
        WITH RECURSIVE nums(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM nums WHERE i<10000)
        INSERT INTO document_chunks SELECT 'b',i,1 FROM nums;
        INSERT INTO document_chunk_vectors SELECT 'b',chunk_index,1,'m' FROM document_chunks WHERE document_id='b';"));
    let db = Source::open(&copy.0, MAPS).unwrap();
    let sql =
        &crate::import::parents::prepare(&db.0, MAPS).unwrap()[&(VECTORS.source, VECTORS.target)];
    let details =
        db.0.prepare(&format!(
            "EXPLAIN QUERY PLAN SELECT ({sql}) FROM document_chunk_vectors AS src0"
        ))
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        details.iter().filter(|s| s.contains("SEARCH src1")).count(),
        2,
        "{details:?}"
    );
    assert!(db.0.is_readonly(rusqlite::DatabaseName::Main).unwrap());
    let page = db.page(&VECTORS, &[], 10000, None).unwrap();
    assert_eq!(page.rows.len(), 10000);
    assert!(page.routes.iter().all(|r| r.accepted));
}

#[test]
fn unfiltered_parent_uses_covering_index_and_guardrails_reject_authoritative_tables() {
    const BIG_MODEL_COLS: &[Column] = &[
        Column::new("id", Kind::Text),
        Column::new("payload", Kind::Text),
    ];
    const SECRETS_COLS: &[Column] = &[
        Column::new("id", Kind::Text),
        Column::new("ciphertext", Kind::Ciphertext),
        Column::new("model", Kind::Text),
    ];
    const SEQ_COLS: &[Column] = &[
        Column::new("id", Kind::Integer),
        Column::new("model", Kind::Text),
    ];
    const AUTH_COLS: &[Column] = &[
        Column::new("id", Kind::Text),
        Column::new("model", Kind::Text),
    ];
    const CONTENT_COLS: &[Column] = &[
        Column::new("document_id", Kind::Text),
        Column::new("content", Kind::Text),
        Column::new("model", Kind::Text),
    ];
    const RULE: &[RequiredParent] = &[RequiredParent {
        table: "vector_models",
        columns: &[("model", "id")],
    }];
    let copy = CopyDb::new(&format!(
        "{SOURCE}
        CREATE TABLE big_models(id TEXT PRIMARY KEY, payload TEXT);
        INSERT INTO big_models VALUES('m', printf('%.*c', 4096, 'x'));
        CREATE TABLE secrets(id TEXT PRIMARY KEY, ciphertext TEXT, model TEXT);
        CREATE TABLE tasks(id TEXT PRIMARY KEY, model TEXT);
        CREATE TABLE agent_messages(id TEXT PRIMARY KEY, model TEXT);
        CREATE TABLE memory_content(document_id TEXT PRIMARY KEY, content TEXT, model TEXT);
        CREATE TABLE seq_idx(id INTEGER PRIMARY KEY, model TEXT);
        CREATE TABLE user_preferences(id TEXT PRIMARY KEY, model TEXT);
        CREATE TABLE agent_approval_rules(id TEXT PRIMARY KEY, model TEXT);
        CREATE TABLE removal(id TEXT PRIMARY KEY, model TEXT);
        CREATE TABLE audit_records(id TEXT PRIMARY KEY, model TEXT);
        CREATE TABLE cli_team_runs(id TEXT PRIMARY KEY, model TEXT);
        CREATE TABLE arbitrary_table(id TEXT PRIMARY KEY, model TEXT);
        CREATE TABLE matter_vectors(id TEXT PRIMARY KEY, model TEXT);
        CREATE TABLE memory_vectors(id TEXT PRIMARY KEY, model TEXT);"
    ));
    let big_models = Mapping {
        domain: Some("D26"),
        ..Mapping::copy(
            "big_models",
            "app.import_big_models",
            &["id"],
            BIG_MODEL_COLS,
        )
    };
    let vectors = Mapping {
        rebuildable: Some(Rebuildable::Vector(&[
            RequiredParent {
                table: "document_chunks",
                columns: &[
                    ("document_id", "document_id"),
                    ("chunk_index", "chunk_index"),
                ],
            },
            RequiredParent {
                table: "big_models",
                columns: &[("model", "id")],
            },
        ])),
        ..VECTORS
    };
    let maps = [
        vectors,
        CHUNKS,
        big_models,
        Mapping::omit("vector_models", Disposition::Skip),
        Mapping::omit("secrets", Disposition::Skip),
        Mapping::omit("tasks", Disposition::Skip),
        Mapping::omit("agent_messages", Disposition::Skip),
        Mapping::omit("memory_content", Disposition::Skip),
        Mapping::omit("seq_idx", Disposition::Skip),
        Mapping::omit("user_preferences", Disposition::Skip),
        Mapping::omit("agent_approval_rules", Disposition::Skip),
        Mapping::omit("removal", Disposition::Skip),
        Mapping::omit("audit_records", Disposition::Skip),
        Mapping::omit("cli_team_runs", Disposition::Skip),
        Mapping::omit("arbitrary_table", Disposition::Skip),
        Mapping::omit("matter_vectors", Disposition::Skip),
        Mapping::omit("memory_vectors", Disposition::Skip),
    ];
    let db = Source::open(&copy.0, &maps).unwrap();
    let sql =
        &crate::import::parents::prepare(&db.0, &maps).unwrap()[&(vectors.source, vectors.target)];
    // Unfiltered parent big_models must not invoke import_accept_ UDF and must use COVERING INDEX.
    assert!(
        !sql.contains("import_accept_2"),
        "unfiltered parent should not call UDF: {sql}"
    );
    assert!(
        sql.contains("import_accept_1"),
        "filtered parent should still call UDF: {sql}"
    );
    let plan: Vec<String> =
        db.0.prepare(&format!(
            "EXPLAIN QUERY PLAN SELECT ({sql}) FROM document_chunk_vectors AS src0"
        ))
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|s| s.contains("COVERING INDEX") && s.contains("big_models")),
        "expected COVERING INDEX for unfiltered parent, got: {plan:?}"
    );

    // Guardrails: rebuildable must use a fail-closed allowlist (only verified
    // vector and search-chunk tables), always reject control.*, encrypted columns,
    // sequences, Archive, authoritative leaf tables, and unknown tables.
    let base_omits = [
        Mapping::omit("document_chunks", Disposition::Skip),
        Mapping::omit("document_chunk_vectors", Disposition::Skip),
        Mapping::omit("big_models", Disposition::Skip),
        Mapping::omit("secrets", Disposition::Skip),
        Mapping::omit("tasks", Disposition::Skip),
        Mapping::omit("agent_messages", Disposition::Skip),
        Mapping::omit("memory_content", Disposition::Skip),
        Mapping::omit("seq_idx", Disposition::Skip),
        Mapping::omit("user_preferences", Disposition::Skip),
        Mapping::omit("agent_approval_rules", Disposition::Skip),
        Mapping::omit("removal", Disposition::Skip),
        Mapping::omit("audit_records", Disposition::Skip),
        Mapping::omit("cli_team_runs", Disposition::Skip),
        Mapping::omit("arbitrary_table", Disposition::Skip),
        Mapping::omit("matter_vectors", Disposition::Skip),
        Mapping::omit("memory_vectors", Disposition::Skip),
    ];
    let with_override = |m: Mapping| {
        let mut list = vec![MODELS, m];
        for o in base_omits {
            if o.source != m.source {
                list.push(o);
            }
        }
        list
    };
    let cases = [
        // 1. Encrypted column (even on an allowlisted table name)
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy("secrets", "app.secrets_idx", &["id"], SECRETS_COLS)
        },
        Mapping {
            rebuildable: Some(Rebuildable::Vector(RULE)),
            ..Mapping::copy(
                "memory_vectors",
                "app.memory_vectors",
                &["id"],
                SECRETS_COLS,
            )
        },
        // 2. Sequence column (even on an allowlisted table name)
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            sequence: Some("id"),
            ..Mapping::copy("seq_idx", "app.seq_idx", &["id"], SEQ_COLS)
        },
        Mapping {
            rebuildable: Some(Rebuildable::Vector(RULE)),
            sequence: Some("id"),
            ..Mapping::copy("matter_vectors", "app.matter_vectors", &["id"], SEQ_COLS)
        },
        // 3. Disposition::Archive (even on an allowlisted table name)
        Mapping {
            disposition: Disposition::Archive,
            rebuildable: Some(Rebuildable::Vector(RULE)),
            ..Mapping::copy("matter_vectors", "app.matter_vectors", &["id"], AUTH_COLS)
        },
        // 4. Authoritative tables, previously unblocked leaf tables, and unlisted tables
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy("tasks", "app.tasks", &["id"], AUTH_COLS)
        },
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy("agent_messages", "app.message", &["id"], AUTH_COLS)
        },
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy(
                "memory_content",
                "app.memory_content",
                &["document_id"],
                CONTENT_COLS,
            )
        },
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy(
                "user_preferences",
                "app.user_preferences",
                &["id"],
                AUTH_COLS,
            )
        },
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy(
                "agent_approval_rules",
                "app.agent_approval_rules",
                &["id"],
                AUTH_COLS,
            )
        },
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy("removal", "app.removal", &["id"], AUTH_COLS)
        },
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy("audit_records", "app.audit_records", &["id"], AUTH_COLS)
        },
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy("cli_team_runs", "app.cli_team_runs", &["id"], AUTH_COLS)
        },
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy("arbitrary_table", "app.arbitrary_table", &["id"], AUTH_COLS)
        },
        // 5. control.* targets are always forbidden, even with allowlisted source names
        Mapping {
            rebuildable: Some(Rebuildable::Index(RULE)),
            ..Mapping::copy(
                "user_preferences",
                "control.user_preferences",
                &["id"],
                AUTH_COLS,
            )
        },
        Mapping {
            rebuildable: Some(Rebuildable::Vector(RULE)),
            ..Mapping::copy(
                "memory_vectors",
                "control.memory_vectors",
                &["id"],
                AUTH_COLS,
            )
        },
    ];
    for bad in cases {
        let list = with_override(bad);
        assert!(
            matches!(Source::open(&copy.0, &list), Err(Error::Mapping)),
            "expected Mapping error for rebuildable on {} -> {}",
            bad.source,
            bad.target
        );
    }

    // Production allowlist accepts derived vector and search-chunk tables.
    for good in [
        Mapping {
            rebuildable: Some(Rebuildable::Vector(RULE)),
            ..Mapping::copy("matter_vectors", "app.matter_vectors", &["id"], AUTH_COLS)
        },
        Mapping {
            rebuildable: Some(Rebuildable::Vector(RULE)),
            ..Mapping::copy("memory_vectors", "app.memory_vectors", &["id"], AUTH_COLS)
        },
    ] {
        let list = with_override(good);
        Source::open(&copy.0, &list).unwrap_or_else(|e| {
            panic!(
                "expected allowlisted {} -> {} to open, got {e:?}",
                good.source, good.target
            )
        });
    }
}

#[tokio::test]
async fn non_rebuildable_child_fk_rejects_rebuildable_parent_target() {
    isolated(|db| async move {
        target(&db).await;
        let copy = CopyDb::new(SOURCE);
        // Make MODELS rebuildable while a non-rebuildable child table references app.import_models.
        let maps = [
            Mapping {
                rebuildable: None,
                ..VECTORS
            },
            CHUNKS,
            Mapping {
                rebuildable: Some(Rebuildable::Index(&[RequiredParent {
                    table: "document_chunks",
                    columns: &[("id", "document_id")],
                }])),
                ..MODELS
            },
        ];
        assert!(matches!(
            run(&db, &copy, &maps, &plan(db.wid)).await,
            Err(Error::Mapping)
        ));
    })
    .await;
}
