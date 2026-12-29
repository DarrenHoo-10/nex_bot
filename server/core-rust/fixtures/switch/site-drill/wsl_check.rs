// Included in the throwaway Linux controller only, next to the real owner code.
#[cfg(all(test, feature = "isolated-site-drill"))]
#[test]
#[ignore = "requires the separate private WSL component root with PG17 and launchctl"]
fn wsl_job_and_pg_owner() {
    use std::io::{BufRead, BufReader};
    let root = Path::new(mode::DRILL);
    assert!(rehearsal());
    let mut manager = Command::new("/usr/bin/python3")
        .arg("-B")
        .arg(root.join("server/core-rust/fixtures/switch/site-drill/wsl_check.py"))
        .arg(root)
        .arg("--hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(manager.stdout.take().unwrap());
    let mut ready = String::new();
    output.read_line(&mut ready).unwrap();
    assert_eq!(ready.trim(), "ready");
    let result = std::panic::catch_unwind(|| {
        assert_eq!(mac::jobs(mode::Mode::Drill)[0], Some(true));
        let mut site: Site =
            serde_json::from_str(include_str!("../../../../../ops/site.example.json")).unwrap();
        site.mode = mode::Mode::Drill;
        site.postgres.bin = BIN.into();
        site.postgres.source.port = 56432;
        site.postgres.source.socket = root.join("run/pg");
        safe_install(&root.join("control"), &site).unwrap();
        let cut = Uuid::new_v4();
        sql(&site, "postgres", &format!("{};", create_sql(cut))).unwrap();
        enable_peer(&site, cut).unwrap();
        sql(&site, "postgres", &restrict_sql(cut)).unwrap();
        let db = name(cut);
        sql(
            &site,
            &db,
            &format!(
                "DO $$ BEGIN IF current_user <> 'nex_bootstrap' OR inet_server_addr() IS NOT NULL
             OR current_setting('nexbot.cut_id') <> '{cut}' OR current_database() <> '{db}'
             OR current_setting('data_directory') <> '{}/pg17'
             THEN RAISE EXCEPTION 'wrong owner or database'; END IF; END $$;",
                root.display()
            ),
        )
        .unwrap();
        assert!(sql(&site, "nex_core", "SELECT 1").is_err());
    });
    manager.stdin.take().unwrap().write_all(b"C").unwrap();
    assert!(manager.wait().unwrap().success());
    assert_ne!(mac::jobs(mode::Mode::Drill)[0], Some(true));
    result.unwrap();
}
