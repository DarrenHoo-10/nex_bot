//! Installation identity is a property of a pinned site. Never derive it
//! from a CLI flag, an environment variable, or a report supplied by a hook.
use super::*;
use host::Site;
mod targets;
use serde_json::Value;
use std::path::PathBuf;
pub use targets::Targets;

pub const PRODUCTION: &str = "/Users/Shared/nexbot-local";
pub const DRILL: &str = "/Users/Shared/nexbot-drill";
const PREFIX: &str = "cn.nexorai.drill";

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Production,
    Drill,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    wid: Uuid,
    edge: Uuid,
}

fn inside(path: &Path, base: &Path) -> bool {
    path.strip_prefix(base).is_ok_and(|rest| {
        !rest.as_os_str().is_empty()
            && rest
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
    })
}

fn layout(site: &Site, root: &Path, ops: &Value, base: &Path) -> Result<PathBuf> {
    let data = base.join("source");
    let marker = data.join(".nexbot-drill");
    let pg = &site.postgres;
    let inv = &site.inventory;
    let is_path =
        |key: &str, expected: &Path| ops[key].as_str().is_some_and(|p| Path::new(p) == expected);
    if root != base.join("control")
        || !is_path("data", &data)
        || !is_path("pg_data", &base.join("pg17"))
        || ops["label"] != "cn.nexorai.drill.node"
        || ops["job_prefix"] != PREFIX
        || ops["http_port"] != 18799
        || pg.source.port != 56432
        || pg.restore.port != 56433
        || pg.source.socket != base.join("run/pg")
        || pg.restore.socket != base.join("run/drill")
        || site.supervisor != base.join("ops/core-site")
        || inv.main != data.join("core.db")
        || inv.runtime != data.join("runtime.db")
        || inv.forget_journal != data.join("forget-journal.json")
        || !inv
            .files
            .values()
            .chain(inv.databases.values())
            .chain(inv.accounts.values())
            .all(|p| inside(p, base))
        || !inside(&site.protection.edge.dir, base)
        || !inside(&site.protection.workspace.dir, base)
        || [
            "legacy_socket",
            "work_socket",
            "legacy_directory",
            "export_key",
            "export_directory",
            "vault",
            "edge_root",
            "routing_key",
        ]
        .iter()
        .any(|key| {
            !ops[key]
                .as_str()
                .is_some_and(|p| inside(Path::new(p), base))
        })
        || ["importer", "exporter", "cleaner", "cleaner_js", "probes"]
            .iter()
            .any(|key| {
                !ops[key]["path"]
                    .as_str()
                    .is_some_and(|p| inside(Path::new(p), base))
            })
        || !is_path("plist", &base.join("launchd/cn.nexorai.drill.node.plist"))
    {
        return Err(Failure::InvalidConfig);
    }
    Ok(marker)
}

pub(crate) fn drill_script(site: &Site) -> Result<String> {
    // The installed script may include the installer's own dispatch hook.
    // Check the pinned bytes first. Only the literal installation root differs.
    files::private(&site.supervisor, false)?;
    let source = std::fs::read_to_string(&site.supervisor).map_err(|_| Failure::Permission)?;
    let base = site.mode.targets().base;
    if digest(source.as_bytes()) != site.supervisor_sha256
        || !source.contains(base)
        || (site.mode == Mode::Production && source.contains(DRILL))
        || (site.mode == Mode::Drill && source.contains(PRODUCTION))
    {
        return Err(Failure::Stale);
    }
    Ok(digest(source.replace(base, DRILL).as_bytes()))
}
fn installed_root(path: &str, _base: &Path) -> PathBuf {
    let pinned = Path::new(path);
    // The Windows installer fixture mirrors both pinned names under a private temp root.
    #[cfg(all(test, windows))]
    if let Some(parent) = _base.parent()
        && parent.parent() == Some(std::env::temp_dir().as_path())
        && parent
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|name| name.strip_prefix("setup-test-"))
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
    {
        return parent.join(pinned.file_name().unwrap());
    }
    pinned.to_owned()
}

