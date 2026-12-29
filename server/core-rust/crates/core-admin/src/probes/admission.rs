//! Read the independent rehearsal report. Live reads cannot stand in for
//! restores, destructive isolation tests or the two rollback drills.
use super::*;
use std::fs::File;

const SITE: &str = "invalid site.json";
const DRILLS: &str = "missing or invalid evidence/drills.json";
const RESOURCES: &str = "missing or invalid evidence/resources.json";
const WINDOW: i64 = 72 * 3600 * 1000;
const ROUTES: &[&str] = &[
    "cut",
    "auto_return",
    "online",
    "offline",
    "emergency",
    "late_grant",
    "resume_online",
    "timeout",
];
const FLOWS: &[&str] = &[
    "login_refresh",
    "history",
    "message_ack",
    "device_admission",
    "worker_ack",
];
const BACKUP: &[&str] = &[
    "sqlite_restored",
    "pg_restored",
    "config_objects_verified",
    "keys_verified",
    "import_rehearsed",
];
const SEPARATION: &[&str] = &[
    "fs_denied",
    "roles_denied",
    "objects_denied",
    "missing_filter_denied",
    "wrong_credentials_denied",
    "crash_continuity",
    "hang_continuity",
    "public_recovery",
];
const RETURN: &[&str] = &[
    "offline_return",
    "reentrant_return",
    "independent_terminal",
    "return_binary_verified",
];
const SINGLE_WRITER: &[&str] = &[
    "timers",
    "feishu",
    "wecom",
    "device_actions",
    "team_dispatch",
    "other_effects",
    "stale_denied",
    "restart_denied",
    "replay_denied",
    "unknown_held",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence<T> {
    version: u8,
    kind: String,
    cut_id: Uuid,
    epoch: u64,
    wid: Uuid,
    edge: Uuid,
    release: String,
    backup_hash: String,
    pg_hash: String,
    pg_system_id: String,
    observed_ms: i64,
    config_digest: String,
    host_sha256: String,
    database_oid: i64,
    capture_id: Uuid,
    payload: T,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    route: String,
    run_id: Uuid,
    measured_ms: i64,
    before: u32,
    after: u32,
    boundaries: u32,
    failed: u32,
    violations: u32,
    ledger_sha256: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rehearsals {
    facts: Vec<String>,
    scenarios: Vec<Scenario>,
    isolation: Vec<Isolation>,
    isolation_ms: i64,
    flows: Vec<Flow>,
    drills: Vec<Drill>,
    restored_files: u64,
    restore_errors: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resources {
    resources: Vec<Resource>,
    active_workers: u32,
    unconfirmed_starts: u32,
}

#[derive(Deserialize, Default, PartialEq)]
#[serde(rename_all = "snake_case")]
enum SiteMode {
    #[default]
    Production,
    Drill,
}

#[derive(Deserialize)]
struct Site {
    #[serde(default)]
    mode: SiteMode,
    wid: Uuid,
    edge: Uuid,
    release: String,
    supervisor_sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    cut_id: Uuid,
    epoch: u64,
    release: String,
    observed_ms: i64,
    facts: Vec<String>,
    audit: Audit,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Audit {
    backup_hash: String,
    pg_hash: String,
    restored_files: u64,
    restore_errors: u64,
    flows: Vec<Flow>,
    resources: Vec<Resource>,
    active_workers: u32,
    unconfirmed_starts: u32,
    isolation: Vec<Isolation>,
    drills: Vec<Drill>,
    isolation_ms: i64,
    config_digest: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Flow {
    flow: String,
    observed_ms: i64,
    passed: u32,
    failed: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resource {
    class: u8,
    key: String,
    node: u32,
    rust: u32,
    unresolved: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Isolation {
    account: Uuid,
    denied_reads: u32,
    denied_writes: u32,
    successful_cross_scope: u32,
    login_while_down: u32,
    writes_while_down: u32,
    events_while_down: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Drill {
    id: Uuid,
    wid: Uuid,
    edge: Uuid,
    offline: bool,
    result: u8,
    replays: u64,
    release: String,
    supervisor_sha256: String,
    config_digest: String,
    pg_system_id: i64,
    completed_ms: i64,
    report_hash: String,
}

fn load<T: serde::de::DeserializeOwned>(
    c: &Context,
    kind: &str,
    at: i64,
    error: &'static str,
) -> Result<Evidence<T>> {
    let dir = c.batch_root.join("evidence");
    local::protected(&dir, true).map_err(|_| error)?;
    let path = dir.join(format!("{kind}.json"));
    local::protected(&path, false).map_err(|_| error)?;
    let e: Evidence<T> = decode(File::open(path).map_err(|_| error)?).map_err(|_| error)?;
    require(
        e.version == 1
            && e.kind == kind
            && !e.capture_id.is_nil()
            && e.cut_id == c.cut_id
            && e.epoch == c.epoch
            && e.wid == c.wid
            && e.edge == c.edge
            && e.release == c.release
            && Some(&e.backup_hash) == c.backup_hash.as_ref()
            && Some(&e.pg_hash) == c.pg_hash.as_ref()
            && c.pg_system_id
                .is_some_and(|id| id != 0 && id.to_string() == e.pg_system_id)
            && Some(e.database_oid) == c.database_oid
            && valid_hash(&e.config_digest)
            && valid_hash(&e.host_sha256)
            && (-5000..=30_000).contains(&at.saturating_sub(e.observed_ms)),
        error,
    )?;
    Ok(e)
}

pub(super) fn read(ctx: &Context) -> Result<Value> {
    local::protected(&ctx.root, true)?;
    local::protected(&ctx.batch_root, true)?;
    let path = ctx.root.join("site.json");
    local::protected(&path, false).map_err(|_| SITE)?;
    let site: Site = decode(File::open(path).map_err(|_| SITE)?).map_err(|_| SITE)?;
    require(
        site.wid == ctx.wid
            && site.edge == ctx.edge
            && site.release == ctx.release
            && valid_hash(&site.supervisor_sha256),
        SITE,
    )?;
    let at = now();
    let d = load::<Rehearsals>(ctx, "drills", at, DRILLS)?;
    let r = load::<Resources>(ctx, "resources", at, RESOURCES)?;
    require(
        d.capture_id == r.capture_id
            && d.config_digest == r.config_digest
            && d.host_sha256 == r.host_sha256
            && d.database_oid == r.database_oid
            && d.observed_ms == r.observed_ms,
        "mismatched evidence/drills.json and evidence/resources.json",
    )?;
    let observed_ms = d.observed_ms;
    let measured = |t: i64| {
        t > 0
            && (-5000..=WINDOW).contains(&at.saturating_sub(t))
            && t <= observed_ms.saturating_add(5000)
    };
    let Rehearsals {
        facts,
        scenarios,
        isolation,
        isolation_ms,
        drills,
        flows,
        restored_files,
        restore_errors,
    } = d.payload;
    let bootstrap = site.mode == SiteMode::Drill && drills.is_empty() && scenarios.is_empty();
    let mut expected: BTreeSet<_> = [BACKUP, SINGLE_WRITER, SEPARATION, RETURN, FLOWS]
        .into_iter()
        .flatten()
        .copied()
        .collect();
    if bootstrap && !facts.iter().any(|f| f == "offline_return") {
        expected.remove("offline_return");
    }
    require(
        facts.len() == expected.len()
            && facts.iter().all(|f| expected.remove(f.as_str()))
            && restored_files > 0
            && restore_errors == 0
            && measured(isolation_ms),
        DRILLS,
    )?;
    let mut seen = BTreeSet::new();
    for row in &isolation {
        require(
            !row.account.is_nil()
                && ![ctx.wid, ctx.edge].contains(&row.account)
                && seen.insert(row.account)
                && ctx.accounts.contains_key(&row.account) == bootstrap
                && row.denied_reads > 0
                && row.denied_writes > 0
                && row.successful_cross_scope == 0
                && row.login_while_down > 0
                && row.writes_while_down > 0
                && row.events_while_down > 0,
            DRILLS,
        )?;
    }
    require(seen.len() >= ctx.accounts.len(), DRILLS)?;
    if !bootstrap {
        let [a, b] = drills.as_slice() else {
            return Err(DRILLS);
        };
        require(
            a.id != b.id
                && a.offline != b.offline
                && a.report_hash != b.report_hash
                && a.pg_system_id == b.pg_system_id
                && a.supervisor_sha256 == b.supervisor_sha256
                && a.wid == b.wid
                && a.edge == b.edge,
            DRILLS,
        )?;
        for drill in &drills {
            require(
                drill.wid != drill.edge
                    && [drill.id, drill.wid, drill.edge].iter().all(|id| {
                        !id.is_nil()
                            && ![ctx.wid, ctx.edge, ctx.cut_id].contains(id)
                            && !seen.contains(id)
                            && !ctx.accounts.contains_key(id)
                    })
                    && drill.release == ctx.release
                    && valid_hash(&drill.supervisor_sha256)
                    && drill.result == 0
                    && drill.replays == 0
                    && drill.pg_system_id != 0
                    && Some(drill.pg_system_id) != ctx.pg_system_id
                    && drill.config_digest != d.config_digest
                    && valid_hash(&drill.config_digest)
                    && valid_hash(&drill.report_hash)
                    && measured(drill.completed_ms),
                DRILLS,
            )?;
        }
        let mut missing: BTreeSet<_> = ROUTES.iter().copied().collect();
        let mut ids = BTreeSet::new();
        for row in &scenarios {
            require(
                missing.remove(row.route.as_str())
                    && !row.run_id.is_nil()
                    && ids.insert(row.run_id)
                    && measured(row.measured_ms)
                    && row.boundaries > 0
                    && row.before == row.boundaries
                    && row.after == row.boundaries
                    && row.failed == 0
                    && row.violations == 0
                    && valid_hash(&row.ledger_sha256),
                DRILLS,
            )?;
        }
        require(missing.is_empty(), DRILLS)?;
    }
    require(
        flows.len() == FLOWS.len()
            && FLOWS.iter().all(|f| {
                flows.iter().any(|row| {
                    row.flow == *f && row.passed > 0 && row.failed == 0 && measured(row.observed_ms)
                })
            }),
        DRILLS,
    )?;
    let res = r.payload;
    require(
        res.active_workers == 0 && res.unconfirmed_starts == 0,
        RESOURCES,
    )?;
    let mut keys = BTreeSet::new();
    let mut classes = BTreeSet::new();
    for r in &res.resources {
        require(
            r.node == 1
                && r.rust == 0
                && r.unresolved == 0
                && valid_hash(&r.key)
                && keys.insert((r.class, &r.key)),
            RESOURCES,
        )?;
        classes.insert(r.class);
    }
    require(classes == (1..=6).collect(), RESOURCES)?;
    // Preserve sample times. Reading evidence never renews the doctor observation.
    let audit = Audit {
        backup_hash: ctx.backup_hash.clone().ok_or(INPUT)?,
        pg_hash: ctx.pg_hash.clone().ok_or(INPUT)?,
        restored_files,
        restore_errors,
        flows,
        resources: res.resources,
        active_workers: res.active_workers,
        unconfirmed_starts: res.unconfirmed_starts,
        isolation,
        drills,
        isolation_ms,
        config_digest: d.config_digest,
    };
    serde_json::to_value(Report {
        cut_id: ctx.cut_id,
        epoch: ctx.epoch,
        release: ctx.release.clone(),
        observed_ms,
        facts,
        audit,
    })
    .map_err(|_| INPUT)
}
