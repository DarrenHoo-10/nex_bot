use super::*;
use core_store::postgres::fixture::isolated;
use rusqlite::Connection;
use sqlx::Executor;
use std::path::PathBuf;

struct CopyDb(PathBuf);
impl CopyDb {
    fn new(schema: &str) -> Self {
        let path = std::env::temp_dir().join(format!("core_test_{}.db", Uuid::new_v4().simple()));
        let conn = Connection::open(&path).expect("temporary database");
        conn.execute_batch(schema).expect("fixture");
        Self(path)
    }
    fn snapshot(&self) -> Snapshot<'_> {
        Snapshot {
            path: &self.0,
            tables: preferences::TABLES,
        }
    }
}
impl Drop for CopyDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
const PREFS:&str="CREATE TABLE user_preferences(key TEXT PRIMARY KEY,value_json TEXT NOT NULL,version INTEGER,updated_at INTEGER);
 INSERT INTO user_preferences VALUES('a','{ \"test\":true }',1,100),('b','[]',2,200),('c','null',3,300);";

#[test]
fn undeclared_table_or_damaged_values_are_rejected() {
    let unknown = CopyDb::new(&format!("{PREFS} CREATE TABLE search_extra(id TEXT);"));
    assert!(matches!(
        source::Source::open(&unknown.0, preferences::TABLES),
        Err(Error::Unmapped)
    ));
    for value in ["'not-json'", "CAST(x'ff' AS TEXT)"] {
        let copy = CopyDb::new(&format!(
            "{PREFS} UPDATE user_preferences SET value_json={value} WHERE key='b';"
        ));
        let db = source::Source::open(&copy.0, preferences::TABLES).expect("open");
        assert!(matches!(
            db.page(&preferences::TABLES[0], &[], 10, None),
            Err(Error::Invalid)
        ));
    }
    let orphan = CopyDb::new(
        "PRAGMA foreign_keys=OFF; CREATE TABLE a(id INTEGER PRIMARY KEY);CREATE TABLE b(id INTEGER REFERENCES a);INSERT INTO b VALUES(123);",
    );
    assert!(matches!(
        source::Source::open(&orphan.0, preferences::TABLES),
        Err(Error::Integrity)
    ));
}

#[tokio::test]
async fn interrupt_resume_verify_and_seal() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let copy = CopyDb::new(PREFS);
        let mut plan = Plan {
            wid: db.wid,
            version: "v1",
            chunk_size: 2,
            secrets: None,
            seal: false,
        };
        assert!(
            plan.run(&db.import, &[copy.snapshot()], |_| true)
                .await
                .is_err()
        );
        db.phase("IMPORTING").await;
        assert!(matches!(
            plan.run(&db.import, &[copy.snapshot()], |_| false).await,
            Err(Error::Interrupted)
        ));
        let resumed = plan
            .run(&db.import, &[copy.snapshot()], |_| true)
            .await
            .expect("resume");
        assert_eq!(
            (resumed.checked, resumed.inserted, resumed.chunks),
            (3, 1, 2)
        );
        let exact: String =
            sqlx::query_scalar("SELECT value_json FROM app.user_preferences WHERE key='a'")
                .fetch_one(&db.admin)
                .await
                .expect("preserved");
        assert_eq!(exact, "{ \"test\":true }");
        plan.seal = true;
        let again = plan
            .run(&db.import, &[copy.snapshot()], |_| true)
            .await
            .expect("repeat");
        assert_eq!(again.batch, resumed.batch);
        assert_eq!(again.inserted, 0);
        assert!(again.sealed);
        assert!(
            plan.run(&db.import, &[copy.snapshot()], |_| true)
                .await
                .is_err()
        );
        let emitted: i64 = sqlx::query_scalar("SELECT count(*) FROM app.sync_event")
            .fetch_one(&db.admin)
            .await
            .expect("count");
        assert_eq!(emitted, 0);
    }
    isolated(scenario).await;
}

