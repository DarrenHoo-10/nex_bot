use super::*;
use std::collections::{HashMap, HashSet};

pub const ERROR_NEEDS_YOU_DELAY_MS: i64 = 20_000;

/// Public CLI overview counts exposed by `/api/state` (`cliAgents`) and
/// (without `needs_you`) by `/api/cli-agents/stream` (`summary`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CliOverviewCounts {
    pub running: i64,
    pub waiting: i64,
    pub paused: bool,
    pub needs_you: i64,
}

impl CliOverviewCounts {
    pub fn to_json(self) -> Value {
        json!({
            "running": self.running,
            "waiting": self.waiting,
            "paused": self.paused,
            "needsYou": self.needs_you,
        })
    }

    /// Fields carried by the WebSocket `summary` frame (`needsYou` is sent via `attention`).
    pub fn summary_key(self) -> (i64, i64, bool) {
        (self.running, self.waiting, self.paused)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewSessionState {
    Running,
    Waiting,
    Other,
}

impl OverviewSessionState {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "waiting" => Self::Waiting,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewAttentionPhase {
    NeedsYou,
    Decide,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewAttentionRow {
    pub phase: OverviewAttentionPhase,
    pub phase_since: Option<i64>,
    pub turn_ended_at: Option<i64>,
    pub seen_at: i64,
    pub turn_reason: Option<String>,
}

impl OverviewAttentionRow {
    pub fn counts_at(&self, now: i64) -> bool {
        match self.phase {
            OverviewAttentionPhase::NeedsYou | OverviewAttentionPhase::Decide => true,
            OverviewAttentionPhase::Error => {
                self.turn_ended_at.is_some_and(|ended| {
                    ended > self.seen_at && ended <= now.saturating_sub(ERROR_NEEDS_YOU_DELAY_MS)
                }) && self.turn_reason.as_deref() != Some("interrupted")
            }
        }
    }

    /// Exact millisecond timestamp when a pending unseen non-interrupted `error`
    /// row matures into `needsYou`.
    pub fn matures_at(&self, now: i64) -> Option<i64> {
        if self.phase != OverviewAttentionPhase::Error
            || self.turn_reason.as_deref() == Some("interrupted")
        {
            return None;
        }
        let ended = self.turn_ended_at?;
        if ended <= self.seen_at {
            return None;
        }
        let due = ended.checked_add(ERROR_NEEDS_YOU_DELAY_MS)?;
        (due > now).then_some(due)
    }
}

/// Persisted facts needed to aggregate `CliOverviewCounts` in memory for any
/// `(online_devices, device_archived, now_ms)` without writing `app.cli_overview`.
#[derive(Debug, Clone, Default)]
pub struct OverviewSnapshot {
    /// Non-hidden sessions grouped by `device_id -> (session_key -> state)`.
    pub sessions_by_device: HashMap<String, HashMap<String, OverviewSessionState>>,
    /// Pending non-team-held `app.cli_agent_requests`: `session_key -> (id -> expires_at)`.
    pub asked_cli: HashMap<String, HashMap<String, i64>>,
    /// Pending CLI `app.vault_requests`: `session_key -> (cli_request_id -> expires_at)`.
    pub asked_vault: HashMap<String, HashMap<String, i64>>,
    /// Session keys excluded by workbench archival, deletion, or segment replacement.
    pub excluded_keys: HashSet<String>,
    /// Top-5000 `app.cli_session_attention` rows that count toward `needsYou` now
    /// or after the 20s error delay.
    pub attention: HashMap<String, OverviewAttentionRow>,
    /// Global CLI automation pause flag (`app.cli_agent_supervision`, scope `'__pause__'`).
    pub paused: bool,
}

fn max_active_expiry(map: Option<&HashMap<String, i64>>, now: i64) -> Option<i64> {
    map?.values().copied().filter(|&exp| exp > now).max()
}

impl OverviewSnapshot {
    pub fn asked_keys(&self, now: i64) -> Vec<String> {
        let mut keys = HashSet::new();
        for (key, reqs) in &self.asked_cli {
            if reqs.values().any(|&exp| exp > now) {
                keys.insert(key.clone());
            }
        }
        for (key, reqs) in &self.asked_vault {
            if reqs.values().any(|&exp| exp > now) {
                keys.insert(key.clone());
            }
        }
        keys.into_iter().collect()
    }

    pub fn asked_expiry(&self, key: &str, now: i64) -> Option<i64> {
        match (
            max_active_expiry(self.asked_cli.get(key), now),
            max_active_expiry(self.asked_vault.get(key), now),
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn counts(
        &self,
        online: &[String],
        archived: &HashSet<String>,
        now: i64,
    ) -> CliOverviewCounts {
        let mut running = 0_i64;
        let mut waiting = 0_i64;
        let mut seen_devices = HashSet::with_capacity(online.len());
        for device in online {
            if !seen_devices.insert(device.as_str()) {
                continue;
            }
            let Some(sessions) = self.sessions_by_device.get(device) else {
                continue;
            };
            for (key, &state) in sessions {
                if archived.contains(key) || self.excluded_keys.contains(key) {
                    continue;
                }
                let asked = self.asked_expiry(key, now).is_some();
                if !asked && state == OverviewSessionState::Other {
                    continue;
                }
                if state == OverviewSessionState::Waiting || asked {
                    waiting += 1;
                } else {
                    running += 1;
                }
            }
        }
        let needs_you = self
            .attention
            .values()
            .filter(|row| row.counts_at(now))
            .count() as i64;
        CliOverviewCounts {
            running,
            waiting,
            paused: self.paused,
            needs_you,
        }
    }

    /// Earliest future millisecond timestamp at which `counts(...)` can change
    /// purely from wall-clock progression (20s error `needsYou` maturity or
    /// pending request expiry on a visible non-waiting online session).
    pub fn next_transition_at(
        &self,
        online: &[String],
        archived: &HashSet<String>,
        now: i64,
    ) -> Option<i64> {
        let mut earliest: Option<i64> = None;
        let mut consider = |ts: i64| {
            if ts > now {
                earliest = Some(earliest.map_or(ts, |prev| prev.min(ts)));
            }
        };
        for row in self.attention.values() {
            if let Some(due) = row.matures_at(now) {
                consider(due);
            }
        }
        let mut seen_devices = HashSet::with_capacity(online.len());
        for device in online {
            if !seen_devices.insert(device.as_str()) {
                continue;
            }
            let Some(sessions) = self.sessions_by_device.get(device) else {
                continue;
            };
            for (key, &state) in sessions {
                if state == OverviewSessionState::Waiting
                    || archived.contains(key)
                    || self.excluded_keys.contains(key)
                {
                    continue;
                }
                if let Some(exp) = self.asked_expiry(key, now) {
                    consider(exp);
                }
            }
        }
        earliest
    }

    /// Drop request entries well past expiry to keep memory bounded without
    /// breaking under minor backward clock adjustments.
    pub fn prune_expired(&mut self, cutoff: i64) {
        self.asked_cli.retain(|_, reqs| {
            reqs.retain(|_, exp| *exp > cutoff);
            !reqs.is_empty()
        });
        self.asked_vault.retain(|_, reqs| {
            reqs.retain(|_, exp| *exp > cutoff);
            !reqs.is_empty()
        });
    }
}

impl<M> PgTx<M> {
    pub async fn cli_overview_requests(
        &mut self,
        now: i64,
    ) -> Result<HashMap<String, HashMap<String, i64>>> {
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT id, session_key, expires_at
             FROM app.cli_agent_requests
             WHERE wid=app.current_wid() AND status='pending' AND NOT team_held AND expires_at>$1",
        )
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut asked: HashMap<String, HashMap<String, i64>> = HashMap::new();
        for (id, key, expires_at) in rows {
            asked
                .entry(key)
                .or_default()
                .entry(id)
                .and_modify(|prev| *prev = (*prev).max(expires_at))
                .or_insert(expires_at);
        }
        Ok(asked)
    }

    pub async fn cli_overview_vault_requests(
        &mut self,
        now: i64,
    ) -> Result<HashMap<String, HashMap<String, i64>>> {
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT cli_request_id, substr(requester, 5) AS session_key, expires_at
             FROM app.vault_requests
             WHERE wid=app.current_wid() AND status='pending' AND expires_at>$1
               AND cli_request_id IS NOT NULL AND cli_request_id<>''
               AND requester LIKE 'cli:%'",
        )
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut asked: HashMap<String, HashMap<String, i64>> = HashMap::new();
        for (id, key, expires_at) in rows {
            asked
                .entry(key)
                .or_default()
                .entry(id)
                .and_modify(|prev| *prev = (*prev).max(expires_at))
                .or_insert(expires_at);
        }
        Ok(asked)
    }

    pub async fn cli_overview_sessions(
        &mut self,
        devices: &[String],
        asked_keys: &[String],
    ) -> Result<HashMap<String, HashMap<String, OverviewSessionState>>> {
        if devices.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT key, device_id, state
             FROM app.cli_agent_sessions
             WHERE wid=app.current_wid() AND device_id=ANY($1) AND hidden=0
               AND state IN ('running','waiting')
             UNION
             SELECT s.key, s.device_id, s.state
             FROM app.cli_agent_sessions s
             WHERE s.wid=app.current_wid() AND s.device_id=ANY($1) AND s.hidden=0
               AND s.key=ANY($2)",
        )
        .bind(devices)
        .bind(asked_keys)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut by_device: HashMap<String, HashMap<String, OverviewSessionState>> =
            HashMap::with_capacity(devices.len());
        for (key, device_id, state) in rows {
            by_device
                .entry(device_id)
                .or_default()
                .insert(key, OverviewSessionState::parse(&state));
        }
        Ok(by_device)
    }

    pub async fn cli_overview_excluded_keys(&mut self) -> Result<HashSet<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT w.session_key
             FROM app.cli_agent_workbench w
             WHERE w.wid=app.current_wid() AND w.session_key IS NOT NULL AND w.archived=1
             UNION
             SELECT w.session_key
             FROM app.cli_agent_workbench w
             JOIN app.cli_agent_sessions s ON s.wid=w.wid AND s.key=w.session_key
             WHERE w.wid=app.current_wid() AND w.deleted_at IS NOT NULL
             UNION
             SELECT g.session_key
             FROM app.cli_agent_workbench_segments g
             JOIN app.cli_agent_workbench w ON w.wid=g.wid AND w.id=g.workbench_id
             WHERE g.wid=app.current_wid() AND w.session_key IS DISTINCT FROM g.session_key",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(rows.into_iter().collect())
    }

    pub async fn cli_overview_attention(
        &mut self,
    ) -> Result<HashMap<String, OverviewAttentionRow>> {
        let rows: Vec<(
            String,
            String,
            Option<i64>,
            Option<i64>,
            i64,
            Option<String>,
        )> = sqlx::query_as(
            "WITH attention AS (
                   SELECT session_key, phase, phase_since, turn_ended_at, seen_at, turn_reason
                   FROM app.cli_session_attention
                   WHERE wid=app.current_wid() AND phase IS NOT NULL
                   ORDER BY phase_since DESC, session_key
                   LIMIT 5000
                 )
                 SELECT session_key, phase, phase_since, turn_ended_at, seen_at, turn_reason
                 FROM attention
                 WHERE phase IN ('needs_you','decide')
                    OR (phase='error'
                        AND turn_ended_at IS NOT NULL
                        AND turn_ended_at>seen_at
                        AND turn_reason IS DISTINCT FROM 'interrupted')",
        )
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut out = HashMap::with_capacity(rows.len());
        for (key, phase, phase_since, turn_ended_at, seen_at, turn_reason) in rows {
            let phase = match phase.as_str() {
                "needs_you" => OverviewAttentionPhase::NeedsYou,
                "decide" => OverviewAttentionPhase::Decide,
                "error" => OverviewAttentionPhase::Error,
                _ => continue,
            };
            out.insert(
                key,
                OverviewAttentionRow {
                    phase,
                    phase_since,
                    turn_ended_at,
                    seen_at,
                    turn_reason,
                },
            );
        }
        Ok(out)
    }

    pub async fn cli_overview_snapshot(
        &mut self,
        online: &[String],
        now: i64,
    ) -> Result<OverviewSnapshot> {
        let asked_cli = self.cli_overview_requests(now).await?;
        let asked_vault = self.cli_overview_vault_requests(now).await?;
        let mut snapshot = OverviewSnapshot {
            sessions_by_device: HashMap::new(),
            asked_cli,
            asked_vault,
            excluded_keys: self.cli_overview_excluded_keys().await?,
            attention: self.cli_overview_attention().await?,
            paused: self.cli_paused().await?,
        };
        let asked_keys = snapshot.asked_keys(now);
        snapshot.sessions_by_device = self.cli_overview_sessions(online, &asked_keys).await?;
        Ok(snapshot)
    }

    /// Same four fields as Section::Overview.cliAgents. Device availability
    /// comes from synchronized links, never a stale persisted online flag.
    pub async fn cli_overview(&mut self, online: &[String], archived: &[String]) -> Result<Value> {
        let now = now_ms();
        let snapshot = self.cli_overview_snapshot(online, now).await?;
        let archived: HashSet<String> = archived.iter().cloned().collect();
        Ok(snapshot.counts(online, &archived, now).to_json())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_counts_cover_multi_device_archives_requests_pause_and_time_driven_needs_you() {
        let mut snap = OverviewSnapshot::default();
        snap.sessions_by_device.insert(
            "dev1".into(),
            HashMap::from([
                ("dev1:pi:run".into(), OverviewSessionState::Running),
                ("dev1:pi:wait".into(), OverviewSessionState::Waiting),
                ("dev1:pi:idle-ask".into(), OverviewSessionState::Other),
                ("dev1:pi:run-ask".into(), OverviewSessionState::Running),
                ("dev1:pi:dev-arch".into(), OverviewSessionState::Running),
                ("dev1:pi:wb-excl".into(), OverviewSessionState::Running),
            ]),
        );
        snap.sessions_by_device.insert(
            "dev2".into(),
            HashMap::from([("dev2:codex:run".into(), OverviewSessionState::Running)]),
        );
        snap.asked_cli.insert(
            "dev1:pi:idle-ask".into(),
            HashMap::from([("req1".into(), 105_000)]),
        );
        snap.asked_vault.insert(
            "dev1:pi:run-ask".into(),
            HashMap::from([("vreq1".into(), 110_000)]),
        );
        snap.excluded_keys.insert("dev1:pi:wb-excl".into());
        snap.attention.insert(
            "dev1:pi:direct".into(),
            OverviewAttentionRow {
                phase: OverviewAttentionPhase::NeedsYou,
                phase_since: Some(90_000),
                turn_ended_at: None,
                seen_at: 0,
                turn_reason: None,
            },
        );
        snap.attention.insert(
            "dev1:pi:decide".into(),
            OverviewAttentionRow {
                phase: OverviewAttentionPhase::Decide,
                phase_since: Some(91_000),
                turn_ended_at: None,
                seen_at: 0,
                turn_reason: None,
            },
        );
        snap.attention.insert(
            "dev1:pi:err".into(),
            OverviewAttentionRow {
                phase: OverviewAttentionPhase::Error,
                phase_since: Some(100_000),
                turn_ended_at: Some(100_000),
                seen_at: 50_000,
                turn_reason: Some("error".into()),
            },
        );
        snap.attention.insert(
            "dev1:pi:interrupted".into(),
            OverviewAttentionRow {
                phase: OverviewAttentionPhase::Error,
                phase_since: Some(95_000),
                turn_ended_at: Some(95_000),
                seen_at: 0,
                turn_reason: Some("interrupted".into()),
            },
        );
        snap.paused = true;

        let online = vec!["dev1".to_owned(), "dev1".to_owned()];
        let archived = HashSet::from(["dev1:pi:dev-arch".to_owned()]);

        // At 100_000:
        // - dev1: run(1) + wait(1) + idle-ask(waiting) + run-ask(waiting via vault)
        // - dev-arch and wb-excl excluded; dev2 offline
        // - error at 100_000 matures at 120_000, so needsYou = 2 (direct + decide)
        assert_eq!(
            snap.counts(&online, &archived, 100_000),
            CliOverviewCounts {
                running: 1,
                waiting: 3,
                paused: true,
                needs_you: 2,
            }
        );
        // Earliest transition: idle-ask expires at 105_000.
        assert_eq!(
            snap.next_transition_at(&online, &archived, 100_000),
            Some(105_000)
        );

        // At 105_000: idle-ask request expired -> waiting drops by 1; next is run-ask at 110_000.
        assert_eq!(
            snap.counts(&online, &archived, 105_000),
            CliOverviewCounts {
                running: 1,
                waiting: 2,
                paused: true,
                needs_you: 2,
            }
        );
        assert_eq!(
            snap.next_transition_at(&online, &archived, 105_000),
            Some(110_000)
        );

        // At 110_000: run-ask vault request expired -> flips from waiting to running; next is error maturity at 120_000.
        assert_eq!(
            snap.counts(&online, &archived, 110_000),
            CliOverviewCounts {
                running: 2,
                waiting: 1,
                paused: true,
                needs_you: 2,
            }
        );
        assert_eq!(
            snap.next_transition_at(&online, &archived, 110_000),
            Some(120_000)
        );

        // At 119_999: error still 1ms away from maturity.
        assert_eq!(snap.counts(&online, &archived, 119_999).needs_you, 2);
        // At 120_000: error matures -> needsYou becomes 3, no further transitions!
        assert_eq!(
            snap.counts(&online, &archived, 120_000),
            CliOverviewCounts {
                running: 2,
                waiting: 1,
                paused: true,
                needs_you: 3,
            }
        );
        assert_eq!(snap.next_transition_at(&online, &archived, 120_000), None);

        // Bringing dev2 online immediately adds dev2's running session without affecting dev1.
        let both = vec!["dev1".to_owned(), "dev2".to_owned()];
        assert_eq!(snap.counts(&both, &archived, 120_000).running, 3);
    }
}
