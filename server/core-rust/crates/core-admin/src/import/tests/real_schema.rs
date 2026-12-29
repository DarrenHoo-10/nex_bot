//! Opt-in compatibility probe. Mirror the live schema shape in an isolated
//! test database only. These are not the domain migrations or mappings.
use super::*;
mod cutover;
use std::{fs, process::Command, time::Instant};

struct Fixture(PathBuf);
impl Fixture {
    fn generate() -> Self {
        let dir =
            std::env::temp_dir().join(format!("core_schema_test_{}", Uuid::new_v4().simple()));
        fs::create_dir(&dir).expect("unique fixture directory");
        let fixture = Self(dir);
        let mut node = Command::new("node");
        node.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../personal-os"))
            .env_clear()
            .env("HOME", &fixture.0)
            .env("USERPROFILE", &fixture.0)
            .env("TEMP", &fixture.0)
            .env("TMP", &fixture.0);
        for name in ["PATH", "SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(name) {
                node.env(name, value);
            }
        }
        let status = node
            .args([
                "--experimental-transform-types",
                "--input-type=module",
                "-e",
                r#"
            import { join } from 'node:path'
            import { randomBytes } from 'node:crypto'
            globalThis.fetch = async () => { throw new Error('offline fixture') }
            const { createWorkspaceService } = await import('./workspaces.ts')
            const { ProjectionStore } = await import('./projection.ts')
            const dir = process.argv[1]
            const service = await createWorkspaceService({
                dir, key: randomBytes(32), token: randomBytes(32).toString('hex'),
                identity: { fixtureOrigin: 'http://127.0.0.1:1' },
                listen: false, serviceOrigin: 'http://127.0.0.1:1',
                hostDevice: false, hostComputer: false, memoryRuntime: false,
                dictationProvider: null, modelCatalog: { fetchDisabled: true }
            })
            await service.close()
            new ProjectionStore(join(dir, 'runtime.db')).close()
        "#,
            ])
            .arg(&fixture.0)
            .status()
            .expect("Node 24");
        assert!(status.success(), "schema generator");
        fixture
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove unique fixture");
    }
}

// Mapping declarations normally live in static domain slices. Intern only
// the bounded DDL metadata for this single opt-in test process, never rows.
fn name(s: String) -> &'static str {
    ident(&s).expect("representable identifier");
    s.leak()
}

#[derive(Default)]
struct Mirror {
    ddl: String,
    unique: BTreeSet<String>,
    constraints: Vec<String>,
    logical: Vec<&'static str>,
}

