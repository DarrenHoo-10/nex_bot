use super::*;
fn expected_actor(op: &V) -> String {
    format!(
        "team:{}:{}",
        s(op, "runId"),
        if op["workerId"].is_null() {
            "lead"
        } else {
            "worker"
        }
    )
}
/// A legacy search may find a similarly named request or an outbox from a
/// different workbench. Never accept those as proof of delivery.
pub(super) fn matches(op: &V, reply: &V) -> bool {
    let req = s(reply, "requestId");
    let key = s(op, "sessionKey");
    let mid = s(op, "mailId");
    if key.is_empty()
        || reply["key"] != key
        || reply["actor"] != expected_actor(op)
        || reply["deleted"] == true
    {
        return false;
    }
    if op["outboxId"].is_string() && reply["outboxId"] != op["outboxId"] {
        return false;
    }
    if op["boundRequest"] == true {
        return req == s(op, "id");
    }
    if op["outboxId"].is_string() {
        return true;
    }
    req == format!("team-mail:{mid}") || req.starts_with(&format!("team-mail:{mid}+"))
}
/// A complete current page can prove non-delivery. Elapsed wall time alone
/// cannot. In particular we never compare device time against Core time.
fn steer_outcome(op: &V, proof: &V, now: i64) -> Option<&'static str> {
    if proof["synced"] != true
        || proof["idle"] != true
        || proof["sameTurn"] != true
        || proof["sameLink"] != true
    {
        return None;
    }
    let anchor = op["payload"]["steerActivityAt"].as_i64();
    let since = anchor.unwrap_or_default();
    let previous = op["payload"]["previousEnd"].as_i64().unwrap_or_default();
    let prefix = format!("<!-- nexagent-team:{{\"steerId\":\"{}\",", s(op, "mailId"));
    let anchored = anchor.is_some() && s(proof, "outboxText").trim_start().starts_with(&prefix);
    let page = &proof["page"];
    let items = page["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if op["deliveredAt"].as_i64().is_some()
        || anchored
            && items.iter().any(|item| {
                item["kind"] == "user"
                    && item["queued"] != true
                    && s(item, "text").trim_start().starts_with(&prefix)
            })
    {
        return Some("confirmed");
    }
    let latest = items
        .iter()
        .rev()
        .find_map(|v| v.get("turnInfo"))
        .unwrap_or(&V::Null);
    if latest["state"] == "running" {
        return None;
    }
    if anchored
        && latest["nativeComplete"] == true
        && latest["endedAt"]
            .as_i64()
            .is_some_and(|v| v >= since && v > previous)
        && (page["more"] == false
            || items
                .first()
                .and_then(|v| v["turnInfo"]["startedAt"].as_i64())
                .is_some_and(|v| v <= since))
    {
        return Some("undelivered");
    }
    let end = proof["turnEndedAt"].as_i64()?;
    let device_end = proof["turnDeviceEndedAt"].as_i64()?;
    let sent = proof["sentAt"].as_i64()?;
    let crossed = if anchored {
        end >= sent.min(op["createdAt"].as_i64()?) && device_end > previous && device_end >= since
    } else {
        end >= sent
    };
    (end > 0 && device_end > 0 && crossed && now.saturating_sub(end.max(sent)) >= 30_000)
        .then_some("unverified")
}
impl PgWrite {
    pub(super) async fn team_batch(
        &mut self,
        cipher: &WorkspaceCipher,
        op: &V,
        reply: &V,
        uncertain: bool,
        now: i64,
    ) -> Result<()> {
        let mid = s(op, "mailId");
        let recipient = op["workerId"]
            .as_str()
            .map_or_else(|| "lead".to_owned(), |w| format!("worker:{w}"));
        let group=rows!(self,"SELECT to_jsonb(m.id) FROM app.cli_team_mail m
 WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND
 (id=$3 OR delivery_request_id=$4 OR (outbox_id=$5 AND (delivery_request_id IS NULL OR delivery_request_id=$4)))
 ORDER BY seq LIMIT 100",s(op,"runId"),recipient,mid,s(op,"id"),op["outboxId"].as_str());
        for member in group {
            let mut copy = op.clone();
            copy["mailId"] = member;
            self.team_settle_mail(cipher, &copy, reply, uncertain, now)
                .await?;
        }
        Ok(())
    }
    pub(super) async fn team_retire_steer(
        &mut self,
        cipher: &WorkspaceCipher,
        op: &V,
        reply: &V,
        now: i64,
    ) -> Result<Option<&'static str>> {
        if !s(op, "id").starts_with("team-steer:")
            || !matches(op, reply)
            || !reply["version"].is_number()
        {
            return Ok(None);
        }
        let Some(outcome) = steer_outcome(op, &reply["proof"], now) else {
            return Ok(None);
        };
        let mid = s(op, "mailId");
        let run = s(op, "runId");
        self.team_stage(cipher,json!({"op":"settle-steer","id":format!("settle-steer:{mid}"),"requestId":op["id"],"sessionKey":op["sessionKey"],"outboxId":reply["outboxId"],"expectedVersion":reply["version"],"outcome":outcome}),now).await?;
        if outcome != "confirmed" {
            let reason = format!("steer_{outcome}");
            if exec!(self,"UPDATE app.cli_team_mail SET status='read',read_at=coalesce(read_at,$3),hold_reason=$4,outbox_id=$5
 WHERE wid=app.current_wid() AND run_id=$1 AND id=$2 AND delivered_at IS NULL AND coalesce(hold_reason,'uncertain')='uncertain'",run,mid,now,reason,reply["outboxId"].as_str())==1{
 let issue=if outcome=="undelivered"{"直接引导未送达"}else{"无法确认直接引导是否送达"};
 let subject=format!("{} 本轮已结束，{issue}",s(&op["payload"],"workerName"));
 self.team_mail(cipher,run,json!({"type":"notice","recipient":"lead","sender":"nex","subject":subject,"body":format!("{subject}，未自动重发。"),"replyTo":mid}),now).await?;
 }
        }
        Ok(Some(outcome))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batch_match_requires_actor_binding_session_and_exact_link() {
        let mut op = json!({"runId":"r","workerId":"w","sessionKey":"d:pi:s","mailId":"a","id":"team-mail:a"});
        let mut row = json!({"requestId":"team-mail:a+4-bbb:r2","actor":"team:r:worker","key":"d:pi:s","outboxId":"o"});
        assert!(matches(&op, &row));
        op["boundRequest"] = true.into();
        assert!(!matches(&op, &row));
        op["id"] = row["requestId"].clone();
        assert!(matches(&op, &row));
        row["key"] = "other".into();
        assert!(!matches(&op, &row));
        row["key"] = op["sessionKey"].clone();
        row["actor"] = "team:r:lead".into();
        assert!(!matches(&op, &row))
    }
    #[test]
    fn expiry_matches_legacy_after_a_witnessed_turn() {
        for row in legacy_cases()["steer"].as_array().unwrap() {
            let mut op = json!({"mailId":"a","createdAt":row["mailCreatedAt"]});
            if row["hasAnchor"] == true {
                op["payload"] =
                    json!({"steerActivityAt":row["since"],"previousEnd":row["previousEnd"]})
            }
            let proof = json!({"outboxText":"<!-- nexagent-team:{\"steerId\":\"a\",","synced":true,"idle":true,"sameLink":true,"sameTurn":true,"sentAt":row["sentAt"],"turnEndedAt":row["endAt"],"turnDeviceEndedAt":row["deviceEnd"]});
            assert_eq!(
                steer_outcome(&op, &proof, row["ts"].as_i64().unwrap()).is_some(),
                row["expected"] == true
            );
        }
    }
    #[test]
    fn failed_read_never_proves_delivery_or_non_delivery() {
        let prefix = "<!-- nexagent-team:{\"steerId\":\"a\",";
        let op = json!({"mailId":"a","createdAt":100,"payload":{"steerActivityAt":9000,"previousEnd":8000}});
        let mut proof = json!({"outboxText":prefix,"synced":true,"idle":true,"sameLink":true,"sameTurn":true,"sentAt":110});
        assert_eq!(steer_outcome(&op, &proof, 10000000), None);
        proof["turnEndedAt"] = 120.into();
        proof["turnDeviceEndedAt"] = 9001.into();
        assert_eq!(steer_outcome(&op, &proof, 30119), None);
        assert_eq!(steer_outcome(&op, &proof, 30120), Some("unverified"));
        proof["page"] =
            json!({"more":false,"items":[{"turnInfo":{"nativeComplete":true,"endedAt":9300}}]});
        assert_eq!(steer_outcome(&op, &proof, 30120), Some("undelivered"));
        proof["page"]["items"][0]["kind"] = "user".into();
        proof["page"]["items"][0]["text"] = prefix.into();
        assert_eq!(steer_outcome(&op, &proof, 30120), Some("confirmed"));
        proof["sameLink"] = false.into();
        assert_eq!(steer_outcome(&op, &proof, 30120), None);
    }
}
