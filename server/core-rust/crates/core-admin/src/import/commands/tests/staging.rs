use super::*;

pub(super) fn backup(source: &Connection, dst: &mut Connection) -> Result<()> {
    assert!(source.is_readonly(rusqlite::DatabaseName::Main)?);
    assert!(!dst.prepare("SELECT 1 FROM sqlite_schema")?.exists([])?);
    rusqlite::backup::Backup::new(source, dst)?.run_to_completion(
        128,
        std::time::Duration::from_millis(1),
        None,
    )?;
    Ok(())
}

// Stand-ins exercise the domain functions' two separate, initially empty
// destinations. Each removes one synthetic row and sees the previous result.
pub(super) const HOOKS: Hooks = Hooks {
    versions: preparation::versions(),
    library_override: Some(|source, dst| {
        backup(source, dst)?;
        assert_eq!(
            dst.execute("DELETE FROM user_preferences WHERE key='fixture-1'", [])?,
            1
        );
        Ok(())
    }),
    memory: |source, dst, _, journal| {
        assert!(
            !source
                .prepare("SELECT 1 FROM user_preferences WHERE key='fixture-1'")?
                .exists([])?
        );
        if let Some(encoded) = journal {
            assert_eq!(encoded, "sealed");
        }
        backup(source, dst)?;
        assert_eq!(
            dst.execute("DELETE FROM user_preferences WHERE key='fixture-2'", [])?,
            1
        );
        Ok(())
    },
};

#[test]
fn private_attempts_rebuild_after_interruption_and_never_touch_the_backup() {
    let dir = Folder::new();
    let [_, _, raw] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let r = parsed(&raw);
    let inputs = r.load(Action::Primary).unwrap();
    let before = contract::source_digest(&inputs.paths).unwrap();
    let scratch = r.batch_root.join(".primary-stage");
    private_dir(&scratch);
    put(&scratch.join("library.db"), b"crashed");
    put(&scratch.join("library.db-wal"), b"stale");
    let open = || Prepared::open(&r, Action::Primary, &inputs, Some(HOOKS));
    let first = open().unwrap();
    assert!(matches!(open(), Err(Error::AlreadyRunning)));
    assert_ne!(first.hash, before.0);
    assert_eq!(
        contract::source_digest(&first.paths).unwrap().1[1],
        before.1[1]
    );
    assert!(
        first
            .paths
            .iter()
            .all(|f| f.parent() == Some(scratch.as_path()))
    );
    contract::private(&scratch, true).unwrap();
    for path in &first.paths {
        contract::private(path, false).unwrap()
    }
    let expected = first.hash.clone();
    drop(first);
    assert!(!scratch.exists());
    let second = open().unwrap();
    assert_eq!(second.hash, expected);
    second.verify(&r).unwrap();
    put(&second.paths[1], b"unexpected");
    assert_eq!(second.verify(&r), Err(Error::Integrity));
    drop(second);
    assert_eq!(contract::source_digest(&inputs.paths).unwrap(), before);
}

#[test]
fn missing_or_failed_preparers_never_fall_back_to_raw_primary() {
    let dir = Folder::new();
    let [_, _, raw] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let r = parsed(&raw);
    let inputs = r.load(Action::Primary).unwrap();
    assert!(matches!(
        Prepared::open(&r, Action::Primary, &inputs, None),
        Err(Error::Unmapped)
    ));
    let failed = Hooks {
        memory: |_, _, _, _| Err(Error::Key),
        ..HOOKS
    };
    assert!(matches!(
        Prepared::open(&r, Action::Primary, &inputs, Some(failed)),
        Err(Error::Key)
    ));
    assert!(!r.batch_root.join(".primary-stage").exists());
    r.verify_files(Action::Primary, &inputs.paths, inputs.journal.as_deref())
        .unwrap();
    put(&inputs.paths[0], b"changed");
    let forbidden = Hooks {
        library_override: Some(|_, _| panic!("unverified input")),
        ..HOOKS
    };
    assert!(matches!(
        Prepared::open(&r, Action::Primary, &inputs, Some(forbidden)),
        Err(Error::Integrity)
    ));
}

