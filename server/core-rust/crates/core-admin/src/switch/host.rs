//! The pinned, local supervisor is installed separately from the deployed
//! services. It never receives a DB URL, key or bearer on argv.
use super::*;
use postgres::{Pg, run};
use returning::{ReturnProof, ReturnProvider};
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
    pub wid: Uuid,
    pub edge: Uuid,
    pub release: String,
    pub initial_epoch: u64,
    pub supervisor: PathBuf,
    pub supervisor_sha256: String,
    pub protection: PathBuf,
    pub inventory: backup::Inventory,
    pub postgres: Pg,
    pub public_timeout_ms: i64,
    #[serde(default = "return_limit")]
    pub return_timeout_ms: i64,
}
fn return_limit() -> i64 {
    10_000
}
impl Site {
    pub fn load(root: &Path) -> Result<Self> {
        files::private(root, true)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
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
        let site: Self = files::json(&root.join("site.json"))?;
        if !(1..=90_000).contains(&site.public_timeout_ms)
            || !(1000..=60_000).contains(&site.return_timeout_ms)
            || !valid_hash(&site.release)
            || !valid_hash(&site.supervisor_sha256)
            || site.wid == site.edge
            || site.inventory.accounts.is_empty()
            || !site.protection.is_absolute()
        {
            return Err(Failure::InvalidConfig);
        }
        Ok(site)
    }
    pub fn fingerprint(&self) -> Result<String> {
        serde_json::to_vec(self)
            .map(|data| digest(&data))
            .map_err(|_| Failure::InvalidConfig)
    }
    pub fn bind(&self, s: &State) -> Result<()> {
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
    Queue,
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
#[derive(Serialize, Deserialize, Debug)]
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

impl Local<'_> {
    pub(super) fn fresh_return(&self, s: &State, d: Domain) -> Result<ReturnProof> {
        self.call("prepare_return", s, Some(d))
    }
    pub fn health(&self, s: &State) -> Result<Health> {
        let h: Health = self.call("status", s, None)?;
        if h.cut_id != s.cut_id
            || h.epoch != s.epoch()
            || !(0..=10_000).contains(&now().saturating_sub(h.observed_ms))
        {
            return Err(Failure::Stale);
        }
        Ok(h)
    }
    fn call<T: DeserializeOwned>(
        &self,
        verb: &str,
        s: &State,
        domain: Option<Domain>,
    ) -> Result<T> {
        self.site.bind(s)?;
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
        let request = serde_json::json!({"version":1,"scope":"first-cut","command":verb,"state":s,"domain":domain,
            "epoch":s.epoch(),"root":self.root});
        let bytes = serde_json::to_vec(&request).map_err(|_| Failure::InvalidConfig)?;
        let step = serde_json::to_value(s.next).map_err(|_| Failure::InvalidConfig)?;
        let role = serde_json::to_value(domain).map_err(|_| Failure::InvalidConfig)?;
        let mut command = Command::new(path);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .args([
                verb,
                step.as_str().ok_or(Failure::InvalidConfig)?,
                role.as_str().unwrap_or("none"),
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .current_dir(self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failure::Process)?;
        let limit = if verb == "perform" && matches!(s.next, Step::ImportPrimary | Step::Drain) {
            570_000
        } else if verb == "prepare_return" {
            self.site.return_timeout_ms
        } else {
            10_000
        };
        let remain = match s.public_ms {
            Some(start) if s.public_live_ms.is_none() && s.rollback_id.is_none() => self
                .site
                .public_timeout_ms
                .saturating_sub(now().saturating_sub(start)),
            _ => limit,
        };
        let timeout = Duration::from_millis(remain.clamp(1, limit) as u64);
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
                serde_json::json!({"hook":verb,"step":s.next,"domain":domain,"failure":reason})
            );
            Failure::Uncertain
        };
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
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
        serde_json::from_slice(&data).map_err(|_| fail("json"))
    }
}
fn terminate(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("/bin/kill")
            .env_clear()
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}
impl ReturnProvider for Local<'_> {
    fn with_routine_epoch(
        &self,
        s: &State,
        apply: impl FnOnce(i64) -> Result<bool>,
    ) -> Result<bool> {
        if s.pg_offline && !s.preserved {
            return Err(Failure::Postgres);
        }
        run(async {
            let pool = self.site.postgres.source.pool().await?;
            let mut tx = pool.begin().await.map_err(|_| Failure::Postgres)?;
            let system: i64 =
                sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|_| Failure::Postgres)?;
            if Some(system) != s.pg_system_id {
                return Err(Failure::Stale);
            }
            let epoch:i64=sqlx::query_scalar("SELECT a.epoch FROM control.authority a
                WHERE a.wid=$1 AND a.cut_id=$2 AND a.cut_epoch=$3 AND a.phase IN ('HOLD','FROZEN')
                AND a.owner_boot IS NULL AND NOT EXISTS(SELECT FROM control.lease l WHERE l.wid=a.wid)
                FOR SHARE OF a")
                .bind(s.wid).bind(s.cut_id).bind(s.cut_epoch as i64)
                .fetch_optional(&mut *tx).await.map_err(|_|Failure::Postgres)?.ok_or(Failure::Stale)?;
            let applied = apply(epoch)?;
            tx.commit().await.map_err(|_| Failure::Postgres)?;
            Ok(applied)
        })
    }

