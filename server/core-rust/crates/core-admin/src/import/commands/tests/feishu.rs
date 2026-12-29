use super::*;
use crate::mapping::{feishu, shared_feishu};

pub(super) fn choose_app(root: &Path, selected: Option<Json>) {
    let operations = root.join("operations.json");
    let site = root.join("site.json");
    let mut ops: Json = contract::json_file(&operations, None).unwrap();
    let mut info: Json = contract::json_file(&site, None).unwrap();
    if let Some(value) = selected {
        ops["shared_feishu_app_id"] = value;
    } else {
        ops.as_object_mut().unwrap().remove("shared_feishu_app_id");
    }
    let bytes = serde_json::to_vec(&ops).unwrap();
    info["operations_sha256"] = json!(digest(&bytes));
    put(&operations, &bytes);
    put(&site, &serde_json::to_vec(&info).unwrap());
}

#[test]
fn explicit_shared_selection_is_frozen_across_the_public_and_primary_batches() {
    let dir = Folder::new();
    let [before, public, primary] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    for bad in [Some(json!("")), Some(json!(" bad "))] {
        choose_app(&dir.0, bad);
        assert!(parsed(&before).load(Action::Preflight).is_err());
    }
    let versions = |raw: &Json, action| {
        let r = parsed(raw);
        r.load(action).unwrap();
        let g = r.mapping(Action::Public).unwrap();
        let w = r.mapping(Action::Primary).unwrap();
        (g, w)
    };
    choose_app(&dir.0, None);
    parsed(&before).load(Action::Preflight).unwrap();
    let batch = parsed(&before).batch_root;
    let core = batch.join("restored/core.db");
    Connection::open(&core).unwrap().execute_batch("CREATE TABLE personal_feishu_apps(app_id TEXT); INSERT INTO personal_feishu_apps VALUES('requires-selection')").unwrap();
    let manifest = batch.join("backup/manifest.json");
    let mut data: Json = contract::json_file(&manifest, None).unwrap();
    data["entries"]["core.db"] = json!(digest(&fs::read(&core).unwrap()));
    data["sizes"]["core.db"] = json!(core.metadata().unwrap().len());
    put(&manifest, &serde_json::to_vec(&data).unwrap());
    let configured = || {
        let inputs = parsed(&before).load(Action::Preflight).unwrap();
        inputs.check_feishu(&source::Source::reader(&inputs.paths[0]).unwrap().0)
    };
    assert_eq!(configured(), Err(Error::Unmapped));
    choose_app(&dir.0, Some(Json::Null));
    configured().unwrap();
    let none = versions(&public, Action::Public);
    assert_eq!(none, versions(&primary, Action::Primary));
    choose_app(&dir.0, Some(json!("shared")));
    let selected = versions(&public, Action::Public);
    assert_eq!(selected, versions(&primary, Action::Primary));
    assert_ne!(none.0, selected.0);
    assert_ne!(none.1, selected.1);
    let pinned = parsed(&public);
    pinned.load(Action::Public).unwrap();
    choose_app(&dir.0, Some(json!("other")));
    assert!(matches!(
        pinned.load(Action::Public),
        Err(Error::BatchConflict)
    ));
}

// Keep the single shared CREATE TABLE and both domains in the same database.
fn legacy(core: &Path, images: &Path) {
    let db = Connection::open(core).unwrap();
    db.execute_batch(include_str!("../../../../../../fixtures/D19/schema.sql"))
        .unwrap();
    db.execute_batch(
        &include_str!("../../../../../../fixtures/D18/schema.sql").replacen(
            "CREATE TABLE personal_feishu_apps",
            "CREATE TABLE IF NOT EXISTS personal_feishu_apps",
            1,
        ),
    )
    .unwrap();
    let cipher = core_domain::legacy_crypto::WorkspaceCipher::from_root(&[42; 32], None).unwrap();
    for app in ["shared", "personal", "another"] {
        db.execute("INSERT INTO personal_feishu_apps(connector_id,app_id,brand,app_secret,bot_id,user_token,created_at)
                    VALUES(?1,?1,'feishu',?2,'bot',?3,1)",
            [app,&cipher.encrypt("synthetic").unwrap(),&cipher.encrypt("synthetic token").unwrap()]).unwrap();
    }
    private_dir(images);
    let image = b"\x89PNG\r\n\x1a\n";
    put(&images.join("fixture.png"), image);
    db.execute(
        "INSERT INTO feishu_stickers(id,name,local_path,content_hash,created_at,updated_at)
                VALUES('local','icon','fixture.png',?1,1,1),('remote','remote',NULL,NULL,1,2)",
        [core_domain::domains::feishu::image_digest(image)],
    )
    .unwrap();
}

