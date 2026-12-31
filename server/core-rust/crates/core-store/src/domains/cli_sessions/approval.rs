//! Bounded D25 request snapshot for one D09 review. Only the digest of
//! the live socket/session generations participates in the stored ticket.
use super::*;
use core_domain::domains::approvals::{Cli, Origin, Review};

impl PgWrite {
    pub async fn cli_review(
        &mut self,
        source: &str,
        id: &str,
        cipher: &WorkspaceCipher,
        live: impl FnOnce(&str) -> Option<(Uuid, Uuid, Value)> + Send,
    ) -> Result<Option<Review>> {
        let row: Option<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(r) FROM app.cli_agent_requests r
          JOIN app.cli_agent_sessions s ON (s.wid,s.key)=(r.wid,r.session_key)
          WHERE r.wid=app.current_wid() AND r.id=$1 AND r.kind='permission'
          AND r.status='pending' AND r.decision_json IS NULL AND r.expires_at>$2 AND NOT r.team_held
          AND r.tool NOT LIKE 'nexbot:%' AND s.state<>'stopped' AND s.hidden=0 AND s.engine=$3
          FOR UPDATE OF r",
        )
        .bind(id)
        .bind(now_ms())
        .bind(source)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(row) = row else { return Ok(None) };
        let key = field(&row, "session_key")?;
        let Some((socket, generation, s)) = live(key) else {
            return Ok(None);
        };
        let Some((device, _)) = session_key(key) else {
            return Ok(None);
        };
        if s["engine"] != source || !self.cli_pin_device(device, socket).await? {
            return Ok(None);
        }
        let extra: Value = row["options_json"]
            .as_str()
            .map(|v| cipher.decrypt_json(v))
            .transpose()?
            .unwrap_or_default();
        let summary: Value = cipher.decrypt_json(field(&row, "summary_json")?)?;
        let options = extra
            .get("options")
            .map(|v| serde_json::from_value(v.clone()).unwrap_or_default());
        let mut context = json!({"engine":source,"permissions":s["permissions"],"cwd":s["cwd"],"model":s["model"],"title":s["title"]});
        let mut card = Review {
            id: id.to_owned(),
            source: source.into(),
            tool: field(&row, "tool")?.into(),
            summary: field(&summary, "summary")?.into(),
            expires: counter(&row["expires_at"])?,
            detail: extra["detail"].as_str().map(str::to_owned),
            origin: Origin::Cli(Box::new(Cli {
                key: key.into(),
                kind: "permission".into(),
                online: true,
                stopped: s["state"] == "stopped",
                questions: extra.get("questions").is_some(),
                secret: ["secret", "sensitive"]
                    .iter()
                    .any(|k| extra.get(*k).is_some_and(|v| !v.is_null() && v != false)),
                options,
                link_generation: socket,
                live_generation: generation,
                terminal: s["terminal"].to_string(),
                permissions: s["permissions"].to_string(),
                cwd: field(&s, "cwd")?.to_owned(),
                account_id: s["accountId"].as_str().map(str::to_owned),
                last_message: None,
            })),
            context: Value::Null,
        };
        if !matches!(card.gate(), core_domain::domains::approvals::Gate::Review) {
            return Ok(Some(card));
        }
        let worker: Option<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('name',w.name,'role',w.role,'title',t.title,'spec',t.spec)
          FROM app.cli_team_workers w JOIN app.cli_team_tasks t ON (w.wid,w.id)=(t.wid,t.worker_id)
          WHERE w.wid=app.current_wid() AND w.session_key=$1 AND t.status='running'
          ORDER BY t.updated_at DESC,t.id DESC LIMIT 1",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some(mut w) = worker {
            w["task"] = json!(cipher.decrypt(field(&w, "spec")?)?.as_str());
            w.as_object_mut().ok_or(CoreError::Invalid)?.remove("spec");
            context["worker"] = w;
        }
        let title:Option<String>=sqlx::query_scalar("SELECT title FROM app.bot_cli_dispatches
          WHERE wid=app.current_wid() AND session_key=$1 AND status='running' ORDER BY updated_at DESC,id DESC LIMIT 1")
          .bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(t) = title {
            context["dispatchedByBot"] = json!(t);
        }
        let mut items:Vec<String>=sqlx::query_scalar("SELECT body FROM app.cli_current_conversation WHERE wid=app.current_wid() AND session_key=$1 ORDER BY seq DESC,ts DESC,legacy_seq DESC LIMIT 32")
            .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        if items.is_empty() {
            items=sqlx::query_scalar("SELECT body FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 ORDER BY seq DESC,ts DESC,legacy_seq DESC LIMIT 32")
                .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        }
        let mut recent = Vec::new();
        for item in items {
            let v: Value = cipher.decrypt_json(&item)?;
            // Native transcripts echo queued agent messages as user input.
            // Keep the attributed outbox copy below as the review evidence.
            if v["kind"] == "user"
                && v["text"]
                    .as_str()
                    .is_some_and(|t| t.trim_start().starts_with(messages::NOTICE))
            {
                continue;
            }
            if matches!(v["kind"].as_str(), Some("user" | "assistant")) {
                recent
                    .push(json!({"role":v["kind"],"text":v["text"].as_str().unwrap_or_default()}));
                if recent.len() == 5 {
                    break;
                }
            }
        }
        recent.reverse();
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,body FROM app.cli_agent_outbox
          WHERE wid=app.current_wid() AND session_key=$1 AND status IN ('sent','confirmed')
          ORDER BY seq DESC,id DESC LIMIT 3",
        )
        .bind(key)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if let Origin::Cli(c) = &mut card.origin {
            c.last_message = rows.first().map(|v| v.0.clone());
        }
        let mut messages = Vec::new();
        for (_, body) in rows.into_iter().rev() {
            let msg: Value = cipher.decrypt_json(&body)?;
            let actor = msg["actor"].as_str().unwrap_or_default();
            messages.push(json!({"text":msg["text"].as_str().unwrap_or_default(),"source":if recovery::human(actor){"user"}else{"dispatch"}}));
        }
        context["recent"] = json!(recent);
        context["messages"] = json!(messages);
        card.context = context;
        Ok(Some(card))
    }
}

