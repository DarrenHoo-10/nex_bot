use super::*;
use models::normalize;

impl Hub {
    fn watched(&self, key: &str) -> Result<bool> {
        Ok(self
            .0
            .streams
            .lock()
            .map_err(|_| CoreError::Internal)?
            .watchers
            .contains_key(key))
    }
    /// Only authenticated D25 ingress may submit a native completion, including
    /// a deliberate empty prediction. Never accept unattributed suggestions.
    pub async fn native_suggestion(&self, key: &str, socket: Uuid, v: &Value) -> Result<()> {
        let (device, _) = split(key)?;
        if !self.current(device, socket) {
            return Err(CoreError::Forbidden);
        }
        let Some(turn) = v["sourceTurnId"].as_str().and_then(canonical_turn) else {
            return Ok(());
        };
        let text = normalize(v["text"].as_str().ok_or(CoreError::Invalid)?);
        let mut tx = self.0.store.read(&self.0.job).await?;
        if tx.cli_settings("next-step/settings").await?["enabled"] != true {
            return Ok(());
        }
        let (session, items) = tx.cli_next_context(key, &self.0.cipher).await?;
        if latest_turn(&session, &items) != Some(turn) {
            return Ok(());
        }
        drop(tx);
        let job = &self.0.job;
        let fence = job.claim(&self.0.store, &self.call()).await?;
        let publish = match self
            .register_cli_result(
                job,
                &fence,
                Completion::Native {
                    device,
                    socket,
                    key,
                    turn,
                    text: &text,
                },
            )
            .await
        {
            Ok(value) => value,
            Err(CoreError::Conflict | CoreError::InputMismatch) => false,
            Err(e) => return Err(e),
        };
        if publish
            && self.watched(key)?
            && self.current(device, socket)
            && self
                .links()?
                .get(device)
                .and_then(|l| l.sessions.get(key))
                .is_some_and(|s| s["state"] == "idle")
        {
            self.emit(json!({"type":"suggestion","key":key,"source":"native","text":text,"sourceTurnId":turn}))
        }
        Ok(())
    }

    async fn next_input(
        &self,
        ctx: &WorkspaceContext,
        t: &Task,
    ) -> Result<Option<(Value, String, String)>> {
        if !self.watched(&t.key)? {
            return Ok(None);
        }
        let mut tx = self.0.store.read(ctx).await?;
        let end = t.input["endedAt"].as_i64().ok_or(CoreError::Invalid)?;
        if tx.cli_settings("next-step/settings").await?["enabled"] != true
            || !tx.cli_eligible(&t.key, end).await?
            || tx.cli_step_cooling(&t.key).await?
        {
            return Ok(None);
        }
        let (session, items) = tx.cli_next_context(&t.key, &self.0.cipher).await?;
        let Some(turn) = latest_turn(&session, &items) else {
            return Ok(None);
        };
        if tx.cli_native(&t.key, turn).await?
            || matches!(
                session["ledger"]["outcome"].as_str(),
                Some("error" | "interrupted" | "open")
            )
        {
            return Ok(None);
        }
        let book = tx.model_book(None).await?;
        let Some(conn) = book
            .default_connection()
            .filter(|c| c.enabled && c.status == "active" && !c.default_model.is_empty())
        else {
            return Ok(None);
        };
        let selection = json!({"connectionId":conn.id,"model":conn.default_model});
        Ok(models::next_content(&session, &items).map(|content| (selection, content, turn.into())))
    }

    pub(super) async fn model_effect(
        &self,
        ctx: &WorkspaceContext,
        t: &Task,
        call: &Call,
    ) -> Result<Value> {
        let port = self.assistance()?;
        let mut turn = t.input["sourceTurnId"].as_str().map(str::to_owned);
        let reply = if t.reconcile {
            port.receipt(ctx, &t.kind, &t.source, call).await?
        } else {
            let (selection, content) = if t.kind == "next_step" {
                let Some((sel, content, id)) = self.next_input(ctx, t).await? else {
                    return Ok(Value::Null);
                };
                turn = Some(id);
                (sel, Some(content))
            } else {
                let current = self.settings(ctx, "summary-settings", call).await?;
                if current["available"] != true
                    || current["version"] != t.input["settings"]["version"]
                {
                    return Err(CoreError::Conflict);
                }
                (current["selection"].clone(), None)
            };
            let (request, reserve) = models::request(t, selection.clone(), content);
            let mut tx = self.write_workflow(ctx, call).await?;
            match tx
                .cli_book(t, string(&selection, "model")?, reserve)
                .await?
            {
                Booking::Existing => return Err(CoreError::UnknownEffect),
                Booking::NoBot => return Ok(json!({"skipped":true})),
                Booking::Exhausted => return Ok(json!({"budgetSpent":true})),
                Booking::Reserved => {
                    if let Some(id) = turn.as_deref() {
                        tx.cli_pin_suggestion(t, id, &self.0.cipher).await?;
                    }
                    tx.commit().await?;
                }
            }
            let mut timeout = call.clone();
            if t.kind == "next_step" {
                timeout.deadline = timeout
                    .deadline
                    .min(Instant::now() + Duration::from_secs(15));
            }
            port.perform(ctx, &request, &timeout).await?
        };
        let mut parsed = models::result(&t.kind, reply);
        if let Some(turn) = turn {
            parsed["sourceTurnId"] = json!(turn)
        }
        Ok(parsed)
    }

    pub(super) async fn next_allowed(
        &self,
        tx: &mut core_store::postgres::PgRead,
        t: &Task,
        v: &Value,
    ) -> Result<bool> {
        let Some(turn) = v["sourceTurnId"].as_str() else {
            return Ok(false);
        };
        if tx.cli_settings("next-step/settings").await?["enabled"] != true
            || tx.cli_native(&t.key, turn).await?
            || !self.watched(&t.key)?
        {
            return Ok(false);
        }
        let (session, items) = tx.cli_next_context(&t.key, &self.0.cipher).await?;
        Ok(latest_turn(&session, &items) == Some(turn)
            && session["state"] == "idle"
            && tx
                .cli_eligible(
                    &t.key,
                    t.input["endedAt"].as_i64().ok_or(CoreError::Invalid)?,
                )
                .await?)
    }
}