impl Mirror {
    fn inspect(&mut self, path: &Path) -> Vec<Mapping> {
        use std::fmt::Write;
        let db = Connection::open(path).expect("fixture");
        db.execute_batch("PRAGMA journal_mode=DELETE")
            .expect("closed fixture");
        let mut maps = Vec::new();
        let mut edges = Vec::new();
        let mut tables = Vec::new();
        let file = path.file_name().expect("file").to_string_lossy();
        for result in db
            .prepare("SELECT name,type FROM pragma_table_list WHERE schema='main' ORDER BY name")
            .expect("tables")
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("tables")
        {
            let (table, kind) = result.expect("table");
            let cols:String=db.query_row("SELECT json_group_array(json_array(name,type,pk,\"notnull\",hidden)) FROM pragma_table_xinfo(?)",[&table],|row|row.get(0)).expect("columns");
            let refs:String=db.query_row("SELECT json_group_array(json_array(id,seq,\"from\",\"table\",\"to\")) FROM pragma_foreign_key_list(?)",[&table],|row|row.get(0)).expect("refs");
            eprintln!("inventory {file} {table} {kind} {cols} {refs}");
            if table.starts_with("sqlite_") || kind == "view" {
                continue;
            }
            let table = name(table);
            if kind != "shadow" {
                self.logical.push(table);
            }
            if kind != "table" {
                assert!(matches!(kind.as_str(), "virtual" | "shadow"));
                maps.push(Mapping::omit(table, Disposition::Rebuild));
                continue;
            }
            let target = name(format!("s_{table}"));
            tables.push(table.to_string());
            let columns: Vec<(String, String, u32, u32, u32)> =
                serde_json::from_str(&cols).expect("columns");
            let mut fields = Vec::new();
            let mut pk = BTreeMap::new();
            let mut ddl = String::new();
            for (column, ty, key, required, hidden) in columns {
                assert_eq!(hidden, 0);
                let column = name(column);
                let (mut kind, sql) = match ty.as_str() {
                    "INTEGER" => (Kind::Integer, "bigint"),
                    "REAL" => (Kind::Real, "double precision"),
                    "TEXT" => (Kind::Text, "text"),
                    "BLOB" => (Kind::Bytes, "bytea"),
                    _ => panic!("unexpected column type"),
                };
                if column == "ciphertext"
                    && matches!(table, "chat_attachments" | "cli_agent_images")
                {
                    kind = super::offload(table == "chat_attachments");
                }
                if key > 0 {
                    pk.insert(key, column);
                }
                fields.push(Column {
                    nullable: required == 0,
                    envelope_prefix: (table == "cli_agent_images" && column == "ciphertext")
                        .then_some("oss-gcm-v1:"),
                    ..Column::new(column, kind)
                });
                write!(ddl, ",{} {sql}", quote(column)).expect("DDL");
            }
            let with_rowid: bool = db
                .query_row(
                    "SELECT wr=0 FROM pragma_table_list WHERE schema='main' AND name=?",
                    [table],
                    |row| row.get(0),
                )
                .expect("table kind");
            if pk.is_empty() {
                assert_eq!(table, "group_handoffs");
                pk.insert(1, "rowid");
            }
            if with_rowid {
                fields.push(Column::legacy_seq());
                ddl.push_str(",legacy_seq bigint NOT NULL");
                if !pk.values().any(|key| *key == "rowid") {
                    ddl.push_str(",UNIQUE(wid,legacy_seq)");
                }
            }
            let keys = pk.into_values().collect::<Vec<_>>().leak();
            let primary = keys
                .iter()
                .map(|k| quote(fields.iter().find(|c| c.source == *k).expect("key").target))
                .collect::<Vec<_>>()
                .join(",");
            // These are test-only mirrors of SQLite schema, never operational
            // bot state. Declare each generated relation in the same DDL as
            // its creation, without exempting production tables from checks.
            let has_bot_id = fields.iter().any(|c| c.target == "bot_id");
            maps.push(Mapping::copy(table, target, keys, fields.leak()));
            writeln!(
                self.ddl,
                "CREATE TABLE app.{target}(wid uuid{ddl},PRIMARY KEY(wid,{primary}));
                SELECT control.protect('app.{target}'),control.guard('app.{target}');"
            )
            .expect("DDL");
            if has_bot_id {
                writeln!(
                    self.ddl,
                    "SELECT control.register_bot_table('app.{target}','不适用','D06 旧库镜像测试表，仅用于核对导入数据');"
                )
                .expect("mirror inventory");
            }
            if with_rowid {
                writeln!(
                    self.ddl,
                    "SELECT control.attach_legacy_seq('app.{target}','legacy_seq');"
                )
                .expect("trigger");
            }

            // Preserve each composite key in SQLite's ordinal order. Some
            // references point to a unique key other than the primary key.
            let refs: Vec<(u32, u32, String, String, String)> =
                serde_json::from_str(&refs).expect("foreign keys");
            let mut fks = BTreeMap::<_, BTreeMap<_, _>>::new();
            for (id, seq, src, parent, dst) in refs {
                let parent = name(parent);
                fks.entry((id, parent))
                    .or_default()
                    .insert(seq, (quote(name(src)), quote(name(dst))));
            }
            for ((_, parent), pairs) in fks {
                let (src, dst): (Vec<_>, Vec<_>) = pairs.into_values().unzip();
                let (src, dst) = (src.join(","), dst.join(","));
                self.unique
                    .insert(format!("ALTER TABLE app.s_{parent} ADD UNIQUE(wid,{dst});"));
                self.constraints.push(format!("ALTER TABLE app.{target} ADD FOREIGN KEY(wid,{src}) REFERENCES app.s_{parent}(wid,{dst}) DEFERRABLE;"));
                edges.push((table.to_string(), parent.to_string(), true));
            }
        }
        let mut cycles: Vec<_> = order::groups(&tables, &edges)
            .expect("graph")
            .into_iter()
            .filter(|g| g.cyclic)
            .map(|g| g.tables)
            .collect();
        cycles.sort();
        eprintln!(
            "schema {file} tables={} foreign_keys={} cycles={cycles:?}",
            tables.len(),
            edges.len()
        );
        if file == "core.db" {
            assert_eq!(
                cycles,
                [
                    vec!["cli_agent_workbench"],
                    vec!["cli_team_workers"],
                    vec!["kb_books", "memory_documents"],
                    vec!["workspace_memories"],
                ]
            );
        }
        maps
    }
}

