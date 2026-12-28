//! Replay completeness from the site drill's recorded baseline, not just
//! a claimed number of passing cases. The publisher never writes a ledger.
use super::*;

#[derive(Debug, Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Boundary {
    Journal,
    Action,
}

#[derive(Debug, Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Before,
    After,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trial {
    ordinal: u32,
    boundary: Boundary,
    side: Side,
    injected: bool,
    resumed: bool,
    peak_writers: u32,
    stuck_states: u32,
    automatic_after_grant: u32,
    surviving_children: u32,
    restored_logins: u32,
    restored_accounts: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    version: u8,
    run_id: Uuid,
    route: Route,
    measured_ms: i64,
    host_sha256: String,
    release: String,
    template_sha256: String,
    pg_system_id: String,
    points: Vec<Boundary>,
    trials: Vec<Trial>,
}
impl Ledger {
    fn complete(&self, source: &Measurement, scenario: &Scenario) -> bool {
        if self.version != 1
            || self.run_id != scenario.run_id
            || self.route != scenario.route
            || self.measured_ms != scenario.measured_ms
            || self.host_sha256 != source.host_sha256
            || self.release != source.release
            || self.template_sha256 != source.template_sha256
            || self.pg_system_id != source.pg_system_id
            || !self.points.contains(&Boundary::Action)
            || !self.points.contains(&Boundary::Journal)
            || self.points.len() != scenario.boundaries as usize
            || self.trials.len() != 2 * self.points.len()
        {
            return false;
        }
        let mut seen = BTreeSet::new();
        self.trials.iter().all(|t| {
            self.points.get(t.ordinal as usize) == Some(&t.boundary)
                && seen.insert((t.ordinal, t.side))
                && t.injected
                && t.resumed
                && t.peak_writers <= 1
                && t.stuck_states == 0
                && t.automatic_after_grant == 0
                && t.surviving_children == 0
                && t.restored_logins == 0
                && t.restored_accounts == 0
        })
    }
}

pub(super) fn check(root: &Path, data: &Measurement) -> Checked<()> {
    for s in &data.scenarios {
        let reject = || Rejection {
            reason: Problem::Routes,
            run_id: Some(s.run_id),
        };
        let path = root
            .join("drills")
            .join(format!("{}.matrix.json", s.run_id));
        if !storage::private(&path, false, Some(0))
            || files::hash(&path).as_ref() != Ok(&s.ledger_sha256)
        {
            return Err(reject());
        }
        let ledger: Ledger = files::json(&path).map_err(|_| reject())?;
        if !ledger.complete(data, s) {
            return Err(reject());
        }
    }
    Ok(())
}

#[test]
fn rejects_gaps_duplicate_boundaries_and_transient_dual_writers() {
    let mut state = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
    state.pg_system_id = Some(123);
    state.config_digest = Some(digest(b"site"));
    let mut data = super::tests::sample(&state, now());
    let s = &mut data.scenarios[0];
    s.before = 2;
    s.after = 2;
    s.boundaries = 2;
    let mut ledger = Ledger {
        version: 1,
        run_id: s.run_id,
        route: s.route,
        measured_ms: s.measured_ms,
        host_sha256: data.host_sha256.clone(),
        release: data.release.clone(),
        template_sha256: data.template_sha256.clone(),
        pg_system_id: data.pg_system_id.clone(),
        points: vec![Boundary::Journal, Boundary::Action],
        trials: vec![],
    };
    for (i, &boundary) in ledger.points.iter().enumerate() {
        for side in [Side::Before, Side::After] {
            ledger.trials.push(Trial {
                ordinal: i as u32,
                boundary,
                side,
                injected: true,
                resumed: true,
                peak_writers: 1,
                stuck_states: 0,
                automatic_after_grant: 0,
                surviving_children: 0,
                restored_logins: 0,
                restored_accounts: 0,
            });
        }
    }
    let s = &data.scenarios[0];
    assert!(ledger.complete(&data, s));
    ledger.trials[3].side = Side::Before;
    assert!(!ledger.complete(&data, s));
    ledger.trials[3].side = Side::After;
    ledger.trials[0].peak_writers = 2;
    assert!(!ledger.complete(&data, s));
    ledger.trials[0].peak_writers = 1;
    ledger.trials.pop();
    assert!(!ledger.complete(&data, s));
}
