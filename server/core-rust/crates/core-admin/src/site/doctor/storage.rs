use super::*;
use rusqlite::{Connection, OpenFlags};

#[cfg(test)]
pub(super) use super::legacy_env::legacy_mode;
pub(super) use super::legacy_env::{legacy_file, private, system_uid as uid};

fn attributes(meta: &fs::Metadata) -> (u32, u32, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.uid(), meta.mode() & 0o7777, meta.nlink())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (0, 0, 0)
    }
}

fn unlinked(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        && path
            .ancestors()
            .all(|p| p.symlink_metadata().is_ok_and(|m| !m.is_symlink()))
}

fn safe_file(path: &Path) -> bool {
    unlinked(path)
        && path.symlink_metadata().is_ok_and(|m| {
            m.is_file() && {
                let (_, mode, links) = attributes(&m);
                mode & 0o022 == 0 && links == 1
            }
        })
}

/// Probe only the immutable main file. SQLite read-only mode alone may
/// create a shared-memory file alongside a running WAL database. No claim
/// about WAL freshness or logical integrity is made before the freeze.
pub(super) fn sqlite_readable(path: &Path) -> bool {
    if !path.is_absolute()
        || !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() >= 100)
    {
        return false;
    }
    let Some(name) = path.to_str() else {
        return false;
    };
    let mut uri = String::from("file:");
    for byte in name.bytes() {
        use std::fmt::Write as _;
        match byte {
            b'/' | b':' | b'-' | b'_' | b'.' => uri.push(byte as char),
            b'\\' if cfg!(windows) => uri.push('/'),
            c if c.is_ascii_alphanumeric() => uri.push(c as char),
            c => {
                let _ = write!(uri, "%{c:02X}");
            }
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NOFOLLOW
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(db) = Connection::open_with_flags(uri, flags) else {
        return false;
    };
    db.is_readonly(rusqlite::DatabaseName::Main)
        .unwrap_or(false)
        && db
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
                row.get::<_, i64>(0)
            })
            .is_ok()
}

fn database(report: &mut Report, label: &str, path: &Path, owner: u32) {
    let good = report.check(
        format!("{label} 权限"),
        legacy_file(path, owner),
        "请核对旧 Node 属主、单链接普通文件和属主读权限，禁止其他用户写入。",
    );
    report.check(
        format!("{label} 可读"),
        good && sqlite_readable(path),
        "请检查旧库文件、目录访问和 SQLite 文件头，不要重建或清理在线 WAL。",
    );
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        let side = Path::new(&name);
        if let Err(e) = side.symlink_metadata()
            && e.kind() == std::io::ErrorKind::NotFound
        {
            continue;
        }
        report.check(
            format!("{label} {suffix}"),
            legacy_file(side, owner) && fs::File::open(side).is_ok(),
            "请检查旧库伴随文件的属主、链接和权限，勿手工删除。",
        );
    }
}

fn accounts(report: &mut Report, ops: &Operations) {
    let root = ops.data.join("account-workspaces");
    if !report.check(
        "旧账号根目录",
        private(&root, true, Some(ops.uid)),
        "请核对旧 Node 属主、0700 权限和真实目录。",
    ) {
        return;
    }
    let entries = fs::read_dir(&root).and_then(|it| {
        it.map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<BTreeSet<_>>>()
    });
    let Ok(paths) = entries else {
        report.check("旧账号枚举", false, "请恢复旧 Node 对账号根目录的访问。");
        return;
    };
    report.check(format!("旧账号枚举（{} 项）", paths.len()), true, "");
    for (index, path) in paths.iter().enumerate() {
        let label = format!("旧账号 #{}", index + 1);
        let valid = path
            .file_name()
            .and_then(|v| v.to_str())
            .is_some_and(valid_hash)
            && unlinked(path)
            && path.symlink_metadata().is_ok_and(|m| {
                let (uid, mode, _) = attributes(&m);
                m.is_dir() && uid == ops.uid && mode & 0o022 == 0 && mode & 0o500 == 0o500
            });
        if report.check(
            format!("{label} 目录"),
            valid,
            "按目录名排序核对对应账号，检查摘要名、属主、权限和链接。",
        ) {
            for file in ["core.db", "runtime.db"] {
                database(
                    report,
                    &format!("{label} {file}"),
                    &path.join(file),
                    ops.uid,
                );
            }
        }
    }
}

