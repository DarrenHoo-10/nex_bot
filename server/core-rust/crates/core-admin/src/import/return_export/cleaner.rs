//! Controller bridge. Only authenticated, scope-checked evidence crosses the
//! anonymous pipe. The controller and logs see a boolean, never the snapshot.
use super::{Error, Result, Scope, Snapshot, Supplement, files, load};
use core_store::domains::identity::protection::{ProtectionLog, Record, Tail, scan};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};
use uuid::Uuid;

#[derive(Deserialize)]
struct Selection {
    scope: Scope,
    directory: PathBuf,
    key_file: PathBuf,
    meta: Supplement,
}
#[derive(Deserialize)]
struct Input {
    version: u8,
    cut_id: Uuid,
    cut_epoch: u64,
    edge: Uuid,
    wid: Uuid,
    node: PathBuf,
    cleaner_js: PathBuf,
    cleaner_sha256: String,
    logs: Option<[PathBuf; 2]>,
    offline: Option<bool>,
    emergency: Option<bool>,
    export: Option<Selection>,
    exported_ms: Option<i64>,
    supplement: Option<PathBuf>,
}

fn snapshot(input: &Input, scope: Scope, now: i64) -> Result<Option<Snapshot>> {
    if input.emergency == Some(true) {
        if input.offline.is_none()
            || input.export.is_some()
            || input.supplement.is_some()
            || input.exported_ms.is_some()
        {
            return Err(Error::Invalid);
        }
        return Ok(None);
    }
    let selected = input.export.as_ref().ok_or(Error::Invalid)?;
    let meta = &selected.meta;
    if input.offline.is_none()
        || (input.offline == Some(false) && !meta.frozen)
        || selected.scope != scope
        || Some(meta.captured_ms) != input.exported_ms
        || input.supplement.as_ref()
            != Some(&meta.path(&super::archive::directory(&selected.directory, scope))?)
    {
        return Err(Error::Integrity);
    }
    load(&selected.directory, &selected.key_file, scope, meta, now).map(Some)
}

#[derive(Serialize)]
struct LogIssue {
    issue: &'static str,
    retained: usize,
    untrusted_from_ms: i64,
}

// Hash and scan the same open file. Replacing the pathname between these
// steps must not change which records the controller's digest authenticates.
fn verified_log(path: &Path, expected: &Value) -> Result<Option<File>> {
    // The controller deliberately omits the digest of a scope it could
    // not read safely. Never open that path, even if it now looks usable.
    if expected.is_null() {
        return Ok(None);
    }
    if !expected.is_string() {
        return Err(Error::Invalid);
    }
    files::private(path, false).map_err(|_| Error::Source)?;
    let mut file = crate::import::source::regular_file(path).map_err(|_| Error::Source)?;
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf).map_err(|_| Error::Source)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    if expected != &core_domain::domains::identity::hex(digest.finish().as_ref()) {
        return Err(Error::Integrity);
    }
    Ok(Some(file))
}

// scan rewinds the file and visits only verified frames. Never resume past
// a bad frame, but retain every preceding record for the caller.
fn log(
    file: &mut File,
    scope: Scope,
    public: bool,
    records: &mut Vec<Record>,
) -> Option<&'static str> {
    let expected = if public { scope.edge } else { scope.wid };
    match scan(file, scope.cut_id, |record| {
        if record.action.edge() != public || record.wid.unwrap_or(scope.edge) != expected {
            return Err(core_domain::CoreError::Invalid);
        }
        records.push(record);
        Ok(())
    }) {
        Ok(Tail::Complete) => None,
        Ok(Tail::Incomplete(_)) => Some("incomplete"),
        Err(core_domain::CoreError::Busy) => Some("unreadable"),
        Err(_) => Some("corrupt"),
    }
}

#[derive(Serialize)]
struct Request {
    action: &'static str,
    ctx: Value,
    snapshot: Option<Snapshot>,
    records: Vec<Record>,
    log_issues: BTreeMap<&'static str, LogIssue>,
    #[cfg(test)]
    test_only: bool,
}

