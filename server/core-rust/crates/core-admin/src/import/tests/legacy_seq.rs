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
                CREATE TRIGGER legacy BEFORE INSERT OR UPDATE OF legacy_seq ON app.{name}
                FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq()"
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
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM control.legacy_sequence")
            .fetch_one(&db.admin)
            .await
            .expect("not sealed");
        assert_eq!(count, 0);
        let report = plan.run(&db.import, &files, |_| true).await.expect("seal");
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
