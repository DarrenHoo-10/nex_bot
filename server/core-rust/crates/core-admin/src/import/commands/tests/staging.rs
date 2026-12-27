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
    library: |source, dst| {
        backup(source, dst)?;
        assert_eq!(
            dst.execute("DELETE FROM user_preferences WHERE key='fixture-1'", [])?,
            1
        );
        Ok(())
    },
    memory: |source, dst, _, journal| {
        assert!(
            !source
                .prepare("SELECT 1 FROM user_preferences WHERE key='fixture-1'")?
                .exists([])?
        );
        if let Some(path) = journal {
            assert!(path.ends_with(".primary-stage/forget-journal.json"));
            assert_eq!(fs::read(path)?, b"sealed");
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
    let [_, _, raw] = fixture(&dir.0, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), 123);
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
    let [_, _, raw] = fixture(&dir.0, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), 123);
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
    r.verify_files(Action::Primary, &inputs.paths).unwrap();
    put(&inputs.paths[0], b"changed");
    let forbidden = Hooks {
        library: |_, _| panic!("unverified input"),
        ..HOOKS
    };
    assert!(matches!(
        Prepared::open(&r, Action::Primary, &inputs, Some(forbidden)),
        Err(Error::Integrity)
    ));
}
