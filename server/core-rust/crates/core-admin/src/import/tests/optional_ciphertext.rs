use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_store::postgres::fixture::Database;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};

const SCRIPT: Mapping = Mapping::copy(
    "settings",
    "scripts",
    &["id"],
    &[
        Column::new("id", Kind::Integer),
        Column::new("script", Kind::OptionalCiphertext),
    ],
);
const STRICT: Mapping = Mapping {
    filter: |_| Ok(false),
    columns: &[
        Column::new("id", Kind::Integer),
        Column {
            nullable: true,
            ..Column::new("script", Kind::Ciphertext)
        },
    ],
    ..SCRIPT
};
const KEY: [u8; 32] = [37; 32];

fn encrypted_empty_text() -> String {
    let iv = [15; 12];
    let mut payload = Vec::new();
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &KEY).expect("key"))
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut payload)
        .expect("encrypt");
    STANDARD.encode([iv.as_slice(), &payload].concat())
}

#[test]
fn optional_ciphertext_still_authenticates_before_filtering() {
    const SKIP: Mapping = Mapping {
        filter: |_| Ok(false),
        ..SCRIPT
    };
    const SCHEMA: &str = "CREATE TABLE settings(id INTEGER PRIMARY KEY,script TEXT);";
    let secrets = Secrets::from_root(&KEY, None).expect("key");
    let wrong = Secrets::from_root(&[38; 32], None).expect("wrong key");
    let empty = CopyDb::new(SCHEMA);
    let db = source::Source::open(&empty.0, &[SCRIPT]).expect("schema");
    assert!(matches!(db.page(&SCRIPT, &[], 1, None), Err(Error::Key)));
    for text in ["", " ", "damaged"] {
        let copy = CopyDb::new(&format!(
            "{SCHEMA} INSERT INTO settings VALUES(1,'{text}');"
        ));
        let db = source::Source::open(&copy.0, &[SCRIPT]).expect("schema");
        assert!(matches!(
            db.page(&STRICT, &[], 1, Some(&secrets)),
            Err(Error::Invalid)
        ));
        assert!(matches!(
            db.page(&SCRIPT, &[], 1, Some(&secrets)),
            Err(Error::Invalid)
        ));
        assert_eq!(
            db.page(&SKIP, &[], 1, Some(&secrets)).is_ok(),
            text.is_empty()
        );
    }
    let copy = CopyDb::new(&format!(
        "{SCHEMA} INSERT INTO settings VALUES(1,'{}');",
        encrypted_empty_text()
    ));
    let db = source::Source::open(&copy.0, &[SKIP]).expect("schema");
    assert!(matches!(
        db.page(&SKIP, &[], 1, Some(&wrong)),
        Err(Error::Invalid)
    ));
    assert_eq!(
        db.page(&SKIP, &[], 1, Some(&secrets))
            .expect("valid")
            .absent_ciphertext_rows,
        0
    );
    const CONVERTED: Mapping = Mapping {
        columns: &[
            Column::new("id", Kind::Integer),
            Column {
                convert: Some(|_| Ok(Value::Null)),
                ..Column::new("script", Kind::OptionalCiphertext)
            },
        ],
        ..SCRIPT
    };
    assert!(matches!(
        source::Source::open(&copy.0, &[CONVERTED]),
        Err(Error::Mapping)
    ));
}

