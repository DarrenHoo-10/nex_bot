//! Run the pinned evidence publisher under the same deadline for both
//! entry points. It reads the current handoff without reacquiring its lock.
use super::*;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Answer {
    pub(super) ok: bool,
    pub(super) reason: Option<Problem>,
    pub(super) run_id: Option<Uuid>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Problem {
    Platform,
    Arguments,
    Config,
    SelfCheck,
    Generation,
    Backup,
    Postgres,
    Live,
    Missing,
    Machine,
    Release,
    Fingerprint,
    SystemId,
    Workspaces,
    Expired,
    Routes,
    Replay,
    Audit,
    Publication,
}

impl Session<'_> {
    pub(super) fn publish_admission(&self, h: &Health) -> Result<()> {
        let s = &self.req.state;
        if s.next != Step::Preflight
            || h.cut_id != s.cut_id
            || h.epoch != s.epoch()
            || h.node_tasks != 0
            || h.node_unknown != 0
            || h.permit_live
            || h.primary_writer != Traffic::Node
            || h.public_writer != Traffic::Node
        {
            return Err(Failure::SingleWriter);
        }
        let publisher = Program {
            path: self.site.supervisor.clone(),
            sha256: self.site.supervisor_sha256.clone(),
        };
        let reply = publisher.raw("admission", Some(&self.req.root), &self.context(), 1024)?;
        let answer: Answer = serde_json::from_slice(&reply).map_err(|_| Failure::Drill)?;
        if !answer.ok || answer.reason.is_some() || answer.run_id.is_some() {
            eprintln!("{}", json!({"admission":answer}));
            return Err(Failure::Drill);
        }
        self.current(false)
    }
}

#[test]
fn preflight_reserves_time_for_evidence_publication() {
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
    s.next = Step::Preflight;
    for verb in ["probe", "perform"] {
        let outer = host::hook_timeout(verb, &s, 300_000, 2_100_000);
        assert!(outer >= Duration::from_secs(450) + program_timeout("admission"));
    }
}
