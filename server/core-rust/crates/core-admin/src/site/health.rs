//! Read-only Gateway health is independent of the temporary probes window.
//! Keep this wire type separate so a status request cannot name an operation.
use super::*;
use accounts::Roster;
#[cfg(unix)]
use system::Observed;
use window::Permit;
pub(super) mod runners;

const MAX_BODY: usize = 1 << 20;
// A refresh gets a new measurement start, never a new business deadline.
// Capture both clocks before the first roster, process or database read.
#[derive(Clone, Copy)]
pub(crate) struct SampleTime {
    pub run: Instant,
    pub start: Instant,
    pub observed_ms: i64,
}
impl SampleTime {
    pub(crate) fn remaining(&self, at: Instant) -> Result<Duration> {
        let total = at.checked_duration_since(self.run).ok_or(Failure::Stale)?;
        let age = at
            .checked_duration_since(self.start)
            .ok_or(Failure::Stale)?;
        let budget = Duration::from_secs(7)
            .saturating_sub(total)
            .min(Duration::from_secs(5).saturating_sub(age));
        if self.start < self.run || budget.is_zero() {
            return Err(Failure::Stale);
        }
        Ok(budget)
    }
}

fn present_uuid<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Uuid>, D::Error> {
    Uuid::deserialize(d).map(Some)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resources {
    snapshot: String,
    legacy_primary_handles: u64,
    usage: BTreeMap<String, u64>,
    limits: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RootObservation {
    version: u8,
    request_id: Uuid,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_uuid"
    )]
    sample_id: Option<Uuid>,
    cut_id: Uuid,
    cut_epoch: u64,
    boot: Uuid,
    release: String,
    observed_ms: i64,
    listener_pid: u32,
    gateway_pid: u32,
    #[serde(deserialize_with = "Option::deserialize")]
    workspace_pid: Option<u32>,
    node_pid: u32,
    postgres_pid: u32,
    legacy_primary_handles: u64,
    dual_writers: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    resources: Option<Resources>,
}
impl RootObservation {
    fn check(&self, q: &Query, s: &State, workspace: bool, at: i64) -> Result<()> {
        let mut pids = BTreeSet::new();
        if self.version != 1
            || !s.switched
            || s.rollback_id.is_some()
            || self.request_id.is_nil()
            || (s.cut_id, s.cut_epoch, s.boot, s.edge, s.wid)
                != (q.cut_id, q.cut_epoch, q.boot, q.edge, q.wid)
            || s.release != q.release
            || self.request_id != q.request_id
            || self.cut_id != q.cut_id
            || self.boot != q.boot
            || self.cut_epoch != q.cut_epoch
            || self.release != q.release
            || self.listener_pid != q.listener_pid
            || self.gateway_pid != q.listener_pid
            || self.workspace_pid.is_some() != workspace
            || ![
                Some(self.gateway_pid),
                self.workspace_pid,
                Some(self.node_pid),
                Some(self.postgres_pid),
            ]
            .into_iter()
            .flatten()
            .all(|pid| pid > 1 && pids.insert(pid))
            || self.legacy_primary_handles != 0
            || self.dual_writers != 0
            || self.observed_ms <= 0
            || !(0..=5000).contains(&at.saturating_sub(self.observed_ms))
        {
            return Err(Failure::Stale);
        }
        match (&self.resources, self.sample_id) {
            (None, None) => Ok(()),
            (Some(r), Some(id))
                if s.pending
                    && s.rollback_id.is_none()
                    && matches!(
                        s.next,
                        Step::StartPublic
                            | Step::ImportPrimary
                            | Step::ActivatePrimary
                            | Step::StartPrimary
                            | Step::Observe
                    )
                    && !id.is_nil()
                    && id != q.request_id
                    && s.primary.as_ref() == Some(&r.snapshot)
                    && r.legacy_primary_handles == self.legacy_primary_handles
                    && !r.limits.is_empty()
                    && r.limits.len() == r.usage.len()
                    && r.limits.iter().all(|(k, l)| {
                        !k.is_empty() && *l > 0 && r.usage.get(k).is_some_and(|u| u <= l)
                    }) =>
            {
                Ok(())
            }
            _ => Err(Failure::Health),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    version: u8,
    request_id: Uuid,
    cut_id: Uuid,
    cut_epoch: u64,
    boot: Uuid,
    release: String,
    edge: Uuid,
    wid: Uuid,
    listener_pid: u32,
    root_observation: RootObservation,
}
impl Query {
    fn new(s: &State, pid: u32, root_observation: RootObservation) -> Result<Self> {
        if !s.switched
            || s.rollback_id.is_some()
            || pid <= 1
            || s.boot.is_nil()
            || s.cut_id.is_nil()
            || s.cut_epoch == 0
            || s.wid == s.edge
            || s.edge.is_nil()
            || s.wid.is_nil()
            || !valid_hash(&s.release)
        {
            return Err(Failure::Stale);
        }
        Ok(Self {
            version: 1,
            request_id: root_observation.request_id,
            root_observation,
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            boot: s.boot,
            release: s.release.clone(),
            edge: s.edge,
            wid: s.wid,
            listener_pid: pid,
        })
    }
}

#[derive(Clone, Copy, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Fence {
    owner_boot: Uuid,
    epoch: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Measurement {
    listener_pid: u32,
    traffic: Traffic,
    public_writer: Traffic,
    primary_writer: Traffic,
    node: Process,
    gateway: Process,
    workspace: Process,
    postgres: Process,
    permit_live: bool,
    node_tasks: u64,
    node_outbox: u64,
    node_unknown: u64,
    wrong_routes: u64,
    dual_writers: u64,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Availability {
    Healthy,
    HeldDenied,
    Retired,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Account {
    wid: Uuid,
    directory: String,
    state: Availability,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    version: u8,
    #[serde(default, deserialize_with = "present_uuid")]
    sample_id: Option<Uuid>,
    request_id: Uuid,
    cut_id: Uuid,
    cut_epoch: u64,
    boot: Uuid,
    release: String,
    edge: Uuid,
    wid: Uuid,
    observed_ms: i64,
    measurement: Measurement,
    #[serde(default, deserialize_with = "runners::present")]
    workspace_children: Option<runners::Witness>,
    edge_fence: Fence,
    #[serde(deserialize_with = "Option::deserialize")]
    workspace_fence: Option<Fence>,
    primary_status: u16,
    accounts: Vec<Account>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Writers {
    edge: Fence,
    workspace: Option<Fence>,
}

/// Bind both views to live, unexpired leases, not just to the process launch
/// UUID. The workspace can still be importing while G is serving a real 503.
async fn writers(pool: &sqlx::PgPool, s: &State, permit: Permit) -> Result<Writers> {
    let mut tx = pool.begin().await.map_err(postgres::pg)?;
    use sqlx::Executor;
    tx.execute(
        "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL row_security=off",
    )
    .await
    .map_err(postgres::pg)?;
    type Authority = (Uuid, String, Option<Uuid>, i64, bool, bool);
    let rows: Vec<Authority>=sqlx::query_as(
        "SELECT a.wid,a.phase,a.owner_boot,a.epoch,l.wid IS NULL,
           coalesce(l.boot=a.owner_boot AND l.epoch=a.epoch AND l.lease_until>clock_timestamp(),false)
         FROM control.authority a LEFT JOIN control.lease l USING(wid)
         WHERE a.wid IN ($1,$2) AND a.cut_id=$3 AND a.cut_epoch=$4
         ORDER BY (a.wid=$1) DESC")
        .bind(s.edge).bind(s.wid).bind(s.cut_id).bind(i64::try_from(s.cut_epoch).map_err(|_|Failure::Stale)?)
        .fetch_all(&mut *tx).await.map_err(postgres::pg)?;
    tx.commit().await.map_err(postgres::pg)?;
    let [g, w] = rows.as_slice() else {
        return Err(Failure::SingleWriter);
    };
    if g.0 != s.edge || w.0 != s.wid {
        return Err(Failure::SingleWriter);
    }
    let active = |phase: &str, owner: Option<Uuid>, epoch: i64, live: bool| -> Result<Fence> {
        let owner_boot = owner
            .filter(|id| !id.is_nil() && *id != s.boot)
            .ok_or(Failure::SingleWriter)?;
        if !live || phase != "RUST_ACTIVE" || epoch <= 0 {
            return Err(Failure::SingleWriter);
        }
        Ok(Fence { owner_boot, epoch })
    };
    let edge = active(&g.1, g.2, g.3, g.5)?;
    let workspace = match permit {
        Permit::Workspace => {
            let w = active(&w.1, w.2, w.3, w.5)?;
            if edge.owner_boot == w.owner_boot {
                return Err(Failure::SingleWriter);
            }
            Some(w)
        }
        Permit::Gateway
            if w.2.is_none()
                && w.4
                && w.3 == 0
                && s.work_live_ms.is_none()
                && (w.1 == "IMPORTING"
                    || w.1 == "RUST_ACTIVE"
                        && matches!(s.next, Step::ActivatePrimary | Step::StartPrimary))
                && !matches!(s.next, Step::Observe | Step::Archive | Step::Complete) =>
        {
            None
        }
        _ => return Err(Failure::SingleWriter),
    };
    Ok(Writers { edge, workspace })
}

struct Observation<'a> {
    request: &'a Query,
    runners: &'a runners::Measured,
    s: &'a State,
    roster: &'a Roster,
    fences: Writers,
    sent: i64,
}
impl Observation<'_> {
    fn verify(&self, bytes: &[u8], at: i64, elapsed: Duration) -> Result<Health> {
        if bytes.len() > MAX_BODY || elapsed > Duration::from_secs(5) {
            return Err(Failure::Stale);
        }
        let mut parser = serde_json::Deserializer::from_slice(bytes);
        let r: Reply = files::named(&mut parser).map_err(|_| Failure::Health)?;
        parser.end().map_err(|_| Failure::Health)?;
        let q = self.request;
        q.root_observation
            .check(q, self.s, self.fences.workspace.is_some(), at)?;
        let m = r.measurement;
        if r.version != 1
            || r.sample_id != q.root_observation.sample_id
            || r.request_id != q.request_id
            || r.request_id.is_nil()
            || r.cut_id != q.cut_id
            || r.cut_epoch != q.cut_epoch
            || r.boot != q.boot
            || r.release != q.release
            || r.edge != q.edge
            || r.wid != q.wid
            || m.listener_pid != q.listener_pid
            || r.observed_ms < self.sent
            || r.observed_ms > at
            || at.saturating_sub(r.observed_ms) > 5000
            || r.edge_fence != self.fences.edge
            || r.workspace_fence != self.fences.workspace
        {
            return Err(Failure::Stale);
        }
        let workspace = self.fences.workspace.is_some();
        if !m.permit_live
            || m.wrong_routes != 0
            || m.dual_writers != 0
            || m.traffic != Traffic::Gateway
            || m.public_writer != Traffic::Gateway
            || m.primary_writer
                != if workspace {
                    Traffic::Gateway
                } else {
                    Traffic::Hold
                }
            || m.workspace
                != if workspace {
                    Process::Healthy
                } else {
                    Process::Disabled
                }
            || r.primary_status != if workspace { 200 } else { 503 }
            || [m.node, m.gateway, m.postgres]
                .iter()
                .any(|p| *p != Process::Healthy)
        {
            return Err(Failure::SingleWriter);
        }
        self.runners
            .reconcile(q.root_observation.workspace_pid, r.workspace_children)?;
        let frozen = self.s.expected_accounts();
        if r.accounts.len() != frozen.len() {
            return Err(Failure::Isolation);
        }
        let (mut active, mut held, mut retired) = (0u32, 0u32, 0usize);
        for ((id, key), item) in frozen.iter().zip(r.accounts) {
            if item.wid != *id || item.directory != *key {
                return Err(Failure::Isolation);
            }
            match item.state {
                Availability::Healthy if self.roster.active.get(id) == Some(key) => active += 1,
                Availability::HeldDenied if self.roster.held.get(id) == Some(key) => held += 1,
                Availability::Retired
                    if !self.roster.held.contains_key(id)
                        && !self.roster.active.contains_key(id) =>
                {
                    retired += 1
                }
                _ => return Err(Failure::Isolation),
            }
        }
        if retired != self.roster.retired
            || active as usize != self.roster.active.len()
            || held as usize != self.roster.held.len()
        {
            return Err(Failure::Isolation);
        }
        // accept_inspection adds the independently established tombstones once.
        Ok(Health {
            cut_id: r.cut_id,
            epoch: r.cut_epoch,
            observed_ms: r.observed_ms,
            traffic: m.traffic,
            gateway: m.gateway,
            workspace: m.workspace,
            node: m.node,
            postgres: m.postgres,
            primary_writer: m.primary_writer,
            public_writer: m.public_writer,
            permit_live: m.permit_live,
            node_tasks: m.node_tasks,
            node_outbox: m.node_outbox,
            node_unknown: m.node_unknown,
            other_accounts_healthy: active,
            quarantined_accounts_denied: held,
            retired_accounts: 0,
        })
    }
}

#[cfg(unix)]
async fn controller_writers(pool: &sqlx::PgPool, s: &State, mode: Permit) -> Result<Writers> {
    target::verify(pool, s).await?;
    let controller: bool = sqlx::query_scalar(
        "SELECT session_user=current_user AND current_user='nex_controller'
          AND inet_server_addr() IS NULL AND NOT pg_is_in_recovery()
          AND EXISTS(SELECT FROM pg_roles WHERE rolname=current_user AND rolbypassrls
             AND NOT (rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication))",
    )
    .fetch_one(pool)
    .await
    .map_err(postgres::pg)?;
    if !controller {
        return Err(Failure::Permission);
    }
    writers(pool, s, mode).await
}

#[cfg(unix)]
pub(crate) async fn shutdown_fences(pool: &sqlx::PgPool, s: &State) -> Result<[(Uuid, i64); 2]> {
    let observed = controller_writers(pool, s, Permit::Workspace).await?;
    let w = observed.workspace.ok_or(Failure::SingleWriter)?;
    Ok([
        (observed.edge.owner_boot, observed.edge.epoch),
        (w.owner_boot, w.epoch),
    ])
}
#[cfg(unix)]
fn bound(s: &State, q: &Query, before: Writers, after: Writers) -> Result<()> {
    if s.boot != q.boot || s.cut_id != q.cut_id || s.cut_epoch != q.cut_epoch || before != after {
        return Err(Failure::Stale);
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) mod sampling;

#[cfg(unix)]
impl Session<'_> {
    pub(super) fn gateway_measurement(
        &self,
        seen: &Observed,
        timing: SampleTime,
        run: Option<Uuid>,
    ) -> Result<Health> {
        timing.remaining(Instant::now())?;
        let observed_ms = timing.observed_ms;
        use crate::probes::endpoint::{Endpoint, Socket};
        let s = &self.req.state;
        let targets = self.site.mode.targets();
        let base = Path::new(targets.base);
        let source = &self.site.postgres.source;
        if source.role != "nex_controller"
            || source.port != targets.pg
            || source.socket != base.join("run/pg")
            || self.req.root != base.join("control")
            || s.rollback_id.is_some()
        {
            return Err(Failure::InvalidConfig);
        }
        let host = window::host_boot()?;
        let mode = window::service_permit(base, s, host)?;
        let pid = seen.owner.ok_or(Failure::SingleWriter)?;
        let sample_id = run.map(|_| Uuid::new_v4());
        let request_id = run.unwrap_or_else(Uuid::new_v4);
        let check_site = || -> Result<_> {
            let actual_boot = window::host_boot()?;
            if host != actual_boot {
                return Err(Failure::Stale);
            }
            if run.is_some() {
                window::sampling(base, s, host)?;
            }
            if self.processes_now()? != *seen
                || window::service_permit(base, s, window::host_boot()?)? != mode
                || super::owned_probe(self.site, &base.join("run/probes/health.sock"))? != pid
            {
                return Err(Failure::SingleWriter);
            }
            target::service_files(&self.req.root, s, false)?;
            let handles = system::primary_handles(self.machine, &self.ops.data)?;
            let live = seen.jobs[..3]
                .iter()
                .copied()
                .flatten()
                .collect::<BTreeSet<_>>();
            if live.len() != if mode == Permit::Workspace { 3 } else { 2 } {
                return Err(Failure::SingleWriter);
            }
            if let Some(work) = seen.jobs[1] {
                let uid = self
                    .machine
                    .probe_uid(&self.site.protection.workspace.user)?;
                if !system::processes(self.machine)?
                    .iter()
                    .any(|row| row.uid == uid && row.pid == work)
                    || system::sockets(self.machine, &self.ops.work_socket)?
                        != BTreeSet::from([work])
                {
                    return Err(Failure::SingleWriter);
                }
            }
            let children = runners::measure(self, seen.jobs[1], &live)?;
            if Journal::read(&self.req.root)?.next != s.next {
                return Err(Failure::Stale);
            }
            self.current(false)?;
            let generation = sampling::job_generation(self, seen)?;
            Ok((handles, generation, children))
        };
        let origin = check_site()?;
        let handles = origin.0;
        if handles != 0 {
            return Err(Failure::SingleWriter);
        }
        let (_, roster) = self.probe_context(Traffic::Gateway)?;
        let endpoint = Endpoint::service(&self.req.root, self.site, s, Socket::Health)?;
        let (query, sent, bytes, fences) = postgres::run(async {
            tokio::time::timeout(timing.remaining(Instant::now())?, async {
                let pool = source.pool().await?;
                let before = controller_writers(&pool, s, mode).await?;
                let resources = if run.is_some() {
                    Some(sampling::resources(self, &pool, seen, handles).await?)
                } else {
                    None
                };
                let owners: BTreeSet<_> = std::iter::once(before.edge.owner_boot)
                    .chain(before.workspace.map(|w| w.owner_boot))
                    .collect();
                let writers = 1 + usize::from(mode == Permit::Workspace);
                let dual_writers = owners.len().abs_diff(writers)
                    + usize::from(seen.gui.is_some())
                    + usize::from(handles > 0);
                let query = Query::new(
                    s,
                    pid,
                    RootObservation {
                        version: 1,
                        request_id,
                        sample_id,
                        cut_id: s.cut_id,
                        cut_epoch: s.cut_epoch,
                        boot: s.boot,
                        release: s.release.clone(),
                        observed_ms,
                        listener_pid: pid,
                        gateway_pid: seen.jobs[0].ok_or(Failure::Health)?,
                        workspace_pid: seen.jobs[1],
                        node_pid: seen.jobs[2].ok_or(Failure::Health)?,
                        postgres_pid: seen.jobs[3].ok_or(Failure::Health)?,
                        legacy_primary_handles: handles,
                        dual_writers: dual_writers as u64,
                        resources,
                    },
                )?;
                let sent = now();
                query
                    .root_observation
                    .check(&query, s, before.workspace.is_some(), sent)?;
                let request = serde_json::to_vec(&query).map_err(|_| Failure::Health)?;
                let deadline = timing
                    .remaining(Instant::now())?
                    .min(Duration::from_secs(3));
                let bytes = tokio::time::timeout(deadline, endpoint.health(request))
                    .await
                    .map_err(|_| Failure::Health)?
                    .map_err(|_| Failure::Health)?;
                let after = controller_writers(&pool, s, mode).await?;
                bound(s, &query, before, after)?;
                Ok((query, sent, bytes, after))
            })
            .await
            .map_err(|_| Failure::Health)?
        })?;
        let (_, updated) = self.probe_context(Traffic::Gateway)?;
        if roster != updated {
            return Err(Failure::Stale);
        }
        if check_site()? != origin {
            return Err(Failure::Health);
        }
        timing.remaining(Instant::now())?;
        let h = Observation {
            request: &query,
            runners: &origin.2,
            s,
            roster: &roster,
            fences,
            sent,
        }
        .verify(&bytes, now(), timing.start.elapsed())?;
        self.accept_inspection(seen, &roster, None, h)
    }
}

#[cfg(test)]
mod tests;
