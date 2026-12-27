//! Independent local hook entry point. Nothing here is registered with HTTP.
use crate::switch::{
    host::{Health, Process, Site, Traffic},
    *,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub(crate) mod accounts;
mod actions;
mod admission;
pub(crate) mod diagnostics;
mod export;
pub(crate) mod install;
mod system;
use system::{Mac, Machine};

pub const COMMAND: crate::Command = crate::Command {
    name: "site",
    run: entry,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    scope: String,
    command: String,
    root: PathBuf,
    state: State,
    epoch: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Program {
    path: PathBuf,
    sha256: String,
}
pub(crate) use limits::program as program_timeout;
impl Program {
    fn verify(&self) -> Result<()> {
        if !self.path.is_absolute()
            || !valid_hash(&self.sha256)
            || files::hash(&self.path)? != self.sha256
        {
            return Err(Failure::Permission);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = self
                .path
                .symlink_metadata()
                .map_err(|_| Failure::Permission)?;
            if m.uid() != 0 || m.mode() & 0o7777 != 0o700 {
                return Err(Failure::Permission);
            }
        }
        Ok(())
    }
    fn raw(
        &self,
        action: &str,
        config: Option<&Path>,
        input: &Value,
        limit: u64,
    ) -> Result<Zeroizing<Vec<u8>>> {
        self.verify()?;
        let data = if config.is_none() {
            serde_json::to_vec(input).map_err(|_| Failure::InvalidConfig)?
        } else {
            Vec::new()
        };
        let log = diagnostics::open(action, input)?;
        let mut cmd = Command::new(&self.path);
        let shared = child::configure(&mut cmd);
        let mut child = cmd
            .arg(action)
            .args(config)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if log.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .spawn()
            .map_err(|_| Failure::Process)?;
        let logged = if let Some(file) = log {
            let stderr = child.stderr.take().ok_or(Failure::Process)?;
            let (sender, receiver) = std::sync::mpsc::channel();
            let action = action.to_owned();
            std::thread::spawn(move || {
                let _ = sender.send(diagnostics::capture(&action, stderr, file));
            });
            Some(receiver)
        } else {
            None
        };
        let mut stdin = child.stdin.take().ok_or(Failure::Process)?;
        let stdout = child.stdout.take().ok_or(Failure::Process)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Zeroizing::new(Vec::new());
            let written = stdin.write_all(&data);
            drop(stdin);
            let res = written.and_then(|()| stdout.take(limit + 1).read_to_end(&mut out));
            let _ = tx.send((res, out));
        });
        let end = Instant::now() + program_timeout(action);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(15)),
                _ => {
                    child::terminate(&mut child, shared);
                    return Err(Failure::Uncertain);
                }
            }
        };
        if let Some(logged) = logged {
            logged
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .map_err(|_| {
                    child::terminate(&mut child, shared);
                    Failure::Uncertain
                })??;
        }
        if !status.success() {
            if !shared {
                child::terminate(&mut child, false);
            }
            return Err(Failure::Process);
        }
        let (read, out) = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .map_err(|_| {
                child::terminate(&mut child, shared);
                Failure::Uncertain
            })?;
        if read.map_err(|_| Failure::Process)? as u64 > limit {
            return Err(Failure::Process);
        }
        Ok(out)
    }
    fn call<T: DeserializeOwned>(&self, action: &str, input: &Value) -> Result<T> {
        serde_json::from_slice(&self.raw(action, None, input, 16 * 1024 * 1024)?)
            .map_err(|_| Failure::Uncertain)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Operations {
    uid: u32,
    label: String,
    plist: PathBuf,
    data: PathBuf,
    node: PathBuf,
    legacy_socket: PathBuf,
    work_socket: PathBuf,
    vault: PathBuf,
    edge_root: PathBuf,
    routing_key: PathBuf,
    legacy_directory: PathBuf,
    export_key: PathBuf,
    export_directory: PathBuf,
    export_role: String,
    pg_data: PathBuf,
    issuer: String,
    primary_account: String,
    importer: Program,
    exporter: Program,
    cleaner: Program,
    cleaner_js: Program,
    probes: Program,
}
impl Operations {
    fn load(root: &Path, site: &Site) -> Result<Self> {
        let path = root.join("operations.json");
        if files::hash(&path)? != site.operations_sha256 {
            return Err(Failure::Stale);
        }
        let cfg: Self = files::json(&path)?;
        let inv = &site.inventory;
        if cfg.uid == 0
            || cfg.label.is_empty()
            || !cfg
                .label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
            || cfg.issuer.is_empty()
            || !valid_hash(&cfg.primary_account)
            || cfg.data.join("core.db") != inv.main
            || cfg.data.join("runtime.db") != inv.runtime
            || cfg.data.join("forget-journal.json") != inv.forget_journal
            || [
                &cfg.node,
                &cfg.plist,
                &cfg.legacy_socket,
                &cfg.work_socket,
                &cfg.legacy_directory,
            ]
            .iter()
            .any(|p| !p.is_absolute())
        {
            return Err(Failure::InvalidConfig);
        }
        accounts::directory(&cfg.data, cfg.uid)?;
        accounts::directory(&cfg.data.join("account-workspaces"), cfg.uid)?;
        cfg.cleaner_js.verify()?;
        Ok(cfg)
    }
}

struct Session<'a> {
    req: &'a Request,
    ops: &'a Operations,
    site: &'a Site,
    dir: PathBuf,
    machine: &'a dyn Machine,
}

