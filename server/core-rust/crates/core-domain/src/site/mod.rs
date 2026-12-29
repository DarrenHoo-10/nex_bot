pub mod account;
pub mod config;
pub mod proof;
pub mod release;
pub mod sampling;
pub mod speech;
// The launch permit grants the service role. The optional one-shot probe
// window can only shorten its lifetime and never grants a writer lease.
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;
pub const LOCAL: &str = "/Users/Shared/nexbot-local";
pub const DRILL: &str = "/Users/Shared/nexbot-drill";
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Mode {
    Gateway,
    Workspace,
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Role {
    Edge,
    Workspace,
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Permit {
    pub mode: Mode,
    pub cut_id: Uuid,
    pub epoch: u64,
    pub host_boot: Uuid,
    pub boot: Uuid,
}
impl Permit {
    pub fn parse(raw: &[u8], role: Role, host: Uuid) -> Option<Self> {
        let line = std::str::from_utf8(raw).ok()?.strip_suffix('\n')?;
        if line.bytes().any(|b| !(32..=126).contains(&b)) {
            return None;
        }
        let mut fields = line.split(' ');
        let mode = match fields.next()? {
            "gateway" if role == Role::Edge => Mode::Gateway,
            "workspace" => Mode::Workspace,
            _ => return None,
        };
        let id = |s: &str| {
            let id = Uuid::parse_str(s).ok()?;
            (!id.is_nil() && s.len() == 36).then_some(id)
        };
        let cut_id = id(fields.next()?)?;
        let epoch = fields.next()?;
        if !epoch.bytes().all(|v| v.is_ascii_digit()) {
            return None;
        }
        let epoch = epoch.parse::<i64>().ok()?;
        let host_boot = id(fields.next()?)?;
        let boot = id(fields.next()?)?;
        if epoch <= 0 || host_boot != host || fields.next().is_some() {
            return None;
        }
        Some(Self {
            mode,
            cut_id,
            epoch: epoch as u64,
            host_boot,
            boot,
        })
    }
    pub fn continues(&self, other: &Self) -> bool {
        self.cut_id == other.cut_id
            && self.epoch == other.epoch
            && self.host_boot == other.host_boot
            && self.boot == other.boot
            && !(self.mode == Mode::Workspace && other.mode == Mode::Gateway)
    }
}
pub fn base(permit: &Path) -> Option<PathBuf> {
    [LOCAL, DRILL]
        .map(PathBuf::from)
        .into_iter()
        .find(|p| p.join("permits/first-cut").as_os_str() == permit.as_os_str())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Open,
    Closing,
    Closed,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    version: u8,
    cut_id: Uuid,
    cut_epoch: u64,
    host_boot: Uuid,
    boot: Uuid,
    issued_ms: i64,
    probe_deadline_ms: i64,
    state: Phase,
}
/// Maximum correction relative to the highest clock reading, never an extension.
pub const CLOCK_TOLERANCE_MS: i64 = 5_000;
impl Window {
    fn parse(raw: &[u8], permit: &Permit, now: i64) -> Option<Self> {
        if raw.len() > 1024 || raw.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
            return None;
        }
        let w: Self = serde_json::from_slice(raw).ok()?;
        (w.version == 1
            && w.cut_id == permit.cut_id
            && w.cut_epoch == permit.epoch
            && w.host_boot == permit.host_boot
            && w.boot == permit.boot
            && w.issued_ms > 0
            && now > 0
            && w.issued_ms <= now.saturating_add(CLOCK_TOLERANCE_MS)
            && (w.state == Phase::Closed || w.probe_deadline_ms > now)
            && (1..=900_000).contains(&w.probe_deadline_ms.checked_sub(w.issued_ms)?))
        .then_some(w)
    }
}
/// A closed window is terminal for this process, even if a file is replaced.
pub struct WindowGuard {
    permit: Permit,
    issued: i64,
    deadline: i64,
    until: Instant,
    latest_ms: i64,
    phase: Option<Phase>,
}
impl WindowGuard {
    pub fn at_start(permit: Permit, raw: &[u8], now: i64, at: Instant) -> Option<Self> {
        let w = Window::parse(raw, &permit, now)?;
        if w.state == Phase::Closed {
            return None;
        }
        let until = at.checked_add(Duration::from_millis(
            (w.probe_deadline_ms - now.max(w.issued_ms)) as u64,
        ))?;
        Some(Self {
            permit,
            issued: w.issued_ms,
            deadline: w.probe_deadline_ms,
            until,
            latest_ms: now,
            phase: Some(w.state),
        })
    }
    pub fn issued_ms(&self) -> i64 {
        self.issued
    }
    pub fn deadline_ms(&self) -> i64 {
        self.deadline
    }
    /// A failed read or lost binding terminates admission irreversibly, but
    /// is never evidence that the controller persisted the Closed marker.
    pub fn observe(&mut self, raw: &[u8], now: i64, at: Instant) -> Option<Phase> {
        let prior = self.phase?;
        self.phase = Window::parse(raw, &self.permit, now)
            .filter(|w| {
                w.issued_ms == self.issued
                    && w.probe_deadline_ms == self.deadline
                    && now.saturating_add(CLOCK_TOLERANCE_MS) >= self.latest_ms
                    && match w.state {
                        // A sleeping reader may see the original seal late. It
                        // grants no time and does not establish a shutdown ACK.
                        Phase::Closed => matches!(prior, Phase::Closing | Phase::Closed),
                        _ => w.state >= prior && at < self.until,
                    }
            })
            .map(|w| w.state);
        self.latest_ms = self.latest_ms.max(now);
        self.phase
    }
    pub fn phase(&mut self, raw: &[u8], now: i64, at: Instant) -> Phase {
        self.observe(raw, now, at)
            .filter(|_| now >= self.issued)
            .unwrap_or(Phase::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn ids() -> Permit {
        Permit {
            mode: Mode::Gateway,
            cut_id: Uuid::from_u128(3),
            epoch: 8,
            host_boot: Uuid::from_u128(4),
            boot: Uuid::from_u128(5),
        }
    }
    fn raw(p: Permit, state: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({"version":1,"cut_id":p.cut_id,"cut_epoch":p.epoch,"boot":p.boot,
               "host_boot":p.host_boot,"issued_ms":1_000,"probe_deadline_ms":901_000,"state":state})).unwrap()
    }
    #[test]
    fn only_an_observed_closing_can_witness_the_pinned_controller_seal() {
        let at = Instant::now();
        let late = at + Duration::from_secs(901);
        let p = ids();
        let open = raw(p, "open");
        let closing = raw(p, "closing");
        let closed = raw(p, "closed");
        let fresh = || WindowGuard::at_start(p, &open, 1500, at).unwrap();
        let draining = || {
            let mut w = fresh();
            assert_eq!(w.observe(&closing, 2000, at), Some(Phase::Closing));
            w
        };
        let mut w = draining();
        assert_eq!(w.observe(&closed, 901_100, late), Some(Phase::Closed));
        assert_eq!(w.observe(&closed, 901_101, late), Some(Phase::Closed));
        assert_eq!(w.observe(&open, 901_102, late), None);
        assert_eq!(fresh().observe(&closed, 2000, at), None);
        assert!(WindowGuard::at_start(p, &closed, 3000, at).is_none());
        let mut expired = draining();
        assert!(expired.observe(&closing, 901_000, late).is_none());
        assert!(expired.observe(&closed, 901_100, late).is_none());
        let replace = |name: &str, v: Value| {
            let mut item: Value = serde_json::from_slice(&closed).unwrap();
            item[name] = v;
            serde_json::to_vec(&item).unwrap()
        };
        for bad in [
            Vec::new(),
            b"{".to_vec(),
            open.clone(),
            replace("issued_ms", json!(1001)),
            replace("probe_deadline_ms", json!(901_001)),
            replace("host_boot", json!(Uuid::new_v4())),
            replace("boot", json!(Uuid::new_v4())),
            replace("cut_id", json!(Uuid::new_v4())),
            replace("cut_epoch", json!(9)),
        ] {
            let mut w = draining();
            assert_eq!(w.observe(&bad, 2100, at), None);
            assert_eq!(w.observe(&closed, 2200, at), None);
        }
    }

    #[test]
    fn launch_clock_tolerates_skew_without_early_access_or_a_sliding_deadline() {
        let p = ids();
        let start = Instant::now();
        let raw = raw(p, "open");
        let make = |now| WindowGuard::at_start(p, &raw, now, start);
        let mut early = make(999).unwrap();
        assert_eq!(early.phase(&raw, 999, start), Phase::Closed);
        assert_eq!(early.phase(&raw, 1000, start), Phase::Open);
        assert_eq!(early.phase(&raw, 999, start), Phase::Closed);
        assert_eq!(early.phase(&raw, 1001, start), Phase::Open);
        let mut actual = make(12_000).unwrap();
        for at in [12_000, 11_999, 9_000, 7_000] {
            assert_eq!(actual.phase(&raw, at, start), Phase::Open);
        }
        assert_eq!(actual.phase(&raw, 6999, start), Phase::Closed);
        assert_eq!(actual.observe(&raw, 12_000, start), None);
        assert_eq!(
            early.observe(&raw, 900_999, start + Duration::from_secs(900)),
            None
        );
        assert_eq!(make(1000).unwrap().observe(&raw, 901_000, start), None);
        let mut future: Value = serde_json::from_slice(&raw).unwrap();
        future["issued_ms"] = json!(10_000);
        let bytes = serde_json::to_vec(&future).unwrap();
        assert!(WindowGuard::at_start(p, &bytes, 4999, start).is_none());
        let mut first = WindowGuard::at_start(p, &bytes, 5000, start).unwrap();
        assert_eq!(first.phase(&bytes, 5000, start), Phase::Closed);
        assert_eq!(first.phase(&bytes, 10_000, start), Phase::Open);
        assert_eq!(
            first.observe(&bytes, 900_999, start + Duration::from_secs(891)),
            None
        );
    }

    #[test]
    fn service_permit_does_not_regrant_an_expired_or_closed_window() {
        let p = ids();
        let file = format!("gateway {} 8 {} {}\n", p.cut_id, p.host_boot, p.boot);
        assert_eq!(
            Permit::parse(file.as_bytes(), Role::Edge, p.host_boot),
            Some(p)
        );
        assert!(Permit::parse(file.as_bytes(), Role::Workspace, p.host_boot).is_none());
        assert!(Permit::parse(file.as_bytes(), Role::Edge, Uuid::new_v4()).is_none());
        let running = Permit::parse(
            file.replace("gateway", "workspace").as_bytes(),
            Role::Edge,
            p.host_boot,
        )
        .unwrap();
        assert!(p.continues(&running));
        assert!(!running.continues(&p));
        assert!(!p.continues(&Permit {
            boot: Uuid::new_v4(),
            ..p
        }));
        let at = Instant::now();
        let open = raw(p, "open");
        let window = |now| WindowGuard::at_start(p, &open, now, at);
        assert!(window(0).is_none() && window(901_000).is_none());
        assert!(WindowGuard::at_start(p, &raw(p, "closed"), 1500, at).is_none());
        assert!(
            WindowGuard::at_start(
                p,
                &raw(
                    Permit {
                        host_boot: Uuid::new_v4(),
                        ..p
                    },
                    "open"
                ),
                1500,
                at
            )
            .is_none()
        );
        let mut active = window(1500).unwrap();
        assert_eq!(active.phase(&open, 1600, at), Phase::Open);
        assert_eq!(active.phase(&raw(p, "closing"), 1700, at), Phase::Closing);
        assert_eq!(active.phase(&open, 1800, at), Phase::Closed);
        assert_eq!(active.phase(&raw(p, "closing"), 1801, at), Phase::Closed);
        assert_eq!(window(7000).unwrap().phase(&open, 1999, at), Phase::Closed);
        assert_eq!(
            window(900_999)
                .unwrap()
                .phase(&open, 900_999, at + Duration::from_millis(1)),
            Phase::Closed
        );
    }
    #[test]
    fn held_and_active_service_status_require_current_distinct_pids_routes_and_fences() {
        use core_wire::health::{Fence, Health, Inspect, Process, Traffic};
        use std::collections::BTreeMap;
        let p = ids();
        let boot = p.boot;
        let cut = p.cut_id;
        let release = "c".repeat(64);
        let edge = Uuid::new_v4();
        let wid = Uuid::new_v4();
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        let roster = BTreeMap::from([(other, "e".repeat(64))]);
        let mut q:Inspect=serde_json::from_value(json!({"version":1,"request_id":id,"cut_id":cut,"cut_epoch":8,
            "boot":boot,"release":release,"edge":edge,"wid":wid,"listener_pid":31,"root_observation":{
              "version":1,"request_id":id,"cut_id":cut,"cut_epoch":8,"boot":boot,"release":release,"observed_ms":1000,
              "listener_pid":31,"gateway_pid":31,"workspace_pid":null,"node_pid":32,"postgres_pid":33,
              "legacy_primary_handles":0,"dual_writers":0,"resources":null}})).unwrap();
        let mut reply:Health=serde_json::from_value(json!({"version":1,"request_id":id,"cut_id":cut,"cut_epoch":8,
            "boot":boot,"release":release,"edge":edge,"wid":wid,"observed_ms":1001,
            "measurement":{"listener_pid":31,"traffic":"gateway","public_writer":"gateway","primary_writer":"hold",
              "node":"healthy","gateway":"healthy","workspace":"disabled","postgres":"healthy","permit_live":true,
              "node_tasks":1,"node_outbox":0,"node_unknown":0,"wrong_routes":0,"dual_writers":0},
            "edge_fence":{"owner_boot":Uuid::new_v4(),"epoch":4},"workspace_fence":null,"primary_status":503,
            "accounts":[{"wid":other,"directory":"e".repeat(64),"state":"healthy"}]})).unwrap();
        assert!(reply.matches(&q, &roster, 1002));
        assert!(!reply.matches(&q, &roster, 6001));
        q.root_observation.workspace_pid = Some(31);
        assert!(!q.valid());
        q.root_observation.workspace_pid = Some(34);
        assert!(!reply.matches(&q, &roster, 1002));
        reply.workspace_fence = Some(Fence {
            owner_boot: Uuid::new_v4(),
            epoch: 2,
        });
        reply.primary_status = 200;
        reply.measurement.primary_writer = Traffic::Gateway;
        reply.measurement.workspace = Process::Healthy;
        assert!(reply.matches(&q, &roster, 1002));
        reply.measurement.wrong_routes = 1;
        assert!(!reply.matches(&q, &roster, 1002));
        reply.measurement.wrong_routes = 0;
        q.root_observation.dual_writers = 1;
        assert!(!reply.matches(&q, &roster, 1002));
        q.root_observation.dual_writers = 0;
        reply.accounts[0].wid = Uuid::new_v4();
        assert!(!reply.matches(&q, &roster, 1002));
        reply.accounts[0].wid = other;
        reply.boot = Uuid::new_v4();
        assert!(!reply.matches(&q, &roster, 1002));
    }
    #[test]
    fn real_layout_is_pinned_to_role_and_cut_not_local_compose() {
        let p = ids();
        let cut = p.cut_id;
        let base = Path::new(DRILL);
        let file = |part: &str| base.join(part);
        let pg = |role: &str| json!({"socket":file("run/pg"),"port":56432,"database":format!("nexbot_{}",cut.simple()),"role":role});
        let mut g = json!({"wid":Uuid::from_u128(1),"primaryWid":Uuid::from_u128(2),"cutId":cut,"cutEpoch":8,
            "publicOrigin":"https://127.0.0.1:18799","publicCoreId":"synthetic","issuer":config::ISSUER,
            "release":"d".repeat(64),"address":"127.0.0.1:18799","shared_feishu_app_id":null,
            "socket":file("run/edge/edge.sock"),"workspaceSocket":file("run/workspace/workspace.sock"),
            "legacySocket":file(&format!("legacy/cuts/{cut}/legacy.sock")),"uiRoot":file("current/ui"),
            "routingKey":file("config/routes.bin"),"legacyKey":file("config/legacy.bin"),"rootKey":file("config/edge-root.bin"),
            "gToWKey":file("config/edge-g-to-w.bin"),"wToGKey":file("config/edge-w-to-g.bin"),"bridgeKey":file("config/edge-bridge.bin"),
            "postgres":pg("nex_edge"),"protection":file("recovery/edge"),"frozen":{},
            "wecom_inventory":file(&format!("config/wecom-{cut}.json")),"wecom_inventory_sha256":"e".repeat(64)});
        let mut w = json!({"wid":g["primaryWid"],"edge":g["wid"],"origin":g["publicOrigin"],"cutId":cut,"cutEpoch":8,
            "publicCoreId":"synthetic","workspaceCoreId":"synthetic","release":g["release"],"shared_feishu_app_id":null,
            "socket":g["workspaceSocket"],"edgeSocket":g["socket"],"postgres":pg("nex_workspace"),
            "rootKey":file("config/workspace-root.bin"),"protection":file("recovery/workspace"),
            "gToWKey":file("config/workspace-g-to-w.bin"),"wToGKey":file("config/workspace-w-to-g.bin"),
            "bridgeKey":file("config/workspace-bridge.bin")});
        let edge = |v: &Value| {
            serde_json::from_value::<config::Edge>(v.clone()).is_ok_and(|g| g.valid(base, p))
        };
        let workspace = |v: &Value| {
            serde_json::from_value::<config::Workspace>(v.clone()).is_ok_and(|w| {
                w.valid(
                    base,
                    Permit {
                        mode: Mode::Workspace,
                        ..p
                    },
                )
            })
        };
        assert!(edge(&g) && workspace(&w));
        for (name, bad) in [
            ("rootKey", g["rootKey"].clone()),
            ("cutEpoch", json!(1)),
            ("workspaceCoreId", json!("personal")),
            ("postgres", g["postgres"].clone()),
        ] {
            let mut v = w.clone();
            v[name] = bad;
            assert!(!workspace(&v));
        }
        w["incoming"] = json!("override");
        assert!(!workspace(&w));
        g["issuer"] = json!("http://127.0.0.1:1234");
        assert!(!edge(&g));
    }
}
