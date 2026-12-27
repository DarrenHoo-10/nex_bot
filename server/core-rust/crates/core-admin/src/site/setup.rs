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
mod postgres;
use objects::{Plan, check_node, file, private_key};

type Result<T> = std::result::Result<T, String>;
const BASE: &str = "/Users/Shared/nexbot-local";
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
    let clients = Group::from_name("_nex_pg_clients")
        .ok()
        .flatten()
        .ok_or("missing _nex_pg_clients")?;
    for name in ["_nex_edge", "_nex_work", "_nex_pg", "_nex_shadow"] {
        let result = std::process::Command::new("/usr/bin/id")
            .args(["-G", name])
            .output()
            .map_err(|_| "group membership")?;
        if !result.status.success()
            || !String::from_utf8_lossy(&result.stdout)
                .split_whitespace()
                .any(|id| id.parse::<u32>() == Ok(clients.gid.as_raw()))
        {
            return Err(format!("missing _nex_pg_clients membership for {name}"));
        }
    }
    let origin = std::env::var("NEX_CORE_PUBLIC_ORIGIN").map_err(|_| "NEX_CORE_PUBLIC_ORIGIN")?;
    Ok(Host {
        base: BASE.into(),
        home: desktop.dir,
        node: "/usr/local/bin/node".into(),
        desktop: desktop.name,
        edge: uid("_nex_edge")?,
        work: uid("_nex_work")?,
        pg: uid("_nex_pg")?,
        clients: clients.gid.as_raw(),
        origin,
    })
}
#[cfg(not(unix))]
fn host() -> Result<Host> {
    Err(format!("host install only on macOS under {BASE}"))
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
    let mut plan = Plan::new(&h.base);
    let (ids, peers) = layout::assemble(h, &mut plan)?;
    let changes = plan.review()?;
    if apply {
        plan.apply()?;
    }
    db(h, &ids, apply)?;
    Ok(
        json!({"mode":if apply {"apply"} else {"plan"},"create":changes,
        "accounts":ids.accounts.len(),"peer_mappings":peers,
        "postgres":["dedicated PG17 source","isolated restore cluster","peer mappings","two import roles","privilege verification","controller and unsealed import socket checks"],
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