impl Session<'_> {
    fn current(&self, periodic: bool) -> Result<()> {
        let state = Journal::read(&self.req.root)?;
        let s = &self.req.state;
        self.site.bind(&state)?;
        self.site.bind(s)?;
        if (state.cut_id, state.epoch(), state.boot, state.rollback_id)
            != (s.cut_id, s.epoch(), s.boot, s.rollback_id)
            || state.accounts != s.accounts
            || state.returned_accounts != s.returned_accounts
            || self.req.epoch != state.epoch()
        {
            return Err(Failure::Stale);
        }
        if periodic {
            if !state.periodic_export_allowed() {
                return Err(Failure::Stale);
            }
        } else if self.req.command != "status" {
            let mut authorized = state.clone();
            // The driver adds only these two probe results between intent and commit.
            if state.next == Step::StopAll {
                authorized.pg_offline = s.pg_offline;
            }
            if state.next == Step::PrepareCandidate {
                authorized.supplement = s.supplement.clone();
            }
            if !state.pending
                || serde_json::to_value(authorized).ok() != serde_json::to_value(s).ok()
            {
                return Err(Failure::Stale);
            }
        }
        Ok(())
    }
    fn context(&self) -> Value {
        let s = &self.req.state;
        json!({"version":2,"root":self.req.root,"cut_id":s.cut_id,"cut_epoch":s.cut_epoch,"wid":s.wid,
          "edge":s.edge,"release":s.release,"batch_root":self.dir,"rollback_id":s.rollback_id,"epoch":s.epoch(),
          "accounts":s.expected_accounts(),"step":s.next,"database_oid":s.database_oid,"pg_system_id":s.pg_system_id,"primary_started":s.work_live_ms.is_some(),"snapshot":s.primary})
    }
}

pub(crate) fn scan_accounts(root: &Path, site: &Site) -> Result<(Accounts, BTreeSet<Uuid>)> {
    let ops = Operations::load(root, site)?;
    accounts::scan_mode(&ops.data, &ops.issuer, &ops.primary_account, ops.uid, false)
}

pub(crate) fn stopped_accounts(root: &Path, site: &Site, s: &mut State, dir: &Path) -> Result<()> {
    accounts::stopped(&Operations::load(root, site)?, s, dir)
}

