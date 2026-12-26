use super::*;
use host::{Health, Local, Process, Site, Traffic};
use returning::ReturnProvider;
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
    Pending,
    Reconcile,
    ResumeDomain,
    ExportDrill,
    RecoverHold,
}
use Action::*;

fn invoke(action: Action, args: &[OsString]) -> ExitCode {
    match command(action, args) {
        Ok(code) => ExitCode::from(code),
        Err(reason) => {
            let state = args.get(3).and_then(|p| Journal::read(Path::new(p)).ok());
            eprintln!(
                "{}",
                json!({"error":reason,"traffic":"unknown","next_command":"status","exit":20,
                    "phase":state.as_ref().map(|s|s.phase),"recorded_route":state.as_ref().map(State::traffic)})
            );
            ExitCode::from(20)
        }
    }
}
pub const COMMANDS: &[crate::Command] = &[
    crate::Command {
        name: "switch-pending",
        run: |args| invoke(Pending, args),
    },
    crate::Command {
        name: "switch-reconcile",
        run: |args| invoke(Reconcile, args),
    },
    crate::Command {
        name: "switch-resume-domain",
        run: |args| invoke(ResumeDomain, args),
    },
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
    crate::Command {
        name: "switch-recover-hold",
        run: |args| invoke(RecoverHold, args),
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
        json!({"cut_id":s.cut_id,"epoch":s.epoch(),"phase":s.phase,"next_step":s.next,"pending":s.pending,
        "recorded_route":s.traffic(),"launchd_pg_n_g_w":mac::jobs(),"traffic":traffic,"processes":processes,"pg":db,"pg_error":pg_error,
        "disk":capacity,"daily":latest,"paused":s.paused,"backup_ms":s.backup_ms,"pg_preservation_pending":s.switched && s.rollback_id.is_some()&&!s.preserved,
        "primary_window_ms":s.drain_ms.map(|t|s.work_live_ms.unwrap_or_else(now).saturating_sub(t)),
        "public_window_ms":s.public_ms.map(|t|s.public_live_ms.unwrap_or_else(now).saturating_sub(t))})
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
                Reconcile => 2,
                ResumeDomain | ExportDrill | RecoverHold => 1,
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
    if matches!(action, Status | Pending | ExportDrill) {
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
        if action == Pending {
            println!(
                "{}",
                returning::pending(&root.join(s.cut_id.to_string()), &s)?
            );
            return Ok(0);
        }
        status(&host, &s);
        return Ok(0);
    }
    let (mut journal, mut s) = Journal::resume(&root)?;
    site.bind(&s)?;
    match action {
        Init | Status | Pending | ExportDrill => return Err(Failure::Usage),
        RecoverHold => {
            let mode = match extra[0].to_str() {
                Some("pg") => HoldRecovery::PgVerified,
                Some("offline") => HoldRecovery::OfflineRestricted,
                _ => return Err(Failure::Usage),
            };
            if mode == HoldRecovery::PgVerified {
                host.switch_pg(&s, false)?;
                let mut probe_state = s.clone();
                probe_state.pg_offline = false;
                if host.seals(&probe_state)?.is_none() {
                    return Err(Failure::Postgres);
                }
            }
            returning::begin_hold_recovery(&mut s, mode)?;
            journal.append(&s)?;
        }
        Reconcile | ResumeDomain => {
            if s.exit() == 20
                || !s.switched
                || s.rollback_id.is_none()
                || !accepted(&host.health(&s)?, true)
            {
                return Err(Failure::Stale);
            }
            let dir = files::generation(&root, &s)?;
            let name = extra[0].to_str().ok_or(Failure::Usage)?;
            let domain =
                || serde_json::from_value::<Domain>(json!(name)).map_err(|_| Failure::Usage);
            if action == Reconcile {
                let key = extra[1].to_str().ok_or(Failure::Usage)?;
                let changed = if name == "protection" {
                    let seals = host.seals(&s)?.ok_or(Failure::Postgres)?;
                    returning::resolve_protection(&dir, &s, key, &seals)?
                } else {
                    let d = domain()?;
                    let proof = host.fresh_return(&s, d)?;
                    returning::reconcile(&dir, &s, d, key, proof)?
                };
                println!(
                    "{}",
                    json!({"phase":s.phase,"settled":changed,"exit":s.exit()})
                );
                return Ok(s.exit());
            }
            let d = domain()?;
            let seals = if s.incomplete_protections.contains(&d) {
                host.seals(&s)?
            } else {
                None
            };
            let proof = host.fresh_return(&s, d)?;
            returning::resume_domain(&dir, &mut s, d, &proof, &host, seals.as_ref())?;
            journal.append(&s)?;
        }
        Next => {
            if s.rollback_id.is_none()
                || s.phase != Phase::NodeActive
                || s.exit() != 0
                || (s.switched && !s.preserved)
                || !accepted(&host.health(&s)?, true)
            {
                return Err(Failure::Stale);
            }
            returning::check_ready_for_next(&files::generation(&root, &s)?, &s)?;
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
                host.switch_pg(&s, false)?;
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
        Rollback => rollback(&mut journal, &mut s)?,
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
    let mut result = drive(&mut journal, &mut s, &mut driver);
    let mut health = driver.platform.health(&s).ok();
    if action == Cut && result.is_ok() && !health.as_ref().is_some_and(|h| accepted(h, false)) {
        rollback(&mut journal, &mut s)?;
        result = drive(&mut journal, &mut s, &mut driver).and(Err(Failure::Health));
        health = driver.platform.health(&s).ok();
    }
    let verified = health
        .as_ref()
        .is_some_and(|h| accepted(h, s.rollback_id.is_some()));
    let code = if !verified || s.next != Step::Complete {
        20
    } else if !s.paused.is_empty() {
        10
    } else if result.is_err() {
        30
    } else {
        s.exit()
    };
    println!(
        "{}",
        json!({"cut_id":s.cut_id,"epoch":s.epoch(),"phase":s.phase,"traffic":health.map(|h|h.traffic),
        "recorded_route":s.traffic(),"error":result.err(),"next_step":s.next,"paused":s.paused,
        "pg_preservation_pending":s.switched && s.rollback_id.is_some()&&!s.preserved,
        "retry":if s.next==Step::Complete{None}else if s.rollback_id.is_some(){Some("rollback")}else{Some("cut")},"exit":code})
    );
    Ok(code)
}
