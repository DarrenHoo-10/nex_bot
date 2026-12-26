use super::*;
/// Imported calls may stop between writing the business row and finishing
/// the old SQLite receipt. Only accept evidence tied to this exact session
/// and request. No content comparison, time matching or command retries.
impl PgWrite {
    pub(super) async fn team_evidence(
        &mut self,
        cipher: &WorkspaceCipher,
        key: &str,
        cmd: &str,
        request: &str,
    ) -> Result<Option<V>> {
        if cmd == "start" {
            let row = one!(
                self,
                "SELECT jsonb_build_object('taskId',t.id,'worker',w.name,'deviceId',w.device_id,'runId',r.id,'sessionKey',w.session_key,'cwd',w.cwd,'permissions',w.permissions,'state',w.status,'task',t.status,'after',t.after_json) FROM app.cli_team_tasks t JOIN app.cli_team_workers w ON (w.wid,w.id,w.run_id)=(t.wid,t.worker_id,t.run_id) JOIN app.cli_team_runs r ON (r.wid,r.id)=(t.wid,t.run_id) WHERE t.wid=app.current_wid() AND r.lead_key=$1 AND t.launch_json::jsonb->>'callRequestId'=$2 ORDER BY t.legacy_seq DESC LIMIT 1",
                key,
                request
            );
            if row.is_null() {
                return Ok(None);
            }
            let name = s(&row, "worker");
            let mut data = json!({"runId":row["runId"],"taskId":row["taskId"],"worker":name,"deviceId":row["deviceId"]});
            if row["task"] == "waiting" {
                let after = strings(&parse(&row, "after"), 20);
                data["after"] = json!(after);
                data["status"] = "waiting".into();
                return Ok(Some(success(
                    format!(
                        "{name} queued (waiting for {}). End your turn now; it will start automatically once dependencies succeed.",
                        after.join(", ")
                    ),
                    data,
                )));
            }
            if row["state"] == "active" && row["sessionKey"].is_string() {
                for k in ["sessionKey", "cwd", "permissions"] {
                    data[k] = row[k].clone()
                }
                return Ok(Some(success(
                    format!(
                        "{name} started. End your turn now; its report will be delivered to you. Do not poll."
                    ),
                    data,
                )));
            }
            if row["state"] == "failed" {
                return Ok(Some(fail(format!("启动 {name} 失败"))));
            }
            if row["state"] == "stopped" {
                return Ok(Some(fail(format!("工人 {name} 在启动期间已被停止"))));
            }
            return Ok(None);
        }
        let ty = match cmd {
            "ask" => "question",
            "escalate" => "escalation",
            "send" => "message",
            "reply" => "answer",
            "report" => "report",
            _ => return Ok(None),
        };
        let m = one!(
            self,
            "SELECT to_jsonb(m) FROM app.cli_team_mail m JOIN app.cli_team_runs r ON (r.wid,r.id)=(m.wid,m.run_id)
             WHERE m.wid=app.current_wid() AND m.type=$1 AND m.payload_json IS NOT NULL
             AND m.payload_json::jsonb ? 'callRequestId' AND m.payload_json::jsonb->>'callRequestId'=$2
             AND ((m.sender='lead' AND r.lead_key=$3 AND $4) OR (NOT $4 AND EXISTS(SELECT FROM app.cli_team_workers w WHERE w.wid=m.wid AND w.run_id=m.run_id AND w.session_key=$3 AND m.sender='worker:'||w.id))) ORDER BY m.created_at DESC,m.id DESC LIMIT 1",
            ty,
            request,
            key,
            matches!(cmd, "reply" | "send")
        );
        if cmd == "report" {
            let history = rows!(
                self,
                "SELECT jsonb_build_object('runId',w.run_id,'taskId',t.id,'assignmentId',d.id,'review',d.review_result,'result',t.result) FROM app.cli_team_workers w JOIN app.cli_team_dispatches d ON (d.wid,d.worker_id)=(w.wid,w.id) JOIN app.cli_team_tasks t ON (t.wid,t.id,t.worker_id)=(d.wid,d.task_id,w.id) WHERE w.wid=app.current_wid() AND w.session_key=$1 AND d.status='reported' ORDER BY d.legacy_seq DESC LIMIT 10",
                key
            );
            for item in history {
                for source in ["review", "result"] {
                    let Some(enc) = item[source].as_str() else {
                        continue;
                    };
                    let report: V = cipher.decrypt_json(enc)?;
                    if report["callRequestId"] != request {
                        continue;
                    }
                    let outcome = s(&report, "outcome");
                    return Ok(Some(success(
                        format!("汇报已提交（{outcome}）。请停止并等待主会话后续安排，不要轮询。"),
                        compact(
                            json!({"taskId":item["taskId"],"runId":item["runId"],"mailId":m["id"],"outcome":outcome,"assignmentId":(source=="review").then_some(&item["assignmentId"])}),
                        ),
                    )));
                }
            }
        }
        if m.is_null() {
            return Ok(None);
        }
        let payload = parse(&m, "payload_json");
        let name = s(&payload, "workerName");
        let mut data = json!({"mailId":m["id"]});
        let text = match cmd {
            "ask" => "问题已发给主会话。请结束本轮等待答复，不要轮询。".into(),
            "escalate" => "已向主会话上报阻塞。请停下等待主会话处理。".into(),
            "reply" => {
                data["worker"] = name.into();
                format!("已向 {name} 发送答复。请结束本轮等待对方继续工作并汇报。")
            }
            "send" => {
                let steer = payload["deliveryMode"] == "steer"
                    || s(&m, "delivery_request_id").starts_with("team-steer:");
                if steer && (m["delivered_at"].is_null() || !m["hold_reason"].is_null()) {
                    return Ok(None);
                }
                data["worker"] = name.into();
                data["mode"] = if steer { "steer" } else { "queue" }.into();
                data["runId"] = m["run_id"].clone();
                data["delivered"] = (!m["delivered_at"].is_null()).into();
                format!("已把消息交给 {name}。请结束本轮等待对方汇报，不要轮询。")
            }
            _ => return Ok(None),
        };
        Ok(Some(success(text, data)))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unreadable_or_partial_receipt_cannot_authorize_a_retry() {
        for row in [
            json!({"status":"in_progress"}),
            json!({"status":"unknown","result_json":"{}"}),
            json!({"status":"done","result_json":"broken"}),
        ] {
            let v = stored(&row, "req");
            assert_eq!(v["ok"], false);
            assert_eq!(v["uncertain"], true)
        }
    }
}