pub(crate) fn legacy_config(root: &Path, site: &Site, s: &State) -> Result<()> {
    let ops = Operations::load(root, site)?;
    install::check_node_keys(&ops.data, &ops.vault, &ops.edge_root)?;
    accounts::publish(root, &ops, s)
}

impl Operations {
    // A confirmed deletion can predate the online preflight. Keep the original
    // rehearsal set for admission and PG, but do not probe a retired identity.
    fn live_accounts(&self, s: &State) -> Result<Accounts> {
        let expected = if s.prepared_accounts.is_none()
            && !s.accounts.is_empty()
            && matches!(s.next, Step::Backup | Step::Preflight | Step::StopNode)
        {
            accounts::online_remaining(&self.data, &self.issuer, &s.accounts)?
        } else {
            s.expected_accounts().clone()
        };
        if !s.switched || s.rollback_id.is_some() {
            accounts::require(&self.data, self.uid, &expected)?;
        }
        Ok(expected)
    }
}

pub(crate) fn live_accounts(root: &Path, site: &Site, s: &State) -> Result<Accounts> {
    Operations::load(root, site)?.live_accounts(s)
}

pub(crate) fn returned_accounts(
    root: &Path,
    site: &Site,
    candidate: &Path,
    s: &State,
) -> Result<Accounts> {
    let ops = Operations::load(root, site)?;
    if candidate == ops.data {
        for name in ["core.db", "runtime.db"] {
            backup::checkpoint(&candidate.join(name))?;
        }
    }
    accounts::remaining(candidate, &ops.issuer, &s.accounts)
}

