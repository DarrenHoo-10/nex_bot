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
