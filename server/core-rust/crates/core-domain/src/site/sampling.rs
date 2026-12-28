//! Only one refresh at a time. The lock held over the measurement by
//! the caller is independent of the normal application and status queries.
use super::Phase;
use core_wire::health::{FRESH_MS, Inspect};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
use uuid::Uuid;
#[derive(Default)]
pub struct Rounds {
    observed: i64,
    first: Option<Instant>,
    challenges: BTreeSet<Uuid>,
}
pub struct Round {
    pub started: Instant,
    pub request_id: Uuid,
    pub challenge: Uuid,
    observed: i64,
    received_ms: i64,
}
pub fn first_observation(q: &Inspect, now: i64, at: Instant) -> Option<Instant> {
    let age = now.checked_sub(q.root_observation.observed_ms)?;
    if !q.valid() || !(0..=FRESH_MS).contains(&age) {
        return None;
    }
    at.checked_sub(Duration::from_millis(age as u64))
}
impl Rounds {
    pub fn begin(&mut self, q: &Inspect, phase: Phase, now: i64, at: Instant) -> Option<Round> {
        let root = &q.root_observation;
        let challenge = root.sample_id?;
        let started = first_observation(q, now, at)?;
        if phase != Phase::Open
            || root.observed_ms <= self.observed
            || self.challenges.len() >= 16384
            || self.first.is_some_and(|last| started < last)
            || !self.challenges.insert(challenge)
        {
            return None;
        }
        self.observed = root.observed_ms;
        self.first = Some(started);
        Some(Round {
            started,
            request_id: q.request_id,
            challenge,
            observed: root.observed_ms,
            received_ms: now,
        })
    }
    pub fn fresh(&self, r: &Round, phase: Phase, now: i64, at: Instant) -> bool {
        phase == Phase::Open
            && self.first == Some(r.started)
            && self.observed == r.observed
            && self.challenges.contains(&r.challenge)
            && now >= r.received_ms
            && now.saturating_sub(r.observed) <= FRESH_MS
            && at
                .checked_duration_since(r.started)
                .is_some_and(|d| d <= Duration::from_millis(FRESH_MS as u64))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn status_never_arms_a_refresh_and_old_results_cannot_publish() {
        let run = Uuid::new_v4();
        let cut = Uuid::new_v4();
        let boot = Uuid::new_v4();
        let release = "b".repeat(64);
        let mut input = json!({"version":1,"request_id":run,"cut_id":cut,"cut_epoch":2,"boot":boot,
           "release":release,"edge":Uuid::new_v4(),"wid":Uuid::new_v4(),"listener_pid":21,
           "root_observation":{"version":1,"request_id":run,"cut_id":cut,"cut_epoch":2,"boot":boot,
             "release":release,"observed_ms":12000,"listener_pid":21,"gateway_pid":21,"workspace_pid":null,
             "node_pid":22,"postgres_pid":23,"legacy_primary_handles":0,"dual_writers":0,"resources":null}});
        let mut book = Rounds::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let status: Inspect = serde_json::from_value(input.clone()).unwrap();
        assert!(status.valid());
        assert!(book.begin(&status, Phase::Open, 12001, at(1)).is_none());
        input["root_observation"]["sample_id"] = json!(null);
        assert!(serde_json::from_value::<Inspect>(input.clone()).is_err());
        input["root_observation"]["sample_id"] = json!(run);
        assert!(
            !serde_json::from_value::<Inspect>(input.clone())
                .unwrap()
                .valid()
        );
        input["root_observation"]["sample_id"] = json!(Uuid::new_v4());
        assert!(
            !serde_json::from_value::<Inspect>(input.clone())
                .unwrap()
                .valid()
        );
        input["root_observation"]["resources"] = json!({"snapshot":"a".repeat(64),"legacy_primary_handles":0,"usage":{"rss":3},"limits":{"rss":4}});
        let mut q: Inspect = serde_json::from_value(input).unwrap();
        let a = book.begin(&q, Phase::Open, 12001, at(1)).unwrap();
        assert_eq!(a.started, start);
        assert!(!book.fresh(&a, Phase::Closing, 12002, at(2)));
        assert!(!book.fresh(&a, Phase::Open, 12000, at(2)));
        assert!(!book.fresh(&a, Phase::Open, 12002, at(5001)));
        assert!(!book.fresh(&a, Phase::Open, 17001, at(5000)));
        q.root_observation.observed_ms += 1;
        assert!(book.begin(&q, Phase::Open, 12002, at(2)).is_none());
        q.root_observation.sample_id = Some(Uuid::new_v4());
        let b = book.begin(&q, Phase::Open, 12002, at(2)).unwrap();
        assert!(!book.fresh(&a, Phase::Open, 12003, at(3)));
        assert!(book.fresh(&b, Phase::Open, 12003, at(3)));
        q.root_observation.sample_id = Some(Uuid::new_v4());
        q.root_observation.observed_ms -= 1;
        assert!(book.begin(&q, Phase::Open, 12003, at(3)).is_none());
    }
}
