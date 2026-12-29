//! First installation only. No service is switched or issued a permit here.
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
};
use uuid::Uuid;
use zeroize::Zeroizing;
#[path = "setup/profile.rs"]
pub(super) mod profile;
use super::{legacy_env, template};
use profile::{DRILL, PRODUCTION, Profile};
#[path = "setup/layout.rs"]
mod layout;
#[path = "setup/objects.rs"]
mod objects;
#[path = "setup/postgres.rs"]
pub(super) mod postgres;
#[path = "setup/release.rs"]
pub(super) mod release;
#[path = "setup/supply.rs"]
pub(super) mod supply;
use objects::{Plan, check_node, file, private_key};
#[path = "setup/atomic.rs"]
pub(super) mod atomic;

#[cfg(all(test, windows))]
std::thread_local! {
    pub(super) static INTERRUPT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}
fn point(label: &str) -> Result<()> {
    #[cfg(all(test, windows))]
    if let Some(count) = INTERRUPT.get() {
        if count == 0 {
            return Err(format!("interrupted {label}"));
        }
        INTERRUPT.set(Some(count - 1));
    }
    let _ = label;
    Ok(())
}

type Result<T> = std::result::Result<T, String>;
pub(super) const BASE: &str = "/Users/Shared/nexbot-local";
const PG: &str = "/opt/homebrew/opt/postgresql@17/bin";
pub(super) const GUI: u32 = 501;
const ROOT: u32 = 0;
const ISSUER: &str = "https://user.nexorai.com.cn";
const LABEL: &str = "cn.nexorai.nexbot-core";