// Each command owns a process-wide frozen configuration. Do not change
// the import mappings' OnceLocks in other tests sharing this executable.
#[test]
fn feishu_partitions_rows_and_never_projects_shared_credentials_to_the_workspace() {
    use std::process::Command;
    const SCENARIO: &str = "CUT_TEST_FEISHU_PROJECTION";
    let Some(mode) = std::env::var_os(SCENARIO) else {
        for case in ["shared", "none"] {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let child = cmd
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(SCENARIO, case)
                .output()
                .unwrap();
            assert!(
                child.status.success()
                    && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
                "projection failure {case} {}",
                String::from_utf8_lossy(&child.stderr)
            );
        }
        return;
    };
    let dir = Folder::new();
    let mut maps = shared_feishu::TABLES.to_vec();
    maps.extend_from_slice(feishu::TABLES);
    maps.extend_from_slice(PROJECTIONS);
    let registry = Registry::build(&maps).unwrap();
    let core = dir.0.join("core.db");
    let [_, public, primary] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let images = parsed(&primary).batch_root.join("primary/feishu-stickers");
    legacy(&core, &images);
    let selected = mode == "shared";
    let app = selected.then(|| "shared".to_string());
    choose_app(&dir.0, Some(json!(app)));
    for (raw, action) in [(&public, Action::Public), (&primary, Action::Primary)] {
        let r = parsed(raw);
        r.load(action).unwrap();
        r.configure_feishu(action).unwrap();
    }
    let keys = Secrets::from_root(&[42; 32], None).unwrap();
    let mut full = BTreeSet::new();
    let mut references = BTreeSet::new();
    let mut metadata = BTreeSet::new();
    let mut pictures = BTreeSet::new();
    for (public, layout) in [(true, &registry.public), (false, &registry.primary)] {
        let db = source::Source::open(&core, &layout.core).unwrap();
        for m in layout.core.iter().filter(|m| !m.omitted()) {
            let page = db.page(m, &[], 512, Some(&keys)).unwrap();
            let target = m.target;
            assert_eq!(target.starts_with("control."), public);
            for row in page.rows {
                let Value::Text(id) = &row[0] else {
                    panic!("{target}")
                };
                match target {
                    "control.shared_feishu_apps" | "app.personal_feishu_apps" => {
                        assert_eq!(public, app.as_ref() == Some(id));
                        assert!(m.columns.iter().any(|c| c.target == "app_secret"));
                        assert!(m.columns.iter().any(|c| c.target == "user_token"));
                        assert!(full.insert(id.clone()));
                    }
                    "app.feishu_shared_apps" => {
                        assert_eq!(
                            m.columns.iter().map(|c| c.target).collect::<Vec<_>>(),
                            [
                                "connector_id",
                                "app_id",
                                "brand",
                                "bot_id",
                                "bot_open_id",
                                "created_at"
                            ]
                        );
                        assert!(references.insert(id.clone()));
                    }
                    "app.feishu_stickers" => assert!(metadata.insert(id.clone())),
                    "app.feishu_images" => {
                        assert_eq!(row[1], Value::Blob(b"\x89PNG\r\n\x1a\n".to_vec()));
                        assert!(pictures.insert(id.clone()));
                    }
                    _ => panic!("unexpected projection {target}"),
                }
            }
        }
    }
    assert_eq!(
        full,
        BTreeSet::from(["shared".into(), "personal".into(), "another".into()])
    );
    assert_eq!(references, app.into_iter().collect());
    assert_eq!(metadata, BTreeSet::from(["remote".into(), "local".into()]));
    assert_eq!(pictures, BTreeSet::from(["local".into()]));
    put(&images.join("fixture.png"), b"changed");
    let db = source::Source::open(&core, &registry.primary.core).unwrap();
    let image = registry
        .primary
        .core
        .iter()
        .find(|m| m.target == "app.feishu_images")
        .unwrap();
    assert!(db.page(image, &[], 512, Some(&keys)).is_err());
}

