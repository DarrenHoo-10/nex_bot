//! Publication reads the real measurements for this cut and checks the
//! signed-off rehearsal inputs. A failed measure never yields a new pair.
use super::*;
mod ledger;
use crate::switch::host::Local;

const WINDOW: i64 = 72 * 60 * 60 * 1000;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Measurement {
    version: u8,
    host_sha256: String,
    release: String,
    template_sha256: String,
    bootstrap_count: u8,
    pg_system_id: String,
    wid: Uuid,
    edge: Uuid,
    scenarios: Vec<Scenario>,
    flows: Vec<FlowSample>,
    isolation: Vec<IsolationSample>,
    isolation_ms: i64,
    drills: Vec<Drill>,
    facts: Vec<Fact>,
}

#[derive(Copy, Clone, Debug, Ord, PartialOrd, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Route {
    Cut,
    AutoReturn,
    Online,
    Offline,
    Emergency,
    LateGrant,
    ResumeOnline,
    Timeout,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    route: Route,
    run_id: Uuid,
    measured_ms: i64,
    before: u32,
    after: u32,
    boundaries: u32,
    failed: u32,
    violations: u32,
    ledger_sha256: String,
}

use super::super::admission::{Answer, Problem};
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rejection {
    reason: Problem,
    run_id: Option<Uuid>,
}
impl From<Problem> for Rejection {
    fn from(reason: Problem) -> Self {
        Self {
            reason,
            run_id: None,
        }
    }
}
type Checked<T> = std::result::Result<T, Rejection>;

fn current(when: i64, now: i64) -> bool {
    when > 0 && (-5_000..=WINDOW).contains(&now.saturating_sub(when))
}
fn host_id(machine: &dyn Machine) -> Checked<String> {
    let (rc, text, err) = machine
        .run(
            "/usr/sbin/ioreg",
            &[
                "-rd1",
                "-c",
                "IOPlatformExpertDevice",
                "-k",
                "IOPlatformUUID",
            ],
        )
        .map_err(|_| Problem::Machine)?;
    let mut rows = text.lines().filter_map(|line| {
        let (key, v) = line.trim().split_once(" = ")?;
        if key != "\"IOPlatformUUID\"" {
            return None;
        }
        Uuid::parse_str(v.trim_matches('"'))
            .ok()
            .filter(|id| !id.is_nil())
    });
    let id = rows.next().ok_or(Problem::Machine)?;
    if rc != 0 || !err.trim().is_empty() || rows.next().is_some() {
        return Err(Problem::Machine.into());
    }
    Ok(digest(format!("nexbot-site-v1/{id}").as_bytes()))
}

fn validate_runs(data: &Measurement, at: i64, mode: mode::Mode) -> Checked<()> {
    use Route::*;
    let mut seen = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for row in &data.scenarios {
        let reject = |reason| Rejection {
            reason,
            run_id: Some(row.run_id),
        };
        if !current(row.measured_ms, at) {
            return Err(reject(Problem::Expired));
        }
        if row.run_id.is_nil()
            || !ids.insert(row.run_id)
            || !seen.insert(row.route)
            || row.boundaries == 0
            || row.before != row.boundaries
            || row.after != row.boundaries
            || row.failed != 0
            || row.violations != 0
            || !valid_hash(&row.ledger_sha256)
        {
            return Err(reject(Problem::Routes));
        }
    }
    let bootstrap = mode == mode::Mode::Drill
        && data.drills.is_empty()
        && seen.is_empty()
        && data.bootstrap_count == 0;
    if data.bootstrap_count > 1
        || (!bootstrap
            && seen
                != BTreeSet::from([
                    Cut,
                    AutoReturn,
                    Online,
                    Offline,
                    Emergency,
                    LateGrant,
                    ResumeOnline,
                    Timeout,
                ]))
    {
        return Err(Problem::Routes.into());
    }
    if !current(data.isolation_ms, at) || data.flows.iter().any(|r| !current(r.observed_ms, at)) {
        return Err(Problem::Expired.into());
    }
    for drill in &data.drills {
        if !current(drill.completed_ms, at) {
            return Err(Rejection {
                reason: Problem::Expired,
                run_id: Some(drill.id),
            });
        }
    }
    Ok(())
}