const MIXED: &[Mapping] = &[Mapping {
    sequence: Some("id"),
    validate: |values| {
        if matches!(values.get("id")?,Value::Integer(i) if *i>0) {
            Ok(())
        } else {
            Err(Error::Invalid)
        }
    },
    ..Mapping::copy(
        "events",
        "mixed",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column {
                target: "label",
                ..Column::new("name", Kind::Text)
            },
            Column {
                nullable: true,
                ..Column::new("payload", Kind::Bytes)
            },
            Column::new("active", Kind::Boolean),
            Column::new("num", Kind::Real),
        ],
    )
}];
#[tokio::test]
async fn typed_copy_watermarks_and_corruption() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let copy=CopyDb::new("CREATE TABLE events(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT,payload BLOB,active INT,num REAL);
          INSERT INTO events(name,payload,active,num) VALUES ('a'||char(9)||char(10)||'\\N',x'ff005c',1,0.01),('b',NULL,0,-2.5),('c',NULL,0,1);
          DELETE FROM events WHERE id=3;");
        db.phase("IMPORTING").await;
        db.admin.execute("CREATE TABLE app.mixed(wid uuid,id bigint,label text,payload bytea,active boolean,num double precision,PRIMARY KEY(wid,id));
            SELECT control.protect('app.mixed'); SELECT control.guard('app.mixed');
            SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='import';").await.expect("fixture");
        let source = [Snapshot {
            path: &copy.0,
            tables: MIXED,
        }];
        let plan = Plan {
            wid: db.wid,
            version: "v1",
            chunk_size: 1,
            secrets: None,
            seal: false,
        };
        let report = plan.run(&db.import, &source, |_| true).await.expect("copy");
        assert_eq!(report.inserted, 2);
        let seq: (i64, i64) =
            sqlx::query_as("SELECT max_seq,next_seq FROM control.import_watermark")
                .fetch_one(&db.admin)
                .await
                .expect("max seq");
        assert_eq!(seq, (2, 4));
        db.admin.execute("ALTER TABLE app.mixed DISABLE TRIGGER guard_write;
            UPDATE app.mixed SET label='damaged' WHERE id=1; ALTER TABLE app.mixed ENABLE TRIGGER guard_write;")
            .await.expect("simulate damage in isolated fixture");
        assert!(matches!(
            plan.run(&db.import, &source, |_| true).await,
            Err(Error::Integrity)
        ));
    }
    isolated(scenario).await;
}

#[test]
fn composite_keys_use_stable_continuation() {
    const MAP: &[Mapping] = &[Mapping {
        validate: |row| match row.get("id")? {
            Value::Integer(1..) => Ok(()),
            _ => Err(Error::Invalid),
        },
        ..Mapping::copy(
            "pairs",
            "pairs",
            &["owner", "id"],
            &[
                Column::new("owner", Kind::Text),
                Column::new("id", Kind::Integer),
            ],
        )
    }];
    let copy = CopyDb::new(
        "CREATE TABLE pairs(owner TEXT,id INTEGER,PRIMARY KEY(owner,id)) WITHOUT ROWID;
        INSERT INTO pairs VALUES ('b',1),('a',2),('a',1);",
    );
    let source = source::Source::open(&copy.0, MAP).expect("valid");
    let first = source.page(&MAP[0], &[], 2, None).expect("first");
    assert_eq!(first.last, [Value::Text("a".into()), Value::Integer(2)]);
    let second = source.page(&MAP[0], &first.last, 2, None).expect("second");
    assert_eq!(second.rows, [[Value::Text("b".into()), Value::Integer(1)]]);
}

fn plan(wid: Uuid) -> Plan<'static> {
    Plan {
        wid,
        version: "test",
        chunk_size: 1,
        secrets: None,
        seal: false,
    }
}
const PROVISION: &str =
    "SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='import'";
async fn run(
    db: &core_store::postgres::fixture::Database,
    copy: &CopyDb,
    mappings: &[Mapping],
    plan: &Plan<'_>,
) -> Result<Report> {
    plan.run(
        &db.import,
        &[Snapshot {
            path: &copy.0,
            tables: mappings,
        }],
        |_| true,
    )
    .await
}

