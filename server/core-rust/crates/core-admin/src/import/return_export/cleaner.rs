//! Controller bridge. Only authenticated, scope-checked evidence crosses the
//! anonymous pipe. The controller and logs see a boolean, never the snapshot.
use super::{Error, Result, Scope, Snapshot, Supplement, files, load};
use core_store::domains::identity::protection::{ProtectionLog, Record, Tail, scan};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, BufWriter, Read, Write},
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
        if input.offline != Some(true)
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
    if selected.scope != scope
        || Some(meta.captured_ms) != input.exported_ms
        || input.supplement.as_ref()
            != Some(&meta.path(&super::archive::directory(&selected.directory, scope))?)
    {
        return Err(Error::Integrity);
    }
    load(&selected.directory, &selected.key_file, scope, meta, now).map(Some)
}

fn log(path: &Path, scope: Scope, public: bool) -> Result<Vec<Record>> {
    let workspace = (!public).then_some(scope.wid);
    let dir = path.parent().ok_or(Error::Invalid)?;
    if ProtectionLog::path(dir, scope.cut_id, workspace) != path {
        return Err(Error::Integrity);
    }
    files::private(path, false).map_err(|_| Error::Source)?;
    let mut records = Vec::new();
    let expected = if public { scope.edge } else { scope.wid };
    let tail = scan(&mut File::open(path)?, scope.cut_id, |record| {
        if record.action.edge() != public || record.wid.unwrap_or(scope.edge) != expected {
            return Err(core_domain::CoreError::Invalid);
        }
        records.push(record);
        Ok(())
    })
    .map_err(|_| Error::Integrity)?;
    if tail != Tail::Complete {
        return Err(Error::Integrity);
    }
    Ok(records)
}

#[derive(Serialize)]
struct Request {
    action: &'static str,
    ctx: Value,
    snapshot: Option<Snapshot>,
    records: Vec<Record>,
    missing_logs: usize,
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
        missing_logs: 0,
    };
    if action == "decrypt-probe" {
        return Ok(req);
    }
    let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
    req.snapshot = snapshot(input, scope, now)?;
    for (i, path) in input
        .logs
        .as_ref()
        .ok_or(Error::Invalid)?
        .iter()
        .enumerate()
    {
        match log(path, scope, i == 0) {
            Ok(rows) => req.records.extend(rows),
            Err(_) if input.emergency == Some(true) || input.offline == Some(false) => {
                req.missing_logs += 1
            }
            Err(e) => return Err(e),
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

// The site controller already pins operations.json. Older site programs
// pass only the control root. Keep deployment-specific paths outside the
// binary, and pass just the fields actually needed by the offline process.
fn configure(ctx: &mut Value) -> Result<()> {
    let root = PathBuf::from(ctx["root"].as_str().ok_or(Error::Invalid)?);
    let ops: Value = files::json(&root.join("operations.json")).map_err(|_| Error::Invalid)?;
    for field in ["node", "vault", "issuer", "accounts"] {
        if ops[field].is_null() || (!ctx[field].is_null() && ctx[field] != ops[field]) {
            return Err(Error::Invalid);
        }
        ctx[field] = ops[field].clone();
    }
    if ctx["cleaner_js"].is_null() {
        let path = root.join("return-cleaner.json");
        installed(&path)?;
        let config: Value = files::json(&path).map_err(|_| Error::Invalid)?;
        ctx["cleaner_js"] = config["cleaner_js"].clone();
        ctx["cleaner_sha256"] = config["cleaner_sha256"].clone();
    }
    Ok(())
}

fn invoke(action: &'static str) -> Result<()> {
    let mut ctx: Value =
        serde_json::from_reader(io::stdin().lock().take(1 << 20)).map_err(|_| Error::Invalid)?;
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
    let req = evidence(action, ctx, &input)?;
    let mut child = Command::new(&input.node)
        .env_clear()
        .arg(&input.cleaner_js)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let write = (|| {
        let mut pipe = BufWriter::new(child.stdin.take().ok_or(Error::Source)?);
        serde_json::to_writer(&mut pipe, &req).map_err(|_| Error::Source)?;
        pipe.flush()?;
        Ok::<_, Error>(())
    })();
    if write.is_err() {
        let _ = child.kill();
    }
    let result = child.wait_with_output()?;
    write?;
    if !result.status.success()
        || !matches!(serde_json::from_slice::<bool>(&result.stdout), Ok(true))
    {
        return Err(Error::Integrity);
    }
    Ok(())
}
fn run(action: &'static str, args: &[OsString]) -> ExitCode {
    let ok = args.is_empty() && invoke(action).is_ok();
    println!("{ok}");
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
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
    use serde_json::json;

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
        ctx["supplement"] = json!(root.join("unselected"));
        assert!(read(&ctx).is_err());
        ctx["supplement"] = json!(path);
        ctx["logs"] = json!([work, edge]);
        assert!(read(&ctx).is_err());
        ctx["logs"] = json!([edge, work]);
        std::fs::write(&work, [1u8]).unwrap();
        assert!(read(&ctx).is_err());
        ctx["emergency"] = json!(true);
        assert!(read(&ctx).is_err());
        for k in ["export", "supplement", "exported_ms"] {
            ctx[k] = Value::Null;
        }
        let emergency = read(&ctx).unwrap();
        assert!(emergency.snapshot.is_none());
        assert_eq!(emergency.missing_logs, 1);
    }
}