fn evidence(action: &'static str, ctx: Value, input: &Input) -> Result<Request> {
    let scope = Scope {
        cut_id: input.cut_id,
        cut_epoch: input.cut_epoch,
        edge: input.edge,
        wid: input.wid,
    };
    scope.validate()?;
    if input.version != 2 {
        return Err(Error::Invalid);
    }
    let mut req = Request {
        action,
        ctx,
        snapshot: None,
        records: Vec::new(),
        log_issues: BTreeMap::new(),
        #[cfg(test)]
        test_only: true,
    };
    if action == "decrypt-probe" {
        return Ok(req);
    }
    let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
    req.snapshot = snapshot(input, scope, now)?;
    // Frames carry no time. Bound the gap conservatively by cut start
    // even when we retained a verified prefix. Zero means no bound.
    let start = req.ctx["root"]
        .as_str()
        .and_then(|dir| crate::switch::Journal::read(Path::new(dir)).ok())
        .filter(|s| s.cut_id == scope.cut_id && s.cut_epoch == scope.cut_epoch)
        .map_or(0, |s| s.started.max(0));
    let sums = req.ctx["input"]["protection"]
        .as_array()
        .filter(|v| v.len() == 2)
        .ok_or(Error::Invalid)?;
    for (i, path) in input
        .logs
        .as_ref()
        .ok_or(Error::Invalid)?
        .iter()
        .enumerate()
    {
        let dir = path.parent().ok_or(Error::Invalid)?;
        if ProtectionLog::path(dir, scope.cut_id, (i == 1).then_some(scope.wid)) != *path {
            return Err(Error::Integrity);
        }
        let before = req.records.len();
        let issue = match verified_log(path, &sums[i]) {
            Ok(Some(mut file)) => log(&mut file, scope, i == 0, &mut req.records),
            Ok(None) => match path.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Some("missing"),
                _ => Some("unreadable"),
            },
            Err(Error::Source) => Some("unreadable"),
            // A readable file with a different digest invalidates this attempt.
            Err(e) => return Err(e),
        };
        if let Some(issue) = issue {
            let source = if input.emergency == Some(true) {
                "emergency"
            } else if input.offline == Some(false)
                && req.snapshot.as_ref().is_some_and(|s| s.frozen)
            {
                "frozen_export"
            } else {
                return Err(Error::Integrity);
            };
            let area = if i == 0 { "edge" } else { "workspace" };
            let retained = req.records.len() - before;
            let frame = retained + 1;
            eprintln!(
                "return {action} warning {area} log_{issue} frame={frame} retained={retained} untrusted_from_ms={start} {source}"
            );
            req.log_issues.insert(
                area,
                LogIssue {
                    issue,
                    retained,
                    untrusted_from_ms: start,
                },
            );
        }
    }
    Ok(req)
}

fn installed(path: &Path) -> Result<()> {
    if !path.is_absolute() || !path.is_file() || path.symlink_metadata()?.is_symlink() {
        return Err(Error::Invalid);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for parent in path.ancestors() {
            let m = parent.symlink_metadata()?;
            if m.is_symlink()
                || m.uid() != 0
                || (m.mode() & 0o022 != 0 && !(m.is_dir() && m.mode() & 0o1000 != 0))
            {
                return Err(Error::Invalid);
            }
        }
    }
    Ok(())
}

// Read the protected configuration directly. Do not accept a second
// JS path or digest from stdin, command arguments or a sidecar.
fn configure(ctx: &mut Value) -> Result<()> {
    let root = PathBuf::from(ctx["root"].as_str().ok_or(Error::Invalid)?);
    let ops: Value = files::json(&root.join("operations.json")).map_err(|_| Error::Invalid)?;
    // The controller takes accounts from the stopped cut, never the
    // installation or preflight inventory. Only read static settings here.
    for field in ["node", "vault", "issuer"] {
        if ops[field].is_null() || (!ctx[field].is_null() && ctx[field] != ops[field]) {
            return Err(Error::Invalid);
        }
        ctx[field] = ops[field].clone();
    }
    let program = &ops["cleaner_js"];
    if !program["path"].is_string() || !program["sha256"].is_string() {
        return Err(Error::Invalid);
    }
    ctx["cleaner_js"] = program["path"].clone();
    ctx["cleaner_sha256"] = program["sha256"].clone();
    Ok(())
}