#[test]
fn simultaneous_first_stage_in_two_processes_has_one_winner() {
    use std::{process::Command, thread, time::Duration};
    const CHILD: &str = "CORE_ADMIN_TEST_STAGE_CHILD";
    fn wait_for(path: &Path) {
        let start = Instant::now();
        while !path.try_exists().unwrap() {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "stage barrier timed out"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    // Each process keeps its result (and any acquired lock) until its
    // peer has also tried. Never accept an I/O error as contention.
    if let Some(raw) = std::env::var_os(CHILD) {
        let r = parsed(&serde_json::from_str(raw.to_str().unwrap()).unwrap());
        let inputs = r.load(Action::Primary).unwrap();
        let root = &r.batch_root;
        put(&root.join("ready"), b"");
        wait_for(&root.join("start"));
        let result = Prepared::open(&r, Action::Primary, &inputs, Some(HOOKS));
        match &result {
            Ok(_) => put(&root.join("winner"), b""),
            Err(Error::AlreadyRunning) => {}
            Err(e) => panic!("unexpected child error {e}"),
        }
        put(&root.join("attempted"), b"");
        wait_for(&root.join("release"));
        return;
    }

    let dir = Folder::new();
    let [_, _, raw] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let r = parsed(&raw);
    let inputs = r.load(Action::Primary).unwrap();
    let root = &r.batch_root;
    let mut command = Command::new(std::env::current_exe().unwrap());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .args(["--exact", thread::current().name().unwrap()])
        .env(CHILD, raw.to_string())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&root.join("ready"));
    assert!(!root.join(".primary-stage.lock").exists());
    put(&root.join("start"), b"");
    let result = Prepared::open(&r, Action::Primary, &inputs, Some(HOOKS));
    wait_for(&root.join("attempted"));
    put(&root.join("release"), b"");
    assert!(child.wait().unwrap().success());
    if root.join("winner").exists() {
        assert!(matches!(result, Err(Error::AlreadyRunning)));
    } else {
        result.unwrap().verify(&r).unwrap();
    }
    assert!(!root.join(".primary-stage").exists());
    Prepared::open(&r, Action::Primary, &inputs, Some(HOOKS)).unwrap();
}

#[test]
fn closed_wal_mode_fixture_leaves_only_the_two_prepared_databases() {
    let dir = Folder::new();
    let [_, _, mut raw] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let paths = parsed(&raw).paths(Action::Primary);
    // Set the WAL header before pinning the fixture. A live, uncheckpointed
    // WAL is still forbidden by the offline snapshot contract.
    {
        let db = Connection::open(&paths[0]).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA user_version=1;
            CREATE TABLE document_chunks(document_id TEXT,chunk_index INTEGER,PRIMARY KEY(document_id,chunk_index));
            CREATE TABLE document_chunk_vectors(document_id TEXT,chunk_index INTEGER);
            INSERT INTO document_chunks VALUES('kept',1);
            INSERT INTO document_chunk_vectors VALUES('kept',1),('orphan',1);")
            .unwrap();
    }
    assert_eq!(&fs::read(&paths[0]).unwrap()[18..20], &[2, 2]);
    let file = paths[0].with_file_name("manifest.json");
    let mut manifest: Json = contract::json_file(&file, None).unwrap();
    let (source_hash, hashes) = contract::source_digest(&paths).unwrap();
    manifest["entries"]["core.db"] = json!(hashes[0]);
    manifest["sizes"]["core.db"] = json!(paths[0].metadata().unwrap().len());
    let encoded = serde_json::to_vec(&manifest).unwrap();
    put(&file, &encoded);
    raw["snapshot"] = json!(digest(&encoded));
    raw["source_hash"] = json!(source_hash);

    let r = parsed(&raw);
    let inputs = r.load(Action::Primary).unwrap();
    let hooks = Hooks {
        library_override: None,
        memory: |source, dst, _, _| {
            let count: i64 =
                source.query_row("SELECT count(*) FROM document_chunk_vectors", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(count, 1);
            assert!(
                source
                    .prepare("SELECT 1 FROM document_chunk_vectors WHERE document_id='kept'")?
                    .exists([])?
            );
            backup(source, dst)
        },
        ..HOOKS
    };
    let open = || Prepared::open(&r, Action::Primary, &inputs, Some(hooks)).unwrap();
    let prepared = open();
    let mut models = registry();
    models.primary.core.extend(
        crate::mapping::library::TABLES
            .iter()
            .filter(|m| matches!(m.source, "document_chunks" | "document_chunk_vectors"))
            .copied(),
    );
    models.check_names(&prepared.paths[0]).unwrap();
    prepared.verify(&r).unwrap();
    let files = fs::read_dir(r.batch_root.join(".primary-stage"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<BTreeSet<_>>();
    assert_eq!(files, BTreeSet::from(prepared.paths.clone()));
    let hash = prepared.hash.clone();
    drop(prepared);
    let replay = open();
    assert_eq!(replay.hash, hash);
    replay.verify(&r).unwrap();
    let original = source::Source::reader(&paths[0]).unwrap();
    assert_eq!(
        original
            .0
            .query_row("SELECT count(*) FROM document_chunk_vectors", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        2
    );
}