#[test]
fn each_feishu_target_is_required_in_its_own_scope_only() {
    let registry = Registry::registered().unwrap();
    let g = registry.public.all_targets().unwrap();
    let w = registry.primary.all_targets().unwrap();
    for (d, tables) in [("D18", shared_feishu::TABLES), ("D19", feishu::TABLES)] {
        for m in tables.iter().filter(|m| !m.omitted()) {
            let target = m.table().unwrap();
            assert_eq!(g.contains(&target), d == "D18", "{target}");
            assert_eq!(w.contains(&target), d == "D19", "{target}");
            let reduced: Vec<_> = tables
                .iter()
                .copied()
                .filter(|t| t.target != m.target)
                .collect();
            let gap = mappings::missing_domains(&[(d, &reduced)]);
            assert!(
                gap.iter().any(|s| s.starts_with(d) && s.contains(m.target)),
                "{target}"
            );
        }
    }
}

#[tokio::test]
async fn preflight_checks_the_entire_registered_catalog_and_installed_feishu_grants() {
    controlled(|db, control, _| async move {
        let (edge, system) = scopes(&db).await;
        let registry = Registry::registered().unwrap();
        let dir = Folder::new();
        let [mut raw, _, _] = fixture(&dir.0, db.cut, db.wid, edge, system);
        let batch = parsed(&raw).batch_root;
        let path = batch.join("restored/core.db");
        let schema = include_str!("../../../../../../fixtures/legacy/schema-143.sql");
        fs::remove_file(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(schema).unwrap();
        assert!(mappings::missing_domains(catalog::DOMAINS).is_empty());
        Registry::production().unwrap();
        drop(conn);
        put(&path, &fs::read(&path).unwrap());
        let manifest = batch.join("backup/manifest.json");
        let mut record: Json = contract::json_file(&manifest, None).unwrap();
        record["entries"]["core.db"] = json!(digest(&fs::read(&path).unwrap()));
        record["sizes"]["core.db"] = json!(path.metadata().unwrap().len());
        let bytes = serde_json::to_vec(&record).unwrap();
        put(&manifest, &bytes);
        raw["backup_hash"] = json!(digest(&bytes));
        let r = parsed(&raw);
        let inputs = r.load(Action::Preflight).unwrap();
        registry.check_names(&path).unwrap();
        for layout in [&registry.public, &registry.primary] {
            source::Source::open(&path, &layout.core).unwrap();
        }
        preflight(&r, &inputs, &registry, preparation::RELEASE.unwrap()).unwrap();
        db.admin
            .execute("UPDATE control.authority SET phase='HOLD',cut_epoch=0")
            .await
            .unwrap();
        assert_eq!(
            database::check(&control, &r, Action::Preflight, &inputs.accounts)
                .await
                .unwrap(),
            Batch::Empty
        );
        database::independent(&control, &registry).await.unwrap();
        let public = Destination {
            control: control.clone(),
            importer: roles::edge_import(&db, edge).await,
        };
        let primary = Destination {
            control: control.clone(),
            importer: db.import.clone(),
        };
        public.permissions(edge, &registry.public).await.unwrap();
        primary
            .permissions(db.wid, &registry.primary)
            .await
            .unwrap();
        for (dst, table) in [
            (&public, "control.shared_feishu_apps"),
            (&primary, "app.personal_feishu_apps"),
            (&primary, "app.feishu_shared_apps"),
            (&primary, "app.feishu_stickers"),
            (&primary, "app.feishu_images"),
        ] {
            let login: String = sqlx::query_scalar("SELECT quote_ident(session_user)")
                .fetch_one(&dst.importer)
                .await
                .unwrap();
            db.admin
                .execute(format!("REVOKE INSERT ON {table} FROM {login}").as_str())
                .await
                .unwrap();
            assert_eq!(
                database::verify_control_role(&mut control.acquire().await.unwrap()).await,
                Err(Error::Database),
                "{table}"
            );
            db.admin
                .execute(format!("GRANT INSERT ON {table} TO {login}").as_str())
                .await
                .unwrap();
        }
        let workspace: String = sqlx::query_scalar("SELECT quote_ident(session_user)")
            .fetch_one(&primary.importer)
            .await
            .unwrap();
        for table in [
            "control.shared_feishu_apps",
            "control.feishu_sends",
            "control.feishu_handoffs",
            "control.feishu_private_chats",
        ] {
            db.admin
                .execute(format!("GRANT INSERT ON {table} TO {workspace}").as_str())
                .await
                .unwrap();
            assert_eq!(
                database::verify_control_role(&mut control.acquire().await.unwrap()).await,
                Err(Error::Database),
                "{table}"
            );
            db.admin
                .execute(format!("REVOKE INSERT ON {table} FROM {workspace}").as_str())
                .await
                .unwrap();
        }
        database::verify_control_role(&mut control.acquire().await.unwrap())
            .await
            .unwrap();
    })
    .await;
}
