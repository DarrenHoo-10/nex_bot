use super::*;
use host::{Health, Local, Process, Site, Traffic};
use serde_json::json;
use std::{ffi::OsString, path::PathBuf, process::ExitCode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Init,
    Cut,
    Rollback,
    Status,
    Next,
    Backup,
    RestoreCheck,
    Preserve,
    ExportDrill,
}
use Action::*;

// An attempt id is journaled only after both writers have stopped. Only
// an unverified normal attempt can be replaced by an emergency one.
fn may_escalate(s: &State) -> bool {
    !s.emergency
        && s.pending
        && s.rollback_id.is_some()
        && s.switched
        && s.pg_touched
        && (s.frozen_ms.is_some() != s.pg_offline)
        && s.attempt.is_some()
        && s.candidate.is_none()
        && s.report_hash.is_none()
}

fn guidance_for(
    mode: mode::Mode,
    state: Option<&State>,
    failure: Option<Failure>,
) -> serde_json::Value {
    use Step::*;
    let base = mode.targets().base;
    let command = |verb: &str| format!("{base}/ops/core-switch {verb} --scope first-cut");
    let blocked = matches!(
        failure,
        Some(Failure::Locked | Failure::Journal | Failure::Stale | Failure::Usage)
    );
    let (action, message) = match state {
        None => (
            "status",
            "无法读取交接记录，主区和所有旧账号的可用性待核实。先检查配置、权限和交接记录。",
        ),
        Some(s) if s.allocation_uncertain() && !s.preserved => (
            "preserve",
            "旧 Node 未停。建库结果待核对，恢复数据库后封存本轮目标，不能复用。",
        ),
        Some(_) if blocked => (
            "status",
            "主区和所有旧账号的实际状态待核实。检查命令、交接锁和当前批次，再查看状态。",
        ),
        Some(s) => match s.next {
            Step::Backup | Preflight => (
                "cut",
                "主区和所有旧账号仍由旧 Node 提供服务。修复备份或预检问题后重试。",
            ),
            StopNode if !s.pending => (
                "cut",
                "旧 Node 仍负责全部账号。继续切换将暂停主区和所有旧账号。",
            ),
            StopNode => (
                "cut",
                "正在停止旧 Node，主区和所有旧账号都可能已暂停。继续核对停机。",
            ),
            Snapshot | ImportPublic | AnalyzePublic | ActivatePublic => {
                ("cut", "主区和所有旧账号均已暂停。继续从本轮记录恢复切换。")
            }
            StartPublic => (
                "cut",
                "主区暂停，所有旧账号的入口尚未确认可用。继续核对入口。",
            ),
            ImportPrimary | AnalyzePrimary | ActivatePrimary => (
                "cut",
                "所有旧账号由新入口提供服务，主区暂停。继续处理主区交接。",
            ),
            StartPrimary => (
                "cut",
                "所有旧账号由新入口提供服务，主区已交权，启动结果待核实。重试启动核对，切回须由人决定。",
            ),
            Observe | Archive => (
                "cut",
                "主区和所有旧账号均已启动。继续核验或归档，故障不会自动切回。",
            ),
            StopAll => (
                "rollback",
                "正在停止写入，主区和所有旧账号均不能保证可用。再次执行会重新检查停机和数据库连接。",
            ),
            PrepareCandidate if s.emergency => (
                "rollback",
                "主区和所有旧账号均已暂停。普通重试将重新尝试正常切回，继续应急需再次明确确认。",
            ),
            PrepareCandidate => (
                "rollback",
                "主区和所有旧账号均已暂停。正常重试将重新检查数据库并从快照制作新副本。",
            ),
            StartNode => (
                "rollback",
                "主区和所有旧账号尚未确认恢复。继续核对旧 Node 的启动结果，禁止手动覆盖数据。",
            ),
            Step::Preserve => (
                "rollback",
                "旧 Node 已接管主区和所有旧账号。继续完成本轮切回和封存检查。",
            ),
            Complete if s.rollback_id.is_none() => (
                "status",
                "主区和所有旧账号已交给新入口。健康异常时先核实流量，切回须由人决定。",
            ),
            Complete if s.needs_preservation() => (
                "preserve",
                "旧 Node 已接管主区和所有旧账号。PG 恢复后补做封存。",
            ),
            Complete => (
                "status",
                "旧 Node 已接管主区和所有旧账号。查看状态后，按需准备下一轮。",
            ),
        },
    };
    let emergency = !blocked
        && state.is_some_and(|s| {
            may_escalate(s)
                || s.emergency && matches!(s.next, StopAll | PrepareCandidate | StartNode)
        });
    let mut help = json!({"next_command":command(action),"availability":message,
        "emergency_command":emergency.then(||format!("{} --confirm-emergency",command("rollback")))});
    if state
        .is_some_and(|s| s.next == Complete && s.rollback_id.is_some() && !s.needs_preservation())
    {
        help["next_cut_command"] = json!(command("next"));
    }
    if emergency {
        help["emergency_effect"] = json!(
            "仅在确认后使用。主账号全部登录和设备凭据将失效，主账号和共享飞书的对外通道将关闭。"
        );
    }
    if matches!(failure, Some(Failure::Permission | Failure::InvalidConfig)) {
        help["before_retry"] = json!("先修复权限或配置，再运行下一条命令。");
    }
    if failure == Some(Failure::Desktop) {
        help["before_retry"] = json!("请先登录桌面，再运行下一条命令。");
    }
    if let Some(Failure::AccountDirectory {
        wid,
        key_prefix,
        unresolved,
    }) = failure
    {
        let key = String::from(key_prefix);
        help["before_retry"] = if unresolved {
            json!(format!("请先核清工作区 {wid}（目录 {key}）的注销结果。"))
        } else {
            json!(format!(
                "请核对工作区 {wid}（目录 {key}）的归属、双库和权限。"
            ))
        };
    }
    if let Some(Failure::Account(id)) = failure {
        help["before_retry"] = json!(format!("请核对工作区 {id} 的目录、双库权限和账号归属。"));
    }
    help
}
fn recovery_help(
    mode: mode::Mode,
    root: &std::path::Path,
    s: &State,
    error: Option<Failure>,
) -> serde_json::Value {
    let mut help = guidance_for(mode, Some(s), error);
    if s.next == Step::StartNode && s.switched && s.pending {
        let marker = root
            .join(s.cut_id.to_string())
            .join(format!("armed-{}.json", s.epoch()));
        if matches!(marker.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
            && !matches!(
                error,
                Some(Failure::Locked | Failure::Journal | Failure::Usage)
            )
        {
            let mut previous = s.clone();
            previous.next = Step::PrepareCandidate;
            previous.candidate = None;
            previous.report_hash = None;
            let retry = guidance_for(mode, Some(&previous), None);
            help["emergency_command"] = retry["emergency_command"].clone();
            help["emergency_effect"] = retry["emergency_effect"].clone();
        } else {
            help["emergency_command"] = serde_json::Value::Null;
        }
    }
    help
}
pub(super) fn request_return(j: &mut Journal, s: &mut State, emergency: bool) -> Result<()> {
    // Before the first launch, no Node write is possible. Re-enter A even
    // when the candidate hash is good: an OS/preflight failure also needs a
    // fresh stop proof and a new, independently constructed candidate.
    if s.next == Step::StartNode {
        let dir = j.root().join(s.cut_id.to_string());
        let armed = dir.join(format!("armed-{}.json", s.epoch()));
        if !files::armed(&armed)? {
            let rebuild = s.pending
                || s.switched && {
                    let candidate = s.candidate_dir(&dir)?;
                    (s.emergency && !emergency)
                        || (!s.emergency
                            && !s.pg_offline
                            && !s.supplement.as_ref().is_some_and(|export| export.frozen))
                        || !return_check::Candidate::measure(&candidate)
                            .is_ok_and(|c| s.candidate.as_ref() == Some(&c))
                        || !return_check::reports_hash(&candidate)
                            .is_ok_and(|hash| s.report_hash.as_ref() == Some(&hash))
                };
            if rebuild {
                s.pending = true;
                s.next = if s.switched {
                    Step::PrepareCandidate
                } else {
                    Step::StopAll
                };
                s.candidate = None;
                s.report_hash = None;
                s.returned_accounts = None;
            }
        }
    }
    if emergency && !s.emergency && !may_escalate(s) {
        return Err(Failure::Usage);
    }
    // Confirmation is for this invocation. A normal retry after a failed
    // emergency attempt must reload a fresh export if PG has recovered.
    // Never reinterpret an already installed or armed candidate.
    if matches!(s.next, Step::StopAll | Step::PrepareCandidate) {
        s.emergency = emergency;
    }
    rollback(j, s)
}

fn invoke(action: Action, args: &[OsString]) -> ExitCode {
    match command(action, args) {
        Ok(code) => ExitCode::from(code),
        Err(reason) => {
            let state = args.get(3).and_then(|p| Journal::read(Path::new(p)).ok());
            let reason = state.as_ref().map_or(reason, |s| reason.with_roster(s));
            let guidance = args
                .get(3)
                .and_then(|p| Site::load(Path::new(p)).ok())
                .map(|site| guidance_for(site.mode, state.as_ref(), Some(reason)));
            eprintln!(
                "{}",
                json!({"error":reason,"traffic":"unknown","guidance":guidance,"exit":20,
                    "phase":state.as_ref().map(|s|s.phase),"recorded_route":state.as_ref().map(State::traffic)})
            );
            ExitCode::from(20)
        }
    }
}
pub const COMMANDS: &[crate::Command] = &[
    crate::Command {
        name: "switch-init",
        run: |args| invoke(Init, args),
    },
    crate::Command {
        name: "switch-cut",
        run: |args| invoke(Cut, args),
    },
    crate::Command {
        name: "switch-rollback",
        run: |args| invoke(Rollback, args),
    },
    crate::Command {
        name: "switch-status",
        run: |args| invoke(Status, args),
    },
    crate::Command {
        name: "switch-next",
        run: |args| invoke(Next, args),
    },
    crate::Command {
        name: "switch-backup",
        run: |args| invoke(Backup, args),
    },
    crate::Command {
        name: "switch-restore-check",
        run: |args| invoke(RestoreCheck, args),
    },
    crate::Command {
        name: "switch-preserve",
        run: |args| invoke(Preserve, args),
    },
    crate::Command {
        name: "switch-export-drill",
        run: |args| invoke(ExportDrill, args),
    },
];

fn status(host: &Local<'_>, s: &State) -> Option<Health> {
    let daily = host.root.join(s.cut_id.to_string()).join("daily");
    let latest=files::json::<Uuid>(&daily.join("latest.json")).ok().and_then(|id|{
        let path=daily.join(id.to_string());
        files::json::<State>(&path.join("point.json")).ok().filter(|p|p.cut_id==s.cut_id).map(|p|
            json!({"time_ms":p.backup_ms,"verified_ms":files::json::<i64>(&path.join("verified.json")).ok()}))
    });
    let capacity=backup::space(host.root).ok().map(|(total,free)|json!({
        "total_bytes":total,"free_bytes":free,"admit":host.site.inventory.budget.check(total,free).is_ok()
    }));
    // Never probe the previous cut or the template. If disk publication is
    // behind the journal, only use the in-memory binding for the PG read.
    let (processes, health_error, db, pg_error) = if s.database_oid.is_some() {
        let health = host.health(s);
        let (db, pg_error) = match postgres::run(async {
            let pool = host.site.postgres.source.pool().await?;
            target::verify(&pool, s).await?;
            postgres::status(&pool, s).await
        }) {
            Ok(view) => (Some(view), None),
            Err(err) => (None, Some(err)),
        };
        let why = health.as_ref().err().copied();
        (health.ok(), why, db, pg_error)
    } else {
        (None, None, None, None)
    };
    let traffic = processes.as_ref().map_or(Traffic::Unknown, |h| h.traffic);
    println!(
        "{}",
        json!({"guidance":recovery_help(host.site.mode,host.root,s,None),"cleaner_logs":crate::site::diagnostics::paths(host.root,s.cut_id),"cut_id":s.cut_id,"epoch":s.epoch(),"phase":s.phase,"next_step":s.next,"pending":s.pending,
        "recorded_route":s.traffic(),"launchd_pg_n_g_w":mac::jobs(host.site.mode),"traffic":traffic,"processes":processes,"health_error":health_error,"pg":db,"pg_error":pg_error,
        "disk":capacity,"daily":latest,"backup_ms":s.backup_ms,"emergency":s.emergency,
        "abandoned_before_stop":s.abandoned_before_stop(),"rollback_window_ms":s.rollback_ms.filter(|_|!s.abandoned_before_stop()).map(|t|s.returned_ms.unwrap_or_else(now).saturating_sub(t)),"pg_preservation_pending":s.needs_preservation(),"database_attempted":s.database_attempted,"target_database":(s.database_attempted || s.database_oid.is_some()).then(||target::name(s.cut_id)), "database_oid":s.database_oid,"accounts":s.account_summary(),"log_issues":s.log_issues,"warnings":return_check::warnings(&s.log_issues),
        "public_analysis":s.public_analysis,"primary_analysis":s.primary_analysis,
        "attempt_log":crate::site::diagnostics::current_log(host.root,s.attempt),
        "primary_window_ms":s.stopped_ms.map(|t|s.work_live_ms.or(s.returned_ms).unwrap_or_else(now).saturating_sub(t)),
        "public_window_ms":s.stopped_ms.map(|t|s.public_live_ms.or(s.returned_ms).unwrap_or_else(now).saturating_sub(t))})
    );
    processes
}
fn accepted(h: &Health, returning: bool, accounts: usize) -> bool {
    let target = if returning {
        Traffic::Node
    } else {
        Traffic::Gateway
    };
    h.traffic == target
        && h.primary_writer == target
        && h.public_writer == target
        && h.node == Process::Healthy
        && h.accounted() == accounts
        && if returning {
            !h.permit_live
                && [h.workspace, h.gateway]
                    .iter()
                    .all(|p| matches!(p, Process::Disabled | Process::Stopped))
        } else {
            h.permit_live
                && h.gateway == Process::Healthy
                && h.workspace == Process::Healthy
                && h.postgres == Process::Healthy
        }
}
fn abandon(j: &mut Journal, s: &mut State) -> Result<()> {
    if s.rollback_id.is_some()
        || s.switched
        || s.pg_touched
        || !matches!(s.next, Step::Backup | Step::Preflight)
    {
        return Err(Failure::Stale);
    }
    let mut rejected = s.clone();
    rejected.begin_return();
    rejected.next = if s.allocation_uncertain() {
        Step::Complete
    } else {
        Step::Preserve
    };
    rejected.phase = Phase::NodeActive;
    rejected.returned_ms = None; // No StartNode happened. Do not invent a takeover time.
    j.append(&rejected)?;
    *s = rejected;
    Ok(())
}

pub(crate) fn run_init(root: &Path, site: &Site) -> Result<State> {
    let mut state = State::new(
        site.wid,
        site.edge,
        site.release.clone(),
        site.initial_epoch,
    )?;
    state.config_digest = Some(site.fingerprint()?);
    let journal = Journal::init(root, &state)?;
    journal.state()
}

pub(crate) fn next_cut(
    root: &Path,
    site: &Site,
    journal: &mut Journal,
    current: &State,
    health: impl FnOnce() -> Result<Health>,
) -> Result<State> {
    if current.rollback_id.is_none()
        || current.phase != Phase::NodeActive
        || current.exit() != 0
        || current.needs_preservation()
        || !current.allocation_uncertain()
            && !current.abandoned_before_stop()
            && !accepted(&health()?, true, current.expected_accounts().len())
    {
        return Err(Failure::Stale);
    }
    let epoch = current.epoch().checked_add(1).ok_or(Failure::Stale)?;
    let mut next = State::new(site.wid, site.edge, site.release.clone(), epoch)?;
    next.config_digest = Some(site.fingerprint()?);
    journal.append(&next)?;
    #[cfg(unix)]
    crate::site::return_gate::cleanup(root, site, &next)?;
    target::synchronize(root, site, &next)?;
    Ok(next)
}

fn command(action: Action, args: &[OsString]) -> Result<u8> {
    let [scope, value, flag, path, extra @ ..] = args else {
        return Err(Failure::Usage);
    };
    if scope != "--scope"
        || value != "first-cut"
        || flag != "--root"
        || extra.len()
            != match action {
                ExportDrill => 1,
                Rollback if extra.first().is_some_and(|v| v == "--confirm-emergency") => 1,
                _ => 0,
            }
    {
        return Err(Failure::Usage);
    }
    let root = PathBuf::from(path);
    let site = Site::load(&root)?;

    if action == Init {
        let state = run_init(&root, &site)?;
        println!(
            "{}",
            json!({"cut_id":state.cut_id,"epoch":state.epoch(),"next":state.next,"guidance":guidance_for(site.mode,Some(&state),None)})
        );
        return Ok(0);
    }
    if matches!(action, Status | ExportDrill) {
        let s = Journal::read(&root)?;
        let site = target::effective(&site, &s)?;
        let host = Local {
            root: &root,
            site: &site,
        };
        if action == ExportDrill {
            if site.mode != mode::Mode::Drill {
                return Err(Failure::Drill);
            }
            let out = PathBuf::from(&extra[0]);
            if !out.is_absolute() {
                return Err(Failure::Usage);
            }
            let accounts: BTreeSet<Uuid> = s.preflight_accounts().keys().copied().collect();
            let report = DrillReport::export(
                &root,
                &site.release,
                &site.supervisor_sha256,
                &accounts,
                site.wid,
                site.edge,
                &site.fingerprint()?,
            )?;
            files::save(&out, &report)?;
            println!(
                "{}",
                json!({
                    "id": report.id,
                    "offline": report.offline,
                    "result": report.result,
                    "report_hash": files::hash(&out)?,
                    "journal_tip": report.journal_tip,
                    "completed_ms": report.completed_ms
                })
            );
            return Ok(0);
        }
        let _ = status(&host, &s);
        return Ok(0);
    }
    if action == Cut {
        let s = Journal::read(&root)?;
        if s.next == Step::Complete && s.rollback_id.is_none() {
            let site = target::effective(&site, &s)?;
            let host = Local {
                root: &root,
                site: &site,
            };
            return Ok(
                if status(&host, &s)
                    .is_some_and(|h| accepted(&h, false, s.expected_accounts().len()))
                {
                    0
                } else {
                    20
                },
            );
        }
    }
    let (mut journal, mut s) = Journal::resume(&root)?;
    #[cfg(unix)]
    crate::site::return_gate::cleanup(&root, &site, &s)?;
    let site = target::synchronize(&root, &site, &s)?;
    let mut host = Local {
        root: &root,
        site: &site,
    };
    if s.allocation_uncertain() {
        if s.rollback_id.is_none() {
            abandon(&mut journal, &mut s)?;
        }
        if action == Rollback {
            println!(
                "{}",
                json!({"cut_id":s.cut_id,"pg_preservation_pending":s.needs_preservation(),"guidance":guidance_for(site.mode,Some(&s),None)})
            );
            return Ok(if s.preserved { 0 } else { 20 });
        }
        if !matches!(action, Next | Preserve) {
            return Err(Failure::Stale);
        }
    }
    let prepared;
    if matches!(action, Cut | Backup)
        && s.next == Step::Backup
        && !s.pending
        && s.rollback_id.is_none()
    {
        host.reconcile_jobs(&s)?;
        prepared = match target::prepare(&root, &site, &mut journal, &mut s) {
            Ok(bound) => bound,
            Err(reason) => {
                // Before CREATE, leave this cut available for retry. After
                // intent, only preserve can resolve a missing receipt.
                if s.allocation_uncertain() && reason != Failure::Journal {
                    abandon(&mut journal, &mut s)?;
                }
                return Err(reason);
            }
        };
        host.site = &prepared;
    }
    if action == Cut && s.rollback_id.is_none() && s.database_oid.is_none() {
        return Err(Failure::Stale);
    }
    match action {
        Init | Status | ExportDrill => return Err(Failure::Usage),
        Next => {
            s = next_cut(&root, &site, &mut journal, &s, || host.health(&s))?;
            println!(
                "{}",
                json!({"cut_id":s.cut_id,"epoch":s.epoch(),"next":s.next,"guidance":guidance_for(site.mode,Some(&s),None)})
            );
            return Ok(0);
        }
        Backup | RestoreCheck => {
            let path = files::generation(&root, &s)?;
            let location = path.join("daily");
            files::directory(&location)?;
            let mut check = s.clone();
            let (total, free) = host.capacity()?;
            site.inventory.budget.check(total, free)?;
            let current = location.join("latest.json");
            let point = if action == Backup {
                Uuid::new_v4()
            } else {
                files::json(&current)?
            };
            let dir = location.join(point.to_string());
            if action == Backup {
                let stage = files::Temporary::dir(&location)?;
                check.backup_hash = Some(
                    site.inventory
                        .for_accounts(&crate::site::live_accounts(&root, host.site, &s)?)?
                        .snapshot(stage.path(), &s, "backup")?,
                );
                check.pg_backup = Some(host.site.postgres.dump(stage.path(), "postgres")?);
                check.backup_ms = Some(now());
                files::save(&stage.path().join("point.json"), &check)?;
                std::fs::rename(stage.path(), &dir).map_err(|_| Failure::Disk)?;
                files::sync_dir(&location)?;
                files::save(&current, &point)?;
            } else {
                check = files::json(&dir.join("point.json"))?;
                if check.cut_id != s.cut_id
                    || check.pg_backup != Some(postgres::verify_dump(&dir.join("postgres"))?)
                {
                    return Err(Failure::Restore);
                }
                backup::restore(&dir, &check, true)?;
                site.postgres.drill(&dir.join("postgres"))?;
                files::save(&dir.join("verified.json"), &now())?;
            }
            println!(
                "{}",
                json!({"point":point,"backup_ms":check.backup_ms,"restored":action==RestoreCheck,"guidance":guidance_for(site.mode,Some(&s),None)})
            );
            return Ok(0);
        }
        Preserve => {
            if s.rollback_id.is_none()
                || (!s.switched && s.database_oid.is_none() && !s.database_attempted)
                || s.pending
                || s.next != Step::Complete
                || !s.allocation_uncertain()
                    && !s.abandoned_before_stop()
                    && !accepted(&host.health(&s)?, true, s.expected_accounts().len())
            {
                return Err(Failure::Stale);
            }
            if !s.preserved {
                if s.switched {
                    let (total, free) = host.capacity()?;
                    site.inventory.budget.check(total, free)?;
                }
                if s.pg_touched && s.pg_offline && !target::retained(host.site, &s)? {
                    host.switch_pg(&s, postgres::Change::Freeze)?;
                }
                host.retire_target(&s)?;
                if s.switched {
                    host.pg_backup(&files::generation(&root, &s)?, "returned", false)?;
                }
                s.preserved = true;
                journal.append(&s)?;
            }
            println!(
                "{}",
                json!({"cut_id":s.cut_id,"phase":s.phase,"preserved":s.preserved,"exit":s.exit(),"guidance":guidance_for(site.mode,Some(&s),None)})
            );
            return Ok(s.exit());
        }
        Rollback => request_return(&mut journal, &mut s, !extra.is_empty())?,
        Cut if s.rollback_id.is_some() => return Err(Failure::Stale),
        Cut => (),
    }
    let inventory = if s.next == Step::Backup {
        site.inventory
            .for_accounts(&crate::site::live_accounts(&root, host.site, &s)?)?
    } else {
        site.inventory.for_accounts(&s.accounts)?
    };
    let mut driver = Engine {
        platform: &mut host,
        root: &root,
        protection: &site.protection,
        inventory: &inventory,
        supervisor_sha256: &mode::drill_script(&site)?,
        public_timeout_ms: site.public_timeout_ms,
    };
    let result = drive(&mut journal, &mut s, &mut driver).map_err(|e| e.with_roster(&s));
    if result.is_err_and(|err| !matches!(err, Failure::Locked | Failure::Stale | Failure::Journal))
        && matches!(s.next, Step::Backup | Step::Preflight)
        && s.database_oid.is_some()
        && s.rollback_id.is_none()
    {
        // Nothing on Node was stopped. Close this cut without triggering a
        // handback or attempting to import into the rejected database again.
        abandon(&mut journal, &mut s)?;
        drive(&mut journal, &mut s, &mut driver)?;
    }
    let observed = driver.platform.health(&s);
    let health_error = observed.as_ref().err().copied();
    let health = observed.ok();
    if may_escalate(&s) && result.is_err() {
        eprintln!(
            "候选副本未通过整理和核对，旧端未启动。等待 PG 恢复后重试，或在核实停机后明确选择 --confirm-emergency 使主账号全部登录和设备凭据失效，关闭主账号及共享飞书外部通道。"
        );
    }
    if s.pg_offline
        && let Some(export) = &s.supplement
    {
        eprintln!(
            "PG 离线，请人工核对这段时间内的解绑（Unix 毫秒） {} 至 {}",
            export.captured_ms,
            s.returned_ms.unwrap_or_else(now)
        );
    }
    let verified = health
        .as_ref()
        .is_some_and(|h| accepted(h, s.rollback_id.is_some(), s.expected_accounts().len()));
    let code = if !verified || s.next != Step::Complete {
        20
    } else if result.is_err() {
        30
    } else {
        s.exit()
    };
    println!(
        "{}",
        json!({"cut_id":s.cut_id,"epoch":s.epoch(),"phase":s.phase,"traffic":health.map(|h|h.traffic),
        "public_analysis":s.public_analysis,"primary_analysis":s.primary_analysis,
        "attempt_log":crate::site::diagnostics::current_log(&root,s.attempt),
        "recorded_route":s.traffic(),"error":result.err().or(health_error),"next_step":s.next,
        "pg_preservation_pending":s.needs_preservation(),"database_attempted":s.database_attempted,"target_database":(s.database_attempted || s.database_oid.is_some()).then(||target::name(s.cut_id)), "database_oid":s.database_oid,"accounts":s.account_summary(),"log_issues":s.log_issues,"warnings":return_check::warnings(&s.log_issues),
        "guidance":recovery_help(host.site.mode,&root,&s,result.err().or(health_error)),"cleaner_logs":crate::site::diagnostics::paths(&root,s.cut_id),"exit":code})
    );
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn guidance(state: Option<&State>, failure: Option<Failure>) -> serde_json::Value {
        guidance_for(mode::Mode::Production, state, failure)
    }
    #[test]
    fn drill_guidance_does_not_offer_a_production_command() {
        let message = guidance_for(mode::Mode::Drill, None, None);
        assert_eq!(
            message["next_command"],
            "/Users/Shared/nexbot-drill/ops/core-switch status --scope first-cut"
        );
        assert!(!message.to_string().contains(mode::PRODUCTION));
    }
    #[test]
    fn prompts_include_executable_commands_for_all_pauses() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 7).unwrap();
        let expect = |state: &State, command: &str| {
            let help = guidance(Some(state), None);
            assert!(
                help["next_command"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("core-switch {command} --scope first-cut"))
            );
            let message = help["availability"].as_str().unwrap();
            assert!(
                message.contains("主区") && message.contains("所有旧账号"),
                "{:?} {message}",
                state.next
            );
        };
        while s.next != Step::Complete {
            expect(&s, "cut");
            s.next = s.next.successor();
        }
        expect(&s, "status");
        s.switched = true;
        s.begin_return();
        while s.next != Step::Complete {
            expect(&s, "rollback");
            s.next = s.next.successor();
        }
        expect(&s, "preserve");
        s.preserved = true;
        expect(&s, "status");
        assert!(
            guidance(Some(&s), None)["next_cut_command"]
                .as_str()
                .unwrap()
                .contains(" next ")
        );
    }

    #[test]
    fn candidate_guidance_requires_stop_proof_and_an_unverified_attempt() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        s.switched = true;
        s.begin_return();
        s.next = Step::PrepareCandidate;
        s.intent();
        assert!(guidance(Some(&s), None)["emergency_command"].is_null());
        s.frozen_ms = Some(now());
        let help = guidance(Some(&s), Some(Failure::Permission));
        assert_eq!(
            help["next_command"],
            "/Users/Shared/nexbot-local/ops/core-switch rollback --scope first-cut"
        );
        assert_eq!(
            help["emergency_command"],
            "/Users/Shared/nexbot-local/ops/core-switch rollback --scope first-cut --confirm-emergency"
        );
        assert!(
            help["emergency_effect"]
                .as_str()
                .unwrap()
                .contains("设备凭据")
        );
        assert!(guidance(Some(&s), Some(Failure::Locked))["emergency_command"].is_null());
        s.emergency = true;
        assert!(guidance(Some(&s), None)["emergency_command"].is_string());
        s.emergency = false;
        s.report_hash = Some(digest(b"verified"));
        assert!(guidance(Some(&s), None)["emergency_command"].is_null());
    }

    #[test]
    fn failed_preflight_requires_retention_before_the_next_cut() {
        let dir = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        s.next = Step::Preflight;
        s.set_prepared(Accounts::new()).unwrap();
        s.database_oid = Some(71);
        s.intent();
        let mut j = Journal::init(dir.path(), &s).unwrap();
        abandon(&mut j, &mut s).unwrap();
        assert_eq!(s.next, Step::Preserve);
        assert!(s.needs_preservation() && !s.pg_touched && !s.switched);
        assert!(s.abandoned_before_stop());
        let mut taken = s.clone();
        taken.returned_ms = Some(now());
        assert!(!taken.abandoned_before_stop());
        taken.returned_ms = None;
        taken.stopped_ms = Some(now());
        assert!(!taken.abandoned_before_stop());
        assert_eq!(Journal::read(dir.path()).unwrap().database_oid, Some(71));
        s.next = Step::Complete;
        assert!(
            guidance(Some(&s), None)["next_command"]
                .as_str()
                .unwrap()
                .contains(" preserve ")
        );
        s.preserved = true;
        assert!(
            guidance(Some(&s), None)["next_cut_command"]
                .as_str()
                .unwrap()
                .contains(" next ")
        );
    }

    #[test]
    fn missing_allocation_receipt_requires_preservation_before_next() {
        let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        let mut j = Journal::init(tmp.path(), &s).unwrap();
        let mut ready = s.clone();
        ready.set_prepared(Accounts::new()).unwrap();
        assert_eq!(
            target::record_allocation(&mut j, &mut s, &ready, 0),
            Err(Failure::Stale)
        );
        assert!(!Journal::read(tmp.path()).unwrap().database_attempted);
        target::record_allocation(&mut j, &mut s, &ready, 123).unwrap();
        drop(j);
        let (mut j, mut s) = Journal::resume(tmp.path()).unwrap();
        assert!(s.allocation_uncertain() && s.needs_preservation());
        assert!(
            guidance(Some(&s), None)["next_command"]
                .as_str()
                .unwrap()
                .contains(" preserve ")
        );
        assert_eq!(
            target::record_allocation(&mut j, &mut s, &ready, 123),
            Err(Failure::Stale)
        );
        abandon(&mut j, &mut s).unwrap();
        assert_eq!(s.next, Step::Complete);
        assert!(s.needs_preservation() && !s.preserved && s.rollback_id.is_some());
        let mut confirmed = s.clone();
        confirmed.preserved = true;
        j.append(&confirmed).unwrap();
        assert!(!Journal::read(tmp.path()).unwrap().needs_preservation());
    }

    #[test]
    fn unarmed_start_failure_reenters_stop_even_if_candidate_was_valid() {
        for (switched, emergency) in [(false, false), (true, false), (true, true)] {
            let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
            let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"r"), 1).unwrap();
            s.switched = switched;
            s.begin_return();
            s.next = Step::StartNode;
            s.pending = true;
            s.frozen_ms = Some(now());
            if switched {
                s.attempt = Some(Uuid::new_v4());
                s.report_hash = Some(digest(b"verified"));
            }
            let mut j = Journal::init(tmp.path(), &s).unwrap();
            request_return(&mut j, &mut s, emergency).unwrap();
            assert_eq!(s.next, Step::StopAll);
            assert!(!s.pending && s.attempt.is_none() && s.frozen_ms.is_none());
            assert_eq!(s.emergency, emergency);
        }
    }

    fn sample_site(root: &Path) -> Site {
        let cluster = postgres::Cluster {
            socket: root.join("pg"),
            port: 5432,
            database: "nex_core".into(),
            role: "nex_switch".into(),
        };
        Site {
            mode: mode::Mode::Production,
            wid: Uuid::new_v4(),
            edge: Uuid::new_v4(),
            release: digest(b"release-v1"),
            initial_epoch: 1,
            supervisor: root.join("supervisor"),
            supervisor_sha256: digest(b"supervisor"),
            operations_sha256: digest(b"operations"),
            protection: ProtectionDirs {
                edge: ProtectionDir {
                    dir: root.join("prot-edge"),
                    user: "nex_edge".into(),
                },
                workspace: ProtectionDir {
                    dir: root.join("prot-work"),
                    user: "nex_workspace".into(),
                },
            },
            inventory: backup::Inventory {
                main: root.join("core.db"),
                runtime: root.join("runtime.db"),
                forget_journal: root.join("forget-journal.json"),
                accounts: Default::default(),
                databases: Default::default(),
                files: Default::default(),
                budget: backup::Budget {
                    pg: 1,
                    wal: 1,
                    staging: 1,
                    backups: 1,
                    restore: 1,
                    growth: 1,
                },
            },
            postgres: postgres::Pg {
                bin: root.join("pg-bin"),
                source: cluster.clone(),
                restore: cluster,
                backup_role: "nex_backup".into(),
            },
            public_timeout_ms: 10_000,
            return_timeout_ms: 60_000,
        }
    }

    fn check_status(root: &Path, site: &Site) -> State {
        let s = Journal::read(root).unwrap();
        let effective = target::effective(site, &s).unwrap();
        let host = Local {
            root,
            site: &effective,
        };
        assert!(status(&host, &s).is_none());
        s
    }

    #[test]
    fn init_recovers_after_crash_before_first_row_and_status_succeeds() {
        let base = std::env::temp_dir();
        // Case A: crashed after creating switch.lock and handoff.db with 0 rows in changes.
        let tmp = files::Temporary::dir(&base).unwrap();
        let site = sample_site(tmp.path());
        drop(files::create(&tmp.path().join("switch.lock")).unwrap());
        let db_path = tmp.path().join("handoff.db");
        drop(files::create(&db_path).unwrap());
        rusqlite::Connection::open(&db_path)
            .unwrap()
            .execute_batch("CREATE TABLE changes(n INTEGER PRIMARY KEY,body TEXT NOT NULL,checksum TEXT NOT NULL UNIQUE) STRICT;")
            .unwrap();
        assert_eq!(Journal::read(tmp.path()).err(), Some(Failure::Journal));
        assert_eq!(Journal::resume(tmp.path()).err(), Some(Failure::Journal));

        let initialized = run_init(tmp.path(), &site).unwrap();
        let observed = check_status(tmp.path(), &site);
        assert_eq!(observed.cut_id, initialized.cut_id);
        assert_eq!(observed.next, Step::Backup);

        // Case B: crashed right after creating switch.lock (before handoff.db) or 0-byte handoff.db.
        for with_empty_db in [false, true] {
            let dir = files::Temporary::dir(&base).unwrap();
            let site = sample_site(dir.path());
            drop(files::create(&dir.path().join("switch.lock")).unwrap());
            if with_empty_db {
                drop(files::create(&dir.path().join("handoff.db")).unwrap());
            }
            let initialized = run_init(dir.path(), &site).unwrap();
            let observed = check_status(dir.path(), &site);
            assert_eq!(observed.cut_id, initialized.cut_id);
        }

        // Foreign SQLite tables at handoff.db must still be rejected.
        let foreign = files::Temporary::dir(&base).unwrap();
        let site = sample_site(foreign.path());
        drop(files::create(&foreign.path().join("switch.lock")).unwrap());
        let foreign_db = foreign.path().join("handoff.db");
        drop(files::create(&foreign_db).unwrap());
        rusqlite::Connection::open(&foreign_db)
            .unwrap()
            .execute_batch("CREATE TABLE unrelated(id INTEGER PRIMARY KEY);")
            .unwrap();
        assert_eq!(
            run_init(foreign.path(), &site).err(),
            Some(Failure::Journal)
        );
    }

    #[test]
    fn init_reenters_after_crash_after_first_row_preserves_record_and_rejects_changes() {
        let base = std::env::temp_dir();
        let tmp = files::Temporary::dir(&base).unwrap();
        let site = sample_site(tmp.path());

        let first = run_init(tmp.path(), &site).unwrap();
        let (_, tip_before, chain_before) = Journal::export_chain(tmp.path()).unwrap();
        assert_eq!(chain_before.len(), 1);

        // Re-running init with the exact same config succeeds, keeps row 1 intact, and status works.
        let retried = run_init(tmp.path(), &site).unwrap();
        assert_eq!(retried.cut_id, first.cut_id);
        let (_, tip_after, chain_after) = Journal::export_chain(tmp.path()).unwrap();
        assert_eq!(tip_after, tip_before);
        assert_eq!(chain_after, chain_before);
        let observed = check_status(tmp.path(), &site);
        assert_eq!(observed.cut_id, first.cut_id);

        // Different configuration must be rejected without modifying the existing record.
        let mut changed = site.clone();
        changed.release = digest(b"release-v2");
        assert_eq!(run_init(tmp.path(), &changed).err(), Some(Failure::Stale));
        let mut changed_epoch = site.clone();
        changed_epoch.initial_epoch = 2;
        assert_eq!(
            run_init(tmp.path(), &changed_epoch).err(),
            Some(Failure::Stale)
        );
        assert_eq!(Journal::export_chain(tmp.path()).unwrap().2, chain_before);

        // Active switch.lock still blocks concurrent init; once handoff progresses past row 1,
        // init is rejected and never truncates history.
        let (mut j, mut progressed) = Journal::resume(tmp.path()).unwrap();
        assert_eq!(run_init(tmp.path(), &site).err(), Some(Failure::Locked));
        progressed.next = Step::Preflight;
        j.append(&progressed).unwrap();
        drop(j);
        assert_eq!(run_init(tmp.path(), &site).err(), Some(Failure::Stale));
        assert_eq!(Journal::export_chain(tmp.path()).unwrap().2.len(), 2);
    }
}
