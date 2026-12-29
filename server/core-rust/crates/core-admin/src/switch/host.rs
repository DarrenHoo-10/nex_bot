//! The pinned, local supervisor is installed separately from the deployed
//! services. It never receives a DB URL, key or bearer on argv.
use super::*;
use postgres::{Pg, run};
use serde::de::DeserializeOwned;
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Site {
    #[serde(default)]
    pub mode: mode::Mode,
    pub wid: Uuid,
    pub edge: Uuid,
    pub release: String,
    pub initial_epoch: u64,
    pub supervisor: PathBuf,
    pub supervisor_sha256: String,
    pub operations_sha256: String,
    pub protection: ProtectionDirs,
    pub inventory: backup::Inventory,
    pub postgres: Pg,
    pub public_timeout_ms: i64,
    #[serde(default = "return_limit")]
    pub return_timeout_ms: i64,
}
fn return_limit() -> i64 {
    limits::PREPARE_MS
}
impl Site {
    pub fn load(root: &Path) -> Result<Self> {
        files::private(root, true)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if nix::unistd::geteuid().as_raw() != 0 {
                return Err(Failure::Permission);
            }
            for path in [root.to_path_buf(), root.join("site.json")] {
                if std::fs::symlink_metadata(path)
                    .map_err(|_| Failure::Permission)?
                    .uid()
                    != 0
                {
                    return Err(Failure::Permission);
                }
            }
        }
        let mut site: Self = files::json(&root.join("site.json"))?;
        // Older installers included the rehearsal paths. They have no authority
        // over a later cut and must not be copied into its active configuration.
        site.inventory = site.inventory.for_accounts(&Accounts::new())?;
        site.protection.validate()?;
        // Older installations recorded the 60-second service target here.
        if site.public_timeout_ms == limits::SERVICE_GOAL_MS {
            site.public_timeout_ms = limits::PUBLIC_MS;
        }
        if !(1..=limits::PUBLIC_MS).contains(&site.public_timeout_ms)
            || !(1_000..=2_100_000).contains(&site.return_timeout_ms)
            || !valid_hash(&site.operations_sha256)
            || !valid_hash(&site.release)
            || !valid_hash(&site.supervisor_sha256)
            || site.wid == site.edge
            || (site.postgres.source.database != "nex_core"
                && !target::managed(&site.postgres.source.database))
        {
            return Err(Failure::InvalidConfig);
        }
        mode::installed(&site, root)?;
        Ok(site)
    }
    pub fn fingerprint(&self) -> Result<String> {
        // Each rehearsal and production run has a different database name.
        // Bind the installed configuration here, and the physical database
        // separately via the journaled cluster id, database OID and cut id.
        let mut installed = self.clone();
        if target::managed(&installed.postgres.source.database) {
            installed.postgres.source.database = "nex_core".into();
        }
        serde_json::to_vec(&installed)
            .map(|data| digest(&data))
            .map_err(|_| Failure::InvalidConfig)
    }
    pub fn bind(&self, s: &State) -> Result<()> {
        s.check_roster()?;
        if s.database_oid.is_some() && self.postgres.source.database != target::name(s.cut_id) {
            return Err(Failure::Stale);
        }
        if s.wid != self.wid
            || s.edge != self.edge
            || s.release != self.release
            || s.cut_epoch < self.initial_epoch
            || s.config_digest.as_ref() != Some(&self.fingerprint()?)
        {
            return Err(Failure::Stale);
        }
        Ok(())
    }
}
pub struct Local<'a> {
    pub site: &'a Site,
    pub root: &'a Path,
}
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Traffic {
    Node,
    Gateway,
    Hold,
    Unknown,
}
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Process {
    Stopped,
    Starting,
    Healthy,
    Unhealthy,
    Disabled,
    Unknown,
}
#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Health {
    pub cut_id: Uuid,
    pub epoch: u64,
    pub observed_ms: i64,
    pub gateway: Process,
    pub workspace: Process,
    pub node: Process,
    pub postgres: Process,
    pub traffic: Traffic,
    pub primary_writer: Traffic,
    pub public_writer: Traffic,
    pub node_tasks: u64,
    pub node_outbox: u64,
    pub node_unknown: u64,
    pub permit_live: bool,
    pub other_accounts_healthy: u32,
    pub quarantined_accounts_denied: u32,
    #[serde(default)]
    pub retired_accounts: u32,
}
impl Health {
    pub(crate) fn accounted(&self) -> usize {
        self.other_accounts_healthy as usize
            + self.quarantined_accounts_denied as usize
            + self.retired_accounts as usize
    }
}
#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Observation {
    Applied {
        proof: Box<Evidence>,
    },
    Absent {
        cut_id: Uuid,
        epoch: u64,
        step: Step,
    },
    Unknown,
}

