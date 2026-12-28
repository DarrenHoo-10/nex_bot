use super::*;
use core_store::postgres::fixture::{Database, call};
use core_store::test_support::workspace;

const NOTES: Mapping = Mapping {
    filter: |row| Ok(row.get("key")? != &Value::Text("skip".into())),
    ..Mapping::copy(
        "notes",
        "notes",
        &["scope", "key"],
        &[
            Column::new("scope", Kind::Text),
            Column::new("key", Kind::Text),
            Column::legacy_seq(),
        ],
    )
};

#[test]
fn rowid_is_optional_and_never_silently_shadowed() {
    for schema in [
        "CREATE TABLE notes(scope TEXT,key TEXT,PRIMARY KEY(scope,key)) WITHOUT ROWID",
        "CREATE TABLE notes(scope TEXT,key TEXT,rowid INTEGER,PRIMARY KEY(scope,key))",
        "CREATE TABLE notes(scope TEXT,key TEXT,RoWiD INTEGER,PRIMARY KEY(scope,key))",
    ] {
        let copy = CopyDb::new(schema);
        assert!(matches!(
            source::Source::open(&copy.0, &[NOTES]),
            Err(Error::Mapping)
        ));
    }
    let copy = CopyDb::new(
        "CREATE TABLE notes(scope TEXT,key TEXT,PRIMARY KEY(scope,key));
        INSERT INTO notes(rowid,scope,key) VALUES(20,'','b'),(-5,'','c'),(0,'','a')",
    );
    let db = source::Source::open(&copy.0, &[NOTES]).expect("implicit rowid");
    let mut cursor = Vec::new();
    for expected in [0, 20, -5] {
        let page = db.page(&NOTES, &cursor, 1, None).expect("keyset");
        assert_eq!(page.rows[0][2], Value::Integer(expected));
        cursor = page.last;
    }
    assert_eq!(db.page(&NOTES, &cursor, 1, None).expect("end").scanned, 0);
    let ambiguous = Mapping {
        sequence: Some("key"),
        ..NOTES
    };
    assert!(matches!(
        source::Source::open(&copy.0, &[ambiguous]),
        Err(Error::Mapping)
    ));
}

#[tokio::test]
async fn rowid_resume_seal_and_runtime_continue_above_both_watermarks() {
    const MAPS: &[Mapping] = &[
        NOTES,
        Mapping {
            sequence: Some("rowid"),
            ..Mapping::copy(
                "history",
                "history",
                &["id"],
                &[
                    Column::new("id", Kind::Integer),
                    Column {
                        target: "legacy_seq",
                        ..Column::new("rowid", Kind::InternalI64)
                    },
                ],
            )
        },
        Mapping::copy(
            "empty_log",
            "empty_log",
            &["id"],
            &[Column::new("id", Kind::Integer), Column::legacy_seq()],
        ),
    ];
    async fn scenario(db: Database) {
        let copy=CopyDb::new("CREATE TABLE notes(scope TEXT,key TEXT,PRIMARY KEY(scope,key));
            INSERT INTO notes(rowid,scope,key) VALUES(20,'','b'),(-5,'','c'),(0,'','a'),(44,'','skip');
            CREATE TABLE history(id INTEGER PRIMARY KEY AUTOINCREMENT);
            INSERT INTO history VALUES(1),(50); DELETE FROM history WHERE id=50;
            CREATE TABLE empty_log(id INTEGER PRIMARY KEY AUTOINCREMENT);
            INSERT INTO empty_log VALUES(100);DELETE FROM empty_log;");
        db.phase("IMPORTING").await;
        for (name, cols, key) in [
            ("notes", "scope text,key text", "scope,key"),
            ("history", "id bigint", "id"),
            ("empty_log", "id bigint", "id"),
        ] {
            let ddl = format!(
                "CREATE TABLE app.{name}(wid uuid,{cols},legacy_seq bigint NOT NULL,
                PRIMARY KEY(wid,{key}),UNIQUE(wid,legacy_seq));
                SELECT control.protect('app.{name}'),control.guard('app.{name}');
                SELECT control.attach_legacy_seq('app.{name}','legacy_seq')"
            );
            db.admin.execute(ddl.as_str()).await.expect("install");
        }
        db.admin.execute("SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose IN ('runtime','import')").await.expect("permissions");
        let files = [Snapshot {
            path: &copy.0,
            tables: MAPS,
        }];
        let mut plan = plan(db.wid);
        plan.seal = true;
        assert!(matches!(
            plan.run(&db.import, &files, |r| r.inserted < 2).await,
            Err(Error::Interrupted)
        ));
        assert!(matches!(
            plan.run(&db.import, &files, |r| r.verified_tables < 3)
                .await,
            Err(Error::Interrupted)
        ));
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM control.import_batch WHERE state='sealed'")
                .fetch_one(&db.admin)
                .await
                .expect("not sealed");
        assert_eq!(count, 0);
        let report = plan.run(&db.import, &files, |_| true).await.expect("seal");
        let summary = &report.domains["unassigned"];
        assert_eq!(summary.sequence_tables.len(), 3);
        assert!(summary.renumbered_tables.is_empty());
        assert_eq!(
            (
                summary.source_rows,
                summary.written_rows,
                summary.filtered_rows
            ),
            (5, 4, 1)
        );
        assert_eq!(
            (report.inserted, report.checked, report.filtered),
            (0, 4, 1)
        );
        let water: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT max_seq,next_seq FROM control.import_watermark ORDER BY next_seq",
        )
        .fetch_all(&db.admin)
        .await
        .expect("watermarks");
        assert_eq!(water, [(20, 45), (1, 51), (0, 101)]);
        db.phase("RUST_ACTIVE").await;
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.expect("write lease");
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.notes(wid,scope,key) VALUES(app.current_wid(),'','new');
            INSERT INTO app.history(wid,id) VALUES(app.current_wid(),2);
            INSERT INTO app.empty_log(wid,id) VALUES(app.current_wid(),1);",
        )
        .await;
        let values:Vec<i64>=sqlx::query_scalar("SELECT legacy_seq FROM app.notes UNION ALL
            SELECT legacy_seq FROM app.history UNION ALL SELECT legacy_seq FROM app.empty_log ORDER BY 1")
            .fetch_all(&db.admin).await.expect("first new values");
        assert_eq!(values, [-5, 0, 1, 20, 45, 51, 101]);
    }
    isolated(scenario).await;
}

