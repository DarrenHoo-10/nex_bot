use super::*;
#[test]
fn warning_format_is_closed_and_stream_is_drained_after_limit() {
    for message in [
        "warning edge log_missing frame=0 untrusted_from_ms=0 emergency",
        "warning workspace log_corrupt frame=18 retained=17 untrusted_from_ms=1234 frozen_export",
    ] {
        assert!(warning(message.as_bytes()));
        assert!(!warning(format!("{message} user-input").as_bytes()));
        assert!(!warning(
            message.replace("frame=", "frame=free-text").as_bytes()
        ));
    }
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let path = tmp.path().join("test.log");
    let file = files::create(&path).unwrap();
    file.set_len(CAP - 1).unwrap();
    let data = b"return verify checks\nreturn verify open\n";
    let mut buf = &data[..];
    capture("verify", &mut buf, file).unwrap();
    assert!(buf.is_empty());
    assert!(std::fs::metadata(path).unwrap().len() <= CAP);
}
#[test]
fn diagnostic_stream_is_bounded_private_and_append_only() {
    let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let cut = Uuid::new_v4();
    let ctx = json!({"root":root.path(),"cut_id":cut});
    let f = open("sanitize", &ctx).unwrap().unwrap();
    let fragment = format!(
        "return sanitize open\nreturn verify blocked\nreturn sanitize progress seconds=5\r\nreturn sanitize error message\n{}\u{20}return sanitize hash\nreturn sanitize blocked\n",
        "X".repeat(127)
    );
    capture("sanitize", fragment.as_bytes(), f).unwrap();
    let f = open("sanitize", &ctx).unwrap().unwrap();
    capture("sanitize", &b"return sanitize checks\n"[..], f).unwrap();
    let logs = paths(root.path(), cut);
    assert_eq!(
        logs,
        vec![root.path().join(format!("logs/sanitize-{cut}.log"))]
    );
    assert!(paths(root.path(), Uuid::new_v4()).is_empty());
    assert_eq!(
        std::fs::read_to_string(&logs[0]).unwrap(),
        "return sanitize begin\nreturn sanitize open\nreturn sanitize progress seconds=5\nreturn sanitize blocked\nreturn sanitize begin\nreturn sanitize checks\n"
    );
    assert!(open("../verify", &ctx).unwrap().is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&logs[0]).unwrap().mode() & 0o7777, 0o600);
    }
}

#[test]
fn failure_tail_is_from_one_call_and_excludes_free_text() {
    let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let first = Some(Uuid::new_v4());
    let retry = Some(Uuid::new_v4());
    assert!(current_log(root.path(), first).is_none());
    for (id, stage) in [(first, "open"), (retry, "reset")] {
        let file = attempt_log(root.path(), id).unwrap();
        let data =
            format!("return sanitize {stage}\nreturn verify error secret\nreturn bad open\n");
        let received = collect(data.as_bytes(), file, |_| panic!("unexpected alert"));
        let log = current_log(root.path(), id).unwrap();
        assert_eq!(
            std::fs::read_to_string(log).unwrap(),
            format!("return sanitize {stage}\n")
        );
        let mut rendered = Vec::new();
        HookLog::render(false, Some(received), |s| rendered.push(s.to_owned()));
        assert!(rendered.is_empty());
    }
    let lines = "return inspect begin\nreturn public open\nreturn verify restore\nreturn verify privacy\nreturn verify reset\nreturn verify checks\nreturn verify hash\nreturn verify blocked\n";
    let hidden = format!(
        "token=not-for-logs\n{}return verify open\nreturn verify progress seconds=5 extra\nreturn verify error /private/path\ninvalid\n",
        "x".repeat(256)
    );
    let file = attempt_log(root.path(), retry).unwrap();
    let received = collect(format!("{lines}{hidden}").as_bytes(), file, |_| {
        panic!("unexpected alert")
    });
    let mut rendered = Vec::new();
    HookLog::render(true, Some(received), |s| rendered.push(s.to_owned()));
    assert_eq!(&rendered[1..], &lines.lines().skip(2).collect::<Vec<_>>());
    let saved = std::fs::read_to_string(current_log(root.path(), retry).unwrap()).unwrap();
    assert_eq!(saved, format!("return sanitize reset\n{lines}"));
    assert!(current_log(root.path(), None).is_none());
}

#[test]
fn full_attempt_file_does_not_suppress_alerts_or_failure_tail() {
    let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let id = Some(Uuid::new_v4());
    let file = attempt_log(root.path(), id).unwrap().unwrap();
    file.set_len(CAP).unwrap();
    let alert = "return verify warning workspace log_corrupt frame=12 retained=10 untrusted_from_ms=0 emergency";
    let data = format!("{alert}\n{alert} unexpected\nreturn verify blocked\n");
    let mut warnings = Vec::new();
    let received = collect(data.as_bytes(), Some(file), |s| warnings.push(s.to_owned()));
    assert_eq!(warnings, [alert]);
    assert!(received.saved);
    assert_eq!(received.tail.back().unwrap(), "return verify blocked");
    assert_eq!(
        std::fs::metadata(current_log(root.path(), id).unwrap())
            .unwrap()
            .len(),
        CAP
    );
}

#[test]
fn import_and_probe_diagnostics_keep_only_fixed_codes() {
    let root = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let cut = Uuid::new_v4();
    let ctx = json!({"root":root.path(),"cut_id":cut});
    for (action, reason, code) in [
        (
            "public",
            "table=hidden target=hidden source_rows=15 rows=13 elapsed_us=7",
            "rows=13",
        ),
        (
            "export-return",
            "export-return failed (private data)",
            "error",
        ),
        (
            "admission",
            "first-cut probe refused (unknown reason)",
            "error",
        ),
        (
            "preflight",
            "missing import mappings [private data]",
            "missing_mappings",
        ),
        (
            "inspect",
            "first-cut probe refused (local measurement unavailable)",
            "unavailable",
        ),
        (
            "primary",
            "private snapshot cleanup incomplete",
            "cleanup_unconfirmed",
        ),
    ] {
        let file = open(action, &ctx).unwrap().unwrap();
        let data = format!("{reason}\nsecret material\n");
        capture(action, data.as_bytes(), file).unwrap();
        assert_eq!(
            std::fs::read_to_string(path(root.path(), action, cut)).unwrap(),
            format!("return {action} begin\nreturn {action} {code}\n")
        );
    }
}