pub(crate) fn export_directory(root: &Path, site: &Site) -> Result<PathBuf> {
    Ok(Operations::load(root, site)?.export_directory)
}
fn hook(step: Step, verb: &str) -> Result<&'static str> {
    use Step::*;
    match (verb, step) {
        ("status", _) => Ok("inspect"),
        ("capture", StopNode | StopAll) => Ok("node-fence"),
        ("supplement", PrepareCandidate) => Ok("offline"),
        ("probe" | "perform", step) => match step {
            ImportPublic | ImportPrimary => Ok("import"),
            Preflight | ActivatePublic | ActivatePrimary | Observe => Ok("evidence"),
            StopNode | Snapshot => Ok("node-fence"),
            StartPublic | StartPrimary => Ok("traffic"),
            StopAll | PrepareCandidate => Ok("offline"),
            StartNode => Ok("node-return"),
            _ => Err(Failure::Usage),
        },
        _ => Err(Failure::Usage),
    }
}
fn execute(args: &[OsString]) -> Result<Value> {
    if !cfg!(target_os = "macos") {
        return Err(Failure::Permission);
    }
    let [name, verb, step] = args else {
        return Err(Failure::Usage);
    };
    let periodic = name == "export" && verb == "--root";
    let req = if periodic {
        let root = PathBuf::from(step);
        let state = Journal::read(&root)?;
        if !state.periodic_export_allowed() {
            return Ok(Value::Null);
        }
        Request {
            version: 2,
            scope: "first-cut".into(),
            command: "export".into(),
            root,
            epoch: state.epoch(),
            state,
        }
    } else {
        let parsed: Request = serde_json::from_reader(std::io::stdin().lock().take(1_048_576))
            .map_err(|_| Failure::Usage)?;
        if parsed.version != 2
            || parsed.scope != "first-cut"
            || verb != parsed.command.as_str()
            || name != hook(parsed.state.next, &parsed.command)?
            || serde_json::to_value(parsed.state.next)
                .map_err(|_| Failure::Usage)?
                .as_str()
                != step.to_str()
        {
            return Err(Failure::Usage);
        }
        parsed
    };
    let site = Site::load(&req.root)?;
    let mut ops = Operations::load(&req.root, &site)?;
    let scope = target::legacy_dir(&req.root, req.state.cut_id)?;
    ops.legacy_socket = scope.join("legacy.sock");
    ops.legacy_directory = scope.join("legacy-directory.db");
    let session = Session {
        req: &req,
        ops: &ops,
        site: &site,
        dir: req.root.join(req.state.cut_id.to_string()),
        machine: &Mac,
    };
    session.current(periodic)?;
    if periodic {
        session.export(true)?;
        return Ok(Value::Null);
    }
    session.dispatch()
}
fn entry(args: &[OsString]) -> ExitCode {
    if matches!(args,[verb] if verb=="accounts") {
        return accounts::report();
    }
    if matches!(args, [verb] if verb=="node-sqlite") {
        return node_db::worker();
    }
    match execute(args) {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(Failure::Desktop) => ExitCode::from(21),
        Err(e) => {
            println!("{}", json!({"error":e}));
            ExitCode::from(20)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handback_budget_grants_each_cleaner_fifteen_minutes() {
        for action in ["sanitize", "verify"] {
            assert_eq!(program_timeout(action), Duration::from_secs(900));
        }
        assert_eq!(program_timeout("decrypt-probe"), Duration::from_secs(30));
        assert_eq!(program_timeout("primary"), Duration::from_secs(560));
    }
    #[test]
    fn hooks_and_command_allowlist_match_the_installed_dispatcher() {
        let dispatcher = include_str!("../../../../ops/core-site");
        for (verb, step, expected) in [
            ("probe", Step::StopNode, "node-fence"),
            ("perform", Step::ImportPublic, "import"),
            ("perform", Step::ImportPrimary, "import"),
            ("probe", Step::Preflight, "evidence"),
            ("probe", Step::StartPublic, "traffic"),
            ("perform", Step::StartNode, "node-return"),
            ("supplement", Step::PrepareCandidate, "offline"),
            ("status", Step::Complete, "inspect"),
        ] {
            assert_eq!(hook(step, verb).unwrap(), expected);
            assert!(dispatcher.contains(&format!("program={expected}")));
        }
        assert!(hook(Step::StartNode, "supplement").is_err());
        assert!(hook(Step::Complete, "perform").is_err());
    }
    #[test]
    fn examples_declare_only_primary_files() {
        let site: Site =
            serde_json::from_str(include_str!("../../../../ops/site.example.json")).unwrap();
        let ops: Operations =
            serde_json::from_str(include_str!("../../../../ops/operations.example.json")).unwrap();
        assert!(site.inventory.accounts.is_empty());
        assert_eq!(site.inventory.main, ops.data.join("core.db"));
        assert_eq!(site.inventory.runtime, ops.data.join("runtime.db"));
        assert_eq!(
            site.inventory.forget_journal,
            ops.data.join("forget-journal.json")
        );
        assert_eq!(site.public_timeout_ms, limits::PUBLIC_MS);
        let pg = include_str!("../../../../ops/launchd/cn.nexorai.core.pg17.plist");
        assert!(pg.contains(&format!("<string>{}</string>", ops.pg_data.display())));
        let schedule = include_str!("../../../../ops/launchd/cn.nexorai.core.export.plist");
        assert!(schedule.contains("<key>StartInterval</key><integer>300</integer>"));
        let args: Vec<_> = schedule
            .split_once("<array>")
            .unwrap()
            .1
            .split_once("</array>")
            .unwrap()
            .0
            .split_whitespace()
            .map(|v| {
                v.strip_prefix("<string>")
                    .unwrap()
                    .strip_suffix("</string>")
                    .unwrap()
            })
            .collect();
        assert_eq!(
            args,
            [
                ops.exporter.path.to_str().unwrap(),
                "site",
                "export",
                "--root",
                "/Users/Shared/nexbot-local/control"
            ]
        );
        let hba = include_str!("../../../../ops/pg_hba.conf");
        let ident = include_str!("../../../../ops/pg_ident.conf");
        assert!(hba.contains(&format!(
            "local {} {} peer map=nex",
            site.postgres.source.database, ops.export_role
        )));
        assert!(ident.contains(&format!("nex root {}", ops.export_role)));
    }
}
