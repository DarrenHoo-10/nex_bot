use super::*;
use crate::mapping::{conversations::sessions::PROJECTIONS, identity, todos};
use core_store::postgres::fixture::{Database, isolated};
use rusqlite::Connection;
use serde_json::{Value as Json, json};
use sqlx::{Executor, postgres::PgPoolOptions};
use std::fs;

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("cutcmd-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn digest(data: &[u8]) -> String {
    contract::hex(ring::digest::digest(&SHA256, data).as_ref())
}
fn registry() -> Registry {
    let mut maps = Vec::new();
    for m in identity::TABLES
        .iter()
        .chain(identity::WORKSPACE)
        .chain(todos::TABLES)
    {
        if matches!(m.source, "users" | "user_preferences") {
            maps.push(*m);
        }
    }
    maps.extend_from_slice(PROJECTIONS);
    Registry::build(&maps).unwrap()
}

fn request(root: &Path, cut: Uuid, wid: Uuid, edge: Uuid, system: i64) -> Json {
    json!({"version":2,"root":root,"cut_id":cut,"cut_epoch":1,"epoch":1,
        "accounts":{},"release":"a".repeat(64),"batch_root":root.join(cut.to_string()),"wid":wid,"edge":edge,
        "rollback_id":null,"step":"preflight","pg_system_id":system,"primary_started":false,"snapshot":null})
}
fn parsed(raw: &Json) -> Request {
    contract::decode(serde_json::to_vec(raw).unwrap().as_slice()).unwrap()
}

#[test]
fn malformed_or_stale_requests_never_reach_the_store() {
    let dir = Folder::new();
    let req = request(&dir.0, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), 123);
    parsed(&req).validate(Action::Preflight).unwrap();
    assert!(contract::decode::<Request>(b"{} {}".as_slice()).is_err());
    for (name, value) in [
        ("epoch", json!(2)),
        ("version", json!(1)),
        ("step", json!("import_primary")),
        ("rollback_id", json!(Uuid::new_v4())),
        ("primary_started", json!(true)),
        ("batch_root", json!(&dir.0)),
        ("edge", req["wid"].clone()),
    ] {
        let mut bad = req.clone();
        bad[name] = value;
        assert!(parsed(&bad).validate(Action::Preflight).is_err());
    }
    assert!(Action::parse(&["public".into(), "primary".into()]).is_err());
}

#[test]
fn first_cut_requires_the_complete_domain_inventory_and_names_each_gap() {
    use mappings::{REQUIRED_DOMAINS, missing_domains};
    let codes: Vec<_> = REQUIRED_DOMAINS.iter().map(|(code, _)| *code).collect();
    assert_eq!(
        codes,
        (1..=27).map(|n| format!("D{n:02}")).collect::<Vec<_>>()
    );
    let all: Vec<_> = REQUIRED_DOMAINS
        .iter()
        .filter(|(code, _)| !matches!(*code, "D01" | "D05"))
        .map(|(d, name)| format!("{d}/{name}"))
        .collect();
    assert_eq!(missing_domains(&[]), all);
    for (code, name) in REQUIRED_DOMAINS {
        let without: Vec<_> = catalog::DOMAINS
            .iter()
            .copied()
            .filter(|(domain, _)| domain != code)
            .collect();
        let gaps = missing_domains(&without);
        let label = format!("{code}/{name}");
        assert_eq!(
            gaps.contains(&label),
            !matches!(*code, "D01" | "D05"),
            "{label} {gaps:?}"
        );
    }
    let gaps = missing_domains(catalog::DOMAINS);
    eprintln!("first-cut missing domains [{}]", gaps.join(", "));
    if gaps.is_empty() {
        Registry::production().unwrap();
    } else {
        assert!(matches!(Registry::production(), Err(Error::Unmapped)));
    }
}

