//! Legacy task cards for D03. The bounded selection precedes the tool lookups.
use super::*;
use core_domain::error::{public_failure_text, task_failure};

impl PgRead {
    pub async fn state_tasks(&mut self) -> Result<Vec<Value>> {
        let owner = core_domain::domains::conversations::user(self.context())?.to_owned();
        let mut rows = sqlx::query_scalar::<_, Value>(include_str!("state_tasks.sql"))
            .bind(owner)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        for row in &mut rows {
            if matches!(row["status"].as_str(), Some("failed" | "rejected"))
                && let Some(summary) = row["result_summary"].as_str()
            {
                row["result_summary"] = json!(task_failure(summary));
            }
        }
        Ok(rows)
    }

    pub async fn state_delegations(&mut self) -> Result<Vec<Value>> {
        let owner = core_domain::domains::conversations::user(self.context())?.to_owned();
        let mut rows = sqlx::query_scalar::<_,Value>(
            "SELECT to_jsonb(m)-'wid'-'legacy_seq' FROM app.a2a_messages m
             JOIN app.bots a ON a.id=m.sender_bot_id JOIN app.bots b ON b.id=m.receiver_bot_id
             WHERE a.owner_user_id=$1 AND b.owner_user_id=$1 AND a.status<>'deleted' AND b.status<>'deleted'
             ORDER BY m.created_at DESC,m.id LIMIT 100")
            .bind(owner).fetch_all(self.connection()).await.map_err(db_error)?;
        for row in &mut rows {
            if row["status"] == "failed"
                && let Some(raw) = row["result"].as_str()
            {
                let v = serde_json::from_str::<Value>(raw).unwrap_or(Value::Null);
                let reason = public_failure_text(
                    v["result"].as_str().unwrap_or(""),
                    "协作任务未能完成，请稍后再试。",
                );
                #[derive(serde::Serialize)]
                #[serde(rename_all = "camelCase")]
                struct Failure<'a> {
                    agent_id: &'a Value,
                    task_id: &'a Value,
                    status: &'static str,
                    result: &'a str,
                }
                row["result"] = Value::String(
                    serde_json::to_string(&Failure {
                        agent_id: &row["receiver_bot_id"],
                        task_id: &row["child_task_id"],
                        status: "failed",
                        result: reason,
                    })
                    .map_err(|_| CoreError::Internal)?,
                );
            }
        }
        Ok(rows)
    }

    pub async fn state_plan_calls(&mut self, ids: &[&str]) -> Result<Vec<Value>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let owner = core_domain::domains::conversations::user(self.context())?.to_owned();
        sqlx::query_scalar(
            "SELECT jsonb_build_object('id',c.id,'task',c.task_id,'bot',c.bot_id,'tool',c.tool_name,
               'args',c.arguments_json::jsonb,'status',c.status,'start',coalesce(a.decided_at,c.created_at),
               'approval',a.id,'hash',a.argument_hash)
             FROM app.tool_calls c JOIN app.tasks t ON t.id=c.task_id
             LEFT JOIN app.approvals a ON a.tool_call_id=c.id
             WHERE t.owner_user_id=$1 AND c.task_id=ANY($2)
               AND c.tool_name IN ('plan.propose','plan.update') AND c.retention_stage<2
             ORDER BY c.created_at,c.legacy_seq")
            .bind(owner).bind(ids).fetch_all(self.connection()).await.map_err(db_error)
    }
}

/// The last plan replaces the previous card but retains its position in the list.
/// Calls are already ordered by (created_at, legacy_seq).
pub fn task_plans(tasks: &[Value], calls: Vec<Value>) -> Result<Vec<Value>> {
    let by_id: HashMap<_, _> = tasks
        .iter()
        .filter_map(|v| Some((v["id"].as_str()?, v)))
        .collect();
    let mut plans = Vec::<Value>::new();
    let mut positions = HashMap::<String, usize>::new();
    for call in calls {
        let args = &call["args"];
        let Some(steps) = args["steps"].as_array() else {
            continue;
        };
        let id = call["task"].as_str().ok_or(CoreError::Internal)?;
        let note = args["note"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if call["tool"] == "plan.propose" {
            let status = match call["status"].as_str() {
                Some("awaiting_approval") => "waiting",
                Some("rejected") => "rejected",
                Some("cancelled") => "stopped",
                Some("failed") => {
                    if let Some(i) = positions.remove(id) {
                        plans[i] = Value::Null
                    }
                    continue;
                }
                _ => "running",
            };
            let items = steps
                .iter()
                .map(|step| {
                    let mut lines = step["text"].as_str().unwrap_or_default().trim().lines();
                    let mut item =
                        json!({"title":lines.next().unwrap_or_default().trim(),"state":"todo"});
                    let detail = lines.collect::<Vec<_>>().join(" ");
                    if !detail.trim().is_empty() {
                        item["detail"] = json!(detail.trim())
                    }
                    item
                })
                .collect::<Vec<_>>();
            let mut plan = json!({"taskId":id,"botId":call["bot"],"callId":call["id"],
                "title":args["title"].as_str().unwrap_or_default(),"status":status,"steps":items,"startedAt":call["start"]});
            if let Some(note) = note {
                plan["note"] = json!(note)
            }
            if status == "waiting" && !call["approval"].is_null() {
                plan["approvalId"] = call["approval"].clone();
                plan["argumentHash"] = call["hash"].clone();
            }
            if let Some(&i) = positions.get(id) {
                plans[i] = plan
            } else {
                positions.insert(id.to_owned(), plans.len());
                plans.push(plan);
            }
        } else if call["status"] == "succeeded"
            && let Some(&i) = positions.get(id)
            && plans[i]["status"] == "running"
        {
            let plan = &mut plans[i];
            let shown = plan["steps"].as_array_mut().ok_or(CoreError::Internal)?;
            let mut last = None;
            for (i, (item, step)) in shown.iter_mut().zip(steps).enumerate() {
                let done = step["done"] == true;
                if done && item["state"] != "done" {
                    last = Some(i)
                }
                item["state"] = json!(if done { "done" } else { "todo" });
            }
            if let (Some(i), Some(note)) = (last, note) {
                shown[i]["note"] = json!(note)
            }
            if let Some(summary) = args["summary"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                plan["summary"] = json!(summary)
            }
        }
    }
    plans.retain(|v| !v.is_null());
    for plan in &mut plans {
        let task = by_id
            .get(plan["taskId"].as_str().ok_or(CoreError::Internal)?)
            .ok_or(CoreError::Internal)?;
        let ended = !task["ended_at"].is_null();
        if ended {
            plan["endedAt"] = task["ended_at"].clone()
        }
        if plan["status"] != "running" {
            continue;
        }
        let status = if !ended {
            "running"
        } else {
            match task["status"].as_str() {
                Some("cancelled") => "stopped",
                Some("failed") => "failed",
                _ => "done",
            }
        };
        plan["status"] = json!(status);
        if status == "done" {
            continue;
        }
        let steps = plan["steps"].as_array_mut().ok_or(CoreError::Internal)?;
        for (i, step) in steps
            .iter_mut()
            .filter(|s| s["state"] != "done")
            .enumerate()
        {
            if !ended && i > 0 {
                break;
            }
            step["state"] = json!(if i == 0 { status } else { "stopped" });
        }
    }
    Ok(plans)
}
