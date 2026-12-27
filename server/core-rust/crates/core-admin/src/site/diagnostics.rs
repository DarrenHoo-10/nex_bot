//! Diagnostics cross two process boundaries. Validate the closed vocabulary
//! at each one and never relay raw stderr or reread previous attempts.
use super::*;
use std::collections::VecDeque;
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

fn attempt_path(root: &Path, id: Uuid) -> PathBuf {
    root.join("logs").join(format!("attempt-{id}.log"))
}

pub(crate) fn current_log(root: &Path, attempt: Option<Uuid>) -> Option<PathBuf> {
    attempt
        .map(|id| attempt_path(root, id))
        .filter(|file| files::private(file, false).is_ok())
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
    let mut file = append(root, &path(root, action, cut))?;
    if file.metadata().map_err(|_| Failure::Disk)?.len() <= CAP - 64 {
        writeln!(file, "return {action} begin").map_err(|_| Failure::Disk)?;
    }
    Ok(Some(file))
}

pub(crate) fn attempt_log(root: &Path, attempt: Option<Uuid>) -> Result<Option<File>> {
    attempt
        .map(|id| append(root, &attempt_path(root, id)))
        .transpose()
}

fn append(root: &Path, target: &Path) -> Result<File> {
    files::private(root, true)?;
    files::directory(&root.join("logs"))?;
    let file = match target.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => files::create(target)?,
        Ok(_) => {
            files::private(target, false)?;
            let mut opts = OpenOptions::new();
            opts.append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.custom_flags(libc::O_NOFOLLOW);
            }
            opts.open(target).map_err(|_| Failure::Permission)?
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
    Ok(file)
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

// Drain even when a line or the entire private file exceeds its limit.
// Drop the whole overlong record, including a valid-looking suffix.
fn lines(stream: impl Read, mut visit: impl FnMut(&[u8])) -> Result<()> {
    let mut reader = BufReader::new(stream);
    let mut buf = Zeroizing::new(Vec::with_capacity(256));
    let mut overflow = false;
    loop {
        buf.clear();
        let n = reader
            .by_ref()
            .take(256)
            .read_until(b'\n', &mut buf)
            .map_err(|_| Failure::Process)?;
        if n == 0 {
            return Ok(());
        }
        if !buf.ends_with(b"\n") {
            overflow = true;
            continue;
        }
        if !overflow {
            let line = &buf[..n - 1];
            visit(line.strip_suffix(b"\r").unwrap_or(line));
        }
        overflow = false;
    }
}

fn rows(n: &str) -> Option<u64> {
    let count = n.strip_prefix("rows=")?;
    if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    count.parse().ok()
}

// Keep only the row count. Schema and table names supplied by the importer
// are never diagnostic text, even if they happen to look like fixed labels.
fn import_rows(action: &str, line: &[u8]) -> Option<u64> {
    let mut fields = std::str::from_utf8(line).ok()?.split(' ');
    match action {
        "public" | "primary" => {
            fields.next()?.strip_prefix("table=")?;
            fields.next()?.strip_prefix("target=")?;
            fields.next()?.strip_prefix("source_rows=")?;
        }
        "preflight" => {
            if fields.next()? != "preflight" {
                return None;
            }
            fields.next()?.strip_prefix("table=")?;
        }
        _ => return None,
    }
    rows(fields.next()?)
}

fn event(stage: &[u8]) -> bool {
    if warning(stage) || std::str::from_utf8(stage).ok().and_then(rows).is_some() {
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

struct Output {
    file: Option<File>,
    remaining: u64,
    failed: bool,
}
impl Output {
    fn new(file: Option<File>) -> Self {
        let remaining = file.as_ref().map_or(Some(0), |f| {
            f.metadata().ok().map(|m| CAP.saturating_sub(m.len()))
        });
        Self {
            file,
            remaining: remaining.unwrap_or(0),
            failed: remaining.is_none(),
        }
    }
    fn line(&mut self, line: &str) {
        let size = line.len() as u64 + 1;
        if self.remaining < size {
            self.remaining = 0;
        } else if let Some(file) = &mut self.file {
            self.remaining -= size;
            if writeln!(file, "{line}").is_err() {
                self.failed = true;
                self.remaining = 0;
            }
        }
    }
    fn finish(self) -> Result<()> {
        if self.failed
            || self
                .file
                .is_some_and(|file| files::full_sync(&file).is_err())
        {
            return Err(Failure::Disk);
        }
        Ok(())
    }
}

fn emit(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

pub(super) fn capture(action: &str, stream: impl Read, file: File) -> Result<()> {
    let mut log = Output::new(Some(file));
    let prefix = format!("return {action} ");
    let nested = std::env::var_os("NEX_SWITCH_HOOK_GROUP").as_deref() == Some("1".as_ref());
    if nested {
        emit(&format!("{prefix}begin"));
    }
    lines(stream, |line| {
        let message = if line.strip_prefix(prefix.as_bytes()).is_some_and(event) {
            String::from_utf8_lossy(line)
        } else if let Some(count) = import_rows(action, line) {
            format!("{prefix}rows={count}").into()
        } else {
            let reason = match line {
                b"first-cut probe refused (invalid controller context)" => "invalid_state",
                b"first-cut probe refused (local measurement unavailable)" => "unavailable",
                b"first-cut probe refused (probe cleanup unconfirmed)" => "cleanup_unconfirmed",
                b"private snapshot cleanup incomplete" => "cleanup_unconfirmed",
                _ if line.starts_with(b"missing import mappings [")
                    || line.starts_with(b"missing source table [")
                    || line.starts_with(b"unmapped source table, domain [") =>
                {
                    "missing_mappings"
                }
                _ if line.starts_with(b"first-cut import refused (")
                    || line.starts_with(b"export-return failed (")
                    || line.starts_with(b"first-cut probe refused (") =>
                {
                    "error"
                }
                _ if line.starts_with(b"missing snapshot preparers [") => "missing_preparers",
                _ => return,
            };
            format!("{prefix}{reason}").into()
        };
        // This pipe is independent of disk capacity. The outer controller
        // revalidates each message before using it, even on a failed hook.
        if nested || line.strip_prefix(prefix.as_bytes()).is_some_and(warning) {
            emit(&message);
        }
        log.line(&message);
    })?;
    log.finish()
}

const TAIL: usize = 6;
type Tail = VecDeque<String>;

struct Summary {
    tail: Tail,
    saved: bool,
}
fn collect(stream: impl Read, file: Option<File>, mut alert: impl FnMut(&str)) -> Summary {
    let mut tail = Tail::with_capacity(TAIL);
    let mut log = Output::new(file);
    let drained = lines(stream, |line| {
        let Ok(text) = std::str::from_utf8(line) else {
            return;
        };
        let Some((action, stage)) = text.strip_prefix("return ").and_then(|s| s.split_once(' '))
        else {
            return;
        };
        if !ACTIONS.contains(&action)
            || !(matches!(
                stage,
                "begin"
                    | "unavailable"
                    | "cleanup_unconfirmed"
                    | "missing_mappings"
                    | "missing_preparers"
            ) || event(stage.as_bytes()))
        {
            return;
        }
        if warning(stage.as_bytes()) {
            alert(text);
        }
        log.line(text);
        if tail.len() == TAIL {
            tail.pop_front();
        }
        tail.push_back(text.to_owned());
    });
    Summary {
        tail,
        saved: log.finish().is_ok() && drained.is_ok(),
    }
}

// One reader per invocation. Wait only a bounded interval for EOF if a
// descendant has inherited stderr. Never print an old attempt's log file.
pub(crate) struct HookLog {
    end: std::sync::mpsc::Receiver<Summary>,
    failed: bool,
}
impl HookLog {
    pub(crate) fn start(stream: impl Read + Send + 'static, file: Option<File>) -> Self {
        let (send, end) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(collect(stream, file, emit));
        });
        Self { end, failed: true }
    }

    pub(crate) fn complete(&mut self, reply: &[u8]) {
        self.failed = matches!(reply.trim_ascii(), b"false" | b"null");
    }
    fn render(failed: bool, summary: Option<Summary>, mut print: impl FnMut(&str)) {
        let Some(summary) = summary else {
            print("本次调用的诊断记录未能完整保存。");
            return;
        };
        if !summary.saved {
            print("本次调用的诊断记录未能完整保存。");
        }
        if failed && !summary.tail.is_empty() {
            print("本次调用最后的诊断记录");
            for line in summary.tail {
                print(&line);
            }
        }
    }
}
impl Drop for HookLog {
    fn drop(&mut self) {
        Self::render(
            self.failed,
            self.end.recv_timeout(Duration::from_millis(500)).ok(),
            emit,
        );
    }
}

#[cfg(test)]
mod tests;