#[tokio::test]
async fn absent_ciphertext_is_counted_once_per_row_on_recheck() {
    const OPTIONAL: Column = Column {
        nullable: true,
        ..Column::new("first", Kind::OptionalCiphertext)
    };
    const MAPS: &[Mapping] = &[
        Mapping {
            filter: |row| match row.get("script")? {
                Value::Text(s) => Ok(!s.is_empty()),
                _ => Err(Error::Invalid),
            },
            ..SCRIPT
        },
        Mapping::copy(
            "values_to_keep",
            "kept",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                OPTIONAL,
                Column {
                    nullable: true,
                    ..Column::new("second", Kind::OptionalCiphertext)
                },
            ],
        ),
    ];
    async fn scenario(db: Database) {
        let copy = CopyDb::new(&format!(
            "CREATE TABLE settings(id INTEGER PRIMARY KEY,script TEXT);
            INSERT INTO settings VALUES(1,'');
            CREATE TABLE values_to_keep(id INTEGER PRIMARY KEY,first TEXT,second TEXT);
            INSERT INTO values_to_keep VALUES(1,'',''),(2,NULL,NULL),(3,'{}','');",
            encrypted_empty_text()
        ));
        db.phase("IMPORTING").await;
        let ddl = format!(
            "CREATE TABLE app.scripts(wid uuid,id bigint,script text NOT NULL,PRIMARY KEY(wid,id));
            CREATE TABLE app.kept(wid uuid,id bigint,first text,second text,PRIMARY KEY(wid,id));
            SELECT control.protect('app.scripts'),control.guard('app.scripts');
            SELECT control.protect('app.kept'),control.guard('app.kept');{PROVISION}"
        );
        db.admin.execute(ddl.as_str()).await.expect("schema");
        let secrets = Secrets::from_root(&KEY, None).expect("key");
        let mut plan = plan(db.wid);
        assert!(matches!(
            run(&db, &copy, MAPS, &plan).await,
            Err(Error::Key)
        ));
        plan.secrets = Some(&secrets);
        let files = [Snapshot {
            path: &copy.0,
            tables: MAPS,
        }];
        assert!(matches!(
            plan.run(&db.import, &files, |r| r.absent_ciphertext_rows == 0)
                .await,
            Err(Error::Interrupted)
        ));
        for seal in [false, true] {
            plan.seal = seal;
            let report = run(&db, &copy, MAPS, &plan).await.expect("recheck");
            assert_eq!(
                (report.inserted, report.checked, report.filtered),
                (0, 3, 1)
            );
            assert_eq!(report.absent_ciphertext_rows, 3);
            let domain = &report.domains["unassigned"];
            assert_eq!(
                (
                    domain.source_rows,
                    domain.written_rows,
                    domain.inserted_this_run
                ),
                (4, 3, 0)
            );
            assert_eq!(domain.filter_reasons["mapping_filter"], 1);
            assert_eq!(domain.absent_ciphertext_rows, 3);
            assert_eq!(report.mappings[0].absent_ciphertext_rows, 1);
            assert_eq!(report.mappings[1].absent_ciphertext_rows, 2);
        }
        let counts:(i64,i64,i64)=sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.scripts), count(*) FILTER (WHERE first IS NULL AND second IS NULL),
             count(*) FILTER (WHERE first <> '' AND second IS NULL) FROM app.kept")
            .fetch_one(&db.admin).await.expect("null projections");
        assert_eq!(counts, (0, 2, 1));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn split_routing_counts_physical_sources_and_omissions_once() {
    const SECRET: Mapping = Mapping {
        disposition: Disposition::Split,
        domain: Some("D16"),
        filter: |row| Ok(row.get("id")? == &Value::Integer(1)),
        ..Mapping::copy(
            "secrets",
            "shared_test",
            &["id"],
            &[Column::new("id", Kind::Integer)],
        )
    };
    const FILE: Mapping = Mapping {
        disposition: Disposition::Split,
        domain: Some("D14"),
        ..Mapping::copy(
            "chat_attachments",
            "files_test",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("script", Kind::OptionalCiphertext)
                },
            ],
        )
    };
    const MAPS: &[Mapping] = &[
        SECRET,
        Mapping {
            target: "local_test",
            filter: |row| Ok(row.get("id")? == &Value::Integer(2)),
            ..SECRET
        },
        Mapping {
            target: "login_test",
            domain: Some("D02"),
            filter: |row| Ok(row.get("id")? == &Value::Integer(3)),
            ..SECRET
        },
        FILE,
        Mapping {
            target: "details_test",
            filter: |row| Ok(row.get("id")? != &Value::Integer(2)),
            ..FILE
        },
        Mapping {
            disposition: Disposition::Skip,
            ..Mapping::copy("old", "", &[], &[])
        },
        Mapping {
            disposition: Disposition::Rebuild,
            ..Mapping::copy("cache", "", &[], &[])
        },
    ];
    async fn scenario(db: Database) {
        let copy=CopyDb::new("CREATE TABLE secrets(id INTEGER PRIMARY KEY);INSERT INTO secrets VALUES(1),(2),(3);
            CREATE TABLE chat_attachments(id INTEGER PRIMARY KEY,script TEXT); INSERT INTO chat_attachments VALUES(1,''),(2,'');
            CREATE TABLE old(id);INSERT INTO old VALUES(1);
            CREATE TABLE cache(id);INSERT INTO cache VALUES(1),(2);");
        db.phase("IMPORTING").await;
        for name in [
            "shared_test",
            "local_test",
            "login_test",
            "files_test",
            "details_test",
        ] {
            let extra = if matches!(name, "files_test" | "details_test") {
                ",script text"
            } else {
                ""
            };
            db.admin
                .execute(
                    format!(
                        "CREATE TABLE app.{name}(wid uuid,id bigint{extra},PRIMARY KEY(wid,id));
                SELECT control.protect('app.{name}'),control.guard('app.{name}');"
                    )
                    .as_str(),
                )
                .await
                .unwrap();
        }
        db.admin.execute(PROVISION).await.unwrap();
        let keys = Secrets::from_root(&KEY, None).unwrap();
        let plan = Plan {
            chunk_size: 2,
            secrets: Some(&keys),
            ..plan(db.wid)
        };
        for inserted in [6, 0] {
            let report = run(&db, &copy, MAPS, &plan).await.unwrap();
            assert_eq!(
                (
                    report.inserted,
                    report.checked,
                    report.filtered,
                    report.omitted_rows
                ),
                (inserted, 6, 0, 3)
            );
            assert_eq!(report.absent_ciphertext_rows, 2);
            assert_eq!(report.domains["D14"].absent_ciphertext_rows, 2);
            assert_eq!(report.domains["D16"].source_rows, 3);
            assert_eq!(report.domains["D02"].source_rows, 0);
            assert_eq!(report.domains["D02"].written_rows, 1);
            assert_eq!(
                report.domains.values().map(|d| d.source_rows).sum::<u64>(),
                8
            );
            assert_eq!(
                report
                    .domains
                    .values()
                    .map(|d| d.filtered_rows)
                    .sum::<u64>(),
                report.filtered
            );
            for src in report.sources {
                assert_eq!(
                    src.source_rows,
                    src.matched_unique_rows + src.dropped_rows + src.omitted_rows
                );
                assert_eq!(
                    src.destinations.values().sum::<u64>(),
                    src.matched_unique_rows + src.additional_copies
                );
                assert_eq!(
                    src.additional_copies,
                    u64::from(src.source == "chat_attachments")
                );
            }
        }
    }
    isolated(scenario).await;
}
