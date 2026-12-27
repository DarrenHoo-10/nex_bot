//! Run the two independently built local-compose binaries against the same
//! isolated database as the in-process fixture. Only throwaway roles may log in.
use super::*;
mod routes;
use sqlx::Executor;
use std::process::Stdio;
use tokio::{process::Command, time::timeout};

async fn process(db: &Database, role: &str, program: &str) -> Command {
    let options = db.admin.connect_options();
    let database = options.get_database().unwrap();
    let id = database.strip_prefix("test_core_").unwrap();
    assert_eq!(Uuid::parse_str(id).unwrap().simple().to_string(), id);
    assert!(matches!(role, "edge" | "second"));
    let login = format!("{database}_{role}");
    let password = Uuid::new_v4().simple().to_string();
    // These NOLOGIN roles and their database are generated and dropped by
    // isolated(). Their only grants come from the regular provision function.
    db.admin
        .execute(format!("ALTER ROLE {login} LOGIN PASSWORD '{password}'").as_str())
        .await
        .unwrap_or_else(|_| panic!("enable isolated fixture login"));
    let host = match options.get_host() {
        "127.0.0.1" | "localhost" => "127.0.0.1",
        "::1" => "[::1]",
        _ => panic!("local PostgreSQL required"),
    };
    let url = format!(
        "postgres://{login}:{password}@{host}:{}/{database}",
        options.get_port()
    );
    let executable = std::env::current_exe().unwrap();
    let dir = executable.parent().unwrap();
    // Cargo uses either <profile>/deps or <profile>/build/core-edge/<hash>/out.
    let profile = if dir.ends_with("out")
        && dir
            .ancestors()
            .nth(2)
            .is_some_and(|p| p.ends_with("build/core-edge"))
    {
        dir.ancestors().nth(4).unwrap()
    } else {
        dir.parent().unwrap()
    };
    let path = profile.join(format!("core-{program}{}", std::env::consts::EXE_SUFFIX));
    assert!(path.is_file(), "build both local-compose binaries first");
    let mut cmd = Command::new(path);
    cmd.env_clear().kill_on_drop(true).stdin(Stdio::null());
    for name in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd.env(
        format!("CORE_{}_TEST_DATABASE_URL", program.to_ascii_uppercase()),
        url,
    );
    cmd
}

pub(super) struct Programs {
    edge: Command,
    worker: Command,
}
impl Programs {
    pub(super) async fn new(
        db: &Database,
        dir: &Folder,
        cfg: &Settings,
        public: SocketAddr,
        internal: SocketAddr,
    ) -> Self {
        let edge_file = dir.0.join("edge.json");
        let worker_file = dir.0.join("worker.json");
        let key = dir.0.join("workspace");
        let key = if key.exists() {
            key
        } else {
            dir.key("workspace")
        };
        std::fs::write(&edge_file, serde_json::to_vec(cfg).unwrap()).unwrap();
        std::fs::write(
            &worker_file,
            json!({
                "wid":cfg.primary, "cut_id":db.cut, "cut_epoch":1, "core_id":cfg.core_id,
                "workspace_core_id":"personal","origin":cfg.origin,"incoming":cfg.g_to_w,
                "outgoing":cfg.w_to_g,"bridge":cfg.bridge,"workspace_key":key,
                "edge_internal":internal, "protection":cfg.protection,
            })
            .to_string(),
        )
        .unwrap();
        let mut edge = process(db, "edge", "edge").await;
        edge.current_dir(&dir.0)
            .env("CORE_EDGE_CONFIG", edge_file)
            .env("CORE_EDGE_ADDR", public.to_string())
            .env("CORE_EDGE_INTERNAL_ADDR", internal.to_string());
        let mut worker = process(db, "second", "service").await;
        worker
            .current_dir(&dir.0)
            .env("CORE_SERVICE_CONFIG", worker_file)
            .env("CORE_SERVICE_ADDR", cfg.workspace.to_string());
        db.admin
            .execute("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second'")
            .await
            .unwrap();
        Self { edge, worker }
    }

