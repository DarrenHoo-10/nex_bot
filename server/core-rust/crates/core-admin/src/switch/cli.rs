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

fn guidance(state: Option<&State>, failure: Option<Failure>) -> serde_json::Value {
    let prefix = "/Users/Shared/nexbot-local/ops/core-switch";
    let (action, message) = match state {
        _ if matches!(
            failure,
            Some(Failure::Locked | Failure::Journal | Failure::InvalidConfig | Failure::Permission)
        ) =>
        {
            (
                "status",
                "当前服务状态未确认。先检查交接锁、配置和权限，再核对实际流量。",
            )
        }
        None => ("status", "无法读取交接记录。所有账号的实际可用性待核实。"),
        Some(s) if s.next == Step::Complete && s.rollback_id.is_none() => (
            "status",
            "两区已交权给 Rust。若健康检查异常，请核对实际流量，是否切回由人决定。",
        ),
        Some(s) if s.next == Step::Complete && s.switched && !s.preserved => (
            "preserve",
            "旧 Node 已接管主区和旧账号。PG 恢复后补做封存。",
        ),
        Some(s) if s.next == Step::Complete => (
            "next",
            "旧 Node 已接管主区和旧账号。仅在准备下一轮时运行此命令。",
        ),
        Some(s)
            if s.rollback_id.is_some() && matches!(s.next, Step::StartNode | Step::Preserve) =>
        {
            (
                "rollback",
                "旧 Node 接管结果待核实。继续核对启动和端口，禁止手动覆盖数据。",
            )
        }
        Some(s) if s.rollback_id.is_some() => (
            "rollback",
            "两区正在切回，均不能保证可用。消除停机或副本问题后重试。",
        ),
        Some(s) if matches!(s.next, Step::Backup | Step::Preflight) => {
            ("cut", "旧 Node 仍负责所有账号。修复预检问题后重试。")
        }
        Some(s) if s.phase == Phase::RustActive => (
            "cut",
            "主区和旧账号已上线。继续核验或归档，故障不会自动切回。",
        ),
        Some(s) if s.phase == Phase::PublicActive => (
            "cut",
            "旧账号已由入口接管，主区可用性待核实。重试主区步骤。",
        ),
        _ => ("cut", "主区与旧账号都在切换。先核对进程，再继续切换。"),
    };
    let emergency =
        state.is_some_and(|s| s.next == Step::PrepareCandidate && s.pending && !s.emergency);
    json!({"next_command":format!("{prefix} {action} --scope first-cut"),"availability":message,
        "emergency_command":emergency.then_some("/Users/Shared/nexbot-local/ops/core-switch rollback --scope first-cut --confirm-emergency")})
}
pub(super) fn request_return(j: &mut Journal, s: &mut State, emergency: bool) -> Result<()> {
    // Once the launch receipt exists, a retry must never copy over live
    // writes. Before it exists a damaged candidate can be rebuilt safely.
    if s.next == Step::StartNode && s.pending && s.switched {
        let dir = j.root().join(s.cut_id.to_string());
        let armed = dir.join(format!("armed-{}.json", s.epoch()));
        let candidate = s.candidate_dir(&dir)?;
        if !armed.try_exists().map_err(|_| Failure::Disk)?
            && (!return_check::Candidate::measure(&candidate)
                .is_ok_and(|c| s.candidate.as_ref() == Some(&c))
                || !return_check::reports_hash(&candidate)
                    .is_ok_and(|hash| s.report_hash.as_ref() == Some(&hash)))
        {
            s.next = Step::PrepareCandidate;
        }
    }
    if emergency {
        if !s.pending
            || s.rollback_id.is_none()
            || s.next != Step::PrepareCandidate
            || s.frozen_ms.is_none() && !s.pg_offline
        {
            return Err(Failure::Usage);
        }
        s.emergency = true;
    }
    rollback(j, s)
}

