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
#[path = "setup/layout.rs"]
mod layout;
#[path = "setup/objects.rs"]
mod objects;
#[path = "setup/postgres.rs"]
pub(super) mod postgres;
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
const GUI: u32 = 501;
const ROOT: u32 = 0;
const ISSUER: &str = "https://user.nexorai.com.cn";
const LABEL: &str = "cn.nexorai.nexbot-core";

pub(super) struct Host {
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
    let origin = std::env::var("NEX_CORE_PUBLIC_ORIGIN").map_err(|_| "NEX_CORE_PUBLIC_ORIGIN")?;
    Ok(Host {
        base: BASE.into(),
        home: desktop.dir,
        node: "/usr/local/bin/node".into(),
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

fn preserve_cut(base: &Path) -> Result<bool> {
    let dir = base.join("control");
    if !dir.try_exists().map_err(|_| "control metadata")? || no_journal(&dir) {
        return Ok(false);
    }
    check_node(&dir, true, ROOT, 0o700)?;
    check_node(&dir.join("handoff.db"), false, ROOT, 0o600)?;
    let state = crate::switch::Journal::read(&dir)
        .map_err(|_| "cannot verify handoff, existing settings retained")?;
    Ok(state.pending || state.next != crate::switch::Step::Complete || !state.preserved)
}

pub(super) fn install(
    h: &Host,
    apply: bool,
    db: impl FnOnce(&Host, &layout::Identities, bool) -> Result<()>,
) -> Result<Value> {
    if [h.edge, h.work, h.pg, GUI, ROOT]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        != 5
        || !h.origin.strip_prefix("https://").is_some_and(|v| {
            !v.is_empty()
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
        })
    {
        return Err("invalid service identities or origin".into());
    }
    let mode = if apply { "apply" } else { "plan" };
    if preserve_cut(&h.base)? {
        return Ok(
            json!({"mode":mode,"create":[],"preserved":true,"message":"正在切换，已保留","paths":["control/site.json","config/pg17/pg_hba.conf"]}),
        );
    }
    let mut plan = Plan::new(&h.base);
    let (ids, peers) = layout::assemble(h, &mut plan)?;
    let changes = plan.review()?;
    let preview = plan.preflight.clone();
    let fix_acl = plan.repair_acl;
    if apply {
        let publish = plan.take_publication();
        plan.apply()?;
        point("before database")?;
        db(h, &ids, true)?;
        point("after database")?;
        publish.apply()?;
    } else {
        db(h, &ids, false)?;
    }
    Ok(
        json!({"mode":if apply {"apply"} else {"plan"},"create":changes,
        "accounts":ids.accounts.len(),"peer_mappings":peers,"preflight":preview,"repair_legacy_acl":fix_acl,"export_job":"load and enable",
        "postgres":["dedicated PG17 source","isolated restore cluster","peer mappings","two import roles","privilege verification","all peer logins and unauthorized peer denial"],
        "business_service_start":false,"pg_start_if_needed":apply}),
    )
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
