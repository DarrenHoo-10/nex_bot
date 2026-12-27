//! All child deadlines are strictly inside the supervising operation. A
//! business window is checked before handing out authority, never used as
//! the timeout of a recovery probe.
use super::{Step, now};
use std::time::Duration;

pub(crate) const SKEW_MS: i64 = 5000;
pub(crate) const PUBLIC_MS: i64 = 300_000;
pub(crate) const PRIMARY_MS: i64 = 600_000;
pub(crate) const SERVICE_GOAL_MS: i64 = 60_000;
pub(crate) const PREPARE_MS: i64 = 2_100_000;

pub(crate) const DRAIN: Duration = Duration::from_secs(80);
pub(crate) const LEASE: Duration = Duration::from_secs(16);
pub(crate) const OWNER: Duration = Duration::from_secs(120);
pub(crate) const MIGRATE: Duration = Duration::from_secs(900);
pub(crate) const BACKUP: Duration = Duration::from_secs(300);

pub(crate) fn fresh(ms: i64) -> bool {
    (-SKEW_MS..=30_000).contains(&now().saturating_sub(ms))
}
pub(crate) fn program(action: &str) -> Duration {
    Duration::from_secs(match action {
        "sanitize" | "verify" => 900,
        "preflight" | "public" => 300,
        "primary" => 560,
        "admission" => super::host::ADMISSION_SECONDS,
        _ => 30,
    })
}

pub(crate) fn hook(verb: &str, step: Step, offline: bool) -> Duration {
    use Step::*;
    Duration::from_secs(match (verb, step) {
        ("status", _) => 60,
        ("capture", _) => 60,
        ("supplement", PrepareCandidate) => 60,
        ("perform", ImportPrimary) => 600,
        ("perform", ImportPublic) => 330,
        ("perform", PrepareCandidate) => PREPARE_MS as u64 / 1000,
        ("probe" | "perform", StartNode) => 600,
        ("probe" | "perform", Preflight) => 660,
        (_, StopAll) if offline => 120,
        (_, StopNode | StopAll) => 90,
        (_, StartPublic | StartPrimary | ActivatePrimary | ImportPrimary) => 90,
        (_, Observe) => 120,
        _ => 60,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Step::*;
    #[test]
    fn each_hook_outlives_its_sequential_children() {
        let sums = [
            (
                Preflight,
                program("decrypt-probe")
                    + program("preflight")
                    + program("inspect")
                    + program("admission") * 2
                    + Duration::from_secs(16),
            ),
            (
                PrepareCandidate,
                program("sanitize") + program("verify") + program("decrypt-probe"),
            ),
            (ImportPrimary, program("primary") + program("inspect")),
            (ImportPublic, program("public")),
            (
                StartNode,
                DRAIN + program("decrypt-probe") * 2 + program("inspect"),
            ),
            (StopAll, DRAIN),
            (StopNode, DRAIN),
            (Observe, program("inspect") + program("observe")),
        ];
        for (step, total) in sums {
            assert!(hook("perform", step, false) > total, "{step:?}");
        }
        assert!(hook("perform", StopAll, true) > DRAIN + LEASE);
        assert!(hook("supplement", PrepareCandidate, false) > program("export-return"));
    }
    #[test]
    fn evidence_rejects_stale_or_excessively_future_samples() {
        assert!(fresh(now() + 5000));
        assert!(fresh(now() - 29000));
        assert!(!fresh(now() - 30001));
        assert!(!fresh(now() + 6000));
    }
}
