//! Narrow, read-only local controller protocol. There are no endpoint,
//! query, credential, account-selection or business payload fields here.
pub mod children;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub const INSPECT: &str = "/v1/health/inspect";
pub const MAX_REQUEST: usize = 16 * 1024;
pub const FRESH_MS: i64 = 5000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    pub version: u8,
    pub request_id: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub boot: Uuid,
    pub release: String,
    pub edge: Uuid,
    pub wid: Uuid,
    pub listener_pid: u32,
    pub root_observation: RootObservation,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootObservation {
    #[serde(
        default,
        deserialize_with = "challenge",
        skip_serializing_if = "Option::is_none"
    )]
    pub sample_id: Option<Uuid>,
    pub version: u8,
    pub request_id: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub boot: Uuid,
    pub release: String,
    pub observed_ms: i64,
    pub listener_pid: u32,
    pub gateway_pid: u32,
    #[serde(deserialize_with = "explicit_optional")]
    pub workspace_pid: Option<u32>,
    pub node_pid: u32,
    pub postgres_pid: u32,
    pub legacy_primary_handles: u64,
    pub dual_writers: u64,
    #[serde(deserialize_with = "explicit_optional")]
    pub resources: Option<Resources>,
}
fn challenge<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Uuid>, D::Error> {
    let id = Uuid::deserialize(d)?;
    if id.is_nil() {
        return Err(serde::de::Error::custom("empty challenge"));
    }
    Ok(Some(id))
}
fn explicit_optional<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(d)
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    pub snapshot: String,
    pub legacy_primary_handles: u64,
    #[serde(deserialize_with = "unique_map")]
    pub usage: BTreeMap<String, u64>,
    #[serde(deserialize_with = "unique_map")]
    pub limits: BTreeMap<String, u64>,
}
pub fn unique_map<'de, D, K, V>(d: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    K: Deserialize<'de> + Ord,
    V: Deserialize<'de>,
{
    struct Entries<K, V>(std::marker::PhantomData<(K, V)>);
    impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de>> serde::de::Visitor<'de>
        for Entries<K, V>
    {
        type Value = BTreeMap<K, V>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("distinct keys")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut a: A,
        ) -> Result<Self::Value, A::Error> {
            let mut m = BTreeMap::new();
            while let Some((k, v)) = a.next_entry()? {
                if m.insert(k, v).is_some() {
                    return Err(serde::de::Error::custom("duplicate key"));
                }
            }
            Ok(m)
        }
    }
    d.deserialize_map(Entries(std::marker::PhantomData))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fence {
    pub owner_boot: Uuid,
    pub epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Healthy,
    HeldDenied,
    Retired,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub wid: Uuid,
    pub directory: String,
    pub state: State,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Process {
    Healthy,
    Disabled,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Traffic {
    Gateway,
    Node,
    Hold,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measurement {
    pub listener_pid: u32,
    pub traffic: Traffic,
    pub public_writer: Traffic,
    pub primary_writer: Traffic,
    pub node: Process,
    pub gateway: Process,
    pub workspace: Process,
    pub postgres: Process,
    pub permit_live: bool,
    pub node_tasks: u64,
    pub node_outbox: u64,
    pub node_unknown: u64,
    pub wrong_routes: u64,
    pub dual_writers: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    #[serde(
        default,
        deserialize_with = "challenge",
        skip_serializing_if = "Option::is_none"
    )]
    pub sample_id: Option<Uuid>,
    pub version: u8,
    pub request_id: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub boot: Uuid,
    pub release: String,
    pub edge: Uuid,
    pub wid: Uuid,
    pub observed_ms: i64,
    pub measurement: Measurement,
    pub edge_fence: Fence,
    #[serde(deserialize_with = "explicit_optional")]
    pub workspace_fence: Option<Fence>,
    #[serde(
        default,
        deserialize_with = "children::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_children: Option<children::Children>,
    pub primary_status: u16,
    pub accounts: Vec<Account>,
}
pub fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
impl Inspect {
    pub fn valid(&self) -> bool {
        let root = &self.root_observation;
        let mut pids = BTreeSet::new();
        root.version == 1
            && root
                .sample_id
                .is_none_or(|id| !id.is_nil() && id != self.request_id && root.resources.is_some())
            && root.request_id == self.request_id
            && root.cut_id == self.cut_id
            && root.cut_epoch == self.cut_epoch
            && root.boot == self.boot
            && root.release == self.release
            && root.observed_ms > 0
            && root.listener_pid == self.listener_pid
            && root.gateway_pid == self.listener_pid
            && [
                Some(root.gateway_pid),
                root.workspace_pid,
                Some(root.node_pid),
                Some(root.postgres_pid),
            ]
            .into_iter()
            .flatten()
            .all(|pid| pid > 0 && pids.insert(pid))
            && root.resources.is_some() == root.sample_id.is_some()
            && root.resources.as_ref().is_none_or(|r| {
                r.legacy_primary_handles == root.legacy_primary_handles
                    && digest(&r.snapshot)
                    && !r.usage.is_empty()
                    && r.usage.keys().eq(r.limits.keys())
                    && r.limits.iter().all(|(name, limit)| {
                        !name.trim().is_empty()
                            && *limit > 0
                            && r.usage.get(name).is_some_and(|n| n <= limit)
                    })
            })
            && self.version == 1
            && self.listener_pid != 0
            && self.edge != self.wid
            && self.cut_epoch > 0
            && self.cut_epoch <= i64::MAX as u64
            && digest(&self.release)
            && [self.request_id, self.cut_id, self.boot, self.edge, self.wid]
                .iter()
                .all(|i| !i.is_nil())
    }
}
impl Health {
    pub fn matches(&self, req: &Inspect, frozen: &BTreeMap<Uuid, String>, now: i64) -> bool {
        let m = &self.measurement;
        let fence_ok = |f: &Fence| !f.owner_boot.is_nil() && f.epoch > 0;
        let mut dirs = BTreeSet::new();
        req.valid()
            && self.sample_id == req.root_observation.sample_id
            && self.observed_ms >= req.root_observation.observed_ms
            && (0..=FRESH_MS).contains(&now.saturating_sub(req.root_observation.observed_ms))
            && self.workspace_fence.is_some() == req.root_observation.workspace_pid.is_some()
            && self.workspace_children.as_ref().is_none_or(|proof| {
                req.root_observation.workspace_pid.is_some_and(|pid| {
                    proof.matches(pid, None)
                        && proof.children.iter().all(|p| {
                            ![
                                req.listener_pid,
                                req.root_observation.postgres_pid,
                                req.root_observation.node_pid,
                            ]
                            .contains(&p.pid)
                        })
                })
            })
            && req.root_observation.dual_writers == 0
            && req.root_observation.legacy_primary_handles == 0
            && self.version == req.version
            && self.request_id == req.request_id
            && self.cut_id == req.cut_id
            && self.cut_epoch == req.cut_epoch
            && self.boot == req.boot
            && self.release == req.release
            && self.edge == req.edge
            && self.wid == req.wid
            && self.observed_ms > 0
            && (0..=FRESH_MS).contains(&now.saturating_sub(self.observed_ms))
            && m.listener_pid == req.listener_pid
            && m.traffic == Traffic::Gateway
            && m.public_writer == Traffic::Gateway
            && m.permit_live
            && m.gateway == Process::Healthy
            && m.postgres == Process::Healthy
            && m.node == Process::Healthy
            && m.wrong_routes == 0
            && m.dual_writers == 0
            && fence_ok(&self.edge_fence)
            && match (
                &self.workspace_fence,
                self.primary_status,
                m.primary_writer,
                m.workspace,
            ) {
                (Some(w), 200, Traffic::Gateway, Process::Healthy) => fence_ok(w),
                (None, 503, Traffic::Hold, Process::Disabled) => true,
                _ => false,
            }
            && self.accounts.len() == frozen.len()
            && self.accounts.iter().zip(frozen).all(|(a, (wid, dir))| {
                &a.wid == wid
                    && !wid.is_nil()
                    && *wid != self.edge
                    && *wid != self.wid
                    && &a.directory == dir
                    && digest(dir)
                    && dirs.insert(dir)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controller_health_v1_round_trip_distinguishes_status_from_refresh() {
        let sample: serde_json::Value =
            serde_json::from_str(include_str!("../../../fixtures/switch/health-v1.json")).unwrap();
        let mut q: Inspect = serde_json::from_value(sample["request"].clone()).unwrap();
        let mut reply: Health = serde_json::from_value(sample["response"].clone()).unwrap();
        assert_eq!(serde_json::to_value(&q).unwrap(), sample["request"]);
        assert_eq!(serde_json::to_value(&reply).unwrap(), sample["response"]);
        let frozen = reply
            .accounts
            .iter()
            .map(|row| (row.wid, row.directory.clone()))
            .collect();
        assert!(reply.matches(&q, &frozen, reply.observed_ms));
        let root = &mut q.root_observation;
        root.resources = Some(Resources {
            snapshot: "f".repeat(64),
            legacy_primary_handles: 0,
            usage: BTreeMap::from([("rss".into(), 1)]),
            limits: BTreeMap::from([("rss".into(), 2)]),
        });
        assert!(!q.valid());
        q.root_observation.sample_id = Some(Uuid::from_u128(77));
        assert!(!reply.matches(&q, &frozen, reply.observed_ms));
        reply.sample_id = q.root_observation.sample_id;
        assert!(reply.matches(&q, &frozen, reply.observed_ms));
        q.root_observation.sample_id = Some(Uuid::from_u128(78));
        assert!(!reply.matches(&q, &frozen, reply.observed_ms));
        q.root_observation
            .resources
            .as_mut()
            .unwrap()
            .usage
            .insert("rss".into(), 3);
        assert!(!q.valid());
    }
    #[test]
    fn inspect_matches_only_a_live_workspace_and_distinct_real_children() {
        let sample: serde_json::Value =
            serde_json::from_str(include_str!("../../../fixtures/switch/health-v1.json")).unwrap();
        let q: Inspect = serde_json::from_value(sample["request"].clone()).unwrap();
        let mut reply: Health = serde_json::from_value(sample["response"].clone()).unwrap();
        let frozen = reply
            .accounts
            .iter()
            .map(|r| (r.wid, r.directory.clone()))
            .collect();
        let base = "/Users/Shared/nexbot-local";
        let pid = q.root_observation.workspace_pid.unwrap();
        reply.workspace_children = Some(children::Children {
            workspace_pid: pid,
            children: vec![children::Child {
                pid: 71115,
                kind: children::Kind::Maintenance,
                argv: vec![
                    format!("{base}/node/bin/node"),
                    format!("{base}/current/server/core-rust/pi-runner/index.ts"),
                ],
            }],
        });
        let raw = serde_json::to_value(&reply).unwrap();
        assert_eq!(raw["workspace_children"]["workspace_pid"], pid);
        assert_eq!(
            raw["workspace_children"]["children"][0]["kind"],
            "maintenance"
        );
        let mut parsed: Health = serde_json::from_value(raw).unwrap();
        assert!(parsed.matches(&q, &frozen, parsed.observed_ms));
        parsed.workspace_children.as_mut().unwrap().workspace_pid += 100;
        assert!(!parsed.matches(&q, &frozen, parsed.observed_ms));
        parsed.workspace_children.as_mut().unwrap().workspace_pid = pid;
        for other in [
            q.listener_pid,
            q.root_observation.node_pid,
            q.root_observation.postgres_pid,
        ] {
            parsed.workspace_children.as_mut().unwrap().children[0].pid = other;
            assert!(!parsed.matches(&q, &frozen, parsed.observed_ms));
        }
        reply.workspace_fence = None;
        assert!(!reply.matches(&q, &frozen, reply.observed_ms));
    }
    #[test]
    fn duplicate_resource_names_null_challenges_and_unknown_root_fields_are_rejected() {
        let duplicate = r#"{"snapshot":"abc","legacy_primary_handles":0,"usage":{"cpu":2,"cpu":3},"limits":{"cpu":4}}"#;
        assert!(serde_json::from_str::<Resources>(duplicate).is_err());
        let raw = r#"{"version":1,"request_id":"00000000-0000-0000-0000-000000000001",
            "cut_id":"00000000-0000-0000-0000-000000000002","cut_epoch":2,
            "boot":"00000000-0000-0000-0000-000000000003","release":"a","observed_ms":50,
            "listener_pid":21,"gateway_pid":21,"workspace_pid":null,"node_pid":10,"postgres_pid":16,
            "legacy_primary_handles":0,"dual_writers":0,"resources":null}"#;
        let parse = |text: &str| serde_json::from_str::<RootObservation>(text);
        assert_eq!(parse(raw).unwrap().sample_id, None);
        for extra in [
            r#""sample_id":null,"#,
            r#""sample_id":"00000000-0000-0000-0000-000000000000","#,
            r#""unknown":0,"#,
            r#""observed_ms":50,"#,
        ] {
            assert!(parse(&raw.replacen('{', &format!("{{{extra}"), 1)).is_err());
        }
    }
}

// Both internal listeners accept one fixed read-only query from G. N uses
// the existing body-bound legacy command; W has a separate route from
// the transient cutover writer.
pub const NODE_PATH: &str = "/internal/legacy/health";
pub const WORK_PATH: &str = "/internal/workspace/health";
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Query {
    #[serde(
        default,
        deserialize_with = "children::requested",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace: Option<children::Round>,
    pub version: u8,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub release: String,
    pub request_id: Uuid,
}
impl Query {
    pub fn new(q: &Inspect, request_id: Uuid) -> Self {
        Self {
            workspace: None,
            version: 1,
            cut_id: q.cut_id,
            cut_epoch: q.cut_epoch,
            release: q.release.clone(),
            request_id,
        }
    }
}
#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeState {
    Healthy,
    Isolated,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NodeAccount {
    pub wid: Uuid,
    pub directory: String,
    pub state: NodeState,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct NodeReply {
    pub version: u8,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub release: String,
    pub request_id: Uuid,
    pub observed_ms: i64,
    pub pid: u32,
    pub tasks: u64,
    pub outbox: u64,
    pub unknown: u64,
    pub accounts: Vec<NodeAccount>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WorkReply {
    #[serde(deserialize_with = "children::round")]
    pub round: children::Round,
    #[serde(
        default,
        deserialize_with = "children::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_children: Option<children::Children>,
    pub version: u8,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub release: String,
    pub request_id: Uuid,
    pub observed_ms: i64,
    pub pid: u32,
    pub wid: Uuid,
    pub core_id: String,
    pub fence: Fence,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignedReply {
    pub body: String,
    pub proof: String,
}