pub(crate) const ADMISSION_SECONDS: u64 = 120;
pub(crate) fn hook_timeout(
    verb: &str,
    s: &State,
    _public_timeout_ms: i64,
    _return_timeout_ms: i64,
) -> Duration {
    limits::hook(verb, s.next, s.pg_offline)
}

fn hook_failure(bytes: &[u8]) -> Failure {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct HookError {
        error: Failure,
    }
    if bytes.len() > 4096 {
        return Failure::Uncertain;
    }
    serde_json::from_slice::<HookError>(bytes).map_or(Failure::Uncertain, |v| v.error)
}

impl Local<'_> {
    pub fn health(&self, s: &State) -> Result<Health> {
        let h: Health = self.call("status", s)?;
        if h.cut_id != s.cut_id || h.epoch != s.epoch() || !limits::fresh(h.observed_ms) {
            return Err(Failure::Stale);
        }
        Ok(h)
    }
    fn call<T: DeserializeOwned>(&self, verb: &str, s: &State) -> Result<T> {
        self.site.bind(s)?;
        if matches!(
            s.next,
            Step::Preflight
                | Step::ImportPublic
                | Step::StartPublic
                | Step::StartPrimary
                | Step::Observe
                | Step::StartNode
        ) || verb == "status" && s.next == Step::Complete
        {
            crate::site::live_accounts(self.root, self.site, s)?;
        }
        let path = &self.site.supervisor;
        if !path.exists() {
            eprintln!(
                "{}",
                serde_json::json!({"hook":verb,"step":s.next,"failure":"missing"})
            );
            return Err(Failure::Permission);
        }
        if files::hash(path)? != self.site.supervisor_sha256 {
            eprintln!(
                "{}",
                serde_json::json!({"hook":verb,"step":s.next,"failure":"digest"})
            );
            return Err(Failure::Permission);
        }
        let request = serde_json::json!({"version":2,"scope":"first-cut","command":verb,"state":s,
            "epoch":s.epoch(),"root":self.root});
        let bytes = serde_json::to_vec(&request).map_err(|_| Failure::InvalidConfig)?;
        let step = serde_json::to_value(s.next).map_err(|_| Failure::InvalidConfig)?;
        let mut command = Command::new(path);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let attempt = if verb == "status" { None } else { s.attempt };
        let log = crate::site::diagnostics::attempt_log(self.root, attempt)?;
        let mut child = command
            .args([verb, step.as_str().ok_or(Failure::InvalidConfig)?])
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("NEX_SWITCH_HOOK_GROUP", "1")
            .current_dir(self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| Failure::Process)?;
        let diagnostics = child.stderr.take().ok_or(Failure::Process)?;
        let mut trace = crate::site::diagnostics::HookLog::start(diagnostics, log);
        let timeout = hook_timeout(
            verb,
            s,
            self.site.public_timeout_ms,
            self.site.return_timeout_ms,
        );
        let timeout = if verb == "status" && s.switched && s.rollback_id.is_none() {
            timeout.min(Duration::from_secs(7))
        } else {
            timeout
        };
        let end = Instant::now() + timeout;
        let mut input = child.stdin.take().ok_or(Failure::Process)?;
        let output = child.stdout.take().ok_or(Failure::Process)?;
        // Both directions drain independently. No unbounded response or
        // unbounded wait if a descendant inherits the supervisor's pipe.
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = input.write_all(&bytes);
            drop(input);
            let mut data = Vec::new();
            let r = result.and_then(|_| output.take(16 * 1024 * 1024 + 1).read_to_end(&mut data));
            let _ = send.send((r, data));
        });
        let fail = |reason: &str| {
            eprintln!(
                "{}",
                serde_json::json!({"hook":verb,"step":s.next,"failure":reason,
                    "cleaner_logs":crate::site::diagnostics::paths(self.root,s.cut_id)})
            );
            Failure::Uncertain
        };
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(status)) if status.code() == Some(20) => {
                    terminate(&mut child);
                    if let Ok((Ok(n), data)) = recv.recv_timeout(
                        end.saturating_duration_since(Instant::now())
                            .min(Duration::from_secs(1)),
                    ) && n <= 4096
                    {
                        return Err(hook_failure(&data).with_roster(s));
                    }
                    return Err(fail("exit"));
                }
                Ok(Some(status)) if status.code() == Some(21) => return Err(Failure::Desktop),
                Ok(Some(_)) => {
                    terminate(&mut child);
                    return Err(fail("exit"));
                }
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    terminate(&mut child);
                    return Err(fail("timeout"));
                }
            }
        }
        let (n, data) = recv
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .map_err(|_| {
                terminate(&mut child);
                fail("pipe_timeout")
            })?;
        if n.map_err(|_| fail("pipe"))? > 16 * 1024 * 1024 {
            return Err(fail("oversize"));
        }
        let result = serde_json::from_slice(&data).map_err(|_| fail("json"))?;
        trace.complete(&data);
        Ok(result)
    }
}
fn terminate(process: &mut std::process::Child) {
    child::terminate(process, false)
}
fn reconcile_with<F>(
    step: Step,
    verify_env: impl FnOnce() -> Result<()>,
    prepare_public: impl FnOnce() -> Result<()>,
    reconcile: impl FnOnce() -> Result<()>,
    capture: F,
) -> Result<()>
where
    F: FnOnce() -> Result<bool>,
{
    if step == Step::StartPublic {
        verify_env()?;
        prepare_public()?;
    }
    reconcile()?;
    if matches!(step, Step::StopAll | Step::StopNode) && !capture()? {
        return Err(Failure::Uncertain);
    }
    Ok(())
}

