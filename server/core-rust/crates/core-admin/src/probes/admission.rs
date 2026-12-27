//! Read the independent rehearsal report. Live reads cannot stand in for
//! restores, destructive isolation tests or the two rollback drills.
use super::*;
use std::fs::File;

const INVALID: &str = "missing or mismatched admission evidence";
const DAY: i64 = 86_400_000;
const FLOWS: &[&str] = &[
    "login_refresh",
    "history",
    "message_ack",
    "device_admission",
    "worker_ack",
];
// GATES in switch/evidence.rs. Never forward extra assertions (for example
// node_only or files_closed) that only the supervisor may make.
const GATES: &[&str] = &[
    "sqlite_restored",
    "pg_restored",
    "config_objects_verified",
    "keys_verified",
    "import_rehearsed",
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
    "fs_denied",
    "roles_denied",
    "objects_denied",
    "missing_filter_denied",
    "wrong_credentials_denied",
    "crash_continuity",
    "hang_continuity",
    "public_recovery",
    "offline_return",
    "reentrant_return",
    "independent_terminal",
    "return_binary_verified",
];

#[derive(Deserialize)]
struct Site {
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
    drills: [Drill; 2],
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

fn file<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    local::protected(path, false).map_err(|_| INVALID)?;
    decode(File::open(path).map_err(|_| INVALID)?).map_err(|_| INVALID)
}
pub(super) fn read(ctx: &Context) -> Result<Value> {
    local::protected(&ctx.root, true)?;
    local::protected(&ctx.batch_root, true)?;
    let site: Site = file(&ctx.root.join("site.json"))?;
    let report: Report = file(&ctx.batch_root.join("probe-admission.json"))?;
    let time = now();
    let fresh = |t: i64, max: i64| (0..=max).contains(&time.saturating_sub(t));
    require(
        site.wid == ctx.wid
            && site.edge == ctx.edge
            && site.release == ctx.release
            && valid_hash(&site.supervisor_sha256)
            && report.cut_id == ctx.cut_id
            && report.epoch == ctx.epoch
            && report.release == ctx.release
            && fresh(report.observed_ms, 60_000)
            && report.facts.len() == GATES.len() + FLOWS.len()
            && GATES
                .iter()
                .chain(FLOWS)
                .all(|f| report.facts.iter().any(|s| s == f)),
        INVALID,
    )?;
    let a = &report.audit;
    require(
        Some(&a.backup_hash) == ctx.backup_hash.as_ref()
            && Some(&a.pg_hash) == ctx.pg_hash.as_ref()
            && a.restored_files > 0
            && a.restore_errors == 0
            && valid_hash(&a.config_digest)
            && fresh(a.isolation_ms, 3_600_000)
            && a.active_workers == 0
            && a.unconfirmed_starts == 0
            && a.flows.len() == FLOWS.len()
            && FLOWS.iter().all(|f| {
                a.flows.iter().any(|r| {
                    r.flow == *f && r.passed > 0 && r.failed == 0 && fresh(r.observed_ms, DAY)
                })
            }),
        INVALID,
    )?;
    let mut keys = BTreeSet::new();
    let mut classes = BTreeSet::new();
    for r in &a.resources {
        require(
            r.node == 1
                && r.rust == 0
                && r.unresolved == 0
                && valid_hash(&r.key)
                && keys.insert((r.class, &r.key)),
            INVALID,
        )?;
        classes.insert(r.class);
    }
    require(classes == (1..=6).collect(), INVALID)?;
    let mut seen = BTreeSet::new();
    for r in &a.isolation {
        require(
            seen.insert(r.account)
                && ctx.accounts.contains_key(&r.account)
                && r.denied_reads > 0
                && r.denied_writes > 0
                && r.successful_cross_scope == 0
                && r.login_while_down > 0
                && r.writes_while_down > 0
                && r.events_while_down > 0,
            INVALID,
        )?;
    }
    require(seen.len() == ctx.accounts.len(), INVALID)?;
    let [first, last] = &a.drills;
    require(
        first.id != last.id
            && first.offline != last.offline
            && first.report_hash != last.report_hash,
        INVALID,
    )?;
    for d in &a.drills {
        require(
            !d.id.is_nil()
                && ![ctx.wid, ctx.edge, ctx.cut_id].contains(&d.id)
                && !seen.contains(&d.id)
                && d.wid == ctx.wid
                && d.edge == ctx.edge
                && d.release == ctx.release
                && d.supervisor_sha256 == site.supervisor_sha256
                && d.result == 0
                && d.replays == 0
                && d.pg_system_id != 0
                && Some(d.pg_system_id) != ctx.pg_system_id
                && d.config_digest != a.config_digest
                && valid_hash(&d.config_digest)
                && valid_hash(&d.report_hash)
                && fresh(d.completed_ms, DAY),
            INVALID,
        )?;
    }
    // Preserve original source timestamps. Re-reading never refreshes them.
    serde_json::to_value(report).map_err(|_| INVALID)
}