const TYPES: &[Mapping] = &[
    Mapping {
        disposition: Disposition::Split,
        ignored: &["discard"],
        defaults: &["status"],
        filter: |row| Ok(row.get("version")? != &Value::Integer(0)),
        validate: |row| match row.get("title")? {
            Value::Text(s) if !s.is_empty() => Ok(()),
            _ => Err(Error::Invalid),
        },
        ..Mapping::copy(
            "legacy",
            "app.projected",
            &["id"],
            &[
                Column::new("id", Kind::Uuid),
                Column::new("payload", Kind::Jsonb),
                Column::new("tags", Kind::TextArray),
                Column::new("version", Kind::Int4),
                Column::new("created", Kind::Timestamptz),
                Column::derived("title", Kind::Text, |row| Ok(row.get("discard")?.clone())),
            ],
        )
    },
    Mapping {
        disposition: Disposition::Split,
        ignored: &["discard", "version", "created", "payload", "tags"],
        ..Mapping::copy("legacy", "ids", &["id"], &[Column::new("id", Kind::Uuid)])
    },
    Mapping::copy(
        "handoffs",
        "handoffs",
        &["rowid"],
        &[
            Column {
                target: "id",
                ..Column::new("rowid", Kind::InternalI64)
            },
            Column::new("root", Kind::Text),
            Column::new("seq", Kind::InternalI64),
        ],
    ),
    Mapping {
        disposition: Disposition::Archive,
        ..Mapping::copy(
            "archive",
            "archived",
            &["id"],
            &[Column::new("id", Kind::Integer)],
        )
    },
];
const OTHERS: &[Mapping] = &[
    Mapping {
        disposition: Disposition::Merge,
        ..Mapping::copy(
            "left_side",
            "combined",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column::derived("category", Kind::Text, |_| Ok(Value::Text("L".into()))),
            ],
        )
    },
    Mapping {
        disposition: Disposition::Merge,
        ..Mapping::copy(
            "right_side",
            "combined",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column::derived("category", Kind::Text, |_| Ok(Value::Text("R".into()))),
            ],
        )
    },
    Mapping::copy(
        "identities",
        "control.identity",
        &["issuer", "subject"],
        &[
            Column::new("issuer", Kind::Text),
            Column::new("subject", Kind::Text),
            Column::new("target_wid", Kind::Uuid),
            Column::new("verified_at", Kind::Timestamptz),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::omit("schema_migrations", Disposition::Skip),
    Mapping {
        ignored: &["rowid"],
        ..Mapping::copy(
            "head",
            "control.edge_head",
            &["rowid"],
            &[Column::new("cursor_value", Kind::Integer)],
        )
    },
];

#[tokio::test]
async fn composition_types_projection_and_control_scope() {
    isolated(|db|async move{
        let copy=CopyDb::new(&format!(r#"
            CREATE TABLE legacy(id TEXT PRIMARY KEY,payload TEXT,tags TEXT,version INTEGER,created INTEGER,discard TEXT);
            INSERT INTO legacy VALUES('00000000-0000-0000-0000-000000000001','{{}}','[]',0,123,'filtered'),
             ('00000000-0000-0000-0000-000000000002','{{"b": 1, "a":true}}','["汉字","comma,","slash\\","quote\"","NULL"]',1,456,'included');
            CREATE TABLE handoffs(root TEXT,seq INTEGER);
            INSERT INTO handoffs VALUES('x',9007199254740993),('y',1);
            CREATE TABLE archive(id INTEGER PRIMARY KEY); INSERT INTO archive VALUES(4);
            CREATE TABLE left_side(id INTEGER PRIMARY KEY); INSERT INTO left_side VALUES(1);
            CREATE TABLE right_side(id INTEGER PRIMARY KEY); INSERT INTO right_side VALUES(1);
            CREATE TABLE identities(issuer TEXT,subject TEXT,target_wid TEXT,verified_at TEXT,version INTEGER,PRIMARY KEY(issuer,subject));
            INSERT INTO identities VALUES('issuer','subject','{}','2026-03-01T12:00:00+08:00',1);
            CREATE TABLE head(cursor_value INTEGER); INSERT INTO head VALUES(8);
            CREATE TABLE schema_migrations(id TEXT);INSERT INTO schema_migrations VALUES('v1');"#,db.wid));
        db.phase("IMPORTING").await;
        db.admin.execute(format!("
            CREATE TABLE app.projected(wid uuid,id uuid,payload jsonb,tags text[],version int4,created timestamptz,title text,status text NOT NULL DEFAULT 'live',PRIMARY KEY(wid,id));
            CREATE TABLE app.ids(wid uuid,id uuid,PRIMARY KEY(wid,id));
            CREATE TABLE app.handoffs(wid uuid,id bigint,root text,seq bigint,PRIMARY KEY(wid,id));
            CREATE TABLE app.archived(wid uuid,id bigint,PRIMARY KEY(wid,id));
            CREATE TABLE app.combined(wid uuid,id bigint,category text,PRIMARY KEY(wid,id,category));
            SELECT control.protect(t::regclass),control.guard(t::regclass) FROM unnest(ARRAY['app.projected','app.ids','app.handoffs','app.archived','app.combined']) t;
            {PROVISION}").as_str()).await.expect("targets");
        let maps=[TYPES,OTHERS].concat();
        let report=run(&db,&copy,&maps,&plan(db.wid)).await.expect("composed");
        assert_eq!((report.inserted,report.filtered,report.ignored_columns),(10,1,7));
        assert_eq!(report.mappings[0].scanned,2);
        assert_eq!(report.mappings[7].scanned,1);
        assert_eq!(run(&db,&copy,&maps,&plan(db.wid)).await.expect("recheck").inserted,0);
        let projected:(String,String,i32)=sqlx::query_as("SELECT status,title,version FROM app.projected").fetch_one(&db.admin).await.expect("projection");
        assert_eq!(projected,("live".into(),"included".into(),1));
        for (phase,count) in [("IMPORTING",1i64),("FROZEN",0)] {
            db.phase(phase).await;
            let mut tx=db.import.begin().await.expect("scope");
            sqlx::query("SELECT set_config('app.wid',$1,true)").bind(db.wid.to_string()).execute(&mut *tx).await.expect("bind");
            assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM control.identity").fetch_one(&mut *tx).await.expect("visibility"),count);
            assert!(tx.execute("INSERT INTO control.revocation VALUES(app.current_wid(),'test',decode(repeat('01',32),'hex'),1,now())").await.is_err());
        }
    }).await;
}

#[test]
fn virtual_tables_and_all_shadows_require_rebuild() {
    let db = CopyDb::new(
        "CREATE VIRTUAL TABLE search USING fts5(content); INSERT INTO search VALUES('fixture')",
    );
    let mut tables: Vec<_> = [
        "search",
        "search_data",
        "search_idx",
        "search_content",
        "search_docsize",
        "search_config",
    ]
    .into_iter()
    .map(|name| Mapping::omit(name, Disposition::Rebuild))
    .collect();
    source::Source::open(&db.0, &tables).expect("all registered");
    assert!(matches!(
        source::Source::open(&db.0, &tables[1..]),
        Err(Error::Unmapped)
    ));
    tables[1].disposition = Disposition::Skip;
    assert!(matches!(
        source::Source::open(&db.0, &tables),
        Err(Error::Mapping)
    ));
}

#[tokio::test]
async fn deferred_foreign_keys_span_pages_and_tables_and_orphan_audit_runs() {
    const MAP: &[Mapping] = &[
        Mapping::copy(
            "node",
            "node",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column {
                    nullable: true,
                    ..Column::new("parent", Kind::Integer)
                },
                Column::new("owner", Kind::Integer),
            ],
        ),
        Mapping::copy(
            "owners",
            "owners",
            &["id"],
            &[Column::new("id", Kind::Integer)],
        ),
    ];
    isolated(|db|async move{
        db.phase("IMPORTING").await;
        db.admin.execute(format!("CREATE TABLE app.owners(wid uuid,id bigint,PRIMARY KEY(wid,id));
            CREATE TABLE app.node(wid uuid,id bigint,parent bigint,owner bigint,PRIMARY KEY(wid,id),
                FOREIGN KEY(wid,parent) REFERENCES app.node(wid,id) DEFERRABLE INITIALLY DEFERRED,
                FOREIGN KEY(wid,owner) REFERENCES app.owners(wid,id) DEFERRABLE INITIALLY DEFERRED);
            SELECT control.protect('app.node'),control.guard('app.node');
            SELECT control.protect('app.owners'),control.guard('app.owners');{PROVISION}").as_str()).await.expect("schema");
        let schema="CREATE TABLE node(id INTEGER PRIMARY KEY,parent INTEGER,owner INTEGER); CREATE TABLE owners(id INTEGER PRIMARY KEY); INSERT INTO node VALUES(1,2,3),(2,NULL,3);";
        let orphan=CopyDb::new(schema);
        assert!(matches!(run(&db,&orphan,MAP,&plan(db.wid)).await,Err(Error::Integrity)));
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM app.node").fetch_one(&db.admin).await.expect("rolled back"),0);
        let conn=Connection::open(&orphan.0).expect("fixture");
        conn.execute_batch("INSERT INTO owners VALUES(3)").expect("repair");
        drop(conn);
        db.admin.execute("DELETE FROM control.import_batch").await.expect("reset isolated failed batch");
        let report=run(&db,&orphan,MAP,&plan(db.wid)).await.expect("forward references");
        assert_eq!(report.inserted,3);
    }).await;
}

#[test]
fn unsafe_source_values_and_primary_keys_are_rejected() {
    const MAP: &[Mapping] = &[Mapping::copy(
        "raw",
        "raw",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("note", Kind::Text),
            Column::new("v", Kind::Integer),
            Column::new("weight", Kind::Real),
        ],
    )];
    for values in [
        "'a',char(0),0,1.0",
        "'a','ok',9007199254740992,1.0",
        "'a','ok',-9007199254740992,1.0",
        "'a','ok',0,1e999",
        "'a','ok',0,-1e999",
        "'','ok',0,1.0",
        "NULL,'ok',0,1.0",
    ] {
        let copy = CopyDb::new(&format!(
            "CREATE TABLE raw(id TEXT PRIMARY KEY,note TEXT,v INTEGER,weight REAL);INSERT INTO raw VALUES({values})"
        ));
        let db = source::Source::open(&copy.0, MAP).expect("schema");
        assert!(matches!(
            db.page(&MAP[0], &[], 10, None),
            Err(Error::Invalid | Error::Integrity)
        ));
    }
    // SQLite canonicalizes NaN to NULL, so exercise a non-finite converter.
    const NAN: &[Mapping] = &[Mapping::copy(
        "n",
        "n",
        &["id"],
        &[Column {
            convert: Some(|_| Ok(Value::Real(f64::NAN))),
            ..Column::new("id", Kind::Real)
        }],
    )];
    let copy = CopyDb::new("CREATE TABLE n(id INTEGER PRIMARY KEY);INSERT INTO n VALUES(1)");
    let db = source::Source::open(&copy.0, NAN).expect("schema");
    assert!(matches!(
        db.page(&NAN[0], &[], 10, None),
        Err(Error::Invalid)
    ));
}

#[test]
fn refuses_snapshot_journals_and_final_symlink_but_accepts_linked_parent() {
    let copy = CopyDb::new(PREFS);
    for suffix in ["-wal", "-journal"] {
        let mut side = copy.0.as_os_str().to_owned();
        side.push(suffix);
        let side = CopyDb(side.into());
        std::fs::write(&side.0, "fixture").expect("side file");
        assert!(matches!(source::fingerprint(&copy.0), Err(Error::Source)));
    }
    #[cfg(any(unix, windows))]
    {
        #[cfg(unix)]
        use std::os::unix::fs::{symlink as symlink_dir, symlink as symlink_file};
        #[cfg(windows)]
        use std::os::windows::fs::{symlink_dir, symlink_file};
        let link = CopyDb(copy.0.with_extension("link"));
        symlink_file(&copy.0, &link.0).expect("link");
        assert!(matches!(source::regular_file(&link.0), Err(Error::Source)));
        let alias = copy.0.with_extension("parent");
        symlink_dir(copy.0.parent().expect("parent"), &alias).expect("alias");
        let path = alias.join(copy.0.file_name().expect("name"));
        let result = source::Source::open(&path, preferences::TABLES);
        #[cfg(unix)]
        std::fs::remove_file(&alias).expect("unlink");
        #[cfg(windows)]
        std::fs::remove_dir(&alias).expect("unlink");
        result.expect("linked ancestor");
    }
}

#[tokio::test]
async fn conflicts_are_atomic_even_for_identical_rows() {
    const MAP: &[Mapping] = &[Mapping::copy(
        "raw",
        "raw",
        &["id"],
        &[Column {
            convert: Some(|_| Ok(Value::Integer(1))),
            ..Column::new("id", Kind::Integer)
        }],
    )];
    isolated(|db|async move{
        db.phase("IMPORTING").await;
        db.admin.execute(format!("CREATE TABLE app.raw(wid uuid,id bigint,PRIMARY KEY(wid,id));SELECT control.protect('app.raw'),control.guard('app.raw');{PROVISION}").as_str()).await.expect("schema");
        let copy=CopyDb::new("CREATE TABLE raw(id INTEGER PRIMARY KEY); INSERT INTO raw VALUES(1),(2)");
        let mut plan=plan(db.wid);
        plan.chunk_size=2;
        assert!(matches!(run(&db,&copy,MAP,&plan).await,Err(Error::Integrity)));
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM app.raw").fetch_one(&db.admin).await.expect("empty"),0);
        let mut tx=db.import.begin().await.expect("isolated insert");
        sqlx::query("SELECT set_config('app.wid',$1,true)").bind(db.wid.to_string()).execute(&mut *tx).await.expect("scope");
        let batch:Uuid=sqlx::query_scalar("SELECT batch_id FROM control.import_batch").fetch_one(&db.admin).await.expect("batch");
        sqlx::query("SELECT control.bind_batch($1)").bind(batch).execute(&mut *tx).await.expect("batch");
        tx.execute("INSERT INTO app.raw VALUES(app.current_wid(),1)").await.expect("dirty");
        tx.commit().await.expect("commit");
        assert!(matches!(run(&db,&copy,MAP,&plan).await,Err(Error::Integrity)));
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM control.import_chunk").fetch_one(&db.admin).await.expect("no checkpoint"),0);
    }).await;
}

#[tokio::test]
async fn ciphertext_requires_keys_before_rows_and_rejects_wrong_key() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    const MAP: &[Mapping] = &[Mapping::copy(
        "secure",
        "secure",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column {
                nullable: true,
                ..Column::new("cipher", Kind::Ciphertext)
            },
        ],
    )];
    isolated(|db|async move{
        db.phase("IMPORTING").await;
        db.admin.execute(format!("CREATE TABLE app.secure(wid uuid,id bigint,cipher text,PRIMARY KEY(wid,id));SELECT control.protect('app.secure'),control.guard('app.secure');{PROVISION}").as_str()).await.expect("schema");
        let schema="CREATE TABLE secure(id INTEGER PRIMARY KEY,cipher TEXT);";
        for insert in ["","INSERT INTO secure VALUES(1,NULL)"] {
            let copy=CopyDb::new(&format!("{schema}{insert}"));
            assert!(matches!(run(&db,&copy,MAP,&plan(db.wid)).await,Err(Error::Key)));
        }
        let key=[22;32];
        let iv=[77;12];
        let mut data=b"synthetic".to_vec();
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM,&key).expect("fixture"))
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv),Aad::empty(),&mut data).expect("seal");
        let encoded=STANDARD.encode([iv.as_slice(),&data].concat());
        let copy=CopyDb::new(&format!("{schema}INSERT INTO secure VALUES(1,'{encoded}')"));
        let good=Secrets::from_root(&key,None).expect("valid");
        let bad=Secrets::from_root(&[11;32],None).expect("wrong");
        let mut plan=plan(db.wid);
        plan.secrets=Some(&bad);
        assert!(matches!(run(&db,&copy,MAP,&plan).await,Err(Error::Invalid)));
        plan.secrets=Some(&good);
        assert_eq!(run(&db,&copy,MAP,&plan).await.expect("ciphertext").inserted,1);
    }).await;
}