impl Platform for Local<'_> {
    fn database_id(&self) -> Result<i64> {
        run(async {
            sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
                .fetch_one(&self.site.postgres.source.pool().await?)
                .await
                .map_err(postgres::pg)
        })
    }
    fn reconcile_jobs(&mut self, s: &State) -> Result<()> {
        // Archive is reachable only after Observe's successful transition is
        // durable. Never close the only replay channel during Observe itself.
        if s.next == Step::Archive {
            window::close(self.root, self.site, s)?;
        }
        if s.switched && s.rollback_id.is_none() && s.next != Step::StartPublic {
            target::service_files(self.root, s, false)?;
        }
        reconcile_with(
            s.next,
            || crate::site::verify_runtime_env(self.root, self.site),
            || {
                crate::site::live_accounts(self.root, self.site, s)?;
                crate::site::legacy_config(self.root, self.site, s)?;
                target::service_files(self.root, s, true)
            },
            || mac::reconcile(s, self.site.mode),
            || self.call::<bool>("capture", s),
        )
    }
    fn probe(&mut self, s: &State) -> Result<Option<Evidence>> {
        match self.call("probe", s)? {
            Observation::Applied { proof } => Ok(Some(*proof)),
            Observation::Absent {
                cut_id,
                epoch,
                step,
            } if (cut_id, epoch, step) == (s.cut_id, s.epoch(), s.next) => Ok(None),
            _ => Err(Failure::Uncertain),
        }
    }
    fn perform(&mut self, s: &State) -> Result<()> {
        let result: bool = self.call("perform", s)?;
        if result {
            Ok(())
        } else {
            Err(Failure::Uncertain)
        }
    }
    fn supplement(&mut self, s: &State) -> Result<Supplement> {
        let data: Option<Supplement> = self.call("supplement", s)?;
        data.ok_or(Failure::ProtectionUnavailable)
    }
    fn export_directory(&self) -> Result<PathBuf> {
        crate::site::export_directory(self.root, self.site)
    }
    fn online_seals(&self, s: &State) -> Result<postgres::ScopedSeals> {
        run(async { postgres::seals(&self.site.postgres.source.pool().await?, s).await })
    }
    fn capacity(&self) -> Result<(u64, u64)> {
        backup::space(self.root)
    }
    fn pg_backup(&mut self, dir: &Path, kind: &str, restore: bool) -> Result<String> {
        let pg = &self.site.postgres;
        let hash = pg.dump(dir, kind)?;
        if restore {
            pg.drill(&dir.join(kind))?
        }
        Ok(hash)
    }
    fn check_empty(&self, s: &State) -> Result<()> {
        run(async { target::empty(&self.site.postgres.source.pool().await?, s).await })
    }
    fn retire_target(&self, s: &State) -> Result<()> {
        target::retire(self.root, self.site, s)
    }
    fn stopped_inventory(
        &self,
        s: &mut State,
        dir: &Path,
        source: &backup::Inventory,
    ) -> Result<backup::Inventory> {
        crate::site::stopped_accounts(self.root, self.site, s, dir)?;
        source.for_accounts(&s.accounts)
    }
    fn returning(&self, s: &State, candidate: &Path) -> Result<Accounts> {
        crate::site::returned_accounts(self.root, self.site, candidate, s)
    }
    fn prepare_pg(&mut self, s: &State) -> Result<()> {
        self.check_empty(s)?;
        target::stopped(self.root, self.site, s)?;
        run(async {
            let pool = self.site.postgres.source.pool().await?;
            target::empty(&pool, s).await?;
            postgres::prepare(&pool, s).await
        })
    }
    fn analyze(&mut self, s: &State, public: bool, remaining_ms: u64) -> Result<Analysis> {
        run(async {
            tokio::time::timeout(Duration::from_millis(remaining_ms), async {
                let pool = self.site.postgres.source.pool().await?;
                postgres::analyze(&pool, s, public, remaining_ms).await
            })
            .await
            .map_err(|_| Failure::Window)?
        })
    }
    fn switch_pg(&mut self, s: &State, change: postgres::Change) -> Result<()> {
        run(async {
            let pool = self.site.postgres.source.pool().await?;
            if s.database_oid.is_some() {
                target::verify(&pool, s).await?;
            }
            postgres::transition(&pool, s, change).await?;
            if change == postgres::Change::Freeze {
                postgres::disconnect_writers(&pool).await?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_late_primary_probe_keeps_its_health_timeout() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        s.switched = true;
        s.pending = true;
        s.stopped_ms = Some(now() - 600_001);
        s.public_live_ms = Some(s.stopped_ms.unwrap() + 1000);
        s.next = Step::StartPrimary;
        for step in [
            Step::ActivatePrimary,
            Step::StartPrimary,
            Step::Observe,
            Step::Archive,
        ] {
            s.next = step;
            for verb in ["probe", "perform", "status"] {
                assert!(hook_timeout(verb, &s, 300_000, return_limit()) >= Duration::from_secs(60));
            }
        }
        s.next = Step::ImportPrimary;
        assert!(hook_timeout("perform", &s, 300_000, return_limit()) > limits::program("primary"));
    }

    #[test]
    fn handback_budget_covers_both_cleaner_stages() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        s.begin_return();
        s.next = Step::PrepareCandidate;
        assert!(hook_timeout("perform", &s, 60_000, return_limit()) > Duration::from_secs(1800));
        s.next = Step::StartNode;
        assert!(hook_timeout("perform", &s, 60_000, return_limit()) > Duration::from_secs(30));
    }

    #[test]
    fn start_public_verifies_runtime_env_before_writing_config_or_starting_and_never_blocks_rollback()
     {
        let events = std::cell::RefCell::new(Vec::new());
        let err = reconcile_with(
            Step::StartPublic,
            || {
                events.borrow_mut().push("verify_env");
                Err(Failure::Stale)
            },
            || {
                events.borrow_mut().push("prepare_public");
                Ok(())
            },
            || {
                events.borrow_mut().push("reconcile");
                Ok(())
            },
            || Ok(true),
        )
        .unwrap_err();
        assert_eq!(err, Failure::Stale);
        assert_eq!(*events.borrow(), vec!["verify_env"]);

        events.borrow_mut().clear();
        reconcile_with(
            Step::StartPublic,
            || {
                events.borrow_mut().push("verify_env");
                Ok(())
            },
            || {
                events.borrow_mut().push("prepare_public");
                Ok(())
            },
            || {
                events.borrow_mut().push("reconcile");
                Ok(())
            },
            || Ok(true),
        )
        .unwrap();
        assert_eq!(
            *events.borrow(),
            vec!["verify_env", "prepare_public", "reconcile"]
        );

        // Rollback StartNode must never invoke runtime env digest check.
        events.borrow_mut().clear();
        reconcile_with(
            Step::StartNode,
            || {
                events.borrow_mut().push("verify_env");
                Err(Failure::Stale)
            },
            || {
                events.borrow_mut().push("prepare_public");
                Ok(())
            },
            || {
                events.borrow_mut().push("reconcile");
                Ok(())
            },
            || Ok(true),
        )
        .unwrap();
        assert_eq!(*events.borrow(), vec!["reconcile"]);
    }
}

#[cfg(test)]
#[test]
fn failure_channel_accepts_only_the_bounded_public_schema() {
    let e = Failure::roster(&digest(b"folder"), true);
    let bytes = serde_json::to_vec(&serde_json::json!({"error":e})).unwrap();
    assert_eq!(hook_failure(&bytes), e);
    assert_eq!(hook_failure(&[b'x'; 4097]), Failure::Uncertain);
    assert_eq!(
        hook_failure(br#"{"error":"backup","text":"untrusted"}"#),
        Failure::Uncertain
    );
}