#[test]
fn first_cut_requires_identity_and_workspace_secrets_in_their_own_scopes() {
    let gaps = mappings::missing_domains(catalog::DOMAINS);
    assert!(
        !gaps
            .iter()
            .any(|g| g.starts_with("D02/") || g.starts_with("D16/")),
        "{gaps:?}"
    );
    let maps = catalog::DOMAINS
        .iter()
        .flat_map(|(_, tables)| tables.iter().copied())
        .collect::<Vec<_>>();
    let registry = Registry::build(&maps).unwrap();
    let targets = |layout: &Layout| {
        layout
            .core
            .iter()
            .filter(|m| m.source == "secrets")
            .map(|m| m.target)
            .collect::<Vec<_>>()
    };
    assert_eq!(targets(&registry.public), ["control.identity_secrets"]);
    assert_eq!(targets(&registry.primary), ["app.secrets"]);
    for (code, target) in [("D02", "control.identity_secrets"), ("D16", "app.secrets")] {
        let reduced: Vec<_> = catalog::DOMAINS
            .iter()
            .filter(|(name, _)| *name == code)
            .flat_map(|(_, tables)| tables.iter().copied())
            .filter(|m| m.target != target)
            .collect();
        let gaps = mappings::missing_domains(&[(code, &reduced)]);
        assert!(
            gaps.iter()
                .any(|g| g.starts_with(code) && g.contains(target)),
            "{gaps:?}"
        );
    }
}

#[test]
fn import_is_registered_once_alongside_the_existing_preflight_command() {
    for name in ["import", "preflight"] {
        assert_eq!(
            crate::commands()
                .filter(|command| command.name == name)
                .count(),
            1
        );
    }
    for (name, action) in [
        ("preflight", Action::Preflight),
        ("public", Action::Public),
        ("primary", Action::Primary),
    ] {
        assert_eq!(Action::parse(&[name.into()]), Ok(action));
    }
}

#[test]
fn missing_mapping_is_a_hard_failure() {
    assert!(matches!(
        Registry::build(identity::TABLES),
        Err(Error::Unmapped)
    ));
    let db = super::super::tests::CopyDb::new(
        "CREATE TABLE users(id TEXT PRIMARY KEY);
        CREATE TABLE user_preferences(key TEXT PRIMARY KEY);CREATE TABLE new_unknown(v TEXT)",
    );
    assert_eq!(registry().check_names(&db.0), Err(Error::Unmapped));
}

