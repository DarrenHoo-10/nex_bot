//! Only the pinned cleaner writes these diagnostics. Keep noisy runtimes,
//! unrecognized stderr and arbitrary exception strings out of the log.
use super::*;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader};

const ACTIONS: [&str; 10] = [
    "sanitize",
    "verify",
    "decrypt-probe",
    "public",
    "primary",
    "inspect",
    "observe",
    "admission",
    "preflight",
    "export-return",
];
const CAP: u64 = 1024 * 1024;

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
    if file.metadata().map_err(|_| Failure::Disk)?.len() + 64 <= CAP {
        writeln!(file, "return {action} begin").map_err(|_| Failure::Disk)?;
    }
    Ok(Some(file))
}

fn warning(stage: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(stage) else {
        return false;
    };
    let mut words = text.split(' ');
    let numeric = |v: &str, label: &str| {
        v.strip_prefix(label).is_some_and(|n| {
            !n.is_empty() && n.len() <= 16 && n.bytes().all(|b| b.is_ascii_digit())
        })
    };
    if words.next() != Some("warning")
        || !matches!(words.next(), Some("edge" | "workspace"))
        || !matches!(
            words.next(),
            Some("log_missing" | "log_corrupt" | "log_incomplete" | "log_unreadable")
        )
        || !words.next().is_some_and(|s| numeric(s, "frame="))
    {
        return false;
    }
    let mut time = words.next();
    if time.is_some_and(|s| numeric(s, "retained=")) {
        time = words.next();
    }
    time.is_some_and(|s| numeric(s, "untrusted_from_ms="))
        && matches!(words.next(), Some("frozen_export" | "emergency"))
        && words.next().is_none()
}

/// Forward only the fixed warnings from the nested site hook. Drop all
/// other stderr, including runtime exceptions, while draining its pipe.
pub(crate) fn forward(stream: impl Read) {
    let mut reader = BufReader::new(stream);
    let mut buf = Zeroizing::new(Vec::with_capacity(256));
    let mut overflow = false;
    loop {
        buf.clear();
        match reader.by_ref().take(256).read_until(b'\n', &mut buf) {
            Err(_) | Ok(0) => return,
            Ok(_) => {}
        }
        if !buf.ends_with(b"\n") {
            overflow = true;
            continue;
        }
        let line = &buf[..buf.len() - 1];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !overflow
            && ["sanitize", "verify"].iter().any(|action| {
                line.strip_prefix(format!("return {action} ").as_bytes())
                    .is_some_and(warning)
            })
        {
            eprintln!("{}", String::from_utf8_lossy(line));
        }
        overflow = false;
    }
}

fn event(line: &[u8], prefix: &str) -> bool {
    let Some(stage) = line.strip_prefix(prefix.as_bytes()) else {
        return false;
    };
    if warning(stage) {
        return true;
    }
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
    let mut buf = Zeroizing::new(Vec::with_capacity(256));
    let mut remaining = CAP.saturating_sub(file.metadata().map_err(|_| Failure::Disk)?.len());
    let mut overflow = false;
    loop {
        buf.clear();
        let n = reader
            .by_ref()
            .take(256)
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
        if !overflow && event(line, &prefix) && remaining > 0 {
            let size = line.len() as u64 + 1;
            if size > remaining {
                remaining = 0;
                continue;
            }
            remaining -= size;
            if line.strip_prefix(prefix.as_bytes()).is_some_and(warning) {
                eprintln!("{}", String::from_utf8_lossy(line));
            }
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
}