// Value (rather than Option) distinguishes an explicit null from a missing
// required setting. Keep all other application settings out of the report.
#[derive(Deserialize)]
pub(super) struct SharedConfig {
    shared_feishu_app_id: Value,
    shared_feishu: Option<serde::de::IgnoredAny>,
}

pub(super) fn same_shared_app(configs: &[SharedConfig; 3], legacy: Option<&str>) -> bool {
    let expected = &configs[0].shared_feishu_app_id;
    let legacy_expected = match legacy {
        Some(id) => Value::String(id.to_owned()),
        None => Value::Null,
    };
    *expected == legacy_expected
        && (expected.is_null()
            || expected.as_str().is_some_and(|id| {
                !id.is_empty() && id.trim() == id && !id.contains(char::is_control)
            }))
        && configs.iter().all(|config| {
            config.shared_feishu_app_id == *expected && config.shared_feishu.is_none()
        })
}

#[derive(Deserialize)]
struct EdgeOriginConfig {
    #[serde(rename = "publicOrigin")]
    public_origin: String,
}

#[derive(Deserialize)]
struct WorkspaceOriginConfig {
    origin: String,
}

#[derive(Deserialize)]
struct LegacyConfigMeta {
    #[serde(rename = "publicOrigin")]
    public_origin: Option<String>,
    #[serde(rename = "sharedFeishuAppId")]
    shared_feishu_app_id: Option<String>,
}

#[cfg(test)]
pub(super) fn shared_configuration_with_owners(
    root: &Path,
    base: &Path,
    mode: mode::Mode,
    label: &str,
    plist: &Path,
    data: &Path,
    owners: legacy_env::Owners,
) -> (
    std::result::Result<Option<String>, legacy_env::EnvError>,
    Result<bool>,
) {
    let legacy = legacy_env::verify_legacy_env(base, mode, label, plist, data, owners);
    let matched = match &legacy {
        Ok(verified) => shared_app_matches(root, base, owners, verified),
        Err(e) => Err(e.failure),
    };
    (legacy.map(|v| v.shared_feishu_app_id), matched)
}

fn shared_app_matches(
    root: &Path,
    base: &Path,
    owners: legacy_env::Owners,
    verified: &legacy_env::VerifiedLegacy,
) -> Result<bool> {
    let read = |path: PathBuf, owner| {
        if !private(&path, false, owner) {
            return Err(Failure::Permission);
        }
        files::json::<SharedConfig>(&path)
    };
    let configs = [
        read(root.join("operations.json"), owners.root)?,
        read(base.join("config/edge.json"), owners.edge)?,
        read(base.join("config/workspace.json"), owners.work)?,
    ];
    let legacy_path = base.join("legacy/config.json");
    let legacy_ok = match fs::symlink_metadata(&legacy_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        _ => {
            if !private(&legacy_path, false, Some(owners.legacy)) {
                return Err(Failure::Permission);
            }
            let legacy_cfg: LegacyConfigMeta = files::json(&legacy_path)?;
            legacy_cfg.shared_feishu_app_id.as_deref() == verified.shared_feishu_app_id.as_deref()
        }
    };
    Ok(same_shared_app(&configs, verified.shared_feishu_app_id.as_deref()) && legacy_ok)
}

#[cfg(test)]
pub(super) fn runtime_env_and_origin_with_owners(
    base: &Path,
    mode: mode::Mode,
    label: &str,
    plist: &Path,
    data: &Path,
    owners: legacy_env::Owners,
) -> (
    std::result::Result<(), legacy_env::EnvError>,
    std::result::Result<(), legacy_env::EnvError>,
    Result<bool>,
) {
    let legacy = legacy_env::verify_legacy_env(base, mode, label, plist, data, owners);
    match legacy {
        Ok(verified) => {
            let env_files = legacy_env::verify_role_env_files(base, label, owners, &verified);
            let origin_ok = public_origin_matches(base, mode, owners, &verified);
            (Ok(()), env_files, origin_ok)
        }
        Err(err) => {
            let f = err.failure;
            (Err(err.clone()), Err(err), Err(f))
        }
    }
}