fn private_dir(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn put(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn fixture(root: &Path, cut: Uuid, wid: Uuid, edge: Uuid, system: i64) -> [Json; 3] {
    let original = request(root, cut, wid, edge, system);
    let batch = root.join(cut.to_string());
    private_dir(root);
    for dir in [
        &batch,
        &batch.join("primary"),
        &batch.join("restored"),
        &batch.join("public"),
        &batch.join("backup"),
    ] {
        private_dir(dir);
    }
    let primary = batch.join("primary");
    let core = primary.join("core.db");
    let runtime = primary.join("runtime.db");
    Connection::open(&core).unwrap().execute_batch("
        CREATE TABLE users(id TEXT PRIMARY KEY,display_name TEXT,status TEXT,created_at INTEGER,version INTEGER,nickname TEXT,email TEXT);
        INSERT INTO users VALUES('local-owner','fixture','active',1,1,NULL,NULL);
        CREATE TABLE user_preferences(key TEXT PRIMARY KEY,value_json TEXT,version INTEGER,updated_at INTEGER);
        INSERT INTO user_preferences VALUES('user.nickname.onboarding','{}',1,2);
        WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<530)
        INSERT INTO user_preferences SELECT 'fixture-'||i,'{}',1,i FROM n;").unwrap();
    Connection::open(&runtime)
        .unwrap()
        .execute_batch(
            "CREATE TABLE projections(id TEXT PRIMARY KEY);
        CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,PRIMARY KEY(runtime_id,seq))",
        )
        .unwrap();
    for file in [&core, &runtime] {
        let data = fs::read(file).unwrap();
        put(file, &data);
        put(
            &batch.join("restored").join(file.file_name().unwrap()),
            &data,
        );
    }
    let main = [core.clone(), runtime.clone()];
    let (primary_hash, hashes) = contract::source_digest(&main).unwrap();
    let mut manifest = json!({"cut":cut,"epoch":1,"kind":"primary","release":original["release"],
        "entries":{"core.db":hashes[0],"runtime.db":hashes[1]},"sizes":{"core.db":core.metadata().unwrap().len(),
        "runtime.db":runtime.metadata().unwrap().len()}});
    let bytes = serde_json::to_vec(&manifest).unwrap();
    put(&primary.join("manifest.json"), &bytes);
    let snapshot = digest(&bytes);
    manifest["kind"] = json!("backup");
    put(
        &batch.join("backup/manifest.json"),
        &serde_json::to_vec(&manifest).unwrap(),
    );

    let g = [
        batch.join("public/edge-primary.sqlite"),
        batch.join("public/edge-routes.sqlite"),
    ];
    put(&g[0], &fs::read(&core).unwrap());
    let directory = Connection::open(&g[1]).unwrap();
    directory.execute_batch("CREATE TABLE accounts(issuer TEXT,subject TEXT,target_wid TEXT UNIQUE,verified_at INTEGER,version INTEGER,PRIMARY KEY(issuer,subject));
        CREATE TABLE routes(kind TEXT,digest BLOB,target_wid TEXT,target TEXT,route_version INTEGER,session_version INTEGER,expires_at INTEGER,PRIMARY KEY(kind,digest));
        CREATE TABLE legacy(digest BLOB PRIMARY KEY,kind TEXT,session_id TEXT,issuer TEXT,subject TEXT);
        CREATE TABLE resources(kind TEXT,digest BLOB,principal TEXT,PRIMARY KEY(kind,digest));").unwrap();
    directory
        .execute(
            "INSERT INTO accounts VALUES('issuer','fixture',?,1,1)",
            [wid.to_string()],
        )
        .unwrap();
    drop(directory);
    put(&g[1], &fs::read(&g[1]).unwrap());
    let (public_hash, pins) = contract::source_digest(&g).unwrap();
    put(&batch.join("public/inputs.json"),&serde_json::to_vec(&json!({
        "cut_id":cut,"cut_epoch":1,"edge":edge,"snapshot":snapshot,"identity":pins[0],"routes":pins[1]})).unwrap());
    let key = root.join("vault-key.bin");
    put(&key, &[42; 32]);
    let ops = serde_json::to_vec(
        &json!({"issuer":"issuer","primary_account":digest(br#"["issuer","fixture"]"#),
        "accounts":{},"vault":key,"edge_root":key}),
    )
    .unwrap();
    put(&root.join("operations.json"), &ops);
    put(
        &root.join("site.json"),
        &serde_json::to_vec(&json!({"operations_sha256":digest(&ops),
        "inventory":{"accounts":{}},"release":original["release"],"edge":edge,"wid":wid,
        "postgres":{"source":{"role":"fixture","socket":root,"database":"test","port":5432}}}))
        .unwrap(),
    );
    let mut public = original.clone();
    public["step"] = json!("import_public");
    public["snapshot"] = json!(snapshot);
    public["inputs"] = json!(g);
    public["source_hash"] = json!(public_hash);
    let mut work = public.clone();
    work["step"] = json!("import_primary");
    work["inputs"] = json!(main);
    work["source_hash"] = json!(primary_hash);
    [original, public, work]
}

#[test]
fn ordered_files_and_manifest_must_match_before_plan() {
    let dir = Folder::new();
    let [before, public, mut primary] =
        fixture(&dir.0, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), 123);
    let r = parsed(&before);
    preflight(&r, &r.load(Action::Preflight).unwrap(), &registry()).unwrap();
    let g = parsed(&public).load(Action::Public).unwrap();
    mappings::check_directory(&g.paths[1], &g).unwrap();
    parsed(&primary).load(Action::Primary).unwrap();
    primary["inputs"].as_array_mut().unwrap().reverse();
    assert!(parsed(&primary).load(Action::Primary).is_err());
    put(&g.paths[1], b"changed");
    assert!(parsed(&public).load(Action::Public).is_err());
}

mod checks;
mod roles;
mod staging;
use roles::controlled;

async fn second_import_login(admin: &PgPool, wid: Uuid, login: &str) -> PgPool {
    admin
        .execute(
            format!("CREATE ROLE {login} LOGIN CONNECTION LIMIT 0 NOSUPERUSER NOBYPASSRLS")
                .as_str(),
        )
        .await
        .unwrap();
    sqlx::query("SELECT control.provision($1,$2::text::name,'import')")
        .bind(wid)
        .bind(login)
        .execute(admin)
        .await
        .unwrap();
    as_login(admin, login)
}

fn as_login(admin: &PgPool, login: &str) -> PgPool {
    let auth = format!("SET SESSION AUTHORIZATION {login}");
    PgPoolOptions::new()
        .max_connections(2)
        .after_connect(move |conn, _| {
            let auth = auth.clone();
            Box::pin(async move {
                conn.execute(auth.as_str()).await?;
                Ok(())
            })
        })
        .connect_lazy_with((*admin.connect_options()).clone())
}

async fn scopes(db: &Database) -> (Uuid, i64) {
    let edge: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    let system = sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    (edge, system)
}

#[tokio::test]
async fn rejects_business_rows_even_when_the_batch_ledger_is_empty() {
    async fn run(db: Database, controller: PgPool, _role: String) {
        let (edge, system) = scopes(&db).await;
        let dir = Folder::new();
        let r = parsed(&request(&dir.0, db.cut, db.wid, edge, system));
        db.admin
            .execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0")
            .await
            .unwrap();
        assert_eq!(
            database::check(&controller, &r, Action::Preflight, &BTreeMap::new()).await,
            Ok(Batch::Empty)
        );
        db.admin.execute("CREATE TABLE public.previous_cut(id integer);INSERT INTO public.previous_cut VALUES(1)").await.unwrap();
        assert_eq!(
            database::check(&controller, &r, Action::Preflight, &BTreeMap::new()).await,
            Err(Error::BatchConflict)
        );
        db.admin
            .execute("ALTER TABLE public.previous_cut SET SCHEMA app; GRANT SELECT ON app.previous_cut TO PUBLIC")
            .await
            .unwrap();
        assert_eq!(
            database::check(&controller, &r, Action::Preflight, &BTreeMap::new()).await,
            Err(Error::BatchConflict)
        );
    }
    controlled(run).await;
}

#[tokio::test]
async fn preflight_accepts_a_controller_without_maintenance_privileges() {
    async fn run(db: Database, controller: PgPool, _role: String) {
        db.phase("HOLD").await;
        let maintenance: bool = sqlx::query_scalar(
            "SELECT has_table_privilege(current_user,'app.user_preferences','MAINTAIN')",
        )
        .fetch_one(&controller)
        .await
        .unwrap();
        assert!(!maintenance);
        let dst = Destination {
            control: controller,
            importer: db.import.clone(),
        };
        dst.permissions(db.wid, &registry().primary).await.unwrap();
    }
    controlled(run).await;
}

#[tokio::test]
async fn two_scopes_resume_the_same_batch_and_replay_the_sealed_proof() {
    async fn scenario(db: &Database, edge: Uuid, g: &Destination, system: i64, login: &str) {
        let dir = Folder::new();
        let [before, public, primary] = fixture(&dir.0, db.cut, db.wid, edge, system);
        let models = registry();
        db.admin
            .execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0")
            .await
            .unwrap();
        let r = parsed(&before);
        let inputs = r.load(Action::Preflight).unwrap();
        assert_eq!(
            database::check(&g.control, &r, Action::Preflight, &inputs.accounts).await,
            Ok(Batch::Empty)
        );
        database::independent(&g.control, &models).await.unwrap();
        g.permissions(edge, &models.public).await.unwrap();
        let w = Destination {
            control: g.control.clone(),
            importer: db.import.clone(),
        };
        w.permissions(db.wid, &models.primary).await.unwrap();
        preflight(&r, &inputs, &models).unwrap();

        db.admin
            .execute("UPDATE control.authority SET phase='IMPORTING',cut_epoch=1")
            .await
            .unwrap();
        let r = parsed(&public);
        let inputs = r.load(Action::Public).unwrap();
        mappings::check_directory(&inputs.paths[1], &inputs).unwrap();
        let proof = import(g, Action::Public, &r, &inputs, &models.public, None, |_| {
            true
        })
        .await
        .unwrap();
        assert!(proof.sealed);
        assert_eq!(proof.wid, edge);
        assert!(proof.prepared_hash.is_none());
        assert!(
            serde_json::to_value(&proof)
                .unwrap()
                .get("prepared_hash")
                .is_none()
        );
        assert_eq!(proof.tables, proof.verified_tables);
        let again = import(g, Action::Public, &r, &inputs, &models.public, None, |_| {
            panic!("sealed public batch was rewritten")
        })
        .await
        .unwrap();
        assert_eq!(proof, again);
        let r = parsed(&primary);
        let inputs = r.load(Action::Primary).unwrap();
        assert!(
            database::check(&g.control, &r, Action::Primary, &inputs.accounts)
                .await
                .is_err()
        );
        sqlx::query("UPDATE control.authority SET phase='RUST_ACTIVE' WHERE wid=$1")
            .bind(edge)
            .execute(&db.admin)
            .await
            .unwrap();
        // A fresh account can be allocated by the gateway after StartPublic.
        let registered = roles::register(db, edge, login).await;
        let unrelated = add_legacy(db, "unregistered").await;
        assert!(
            database::check(&g.control, &r, Action::Primary, &inputs.accounts)
                .await
                .is_err()
        );
        sqlx::query("DELETE FROM control.workspace WHERE wid=$1")
            .bind(unrelated)
            .execute(&db.admin)
            .await
            .unwrap();
        sqlx::query("UPDATE control.workspace SET status='disabled' WHERE wid=$1")
            .bind(registered)
            .execute(&db.admin)
            .await
            .unwrap();
        assert!(
            database::check(&g.control, &r, Action::Primary, &inputs.accounts)
                .await
                .is_err()
        );
        sqlx::query("UPDATE control.workspace SET status='active' WHERE wid=$1")
            .bind(registered)
            .execute(&db.admin)
            .await
            .unwrap();
        assert_eq!(
            database::check(&g.control, &r, Action::Primary, &inputs.accounts).await,
            Ok(Batch::Empty)
        );
        let role: String = sqlx::query_scalar("SELECT session_user::text")
            .fetch_one(&g.control)
            .await
            .unwrap();
        db.admin.execute(format!("CREATE TABLE app.previous_cut(wid uuid); GRANT SELECT ON app.previous_cut TO {role}").as_str()).await.unwrap();
        for dirty in [edge, registered, db.wid] {
            sqlx::query("INSERT INTO app.previous_cut VALUES($1)")
                .bind(dirty)
                .execute(&db.admin)
                .await
                .unwrap();
            assert_eq!(
                database::check(&g.control, &r, Action::Primary, &inputs.accounts).await,
                Err(Error::BatchConflict)
            );
            db.admin.execute("TRUNCATE app.previous_cut").await.unwrap();
        }
        let stopped = import(
            &w,
            Action::Primary,
            &r,
            &inputs,
            &models.primary,
            Some(staging::HOOKS),
            |report| report.chunks == 0,
        )
        .await;
        assert_eq!(stopped, Err(Error::Interrupted));
        let Batch::Loading(id, prepared) =
            database::check(&g.control, &r, Action::Primary, &inputs.accounts)
                .await
                .unwrap()
        else {
            panic!()
        };
        assert_ne!(r.source_hash.as_ref(), Some(&prepared));
        // Different output for the same raw files cannot reuse committed pages.
        let different = Hooks {
            memory: |source, dst, _, _| staging::backup(source, dst),
            ..staging::HOOKS
        };
        assert_eq!(
            import(
                &w,
                Action::Primary,
                &r,
                &inputs,
                &models.primary,
                Some(different),
                |_| panic!("changed copy reached Plan")
            )
            .await,
            Err(Error::BatchConflict)
        );
        let mut changed = primary.clone();
        changed["cut_epoch"] = json!(2);
        assert_eq!(
            database::check(
                &g.control,
                &parsed(&changed),
                Action::Primary,
                &inputs.accounts
            )
            .await,
            Err(Error::BatchConflict)
        );
        changed = primary.clone();
        changed["source_hash"] = json!("f".repeat(64));
        assert_eq!(
            database::check(
                &g.control,
                &parsed(&changed),
                Action::Primary,
                &inputs.accounts
            )
            .await,
            Err(Error::BatchConflict)
        );
        // Change the journal after the final readback, before the seal.
        let journal = r.batch_root.join("primary/forget-journal.json");
        let direct = models.primary.targets().unwrap().len() as u64;
        let changed = import(
            &w,
            Action::Primary,
            &r,
            &inputs,
            &models.primary,
            Some(staging::HOOKS),
            |report| {
                if report.verified_tables == direct {
                    put(&journal, b"unexpected")
                }
                true
            },
        )
        .await;
        assert_eq!(changed, Err(Error::Integrity));
        assert_eq!(
            database::check(&w.control, &r, Action::Primary, &inputs.accounts).await,
            Ok(Batch::Loading(id, prepared.clone()))
        );
        assert!(
            !r.batch_root
                .join(format!("verified-primary-{id}.json"))
                .exists()
        );
        fs::remove_file(&journal).unwrap();
        let proof = import(
            &w,
            Action::Primary,
            &r,
            &inputs,
            &models.primary,
            Some(staging::HOOKS),
            |_| true,
        )
        .await
        .unwrap();
        assert_eq!(proof.batch, id);
        assert_eq!(Some(&proof.source_hash), r.source_hash.as_ref());
        assert_eq!(proof.prepared_hash.as_ref(), Some(&prepared));
        assert_eq!(
            contract::source_digest(&inputs.paths).unwrap().0,
            proof.source_hash
        );
        assert!(!r.batch_root.join(".primary-stage").exists());
        let interrupted = r.batch_root.join(".primary-stage");
        private_dir(&interrupted);
        put(&interrupted.join("original.db"), b"left after seal");
        let again = import(
            &w,
            Action::Primary,
            &r,
            &inputs,
            &models.primary,
            None,
            |_| panic!("sealed primary batch was rewritten"),
        )
        .await
        .unwrap();
        assert_eq!(proof, again);
        assert!(!interrupted.exists());
        let counts:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM control.user_preferences WHERE wid=$1),(SELECT count(*) FROM app.user_preferences WHERE wid=$2)")
            .bind(edge).bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts, (1, 528));
        let receipt = r.batch_root.join(format!("verified-primary-{id}.json"));
        let mut record: Json = contract::json_file(&receipt, None).unwrap();
        record["prepared_hash"] = json!("0".repeat(64));
        put(&receipt, &serde_json::to_vec(&record).unwrap());
        assert_eq!(
            import(
                &w,
                Action::Primary,
                &r,
                &inputs,
                &models.primary,
                None,
                |_| panic!()
            )
            .await,
            Err(Error::Integrity)
        );
    }
    async fn run(db: Database, controller: PgPool, _role: String) {
        let (edge, system) = scopes(&db).await;
        let login = format!("cutcmd_test_{}", Uuid::new_v4().simple());
        let importer = second_import_login(&db.admin, edge, &login).await;
        let gateway = format!("{login}_edge");
        db.admin
            .execute(format!("CREATE ROLE {gateway} NOLOGIN").as_str())
            .await
            .unwrap();
        sqlx::query("SELECT control.provision($1,$2::text::name,'edge')")
            .bind(edge)
            .bind(&gateway)
            .execute(&db.admin)
            .await
            .unwrap();
        let g = Destination {
            control: controller,
            importer: importer.clone(),
        };
        let admin = db.admin.clone();
        let result = tokio::spawn(async move {
            // This lock allows inserts and verification reads, but would
            // block statistics collection in either the import or its replay.
            let mut hold=db.admin.begin().await.unwrap();
            sqlx::query("LOCK TABLE control.user_preferences, app.user_preferences IN SHARE UPDATE EXCLUSIVE MODE")
                .execute(&mut *hold).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(30),scenario(&db, edge, &g, system,&gateway))
                .await.expect("a sealed proof must not wait for statistics");
            hold.rollback().await.unwrap();
        }).await;
        importer.close().await;
        admin
            .execute(
                format!("DROP OWNED BY {login},{login}_edge; DROP ROLE {login},{login}_edge")
                    .as_str(),
            )
            .await
            .unwrap();
        result.unwrap();
    }
    controlled(run).await;
}

async fn add_legacy(db: &Database, key: &str) -> Uuid {
    let wid = Uuid::new_v4();
    sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,$2,$1::text,'public')")
        .bind(wid).bind(digest(serde_json::to_string(&("issuer",key)).unwrap().as_bytes())).execute(&db.admin).await.unwrap();
    wid
}
