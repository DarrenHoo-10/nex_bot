pub(crate) mod cross_domain;
mod envelopes;
mod legacy_seq;
mod optional_ciphertext;
mod parents;
mod real_schema;
mod unknown;

use super::*;
use core_store::postgres::fixture::isolated;
use rusqlite::Connection;
use sqlx::Executor;
use std::path::PathBuf;

pub(super) struct CopyDb(pub(super) PathBuf);
impl CopyDb {
    pub(super) fn new(schema: &str) -> Self {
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
pub(super) const PREFS:&str="CREATE TABLE user_preferences(key TEXT PRIMARY KEY,value_json TEXT NOT NULL,version INTEGER,updated_at INTEGER);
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
        assert!(matches!(
            plan.run(&db.import, &[copy.snapshot()], |_| true).await,
            Err(Error::AlreadySealed)
        ));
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
        domain: Some("D07"),
        filter_reason: Some("version_zero"),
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
        domain: Some("D07"),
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
            CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY);INSERT INTO schema_migrations VALUES(143);"#,db.wid));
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
        assert_eq!((report.inserted,report.filtered,report.ignored_columns),(10,0,7));
        assert_eq!(report.mappings[0].scanned,2);
        assert_eq!(report.mappings[7].scanned,1);
        let summary=&report.domains["D07"];
        assert_eq!((summary.source_rows,summary.written_rows,summary.inserted_this_run),(2,3,3));
        assert_eq!(summary.routing_reasons["version_zero"],1);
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
        assert_no_batch(&db.admin).await;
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
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut side = copy.0.as_os_str().to_owned();
        side.push(suffix);
        let side = CopyDb(side.into());
        std::fs::write(&side.0, "fixture").expect("side file");
        let error = if suffix == "-wal" {
            Error::WalPresent
        } else {
            Error::Source
        };
        assert_eq!(source::fingerprint(&copy.0).unwrap_err(), error);
        assert_eq!(source::Source::reader(&copy.0).err(), Some(error));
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
        assert_no_batch(&db.admin).await;
        let mut tx=db.import.begin().await.expect("isolated insert");
        sqlx::query("SELECT set_config('app.wid',$1,true)").bind(db.wid.to_string()).execute(&mut *tx).await.expect("scope");
        let snapshot=Import::inspect(&plan,&[Snapshot{path:&copy.0,tables:MAP}]).unwrap().snapshot;
        let batch:Uuid=sqlx::query_scalar("SELECT control.start_batch($1,'test:2')").bind(snapshot).fetch_one(&mut *tx).await.expect("batch");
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
        const OPTIONAL: Mapping = Mapping::copy("images","images",&["id"],&[
            Column::new("id",Kind::Integer),
            Column::new("cipher",offload(false)),
            Column::new("object_key",Kind::Text),
            Column::new("ciphertext_hash",Kind::Text),
        ]);
        let images = CopyDb::new(&format!("CREATE TABLE images(id INTEGER PRIMARY KEY,cipher TEXT,object_key TEXT,ciphertext_hash TEXT);
            INSERT INTO images VALUES(1,'{encoded}','obj',hex(zeroblob(32)))"));
        let source = source::Source::open(&images.0,&[OPTIONAL]).expect("image schema");
        let filtered = Mapping { filter: |_| Ok(false), ..OPTIONAL };
        assert!(matches!(source.page(&filtered,&[],1,Some(&bad)),Err(Error::Invalid)));
        assert_eq!(source.page(&OPTIONAL,&[],1,Some(&good)).expect("inline").rows.len(),1);
        let mut plan=plan(db.wid);
        plan.secrets=Some(&bad);
        assert!(matches!(run(&db,&copy,MAP,&plan).await,Err(Error::Invalid)));
        plan.secrets=Some(&good);
        assert_eq!(run(&db,&copy,MAP,&plan).await.expect("ciphertext").inserted,1);
    }).await;
}

#[tokio::test]
async fn more_than_2553_pages_in_one_self_referencing_transaction() {
    const MAP: &[Mapping] = &[Mapping::copy(
        "chain",
        "chain",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("parent", Kind::Integer),
            Column::new("label", Kind::Text),
        ],
    )];
    isolated(|db| async move {
        db.phase("IMPORTING").await;
        db.admin.execute(format!("CREATE TABLE app.chain(wid uuid,id bigint,parent bigint,label text,PRIMARY KEY(wid,id),
            FOREIGN KEY(wid,parent) REFERENCES app.chain(wid,id) DEFERRABLE);
            SELECT control.protect('app.chain'),control.guard('app.chain');{PROVISION}").as_str()).await.expect("schema");
        let copy=CopyDb::new("CREATE TABLE chain(id INTEGER PRIMARY KEY,parent INTEGER,label TEXT);
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<2560)
            INSERT INTO chain SELECT i,i%2560+1,'text' FROM n;");
        let settings: (String,String,String) = sqlx::query_as("SELECT current_setting('server_version'),current_setting('max_locks_per_transaction'),current_setting('max_connections')")
            .fetch_one(&db.admin).await.expect("server settings");
        eprintln!("PostgreSQL version, locks, connections = {settings:?}");
        let start = std::time::Instant::now();
        let report = run(&db,&copy,MAP,&plan(db.wid)).await.expect("full cycle");
        assert_eq!((report.chunks,report.inserted,report.checked),(2560,2560,2560));
        eprintln!("2560 pages loaded and verified in {:?}",start.elapsed());
    }).await;
}

const fn offload(related: bool) -> Kind {
    Kind::OffloadableCiphertext {
        object_key: "object_key",
        ciphertext_hash: "ciphertext_hash",
        lookup: if related {
            Some(ObjectLookup {
                table: "attachment_objects",
                local_key: "id",
                foreign_key: "attachment_id",
            })
        } else {
            None
        },
    }
}

#[test]
fn empty_text_can_be_the_page_cursor_and_a_composite_component() {
    const MAP: &[Mapping] = &[Mapping::copy(
        "pairs",
        "pairs",
        &["k", "v"],
        &[Column::new("k", Kind::Text), Column::new("v", Kind::Text)],
    )];
    let copy = CopyDb::new(
        "CREATE TABLE pairs(k TEXT,v TEXT,PRIMARY KEY(k,v)) WITHOUT ROWID;
        INSERT INTO pairs VALUES('a','a'),('','a'),('a',''),('','');",
    );
    let db = source::Source::open(&copy.0, MAP).expect("schema");
    let mut last = Vec::new();
    for (k, v) in [("", ""), ("", "a"), ("a", ""), ("a", "a")] {
        let page = db.page(&MAP[0], &last, 1, None).expect("one page");
        assert_eq!(page.rows, [[Value::Text(k.into()), Value::Text(v.into())]]);
        last = page.last;
    }
    assert_eq!(db.page(&MAP[0], &last, 1, None).expect("done").scanned, 0);
    assert!(source::check_key(&Value::Blob(Vec::new())).is_ok());
}