    pub(super) async fn blocked(
        mut self,
        db: &Database,
        public: TcpListener,
        internal: TcpListener,
        workspace: TcpListener,
    ) {
        let dir = self.edge.as_std().get_current_dir().unwrap().to_owned();
        let config = |file: &str| {
            serde_json::from_slice::<Value>(&std::fs::read(dir.join(file)).unwrap()).unwrap()
        };
        let worker_config = config("worker.json");
        let wid = Uuid::parse_str(worker_config["wid"].as_str().unwrap()).unwrap();
        let logs = [
            ProtectionLog::path(&dir, db.cut, None),
            ProtectionLog::path(&dir, db.cut, Some(wid)),
        ];
        // A previous writer crashed halfway through the frame length.
        let incomplete = [1u8, 2, 3];
        for path in &logs {
            use std::io::Write;
            let mut options = std::fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(path).unwrap().write_all(&incomplete).unwrap();
        }
        let unchanged = || {
            for path in &logs {
                assert_eq!(std::fs::read(path).unwrap(), incomplete);
            }
        };
        let addr = public.local_addr().unwrap();
        let callback = internal.local_addr().unwrap();
        // nextval survives rollback. The fence required by every job first
        // writes control.authority, so a clean probe excludes job callbacks.
        db.admin.execute("CREATE SEQUENCE public.startup_probe;
            CREATE FUNCTION public.trace_startup() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER
            SET search_path=pg_catalog AS $$ BEGIN PERFORM nextval('public.startup_probe'); RETURN NULL; END $$;
            DO $probe$ DECLARE t record;
            BEGIN
              FOR t IN SELECT schemaname, tablename FROM pg_tables WHERE schemaname IN ('app','control') LOOP
                EXECUTE format('CREATE TRIGGER startup_probe BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE
                    ON %I.%I FOR EACH STATEMENT EXECUTE FUNCTION public.trace_startup()', t.schemaname,t.tablename);
              END LOOP;
            END $probe$;")
            .await.unwrap();
        let snapshot = || {
            sqlx::query_scalar::<_,Value>(
            "SELECT jsonb_build_array((SELECT jsonb_agg(a ORDER BY wid) FROM control.authority a),
             (SELECT jsonb_agg(l ORDER BY wid) FROM control.lease l),
             (SELECT jsonb_agg(h ORDER BY wid) FROM app.sync_head h),
             (SELECT jsonb_agg(e ORDER BY id) FROM control.identity_effect e),
             (SELECT jsonb_agg(o ORDER BY effect_key) FROM app.outbox o))").fetch_one(&db.admin)
        };
        let before = snapshot().await.unwrap();
        assert_eq!(before[3][0]["state"], "ready");
        assert_eq!(before[4][0]["state"], "sending");
        drop(internal);
        let mut held = public;
        for step in ["G public", "G internal", "W"] {
            let child = if step == "W" {
                &mut self.worker
            } else {
                &mut self.edge
            };
            let result = timeout(Duration::from_secs(15), child.output())
                .await
                .expect("startup did not exit")
                .unwrap();
            assert!(!result.status.success(), "{step} unexpectedly served");
            assert!(
                String::from_utf8_lossy(&result.stderr).contains("AddrInUse"),
                "{step} failed before binding"
            );
            assert!(
                before == snapshot().await.unwrap(),
                "{step} changed database state"
            );
            let called: bool = sqlx::query_scalar("SELECT is_called FROM public.startup_probe")
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert!(!called, "{step} attempted a write");
            unchanged();
            eprintln!("{step} exit={} writes=0", result.status);
            if step == "G public" {
                // The other address must be available, so only one conflicts.
                held = TcpListener::bind(callback).await.unwrap();
            } else if step == "G internal" {
                drop(TcpListener::bind(addr).await.expect("public socket leaked"));
            }
        }
        drop((held, workspace));
        for (file, child) in [
            ("edge.json", &mut self.edge),
            ("worker.json", &mut self.worker),
        ] {
            let mut stale = config(file);
            stale["cut_epoch"] = json!(2);
            std::fs::write(dir.join(file), stale.to_string()).unwrap();
            let result = timeout(Duration::from_secs(15), child.output())
                .await
                .expect("stale cut served")
                .unwrap();
            assert!(!result.status.success());
            assert!(!String::from_utf8_lossy(&result.stderr).contains("AddrInUse"));
            unchanged();
            assert_eq!(snapshot().await.unwrap(), before);
        }
    }
}

#[tokio::test]
#[ignore = "build both local-compose binaries first"]
async fn occupied_addresses_leave_no_lease_or_work() {
    isolated(|db| scenario(db, End::Occupied)).await;
}
