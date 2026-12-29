//! Read-only pre-cut checks. Do not call dispatch, any hook, journal
//! initialization, SQLite backup/checkpoint, or the controller's mutators.
use super::{legacy_env, *};
use std::fs;

mod database;
mod probes;
pub(super) mod publish;
mod storage;
#[cfg(test)]
mod tests;

// Only the installed binary location selects the candidate. Site::load
// independently verifies ownership, the mode and the pinned operations.
fn installed_control() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    [mode::PRODUCTION, mode::DRILL]
        .into_iter()
        .map(Path::new)
        .find(|base| executable.starts_with(base))
        .map(|base| base.join("control"))
}

#[derive(Serialize)]
struct Check {
    name: String,
    passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    keys: Vec<String>,
}

fn safe_key_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 160
        && label.split(':').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })
}

#[derive(Default, Serialize)]
struct Report {
    checks: Vec<Check>,
    disk: Option<Disk>,
}
#[derive(Serialize)]
struct Disk {
    total_bytes: u64,
    available_bytes: u64,
    required_bytes: Option<u64>,
}

impl Report {
    fn check(&mut self, name: impl Into<String>, passed: bool, fix: &'static str) -> bool {
        self.check_with_keys(name, passed, fix, Vec::new())
    }

    fn check_with_keys(
        &mut self,
        name: impl Into<String>,
        passed: bool,
        fix: &'static str,
        keys: Vec<String>,
    ) -> bool {
        let safe_keys = if passed {
            Vec::new()
        } else {
            keys.into_iter().filter(|k| safe_key_label(k)).collect()
        };
        self.checks.push(Check {
            name: name.into(),
            passed,
            fix: (!passed).then_some(fix),
            keys: safe_keys,
        });
        passed
    }

    fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|check| check.passed)
    }

    fn print(self) -> ExitCode {
        let ok = self.passed();
        for check in &self.checks {
            match check.fix {
                Some(fix) if !check.keys.is_empty() => {
                    eprintln!(
                        "未通过  {}  {} [{}]",
                        check.name,
                        fix,
                        check.keys.join(", ")
                    );
                }
                Some(fix) => eprintln!("未通过  {}  {}", check.name, fix),
                None => eprintln!("通过    {}", check.name),
            }
        }
        println!(
            "{}",
            json!({"version":1,"ok":ok,"checks":self.checks,"disk":self.disk})
        );
        if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(20)
        }
    }
}

fn configuration(report: &mut Report, root: &Path) -> Option<(Site, Operations)> {
    if !report.check(
        "控制目录",
        storage::private(root, true, Some(0)),
        "请核对固定安装目录、root 属主和 0700 权限。",
    ) {
        return None;
    }
    let site_file = root.join("site.json");
    let ops_file = root.join("operations.json");
    let protected = report.check(
        "站点配置权限",
        storage::private(&site_file, false, Some(0)),
        "请将 site.json 设为 root 属主的 0600 普通文件。",
    );
    let ops_protected = report.check(
        "运行配置权限",
        storage::private(&ops_file, false, Some(0)),
        "请将 operations.json 设为 root 属主的 0600 普通文件。",
    );
    if !protected || !ops_protected {
        return None;
    }
    let site: Result<Site> = files::json(&site_file);
    let ops: Result<Operations> = files::json(&ops_file);
    report.check(
        "站点配置格式",
        site.is_ok(),
        "请用当前版安装程序核对 site.json。",
    );
    report.check(
        "运行配置格式",
        ops.is_ok(),
        "请用当前版安装程序核对 operations.json。",
    );
    let (site, ops) = (site.ok()?, ops.ok()?);
    // Inspect individual deadlines even when the controller rejects the
    // whole configuration. A mismatched digest must never select probe paths.
    limits(report, &site);
    if !report.check(
        "控制器配置校验",
        Site::load(root).is_ok(),
        "请核对发行摘要、工作区、目标库、保护目录和限时配置。",
    ) {
        return None;
    }
    if !report.check(
        "运行配置摘要",
        files::hash(&ops_file).is_ok_and(|sum| sum == site.operations_sha256),
        "请恢复与站点配置匹配的 operations.json。",
    ) {
        return None;
    }
    report.check(
        "控制器运行配置校验",
        Operations::load(root, &site).is_ok(),
        "请核对安装清单、旧库位置和整理程序摘要。",
    );
    Some((site, ops))
}

