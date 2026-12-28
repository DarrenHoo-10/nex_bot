//! Business checks for the local first-cut supervisor. The command never
//! consumes user credentials or accepts destinations on stdin.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::ExitCode,
    time::Duration,
};
use tokio::time::timeout;
use uuid::Uuid;

mod admission;
mod business;
#[cfg(unix)]
pub(crate) mod endpoint;
mod local;
mod node_facts;
#[cfg(test)]
mod tests;

use local::Local;
type Result<T> = std::result::Result<T, &'static str>;
const INPUT: &str = "invalid controller context";
const LIVE: &str = "local measurement unavailable";
const CLEAN: &str = "probe cleanup unconfirmed";

pub const COMMANDS: &[crate::Command] = &[crate::Command {
    name: "probes",
    run: command,
}];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Inspect,
    Observe,
    Admission,
}

#[derive(Clone, Copy, Deserialize, Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Traffic {
    Node,
    Gateway,
    Hold,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Context {
    version: u8,
    root: PathBuf,
    batch_root: PathBuf,
    cut_id: Uuid,
    cut_epoch: u64,
    epoch: u64,
    rollback_id: Option<Uuid>,
    release: String,
    step: String,
    wid: Uuid,
    edge: Uuid,
    pg_system_id: Option<i64>,
    // Null is a positive statement from an unallocated rollback. Omission
    // must never turn a malformed caller into that exception.
    #[serde(deserialize_with = "Option::deserialize")]
    database_oid: Option<i64>,
    #[serde(default, deserialize_with = "account_map")]
    quarantined_accounts: BTreeMap<Uuid, String>,
    primary_started: bool,
    snapshot: Option<String>,
    #[serde(deserialize_with = "account_map")]
    accounts: BTreeMap<Uuid, String>,
    // Only inspect when traffic="node". site/system.rs supplies one fresh
    // sample from the listener, launch job, process and writer checks:
    // node_facts = {cut_id,epoch,observed_ms,listener_pid,node_job_pid,
    //   node,gateway,workspace,postgres,primary_writer,public_writer,permit_live,
    //   node_tasks,node_outbox,node_unknown,other_accounts_healthy,
    //   quarantined_accounts_denied}. All fields are required. Process and
    // writer strings use the same snake_case spelling as switch::Health.
    node_facts: Option<node_facts::Sample>,
    listener_pid: Option<u32>,
    probe_uid: Option<u32>,
    traffic: Option<Traffic>,
    backup_hash: Option<String>,
    pg_hash: Option<String>,
}

// Reject duplicate keys before serde could collapse two frozen entries.
fn account_map<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<Uuid, String>, D::Error> {
    struct Accounts;
    impl<'de> serde::de::Visitor<'de> for Accounts {
        type Value = BTreeMap<Uuid, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("frozen account map")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut input: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut entries = BTreeMap::new();
            while let Some((id, name)) = input.next_entry()? {
                if entries.insert(id, name).is_some() {
                    return Err(serde::de::Error::custom(INPUT));
                }
            }
            Ok(entries)
        }
    }
    d.deserialize_map(Accounts)
}

fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}
fn now() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}
fn require(condition: bool, error: &'static str) -> Result<()> {
    condition.then_some(()).ok_or(error)
}

impl Context {
    fn unallocated_return(&self, action: Action) -> Result<()> {
        use crate::switch::{Journal, Phase, Step};
        require(
            action == Action::Inspect
                && self.traffic == Some(Traffic::Node)
                && self.rollback_id.is_some()
                && self.pg_system_id.is_none()
                && !self.primary_started
                && self.snapshot.is_none()
                && self.accounts.is_empty()
                && self.quarantined_accounts.is_empty()
                && matches!(self.step.as_str(), "start_node" | "preserve" | "complete"),
            INPUT,
        )?;
        // No PG identity exists to authenticate this case. Bind to the current
        // checksummed handoff, including the real return generation and phase.
        local::protected(&self.root, true)?;
        local::protected(&self.root.join("handoff.db"), false)?;
        let state = Journal::read(&self.root).map_err(|_| INPUT)?;
        require(
            !state.database_attempted
                && state.database_oid.is_none()
                && state.pg_system_id.is_none()
                && !state.switched
                && !state.pg_touched
                && state.primary.is_none()
                && state.accounts.is_empty()
                && self.cut_id == state.cut_id
                && self.rollback_id == state.rollback_id
                && self.cut_epoch == state.cut_epoch
                && self.epoch == state.epoch()
                && self.wid == state.wid
                && self.edge == state.edge
                && self.release == state.release
                && match state.next {
                    Step::StartNode => {
                        self.step == "start_node" && state.phase == Phase::Hold && state.pending
                    }
                    Step::Preserve => {
                        self.step == "preserve"
                            && state.phase == Phase::NodeActive
                            && state.returned_ms.is_some()
                    }
                    Step::Complete => {
                        self.step == "complete"
                            && state.phase == Phase::NodeActive
                            && !state.pending
                            && state.returned_ms.is_some()
                    }
                    _ => false,
                },
            INPUT,
        )
    }