fn public_origin_matches(
    base: &Path,
    mode: mode::Mode,
    owners: legacy_env::Owners,
    verified: &legacy_env::VerifiedLegacy,
) -> Result<bool> {
    let edge_path = base.join("config/edge.json");
    let work_path = base.join("config/workspace.json");
    let legacy_path = base.join("legacy/config.json");
    if !private(&edge_path, false, owners.edge)
        || !private(&work_path, false, owners.work)
        || !private(&legacy_path, false, Some(owners.legacy))
    {
        return Err(Failure::Permission);
    }
    let edge: EdgeOriginConfig = files::json(&edge_path)?;
    let work: WorkspaceOriginConfig = files::json(&work_path)?;
    let legacy: LegacyConfigMeta = files::json(&legacy_path)?;
    let Some(legacy_origin) = legacy.public_origin.as_deref() else {
        return Ok(false);
    };
    let same = legacy_env::valid_https_origin(&edge.public_origin)
        && edge.public_origin == work.origin
        && edge.public_origin == legacy_origin;
    if !same {
        return Ok(false);
    }
    if mode == mode::Mode::Production {
        Ok(verified.public_origin.as_deref() == Some(edge.public_origin.as_str()))
    } else {
        Ok(true)
    }
}

pub(super) fn release_matches(base: &Path, site: &Site, ops: &Operations) -> bool {
    setup::release::installed(base, site.mode, &ops.label, &ops.plist, &ops.data, ops.uid)
        .is_ok_and(|sha| sha == site.release)
}

pub(super) fn service_inputs(
    base: &Path,
    site: &Site,
    ops: &Operations,
    owners: legacy_env::Owners,
) -> bool {
    let (Some(edge), Some(work)) = (owners.edge, owners.work) else {
        return false;
    };
    ops.uid == setup::GUI
        && ops.vault == ops.data.join("vault-key.bin")
        && ops.edge_root == base.join("config/edge-root.bin")
        && ops.routing_key == base.join("config/routes.bin")
        && ops.export_key == base.join("control/independent-export.bin")
        && setup::supply::verify(base, site, &ops.data, edge, work).is_ok()
}