    fn seals(&mut self, s: &State) -> Result<Option<BTreeSet<String>>> {
        if s.pg_offline && !s.preserved {
            return Ok(None);
        }
        let result = run(async {
            let pool = self.site.postgres.source.pool().await?;
            let mut tx = pool.begin().await.map_err(|_| Failure::Postgres)?;
            sqlx::query("SET LOCAL row_security=off")
                .execute(&mut *tx)
                .await
                .map_err(|_| Failure::Postgres)?;
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut *tx)
                .await
                .map_err(|_| Failure::Postgres)?;
            let system: i64 =
                sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|_| Failure::Postgres)?;
            if s.pg_system_id != Some(system) {
                return Err(Failure::Stale);
            }
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM control.authority WHERE wid IN ($1,$2)
               AND phase='FROZEN' AND cut_id=$3 AND cut_epoch=$4",
            )
            .bind(s.edge)
            .bind(s.wid)
            .bind(s.cut_id)
            .bind(s.cut_epoch as i64)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| Failure::Postgres)?;
            if count != 2 {
                return Err(Failure::Stale);
            }
            let ids:Vec<String>=sqlx::query_scalar("SELECT event_id FROM control.protection_commit WHERE wid=$1 AND cut_id=$3 AND sealed
               UNION ALL SELECT event_id FROM app.protection_commit WHERE wid=$2 AND cut_id=$3 AND sealed")
               .bind(s.edge).bind(s.wid).bind(s.cut_id).fetch_all(&mut *tx).await.map_err(|_|Failure::Postgres)?;
            tx.commit().await.map_err(|_| Failure::Postgres)?;
            Ok(Some(ids.into_iter().collect()))
        });
        match result {
            Err(Failure::Postgres) => Ok(None),
            other => other,
        }
    }
    fn prepare_return(&mut self, s: &State, domain: Domain) -> Result<ReturnProof> {
        let name = serde_json::to_value(domain).map_err(|_| Failure::InvalidConfig)?;
        let cached = self
            .root
            .join(s.cut_id.to_string())
            .join("receipts")
            .join(format!("{}.json", name.as_str().ok_or(Failure::Ledger)?));
        if cached.exists() {
            return files::json(&cached);
        }
        self.call("prepare_return", s, Some(domain))
    }
}
impl Platform for Local<'_> {
    fn database_id(&self) -> Result<i64> {
        run(async {
            sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
                .fetch_one(&self.site.postgres.source.pool().await?)
                .await
                .map_err(|_| Failure::Postgres)
        })
    }
    fn reconcile_jobs(&mut self, s: &State) -> Result<()> {
        mac::reconcile(s)
    }
    fn probe(&mut self, s: &State) -> Result<Option<Evidence>> {
        match self.call("probe", s, None)? {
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
        let result: bool = self.call("perform", s, None)?;
        if result {
            Ok(())
        } else {
            Err(Failure::Uncertain)
        }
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
    fn prepare_pg(&mut self, s: &State, public: bool) -> Result<()> {
        run(async { postgres::prepare(&self.site.postgres.source.pool().await?, s, public).await })
    }
    fn switch_pg(&mut self, s: &State, activate: bool) -> Result<()> {
        run(async {
            postgres::transition(&self.site.postgres.source.pool().await?, s, activate).await
        })
    }
}