fn binding(
    data: &Measurement,
    s: &State,
    host: &str,
    template: &str,
    mode: mode::Mode,
) -> Checked<()> {
    let check = |ok: bool, reason| {
        if ok {
            Ok(())
        } else {
            Err(Rejection {
                reason,
                run_id: data.scenarios.first().map(|r| r.run_id),
            })
        }
    };
    check(data.version == 1, Problem::Config)?;
    check(
        valid_hash(host) && data.host_sha256 == host,
        Problem::Machine,
    )?;
    check(data.release == s.release, Problem::Release)?;
    check(
        valid_hash(template) && data.template_sha256 == template,
        Problem::Fingerprint,
    )?;
    let rehearsal = data
        .pg_system_id
        .parse::<i64>()
        .ok()
        .filter(|id| *id != 0 && id.to_string() == data.pg_system_id);
    let bootstrap =
        mode == mode::Mode::Drill && data.drills.is_empty() && data.scenarios.is_empty();
    if bootstrap {
        check(
            data.isolation_ms >= s.started && data.flows.iter().all(|f| f.observed_ms >= s.started),
            Problem::Expired,
        )?;
    }
    check(
        s.pg_system_id.is_some_and(|id| {
            id != 0 && rehearsal.is_some() && (Some(id) == rehearsal) == bootstrap
        }) && data
            .drills
            .iter()
            .all(|d| Some(d.pg_system_id) == rehearsal),
        Problem::SystemId,
    )?;
    check(
        !data.wid.is_nil()
            && !data.edge.is_nil()
            && data.wid != data.edge
            && if bootstrap {
                data.wid == s.wid && data.edge == s.edge
            } else {
                ![data.wid, data.edge].iter().any(|id| {
                    [s.wid, s.edge].contains(id) || s.expected_accounts().contains_key(id)
                }) && data
                    .drills
                    .iter()
                    .all(|d| d.wid == data.wid && d.edge == data.edge)
            },
        Problem::Workspaces,
    )
}

fn live_pg(site: &Site, s: &State) -> Checked<postgres::DbStatus> {
    postgres::run(async {
        let pool=site.postgres.source.pool().await?;
        let (cluster,oid):(i64,i64)=sqlx::query_as("SELECT system_identifier, d.oid::bigint FROM pg_catalog.pg_control_system(),pg_catalog.pg_database d WHERE d.datname=current_database()")
           .fetch_one(&pool).await.map_err(|_|Failure::Postgres)?;
        if s.pg_system_id!=Some(cluster) || s.database_oid!=Some(oid) {return Err(Failure::Stale)}
        postgres::status(&pool,s).await
    }).map_err(|e|if e==Failure::Stale {Problem::SystemId.into()} else {Problem::Postgres.into()})
}

fn resources(s: &State, h: &Health, pg: &postgres::DbStatus) -> Checked<Vec<ResourceSample>> {
    if h.cut_id != s.cut_id
        || h.epoch != s.epoch()
        || h.traffic != Traffic::Node
        || h.node != Process::Healthy
        || h.gateway == Process::Healthy
        || h.workspace == Process::Healthy
        || h.permit_live
        || h.node_tasks != 0
        || h.node_unknown != 0
        || h.node_outbox != 0
        || pg.queued_tasks != 0
        || pg.unknown != 0
        || pg.outbox != 0
        || pg.writers.len() != 2
    {
        return Err(Problem::Live.into());
    }
    let owners = [
        (1, s.wid, h.primary_writer),
        (2, s.edge, h.public_writer),
        (3, s.wid, h.primary_writer),
        (4, s.wid, h.primary_writer),
        (5, s.wid, h.primary_writer),
        (6, s.wid, h.primary_writer),
    ];
    owners
        .into_iter()
        .map(|(class, wid, writer)| {
            let row = pg
                .writers
                .iter()
                .find(|row| row.0 == wid)
                .ok_or(Problem::Live)?;
            if writer != Traffic::Node
                || row.4
                || row.5
                || !matches!(row.1.as_str(), "HOLD" | "NODE_ACTIVE")
            {
                return Err(Problem::Live.into());
            }
            Ok(ResourceSample {
                class,
                key: digest(format!("{wid}/{class}").as_bytes()),
                node: u32::from(writer == Traffic::Node),
                rust: u32::from(row.5),
                unresolved: h.node_unknown.try_into().map_err(|_| Problem::Live)?,
            })
        })
        .collect()
}