pub(super) fn inspect(report: &mut Report, root: &Path, site: &Site, ops: &Operations) {
    let base = Path::new(site.mode.targets().base);
    let owners = legacy_env::Owners::system(ops.uid);
    let gui = Some(ops.uid);
    let edge = owners.edge;
    let work = owners.work;
    report.check(
        "发行清单与界面、旧端工件",
        release_matches(base, site, ops),
        "请核对 current/manifest.json、current/ui、node/core 及原启动器实际选用的 service.js、workspaces.js 的版本、属主与权限。",
    );
    report.check(
        "入口与主区静态配置和密钥",
        service_inputs(base, site, ops, owners),
        "请核对主库根密钥与两份预置副本、各用途签名材料、角色路径及安装时固定的配置与密钥摘要。请从可信备份恢复缺件。",
    );
    let legacy =
        legacy_env::verify_legacy_env(base, site.mode, &ops.label, &ops.plist, &ops.data, owners);
    let legacy_keys = legacy
        .as_ref()
        .err()
        .map(|e| e.keys.clone())
        .unwrap_or_default();
    report.check_with_keys(
        "旧作业启动环境与摘要",
        legacy.is_ok(),
        "请核对旧 Core 的 LaunchAgent plist、启动脚本、runtime-env.json 的白名单键、权限、格式及 launchd/ 下固定摘要。",
        legacy_keys,
    );
    let env_files = match &legacy {
        Ok(verified) => legacy_env::verify_role_env_files(base, &ops.label, owners, verified),
        Err(err) => Err(err.clone()),
    };
    let env_file_keys = env_files
        .as_ref()
        .err()
        .map(|e| e.keys.clone())
        .unwrap_or_default();
    report.check_with_keys(
        "运行环境文件",
        env_files.is_ok(),
        "请核对 config/edge.env、config/workspace.env、legacy/legacy.env 及凭据副本的存在、属主、0400/0600 权限、严格 KEY=VALUE 格式、键齐全性与 launchd/ 下固定摘要。",
        env_file_keys,
    );
    let shared_ok = match &legacy {
        Ok(verified) => shared_app_matches(root, base, owners, verified),
        Err(err) => Err(err.failure),
    };
    report.check(
        "共享飞书应用编号",
        matches!(shared_ok, Ok(true)),
        "请核对 operations.json、edge.json、workspace.json、legacy/config.json 与旧 Core 实际生效环境的 NEX_CORE_STOCK_FEISHU_APP_ID 一致；旧环境确实未设置该键时前三处均应显式为 null。",
    );
    let origin_ok = match &legacy {
        Ok(verified) => public_origin_matches(base, site.mode, owners, verified),
        Err(err) => Err(err.failure),
    };
    report.check(
        "公网地址配置",
        matches!(origin_ok, Ok(true)),
        "请核对 edge.json、workspace.json、legacy/config.json 与旧 Core 实际生效环境的 NEX_CORE_PUBLIC_ORIGIN 一致。",
    );
    #[cfg(unix)]
    report.check(
        "入口临时探针目录",
        edge.is_some_and(|uid| crate::probes::endpoint::preflight(base, uid).is_ok()),
        "run/probes 应为入口用户独占的 0700 目录。探针窗口外无需套接字。",
    );
    for (label, path, owner) in [
        ("旧数据目录", &ops.data, gui),
        ("导出目录", &ops.export_directory, Some(0)),
        ("入口保护目录", &site.protection.edge.dir, edge),
        ("主区保护目录", &site.protection.workspace.dir, work),
    ] {
        report.check(
            label,
            private(path, true, owner),
            "请核对安装清单中的目录属主和 0700 权限，排除软链接。",
        );
    }
    report.check(
        "旧区配置",
        private(&base.join("legacy/config.json"), false, gui),
        "请确保旧区配置为旧 Node 用户所有，权限 0600。",
    );
    report.check(
        "Node 程序",
        safe_file(&ops.node)
            && ops
                .node
                .symlink_metadata()
                .is_ok_and(|m| attributes(&m).1 & 0o111 != 0),
        "请核实配置路径指向可执行 Node 普通文件，禁止其他用户写入。",
    );
    report.check(
        "旧作业配置",
        safe_file(&ops.plist),
        "请核实原用户作业 plist 和文件权限。",
    );
    for (label, path, owner) in [
        ("旧库密钥", &ops.vault, gui),
        ("入口根密钥", &ops.edge_root, edge),
        ("路由密钥", &ops.routing_key, edge),
        ("独立导出密钥", &ops.export_key, Some(0)),
    ] {
        report.check(
            label,
            private(path, false, owner) && install::key(path).is_ok(),
            "请恢复正确的 32 字节密钥、属主和 0600 权限，不要生成替代密钥。",
        );
    }
    report.check(
        "旧端与入口密钥一致",
        install::check_node_keys(&ops.data, &ops.vault, &ops.edge_root).is_ok(),
        "请从可信备份恢复原 vault-key.bin 和对应入口根密钥。",
    );
    report.check(
        "独立导出密钥隔离",
        install::key(&ops.export_key).is_ok_and(|key| {
            [&ops.vault, &ops.routing_key, &ops.edge_root]
                .iter()
                .all(|p| install::key(p).is_ok_and(|other| *other != *key))
        }) && !ops.export_key.starts_with(&ops.export_directory)
            && !ops.export_key.starts_with(&ops.pg_data)
            && !ops.export_directory.starts_with(&ops.pg_data),
        "请核对导出密钥独立性以及导出、密钥和数据库目录的位置。",
    );
    for (name, program) in [
        ("导入器", &ops.importer),
        ("导出器", &ops.exporter),
        ("整理器", &ops.cleaner),
        ("整理脚本", &ops.cleaner_js),
        ("业务探针", &ops.probes),
    ] {
        report.check(
            name,
            program.verify().is_ok(),
            "请恢复当前发行版的程序文件、固定摘要及管理员执行权限。",
        );
    }
    report.check(
        "控制程序摘要",
        files::hash(&site.supervisor).is_ok_and(|hash| hash == site.supervisor_sha256),
        "请恢复与站点配置匹配的 core-site。",
    );
    database(report, "主库", &ops.data.join("core.db"), ops.uid);
    database(report, "运行库", &ops.data.join("runtime.db"), ops.uid);
    accounts(report, ops);
    for (name, dir) in [
        ("控制目录", root),
        ("数据目录", ops.data.as_path()),
        ("PG 目录", ops.pg_data.as_path()),
    ] {
        let disk = backup::space(dir).ok().map(|(total, free)| Disk {
            total_bytes: total,
            available_bytes: free,
            required_bytes: site.inventory.budget.check(total, free).ok(),
        });
        report.check(
            format!("{name}磁盘预算"),
            disk.as_ref().is_some_and(|d| d.required_bytes.is_some()),
            "请核对六项预算，另留 10 GiB 或磁盘容量 15% 中的较大值。",
        );
        if dir == root {
            report.disk = disk;
        }
    }
}