#[tokio::test]
async fn jsonb_hash_ignores_object_order_but_preserves_array_order() {
    const COLUMNS: &[Column] = &[
        Column::new("id", Kind::Integer),
        Column::new("payload", Kind::Jsonb),
    ];
    const MAPS: &[Mapping] = &[
        Mapping::copy("original", "original", &["id"], COLUMNS),
        Mapping::copy("reordered", "reordered", &["id"], COLUMNS),
        Mapping::copy("reversed", "reversed", &["id"], COLUMNS),
    ];
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let copy = CopyDb::new(
            r#"
            CREATE TABLE original(id INTEGER PRIMARY KEY,payload TEXT);
            CREATE TABLE reordered(id INTEGER PRIMARY KEY,payload TEXT);
            CREATE TABLE reversed(id INTEGER PRIMARY KEY,payload TEXT);
            INSERT INTO original VALUES(1,
                '{"title":"old","z":[{"beta":0,"a":{"y":2,"x":1},"beta":3},4],"title":"new"}');
            INSERT INTO reordered VALUES(1,
                '{"z":[{"a":{"x":1,"y":2},"beta":3},4],"title":"new"}');
            INSERT INTO reversed VALUES(1,
                '{"z":[4,{"a":{"x":1,"y":2},"beta":3}],"title":"new"}');
        "#,
        );
        db.phase("IMPORTING").await;
        for m in MAPS {
            let table = m.table().expect("fixture name");
            let ddl = format!(
                "CREATE TABLE {table}(wid uuid,id bigint,payload jsonb,PRIMARY KEY(wid,id));
                 SELECT control.protect('{table}'),control.guard('{table}');"
            );
            db.admin.execute(ddl.as_str()).await.expect("target");
        }
        db.admin.execute(PROVISION).await.expect("grant import");
        let plan = plan(db.wid);
        let loaded = run(&db, &copy, MAPS, &plan).await.expect("read back");
        assert_eq!((loaded.inserted, loaded.checked), (3, 3));
        let hashes: Vec<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT source_hash,target_hash FROM control.import_chunk ORDER BY source",
        )
        .fetch_all(&db.admin)
        .await
        .expect("checkpoints");
        assert_eq!(hashes.len(), 3);
        // SQLite evidence is byte-exact. Only the JSONB projection is canonical.
        assert_ne!(hashes[0].0, hashes[1].0);
        assert_eq!(hashes[0].1, hashes[1].1);
        assert_ne!(hashes[0].1, hashes[2].1);
        let last_wins: bool = sqlx::query_scalar(
            "SELECT payload->>'title'='new' AND payload#>>'{z,0,beta}'='3' FROM app.original",
        )
        .fetch_one(&db.admin)
        .await
        .expect("duplicate keys");
        assert!(last_wins);
        let replay = run(&db, &copy, MAPS, &plan).await.expect("verify again");
        assert_eq!((replay.inserted, replay.checked), (0, 3));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn jsonb_numbers_preserve_decimal_digits_and_empty_keys_round_trip() {
    const MAP: &[Mapping] = &[Mapping::copy(
        "numbers",
        "numbers",
        &["k"],
        &[
            Column::new("k", Kind::Text),
            Column::new("payload", Kind::Jsonb),
            Column {
                nullable: true,
                ..Column::new("other", Kind::Jsonb)
            },
        ],
    )];
    for number in ["9007199254740992", "-9007199254740992.0", "1e20"] {
        let copy = CopyDb::new(&format!(
            "CREATE TABLE numbers(k TEXT PRIMARY KEY,payload TEXT,other TEXT);
            INSERT INTO numbers VALUES('a','[{number}]',NULL)"
        ));
        let db = source::Source::open(&copy.0, MAP).expect("source");
        assert!(matches!(
            db.page(&MAP[0], &[], 1, None),
            Err(Error::InvalidSource {
                table: "numbers",
                column: "payload"
            })
        ));
    }
    isolated(|db| async move {
        db.phase("IMPORTING").await;
        db.admin.execute(format!("CREATE TABLE app.numbers(wid uuid,k text,payload jsonb,other jsonb,PRIMARY KEY(wid,k));
            SELECT control.protect('app.numbers'),control.guard('app.numbers');{PROVISION}").as_str()).await.expect("target");
        let copy = CopyDb::new(r#"CREATE TABLE numbers(k TEXT PRIMARY KEY,payload TEXT,other TEXT);
            INSERT INTO numbers VALUES('', '{"nested":[-0.0,1e2,1.0,-0,0.00000001]}',NULL),
                ('a','0.123456789012345678901234567890123456789','null'),
                ('b','-1.20000e-18','{"x":1.00}');"#);
        let report = run(&db,&copy,MAP,&plan(db.wid)).await.expect("numeric round trip");
        assert_eq!((report.inserted,report.checked,report.chunks),(3,3,3));
        let valid:bool = sqlx::query_scalar("SELECT count(*) FILTER(WHERE k='' AND payload->'nested'='[0,100,1,0,1e-8]'::jsonb AND other IS NULL)=1
            AND count(*) FILTER(WHERE k='a' AND payload::text='0.123456789012345678901234567890123456789' AND other='null'::jsonb)=1 FROM app.numbers")
            .fetch_one(&db.admin).await.expect("exact numbers");
        assert!(valid);
    }).await;
}

#[test]
fn empty_cipher_requires_explicit_metadata_on_row_or_unique_related_row() {
    const INLINE: Mapping = Mapping::copy(
        "images",
        "images",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("ciphertext", offload(false)),
            Column::new("object_key", Kind::Text),
            Column::new("ciphertext_hash", Kind::Text),
        ],
    );
    const STRICT: Mapping = Mapping {
        columns: &[
            Column::new("id", Kind::Text),
            Column::new("ciphertext", Kind::Ciphertext),
            Column::new("object_key", Kind::Text),
            Column::new("ciphertext_hash", Kind::Text),
        ],
        ..INLINE
    };
    const LINKED: Mapping = Mapping::copy(
        "files",
        "files",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("ciphertext", offload(true)),
        ],
    );
    let key = Secrets::from_root(&[42; 32], None).expect("synthetic key");
    for (value, good) in [
        ("'a','','obj',hex(zeroblob(32))", true),
        ("'a','','  ',hex(zeroblob(32))", false),
        ("'a','',' obj',hex(zeroblob(32))", false),
        ("'a','','obj ',hex(zeroblob(32))", false),
        ("'a','','o'||char(10)||'bj',hex(zeroblob(32))", false),
        ("'a','bad','obj',hex(zeroblob(32))", false),
        ("'a','','obj','bad'", false),
        ("'a','','obj',NULL", false),
        ("'a','','obj',replace(hex(zeroblob(32)),'0','g')", false),
    ] {
        let copy=CopyDb::new(&format!("CREATE TABLE images(id TEXT PRIMARY KEY,ciphertext TEXT,object_key TEXT,ciphertext_hash TEXT);
            INSERT INTO images VALUES({value});"));
        let db = source::Source::open(&copy.0, &[INLINE]).expect("schema");
        assert!(matches!(db.page(&INLINE, &[], 1, None), Err(Error::Key)));
        assert_eq!(db.page(&INLINE, &[], 1, Some(&key)).is_ok(), good);
        assert!(matches!(
            db.page(&STRICT, &[], 1, Some(&key)),
            Err(Error::Invalid)
        ));
    }
    const OBJECTS: Mapping = Mapping {
        ignored: &["rowid"],
        ..Mapping::copy(
            "attachment_objects",
            "objects",
            &["rowid"],
            &[
                Column::new("attachment_id", Kind::Text),
                Column::new("object_key", Kind::Text),
                Column::new("ciphertext_hash", Kind::Text),
            ],
        )
    };
    let maps = [LINKED, OBJECTS];
    // This time id is a lookup key, not a primary key. Dropping it would
    // still let the lookup succeed, but the target would lose the association.
    let non_pk = CopyDb::new(
        "CREATE TABLE files(pk INTEGER PRIMARY KEY,id TEXT,ciphertext TEXT);
        CREATE TABLE attachment_objects(attachment_id TEXT,object_key TEXT,ciphertext_hash TEXT);",
    );
    const LOST_LOCAL: Mapping = Mapping {
        ignored: &["id"],
        ..Mapping::copy(
            "files",
            "files",
            &["pk"],
            &[
                Column::new("pk", Kind::Integer),
                Column::new("ciphertext", offload(true)),
            ],
        )
    };
    assert!(matches!(
        source::Source::open(&non_pk.0, &[LOST_LOCAL, OBJECTS]),
        Err(Error::Mapping)
    ));
    for (values, good) in [
        ("('a','obj',hex(zeroblob(32)))", true),
        ("('b','obj',hex(zeroblob(32)))", false),
        ("('a',NULL,hex(zeroblob(32)))", false),
        ("('a',CAST(x'ff' AS TEXT),hex(zeroblob(32)))", false),
        (
            "('a','obj',hex(zeroblob(32))),('a','obj',hex(zeroblob(32)))",
            false,
        ),
    ] {
        let copy=CopyDb::new(&format!("CREATE TABLE files(id TEXT PRIMARY KEY,ciphertext TEXT);
            CREATE TABLE attachment_objects(attachment_id TEXT,object_key TEXT,ciphertext_hash TEXT);
            INSERT INTO files VALUES('a',''); INSERT INTO attachment_objects VALUES{values};"));
        let db = source::Source::open(&copy.0, &maps).expect("source");
        assert_eq!(db.page(&LINKED, &[], 1, Some(&key)).is_ok(), good);
        let skipped = [
            LINKED,
            Mapping::omit("attachment_objects", Disposition::Skip),
        ];
        assert!(matches!(
            source::Source::open(&copy.0, &skipped),
            Err(Error::Mapping)
        ));
        const IGNORED: Mapping = Mapping {
            ignored: &["rowid", "ciphertext_hash"],
            columns: &[
                Column::new("attachment_id", Kind::Text),
                Column::new("object_key", Kind::Text),
            ],
            ..OBJECTS
        };
        assert!(matches!(
            source::Source::open(&copy.0, &[LINKED, IGNORED]),
            Err(Error::Mapping)
        ));
    }
    let copy = CopyDb::new(
        "CREATE TABLE files(id TEXT PRIMARY KEY,ciphertext TEXT);
        CREATE TABLE attachment_objects(attachment_id TEXT,object_key TEXT);",
    );
    assert!(matches!(
        source::Source::open(&copy.0, &maps),
        Err(Error::Mapping)
    ));
}

#[tokio::test]
async fn cycle_commits_before_dependent_pages_and_verification_can_pause() {
    const PARENT: &[Mapping] = &[Mapping::copy(
        "z",
        "z",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("a", Kind::Integer),
        ],
    )];
    const CHILD: &[Mapping] = &[
        Mapping::copy(
            "after_cycle",
            "after_cycle",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column::new("a", Kind::Integer),
            ],
        ),
        Mapping::copy(
            "a",
            "a",
            &["id"],
            &[
                Column::new("id", Kind::Integer),
                Column::new("z", Kind::Integer),
            ],
        ),
    ];
    isolated(|db| async move {
        db.phase("IMPORTING").await;
        db.admin.execute(format!("CREATE TABLE app.z(wid uuid,id bigint,a bigint,PRIMARY KEY(wid,id));
            CREATE TABLE app.a(wid uuid,id bigint,z bigint,PRIMARY KEY(wid,id),FOREIGN KEY(wid,z) REFERENCES app.z(wid,id));
            ALTER TABLE app.z ADD FOREIGN KEY(wid,a) REFERENCES app.a(wid,id) DEFERRABLE;
            CREATE TABLE app.after_cycle(wid uuid,id bigint,a bigint,PRIMARY KEY(wid,id),
               FOREIGN KEY(wid,a) REFERENCES app.a(wid,id) DEFERRABLE);
            SELECT control.protect(t::regclass),control.guard(t::regclass) FROM unnest(ARRAY['app.a','app.z','app.after_cycle']) t;
            {PROVISION}").as_str()).await.expect("cycle");
        let first = CopyDb::new("CREATE TABLE a(id INTEGER PRIMARY KEY,z INTEGER); INSERT INTO a VALUES(1,2);
            CREATE TABLE after_cycle(id INTEGER PRIMARY KEY,a INTEGER); INSERT INTO after_cycle VALUES(1,1),(2,1),(3,1);");
        let second = CopyDb::new("CREATE TABLE z(id INTEGER PRIMARY KEY,a INTEGER); INSERT INTO z VALUES(2,1);");
        let files = [Snapshot{path:&first.0,tables:CHILD},Snapshot{path:&second.0,tables:PARENT}];
        let mut plan=plan(db.wid);
        plan.seal=true;
        let mut boundaries=Vec::new();
        assert!(matches!(plan.run(&db.import,&files,|r|{
            boundaries.push(r.inserted);
            r.inserted < 3
        }).await,Err(Error::Interrupted)));
        assert_eq!(boundaries,[2,3]);
        let durable:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.z),
            (SELECT count(*) FROM app.a),(SELECT count(*) FROM app.after_cycle)")
            .fetch_one(&db.admin).await.expect("commits");
        assert_eq!(durable,(1,1,1));
        let mut inserted=0;
        assert!(matches!(plan.run(&db.import,&files,|r|{
            inserted=r.inserted;
            r.checked<2
        }).await,Err(Error::Interrupted)));
        assert_eq!(inserted,2);
        let state:String=sqlx::query_scalar("SELECT state FROM control.import_batch")
            .fetch_one(&db.admin).await.expect("paused");
        assert_eq!(state,"loading");
        let report=plan.run(&db.import,&files,|_|true).await.expect("verified");
        assert_eq!((report.inserted,report.checked,report.verified_tables),(0,5,3));
        assert!(report.sealed);
    }).await;
}

#[tokio::test]
async fn invalid_json_identifies_only_the_source_table_and_column() {
    const MAP: &[Mapping] = &[Mapping::copy(
        "incoming",
        "checked_json",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column::new("valid", Kind::Jsonb),
            Column {
                target: "packed",
                ..Column::new("bad", Kind::Jsonb)
            },
        ],
    )];
    async fn scenario(db: core_store::postgres::fixture::Database) {
        db.phase("IMPORTING").await;
        let ddl=format!("CREATE TABLE app.checked_json(wid uuid,id bigint,valid jsonb,packed jsonb,PRIMARY KEY(wid,id));
            SELECT control.protect('app.checked_json'),control.guard('app.checked_json');{PROVISION}");
        db.admin.execute(ddl.as_str()).await.expect("target");
        for value in [
            r#"{"x":["\u0000"]}"#,
            r#"{"a\u0000b":1}"#,
            r#"{"x":"\u0000","x":"ok"}"#,
            r#"{"value":1e-20000}"#,
            r#"{"huge":1e200000}"#,
        ] {
            let copy =
                CopyDb::new("CREATE TABLE incoming(id INTEGER PRIMARY KEY,valid TEXT,bad TEXT)");
            Connection::open(&copy.0)
                .expect("source")
                .execute("INSERT INTO incoming VALUES(1,'{}',?)", [value])
                .expect("seed");
            let err = run(&db, &copy, MAP, &plan(db.wid))
                .await
                .expect_err("invalid source");
            assert_eq!(
                err,
                Error::InvalidSource {
                    table: "incoming",
                    column: "bad"
                }
            );
            assert_eq!(err.to_string(), "源数据无效（incoming.bad）");
            assert_no_batch(&db.admin).await;
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn changed_plan_cannot_leave_unverified_chunks_or_watermarks() {
    const ITEMS: Mapping = Mapping {
        disposition: Disposition::Split,
        sequence: Some("id"),
        ..Mapping::copy(
            "items",
            "items",
            &["id"],
            &[Column::new("id", Kind::Integer)],
        )
    };
    const EXTRA: Mapping = Mapping {
        target: "extra",
        sequence: None,
        ..ITEMS
    };
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let copy = CopyDb::new(
            "CREATE TABLE items(id INTEGER PRIMARY KEY); INSERT INTO items VALUES(1),(2);",
        );
        db.admin
            .execute(
                format!(
                    "CREATE TABLE app.items(wid uuid,id bigint,PRIMARY KEY(wid,id));
            CREATE TABLE app.extra(LIKE app.items INCLUDING ALL);
            CREATE TABLE app.replaced(LIKE app.items INCLUDING ALL);
            SELECT control.protect(t::regclass),control.guard(t::regclass)
            FROM unnest(ARRAY['app.items','app.extra','app.replaced']) t;
            SELECT control.attach_legacy_seq('app.items','id');{PROVISION}"
                )
                .as_str(),
            )
            .await
            .expect("schema");
        db.phase("IMPORTING").await;
        let mut plan = plan(db.wid);
        let original = run(&db, &copy, &[ITEMS, EXTRA], &plan).await.expect("load");
        assert_eq!(original.chunks, 4);
        plan.seal = true;
        for changed in [
            vec![Mapping::omit("items", Disposition::Skip)],
            vec![Mapping::omit("items", Disposition::Rebuild)],
            vec![ITEMS],
            vec![
                Mapping {
                    sequence: None,
                    ..ITEMS
                },
                EXTRA,
            ],
            vec![
                ITEMS,
                Mapping {
                    target: "replaced",
                    ..EXTRA
                },
            ],
        ] {
            assert!(matches!(
                run(&db, &copy, &changed, &plan).await,
                Err(Error::Integrity)
            ));
        }
        let state: String =
            sqlx::query_scalar("SELECT state FROM control.import_batch WHERE batch_id=$1")
                .bind(original.batch)
                .fetch_one(&db.admin)
                .await
                .expect("batch");
        assert_eq!(state, "loading");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn running_import_rejects_same_workspace_and_releases_on_retry() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        db.phase("IMPORTING").await;
        let copy = CopyDb::new(PREFS);
        let plan = plan(db.wid);
        let files = [copy.snapshot()];
        // A different process holds the server-side lock. Its connection
        // must not prevent a different workspace from starting.
        let mut conn = db.import.acquire().await.expect("dedicated backend");
        conn.close_on_drop();
        let key = target::lock_workspace(&mut conn, db.wid)
            .await
            .expect("external import");
        let mut other = db.import.acquire().await.expect("other backend");
        other.close_on_drop();
        target::lock_workspace(&mut other, Uuid::new_v4())
            .await
            .expect("independent scope");
        let result = plan.run(&db.import, &files, |_| true).await;
        assert!(matches!(result, Err(Error::AlreadyRunning)));
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(key)
            .execute(&mut *conn)
            .await
            .expect("release");
        drop(conn);
        drop(other);

        // Poll the first import to a database wait. The other future must
        // finish before the first can commit, even with the same pool.
        let mut blocker = db.admin.begin().await.expect("blocker");
        blocker
            .execute("LOCK TABLE app.user_preferences IN ACCESS EXCLUSIVE MODE")
            .await
            .expect("lock");
        let first = plan.run(&db.import, &files, |_| true);
        tokio::pin!(first);
        tokio::select! {
            biased;
            _=&mut first=>panic!("first finished before unlock"),
            result=plan.run(&db.import,&files,|_|true)=>assert!(matches!(result,Err(Error::AlreadyRunning))),
        }
        blocker.rollback().await.expect("unblock first");
        assert_eq!(first.await.expect("first").inserted, 3);
        assert_eq!(
            plan.run(&db.import, &files, |_| true)
                .await
                .expect("retry")
                .inserted,
            0
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn cycle_timeout_override_is_local_to_the_component() {
    const COLUMNS: &[Column] = &[Column::new("id", Kind::Integer)];
    const MAP: &[Mapping] = &[
        Mapping {
            defaults: &["limit_seen"],
            ..Mapping::copy("cyclic", "cyclic", &["id"], COLUMNS)
        },
        Mapping {
            defaults: &["limit_seen"],
            ..Mapping::copy("plain", "plain", &["id"], COLUMNS)
        },
    ];
    async fn scenario(db: core_store::postgres::fixture::Database) {
        db.phase("IMPORTING").await;
        let ddl=format!("CREATE TABLE app.cyclic(wid uuid,id bigint,limit_seen interval DEFAULT current_setting('transaction_timeout')::interval,
              PRIMARY KEY(wid,id),FOREIGN KEY(wid,id) REFERENCES app.cyclic(wid,id) DEFERRABLE);
            CREATE TABLE app.plain(wid uuid,id bigint,limit_seen interval DEFAULT current_setting('transaction_timeout')::interval,
              PRIMARY KEY(wid,id),FOREIGN KEY(wid,id) REFERENCES app.cyclic(wid,id));
            SELECT control.protect('app.cyclic'),control.guard('app.cyclic');
            SELECT control.protect('app.plain'),control.guard('app.plain');{PROVISION}");
        db.admin.execute(ddl.as_str()).await.expect("fixtures");
        let copy = CopyDb::new(
            "CREATE TABLE cyclic(id INTEGER PRIMARY KEY); INSERT INTO cyclic VALUES(1);
            CREATE TABLE plain(id INTEGER PRIMARY KEY); INSERT INTO plain VALUES(1);",
        );
        let plan = plan(db.wid);
        let files = [Snapshot {
            path: &copy.0,
            tables: MAP,
        }];
        assert!(matches!(
            plan.run_with_cycle_timeout(&db.import, &files, 0, |_| true)
                .await,
            Err(Error::Mapping)
        ));
        plan.run_with_cycle_timeout(&db.import, &files, 600, |_| true)
            .await
            .expect("cycle override");
        let correct: bool = sqlx::query_scalar(
            "SELECT c.limit_seen=interval '600 seconds' AND p.limit_seen=interval '300 seconds'
            FROM app.cyclic c CROSS JOIN app.plain p",
        )
        .fetch_one(&db.admin)
        .await
        .expect("limits");
        assert!(correct);
    }
    isolated(scenario).await;
}

async fn assert_no_batch(pool: &PgPool) {
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT
        (SELECT count(*) FROM control.import_batch),
        (SELECT count(*) FROM control.import_chunk),
        (SELECT count(*) FROM control.import_watermark)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0, 0));
}

#[test]
fn migration_and_preflight_are_distinct_admin_commands() {
    for expected in [
        "migrate",
        "preflight",
        "verify-secrets",
        "import-preferences",
    ] {
        assert_eq!(
            crate::commands().filter(|cmd| cmd.name == expected).count(),
            1
        );
    }
}

#[tokio::test]
async fn import_only_verifies_bot_scope_and_never_installs_missing_triggers() {
    use core_store::postgres::{Migration, migrate};

    isolated(|db| async move {
        db.phase("IMPORTING").await;
        let plan = plan(db.wid);
        let copy = CopyDb::new(PREFS);
        let files = [copy.snapshot()];
        // Simulate an added domain table after the last versioned migration.
        db.admin.execute("CREATE TABLE app.fixture_scope(wid uuid, bot_id text)").await.unwrap();
        assert!(matches!(plan.run(&db.import, &files, |_| true).await, Err(Error::Integrity)));
        assert_no_batch(&db.admin).await;
        db.admin.execute(
            "SELECT control.register_bot_table('app.fixture_scope','清理','D06 测试新增表的触发器完整性')"
        ).await.unwrap();
        assert!(matches!(plan.run(&db.import, &files, |_| true).await, Err(Error::Integrity)));
        assert_no_batch(&db.admin).await;
        let hooks = "SELECT count(*) FROM pg_trigger WHERE tgrelid='app.fixture_scope'::regclass
                     AND tgfoid='app.bump_bot_scope()'::regprocedure";
        assert_eq!(sqlx::query_scalar::<_, i64>(hooks).fetch_one(&db.admin).await.unwrap(), 0);
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        migrate(&db.admin, Migration::Apply(&path)).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>(hooks).fetch_one(&db.admin).await.unwrap(), 3);
        let report = plan.run(&db.import, &files, |_| true).await.unwrap();
        assert_eq!((report.inserted, report.checked), (3, 3));
    }).await;
}

#[test]
fn a_pool_timeout_is_busy_but_a_closed_pool_is_not() {
    assert_eq!(Error::from(sqlx::Error::PoolTimedOut), Error::Busy);
    assert_eq!(Error::from(sqlx::Error::PoolClosed), Error::Database);
}

#[tokio::test]
async fn busy_import_rolls_back_and_resumes_from_the_original_snapshot() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        db.phase("IMPORTING").await;
        let plan = plan(db.wid);
        let copy = CopyDb::new(PREFS);
        db.admin
            .execute(
                "CREATE FUNCTION app.interrupt_import() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               IF NEW.key='b' THEN RAISE SQLSTATE '57014'; END IF;
               RETURN NEW;
             END $$;
             CREATE TRIGGER test_busy BEFORE INSERT ON app.user_preferences
             FOR EACH ROW EXECUTE FUNCTION app.interrupt_import();",
            )
            .await
            .unwrap();
        let result = plan.run(&db.import, &[copy.snapshot()], |_| true).await;
        assert!(matches!(result, Err(Error::Busy)), "{result:?}");
        let counts: (i64,i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.user_preferences), (SELECT count(*) FROM control.import_chunk)"
        ).fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts, (1, 1));
        db.admin
            .execute("DROP TRIGGER test_busy ON app.user_preferences")
            .await
            .unwrap();
        let report = plan
            .run(&db.import, &[copy.snapshot()], |_| true)
            .await
            .unwrap();
        assert_eq!((report.inserted, report.checked), (2, 3));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn batch_reservation_rolls_back_before_any_durable_work() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        db.phase("IMPORTING").await;
        let plan = plan(db.wid);
        let bad = CopyDb::new(&format!(
            "{PREFS} UPDATE user_preferences SET version=0 WHERE key='a'"
        ));
        assert!(matches!(
            plan.run(&db.import, &[bad.snapshot()], |_| true).await,
            Err(Error::Invalid)
        ));
        assert_no_batch(&db.admin).await;
        let valid = CopyDb::new(PREFS);
        let filtered = Mapping {
            filter: |_| Ok(false),
            ..preferences::TABLES[0]
        };
        let files = [Snapshot {
            path: &valid.0,
            tables: &[filtered],
        }];
        for stop in [0, 1] {
            assert!(matches!(
                plan.run(&db.import, &files, |r| r.verified_tables < stop)
                    .await,
                Err(Error::Interrupted)
            ));
            assert_no_batch(&db.admin).await;
        }
        // Fault at the checkpoint insert, after the corresponding data insert.
        db.admin
            .execute("ALTER TABLE control.import_chunk ADD CONSTRAINT reject_chunk CHECK (rows<1)")
            .await
            .unwrap();
        assert!(
            plan.run(&db.import, &[valid.snapshot()], |_| true)
                .await
                .is_err()
        );
        assert_no_batch(&db.admin).await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.user_preferences")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            0
        );
        db.admin
            .execute("ALTER TABLE control.import_chunk DROP CONSTRAINT reject_chunk")
            .await
            .unwrap();
        assert_eq!(
            plan.run(&db.import, &[valid.snapshot()], |_| true)
                .await
                .unwrap()
                .inserted,
            3
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn abandoned_cut_cannot_bind_or_block_the_new_cut() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        db.phase("IMPORTING").await;
        let copy = CopyDb::new(PREFS);
        let mut plan = plan(db.wid);
        plan.chunk_size = 1;
        // Interrupt cut 1 mid-import so cut 1 leaves partial rows and a loading batch.
        assert!(matches!(
            plan.run(&db.import, &[copy.snapshot()], |r| r.inserted < 1)
                .await,
            Err(Error::Interrupted)
        ));
        let old_batch: Uuid = sqlx::query_scalar(
            "SELECT batch_id FROM control.import_batch WHERE wid=$1 AND state='loading'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        // one_loading_batch is unique per wid (not per cut), so even direct admin
        // insertion of a second loading row for another cut must fail with 23505.
        let dup_loading = sqlx::query(
            "INSERT INTO control.import_batch
             VALUES($1,gen_random_uuid(),decode(repeat('cd',32),'hex'),'other',gen_random_uuid(),2,'loading')",
        )
        .bind(db.wid)
        .execute(&db.admin)
        .await
        .expect_err("one_loading_batch must enforce at most one loading batch per wid");
        assert_eq!(
            dup_loading
                .as_database_error()
                .and_then(|e| e.code())
                .as_deref(),
            Some("23505")
        );
        let different = Plan {
            version: "different",
            ..plan
        };
        assert!(matches!(
            different
                .run(&db.import, &[copy.snapshot()], |_| true)
                .await,
            Err(Error::BatchConflict)
        ));

        // Path A (P0-1): abandoning cut 1 by switching to a new (cut_id, cut_epoch)
        // must still block both SHADOW and RUST_ACTIVE activation on this database.
        let orig_cut: Uuid =
            sqlx::query_scalar("SELECT cut_id FROM control.authority WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let next_cut = Uuid::new_v4();
        for phase in ["SHADOW", "RUST_ACTIVE"] {
            let err = sqlx::query(
                "UPDATE control.authority SET cut_id=$2, cut_epoch=2, phase=$3, owner_boot=NULL WHERE wid=$1",
            )
            .bind(db.wid)
            .bind(next_cut)
            .bind(phase)
            .execute(&db.admin)
            .await
            .expect_err(&format!("Path A must block switching to {phase}"));
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("P7001")
            );
        }

        // Path B (P0-1): advancing to a new (cut_id, cut_epoch) in IMPORTING and
        // attempting to start a new batch on the same wid must be rejected with "请换新库".
        sqlx::query(
            "UPDATE control.authority SET cut_id=$2, cut_epoch=2, phase='IMPORTING' WHERE wid=$1",
        )
        .bind(db.wid)
        .bind(next_cut)
        .execute(&db.admin)
        .await
        .unwrap();
        let reused = plan
            .run(&db.import, &[copy.snapshot()], |_| true)
            .await
            .expect_err("Path B must reject starting a batch on a reused wid");
        assert_eq!(reused, Error::NewDatabaseRequired);
        assert!(
            reused.to_string().contains("请换新库"),
            "unexpected message: {reused}"
        );
        // Old batch also cannot bind under the new cut.
        let mut tx = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(
            sqlx::query("SELECT control.bind_batch($1)")
                .bind(old_batch)
                .execute(&mut *tx)
                .await
                .is_err()
        );
        tx.rollback().await.unwrap();

        // Resuming on the original cut still works and seals cleanly.
        sqlx::query(
            "UPDATE control.authority SET cut_id=$2, cut_epoch=1, phase='IMPORTING' WHERE wid=$1",
        )
        .bind(db.wid)
        .bind(orig_cut)
        .execute(&db.admin)
        .await
        .unwrap();
        plan.seal = true;
        let sealed = plan
            .run(&db.import, &[copy.snapshot()], |_| true)
            .await
            .unwrap();
        assert_eq!(sealed.batch, old_batch);
        assert!(sealed.sealed);
        assert_eq!(sealed.inserted, 2);

        // Even after sealing cut 1, switching authority to a new cut on the same wid
        // must fail both activation (SHADOW/RUST_ACTIVE) and new import (P7003 "请换新库").
        for phase in ["SHADOW", "RUST_ACTIVE"] {
            let err = sqlx::query(
                "UPDATE control.authority SET cut_id=$2, cut_epoch=2, phase=$3, owner_boot=NULL WHERE wid=$1",
            )
            .bind(db.wid)
            .bind(next_cut)
            .bind(phase)
            .execute(&db.admin)
            .await
            .expect_err(&format!("mismatched sealed cut must block {phase}"));
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("P7001")
            );
        }
        sqlx::query(
            "UPDATE control.authority SET cut_id=$2, cut_epoch=2, phase='IMPORTING' WHERE wid=$1",
        )
        .bind(db.wid)
        .bind(next_cut)
        .execute(&db.admin)
        .await
        .unwrap();
        let reused_sealed = plan
            .run(&db.import, &[copy.snapshot()], |_| true)
            .await
            .expect_err("sealed prior cut must also require a fresh database");
        assert_eq!(reused_sealed, Error::NewDatabaseRequired);
        assert!(reused_sealed.to_string().contains("请换新库"));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn verify_page_check_uses_indexed_probes_on_20k_rows() {
    const ITEMS: &[Mapping] = &[
        Mapping::copy(
            "big_items",
            "app.big_items",
            &["id"],
            &[
                Column::new("id", Kind::Text),
                Column::new("body", Kind::Text),
            ],
        ),
        Mapping::copy(
            "big_pairs",
            "app.big_pairs",
            &["a", "b"],
            &[
                Column::new("a", Kind::Text),
                Column::new("b", Kind::Integer),
                Column::new("body", Kind::Text),
            ],
        ),
    ];
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let copy = CopyDb::new(
            "CREATE TABLE big_items(id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE big_pairs(a TEXT NOT NULL, b INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(a, b));
             WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<20000)
             INSERT INTO big_items SELECT printf('item-%06d', i), 'payload-'||i FROM n;
             WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<20000)
             INSERT INTO big_pairs SELECT printf('g-%03d', i%200), i, 'pair-'||i FROM n;",
        );
        db.phase("IMPORTING").await;
        db.admin
            .execute(
                format!(
                    "CREATE TABLE app.big_items(wid uuid, id text, body text, PRIMARY KEY(wid, id));
                     CREATE TABLE app.big_pairs(wid uuid, a text, b bigint, body text, PRIMARY KEY(wid, a, b));
                     SELECT control.protect('app.big_items'), control.guard('app.big_items');
                     SELECT control.protect('app.big_pairs'), control.guard('app.big_pairs');
                     {PROVISION}"
                )
                .as_str(),
            )
            .await
            .unwrap();
        let mut plan = plan(db.wid);
        plan.chunk_size = 256;
        // First run loads and verifies BEFORE ANALYZE (the real cutover path).
        let report = run(&db, &copy, ITEMS, &plan).await.unwrap();
        assert_eq!((report.inserted, report.checked), (40000, 40000));
        db.admin
            .execute("SELECT pg_stat_force_next_flush()")
            .await
            .unwrap();
        for name in ["big_items", "big_pairs"] {
            let (seq_scan, seq_tup_read, idx_scan, idx_tup_fetch): (i64, i64, i64, i64) =
                sqlx::query_as(
                    "SELECT coalesce(seq_scan,0), coalesce(seq_tup_read,0),
                            coalesce(idx_scan,0), coalesce(idx_tup_fetch,0)
                     FROM pg_stat_user_tables WHERE schemaname='app' AND relname=$1",
                )
                .bind(name)
                .fetch_one(&db.admin)
                .await
                .unwrap();
            eprintln!(
                "verify stats BEFORE ANALYZE {name}: seq_scan={seq_scan} seq_tup_read={seq_tup_read} idx_scan={idx_scan} idx_tup_fetch={idx_tup_fetch}"
            );
            // Before ANALYZE the planner may read the still empty table once by a
            // sequential scan (0 rows), so only the rows read are bounded here.
            assert!(
                seq_tup_read <= 20_000,
                "{name} (pre-ANALYZE) seq scanned during check: seq_scan={seq_scan} seq_tup_read={seq_tup_read}"
            );
            assert!(
                idx_tup_fetch <= 40_000,
                "{name} (pre-ANALYZE) full-table index/bitmap scan during check: idx_scan={idx_scan} idx_tup_fetch={idx_tup_fetch}"
            );
        }
        // Now ANALYZE both tables, reset stats, and run verify-only resume so only Table::check + Table::verify execute.
        db.admin
            .execute("ANALYZE app.big_items; ANALYZE app.big_pairs; SELECT pg_stat_reset();")
            .await
            .unwrap();
        let report2 = run(&db, &copy, ITEMS, &plan).await.unwrap();
        assert_eq!((report2.inserted, report2.checked), (0, 40000));
        db.admin
            .execute("SELECT pg_stat_force_next_flush()")
            .await
            .unwrap();
        for name in ["big_items", "big_pairs"] {
            let (seq_scan, seq_tup_read, idx_scan, idx_tup_fetch): (i64, i64, i64, i64) =
                sqlx::query_as(
                    "SELECT coalesce(seq_scan,0), coalesce(seq_tup_read,0),
                            coalesce(idx_scan,0), coalesce(idx_tup_fetch,0)
                     FROM pg_stat_user_tables WHERE schemaname='app' AND relname=$1",
                )
                .bind(name)
                .fetch_one(&db.admin)
                .await
                .unwrap();
            eprintln!(
                "verify stats AFTER ANALYZE {name}: seq_scan={seq_scan} seq_tup_read={seq_tup_read} idx_scan={idx_scan} idx_tup_fetch={idx_tup_fetch}"
            );
            assert!(
                seq_scan <= 1 && seq_tup_read <= 20_000,
                "{name} (post-ANALYZE) seq scanned during check: seq_scan={seq_scan} seq_tup_read={seq_tup_read}"
            );
            assert!(
                idx_tup_fetch <= 40_000,
                "{name} (post-ANALYZE) excessive index heap fetches during check: idx_scan={idx_scan} idx_tup_fetch={idx_tup_fetch}"
            );
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn unsealed_import_batch_blocks_activation_for_every_role() {
    use core_store::{Store, WriteTx, postgres::fixture::call, test_support::workspace};
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let copy = CopyDb::new(PREFS);

        // 1. Fresh empty workspace (no import_batch) activates in SHADOW and RUST_ACTIVE normally.
        db.phase("SHADOW").await;
        db.phase("RUST_ACTIVE").await;
        // An already-active workspace must never be able to start an import
        // (neither before its first write nor after).
        assert!(
            plan(db.wid)
                .run(&db.import, &[copy.snapshot()], |_| true)
                .await
                .is_err(),
            "active workspace before first write must reject start_batch"
        );
        db.phase("SHADOW").await;
        assert!(
            plan(db.wid)
                .run(&db.import, &[copy.snapshot()], |_| true)
                .await
                .is_err(),
            "SHADOW workspace must reject start_batch"
        );
        db.phase("RUST_ACTIVE").await;
        let ctx = workspace(db.wid, 1).0;
        let fresh_store = db.fresh_store().await;
        let _fence = ctx
            .claim(&fresh_store, &call())
            .await
            .expect("empty workspace claim");
        // Claiming write ownership advances authority.epoch to 1 even before
        // the first business write (first_write_at IS NULL). Flipping back to
        // IMPORTING without any business write must still reject start_batch.
        let (epoch_before_write, first_write): (i64, Option<String>) = sqlx::query_as(
            "SELECT epoch, first_write_at::text FROM control.authority WHERE wid=$1",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!((epoch_before_write, first_write), (1, None));
        sqlx::query("DELETE FROM control.lease WHERE wid=$1")
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
        sqlx::query("UPDATE control.authority SET phase='IMPORTING', owner_boot=NULL WHERE wid=$1")
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
        assert!(
            plan(db.wid)
                .run(&db.import, &[copy.snapshot()], |_| true)
                .await
                .is_err(),
            "claimed workspace (epoch>0, first_write_at IS NULL) must reject start_batch even in IMPORTING"
        );
        // Re-activate, perform a real business write (setting first_write_at),
        // and confirm start_batch remains blocked afterwards as well.
        db.phase("RUST_ACTIVE").await;
        let fresh_store = db.fresh_store().await;
        let fence = ctx
            .claim(&fresh_store, &call())
            .await
            .expect("reclaim after rejected import");
        db.seed(
            &fresh_store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        fresh_store
            .write(&ctx, &fence)
            .await
            .expect("empty workspace write")
            .commit()
            .await
            .expect("empty workspace commit");
        // Even if phase were moved back to IMPORTING after first_write_at is set,
        // start_batch still refuses to import into an already-written workspace.
        sqlx::query("DELETE FROM control.lease WHERE wid=$1")
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
        sqlx::query("UPDATE control.authority SET phase='IMPORTING', owner_boot=NULL WHERE wid=$1")
            .bind(db.wid)
            .execute(&db.admin)
            .await
            .unwrap();
        assert!(
            plan(db.wid)
                .run(&db.import, &[copy.snapshot()], |_| true)
                .await
                .is_err(),
            "workspace with first_write_at must reject start_batch even in IMPORTING"
        );
    }
    isolated(scenario).await;

    async fn import_guard_scenario(db: core_store::postgres::fixture::Database) {
        // 2. Fresh empty workspace enters IMPORTING, imports partially, and interrupts before sealing.
        db.phase("IMPORTING").await;
        let copy = CopyDb::new(PREFS);
        let mut plan = plan(db.wid);
        plan.seal = false;
        assert!(matches!(
            plan.run(&db.import, &[copy.snapshot()], |r| r.inserted < 1)
                .await,
            Err(Error::Interrupted)
        ));
        let state: String = sqlx::query_scalar(
            "SELECT state FROM control.import_batch WHERE wid=$1 AND cut_id=$2 AND cut_epoch=1",
        )
        .bind(db.wid)
        .bind(db.cut)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(state, "loading");

        // 3. Both SHADOW and RUST_ACTIVE must be blocked by guard_authority_activation (P7001),
        //    both on the same cut AND when attempting to switch to a new cut (Path A).
        for phase in ["SHADOW", "RUST_ACTIVE"] {
            let err =
                sqlx::query("UPDATE control.authority SET phase=$2, owner_boot=NULL WHERE wid=$1")
                    .bind(db.wid)
                    .bind(phase)
                    .execute(&db.admin)
                    .await
                    .expect_err(&format!("unsealed batch must block switch to {phase}"));
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("P7001")
            );
            let err_new_cut = sqlx::query(
                "UPDATE control.authority SET phase=$2, cut_id=gen_random_uuid(), cut_epoch=2, owner_boot=NULL WHERE wid=$1",
            )
            .bind(db.wid)
            .bind(phase)
            .execute(&db.admin)
            .await
            .expect_err(&format!("unsealed batch must block switch to {phase} even with new cut"));
            assert_eq!(
                err_new_cut
                    .as_database_error()
                    .and_then(|e| e.code())
                    .as_deref(),
                Some("P7001")
            );
        }

        // 4. Resume and seal on the same cut; then both SHADOW and RUST_ACTIVE succeed.
        plan.seal = true;
        let sealed = plan
            .run(&db.import, &[copy.snapshot()], |_| true)
            .await
            .expect("resume and seal");
        assert!(sealed.sealed);
        db.phase("SHADOW").await;
        db.phase("RUST_ACTIVE").await;

        // 5. Once activated, runtime & edge can claim and bind_writer, and no new import can start.
        assert!(
            plan.run(&db.import, &[copy.snapshot()], |_| true)
                .await
                .is_err(),
            "activated workspace must reject start_batch"
        );
        for (label, pool) in [("runtime", &db.runtime), ("edge", &db.edge)] {
            sqlx::query("DELETE FROM control.lease WHERE wid=$1")
                .bind(db.wid)
                .execute(&db.admin)
                .await
                .unwrap();
            sqlx::query("UPDATE control.authority SET owner_boot=NULL WHERE wid=$1")
                .bind(db.wid)
                .execute(&db.admin)
                .await
                .unwrap();
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(db.wid.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            let boot = Uuid::new_v4();
            let ep: i64 = sqlx::query_scalar("SELECT control.claim($1, 1, $2)")
                .bind(db.cut)
                .bind(boot)
                .fetch_one(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("{label} claim after seal: {e}"));
            sqlx::query("SELECT control.bind_writer($1, 1, $2, $3)")
                .bind(db.cut)
                .bind(boot)
                .bind(ep)
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("{label} bind_writer after seal: {e}"));
            tx.commit().await.unwrap();
        }
    }
    isolated(import_guard_scenario).await;
}

/// Every column of the old schema must be imported or ignored on purpose.
#[test]
fn every_column_of_the_old_schema_is_declared() {
    let db = CopyDb::new(include_str!("../../../../fixtures/legacy/schema-143.sql"));
    let conn = Connection::open(&db.0).unwrap();
    let sources = |sql: &str, arg: &str| -> BTreeSet<String> {
        let mut rows = conn.prepare(sql).unwrap();
        let rows = rows.query_map([arg], |r| r.get(0)).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    };
    // The public data and the workspace open the same file in two plans.
    let (mut public, mut workspace) = (vec![], vec![]);
    for &(domain, maps) in catalog::DOMAINS {
        if std::ptr::eq(maps, crate::mapping::conversations::sessions::PROJECTIONS) {
            continue;
        }
        if domain == "D18" || std::ptr::eq(maps, crate::mapping::identity::TABLES) {
            public.extend_from_slice(maps);
        } else {
            workspace.extend_from_slice(maps);
        }
    }
    let mut wrong = vec![];
    for m in public.iter().chain(&workspace).filter(|m| !m.omitted()) {
        let columns = sources("SELECT name FROM pragma_table_xinfo(?)", m.source);
        let inputs: BTreeSet<_> = m.inputs().into_iter().map(str::to_owned).collect();
        for c in columns
            .symmetric_difference(&inputs)
            .filter(|c| *c != "rowid")
        {
            wrong.push(format!("{}.{c}", m.source));
        }
    }
    assert!(wrong.is_empty(), "undeclared or unknown columns: {wrong:?}");
    // The memory domain (D27) is the only one not merged yet.
    let known: BTreeSet<_> = public.iter().chain(&workspace).map(|m| m.source).collect();
    let tables = sources(
        "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE ?",
        "sqlite_%",
    );
    for table in tables.iter().filter(|t| !known.contains(t.as_str())) {
        assert!(
            ["memory", "memories", "topic", "episode"]
                .iter()
                .any(|w| table.contains(w))
                || [
                    "assistant_working_notes",
                    "resident_shortened",
                    "task_recall"
                ]
                .contains(&table.as_str()),
            "table {table} belongs to no domain"
        );
    }
    for (name, mut maps) in [("public", public), ("workspace", workspace)] {
        let own: BTreeSet<_> = maps.iter().map(|m| m.source).collect();
        let rest = tables.iter().filter(|t| !own.contains(t.as_str()));
        maps.extend(rest.map(|t| Mapping::omit(t.clone().leak(), Disposition::Rebuild)));
        if let Err(e) = source::Source::open(&db.0, &maps) {
            panic!("the {name} plan refuses the old schema: {e:?}");
        }
    }
}

#[tokio::test]
async fn all_domains_mappings_pass_plan_checks_without_duplicates_or_omissions() {
    use std::fmt::Write as _;

    // 1. Validate the entire registered domain catalog together.
    catalog::validate(catalog::DOMAINS).expect("all registered domains pass catalog validation");

    // 2. Verify no duplicate (source, target) pairs and no duplicate non-Merge target tables.
    let mut seen_pairs = BTreeSet::new();
    let mut target_writers: BTreeMap<String, Vec<(&str, &str, Disposition)>> = BTreeMap::new();
    let mut source_targets: BTreeMap<&str, BTreeSet<(&str, &str, bool)>> = BTreeMap::new();
    for &(domain, maps) in catalog::DOMAINS {
        for m in maps {
            assert!(
                seen_pairs.insert((m.source, m.target)),
                "duplicate (source, target) mapping: ({}, {}) in {domain}",
                m.source,
                m.target
            );
            source_targets
                .entry(m.source)
                .or_default()
                .insert((domain, m.target, m.omitted()));
            if !m.omitted() {
                let table = m.table().expect("valid target identifier");
                target_writers
                    .entry(table)
                    .or_default()
                    .push((domain, m.source, m.disposition));
            }
        }
    }
    for (target, writers) in &target_writers {
        if writers.len() > 1 {
            assert!(
                writers.iter().all(|(_, _, d)| *d == Disposition::Merge),
                "target {target} claimed by multiple non-Merge mappings: {writers:?}"
            );
        }
    }
    for (src, dests) in &source_targets {
        assert!(!dests.is_empty(), "source {src} has no destination");
    }

    // Helper to build a synthetic SQLite snapshot whose schema matches a mapping slice.
    let build_sqlite = |maps: &[Mapping], with_ledger: bool| -> CopyDb {
        let mut by_source: BTreeMap<&str, Vec<&Mapping>> = BTreeMap::new();
        for m in maps {
            by_source.entry(m.source).or_default().push(m);
        }
        let mut ddl = String::new();
        for (source, group) in &by_source {
            if *source == "schema_migrations" {
                ddl.push_str(
                    "CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY);
                     INSERT INTO schema_migrations VALUES(143);\n",
                );
                continue;
            }
            if let Some(first) = group.iter().find(|m| !m.omitted()) {
                let cols: Vec<&str> = first
                    .inputs()
                    .into_iter()
                    .filter(|c| *c != "rowid")
                    .collect();
                for other in group.iter().filter(|m| !m.omitted()) {
                    let other_cols: BTreeSet<&str> = other
                        .inputs()
                        .into_iter()
                        .filter(|c| *c != "rowid")
                        .collect();
                    let first_cols: BTreeSet<&str> = cols.iter().copied().collect();
                    assert_eq!(
                        first_cols, other_cols,
                        "split projections for {source} disagree on source columns"
                    );
                }
                let col_defs = cols.iter().map(|c| quote(c)).collect::<Vec<_>>().join(",");
                if first.keys == ["rowid"] {
                    let _ = writeln!(ddl, "CREATE TABLE {}({col_defs});", quote(source));
                } else {
                    let pk = first
                        .keys
                        .iter()
                        .map(|k| quote(k))
                        .collect::<Vec<_>>()
                        .join(",");
                    let _ = writeln!(
                        ddl,
                        "CREATE TABLE {}({col_defs},PRIMARY KEY({pk}));",
                        quote(source)
                    );
                }
            } else {
                let _ = writeln!(ddl, "CREATE TABLE {}(id TEXT);", quote(source));
            }
        }
        if with_ledger && !by_source.contains_key("schema_migrations") {
            ddl.push_str(
                "CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY);
                 INSERT INTO schema_migrations VALUES(143);\n",
            );
        }
        CopyDb::new(&ddl)
    };

    let secrets = Secrets::from_root(&[42; 32], None).expect("synthetic key");
    let runtime_maps = crate::mapping::conversations::sessions::PROJECTIONS;
    let runtime_db = build_sqlite(runtime_maps, false);

    // 3. Combined all-domains TABLES plan (puts identity::TABLES + todos::TABLES + vault::TABLES
    //    and every other domain's TABLES in the exact same core.db snapshot).
    let combined_tables: Vec<Mapping> = catalog::DOMAINS
        .iter()
        .filter(|(d, maps)| {
            !(*d == "D02" && std::ptr::eq(*maps, crate::mapping::identity::WORKSPACE))
                && !std::ptr::eq(*maps, runtime_maps)
        })
        .flat_map(|(_, maps)| maps.iter().copied())
        .collect();
    let combined_core = build_sqlite(&combined_tables, true);
    // Insert both an onboarding preference and a regular workspace preference to verify
    // Split routing partitions user_preferences without drops or duplicates.
    Connection::open(&combined_core.0)
        .unwrap()
        .execute_batch(
            "INSERT INTO user_preferences VALUES
                ('user.nickname.onboarding','{\"pending\":true}',1,10),
                ('todo.dailyPanel','{\"enabled\":false}',1,11);",
        )
        .unwrap();
    let combined_plan = Plan {
        wid: Uuid::new_v4(),
        version: "all-domains-combined",
        chunk_size: 64,
        secrets: Some(&secrets),
        seal: false,
    };
    let combined_files = [
        Snapshot {
            path: &combined_core.0,
            tables: &combined_tables,
        },
        Snapshot {
            path: &runtime_db.0,
            tables: runtime_maps,
        },
    ];
    let inspected = Import::inspect(&combined_plan, &combined_files)
        .expect("combined all-domains plan must pass Import::inspect");
    let pref_maps: Vec<&Mapping> = combined_tables
        .iter()
        .filter(|m| m.source == "user_preferences")
        .collect();
    assert_eq!(
        pref_maps.len(),
        2,
        "expected D02 and D10 user_preferences split"
    );
    let mut routed: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for m in pref_maps {
        let page = inspected.sources[0]
            .0
            .page(m, &[], 10, Some(&secrets))
            .expect("read user_preferences split");
        for row in page.rows {
            if let Value::Text(k) = &row[0] {
                routed.entry(k.clone()).or_default().push(m.target);
            }
        }
    }
    assert_eq!(
        routed.get("user.nickname.onboarding").map(Vec::as_slice),
        Some(&["control.user_preferences"][..])
    );
    assert_eq!(
        routed.get("todo.dailyPanel").map(Vec::as_slice),
        Some(&["user_preferences"][..])
    );

    // 4. Workspace W combined plan (identity::WORKSPACE + all workspace domains + PROJECTIONS).
    let workspace_tables: Vec<Mapping> = catalog::DOMAINS
        .iter()
        .filter(|(d, maps)| {
            // D18 lives on G beside the other shared identity tables.
            *d != "D18"
                && !(*d == "D02" && std::ptr::eq(*maps, crate::mapping::identity::TABLES))
                && !std::ptr::eq(*maps, runtime_maps)
        })
        .flat_map(|(_, maps)| maps.iter().copied())
        .collect();
    let workspace_core = build_sqlite(&workspace_tables, true);
    let workspace_files = [
        Snapshot {
            path: &workspace_core.0,
            tables: &workspace_tables,
        },
        Snapshot {
            path: &runtime_db.0,
            tables: runtime_maps,
        },
    ];
    Import::inspect(&combined_plan, &workspace_files)
        .expect("workspace W combined plan must pass Import::inspect");

    // 5. Verify every non-omitted mapping in catalog::DOMAINS against real migrated PG tables & FKs.
    async fn check_pg(db: core_store::postgres::fixture::Database) {
        let mut conn = db.admin.acquire().await.unwrap();
        let mut target_names = BTreeSet::new();
        let mut rebuildable = BTreeSet::new();
        for &(domain, maps) in catalog::DOMAINS {
            for (idx, m) in maps.iter().enumerate() {
                if m.omitted() {
                    continue;
                }
                let mut table = target::Table::new(idx);
                table.prepare(&mut conn, m).await.unwrap_or_else(|e| {
                    panic!(
                        "PG Table::prepare failed for {domain} {} -> {}: {e:?}",
                        m.source, m.target
                    )
                });
                let name = m.table().unwrap();
                if m.rebuildable.is_some() {
                    rebuildable.insert(name.clone());
                }
                target_names.insert(name);
            }
        }
        target::Destination::order(&mut conn, target_names.into_iter().collect(), &rebuildable)
            .await
            .expect("all registered domain targets must form a valid FK load order");
    }
    isolated(check_pg).await;
}

#[tokio::test]
async fn import_backfills_missing_bot_inboxes_on_seal_and_survives_resume() {
    use core_store::{postgres::fixture::call, test_support::workspace};

    async fn scenario(db: core_store::postgres::fixture::Database) {
        let copy = CopyDb::new(
            "CREATE TABLE users(
                id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                version INTEGER NOT NULL,
                nickname TEXT,
                email TEXT
             );
             CREATE TABLE bots(
                id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL,
                owner_user_id TEXT NOT NULL,
                name TEXT NOT NULL,
                instructions TEXT NOT NULL,
                model_connection_id TEXT,
                model_id TEXT,
                status TEXT NOT NULL,
                legacy_id TEXT,
                created_at INTEGER NOT NULL,
                version INTEGER NOT NULL,
                memory_epoch INTEGER NOT NULL
             );
             CREATE TABLE agent_inboxes(
                bot_id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL,
                owner_user_id TEXT NOT NULL,
                active_task_id TEXT,
                read_seq INTEGER NOT NULL,
                next_seq INTEGER NOT NULL
             );
             CREATE TABLE agent_routines(
                id TEXT PRIMARY KEY,
                bot_id TEXT NOT NULL,
                name TEXT NOT NULL,
                prompt TEXT NOT NULL,
                schedule_kind TEXT NOT NULL,
                interval_ms INTEGER,
                local_time TEXT,
                time_zone TEXT NOT NULL,
                enabled INTEGER NOT NULL,
                next_due_at INTEGER,
                version INTEGER NOT NULL,
                created_at INTEGER NOT NULL,
                task_kind TEXT NOT NULL,
                run_at INTEGER,
                deleted_at INTEGER
             );
             INSERT INTO users VALUES('local-owner','Owner','active',1,1,NULL,NULL);
             INSERT INTO bots VALUES
                ('b1','personal','local-owner','HasInbox','',NULL,NULL,'active',NULL,10,1,0),
                ('b2','personal','local-owner','NoInbox','',NULL,NULL,'active',NULL,11,1,0);
             INSERT INTO agent_inboxes VALUES
                ('b1','personal','local-owner',NULL,3,9);
             INSERT INTO agent_routines VALUES
                ('r-legacy','b2','daily','check','interval',60000,NULL,'UTC',1,100,1,1,'monitor',NULL,NULL);",
        );
        let users_map = *crate::mapping::identity::WORKSPACE
            .iter()
            .find(|m| m.source == "users")
            .unwrap();
        let bots_map = *crate::mapping::bots::TABLES
            .iter()
            .find(|m| m.source == "bots")
            .unwrap();
        let inbox_map = *crate::mapping::conversations::TABLES
            .iter()
            .find(|m| m.source == "agent_inboxes")
            .unwrap();
        let routines_map = *crate::mapping::routines::TABLES
            .iter()
            .find(|m| m.source == "agent_routines")
            .unwrap();
        let tables = [users_map, bots_map, inbox_map, routines_map];
        let snap = [Snapshot {
            path: &copy.0,
            tables: &tables,
        }];

        db.phase("IMPORTING").await;

        // First pass unsealed: backfills b2's inbox right after app.inbox so b2's legacy
        // agent_routines row satisfies cross_agent_routines_bot_id, and passes exact verify.
        let mut plan = Plan {
            wid: db.wid,
            version: "bot-inbox-backfill",
            chunk_size: 8,
            secrets: None,
            seal: false,
        };
        let unsealed = plan.run(&db.import, &snap, |_| true).await.unwrap();
        assert!(!unsealed.sealed);
        assert_eq!(unsealed.verified_tables, 4);

        // Second pass seals: resumes idempotently without re-inserting or failing verify.
        plan.seal = true;
        let sealed = plan.run(&db.import, &snap, |_| true).await.unwrap();
        assert!(sealed.sealed);
        assert_eq!(sealed.inserted, 0);

        let rows: Vec<(String, String, String, i64, i64)> = sqlx::query_as(
            "SELECT bot_id,owner_id,workspace_id,read_seq,next_seq
             FROM app.inbox WHERE wid=$1 ORDER BY bot_id",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            rows,
            vec![
                ("b1".into(), "local-owner".into(), "personal".into(), 3, 9),
                ("b2".into(), "local-owner".into(), "personal".into(), 0, 1),
            ]
        );
        let events: i64 = sqlx::query_scalar("SELECT count(*) FROM app.sync_event WHERE wid=$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(events, 0);

        // Activate and verify b2 can immediately receive a new agent_routines row without chatting.
        db.phase("RUST_ACTIVE").await;
        let store = db.fresh_store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid()) ON CONFLICT DO NOTHING;
             INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
             VALUES(app.current_wid(),'r-b2','b2','daily','check','interval',60000,'UTC',1,100,1,1,'monitor')",
        )
        .await;
    }
    isolated(scenario).await;
}