    fn validate(&self, action: Action) -> Result<()> {
        let ids = BTreeSet::from([self.wid, self.edge, self.cut_id]);
        let mut names = BTreeSet::new();
        require(
            self.version == 2
                && self.cut_epoch > 0
                && self
                    .cut_epoch
                    .checked_add(u64::from(self.rollback_id.is_some()))
                    == Some(self.epoch)
                && ids.len() == 3
                && !ids.contains(&Uuid::nil())
                && self
                    .rollback_id
                    .is_none_or(|id| !id.is_nil() && !ids.contains(&id))
                && self.root.is_absolute()
                && !self
                    .root
                    .components()
                    .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
                && self.batch_root == self.root.join(self.cut_id.to_string())
                && valid_hash(&self.release)
                && self.pg_system_id != Some(0)
                && self
                    .quarantined_accounts
                    .keys()
                    .all(|id| !self.accounts.contains_key(id))
                && self.snapshot.as_deref().is_none_or(valid_hash)
                && self.node_facts.is_some()
                    == (action == Action::Inspect && self.traffic == Some(Traffic::Node))
                && self
                    .accounts
                    .iter()
                    .chain(&self.quarantined_accounts)
                    .all(|(id, name)| {
                        !id.is_nil()
                            && !ids.contains(id)
                            && Some(*id) != self.rollback_id
                            && valid_hash(name)
                            && names.insert(name)
                    }),
            INPUT,
        )?;
        match self.database_oid {
            Some(oid) => require((1..=i64::from(u32::MAX)).contains(&oid), INPUT)?,
            None => self.unallocated_return(action)?,
        }
        let normal = self.rollback_id.is_none() && self.pg_system_id.is_some();
        let no_listener = self.listener_pid.is_none() && self.traffic.is_none();
        let no_backup = self.backup_hash.is_none() && self.pg_hash.is_none();
        let gateway = action == Action::Observe
            || (action == Action::Inspect && self.traffic == Some(Traffic::Gateway));
        require(self.probe_uid.is_some() == gateway, INPUT)?;
        require(
            match action {
                Action::Inspect => {
                    no_backup
                        && !self.step.is_empty()
                        && self.listener_pid.is_some_and(|p| p > 1)
                        && matches!(self.traffic, Some(Traffic::Node | Traffic::Gateway))
                }
                Action::Observe => {
                    normal
                        && no_listener
                        && no_backup
                        && self.step == "observe"
                        && self.primary_started
                        && self.snapshot.is_some()
                }
                Action::Admission => {
                    normal
                        && no_listener
                        && self.step == "preflight"
                        && !self.primary_started
                        && self.snapshot.is_none()
                        && self.backup_hash.as_deref().is_some_and(valid_hash)
                        && self.pg_hash.as_deref().is_some_and(valid_hash)
                }
            },
            INPUT,
        )
    }
}

fn decode<T: serde::de::DeserializeOwned>(input: impl Read) -> Result<T> {
    let mut data = Vec::new();
    const LIMIT: u64 = 1 << 20;
    input
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| INPUT)?;
    require(data.len() <= LIMIT as usize, INPUT)?;
    serde_json::from_slice(&data).map_err(|_| INPUT)
}

#[cfg(test)]
pub(crate) fn validate_wire(action: &str, bytes: &[u8]) -> Result<Option<Value>> {
    let ctx: Context = decode(bytes)?;
    let action = match action {
        "inspect" => Action::Inspect,
        "observe" => Action::Observe,
        "admission" => Action::Admission,
        _ => return Err(INPUT),
    };
    ctx.validate(action)?;
    if ctx.traffic == Some(Traffic::Node) {
        return probe(&ctx, action).map(Some);
    }
    Ok(None)
}

pub fn command(args: &[OsString]) -> ExitCode {
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("first-cut probe refused ({reason})");
            ExitCode::FAILURE
        }
    }
}
fn run(args: &[OsString]) -> Result<()> {
    let action = match args {
        [s] if s == "inspect" => Action::Inspect,
        [s] if s == "observe" => Action::Observe,
        [s] if s == "admission" => Action::Admission,
        _ => return Err(INPUT),
    };
    let ctx: Context = decode(std::io::stdin().lock())?;
    let value = probe(&ctx, action)?;
    let mut output = std::io::stdout().lock();
    serde_json::to_writer(&mut output, &value).map_err(|_| "output unavailable")?;
    output
        .write_all(b"\n")
        .and_then(|_| output.flush())
        .map_err(|_| "output unavailable")
}

fn probe(ctx: &Context, action: Action) -> Result<Value> {
    ctx.validate(action)?;
    if action == Action::Admission {
        return admission::read(ctx);
    }
    if ctx.traffic == Some(Traffic::Node) {
        return node_facts::health(ctx);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| LIVE)?;
    runtime.block_on(async {
        let client = Local::connect(ctx)?;
        execute(&client, action).await
    })
}

async fn execute(client: &Local<'_>, action: Action) -> Result<Value> {
    let ctx = client.ctx;
    ctx.validate(action)?;
    require(
        action != Action::Admission && ctx.traffic != Some(Traffic::Node),
        INPUT,
    )?;
    // Timeout cancels in-flight reads first. Cleanup has a separate budget
    // and uses the preallocated run id even if the opening response was lost.
    let result = timeout(Duration::from_secs(7), business::check(client, action)).await;
    timeout(Duration::from_secs(2), client.cleanup())
        .await
        .map_err(|_| CLEAN)??;
    result.map_err(|_| "business deadline exceeded")?
}
