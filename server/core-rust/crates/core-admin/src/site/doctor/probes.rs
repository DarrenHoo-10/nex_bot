use super::*;
use system::{disabled, job, listeners, lsof, processes, sockets};

/// The doctor shares parsing with the controller, but never allows its
/// process runner to execute a mutating operation or call a business hook.
struct ReadOnly<'a>(&'a dyn Machine);
impl Machine for ReadOnly<'_> {
    fn targets(&self) -> mode::Targets {
        self.0.targets()
    }
    fn local_health(&self) -> Result<()> {
        Err(Failure::Permission)
    }
    fn run(&self, tool: &str, args: &[&str]) -> Result<(i32, String, String)> {
        match (tool, args) {
            ("/bin/launchctl", ["print" | "print-disabled", _])
            | ("/bin/ps", ["-axo", "pid=,ppid=,pgid=,uid=,comm="])
            | ("/bin/ps", ["-p", _, "-o", "command="])
            | ("/usr/sbin/lsof", ["-w", ..]) => self.0.run(tool, args),
            _ => Err(Failure::Permission),
        }
    }
}

fn desktop(machine: &dyn Machine, uid: u32) -> bool {
    machine
        .run("/bin/launchctl", &["print", &format!("gui/{uid}")])
        .is_ok_and(|(status, output, error)| {
            status == 0 && !output.trim().is_empty() && error.trim().is_empty()
        })
}

fn owners(m: &dyn Machine, path: &Path, dir: bool, node: Option<u32>) -> bool {
    let Some(name) = path.to_str().filter(|_| path.is_absolute()) else {
        return false;
    };
    let option = if dir { "+D" } else { "--" };
    lsof(m, &["-nP", "-t", option, name]).is_ok_and(|pids| {
        pids.lines().all(|line| {
            line.parse::<u32>()
                .is_ok_and(|id| id > 1 && Some(id) == node)
        })
    })
}

pub(super) fn inspect(report: &mut Report, machine: &dyn Machine, ops: &Operations) {
    let ids = [storage::uid("_nex_edge"), storage::uid("_nex_work")];
    probe(report, &ReadOnly(machine), ops, ids);
}

