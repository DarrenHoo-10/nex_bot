#![cfg(feature = "test-support")]

use core_store::{
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use sqlx::{Executor, PgPool};
use uuid::Uuid;

const ATTACH: &str = "SELECT control.attach_legacy_seq('app.feed','legacy_seq')";
const NEXT: &str = "INSERT INTO app.feed(wid) VALUES(app.current_wid())";

async fn install(db: &Database) {
    db.admin.execute("CREATE TABLE app.feed(wid uuid,legacy_seq bigint NOT NULL,PRIMARY KEY(wid,legacy_seq));
        SELECT control.protect('app.feed'),control.guard('app.feed');
        SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose IN ('runtime','import');")
        .await.expect("guarded relation");
    db.admin.execute(ATTACH).await.expect("attach");
    db.phase("IMPORTING").await;
}

async fn begin_import(pool: &PgPool, wid: Uuid, water: i64) -> Uuid {
    let mut tx = pool.begin().await.expect("import tx");
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(wid.to_string())
        .execute(&mut *tx)
        .await
        .expect("scope");
    let batch =
        sqlx::query_scalar("SELECT control.start_batch(decode(repeat('ab',32),'hex'),'v1')")
            .fetch_one(&mut *tx)
            .await
            .expect("start batch");
    sqlx::query("SELECT control.bind_batch($1)")
        .bind(batch)
        .execute(&mut *tx)
        .await
        .expect("writer");
    sqlx::query(
        r#"INSERT INTO control.import_watermark(wid,batch_id,source,max_seq,next_seq,seq_column)
        VALUES ($1,$2,'app."feed"',0,$3,'legacy_seq')"#,
    )
    .bind(wid)
    .bind(batch)
    .bind(water)
    .execute(&mut *tx)
    .await
    .expect("restore high water");
    tx.commit().await.expect("commit");
    batch
}

async fn seal(pool: &PgPool, wid: Uuid, batch: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(wid.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT control.finish_batch($1)")
        .bind(batch)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

#[tokio::test]
async fn recut_and_reattach_never_rewind() {
    async fn scenario(db: Database) {
        install(&db).await;
        let active: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("active wid");
        let ctx = workspace(active, 1).0;
        let f = ctx.claim(&db.other, &call()).await.expect("claim");
        db.seed(
            &db.other,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let mut target = db.wid;
        for (i, (water, expected)) in [
            (100_i64, 100_i64),
            (10, 101),
            (500, 500),
            (1_000_000_000_000, 1_000_000_000_000),
            (1, 1_000_000_000_001),
        ]
        .into_iter()
        .enumerate()
        {
            if i > 0 {
                // Each cutover uses a fresh empty workspace rather than reusing a prior cut's wid.
                target = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                     VALUES($1,$2,'legacy','public')",
                )
                .bind(target)
                .bind(format!("cut-{i}"))
                .execute(&db.admin)
                .await
                .expect("fresh workspace");
                sqlx::query(
                    "INSERT INTO control.authority(wid,cut_id,cut_epoch,phase)
                     VALUES($1,gen_random_uuid(),1,'IMPORTING')",
                )
                .bind(target)
                .execute(&db.admin)
                .await
                .expect("fresh authority");
                let login: String = sqlx::query_scalar(
                    "DELETE FROM control.principal WHERE purpose='import' RETURNING login::text",
                )
                .fetch_one(&db.admin)
                .await
                .expect("rebind fixture importer");
                sqlx::query("SELECT control.provision($1,$2::text::name,'import')")
                    .bind(target)
                    .bind(login)
                    .execute(&db.admin)
                    .await
                    .expect("provision fresh importer");
            }
            let batch = begin_import(&db.import, target, water).await;
            seal(&db.import, target, batch).await.expect("seal");
            db.admin.execute(ATTACH).await.expect("repeat attachment");
            seal(&db.import, target, batch).await.expect("repeat seal");
            db.seed(&db.other, &ctx, &f, NEXT).await;
            let current: i64 = sqlx::query_scalar("SELECT max(legacy_seq) FROM app.feed")
                .fetch_one(&db.admin)
                .await
                .expect("next");
            assert_eq!(current, expected);
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn concurrent_seals_and_runtime_inserts_share_one_monotone_sequence() {
    async fn scenario(db: Database) {
        install(&db).await;
        let active: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("active wid");
        let low = Uuid::new_v4();
        sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,'low','legacy','public')")
            .bind(low).execute(&db.admin).await.expect("third wid");
        sqlx::query("INSERT INTO control.authority(wid,cut_id,cut_epoch,phase) VALUES($1,gen_random_uuid(),1,'IMPORTING')")
            .bind(low).execute(&db.admin).await.expect("third cut");
        // Repurpose the unused test-only shadow login as a second importer.
        let login: String = sqlx::query_scalar(
            "DELETE FROM control.principal WHERE purpose='shadow' RETURNING login::text",
        )
        .fetch_one(&db.admin)
        .await
        .expect("fixture role");
        sqlx::query("SELECT control.provision($1,$2::text::name,'import')")
            .bind(low)
            .bind(login)
            .execute(&db.admin)
            .await
            .expect("second importer");
        let hi_batch = begin_import(&db.import, db.wid, 50_000).await;
        let low_batch = begin_import(&db.shadow, low, 2).await;
        let ctx = workspace(active, 1).0;
        let fence = ctx.claim(&db.other, &call()).await.expect("active lease");
        db.seed(
            &db.other,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let writer = async {
            for _ in 0..64 {
                db.seed(&db.other, &ctx, &fence, NEXT).await;
            }
        };
        let seals = async {
            loop {
                let n: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feed")
                    .fetch_one(&db.admin)
                    .await
                    .expect("progress");
                if n >= 3 {
                    break;
                }
                tokio::task::yield_now().await;
            }
            seal(&db.import, db.wid, hi_batch).await.expect("advance");
            seal(&db.shadow, low, low_batch)
                .await
                .expect("low watermark");
        };
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            tokio::join!(writer, seals);
        })
        .await
        .expect("no deadlock");
        db.seed(&db.other, &ctx, &fence, NEXT).await;
        let numbers: Vec<i64> = sqlx::query_scalar("SELECT legacy_seq FROM app.feed ORDER BY ctid")
            .fetch_all(&db.admin)
            .await
            .expect("single sequential writer");
        assert_eq!(numbers.len(), 65);
        assert!(numbers.windows(2).all(|p| p[0] < p[1]));
        assert!(numbers[0] < 50_000 && numbers[63] >= 50_000);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn all_domain_sequence_columns_are_attached_and_fenced() {
    async fn scenario(db: Database) {
        let columns: Vec<(String, String)> = sqlx::query_as(
            "SELECT c.oid::regclass::text,a.attname::text FROM pg_class c
              JOIN pg_attribute a ON c.oid=a.attrelid AND a.attnum>0 AND NOT a.attisdropped
              WHERE c.relnamespace='app'::regnamespace AND c.relkind IN ('r','p')
                AND (a.attname='legacy_seq' OR (c.relname,a.attname) IN
                    (('todo_events','id'),('auto_approval_log','id'),('cli_agent_spans','id'),
                     ('group_messages','seq'),('agent_topic_inputs','position')))
             UNION SELECT target::text,col::text FROM control.legacy_binding",
        )
        .fetch_all(&db.admin)
        .await
        .expect("app catalog");
        assert!(columns.iter().any(|(_, c)| c == "id"));
        for (table, column) in columns {
            sqlx::query("SELECT control.check_legacy_seq($1::text::regclass,$2)")
                .bind(&table)
                .bind(&column)
                .execute(&db.admin)
                .await
                .unwrap_or_else(|_| {
                    panic!("missing or broken legacy registration for {table}.{column}")
                });
        }
        let invalid:bool=sqlx::query_scalar(
          "SELECT EXISTS(SELECT FROM control.legacy_binding b CROSS JOIN control.principal p
           WHERE has_sequence_privilege(p.role_oid,b.counter,'USAGE,SELECT,UPDATE')
              OR (b.allow_replace AND b.target IS DISTINCT FROM to_regclass('app.feishu_chat_history')))"
        ).fetch_one(&db.admin).await.expect("role privileges");
        assert!(!invalid);
        let mut conn = db.admin.acquire().await.expect("owner");
        assert!(controls_are_private(&mut conn).await);
        // Prove that a grant to a single login cannot hide behind revoked
        // PUBLIC privileges. Roll back each change before the next probe.
        let role: String = sqlx::query_scalar(
            "SELECT quote_ident(login) FROM control.principal
            WHERE purpose='runtime' AND wid=$1",
        )
        .bind(db.wid)
        .fetch_one(&mut *conn)
        .await
        .expect("runtime");
        for statement in [
            format!("GRANT EXECUTE ON FUNCTION control.legacy_step(regclass,bigint) TO {role}"),
            format!("GRANT SELECT ON control.legacy_binding TO {role}"),
            "ALTER FUNCTION control.attach_legacy_seq(regclass,text,boolean) RENAME TO missing"
                .into(),
        ] {
            let mut tx = sqlx::Connection::begin(&mut *conn).await.expect("probe");
            tx.execute(statement.as_str())
                .await
                .expect("temporary change");
            assert!(!controls_are_private(&mut tx).await);
            tx.rollback().await.expect("undo probe");
        }
    }
    isolated(scenario).await;
}

async fn controls_are_private(conn: &mut sqlx::PgConnection) -> bool {
    sqlx::query_scalar(
        "WITH routines AS (
             SELECT oid,proacl,proowner FROM pg_proc WHERE oid IN (
                to_regprocedure('control.legacy_step(regclass,bigint)'),
                to_regprocedure('control.assign_legacy_seq()'),
                to_regprocedure('control.check_legacy_seq(regclass,text,boolean)'),
                to_regprocedure('control.attach_legacy_seq(regclass,text,boolean)'))
         )
         SELECT (SELECT count(*)=4 FROM routines)
           AND NOT EXISTS (SELECT FROM routines f
               CROSS JOIN LATERAL aclexplode(coalesce(f.proacl,acldefault('f',f.proowner))) a
               WHERE a.grantee=0)
           AND NOT EXISTS (SELECT FROM pg_class c
               CROSS JOIN LATERAL aclexplode(coalesce(c.relacl,acldefault('r',c.relowner))) a
               WHERE c.oid='control.legacy_binding'::regclass AND a.grantee=0)
           AND NOT EXISTS (SELECT FROM control.principal p
               WHERE has_table_privilege(p.role_oid,'control.legacy_binding',
                         'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER,MAINTAIN')
                  OR EXISTS(SELECT FROM routines f WHERE has_function_privilege(p.role_oid,f.oid,'EXECUTE')))"
    ).fetch_one(conn).await.expect("control catalog")
}

#[tokio::test]
async fn sequence_step_releases_session_locks_on_failure() {
    async fn scenario(db: Database) {
        let mut conn = db.admin.acquire().await.expect("connection");
        for arg in ["NULL", "50"] {
            // An ordinary table fails after acquiring either mode of the lock.
            conn.execute(format!("SELECT control.legacy_step('app.todo_events',{arg})").as_str())
                .await
                .expect_err("no sequence");
            let held: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_locks
                WHERE pid=pg_backend_pid() AND locktype='advisory' AND granted
                 AND classid=1841712001 AND objid='app.todo_events'::regclass::oid AND objsubid=2)",
            )
            .fetch_one(&mut *conn)
            .await
            .expect("session locks");
            assert!(!held);
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn seal_checks_all_loaded_targets_before_advancing_any_sequence() {
    async fn scenario(db: Database) {
        install(&db).await;
        db.admin.execute("CREATE TABLE app.more(wid uuid,id bigint,PRIMARY KEY(wid,id));
          SELECT control.protect('app.more'),control.guard('app.more');
          SELECT control.attach_legacy_seq('app.more','id');
          SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='import';")
          .await.expect("named sequence");
        let batch = begin_import(&db.import, db.wid, 999).await;
        let bind = format!(
            "SELECT set_config('app.wid','{}',true); SELECT control.bind_batch('{batch}');",
            db.wid
        );
        let mut tx = db.import.begin().await.expect("tx");
        tx.execute(bind.as_str()).await.expect("bind");
        tx.execute("INSERT INTO app.more VALUES(app.current_wid(),25)")
            .await
            .expect("import");
        let record = format!(
            "INSERT INTO control.import_chunk VALUES(app.current_wid(),'{batch}',$1,0,1,
                decode(repeat('00',32),'hex'),decode(repeat('00',32),'hex'))"
        );
        tx.commit().await.expect("load");
        let counter: String = sqlx::query_scalar(
            "SELECT counter::text FROM control.legacy_binding WHERE target='app.feed'::regclass",
        )
        .fetch_one(&db.admin)
        .await
        .expect("counter");
        for (target, next, col) in [
            ("more", None, "id"),
            ("app.more", None, "id"),
            ("app.more", Some(26), "other"),
            ("app.more", Some(25), "id"),
            ("app.more", Some(24), "id"),
        ] {
            let mut tx = db.import.begin().await.expect("tx");
            tx.execute(bind.as_str()).await.expect("bind");
            sqlx::query(&record)
                .bind(format!("0:some_source:{target}"))
                .execute(&mut *tx)
                .await
                .expect("chunk");
            if let Some(next) = next {
                sqlx::query("INSERT INTO control.import_watermark VALUES(app.current_wid(),$1,'app.more',0,$2,$3)")
                    .bind(batch).bind(i64::from(next)).bind(col).execute(&mut *tx).await.expect("watermark");
            }
            sqlx::query("SELECT control.finish_batch($1)")
                .bind(batch)
                .execute(&mut *tx)
                .await
                .expect_err("unsafe seal");
            tx.rollback().await.expect("discard");
            let value: i64 = sqlx::query_scalar(&format!("SELECT last_value FROM {counter}"))
                .fetch_one(&db.admin)
                .await
                .expect("check sequence");
            assert_eq!(value, 1);
        }
        for invalid in [
            "INSERT INTO app.more VALUES(app.current_wid(),1000000000000)",
            "INSERT INTO control.import_watermark SELECT app.current_wid(),current_setting('app.batch')::uuid,'app.more',-1,0,'id'",
            "INSERT INTO control.import_watermark SELECT app.current_wid(),current_setting('app.batch')::uuid,'app.more',25,26,NULL",
        ] {
            let mut tx = db.import.begin().await.expect("tx");
            tx.execute(bind.as_str()).await.expect("bind");
            tx.execute(invalid).await.expect_err("invalid import");
            tx.rollback().await.expect("discard");
        }
        let mut tx = db.import.begin().await.expect("tx");
        tx.execute(bind.as_str()).await.expect("bind");
        sqlx::query(&record)
            .bind("0:some_source:more")
            .execute(&mut *tx)
            .await
            .expect("bare name");
        sqlx::query(r#"INSERT INTO control.import_watermark VALUES(app.current_wid(),$1,'app."more"',25,26,'id')"#)
            .bind(batch).execute(&mut *tx).await.expect("correct");
        tx.commit().await.expect("verify");
        seal(&db.import, db.wid, batch)
            .await
            .expect("seal after correction");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn sync_chunks_need_a_verified_cursor_before_sealing() {
    async fn scenario(db: Database) {
        install(&db).await;
        let batch = begin_import(&db.import, db.wid, 999).await;
        let bind = format!(
            "SELECT set_config('app.wid','{}',true); SELECT control.bind_batch('{batch}');",
            db.wid
        );
        let mut tx = db.import.begin().await.expect("tx");
        tx.execute(bind.as_str()).await.expect("bind");
        tx.execute("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.sync_event VALUES(app.current_wid(),202,'state',10);
            INSERT INTO control.import_chunk SELECT app.current_wid(),current_setting('app.batch')::uuid,
                '0:sync_events:app.sync_event',0,1,decode(repeat('00',32),'hex'),decode(repeat('00',32),'hex')")
            .await.expect("load sync event");
        tx.commit().await.expect("commit");
        let err = seal(&db.import, db.wid, batch)
            .await
            .expect_err("sync watermark missing");
        assert_eq!(
            err.as_database_error().map(|e| e.message()),
            Some("missing legacy watermark")
        );
        let value: Option<i64> = sqlx::query_scalar(
            "SELECT pg_sequence_last_value(counter) FROM control.legacy_binding
            WHERE target='app.feed'::regclass",
        )
        .fetch_one(&db.admin)
        .await
        .expect("other sequence");
        assert_eq!(value, None);
        let mut tx = db.import.begin().await.expect("tx");
        tx.execute(bind.as_str()).await.expect("bind");
        sqlx::query("INSERT INTO control.import_watermark VALUES(app.current_wid(),$1,'app.sync_event',202,210,'seq')")
            .bind(batch).execute(&mut *tx).await.expect("restore sync head");
        tx.commit().await.expect("commit");
        seal(&db.import, db.wid, batch).await.expect("valid cursor");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn guard_covers_statements_copy_and_indirect_writes() {
    async fn scenario(db: Database) {
        install(&db).await;
        for sql in [
            "INSERT INTO app.feed(wid) SELECT app.current_wid() WHERE false",
            "UPDATE app.feed SET legacy_seq=NULL WHERE false",
            "INSERT INTO app.feed(wid) VALUES(app.current_wid()) ON CONFLICT(wid,legacy_seq) DO UPDATE SET legacy_seq=excluded.legacy_seq",
        ] {
            let err = db
                .runtime
                .execute(sql)
                .await
                .expect_err("must reject before rows");
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("P7001")
            );
        }
        // COPY FROM is rejected outright for forced RLS roles. Exercise
        // statement protection even under the fixture owner's RLS bypass.
        let mut admin = db.admin.acquire().await.expect("fixture connection");
        let error = match admin.copy_in_raw("COPY app.feed FROM STDIN").await {
            Ok(copy) => copy.finish().await.expect_err("COPY statement guard"),
            Err(err) => err,
        };
        assert_eq!(
            error.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("P7001")
        );
        admin.execute("CREATE TEMP TABLE relay(x int);
            CREATE FUNCTION pg_temp.forward_feed() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN INSERT INTO app.feed(wid) VALUES(gen_random_uuid()); RETURN NEW; END $$;
            CREATE TRIGGER relay AFTER INSERT ON relay FOR EACH ROW EXECUTE FUNCTION pg_temp.forward_feed()")
            .await.expect("relay trigger");
        let error = admin
            .execute("INSERT INTO relay VALUES(1)")
            .await
            .expect_err("indirect statement guard");
        assert_eq!(
            error.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("P7001")
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn attachment_and_seal_reject_missing_or_damaged_bindings() {
    async fn scenario(db: Database) {
        for definition in [
            "wid uuid NOT NULL, legacy_seq bigint UNIQUE NOT NULL",
            "wid uuid NOT NULL, legacy_seq bigint, UNIQUE(wid,legacy_seq)",
            "wid uuid, legacy_seq bigint DEFAULT 1, PRIMARY KEY(wid,legacy_seq)",
        ] {
            let mut tx = db.admin.begin().await.expect("tx");
            tx.execute(
                format!(
                    "CREATE TABLE app.feed({definition});
                SELECT control.protect('app.feed'),control.guard('app.feed');"
                )
                .as_str(),
            )
            .await
            .expect("invalid target");
            assert!(tx.execute(ATTACH).await.is_err());
            tx.rollback().await.expect("discard");
        }
        db.admin
            .execute(
                "CREATE TABLE app.feed(wid uuid,legacy_seq bigint,PRIMARY KEY(wid,legacy_seq));
            SELECT control.protect('app.feed')",
            )
            .await
            .expect("missing guard");
        assert!(db.admin.execute(ATTACH).await.is_err());
        db.admin
            .execute("SELECT control.guard('app.feed')")
            .await
            .expect("guard");
        db.phase("IMPORTING").await;
        let batch = begin_import(&db.import, db.wid, 25).await;
        assert!(seal(&db.import, db.wid, batch).await.is_err());
        db.admin.execute(ATTACH).await.expect("attach");
        for (damage,repair) in [
            ("ALTER TABLE app.feed DISABLE TRIGGER legacy_seq","ALTER TABLE app.feed ENABLE TRIGGER legacy_seq"),
            ("ALTER TABLE app.feed DISABLE TRIGGER guard_write","ALTER TABLE app.feed ENABLE TRIGGER guard_write"),
            ("ALTER TABLE app.feed ALTER legacy_seq SET DEFAULT 1","ALTER TABLE app.feed ALTER legacy_seq DROP DEFAULT"),
            ("DROP TRIGGER legacy_seq ON app.feed; CREATE TRIGGER legacy_seq BEFORE INSERT ON app.feed
              FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq()","DROP TRIGGER legacy_seq ON app.feed"),
        ] {
            db.admin.execute(damage).await.expect("damage");
            assert!(seal(&db.import,db.wid,batch).await.is_err());
            db.admin.execute(repair).await.expect("repair");
        }
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn only_opted_in_replacements_can_request_a_new_number() {
    async fn scenario(db: Database) {
        db.admin.execute("CREATE TABLE app.replaceable(wid uuid,id text,position bigint NOT NULL,
             PRIMARY KEY(wid,id),UNIQUE(wid,position));
             SELECT control.protect('app.replaceable'),control.guard('app.replaceable');
             SELECT control.attach_legacy_seq('app.replaceable','position',true);
             SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='runtime';")
             .await.expect("attach replaceable");
        let ctx = workspace(db.wid, 1).0;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.replaceable(wid,id) VALUES(app.current_wid(),'x');
            INSERT INTO app.replaceable(wid,id) VALUES(app.current_wid(),'x')
                ON CONFLICT(wid,id) DO UPDATE SET position=NULL;",
        )
        .await;
        let rolled: i64 = sqlx::query_scalar("SELECT position FROM app.replaceable")
            .fetch_one(&db.admin)
            .await
            .expect("renumbered");
        assert!(rolled > 1);
        let mut tx = db.runtime.begin().await.expect("writer");
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .expect("scope");
        sqlx::query("SELECT control.bind_writer($1,1,$2,$3)")
            .bind(db.cut)
            .bind(f.owner_boot())
            .bind(f.epoch() as i64)
            .execute(&mut *tx)
            .await
            .expect("writer");
        let error = tx
            .execute(
                "INSERT INTO app.replaceable(wid,id) VALUES(app.current_wid(),'x')
            ON CONFLICT(wid,id) DO UPDATE SET position=excluded.position",
            )
            .await
            .expect_err("explicit number");
        assert_eq!(
            error.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("42501")
        );
    }
    isolated(scenario).await;
}