impl PgWrite {
    /// Exactly one producer can move a reserved answer to the normal D25
    /// receipt key. Losing its commit never authorizes a second send.
    pub async fn take_review_answer(
        &mut self,
        id: &str,
        key: &str,
        socket: Uuid,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<Dispatch>> {
        let Some((device, _)) = session_key(key) else {
            return Err(CoreError::Invalid);
        };
        let row:Option<(String,String,i64)>=sqlx::query_as("UPDATE app.cli_op_receipts r SET source_key='answer:'||a.id
            FROM app.cli_agent_ops o, app.cli_agent_requests a
            WHERE r.wid=app.current_wid() AND r.source_key='auto-approval:'||$1 AND r.socket=$2
            AND (o.wid,o.id)=(r.wid,r.op_id) AND o.status='sent' AND r.reply IS NULL AND o.op='answer' AND o.created_by='system'
            AND (a.wid,a.id,a.session_key)=(r.wid,$1,$3) AND a.status='pending' AND a.decision_json IS NOT NULL
            AND o.session_key=a.session_key AND o.device_id=$4
            RETURNING o.id,a.decision_json,least(r.deadline,a.expires_at)")
            .bind(id).bind(socket).bind(key).bind(device).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((op, body, deadline)) = row else {
            return Ok(None);
        };
        Ok(Some(Dispatch {
            device: device.into(),
            id: op,
            op: "answer".into(),
            args: cipher.decrypt_json(&body)?,
            timeout: deadline.saturating_sub(now_ms()),
        }))
    }

    pub async fn review_session(&mut self, ticket: &str) -> Result<Option<String>> {
        sqlx::query_scalar("SELECT a.session_key FROM app.approval_reviews r JOIN app.cli_agent_requests a
          ON (a.wid,a.id)=(r.wid,r.request_id) WHERE r.wid=app.current_wid() AND r.id=$1 AND r.source<>'NexBot'")
            .bind(ticket).fetch_optional(self.connection()).await.map_err(db_error)
    }
}