fn invoke(action: Action, args: &[OsString]) -> ExitCode {
    match command(action, args) {
        Ok(code) => ExitCode::from(code),
        Err(reason) => {
            let state = args.get(3).and_then(|p| Journal::read(Path::new(p)).ok());
            eprintln!(
                "{}",
                json!({"error":reason,"traffic":"unknown","guidance":guidance(state.as_ref(),Some(reason)),"exit":20,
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

fn status(host: &Local<'_>, s: &State) {
    let daily = host.root.join(s.cut_id.to_string()).join("daily");
    let latest=files::json::<Uuid>(&daily.join("latest.json")).ok().and_then(|id|{
        let path=daily.join(id.to_string());
        files::json::<State>(&path.join("point.json")).ok().filter(|p|p.cut_id==s.cut_id).map(|p|
            json!({"time_ms":p.backup_ms,"verified_ms":files::json::<i64>(&path.join("verified.json")).ok()}))
    });
    let capacity=backup::space(host.root).ok().map(|(total,free)|json!({
        "total_bytes":total,"free_bytes":free,"admit":host.site.inventory.budget.check(total,free).is_ok()
    }));
    let processes = host.health(s).ok();
    let (db, pg_error) = match postgres::run(async {
        postgres::status(&host.site.postgres.source.pool().await?, s).await
    }) {
        Ok(view) => (Some(view), None),
        Err(err) => (None, Some(err)),
    };
    let traffic = processes.as_ref().map_or(Traffic::Unknown, |h| h.traffic);
    println!(
        "{}",
        json!({"guidance":guidance(Some(s),pg_error),"cut_id":s.cut_id,"epoch":s.epoch(),"phase":s.phase,"next_step":s.next,"pending":s.pending,
        "recorded_route":s.traffic(),"launchd_pg_n_g_w":mac::jobs(),"traffic":traffic,"processes":processes,"pg":db,"pg_error":pg_error,
        "disk":capacity,"daily":latest,"backup_ms":s.backup_ms,"emergency":s.emergency,
        "rollback_window_ms":s.rollback_ms.map(|t|s.returned_ms.unwrap_or_else(now).saturating_sub(t)),"pg_preservation_pending":s.switched && s.rollback_id.is_some()&&!s.preserved,
        "public_analysis":s.public_analysis,"primary_analysis":s.primary_analysis,
        "primary_window_ms":s.stopped_ms.map(|t|s.work_live_ms.or(s.returned_ms).unwrap_or_else(now).saturating_sub(t)),
        "public_window_ms":s.stopped_ms.map(|t|s.public_live_ms.or(s.returned_ms).unwrap_or_else(now).saturating_sub(t))})
    );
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
        && h.other_accounts_healthy as usize == accounts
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
    let accepted =
        |h: &Health, returning: bool| accepted(h, returning, site.inventory.accounts.len());
    let mut host = Local {
        root: &root,
        site: &site,
    };
    let new = |epoch| -> Result<State> {
        let mut s = State::new(site.wid, site.edge, site.release.clone(), epoch)?;
        s.config_digest = Some(site.fingerprint()?);
        Ok(s)
    };
    if action == Init {
        let state = new(site.initial_epoch)?;
        Journal::init(&root, &state)?;
        println!(
            "{}",
            json!({"cut_id":state.cut_id,"epoch":state.epoch(),"next":state.next})
        );
        return Ok(0);
    }
    if matches!(action, Status | ExportDrill) {
        let s = Journal::read(&root)?;
        site.bind(&s)?;
        if action == ExportDrill {
            let out = PathBuf::from(&extra[0]);
            if !out.is_absolute() {
                return Err(Failure::Usage);
            }
            let accounts: BTreeSet<Uuid> = site.inventory.accounts.keys().copied().collect();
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
        status(&host, &s);
        return Ok(0);
    }
    if action == Cut {
        let s = Journal::read(&root)?;
        site.bind(&s)?;
        if s.next == Step::Complete && s.rollback_id.is_none() {
            status(&host, &s);
            return Ok(if host.health(&s).is_ok_and(|h| accepted(&h, false)) {
                0
            } else {
                20
            });
        }
    }
    let (mut journal, mut s) = Journal::resume(&root)?;
    site.bind(&s)?;
    match action {
        Init | Status | ExportDrill => return Err(Failure::Usage),
        Next => {
            if s.rollback_id.is_none()
                || s.phase != Phase::NodeActive
                || s.exit() != 0
                || (s.switched && !s.preserved)
                || !accepted(&host.health(&s)?, true)
            {
                return Err(Failure::Stale);
            }
            s = new(s.epoch().checked_add(1).ok_or(Failure::Stale)?)?;
            journal.append(&s)?;
            println!(
                "{}",
                json!({"cut_id":s.cut_id,"epoch":s.epoch(),"next":s.next})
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
                check.backup_hash = Some(site.inventory.snapshot(stage.path(), &s, "backup")?);
                check.pg_backup = Some(site.postgres.dump(stage.path(), "postgres")?);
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
                json!({"point":point,"backup_ms":check.backup_ms,"restored":action==RestoreCheck})
            );
            return Ok(0);
        }
        Preserve => {
            if s.rollback_id.is_none()
                || !s.switched
                || s.pending
                || s.next != Step::Complete
                || !accepted(&host.health(&s)?, true)
            {
                return Err(Failure::Stale);
            }
            if !s.preserved {
                let (total, free) = host.capacity()?;
                site.inventory.budget.check(total, free)?;
                host.switch_pg(&s, postgres::Change::Freeze)?;
                host.pg_backup(&files::generation(&root, &s)?, "returned", false)?;
                s.preserved = true;
                journal.append(&s)?;
            }
            println!(
                "{}",
                json!({"cut_id":s.cut_id,"phase":s.phase,"preserved":s.preserved,"exit":s.exit()})
            );
            return Ok(s.exit());
        }
        Rollback => request_return(&mut journal, &mut s, !extra.is_empty())?,
        Cut if s.rollback_id.is_some() => return Err(Failure::Stale),
        Cut => (),
    }
    let mut driver = Engine {
        platform: &mut host,
        root: &root,
        protection: &site.protection,
        inventory: &site.inventory,
        supervisor_sha256: &site.supervisor_sha256,
        public_timeout_ms: site.public_timeout_ms,
    };
    let result = drive(&mut journal, &mut s, &mut driver);
    let health = driver.platform.health(&s).ok();
    if s.next == Step::PrepareCandidate && result.is_err() {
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
        .is_some_and(|h| accepted(h, s.rollback_id.is_some()));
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
        "recorded_route":s.traffic(),"error":result.err(),"next_step":s.next,
        "pg_preservation_pending":s.switched && s.rollback_id.is_some()&&!s.preserved,
        "guidance":guidance(Some(&s),result.err()),"exit":code})
    );
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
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
            assert!(help["availability"].as_str().is_some_and(|v| !v.is_empty()));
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
        expect(&s, "next");
    }
}