#[test]
fn sequence_preflight_rejects_nullable_and_out_of_range_values() {
    const BAD: Mapping = Mapping::copy(
        "ids",
        "ids",
        &["id"],
        &[
            Column::new("id", Kind::Integer),
            Column {
                nullable: true,
                ..Column::legacy_seq()
            },
        ],
    );
    let db = CopyDb::new("CREATE TABLE ids(id INTEGER PRIMARY KEY)");
    assert!(matches!(
        source::Source::open(&db.0, &[BAD]),
        Err(Error::Mapping)
    ));
    let plan = plan(Uuid::new_v4());
    for n in [1_000_000_000_000, i64::MAX] {
        let db = CopyDb::new(&format!(
            "CREATE TABLE notes(scope TEXT,key TEXT,PRIMARY KEY(scope,key));
            INSERT INTO notes(rowid,scope,key) VALUES({n},'','skip')"
        ));
        let files = [Snapshot {
            path: &db.0,
            tables: &[NOTES],
        }];
        assert!(matches!(
            Import::inspect(&plan, &files, None),
            Err(Error::Invalid)
        ));
    }
    let db = CopyDb::new(
        "CREATE TABLE notes(scope TEXT,key TEXT,PRIMARY KEY(scope,key));
        INSERT INTO notes(rowid,scope,key) VALUES(999999999999,'','a')",
    );
    let files = [Snapshot {
        path: &db.0,
        tables: &[NOTES],
    }];
    assert!(Import::inspect(&plan, &files, None).is_ok());
}

#[tokio::test]
async fn named_integer_primary_keys_without_autoincrement_handle_nonpositive_rows() {
    const MAPS: &[Mapping] = &[
        Mapping {
            sequence: Some("id"),
            ..Mapping::copy(
                "negative",
                "negative",
                &["id"],
                &[Column::new("id", Kind::Integer)],
            )
        },
        Mapping {
            sequence: Some("position"),
            ..Mapping::copy(
                "zero",
                "zero",
                &["position"],
                &[Column::new("position", Kind::Integer)],
            )
        },
        Mapping {
            sequence: Some("seq"),
            ..Mapping::copy(
                "positive",
                "positive",
                &["seq"],
                &[Column::new("seq", Kind::Integer)],
            )
        },
    ];
    async fn scenario(db: Database) {
        let copy = CopyDb::new(
            "CREATE TABLE negative(id INTEGER PRIMARY KEY);INSERT INTO negative VALUES(-10),(-5);
          CREATE TABLE zero(position INTEGER PRIMARY KEY);INSERT INTO zero VALUES(0);
          CREATE TABLE positive(seq INTEGER PRIMARY KEY);INSERT INTO positive VALUES(99);",
        );
        db.phase("IMPORTING").await;
        for (name, col) in [
            ("negative", "id"),
            ("zero", "position"),
            ("positive", "seq"),
        ] {
            let ddl = format!(
                "CREATE TABLE app.{name}(wid uuid,{col} bigint,PRIMARY KEY(wid,{col}));
                SELECT control.protect('app.{name}'),control.guard('app.{name}');
                SELECT control.attach_legacy_seq('app.{name}','{col}')"
            );
            db.admin.execute(ddl.as_str()).await.expect("named column");
        }
        db.admin.execute("SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose IN ('runtime','import')").await.expect("roles");
        let mut plan = plan(db.wid);
        plan.seal = true;
        run(&db, &copy, MAPS, &plan).await.expect("seal");
        db.phase("RUST_ACTIVE").await;
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.negative(wid) VALUES(app.current_wid());
             INSERT INTO app.zero(wid) VALUES(app.current_wid());
             INSERT INTO app.positive(wid) VALUES(app.current_wid());",
        )
        .await;
        let max: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT max(id) FROM app.negative),
            (SELECT max(position) FROM app.zero),(SELECT max(seq) FROM app.positive)",
        )
        .fetch_one(&db.admin)
        .await
        .expect("high water");
        assert_eq!(max, (1, 1, 100));
    }
    isolated(scenario).await;
}
