//! Only the pinned cleaner writes these diagnostics. Keep noisy runtimes,
//! unrecognized stderr and arbitrary exception strings out of the log.
use super::*;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader};

const ACTIONS: [&str; 3] = ["sanitize", "verify", "decrypt-probe"];

fn path(root: &Path, action: &str, cut: Uuid) -> PathBuf {
    root.join("logs").join(format!("{action}-{cut}.log"))
}

pub(crate) fn paths(root: &Path, cut: Uuid) -> Vec<PathBuf> {
    ACTIONS
        .iter()
        .map(|a| path(root, a, cut))
        .filter(|file| files::private(file, false).is_ok())
        .collect()
}

pub(super) fn open(action: &str, ctx: &Value) -> Result<Option<File>> {
    if !ACTIONS.contains(&action) {
        return Ok(None);
    }
    let root = Path::new(ctx["root"].as_str().ok_or(Failure::InvalidConfig)?);
    let cut = Uuid::parse_str(ctx["cut_id"].as_str().ok_or(Failure::InvalidConfig)?)
        .map_err(|_| Failure::InvalidConfig)?;
    files::private(root, true)?;
    let dir = root.join("logs");
    files::directory(&dir)?;
    let target = path(root, action, cut);
    let mut file = match target.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => files::create(&target)?,
        Ok(_) => {
            files::private(&target, false)?;
            let mut opts = OpenOptions::new();
            opts.append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.custom_flags(libc::O_NOFOLLOW);
            }
            opts.open(&target).map_err(|_| Failure::Permission)?
        }
        Err(_) => return Err(Failure::Permission),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().map_err(|_| Failure::Permission)?;
        if meta.uid() != nix::unistd::geteuid().as_raw()
            || meta.mode() & 0o7777 != 0o600
            || meta.nlink() != 1
        {
            return Err(Failure::Permission);
        }
    }
    writeln!(file, "return {action} begin").map_err(|_| Failure::Disk)?;
    Ok(Some(file))
}

fn event(line: &[u8], prefix: &str) -> bool {
    let Some(stage) = line.strip_prefix(prefix.as_bytes()) else {
        return false;
    };
    match stage {
        b"open" | b"restore" | b"privacy" | b"reset" | b"checks" | b"hash" | b"blocked"
        | b"error" | b"invalid_state" => true,
        _ => stage
            .strip_prefix(b"progress seconds=")
            .is_some_and(|n| !n.is_empty() && n.len() <= 6 && n.iter().all(u8::is_ascii_digit)),
    }
}

pub(super) fn capture(action: &str, stream: impl Read, mut file: File) -> Result<()> {
    let prefix = format!("return {action} ");
    let mut reader = BufReader::new(stream);
    let mut buf = Zeroizing::new(Vec::with_capacity(128));
    let mut overflow = false;
    loop {
        buf.clear();
        let n = reader
            .by_ref()
            .take(128)
            .read_until(b'\n', &mut buf)
            .map_err(|_| Failure::Process)?;
        if n == 0 {
            break;
        }
        if !buf.ends_with(b"\n") {
            overflow = true;
            continue;
        }
        let line = &buf[..n - 1];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !overflow && event(line, &prefix) {
            file.write_all(line)
                .and_then(|_| file.write_all(b"\n"))
                .map_err(|_| Failure::Disk)?;
        }
        overflow = false;
    }
    files::full_sync(&file).map_err(|_| Failure::Disk)
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