pub(super) struct Host {
    pub(super) profile: Profile,
    pub(super) base: PathBuf,
    pub(super) home: PathBuf,
    pub(super) node: PathBuf,
    pub(super) origin: String,
    pub(super) desktop: String,
    pub(super) edge: u32,
    pub(super) work: u32,
    pub(super) pg: u32,
    pub(super) clients: u32,
    pub(super) edge_callers: u32,
    pub(super) work_callers: u32,
}
fn sha(data: &[u8]) -> String {
    digest::digest(&digest::SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn encode(v: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(v).map_err(|_| "JSON encoding".to_owned())
}

#[cfg(unix)]
fn host() -> Result<Host> {
    use nix::unistd::{Group, Uid, User};
    if !cfg!(target_os = "macos") || !nix::unistd::geteuid().is_root() {
        return Err("macOS root required".into());
    }
    let site = profile::installed()?;
    let desktop = User::from_uid(Uid::from_raw(GUI))
        .ok()
        .flatten()
        .ok_or("uid 501 missing")?;
    if !desktop
        .name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("desktop account".into());
    }
    let uid = |name: &str| {
        User::from_name(name)
            .ok()
            .flatten()
            .map(|u| u.uid.as_raw())
            .filter(|u| *u != 0 && *u != GUI)
            .ok_or_else(|| format!("missing service user {name}"))
    };
    let listing = std::process::Command::new("/usr/bin/dscl")
        .args([".", "-list", "/Users"])
        .output()
        .map_err(|_| "local users")?;
    if !listing.status.success() {
        return Err("local users".into());
    }
    let names = String::from_utf8(listing.stdout).map_err(|_| "local accounts")?;
    let mut memberships = BTreeMap::new();
    for name in names.lines() {
        let result = std::process::Command::new("/usr/bin/id")
            .args(["-G", name])
            .output()
            .map_err(|_| "group membership")?;
        if !result.status.success() {
            return Err("group membership".into());
        }
        let gids = String::from_utf8_lossy(&result.stdout)
            .split_whitespace()
            .map(|id| id.parse::<u32>().map_err(|_| "group ID"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        memberships.insert(name.to_owned(), gids);
    }
    let group = |name: &str, expected: &[&str]| -> Result<u32> {
        let entry = Group::from_name(name)
            .ok()
            .flatten()
            .ok_or_else(|| format!("missing {name}"))?;
        let gid = entry.gid.as_raw();
        if gid == 0
            || entry.mem.iter().any(|m| !expected.contains(&m.as_str()))
            || !exact_members(&memberships, gid, expected)
        {
            return Err(format!("incorrect membership of {name}"));
        }
        Ok(gid)
    };
    uid("_nex_shadow")?;
    let clients = group(
        "_nex_pg_clients",
        &["_nex_edge", "_nex_work", "_nex_pg", "_nex_shadow"],
    )?;
    let edge_callers = group("_nex_edge_callers", &["_nex_work"])?;
    let work_callers = group("_nex_work_callers", &["_nex_edge"])?;
    let origin = if site == DRILL {
        "https://127.0.0.1:18799".to_owned()
    } else {
        std::env::var("NEX_CORE_PUBLIC_ORIGIN").unwrap_or_default()
    };
    Ok(Host {
        profile: site,
        base: site.root.into(),
        home: desktop.dir,
        node: if site == DRILL {
            Path::new(site.root).join("node/bin/node")
        } else {
            "/usr/local/bin/node".into()
        },
        desktop: desktop.name,
        edge: uid("_nex_edge")?,
        work: uid("_nex_work")?,
        pg: uid("_nex_pg")?,
        clients,
        edge_callers,
        work_callers,
        origin,
    })
}
#[cfg(not(unix))]
fn host() -> Result<Host> {
    Err(format!("host install only on macOS under {BASE}"))
}

#[cfg(unix)]
#[path = "setup/groups.rs"]
mod groups;
#[cfg(unix)]
use groups::exact_members;

pub(super) fn idle_export(dir: &Path, base: &Path) -> bool {
    dir == base.join("control") && no_journal(dir)
}
pub(super) fn no_journal(dir: &Path) -> bool {
    // A missing first batch is normal. An invalid or inaccessible existing journal is not.
    check_node(dir, true, ROOT, 0o700).is_ok()
        && matches!(dir.join("handoff.db").symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
}

fn preserve_cut(base: &Path) -> Result<Option<&'static str>> {
    let dir = base.join("control");
    if !dir.try_exists().map_err(|_| "control metadata")? || no_journal(&dir) {
        return Ok(None);
    }
    check_node(&dir, true, ROOT, 0o700)?;
    check_node(&dir.join("handoff.db"), false, ROOT, 0o600)?;
    let invalid = |_| "cannot verify handoff, existing settings retained".to_owned();
    if crate::switch::installation_in_progress(&dir).map_err(invalid)? {
        return Ok(Some("正在切换，已保留"));
    }
    // A preserved cut still owns site.json, HBA and the cluster-wide
    // NOLOGIN state. Only the controller can allocate the next database.
    let state = crate::switch::Journal::read(&dir).map_err(invalid)?;
    Ok(state.preserved.then_some("已切回并封存，保留原轮次配置"))
}

pub(super) fn install(
    h: &Host,
    apply: bool,
    db: impl FnOnce(&Host, &layout::Identities, bool) -> Result<()>,
) -> Result<Value> {
    h.validate_root()?;
    if [h.edge, h.work, h.pg, GUI, ROOT]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        != 5
        || (!h.origin.is_empty() && !legacy_env::valid_https_origin(&h.origin))
        || (h.profile == DRILL && h.origin.is_empty())
    {
        return Err("invalid service identities or origin".into());
    }
    let mode = if apply { "apply" } else { "plan" };
    if let Some(message) = preserve_cut(&h.base)? {
        return Ok(
            json!({"mode":mode,"create":[],"preserved":true,"message":message,"paths":["control/site.json","config/pg17/pg_hba.conf"]}),
        );
    }
    let root_search = profile::search(h, false)?;
    let mut plan = Plan::new(&h.base);
    let layout::Assembly {
        ids,
        peers,
        template_sha256,
        site,
    } = layout::assemble(h, &mut plan)?;
    let changes = plan.review()?;
    if supply::configuration_sealed(&h.base)? {
        verify_environment(h, site.mode)?;
        supply::verify(&h.base, &site, &h.data(), h.edge, h.work)?;
    }
    let preview = plan.preflight.clone();
    let fix_acl = plan.repair_acl.clone();
    if apply {
        profile::search(h, true)?;
        let mut publish = plan.take_publication();
        plan.apply()?;
        point("before database")?;
        db(h, &ids, true)?;
        point("after database")?;
        supply::verify_policy(&h.base, &template_sha256)?;
        plan.recheck()?;
        verify_environment(h, site.mode)?;
        // Service-owned copies can change while provisioning the database.
        // Re-read them against the root inventory before publishing site.json.
        supply::verify(&h.base, &site, &h.data(), h.edge, h.work)?;
        // A replacement manifest may be internally valid but describe a
        // different release from the one pinned in the staged templates.
        if release::installed(
            &h.base,
            site.mode,
            h.profile.label,
            &h.node_plist(),
            &h.data(),
            GUI,
        )? != site.release
        {
            return Err("release changed during database setup".into());
        }
        publish.apply()?;
    } else {
        db(h, &ids, false)?;
    }
    Ok(
        json!({"mode":if apply {"apply"} else {"plan"},"create":changes,
        "root_search":root_search,"site_mode":h.profile.name,"template_sha256":template_sha256,"accounts":ids.accounts.len(),"peer_mappings":peers,"preflight":preview,"repair_legacy_acl":!fix_acl.is_empty(),"legacy_search":fix_acl,"export_job":"load and enable",
        "postgres":["dedicated PG17 source","isolated restore cluster","peer mappings","two import roles","privilege verification","all peer logins and unauthorized peer denial"],
        "business_service_start":false,"pg_start_if_needed":apply}),
    )
}

// The plan also checks the exact original inputs and rendered copies. A
// matching set of replacement pins cannot establish a new origin or app.
fn verify_environment(h: &Host, mode: crate::switch::mode::Mode) -> Result<()> {
    #[cfg(unix)]
    legacy_env::verify_all(
        &h.base,
        mode,
        h.profile.label,
        &h.node_plist(),
        &h.data(),
        legacy_env::Owners {
            root: Some(ROOT),
            edge: Some(h.edge),
            work: Some(h.work),
            legacy: GUI,
        },
    )
    .map_err(|_| "legacy environment verification failed")?;
    // The Windows fixture checks real bytes via the same plan, without
    // simulating Unix ownership, modes or launchd.
    #[cfg(not(unix))]
    let _ = (h, mode);
    Ok(())
}
pub(super) fn entry(args: &[OsString]) -> ExitCode {
    let apply = match args {
        [flag] if flag == "--plan" => false,
        [flag] if flag == "--apply" => true,
        _ => {
            eprintln!("core-site install --plan | --apply");
            return ExitCode::from(20);
        }
    };
    match host().and_then(|h| install(&h, apply, postgres::configure)) {
        Ok(v) => {
            println!("{v}");
            ExitCode::SUCCESS
        }
        Err(reason) => {
            eprintln!("{}", json!({"install_error":reason}));
            ExitCode::from(20)
        }
    }
}
