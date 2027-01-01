use super::*;
use core_domain::{domains::vault::Masks, error::task_failure};
use std::collections::HashMap;

pub(super) async fn roster(
    tx: &mut PgRead,
    selection: &sync::Selection,
    live: &Live,
) -> Result<Value> {
    let ext = tx
        .external_list()
        .await?
        .into_iter()
        .map(|v| {
            Ok((
                v["botId"].as_str().ok_or(CoreError::Internal)?.to_owned(),
                v,
            ))
        })
        .collect::<Result<HashMap<_, _>>>()?;
    let external = ext.keys().cloned().collect::<Vec<_>>();
    let profiles = tx.bot_profiles(&external).await?;
    let mut inbox = tx
        .state_inboxes(selection.view == sync::View::Workspace)
        .await?;
    let (_, models) = selection
        .rows
        .models
        .get_or_try_init(|| tx.state_models())
        .await?;
    let masks = selection
        .rows
        .masks
        .get_or_try_init(|| tx.vault_masks(&live.vault))
        .await?;
    let mut bots = Vec::with_capacity(profiles.len());
    for mut bot in profiles {
        let id = bot["id"].as_str().ok_or(CoreError::Internal)?.to_owned();
        let Some((fields, alert)) = inbox.remove(&id) else {
            continue;
        };
        let row = bot.as_object_mut().ok_or(CoreError::Internal)?;
        row.extend(fields.as_object().ok_or(CoreError::Internal)?.clone());
        if row["policy_json"].is_null() {
            row.remove("policy_json");
            row.remove("policy_version");
        }
        if row["expertise_json"].is_null() {
            row.remove("expertise_json");
        }
        if let Some(Value::Object(settings)) = models.get(&id).cloned() {
            row.extend(settings)
        }
        if let Some(e) = ext.get(&id) {
            for (name, key) in [
                ("external_platform", "platform"),
                ("external_wake_status", "wakeStatus"),
                ("external_wake_error", "wakeError"),
                ("external_linked_device_id", "linkedDeviceId"),
                ("external_last_seen_at", "lastSeenAt"),
                ("external_signal_last_seen_at", "signalLastSeenAt"),
                ("external_checkin_every_minutes", "checkinEveryMinutes"),
            ] {
                row.insert(name.into(), e[key].clone());
            }
        }
        if bot["last_message_kind"] == "error" {
            bot["last_message"] = json!(task_failure(
                bot["last_message"].as_str().unwrap_or_default()
            ))
        }
        preview(&mut bot, alert.unwrap_or_default(), masks);
        bots.push(bot);
    }
    Ok(json!({"bots":bots}))
}

fn preview(bot: &mut Value, row: Value, masks: &Masks) {
    let title = clean(masks, &bot["name"], false);
    let title = if title.is_empty() {
        "助手".to_owned()
    } else {
        title
    };
    bot["notification_title"] = json!(title);
    bot["notification_urgent"] = json!(false);
    bot["notification_report"] = json!(false);
    if bot["unread_count"].as_i64().unwrap_or(0) == 0 {
        return;
    }
    let source = row["source_key"].as_str().unwrap_or_default();
    let reminder = source.starts_with("knowledge-reminder:");
    let job = source.starts_with("job-report:");
    let routine = source.starts_with("routine-report:");
    let report = job || routine;
    let error = report
        && (row["kind"] == "error"
            || matches!(row["state"].as_str(), Some("failed" | "blocked"))
            || routine && row["task_status"] == "failed");
    let question = job && row["state"] == "question";
    bot["notification_seq"] = json!(row["seq"].as_i64().unwrap_or(0));
    bot["notification_is_knowledge_reminder"] = json!(i32::from(reminder));
    bot["notification_report"] = json!(report);
    bot["notification_urgent"] = json!(error || question);
    if report {
        let stage = if error {
            "error"
        } else if question {
            "asked"
        } else {
            "done"
        };
        bot["notification_stage"] = json!(stage);
        if let Some(started) = row["task_created_at"].as_i64().filter(|&v| v > 0)
            && let Some(ended) = row["task_ended_at"]
                .as_i64()
                .or_else(|| row["msg_created_at"].as_i64())
        {
            bot["notification_duration_ms"] = json!(ended.saturating_sub(started).max(0));
        }
    }
    bot["notification_report_title"] = if report {
        json!(report_title(
            masks,
            &title,
            if job { &row["title"] } else { &row["routine"] }
        ))
    } else {
        Value::Null
    };
    bot["notification_preview"] = if row.is_null() {
        Value::Null
    } else if reminder {
        json!("有新的主动提醒，打开 NexBot 查看")
    } else {
        let mut content = row["summary"]
            .as_str()
            .or_else(|| row["content"].as_str())
            .unwrap_or_default();
        if question && let Some(s) = row["question"].as_str().filter(|s| !s.is_empty()) {
            content = s;
        }
        let text = report_text(masks, content, question, row["state"].as_str(), error);
        json!(if text.is_empty() && !report {
            "发来新消息".into()
        } else if text.is_empty() {
            "查看最新回复".into()
        } else {
            text
        })
    };
}