fn checked_backup(dir: &Path, s: &State, site: &Site) -> Checked<u64> {
    let expected = s.before_pg.as_ref().ok_or(Problem::Backup)?;
    if postgres::verify_dump(&dir.join("before")).as_ref() != Ok(expected) {
        return Err(Problem::Backup.into());
    }
    // Validate the exact backup and the independent PG restore. Never
    // create a replacement restore or accept a different restore cluster.
    let (sum, source, restored): (String, i64, i64) =
        files::json(&dir.join("before/restored.json")).map_err(|_| Problem::Backup)?;
    let cluster = &site.postgres.restore;
    if &sum != expected
        || Some(source) != s.pg_system_id
        || source == restored
        || cluster.socket != Path::new(site.mode.targets().base).join("run/drill")
        || cluster.port != site.mode.targets().restore
        || cluster.database != "nex_drill"
        || cluster.role != "nex_restore_admin"
    {
        return Err(Problem::Backup.into());
    }
    postgres::run(async {
        let pool=cluster.pool().await?;
        let good:bool=sqlx::query_scalar("SELECT system_identifier=$1 AND inet_server_addr() IS NULL
            AND to_regclass('control.authority') IS NOT NULL AND to_regclass('app.tasks') IS NOT NULL
            AND NOT EXISTS(SELECT FROM pg_catalog.pg_index WHERE NOT indisvalid)
            FROM pg_catalog.pg_control_system()").bind(restored).fetch_one(&pool).await.map_err(|_|Failure::Restore)?;
        if !good {return Err(Failure::Restore)}
        Ok(())
    }).map_err(|_|Problem::Backup)?;
    files::private(&dir.join("restored"), true).map_err(|_| Problem::Backup)?;
    backup::restore(dir, s, true).map_err(|_| Problem::Backup)?;
    let manifest: Value =
        files::json(&dir.join("backup/manifest.json")).map_err(|_| Problem::Backup)?;
    let count = manifest["entries"]
        .as_object()
        .ok_or(Problem::Backup)?
        .len() as u64;
    if count == 0 || count != s.expected_files {
        return Err(Problem::Backup.into());
    }
    Ok(count)
}

fn validate_reports(
    root: &Path,
    script: &str,
    s: &State,
    data: &Measurement,
    others: &BTreeSet<Uuid>,
) -> Checked<()> {
    for row in &data.drills {
        let bad = || Rejection {
            reason: Problem::Replay,
            run_id: Some(row.id),
        };
        let path = root.join("drills").join(format!("{}.json", row.id));
        if !storage::private(&path, false, Some(0))
            || files::hash(&path).as_ref() != Ok(&row.report_hash)
        {
            return Err(bad());
        }
        let report: DrillReport = files::json(&path).map_err(|_| bad())?;
        report.verify(row, s, script, others).map_err(|_| bad())?;
    }
    Ok(())
}

fn publish(root: &Path) -> Checked<()> {
    let site = Site::load(root).map_err(|_| Problem::Config)?;
    let s = Journal::read(root).map_err(|_| Problem::Generation)?;
    site.bind(&s).map_err(|_| Problem::Generation)?;
    if s.next != Step::Preflight || s.rollback_id.is_some() || s.database_oid.is_none() {
        return Err(Problem::Generation.into());
    }
    let dir = root.join(s.cut_id.to_string());
    if !storage::private(&dir, true, Some(0)) {
        return Err(Problem::Config.into());
    }
    let host = host_id(&Mac(site.mode))?;
    let path = root.join("drills").join("measurements.json");
    if !storage::private(&path, false, Some(0)) {
        return Err(Problem::Missing.into());
    }
    let data: Measurement = files::json(&path).map_err(|_| Problem::Missing)?;
    let ops = files::json(&root.join("operations.json")).map_err(|_| Problem::Config)?;
    let json = files::json(&root.join("site.json")).map_err(|_| Problem::Config)?;
    let template = crate::site::template::sha256(&json, &ops).map_err(|_| Problem::Fingerprint)?;
    binding(&data, &s, &host, &template, site.mode)?;
    validate_runs(&data, now(), site.mode)?;
    ledger::check(root, &data)?;
    let others = s
        .expected_accounts()
        .keys()
        .copied()
        .collect::<BTreeSet<_>>();
    let script = mode::drill_script(&site).map_err(|_| Problem::Fingerprint)?;
    validate_reports(root, &script, &s, &data, &others)?;
    let count = checked_backup(&dir, &s, &site)?;
    if !inspect(root).passed() {
        return Err(Problem::SelfCheck.into());
    }
    let local = Local { root, site: &site };
    let h = local.health(&s).map_err(|_| Problem::Live)?;
    if h.accounted() != others.len() || h.postgres != Process::Healthy {
        return Err(Problem::Live.into());
    }
    let pg = live_pg(&site, &s)?;
    let samples = resources(&s, &h, &pg)?;
    let live = Journal::read(root).map_err(|_| Problem::Generation)?;
    if serde_json::to_value(&live).ok() != serde_json::to_value(&s).ok()
        || Site::load(root).and_then(|cfg| cfg.bind(&s)).is_err()
    {
        return Err(Problem::Generation.into());
    }
    let at = now();
    if !(-5000..=30_000).contains(&at.saturating_sub(h.observed_ms)) {
        return Err(Problem::Live.into());
    }
    validate_runs(&data, at, site.mode)?;
    let mut facts = data.facts.iter().copied().collect::<BTreeSet<_>>();
    if facts.len() != data.facts.len() {
        return Err(Problem::Audit.into());
    }
    facts.extend([
        Fact::SqliteRestored,
        Fact::PgRestored,
        Fact::KeysVerified,
        Fact::ConfigObjectsVerified,
    ]);
    let mut controller = facts.clone();
    controller.extend([
        Fact::NodeOnly,
        Fact::NoTasks,
        Fact::MappingReady,
        Fact::RootKeyMatched,
    ]);
    let audit = Audit {
        backup_hash: s.backup_hash.clone().ok_or(Problem::Backup)?,
        pg_hash: s.before_pg.clone().ok_or(Problem::Backup)?,
        restored_files: count,
        restore_errors: 0,
        flows: data.flows,
        resources: samples,
        active_workers: h.node_tasks.try_into().map_err(|_| Problem::Live)?,
        unconfirmed_starts: h.node_unknown.try_into().map_err(|_| Problem::Live)?,
        isolation: data.isolation,
        isolation_ms: data.isolation_ms,
        drills: data.drills,
        config_digest: s.config_digest.clone().ok_or(Problem::Fingerprint)?,
    };
    let proof = Evidence {
        cut_id: s.cut_id,
        epoch: s.epoch(),
        release: s.release.clone(),
        step: s.next,
        observed_ms: at,
        facts: controller,
        stop: None,
        installed: None,
        restart: None,
        other_accounts: others.clone(),
        report_hash: None,
        report: None,
        audit: Some(audit),
    };
    proof
        .verify_for(&s, &script, &others, site.mode)
        .map_err(|_| Problem::Audit)?;
    let audit = proof.audit.ok_or(Problem::Audit)?;
    let capture = Uuid::new_v4();
    let package = |kind: &str, payload: Value| {
        json!({"version":1,"kind":kind,"capture_id":capture,"cut_id":s.cut_id,
        "wid":s.wid,"edge":s.edge,"epoch":s.epoch(),"host_sha256":host,"release":s.release,
        "config_digest":audit.config_digest,"backup_hash":audit.backup_hash,"pg_hash":audit.pg_hash,
        "pg_system_id":s.pg_system_id.map(|id|id.to_string()),"database_oid":s.database_oid,"observed_ms":at,"payload":payload})
    };
    let drills = package(
        "drills",
        json!({"facts":facts,"restored_files":audit.restored_files,"restore_errors":audit.restore_errors,
        "flows":audit.flows,"isolation":audit.isolation,"isolation_ms":audit.isolation_ms,"drills":audit.drills,"scenarios":data.scenarios}),
    );
    let current = package(
        "resources",
        json!({"resources":audit.resources,"active_workers":audit.active_workers,"unconfirmed_starts":audit.unconfirmed_starts}),
    );
    let dest = dir.join("evidence");
    files::directory(&dest).map_err(|_| Problem::Publication)?;
    if !storage::private(&dest, true, Some(0)) {
        return Err(Problem::Publication.into());
    }
    files::save(&dest.join("drills.json"), &drills).map_err(|_| Problem::Publication)?;
    files::save(&dest.join("resources.json"), &current).map_err(|_| Problem::Publication)?;
    Ok(())
}

pub(in crate::site) fn entry(args: &[OsString]) -> ExitCode {
    let Some(root) = installed_control() else {
        return ExitCode::from(20);
    };
    let nested = matches!(args,[arg] if Path::new(arg)==root);
    let outcome = if !args.is_empty() && !nested {
        Err(Problem::Arguments.into())
    } else if !supported() {
        Err(Problem::Platform.into())
    } else {
        publish(&root)
    };
    let message = match outcome {
        Ok(()) => Answer {
            ok: true,
            reason: None,
            run_id: None,
        },
        Err(e) => Answer {
            ok: false,
            reason: Some(e.reason),
            run_id: e.run_id,
        },
    };
    println!("{}", json!(message));
    if message.ok || nested {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(20)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn sample(s: &State, at: i64) -> Measurement {
        use Route::*;
        Measurement {
            version: 1,
            host_sha256: digest(b"host"),
            release: s.release.clone(),
            template_sha256: digest(b"template"),
            bootstrap_count: 1,
            pg_system_id: "42".into(),
            wid: Uuid::new_v4(),
            edge: Uuid::new_v4(),
            flows: vec![],
            isolation: vec![],
            isolation_ms: at,
            drills: vec![],
            facts: vec![],
            scenarios: [
                Cut,
                AutoReturn,
                Online,
                Offline,
                Emergency,
                LateGrant,
                ResumeOnline,
                Timeout,
            ]
            .into_iter()
            .map(|route| Scenario {
                route,
                run_id: Uuid::new_v4(),
                measured_ms: at,
                before: 4,
                after: 4,
                boundaries: 4,
                failed: 0,
                violations: 0,
                ledger_sha256: digest(b"journal"),
            })
            .collect(),
        }
    }
    #[test]
    fn rejects_stale_rehearsals_mismatched_sites_and_missing_boundaries() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        s.config_digest = Some(digest(b"config"));
        s.pg_system_id = Some(9_007_199_254_740_993);
        let at = now();
        let mut data = sample(&s, at);
        binding(
            &data,
            &s,
            &digest(b"host"),
            &digest(b"template"),
            mode::Mode::Production,
        )
        .unwrap();
        assert_eq!(
            binding(
                &data,
                &s,
                &digest(b"other"),
                &digest(b"template"),
                mode::Mode::Production
            )
            .unwrap_err()
            .reason,
            Problem::Machine
        );
        for (field, problem) in [
            (0, Problem::Release),
            (1, Problem::Fingerprint),
            (2, Problem::SystemId),
        ] {
            let mut wrong = sample(&s, at);
            match field {
                0 => wrong.release = digest(b"new"),
                1 => wrong.template_sha256 = digest(b"new"),
                _ => wrong.pg_system_id = s.pg_system_id.unwrap().to_string(),
            }
            assert_eq!(
                binding(
                    &wrong,
                    &s,
                    &digest(b"host"),
                    &digest(b"template"),
                    mode::Mode::Production
                )
                .unwrap_err()
                .reason,
                problem
            );
        }
        validate_runs(&data, at + WINDOW, mode::Mode::Production).unwrap();
        validate_runs(&data, at - 5000, mode::Mode::Production).unwrap();
        for current in [at + WINDOW + 1, at - 5001] {
            let failure = validate_runs(&data, current, mode::Mode::Production).unwrap_err();
            assert_eq!(failure.reason, Problem::Expired);
            assert_eq!(failure.run_id, Some(data.scenarios[0].run_id));
        }
        data.bootstrap_count = 2;
        assert!(validate_runs(&data, at, mode::Mode::Production).is_err());
        data.bootstrap_count = 1;
        data.scenarios[3].after -= 1;
        assert_eq!(
            validate_runs(&data, at, mode::Mode::Production)
                .unwrap_err()
                .reason,
            Problem::Routes
        );
        data.scenarios.remove(3);
        assert_eq!(
            validate_runs(&data, at, mode::Mode::Production)
                .unwrap_err()
                .reason,
            Problem::Routes
        );
    }

    #[test]
    fn only_drill_can_bootstrap_without_reports_or_matrix() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        s.pg_system_id = Some(123);
        let mut data = sample(&s, now());
        data.scenarios.clear();
        data.bootstrap_count = 0;
        data.pg_system_id = "123".into();
        data.wid = s.wid;
        data.edge = s.edge;
        let check = |mode| binding(&data, &s, &digest(b"host"), &digest(b"template"), mode);
        check(mode::Mode::Drill).unwrap();
        assert!(check(mode::Mode::Production).is_err());
        validate_runs(&data, now(), mode::Mode::Drill).unwrap();
        assert!(validate_runs(&data, now(), mode::Mode::Production).is_err());
        data.isolation_ms = 1;
        assert!(validate_runs(&data, now(), mode::Mode::Drill).is_err());
    }
    #[test]
    fn live_resources_require_current_single_writer_and_no_pending_work() {
        let s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        let mut h = Health {
            cut_id: s.cut_id,
            epoch: s.epoch(),
            observed_ms: now(),
            gateway: Process::Disabled,
            workspace: Process::Disabled,
            node: Process::Healthy,
            postgres: Process::Healthy,
            traffic: Traffic::Node,
            public_writer: Traffic::Node,
            primary_writer: Traffic::Node,
            node_tasks: 0,
            node_outbox: 0,
            node_unknown: 0,
            permit_live: false,
            other_accounts_healthy: 0,
            quarantined_accounts_denied: 0,
            retired_accounts: 0,
        };
        let mut pg = postgres::DbStatus {
            writers: [s.edge, s.wid]
                .into_iter()
                .map(|w| (w, "HOLD".into(), 0, 0, false, false))
                .collect(),
            queued_tasks: 0,
            outbox: 0,
            unknown: 0,
        };
        assert_eq!(resources(&s, &h, &pg).unwrap().len(), 6);
        h.permit_live = true;
        assert!(resources(&s, &h, &pg).is_err());
        h.permit_live = false;
        pg.writers[1].5 = true;
        assert!(resources(&s, &h, &pg).is_err());
        pg.writers[1].5 = false;
        pg.unknown = 1;
        assert!(resources(&s, &h, &pg).is_err());
    }
}