fn populate(core: &Path, runtime: &Path, rows: i64) {
    let db = Connection::open(core).expect("generated database");
    // The bundled TS generator on this branch ends at 141. Exercise the
    // actual two data-only upgrades from the supported offline snapshot.
    for (version, sql) in [
        (
            142,
            r#"
        UPDATE cli_team_settings SET settings_json=json_set(settings_json,'$.maxWorkers',20)
        WHERE json_valid(settings_json) AND json_extract(settings_json,'$.maxWorkers')=10;
        UPDATE cli_team_runs SET limits_json=json_set(limits_json,'$.maxWorkers',20)
        WHERE status IN ('active','paused') AND json_valid(limits_json) AND json_extract(limits_json,'$.maxWorkers')=10;"#,
        ),
        (
            143,
            r#"
        CREATE INDEX IF NOT EXISTS cli_team_mail_run_time ON cli_team_mail(run_id, created_at);
        UPDATE cli_team_runs SET limits_json=json_set(limits_json,'$.mailPerHour',1000),
          limit_hit=CASE WHEN limit_hit='已达到每小时协作消息上限（60 条）' THEN NULL ELSE limit_hit END
        WHERE status IN ('active','paused') AND json_valid(limits_json)
          AND json_extract(limits_json,'$.mailPerHour')=60;"#,
        ),
    ] {
        if !db
            .prepare("SELECT 1 FROM schema_migrations WHERE version=?")
            .unwrap()
            .exists([version])
            .unwrap()
        {
            db.execute_batch(sql).expect("fixture upgrade");
            db.execute(
                "INSERT INTO schema_migrations VALUES(?,?,1)",
                rusqlite::params![version, core_domain::legacy_digest::hash(sql)],
            )
            .unwrap();
        }
    }

    db.execute_batch("PRAGMA foreign_keys=ON; BEGIN;
        INSERT INTO bots(id,workspace_id,owner_user_id,name,instructions,status,created_at)
            SELECT 'fixture',workspace_id,user_id,'n','','active',1 FROM memberships LIMIT 1;
        INSERT INTO assistant_core_memory VALUES('workspace','','{}',1,1),('bot','fixture','{}',1,1);
        INSERT INTO chat_attachments VALUES('a','fixture','session','file','image/png',8,'',1,NULL);
        INSERT INTO attachment_objects VALUES('a','objects/a',hex(zeroblob(32)));
        INSERT INTO cli_agent_images VALUES('b','device','cli','image/png',8,'','objects/b',hex(zeroblob(32)),1,1);
        INSERT INTO group_roots(id,session_id) VALUES('r','session');
        INSERT INTO group_handoffs VALUES('r','s','t'),('r','s','t');
        INSERT INTO kb_books(id,workspace_id,owner_user_id,slug,title,created_at,updated_at)
            SELECT 'book',workspace_id,user_id,'book','title',1,1 FROM memberships LIMIT 1;
        INSERT INTO memory_documents(id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,book_id)
            SELECT 'doc',workspace_id,user_id,'workspace','doc','local',hex(zeroblob(32)),'{}','active',1,1,'book' FROM memberships LIMIT 1;
        UPDATE kb_books SET index_document_id='doc' WHERE id='book';
        COMMIT;").expect("seed real tables");
    let db = Connection::open(runtime).expect("projection database");
    db.execute("WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i+1<?)
        INSERT INTO projection_entries SELECT 'r',i,'e'||i,
            json_object('type',CASE i WHEN 0 THEN 'session' ELSE 'message' END,'id','e'||i,'text',hex(randomblob(4000))) FROM n",
        [rows]).expect("large synthetic table");
}

// Compare every new cross-domain FK with a fresh SQLite schema, including
// the order of composite columns, physical types and ON DELETE actions.
async fn check_links(pool: &PgPool, path: &Path) {
    type Link = (String, String, Vec<String>, Vec<String>, String, bool);
    let links: Vec<Link>=sqlx::query_as(
        "WITH RECURSIVE reach(src,dst) AS (
            SELECT conrelid,confrelid FROM pg_constraint WHERE contype='f'
            UNION SELECT r.src,k.confrelid FROM reach r JOIN pg_constraint k ON k.conrelid=r.dst AND k.contype='f'
        )
        SELECT s.relname::text,t.relname::text,
         array_agg(a.attname::text ORDER BY k.i),array_agg(b.attname::text ORDER BY k.i),
         fk.confdeltype::text,
         bool_and(a.atttypid=b.atttypid AND a.atttypid=CASE WHEN k.i=1 THEN 'uuid'::regtype ELSE 'text'::regtype END)
         AND (fk.condeferrable AND fk.condeferred OR NOT EXISTS(
            SELECT FROM reach WHERE src=fk.confrelid AND dst=fk.conrelid))
         FROM pg_constraint fk JOIN pg_class s ON s.oid=fk.conrelid JOIN pg_class t ON t.oid=fk.confrelid
         CROSS JOIN LATERAL unnest(fk.conkey,fk.confkey) WITH ORDINALITY k(x,y,i)
         JOIN pg_attribute a ON a.attrelid=s.oid AND a.attnum=k.x
         JOIN pg_attribute b ON b.attrelid=t.oid AND b.attnum=k.y
         WHERE fk.contype='f' AND fk.conname LIKE 'cross_%' AND s.relnamespace='app'::regnamespace
         GROUP BY fk.oid,s.relname,t.relname,fk.confdeltype,fk.condeferrable,fk.condeferred,fk.confrelid,fk.conrelid"
    ).fetch_all(pool).await.expect("cross-domain catalog");
    assert_eq!(links.len(), 36);
    let sqlite = Connection::open(path).expect("source");
    for (child, parent, from, to, action, valid) in links {
        assert!(valid, "cycle or type mismatch for {child}");
        assert_eq!((from[0].as_str(), to[0].as_str()), ("wid", "wid"));
        if child == "todo_lifecycle_revisions" {
            continue;
        }
        let legacy = match parent.as_str() {
            "message" => "agent_messages",
            "inbox" => "agent_inboxes",
            name => name,
        };
        let mut pairs=sqlite.prepare(r#"SELECT "from","to",on_delete FROM pragma_foreign_key_list(?) WHERE "table"=? ORDER BY id,seq"#).expect("old FK");
        let old = pairs
            .query_map([&child, legacy], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .expect("references")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("foreign keys");
        // The D06 projection still lacks workspace_id. Only this one
        // component is pending; don't accept any other shortened key.
        let expected: Vec<_> = old
            .iter()
            .filter(|(src, _, _)| !(child == "device_grants" && src == "workspace_id"))
            .collect();
        assert_eq!(expected.len(), from.len() - 1, "{child} -> {legacy}");
        for ((src, dst), (a, b, d)) in from.iter().zip(&to).skip(1).zip(expected) {
            assert!(
                a == src
                    && b == dst
                    && matches!(
                        (action.as_str(), d.as_str()),
                        ("c", "CASCADE") | ("a", "NO ACTION")
                    ),
                "{child}.{src} -> {legacy}.{dst}"
            );
            for (table, key) in [(child.as_str(), src), (legacy, dst)] {
                let ty: String = sqlite
                    .query_row(
                        "SELECT type FROM pragma_table_xinfo(?) WHERE name=?",
                        [table, key],
                        |r| r.get(0),
                    )
                    .expect("column");
                assert_eq!(ty, "TEXT", "{table}.{key}");
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires Node 24, repository dependencies and local test PostgreSQL"]
async fn real_schema_inventory() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        eprintln!("test_pid={}", std::process::id());
        let fixture = Fixture::generate();
        let core = fixture.0.join("core.db");
        let runtime = fixture.0.join("runtime.db");
        let mut mirror = Mirror::default();
        let main = mirror.inspect(&core);
        let projections = mirror.inspect(&runtime);
        check_links(&db.admin, &core).await;
        assert_eq!((main.len(), projections.len()), (298, 2));
        if let Some(path) = std::env::var_os("CORE_RUST_COVERAGE_FILE") {
            let notes = fs::read_to_string(path).expect("coverage notes");
            let mut declared: Vec<_> = notes
                .lines()
                .filter(|line| line.starts_with("- [ ] **数据**"))
                .flat_map(|line| line.split('`').skip(1).step_by(2))
                .collect();
            let mut observed = mirror.logical;
            declared.sort();
            observed.sort();
            assert_eq!(declared, observed);
            eprintln!("coverage logical_tables={}", observed.len());
        }
        let rows = std::env::var("CORE_RUST_PROBE_ROWS").map_or(4096, |v| v.parse().expect("rows"));
        assert!((1024..=131072).contains(&rows));
        populate(&core, &runtime, rows);
        let bytes = [&core, &runtime]
            .iter()
            .map(|p| fs::metadata(p).expect("size").len())
            .sum::<u64>();
        let files = [
            Snapshot {
                path: &core,
                tables: &main,
            },
            Snapshot {
                path: &runtime,
                tables: &projections,
            },
        ];
        db.phase("IMPORTING").await;
        for ddl in [
            &mirror.ddl,
            &mirror.unique.into_iter().collect::<String>(),
            &mirror.constraints.concat(),
            PROVISION,
        ] {
            db.admin.execute(ddl).await.expect("mirror schema");
        }
        let secret = Secrets::from_root(&[17; 32], None).expect("fixture key");
        let mut plan = Plan {
            wid: db.wid,
            version: "real-schema",
            chunk_size: 256,
            secrets: Some(&secret),
            seal: false,
        };
        // Exercise a durable boundary in the large ordinary table. A
        // separate uninterrupted run is useful for throughput measurements.
        let mut committed = 0;
        if std::env::var_os("CORE_RUST_PROBE_UNINTERRUPTED").is_none() {
            let page = plan
                .run(&db.import, &files, |r| {
                    committed = r.inserted;
                    !r.mappings
                        .iter()
                        .any(|m| m.source == "projection_entries" && m.scanned >= 256)
                })
                .await;
            assert!(matches!(page, Err(Error::Interrupted)));
            let persisted: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.s_projection_entries")
                    .fetch_one(&db.admin)
                    .await
                    .expect("partial table");
            assert_eq!(persisted, 256);
        }
        let start = Instant::now();
        let mut load = None;
        let full = plan
            .run(&db.import, &files, |r| {
                if load.is_none() && (r.verified_tables > 0 || r.checked > 0) {
                    load = Some(start.elapsed());
                }
                true
            })
            .await
            .expect("full import");
        eprintln!(
            "full bytes={bytes} chunks={} rows={} resumed_from={committed} load={:?} elapsed={:?}",
            full.chunks,
            full.checked,
            load,
            start.elapsed()
        );
        assert_eq!((full.tables, full.verified_tables), (300, 270));
        assert_eq!(full.checked, committed + full.inserted);
        assert!(full.checked > rows as u64);
        let special:(i64,i64,i64,i64,i64) = sqlx::query_as("SELECT
            (SELECT count(*) FROM app.s_assistant_core_memory WHERE bot_id=''),
            (SELECT count(*) FROM app.s_chat_attachments WHERE ciphertext=''),
            (SELECT count(*) FROM app.s_cli_agent_images WHERE ciphertext=''),
            (SELECT count(*) FROM app.s_group_handoffs),
            (SELECT count(*) FROM app.s_kb_books b JOIN app.s_memory_documents d ON b.index_document_id=d.id AND d.book_id=b.id)")
            .fetch_one(&db.admin).await.expect("special cases");
        assert_eq!(special, (1, 1, 1, 2, 1));
        plan.seal = true;
        assert!(matches!(
            plan.run(&db.import, &files, |r| r.checked < 512).await,
            Err(Error::Interrupted)
        ));
        let start = Instant::now();
        let resumed = plan
            .run(&db.import, &files, |_| true)
            .await
            .expect("resume and seal");
        eprintln!(
            "recheck elapsed={:?} inserted={} checked={}",
            start.elapsed(),
            resumed.inserted,
            resumed.checked
        );
        assert_eq!(
            (resumed.batch, resumed.checked, resumed.inserted),
            (full.batch, full.checked, 0)
        );
        assert!(resumed.sealed);
        let sequences: i64 =
            sqlx::query_scalar("SELECT count(*) FROM control.legacy_binding WHERE target IN
                (SELECT oid FROM pg_class WHERE relnamespace='app'::regnamespace AND left(relname,2)='s_')")
                .fetch_one(&db.admin)
                .await
                .expect("sealed sequences");
        // The only WITHOUT ROWID business table is retired_call_keys.
        assert_eq!(sequences, 269);
    }
    isolated(scenario).await;
}
