//! Only the serving Node's actual workspace guard can attest a denial.
//! A deployment without that contract cannot publish a held candidate.
use super::*;
use install::{Pending, PendingState};

/// The adapter must check the installed service artifact and IPC access while
/// stopped. On each request it must authenticate the serving process, obtaining
/// uid and pid independently of the reply. Generic HTTP health is insufficient.
pub(super) trait Guard: Sync {
    fn prepare(&self, ops: &Operations, state: &State) -> Result<String>;
    fn publish(&self, ops: &Operations, state: &State, gate_sha256: &str) -> Result<()>;
    fn inspect(&self, request: &[u8]) -> Result<PeerReply>;
}

pub(super) struct PeerReply {
    pub uid: u32,
    pub pid: u32,
    pub body: Vec<u8>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub(super) pending: Pending,
    pub(super) gate_sha256: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Challenge {
    version: u8,
    cut_id: Uuid,
    rollback_id: Uuid,
    epoch: u64,
    boot: Uuid,
    pid: u32,
    nonce: Uuid,
    issued_ms: i64,
    gate_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    challenge: Challenge,
    observed_ms: i64,
    rows: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    key: String,
    state: PendingState,
    admission: String,
    dispatch: String,
}

impl Session<'_> {
    // Use the complete post-publication set, including later registrations.
    // A confirmed retirement supersedes a pending marker only after the
    // existing publication checks have validated its subject and tombstone.
    pub(super) fn guard_plan(&self, candidate: Option<&Path>) -> Result<Option<Plan>> {
        let s = &self.req.state;
        s.check_roster()?;
        let ops = self.ops;
        let pending = install::pending(&ops.data, candidate, &ops.issuer)?;
        // StartNode follows a real stop even on a manual rollback during
        // Backup/Preflight, where no forward StopNode intent ever existed.
        // The ordinary service only opens its guard at process startup.
        if pending.is_empty() && (s.rollback_id.is_none() || s.abandoned_before_stop()) {
            return Ok(None);
        }
        if s.rollback_id.is_none()
            || pending.len() > 4096
            || pending.contains_key(&ops.primary_account)
        {
            return Err(Failure::Isolation);
        }
        let provider = self
            .machine
            .guard()
            .ok_or(Failure::NodeIsolationProbeUnavailable)?;
        let gate_sha256 = provider.prepare(ops, s)?;
        if !valid_hash(&gate_sha256) {
            return Err(Failure::NodeIsolationProbeUnavailable);
        }
        let plan = Plan {
            pending,
            gate_sha256,
        };
        plan.closed(self)?;
        Ok(Some(plan))
    }

    pub(super) fn preflight_return(&self, candidate: Option<&Path>) -> Result<Option<Plan>> {
        let s = &self.req.state;
        let ops = self.ops;
        let source = candidate.unwrap_or(&ops.data);
        let expected = accounts::remaining(source, &ops.issuer, &s.accounts)?;
        if s.returned_accounts
            .as_ref()
            .is_some_and(|frozen| frozen != &expected)
        {
            return Err(Failure::Isolation);
        }
        accounts::require(&ops.data, ops.uid, &expected)?;
        let plan = self.guard_plan(candidate)?;
        self.inventory(candidate)?;
        Ok(plan)
    }
}

impl Plan {
    pub(super) fn publish(&self, session: &Session<'_>) -> Result<()> {
        session
            .machine
            .guard()
            .ok_or(Failure::NodeIsolationProbeUnavailable)?
            .publish(session.ops, &session.req.state, &self.gate_sha256)
    }
    fn closed(&self, session: &Session<'_>) -> Result<()> {
        let ops = session.ops;
        accounts::directory(&ops.data.join("account-workspaces"), ops.uid)?;
        let mut paths = Vec::new();
        for key in self.pending.keys() {
            let dir = ops.data.join("account-workspaces").join(key);
            accounts::readable(&dir, ops.uid, false)?;
            for name in ["core.db", "runtime.db"] {
                paths.push(dir.join(name));
            }
        }
        for chunk in paths.chunks(64) {
            let mut args = vec!["-nP", "-t", "--"];
            for path in chunk {
                args.push(path.to_str().ok_or(Failure::InvalidConfig)?);
            }
            if !system::lsof(session.machine, &args)?.is_empty() {
                return Err(Failure::Isolation);
            }
        }
        Ok(())
    }

    pub(super) fn check_roster(&self, s: &State, roster: &accounts::Roster) -> Result<()> {
        if self.pending != roster.node_pending {
            return Err(Failure::Isolation);
        }
        for (id, key) in s.expected_accounts() {
            if self.pending.contains_key(key) != (roster.held.get(id) == Some(key)) {
                return Err(Failure::Isolation);
            }
        }
        Ok(())
    }

    pub(super) fn measure(
        &self,
        session: &Session<'_>,
        pid: u32,
        roster: &accounts::Roster,
    ) -> Result<u32> {
        let s = &session.req.state;
        let request = Challenge {
            version: 1,
            cut_id: s.cut_id,
            rollback_id: s.rollback_id.ok_or(Failure::Isolation)?,
            epoch: s.epoch(),
            boot: s.boot,
            pid,
            nonce: Uuid::new_v4(),
            gate_sha256: self.gate_sha256.clone(),
            issued_ms: now(),
        };
        let guard = session
            .machine
            .guard()
            .ok_or(Failure::NodeIsolationProbeUnavailable)?;
        let before = Instant::now();
        let reply =
            guard.inspect(&serde_json::to_vec(&request).map_err(|_| Failure::Isolation)?)?;
        if reply.uid != session.ops.uid || reply.pid != pid || reply.body.len() > 1 << 20 {
            return Err(Failure::Isolation);
        }
        let report: Report = serde_json::from_slice(&reply.body).map_err(|_| Failure::Isolation)?;
        if report.challenge != request
            || before.elapsed() > Duration::from_secs(3)
            || !(request.issued_ms..=now()).contains(&report.observed_ms)
            || now().saturating_sub(request.issued_ms) > 3000
            || report.rows.len() != self.pending.len()
        {
            return Err(Failure::Isolation);
        }
        let mut seen = BTreeSet::new();
        let mut denied = Accounts::new();
        for row in report.rows {
            if self.pending.get(&row.key) != Some(&row.state)
                || row.admission != "pending_deletion_409"
                || row.dispatch != "unreachable"
                || !seen.insert(row.key.clone())
            {
                return Err(Failure::Isolation);
            }
            // Receipt accounting uses the frozen roster. Every extra held key
            // must also pass the same check before any receipt can be accepted.
            if let Some((id, _)) = s
                .expected_accounts()
                .iter()
                .find(|(_, key)| **key == row.key)
            {
                denied.insert(*id, row.key);
            }
        }
        if denied != roster.held {
            return Err(Failure::Isolation);
        }
        denied.len().try_into().map_err(|_| Failure::Isolation)
    }
}