pub(super) fn installed(site: &Site, root: &Path) -> Result<()> {
    let base = root.parent().ok_or(Failure::Permission)?;
    files::private(base, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = base.symlink_metadata().map_err(|_| Failure::Permission)?;
        if m.uid() != 0 || m.mode() & 0o7077 != 0 {
            return Err(Failure::Permission);
        }
    }
    let path = root.join("operations.json");
    if files::hash(&path)? != site.operations_sha256 {
        return Err(Failure::Stale);
    }
    let ops: Value = files::json(&path)?;
    let drill = installed_root(DRILL, base);
    if site.mode == Mode::Production {
        if root != installed_root(PRODUCTION, base).join("control")
            || ops["label"] != "cn.nexorai.nexbot-core"
            || ops["http_port"] != 8799
            || ops["job_prefix"] != "cn.nexorai.core"
            || site.postgres.source.port != 55432
            || site.postgres.restore.port != 55433
            || site.postgres.source.socket != base.join("run/pg")
            || site.postgres.restore.socket != base.join("run/drill")
            || ops["pg_data"].as_str().map(Path::new) != Some(base.join("pg17").as_path())
            || site.supervisor != base.join("ops/core-site")
            || site.inventory.main.parent().is_none_or(|p| {
                p.starts_with(&drill) || p.join(".nexbot-drill").try_exists().unwrap_or(true)
            })
        {
            return Err(Failure::InvalidConfig);
        }
        return Ok(());
    }
    let marker = layout(site, root, &ops, &drill)?;
    for p in [
        &site.postgres.source.socket,
        &site.postgres.restore.socket,
        &base.join("pg17"),
        &base.join("source"),
    ] {
        #[cfg(not(all(test, windows)))]
        let expected = p;
        // Windows adds a verbatim prefix. Canonicalize only the fixture base
        // so any redirection of the child is still detected.
        #[cfg(all(test, windows))]
        let expected = &base
            .canonicalize()
            .map_err(|_| Failure::Permission)?
            .join(p.strip_prefix(base).map_err(|_| Failure::Permission)?);
        if std::fs::canonicalize(p).as_ref().ok() != Some(expected) {
            return Err(Failure::Permission);
        }
    }
    files::private(&marker, false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(&marker).map_err(|_| Failure::Permission)?;
        if m.uid() != 0 || m.mode() & 0o7777 != 0o600 {
            return Err(Failure::Permission);
        }
    }
    let copy: Marker = files::json(&marker)?;
    if copy.wid != site.wid || copy.edge != site.edge || copy.wid.is_nil() || copy.edge.is_nil() {
        return Err(Failure::InvalidConfig);
    }
    Ok(())
}

pub(super) fn fresh(at: i64) -> bool {
    at > 0 && (-limits::SKEW_MS..=72 * 60 * 60 * 1000).contains(&now().saturating_sub(at))
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(crate) struct Bootstrap {
    bootstrap: bool,
    cut_id: Uuid,
    epoch: u64,
    config_digest: String,
    missing_online: bool,
    pub(super) missing_offline: bool,
}

pub(crate) fn bootstrap(mode: Mode, s: &State, drills: &[Drill]) -> Result<Option<Bootstrap>> {
    if s.next != Step::Preflight || s.rollback_id.is_some() {
        return Err(Failure::Drill);
    }
    let missing_online = !drills.iter().any(|d| !d.offline);
    let missing_offline = !drills.iter().any(|d| d.offline);
    if drills.len() != usize::from(!missing_online) + usize::from(!missing_offline) {
        return Err(Failure::Drill);
    }
    if !missing_online && !missing_offline {
        return Ok(None);
    }
    if mode != Mode::Drill {
        return Err(Failure::Drill);
    }
    Ok(Some(Bootstrap {
        bootstrap: true,
        cut_id: s.cut_id,
        epoch: s.epoch(),
        config_digest: s.config_digest.clone().ok_or(Failure::Stale)?,
        missing_online,
        missing_offline,
    }))
}

/// Missing evidence is decided again by the controller using the installed
/// fingerprint. No hook can grant itself bootstrap privileges.
pub(super) fn verify(
    root: &Path,
    s: &State,
    proof: &Evidence,
    supervisor: &str,
    others: &BTreeSet<Uuid>,
) -> Result<Option<Bootstrap>> {
    if s.next != Step::Preflight || proof.audit.as_ref().is_some_and(|a| a.drills.len() >= 2) {
        proof.verify(s, supervisor, others)?;
        return Ok(None);
    }
    let site = Site::load(root)?;
    site.bind(s)?;
    proof.verify_for(s, supervisor, others, site.mode)
}

#[cfg(test)]
mod tests;

/// Application and rehearsal identities are deliberately disjoint.
pub(super) fn separate(wid: Uuid, edge: Uuid, s: &State, others: &BTreeSet<Uuid>) -> bool {
    wid != edge
        && [wid, edge]
            .iter()
            .all(|id| !id.is_nil() && ![s.wid, s.edge].contains(id) && !others.contains(id))
}

pub(super) fn representative(
    accounts: &BTreeSet<Uuid>,
    s: &State,
    others: &BTreeSet<Uuid>,
) -> bool {
    accounts.len() >= others.len()
        && accounts.is_disjoint(others)
        && ![s.wid, s.edge, Uuid::nil()]
            .iter()
            .any(|id| accounts.contains(id))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Coverage {
    cut: Uuid,
    epoch: u64,
    config: String,
    covered: usize,
}

pub(super) fn save_coverage(dir: &Path, s: &State, covered: usize) -> Result<()> {
    files::save(
        &dir.join("coverage.json"),
        &Coverage {
            cut: s.cut_id,
            epoch: s.epoch(),
            config: s.config_digest.clone().ok_or(Failure::Stale)?,
            covered,
        },
    )
}
pub(super) fn stopped_coverage(dir: &Path, s: &State) -> Result<()> {
    if s.added().is_empty() {
        return Ok(());
    }
    let record: Coverage = files::json(&dir.join("evidence/coverage.json"))?;
    if record.cut != s.cut_id
        || record.epoch != s.epoch()
        || Some(&record.config) != s.config_digest.as_ref()
        || record.covered < s.accounts.len()
    {
        return Err(Failure::Drill);
    }
    Ok(())
}
