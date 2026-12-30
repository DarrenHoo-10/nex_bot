use super::*;
impl PgRead {
    /// Release this read transaction before probing the device. Only the gate
    /// owner can request a manual accept, and only for the current decision.
    pub async fn team_probes(&mut self, manual: Option<(&str, &str, &str)>) -> Result<Vec<V>> {
        let (lead, worker, decision) = match (self.context().principal(), manual) {
            (Principal::Device(device), Some((key, w, id)))
                if key.split_once(':').is_some_and(|(d, _)| d == device) =>
            {
                (Some(key), Some(w), Some(id))
            }
            (Principal::Job(_), None) => (None, None, None),
            _ => return Err(CoreError::Forbidden),
        };
        Ok(rows!(self,"SELECT jsonb_build_object('key',w.session_key,'cwd',w.cwd,'base',w.base_ref,'runId',r.id,
 'implementer',g.implementer,'reviewer',g.reviewer,'phase',g.phase,'action',g.action,'round',g.round,'inputs',g.implementer_inputs,'decision',g.decision_id,'updated',g.updated_at)
 FROM app.cli_team_reviews g JOIN app.cli_team_workers w ON (w.wid,w.id,w.run_id)=(g.wid,g.implementer,g.run_id)
 JOIN app.cli_team_runs r ON (r.wid,r.id)=(g.wid,g.run_id)
 WHERE g.wid=app.current_wid() AND w.status='active' AND w.session_key IS NOT NULL AND r.status='active'
 AND (($1::text IS NULL AND g.action IN ('baseline','review','recheck') AND r.next_check<=floor(extract(epoch FROM clock_timestamp())*1000)::bigint)
 OR (r.lead_key=$1 AND w.name=$2 AND g.phase='needs_decision' AND g.decision_id=$3 AND g.pending_phase IS NULL))
 ORDER BY r.next_check,r.legacy_seq,g.updated_at LIMIT 40",lead,worker,decision))
    }

    /// Pending handoffs whose old session has confirmed stopped (or is entering launch)
    /// and can be probed on device for uncommitted file statuses before building the brief.
    pub async fn team_handoff_probes(&mut self) -> Result<Vec<V>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        Ok(rows!(
            self,
            "SELECT jsonb_build_object('key',w.session_key,'workerId',w.id,'runId',r.id,'cwd',w.cwd)
             FROM app.cli_team_handoffs h
             JOIN app.cli_team_workers w ON (w.wid,w.id,w.run_id)=(h.wid,h.old_worker_id,h.run_id)
             JOIN app.cli_team_runs r ON (r.wid,r.id)=(h.wid,h.run_id)
             WHERE h.wid=app.current_wid()
               AND r.status='active'
               AND w.session_key IS NOT NULL
               AND ((h.status='stopping' AND h.stop_confirmed_at IS NOT NULL) OR h.status='launching')
               AND NOT EXISTS(SELECT FROM app.cli_team_tasks t WHERE t.wid=h.wid AND t.worker_id=h.new_worker_id)
             ORDER BY h.created_at,h.request_id LIMIT 20"
        ))
    }
}
pub(super) fn current<'a>(facts: &'a Snapshot, gate: &V, worker: &V) -> Option<&'a V> {
    let p = facts.probes.get(s(worker, "id"))?;
    let token = &p["token"];
    if token["key"] != worker["session_key"]
        || token["cwd"] != worker["cwd"]
        || token["base"] != worker["base_ref"]
        || token["runId"] != gate["run_id"]
    {
        return None;
    }
    for (name, field) in [
        ("reviewer", "reviewer"),
        ("phase", "phase"),
        ("action", "action"),
        ("round", "round"),
        ("inputs", "implementer_inputs"),
        ("decision", "decision_id"),
        ("updated", "updated_at"),
    ] {
        if token[name] != gate[field] {
            return None;
        }
    }
    p.get("version").filter(|v| v.is_object())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn newer_human_input_or_replacement_invalidates_device_snapshot() {
        let mut snap = Snapshot::default();
        let w = json!({"id":"w","session_key":"d:pi:a","cwd":"/a"});
        let mut gate = json!({"run_id":"r","reviewer":"b","phase":"reviewing","action":"review","round":1,"implementer_inputs":4,"updated_at":2});
        snap.probes.insert("w".into(),json!({"version":{"fingerprint":"one"},"token":{"runId":"r","key":"d:pi:a","cwd":"/a","reviewer":"b","phase":"reviewing","action":"review","round":1,"inputs":4,"updated":2}}));
        assert!(current(&snap, &gate, &w).is_some());
        gate["implementer_inputs"] = 5.into();
        assert!(current(&snap, &gate, &w).is_none());
        gate["implementer_inputs"] = 4.into();
        gate["reviewer"] = "c".into();
        assert!(current(&snap, &gate, &w).is_none())
    }
}