fn limits(report: &mut Report, site: &Site) {
    report.check(
        "公共域自动退回窗口",
        site.public_timeout_ms == 300_000,
        "请按 5 分钟配置公共域窗口，并使用支持该限时的控制器。",
    );
    let inner =
        program_timeout("sanitize") + program_timeout("verify") + program_timeout("decrypt-probe");
    report.check(
        "切回准备限时",
        site.return_timeout_ms >= 2_100_000
            && Duration::from_millis(site.return_timeout_ms as u64) > inner,
        "请为整理、核对和解密预留至少 35 分钟。",
    );
    if let Ok(mut state) = State::new(
        site.wid,
        site.edge,
        site.release.clone(),
        site.initial_epoch,
    ) {
        for (step, offline, secs, label) in [
            (
                Step::Preflight,
                false,
                450 + host::ADMISSION_SECONDS,
                "预检含证据发布",
            ),
            (Step::StopNode, false, 90, "旧端停机限时"),
            (Step::StopAll, false, 90, "在线停机限时"),
            (Step::StopAll, true, 120, "离线停机限时"),
            (Step::ImportPublic, false, 300, "公共域导入限时"),
            (
                Step::ImportPrimary,
                false,
                program_timeout("primary").as_secs() + 1,
                "主区导入外层限时",
            ),
            (Step::PrepareCandidate, false, 2100, "准备阶段外层限时"),
            (Step::StartNode, false, 600, "换入并启动限时"),
        ] {
            state.next = step;
            state.pg_offline = offline;
            let limit = host::hook_timeout(
                "perform",
                &state,
                site.public_timeout_ms,
                site.return_timeout_ms,
            );
            report.check(
                label,
                limit >= Duration::from_secs(secs),
                "请更新控制器并核对内外层限时表。",
            );
        }
    } else {
        report.check(
            "初始工作区与代次",
            false,
            "请检查站点的主区、公共域、发行摘要和初始代次。",
        );
    }
    for (action, expected, label) in [
        ("preflight", 300, "导入预检限时"),
        ("admission", host::ADMISSION_SECONDS, "证据发布限时"),
        ("sanitize", 900, "整理限时"),
        ("verify", 900, "核对限时"),
        ("decrypt-probe", 30, "解密探针限时"),
    ] {
        report.check(
            label,
            program_timeout(action) == Duration::from_secs(expected),
            "请核实控制器及整理程序版本和共同限时表。",
        );
    }
}

fn inspect(root: &Path) -> Report {
    let mut report = Report::default();
    if let Some((site, ops)) = configuration(&mut report, root) {
        storage::inspect(&mut report, root, &site, &ops);
        probes::inspect(&mut report, &Mac(site.mode), &ops);
        database::inspect(&mut report, &site, &ops);
    }
    report
}

fn supported() -> bool {
    #[cfg(unix)]
    {
        cfg!(target_os = "macos") && nix::unistd::geteuid().is_root()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(super) fn entry(args: &[OsString]) -> ExitCode {
    let Some(root) = installed_control() else {
        eprintln!("请从已安装的站点运行自检。");
        return ExitCode::from(20);
    };
    if !args.is_empty() && !matches!(args,[flag,path] if flag=="--root" && Path::new(path)==root) {
        eprintln!("用法 core-admin site doctor");
        return ExitCode::from(20);
    }
    if !supported() {
        let mut report = Report::default();
        report.check(
            "运行环境",
            false,
            "请在目标 Mac 上以管理员身份执行只读自检。",
        );
        return report.print();
    }
    inspect(&root).print()
}