// Preserve the exact controller input. JSON.parse in Node cannot safely
// represent an arbitrary PostgreSQL system identifier as a number.
fn validate(ctx: &mut Value, input: &Input) -> Result<()> {
    use crate::switch::return_check::{CHECKS, Inputs};
    let proof = &ctx["input"];
    let _: Inputs = serde_json::from_value(proof.clone()).map_err(|_| Error::Invalid)?;
    let system = ctx["pg_system_id"]
        .as_i64()
        .ok_or(Error::Invalid)?
        .to_string();
    let attempt: Uuid =
        serde_json::from_value(proof["attempt"].clone()).map_err(|_| Error::Invalid)?;
    let root = Path::new(ctx["batch_root"].as_str().ok_or(Error::Invalid)?);
    let candidate = Path::new(ctx["candidate"].as_str().ok_or(Error::Invalid)?);
    // The controller sends a BTreeSet serialized as a strictly ordered array.
    // Reject malformed context before touching a fresh candidate.
    let mut previous = "";
    for item in ctx["retired_subjects"].as_array().ok_or(Error::Invalid)? {
        let subject = item.as_str().ok_or(Error::Invalid)?;
        if subject <= previous {
            return Err(Error::Invalid);
        }
        previous = subject;
    }
    if !ctx["accounts"].is_object()
        || ctx["required_checks"] != serde_json::json!(CHECKS)
        || attempt.is_nil()
        || candidate != root.join(attempt.to_string())
        || proof["pg_system_id"].as_str() != Some(&system)
        || [
            "cut_id",
            "cut_epoch",
            "rollback_id",
            "epoch",
            "offline",
            "emergency",
        ]
        .iter()
        .any(|k| proof[*k] != ctx[*k])
        || proof["supplement_sha256"] != ctx["export"]["meta"]["sha256"]
        || proof["frozen_ms"].is_null() != (input.offline == Some(true))
    {
        return Err(Error::Integrity);
    }
    ctx["pg_system_id"] = Value::String(system);
    Ok(())
}

fn stage(line: &[u8]) -> Option<&'static str> {
    match line {
        b"open" => Some("open"),
        b"restore" => Some("restore"),
        b"privacy" => Some("privacy"),
        b"reset" => Some("reset"),
        b"checks" => Some("checks"),
        b"hash" => Some("hash"),
        b"blocked" => Some("blocked"),
        b"error" => Some("error"),
        b"invalid_state" => Some("invalid_state"),
        _ => None,
    }
}

fn node_command(node: &Path) -> Command {
    let mut command = Command::new(node);
    command.env_clear();
    // On Windows the Node 24 runtime cannot initialize the OS random
    // provider without SystemRoot. Never inherit unrelated environment.
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    command
}

// Never echo an untrusted stderr line. Emit only allowlisted events and a
// five-second heartbeat, even while synchronous SQLite calls block Node.
fn process(req: &Request, input: &Input) -> Result<bool> {
    let action = req.action;
    let mut child = node_command(&input.node)
        .arg(&input.cleaner_js)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child.stderr.take().ok_or(Error::Source)?;
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut buf = Vec::with_capacity(64);
            let mut overflow = false;
            loop {
                buf.clear();
                let Ok(n) = reader.by_ref().take(64).read_until(b'\n', &mut buf) else {
                    break;
                };
                if n == 0 {
                    break;
                }
                if buf.last() != Some(&b'\n') {
                    overflow = true;
                    continue;
                }
                buf.pop();
                if !overflow && let Some(code) = stage(&buf) {
                    eprintln!("return {action} {code}");
                }
                overflow = false;
            }
        });
        scope.spawn(move || {
            let result = (|| {
                let mut writer = BufWriter::new(child.stdin.take().ok_or(Error::Source)?);
                serde_json::to_writer(&mut writer, req).map_err(|_| Error::Source)?;
                writer.flush()?;
                drop(writer);
                Ok::<_, Error>(())
            })();
            if result.is_err() {
                let _ = child.kill();
            }
            let output = child.wait_with_output();
            let _ = tx.send((result, output));
        });
        let mut elapsed = 0;
        let (write, result) = loop {
            match rx.recv_timeout(std::time::Duration::from_secs(5)) {
                Ok(value) => break value,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(Error::Source),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    elapsed += 5;
                    eprintln!("return {action} progress seconds={elapsed}");
                }
            }
        };
        write?;
        let output = result?;
        if !output.status.success() {
            return Err(Error::Integrity);
        }
        serde_json::from_slice::<bool>(&output.stdout).map_err(|_| Error::Integrity)
    })
}