fn probe(report: &mut Report, m: &dyn Machine, ops: &Operations, ids: [Option<u32>; 2]) {
    report.check(
        "桌面登录",
        desktop(m, ops.uid),
        "请先登录桌面，再核对原用户作业。",
    );
    let gui = format!("gui/{}/{}", ops.uid, ops.label);
    let node = job(m, &gui).ok().flatten().filter(|&p| p > 1);
    report.check(
        "旧 Node 作业",
        node.is_some() && disabled(m, &gui) == Ok(false),
        "请核对原用户作业的注册、启用状态和运行进程。",
    );
    let t = m.targets();
    for (name, id) in [
        ("入口作业", t.edge),
        ("主区作业", t.workspace),
        ("旧区作业", t.legacy),
    ] {
        let loaded = job(m, id);
        let off = disabled(m, id);
        report.check(
            name,
            loaded == Ok(None) && off == Ok(true),
            "请用控制器确认切前未装载且禁止自动启动，勿手工切换。",
        );
    }
    report.check(
        "导出作业",
        system::export_job(m).is_ok(),
        "请核对系统导出作业是否已装载、未被禁用。",
    );
    let pg = job(m, t.database).ok().flatten().filter(|&p| p > 1);
    let port = listeners(m);
    report.check(
        format!("端口 {}", t.http),
        node.is_some() && port == Ok(node),
        "监听者必须是原作业进程，且只监听本站点的回环端口。",
    );
    let rows = processes(m);
    report.check(
        "系统进程清单",
        rows.is_ok(),
        "请检查 ps 的执行权限和进程表输出。",
    );
    if let Ok(rows) = rows {
        let original = rows.iter().find(|row| Some(row.pid) == node);
        report.check(
            "旧 Node 进程身份",
            original.is_some_and(|row| row.uid == ops.uid && Path::new(&row.program) == ops.node),
            "请核对原作业 PID、系统账号与配置中的 Node 程序路径。",
        );
        report.check(
            "本机 PG 作业",
            rows.iter().any(|row| Some(row.pid) == pg),
            "请检查专用 PostgreSQL 实例与作业状态。",
        );
        let exclusive = ids.iter().all(|id| {
            id.is_some_and(|uid| {
                uid > 0 && uid != ops.uid && !rows.iter().any(|row| row.uid == uid)
            })
        }) && ids[0] != ids[1];
        report.check(
            "入口和主区专属账号",
            exclusive,
            "请核实两个专属账号存在且互不共用，切换前不应有残留进程。",
        );
        let clean = rows
            .iter()
            .filter(|row| {
                row.uid == ops.uid
                    && Some(row.pid) != node
                    && Path::new(&row.program)
                        .file_name()
                        .is_some_and(|name| name == "node")
            })
            .all(|row| {
                m.run("/bin/ps", &["-p", &row.pid.to_string(), "-o", "command="])
                    .is_ok_and(|(rc, out, err)| {
                        rc == 0
                            && err.trim().is_empty()
                            && !out.trim().is_empty()
                            && !out.contains("service.js")
                            && !out.contains(t.base)
                    })
            });
        report.check(
            "桌面账号其他进程",
            clean,
            "请检查是否另有本产品的 Node 服务，不要停止无关桌面应用。",
        );
    }
    for (name, path) in [
        ("旧区私有通道", &ops.legacy_socket),
        ("主区私有通道", &ops.work_socket),
    ] {
        report.check(
            name,
            sockets(m, path).is_ok_and(|p| p.is_empty()),
            "请核对切前私有通道没有活动进程占用。",
        );
    }
    report.check(
        "旧数据打开者",
        owners(m, &ops.data, true, node),
        "请核对旧数据目录打开者，排除其他服务占用。",
    );
    for db in ["core.db", "runtime.db"] {
        report.check(
            format!("{db} 打开者"),
            owners(m, &ops.data.join(db), false, node),
            "请核对主区数据库仅由原用户作业打开。",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Sample {
        duplicate: bool,
        desktop_out: bool,
        extra_node: bool,
        other_owner: bool,
    }
    impl Machine for Sample {
        fn targets(&self) -> mode::Targets {
            mode::Mode::Production.targets()
        }
        fn local_health(&self) -> Result<()> {
            panic!("unexpected health call")
        }
        fn run(&self, exe: &str, args: &[&str]) -> Result<(i32, String, String)> {
            let ok = |v: &str| Ok((0, v.to_owned(), String::new()));
            match (exe, args) {
                ("/bin/launchctl", ["print", id]) if id.starts_with("gui/") && self.desktop_out => {
                    Ok((
                        113,
                        String::new(),
                        "Could not find domain for user gui: 501".into(),
                    ))
                }
                ("/bin/launchctl", ["print", "gui/501"]) => ok("gui/501 = {}"),
                ("/bin/launchctl", ["print", id]) if id.starts_with("gui/501/") => ok(
                    "program = /usr/bin/caffeinate\npid = 70144\nstate = running\nexit timeout = 5\n",
                ),
                ("/bin/launchctl", ["print", "system/cn.nexorai.core.pg17"]) => ok("pid = 70204\n"),
                ("/bin/launchctl", ["print", "system/cn.nexorai.core.export"]) => {
                    ok("state = not running")
                }
                ("/bin/launchctl", ["print", id]) => Ok((
                    113,
                    String::new(),
                    format!("Bad request.\nCould not find service \"{id}\" in domain for system"),
                )),
                ("/bin/launchctl", ["print-disabled", _]) => ok(
                    "\"cn.nexorai.core.edge\" => disabled\n\"cn.nexorai.core.workspace\" => disabled\n\"cn.nexorai.core.legacy\" => disabled",
                ),
                ("/bin/ps", ["-axo", _]) => ok(
                    "1 0 1 0 /sbin/launchd\n70144 1 70144 501 /usr/local/bin/node\n70204 1 70204 504 /fixture/postgres\n79900 1 79900 501 /usr/local/bin/node\n",
                ),
                ("/bin/ps", ["-p", "70144", "-o", "command="]) => {
                    ok("/usr/local/bin/node /fixture/service.js")
                }
                ("/bin/ps", ["-p", "79900", "-o", "command="]) => ok(if self.extra_node {
                    "/usr/local/bin/node /fixture/service.js"
                } else {
                    "/usr/local/bin/node /fixture/unrelated.js"
                }),
                ("/usr/sbin/lsof", ["-w", ..]) if args.contains(&"-iTCP:8799") => {
                    let mut out = "p70144\nf27\nn127.0.0.1:8799\n".to_owned();
                    if self.duplicate {
                        out.push_str("p79900\nf31\nn127.0.0.1:8799\n");
                    }
                    Ok((0, out, "lsof: WARNING: fixture volume\n".into()))
                }
                ("/usr/sbin/lsof", ["-w", ..]) if args.contains(&"-U") => {
                    Ok((1, String::new(), String::new()))
                }
                ("/usr/sbin/lsof", ["-w", ..]) => ok(if self.other_owner {
                    "70144\n79900\n"
                } else {
                    "70144\n"
                }),
                _ => panic!("unexpected tool {exe} {args:?}"),
            }
        }
    }
    #[test]
    fn real_mac_samples_and_unrelated_node() {
        let ops: Operations =
            serde_json::from_str(include_str!("../../../../../ops/operations.example.json"))
                .unwrap();
        let mut ops = ops;
        ops.label = "cn.nexorai.nexbot-core".into();
        ops.node = "/usr/local/bin/node".into();
        ops.data = std::env::temp_dir();
        let check = |sample: Sample| {
            let mut report = Report::default();
            probe(
                &mut report,
                &ReadOnly(&sample),
                &ops,
                [Some(502), Some(503)],
            );
            report.passed()
        };
        assert!(check(Sample::default()));
        assert!(!check(Sample {
            duplicate: true,
            ..Default::default()
        }));
        assert!(!check(Sample {
            desktop_out: true,
            ..Default::default()
        }));
        assert!(!check(Sample {
            extra_node: true,
            ..Default::default()
        }));
        assert!(!check(Sample {
            other_owner: true,
            ..Default::default()
        }));
        assert!(
            ReadOnly(&Sample::default())
                .run(
                    "/bin/launchctl",
                    &["disable", "system/cn.nexorai.core.edge"]
                )
                .is_err()
        );
    }
}