fn invoke(action: &'static str, mut ctx: Value) -> Result<bool> {
    configure(&mut ctx)?;
    let input: Input = serde_json::from_value(ctx.clone()).map_err(|_| Error::Invalid)?;
    installed(&input.node)?;
    installed(&input.cleaner_js)?;
    if input.node.file_stem() != Some("node".as_ref())
        || input.cleaner_js.file_name() != Some("return-cleaner.mjs".as_ref())
        || files::hash(&input.cleaner_js).map_err(|_| Error::Source)? != input.cleaner_sha256
    {
        return Err(Error::Invalid);
    }
    if action != "decrypt-probe" {
        validate(&mut ctx, &input)?;
    }
    let req = evidence(action, ctx, &input)?;
    process(&req, &input)
}
fn run(action: &'static str, args: &[OsString]) -> ExitCode {
    let result = (|| {
        if !args.is_empty() {
            return Err(Error::Invalid);
        }
        let ctx: Value = serde_json::from_reader(io::stdin().lock().take(1 << 20))
            .map_err(|_| Error::Invalid)?;
        invoke(action, ctx)
    })();
    match result {
        Ok(ok) => {
            println!("{ok}");
            ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!("return {action} error");
            println!("false");
            ExitCode::FAILURE
        }
    }
}
pub(crate) const COMMANDS: &[crate::Command] = &[
    crate::Command {
        name: "sanitize",
        run: |a| run("sanitize", a),
    },
    crate::Command {
        name: "verify",
        run: |a| run("verify", a),
    },
    crate::Command {
        name: "decrypt-probe",
        run: |a| run("decrypt-probe", a),
    },
];
#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::return_export::archive::Store;
    use core_domain::domains::identity::{hash, sha};
    use core_store::domains::identity::protection::Action;
    use serde_json::json;

    pub(super) fn frame(scope: Scope, action: Action, object: &str) -> Vec<u8> {
        let (wid, operation_id, event_id) = if action.edge() {
            (
                None,
                None,
                hash(&format!("{}/{}/{object}/1", scope.cut_id, action.name())),
            )
        } else {
            let json =
                serde_json::to_string(&(scope.cut_id, scope.wid, "op", action, object, 1)).unwrap();
            (Some(scope.wid), Some("op".into()), hash(&json))
        };
        let bytes = serde_json::to_vec(&Record {
            cut_id: scope.cut_id,
            event_id,
            wid,
            operation_id,
            action,
            object: object.into(),
            version: 1,
        })
        .unwrap();
        let mut frame = (bytes.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&bytes);
        frame.extend(sha(&bytes));
        frame
    }

    #[test]
    fn verified_frames_come_from_the_file_that_was_hashed() {
        let temp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let path = temp.path().join("log");
        let scope = Scope {
            cut_id: Uuid::new_v4(),
            cut_epoch: 1,
            edge: Uuid::new_v4(),
            wid: Uuid::new_v4(),
        };
        files::create(&path)
            .unwrap()
            .write_all(&frame(scope, Action::MessageForget, "before"))
            .unwrap();
        let bound = json!(files::hash(&path).unwrap());
        let mut file = verified_log(&path, &bound).unwrap().unwrap();
        std::fs::rename(&path, temp.path().join("old")).unwrap();
        files::create(&path)
            .unwrap()
            .write_all(&frame(scope, Action::MessageForget, "after"))
            .unwrap();
        assert!(verified_log(&path, &bound).is_err());
        let mut records = Vec::new();
        assert_eq!(log(&mut file, scope, false, &mut records), None);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].object, "before");
    }

    #[test]
    fn valid_prefix_survives_truncation_and_corruption_in_both_phases() {
        let dir = files::Temporary::dir(&std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let root = dir.path();
        let scope = Scope {
            cut_id: Uuid::new_v4(),
            cut_epoch: 1,
            edge: Uuid::new_v4(),
            wid: Uuid::new_v4(),
        };
        let edge = ProtectionLog::path(root, scope.cut_id, None);
        let work = ProtectionLog::path(root, scope.cut_id, Some(scope.wid));
        let mut public = files::create(&edge).unwrap();
        let mut private = files::create(&work).unwrap();
        for action in [Action::Isolate, Action::Deleted] {
            public
                .write_all(&frame(scope, action, &Uuid::new_v4().to_string()))
                .unwrap();
        }
        let logout = frame(scope, Action::Session, &"a".repeat(64));
        public.write_all(&logout).unwrap();
        public.write_all(&logout[..logout.len() / 2]).unwrap();
        private
            .write_all(&frame(scope, Action::MessageForget, "first"))
            .unwrap();
        let mut damaged = frame(scope, Action::TopicForget, "bad");
        *damaged.last_mut().unwrap() ^= 1;
        private.write_all(&damaged).unwrap();
        private
            .write_all(&frame(scope, Action::TopicForget, "after"))
            .unwrap();
        drop((public, private));
        let key = root.join("test-key");
        files::create(&key).unwrap().write_all(&[34; 32]).unwrap();
        let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
        let mut data = Snapshot::new(scope, now);
        data.public_ready = true;
        data.frozen = true;
        let meta = Store::open(root, &key, scope)
            .unwrap()
            .publish(&data)
            .unwrap();
        let path = meta
            .path(&super::super::archive::directory(root, scope))
            .unwrap();
        let mut ctx = json!({"version":2,"cut_id":scope.cut_id,"cut_epoch":1,"edge":scope.edge,"wid":scope.wid,
            "node":"node","cleaner_js":"return-cleaner.mjs","cleaner_sha256":"test",
            "input":{"protection":[files::hash(&edge).unwrap(),files::hash(&work).unwrap()]},
            "logs":[edge,work],"offline":false,"emergency":false,"supplement":path,"exported_ms":now,
            "export":{"meta":meta,"scope":scope,"directory":root,"key_file":key}});
        let read = |action, ctx: &Value| {
            evidence(
                action,
                ctx.clone(),
                &serde_json::from_value(ctx.clone()).unwrap(),
            )
        };
        for phase in ["sanitize", "verify"] {
            let mut offline = ctx.clone();
            offline["offline"] = json!(true);
            assert!(read(phase, &offline).is_err());
        }
        for (emergency, offline) in [(false, false), (true, true), (true, false)] {
            ctx["offline"] = json!(offline);
            ctx["emergency"] = json!(emergency);
            if emergency {
                for k in ["export", "exported_ms", "supplement"] {
                    ctx[k] = Value::Null;
                }
            }
            for phase in ["sanitize", "verify"] {
                let req = read(phase, &ctx).unwrap();
                assert_eq!(
                    req.records.iter().map(|r| r.action).collect::<Vec<_>>(),
                    [
                        Action::Isolate,
                        Action::Deleted,
                        Action::Session,
                        Action::MessageForget
                    ]
                );
                assert_eq!(req.records[3].object, "first");
                assert_eq!(
                    json!(req.log_issues),
                    json!({
                        "edge":{"issue":"incomplete","retained":3,"untrusted_from_ms":0},
                        "workspace":{"issue":"corrupt","retained":1,"untrusted_from_ms":0}
                    })
                );
            }
        }
    }

    #[test]
    fn unreadable_scope_never_hides_the_other_log_or_bypasses_its_digest() {
        let dir = files::Temporary::dir(&std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let root = dir.path();
        let scope = Scope {
            cut_id: Uuid::new_v4(),
            cut_epoch: 1,
            edge: Uuid::new_v4(),
            wid: Uuid::new_v4(),
        };
        let edge = ProtectionLog::path(root, scope.cut_id, None);
        let work = ProtectionLog::path(root, scope.cut_id, Some(scope.wid));
        files::create(&work)
            .unwrap()
            .write_all(&frame(scope, Action::MessageForget, "keep"))
            .unwrap();
        let key = root.join("test-key");
        files::create(&key).unwrap().write_all(&[13; 32]).unwrap();
        let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
        let mut data = Snapshot::new(scope, now);
        data.public_ready = true;
        data.frozen = true;
        let meta = Store::open(root, &key, scope)
            .unwrap()
            .publish(&data)
            .unwrap();
        let path = meta
            .path(&super::super::archive::directory(root, scope))
            .unwrap();
        let mut ctx = json!({"version":2,"cut_id":scope.cut_id,"cut_epoch":1,"edge":scope.edge,"wid":scope.wid,
            "node":"node","cleaner_js":"return-cleaner.mjs","cleaner_sha256":"test",
            "input":{"protection":[null,files::hash(&work).unwrap()]},"logs":[edge,work],
            "offline":false,"emergency":false,"supplement":path,"exported_ms":now,
            "export":{"meta":meta,"scope":scope,"directory":root,"key_file":key}});
        let read = |phase, ctx: &Value| {
            evidence(
                phase,
                ctx.clone(),
                &serde_json::from_value(ctx.clone()).unwrap(),
            )
        };
        let check = |ctx: &Value| {
            for phase in ["sanitize", "verify"] {
                let req = read(phase, ctx).unwrap();
                assert_eq!(req.records.len(), 1);
                assert_eq!(req.records[0].object, "keep");
                assert_eq!(req.log_issues.len(), 1);
                assert_eq!(req.log_issues["edge"].issue, "unreadable");
                assert_eq!(req.log_issues["edge"].retained, 0);
                let mut changed = ctx.clone();
                changed["input"]["protection"][1] = json!(hash("other"));
                assert!(read(phase, &changed).is_err());
            }
        };
        assert_eq!(
            read("sanitize", &ctx).unwrap().log_issues["edge"].issue,
            "missing"
        );
        std::fs::create_dir(&edge).unwrap();
        check(&ctx);
        ctx["offline"] = json!(true);
        assert!(read("sanitize", &ctx).is_err() && read("verify", &ctx).is_err());
        ctx["emergency"] = json!(true);
        for k in ["export", "supplement", "exported_ms"] {
            ctx[k] = Value::Null;
        }
        check(&ctx);
        ctx["offline"] = json!(false);
        ctx["input"]["protection"][0] = json!(hash("pinned"));
        check(&ctx);
        std::fs::remove_dir(&edge).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&work, &edge).unwrap();
            check(&ctx);
            std::fs::remove_file(&edge).unwrap();
            std::fs::write(&edge, b"not private").unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&edge, std::fs::Permissions::from_mode(0o644)).unwrap();
            check(&ctx);
            std::fs::remove_file(&edge).unwrap();
        }
        // A file appearing after assessment still has no authenticated digest.
        files::create(&edge)
            .unwrap()
            .write_all(&frame(scope, Action::Session, &"f".repeat(64)))
            .unwrap();
        ctx["input"]["protection"][0] = Value::Null;
        check(&ctx);
    }

    #[test]
    fn stderr_whitelist_and_pinned_operation_program() {
        assert_eq!(stage(b"privacy"), Some("privacy"));
        for rejected in [
            b"privacy sensitive".as_slice(),
            b"secret=private",
            b"/dir/path",
            b"checks\nsecret",
            b"1234",
            b"error: sqlite query",
            b"error\r",
        ] {
            assert_eq!(stage(rejected), None);
        }
        let temp = files::Temporary::dir(&std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let root = temp.path();
        let ops = root.join("operations.json");
        let mut config = json!({"node":"node","vault":"key","issuer":"fixture"});
        files::save(&ops, &config).unwrap();
        let mut ctx = json!({"root":root,"cleaner_js":"untrusted","cleaner_sha256":"untrusted"});
        assert!(configure(&mut ctx).is_err());
        config["cleaner_js"] = json!({"path":"return-cleaner.mjs","sha256":"pinned"});
        files::save(&ops, &config).unwrap();
        configure(&mut ctx).unwrap();
        assert_eq!(ctx["cleaner_js"], "return-cleaner.mjs");
        assert_eq!(ctx["cleaner_sha256"], "pinned");
        assert!(ctx.get("accounts").is_none());
        // An old installation file cannot repopulate a removed account
        // or override a registration between rehearsal and the stop.
        config["accounts"] = json!({"old":"stale"});
        files::save(&ops, &config).unwrap();
        for stopped in [json!({}), json!({"new":"current"})] {
            ctx["accounts"] = stopped.clone();
            configure(&mut ctx).unwrap();
            assert_eq!(ctx["accounts"], stopped);
        }
    }

    #[test]
    fn only_read_the_selected_ciphertext_and_scoped_log_pair() {
        let temp = files::Temporary::dir(&std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let root = temp.path();
        let scope = Scope {
            cut_id: Uuid::new_v4(),
            cut_epoch: 2,
            edge: Uuid::new_v4(),
            wid: Uuid::new_v4(),
        };
        let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
        let key = root.join("key");
        files::create(&key).unwrap().write_all(&[33; 32]).unwrap();
        let store = Store::open(root, &key, scope).unwrap();
        let mut data = Snapshot::new(scope, now);
        data.public_ready = true;
        let meta = store.publish(&data).unwrap();
        let path = meta
            .path(&super::super::archive::directory(root, scope))
            .unwrap();
        let edge = ProtectionLog::path(root, scope.cut_id, None);
        let work = ProtectionLog::path(root, scope.cut_id, Some(scope.wid));
        files::create(&edge).unwrap();
        files::create(&work).unwrap();
        let mut ctx = json!({"version":2,"cut_id":scope.cut_id,"cut_epoch":2,"wid":scope.wid,"edge":scope.edge,
            "node":"node","cleaner_js":"return-cleaner.mjs","cleaner_sha256":"test",
            "input":{"protection":[files::hash(&edge).unwrap(),files::hash(&work).unwrap()]},
            "logs":[edge,work],"supplement":path,"exported_ms":now,"offline":true,"emergency":false,
            "export":{"meta":meta,"scope":scope,"directory":root,"key_file":key}});
        let read = |ctx: &Value| {
            evidence(
                "sanitize",
                ctx.clone(),
                &serde_json::from_value(ctx.clone()).unwrap(),
            )
        };
        assert!(read(&ctx).unwrap().snapshot.is_some());
        let mut online = ctx.clone();
        online["offline"] = json!(false);
        assert!(read(&online).is_err());
        // A forged bit in the external manifest cannot upgrade the
        // encrypted periodic export even with an intact log pair.
        online["export"]["meta"]["frozen"] = json!(true);
        assert!(read(&online).is_err());
        data.frozen = true;
        let fresh = store.publish(&data).unwrap();
        online["export"]["meta"] = json!(fresh);
        online["supplement"] = json!(
            fresh
                .path(&super::super::archive::directory(root, scope))
                .unwrap()
        );
        assert!(read(&online).unwrap().log_issues.is_empty());
        ctx["supplement"] = json!(root.join("unselected"));
        assert!(read(&ctx).is_err());
        ctx["supplement"] = json!(path);
        ctx["logs"] = json!([work, edge]);
        assert!(read(&ctx).is_err());
        ctx["logs"] = json!([edge, work]);
        std::fs::write(&work, [1u8]).unwrap();
        assert!(read(&ctx).is_err());
        assert!(read(&online).is_err()); // changed after pinning
        ctx["input"]["protection"][1] = json!(files::hash(&work).unwrap());
        assert!(read(&ctx).is_err());
        online["input"] = ctx["input"].clone();
        assert_eq!(
            read(&online).unwrap().log_issues["workspace"].issue,
            "incomplete"
        );
        std::fs::write(&edge, [255u8; 4]).unwrap();
        online["input"]["protection"][0] = json!(files::hash(&edge).unwrap());
        let fallback = read(&online).unwrap();
        assert_eq!(fallback.log_issues["edge"].issue, "corrupt");
        assert_eq!(fallback.log_issues["workspace"].issue, "incomplete");
        assert!(fallback.snapshot.unwrap().frozen);
        ctx["input"] = online["input"].clone();
        assert!(read(&ctx).is_err());
        ctx["emergency"] = json!(true);
        assert!(read(&ctx).is_err());
        for k in ["export", "supplement", "exported_ms"] {
            ctx[k] = Value::Null;
        }
        ctx["offline"] = json!(false);
        let emergency = read(&ctx).unwrap();
        assert!(emergency.snapshot.is_none());
        assert_eq!(emergency.log_issues["workspace"].issue, "incomplete");
    }
}

#[cfg(all(test, windows))]
#[path = "handback.rs"]
mod handback;
