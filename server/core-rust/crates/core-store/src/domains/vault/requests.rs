use super::*;
use crate::postgres::capacity::{CapacityError, Observation};
pub enum CardLookup<'a> {
    Id(&'a str),
    Message(&'a str),
    Cli(&'a str),
}
pub enum Decision {
    Submit,
    Dismiss,
    Reveal,
}
impl<M: Send> PgTx<M> {
    pub async fn vault_card(&mut self, lookup: CardLookup<'_>) -> Result<Option<Value>> {
        let (column, id) = match lookup {
            CardLookup::Id(id) => ("id", id),
            CardLookup::Message(id) => ("message_id", id),
            CardLookup::Cli(id) => ("cli_request_id", id),
        };
        sqlx::query_scalar(&format!("SELECT jsonb_strip_nulls(jsonb_build_object(
         'requestId',r.id,'kind',r.kind,'itemId',r.item_id,'scene',coalesce(nullif(r.scene,''),v.scene,''),
         'form',coalesce(r.form_json,v.form_json,'{{\"fields\":[]}}'::jsonb),
         'status',CASE WHEN status='pending' AND expires_at<=extract(epoch FROM clock_timestamp())*1000 THEN 'expired' ELSE status END,
         'update',r.kind='fill' AND r.item_id IS NOT NULL AND (status<>'provided' OR v.created_at<r.created_at),
         'expiresAt',expires_at,'decidedAt',decided_at,'decidedDevice',nullif(decided_device,'')))
         FROM app.vault_requests r LEFT JOIN app.vault_items v ON r.wid=v.wid AND r.item_id=v.id
         WHERE r.wid=$1 AND r.{column}=$2 ORDER BY r.created_at DESC,r.id LIMIT 1"))
            .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn vault_cli_target(&mut self, rid: &str) -> Result<Option<(String, String)>> {
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT requester, cli_request_id FROM app.vault_requests WHERE wid=$1 AND id=$2",
        )
        .bind(self.context().wid())
        .bind(rid)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((requester, Some(cli_request_id))) = row else {
            return Ok(None);
        };
        let Some(key) = requester.strip_prefix("cli:") else {
            return Ok(None);
        };
        if core_domain::domains::cli_sessions::session_key(key).is_none()
            || cli_request_id.is_empty()
            || cli_request_id.encode_utf16().count() > 128
        {
            return Ok(None);
        }
        Ok(Some((key.to_owned(), cli_request_id)))
    }
    pub async fn vault_request_status(&mut self, rid: &str) -> Result<Option<String>> {
        sqlx::query_scalar("SELECT status FROM app.vault_requests WHERE wid=$1 AND id=$2")
            .bind(self.context().wid())
            .bind(rid)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)
    }
}
impl PgWrite {
    pub async fn vault_attach(
        &mut self,
        id: &str,
        message: Option<&str>,
        cli: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE app.vault_requests SET message_id=coalesce($3,message_id),cli_request_id=coalesce($4,cli_request_id) WHERE wid=$1 AND id=$2")
            .bind(self.context().wid()).bind(id).bind(message).bind(cli).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    async fn expire_cards(&mut self, now: i64) -> Result<bool> {
        let rows: Vec<(bool, Option<String>)> = sqlx::query_as(
            "UPDATE app.vault_requests SET status='expired' WHERE wid=$1 AND ctid=ANY(ARRAY(
                SELECT ctid FROM app.vault_requests WHERE wid=$1 AND status='pending' AND expires_at<=$2 ORDER BY expires_at LIMIT 128))
             RETURNING (cli_request_id IS NOT NULL AND cli_request_id<>'' AND requester LIKE 'cli:%'), cli_request_id",
        )
        .bind(self.context().wid())
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let n = rows.len();
        let mut any_cli = false;
        for (is_cli, cli_id) in rows {
            if is_cli {
                any_cli = true;
                if let Some(id) = cli_id.as_deref().filter(|s| !s.is_empty()) {
                    self.queue_withdraw("request", id, now).await?;
                }
            }
        }
        if any_cli {
            self.notify_on_commit(crate::postgres::topics::VAULT_CLI);
            self.notify_push_activity();
        }
        Ok(n == 128)
    }
    pub async fn vault_expire_cli(&mut self) -> Result<(usize, bool)> {
        let now = self.vault_now().await?;
        let expired: Vec<String> = sqlx::query_scalar(
            "UPDATE app.vault_requests SET status='expired' WHERE wid=$1 AND ctid=ANY(ARRAY(
                SELECT ctid FROM app.vault_requests
                WHERE wid=$1 AND status='pending' AND expires_at<=$2
                  AND cli_request_id IS NOT NULL AND cli_request_id<>'' AND requester LIKE 'cli:%'
                ORDER BY expires_at LIMIT 128))
             RETURNING cli_request_id",
        )
        .bind(self.context().wid())
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let n = expired.len();
        for cli_id in &expired {
            self.queue_withdraw("request", cli_id, now).await?;
        }
        if n > 0 {
            self.notify_on_commit(crate::postgres::topics::VAULT_CLI);
            self.notify_push_activity();
        }
        Ok((n, n == 128))
    }
    /// For callers in the Bot and CLI domains. requester is obtained from their authenticated context.
    pub async fn vault_issue(
        &mut self,
        requester: &str,
        reveal: bool,
        input: &Value,
    ) -> Result<Value> {
        if reveal {
            return self
                .vault_issue_once(requester, true, input)
                .await
                .map_err(CapacityError::into_core);
        }
        // Superseding older cards is part of the same attempt as counting them.
        retry_capacity!(self, |tx| tx
            .vault_issue_once(requester, false, input)
            .await)
        .await
    }
    async fn vault_issue_once(
        &mut self,
        requester: &str,
        reveal: bool,
        input: &Value,
    ) -> CapacityResult<Value> {
        let requester = requester.trim();
        if requester.is_empty() {
            return Err(error(400, "缺少发起方标识").into());
        }
        let now = self.vault_now().await?;
        self.expire_cards(now).await?;
        let wid = self.context().wid();
        let kind = if reveal { "reveal" } else { "fill" };
        let tool_call_id = input["toolCallId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let conv = input["conversationId"].as_str().filter(|c| !c.is_empty());
        let cli_req = input["cliRequestId"].as_str().filter(|c| !c.is_empty());
        let req_item_id = if reveal || !(input["itemId"].is_null() || input["itemId"] == "") {
            Some(vault::item_id(input["itemId"].as_str().unwrap_or(""))?)
        } else {
            None
        };
        let req_expected = input
            .get("expectedVersion")
            .filter(|v| !v.is_null())
            .map(version)
            .transpose()?;
        let req_scene = if input.get("scene").is_some_and(|v| !v.is_null())
            || (!reveal && req_item_id.is_none())
        {
            Some(vault::scene(&input["scene"])?)
        } else {
            None
        };
        let req_form = if input.get("form").is_some_and(|v| !v.is_null())
            || (!reveal && req_item_id.is_none())
        {
            Some(vault::form(&input["form"])?)
        } else {
            None
        };
        let request_hash =
            core_domain::legacy_digest::hash(&core_domain::legacy_digest::canonical(&json!({
                "kind": kind,
                "requester": requester,
                "conversationId": conv,
                "cliRequestId": cli_req,
                "itemId": req_item_id,
                "scene": req_scene,
                "form": req_form,
                "expectedVersion": req_expected,
            })));
        if let Some(call_id) = tool_call_id
            && let Some((existing_id, existing_hash, existing_msg)) =
                sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
                    "SELECT id,request_hash,message_id
                     FROM app.vault_requests
                     WHERE wid=$1 AND tool_call_id=$2 LIMIT 1",
                )
                .bind(wid)
                .bind(call_id)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?
        {
            let reusable = match existing_hash.as_deref() {
                Some(stored) => {
                    if stored != request_hash {
                        return Err(CoreError::InputMismatch.into());
                    }
                    true
                }
                // Legacy imported rows lack a canonical request digest: return
                // their current status as non-reusable and never republish.
                None => false,
            };
            let card = self
                .vault_card(CardLookup::Id(&existing_id))
                .await?
                .ok_or(CoreError::Internal)?;
            let status = card["status"].as_str().unwrap_or("pending").to_owned();
            return Ok(json!({
                "requestId": existing_id,
                "card": card,
                "status": status,
                "reused": true,
                "reusable": reusable,
                "attached": reusable && existing_msg.is_some(),
            }));
        }
        let existing = if let Some(item_id) = req_item_id {
            self.vault_item(item_id, true).await?
        } else {
            self.capacity().await?;
            Value::Null
        };
        let id = existing["id"].as_str();
        let expected = existing["version"].as_i64();
        if !reveal && id.is_some() && req_expected.is_some() && req_expected != expected {
            return Err(error(409, CHANGED).into());
        }
        let scene = if id.is_some() && (reveal || req_scene.is_none()) {
            string(&existing, "scene")?
        } else {
            req_scene.ok_or_else(|| error(400, "请输入场景名称"))?
        };
        let form = if id.is_some() && (reveal || req_form.is_none()) {
            existing["form"].clone()
        } else {
            req_form.ok_or_else(|| error(400, "请输入字段定义"))?
        };
        let fill_cards = if !reveal && (conv.is_some() || requester.starts_with("cli:")) {
            Some(Observation::fill_cards(self, conv, requester).await?)
        } else {
            None
        };
        if !reveal {
            self.unique_scene(
                scene,
                id.unwrap_or(""),
                if id.is_none() {
                    "，如需更新请传 secretId"
                } else {
                    ""
                },
            )
            .await?;
            let superseded: Vec<Option<String>> = sqlx::query_scalar("UPDATE app.vault_requests SET status='superseded',decided_at=$5 WHERE wid=$1 AND requester=$2 AND kind='fill'
                AND status='pending' AND expires_at>$5 AND (lower(scene COLLATE \"C\")=lower($3 COLLATE \"C\") OR item_id=$4) RETURNING cli_request_id")
                .bind(wid).bind(requester).bind(scene).bind(id).bind(now).fetch_all(self.connection()).await.map_err(db_error)?;
            for cli_id in superseded.into_iter().flatten().filter(|s| !s.is_empty()) {
                self.queue_withdraw("request", &cli_id, now).await?;
            }
            if let Some(slots) = &fill_cards {
                let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.vault_requests WHERE wid=$1 AND status='pending' AND kind='fill'
                    AND expires_at>$4 AND (conversation_id=$2 OR ($2 IS NULL AND requester=$3))").bind(wid).bind(conv).bind(requester).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
                if n >= 3 {
                    // A concurrent replacement can become visible to this count
                    // after the supersede statement already missed the new card.
                    slots.check_current(self).await?;
                    return Err(error(
                        429,
                        if conv.is_some() {
                            "当前对话待填写的密钥卡片已达上限（3 张）"
                        } else {
                            "当前会话待填写的密钥卡片已达上限（3 张）"
                        },
                    )
                    .into());
                }
            }
        }
        if let Some(slots) = fill_cards {
            slots.try_reserve(self).await?;
        }
        let rid = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO app.vault_requests(wid,id,kind,item_id,scene,form_json,requester,conversation_id,cli_request_id,tool_call_id,status,created_at,expires_at,expected_version,request_hash)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'pending',$11,$12,$13,$14)")
            .bind(wid).bind(&rid).bind(kind).bind(id).bind(scene).bind(form).bind(requester)
            .bind(conv).bind(cli_req).bind(tool_call_id).bind(now).bind(now+if reveal{600000}else{86400000}).bind(expected).bind(&request_hash)
            .execute(self.connection()).await.map_err(db_error)?;
        if let Some(cli_id) = cli_req.filter(|id| !id.is_empty())
            && requester.starts_with("cli:")
        {
            self.notify_on_commit(crate::postgres::topics::VAULT_CLI);
            self.queue_apple_if_enabled(
                &format!("card:{cli_id}"),
                crate::domains::sync_push::Audience::Cli,
                now,
            )
            .await?;
            self.notify_push_activity();
        }
        let card = self
            .vault_card(CardLookup::Id(&rid))
            .await?
            .ok_or(CoreError::Internal)?;
        Ok(json!({"requestId":rid,"card":card,"status":"pending"}))
    }
    pub async fn vault_decide(
        &mut self,
        key: &VaultKey,
        rid: &str,
        op: Decision,
        input: &Value,
        session: &str,
        device: Option<&str>,
    ) -> Result<Value> {
        if matches!(op, Decision::Reveal) {
            return retry_capacity!(self, |tx| {
                tx.vault_decide_once(key, rid, Decision::Reveal, input, session, device)
                    .await
            })
            .await;
        }
        // Submit retries only the nested create. Never repeat wakeups or edits.
        self.vault_decide_once(key, rid, op, input, session, device)
            .await
            .map_err(CapacityError::into_core)
    }
    async fn vault_decide_once(
        &mut self,
        key: &VaultKey,
        rid: &str,
        op: Decision,
        input: &Value,
        session: &str,
        device: Option<&str>,
    ) -> CapacityResult<Value> {
        let now = self.vault_now().await?;
        let wid = self.context().wid();
        let reveal_quota = if matches!(op, Decision::Reveal) {
            let quota = Budget::VaultReveals.observe(self).await?;
            let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.vault_events WHERE wid=$1 AND action='reveal' AND created_at>$2")
                .bind(wid).bind(now-3600000).fetch_one(self.connection()).await.map_err(db_error)?;
            if n >= 20 {
                return Err(error(429, "查看次数已达每小时上限，请稍后再试").into());
            }
            Some(quota)
        } else {
            None
        };
        let (kind, missing, expired, used, status) = match op {
            Decision::Submit => (
                Some("fill"),
                "填写卡片不存在",
                "填写卡片已过期",
                "该填写卡片已处理或已失效",
                "provided",
            ),
            Decision::Dismiss => (
                None,
                "请求卡片不存在",
                "该卡片已过期",
                "该卡片已处理或已失效",
                "dismissed",
            ),
            Decision::Reveal => (
                Some("reveal"),
                "查看卡片不存在",
                "查看卡片已过期",
                "该查看卡片已使用或已失效",
                "revealed",
            ),
        };
        let r:Value=sqlx::query_scalar("SELECT to_jsonb(r) FROM app.vault_requests r WHERE wid=$1 AND id=$2 AND ($3::text IS NULL OR kind=$3)")
            .bind(wid).bind(rid).bind(kind).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(404,missing))?;
        if r["status"] != "pending" {
            if matches!(op, Decision::Reveal)
                && let Some(name) = r["decided_device"].as_str().filter(|s| !s.is_empty())
            {
                return Err(error(409, format!("已在 {name} 查看")).into());
            }
            return Err(error(409, used).into());
        }
        if r["expires_at"].as_i64().is_none_or(|t| t <= now) {
            return Err(error(409, expired).into());
        }
        let actor = format!("user:{session}");
        let a = Audit::app(&actor, r["tool_call_id"].as_str());
        let requester = string(&r, "requester")?;
        let result = match op {
            Decision::Submit => {
                let body = json!({"expectedVersion":r["expected_version"],"scene":r["scene"],"form":r["form_json"],"values":input["values"]});
                let item = if let Some(id) = r["item_id"].as_str() {
                    if r["expected_version"].is_null() {
                        return Err(error(409, "密钥版本已变化，请重新发起填写").into());
                    }
                    self.vault_edit(key, id, Edit::Fill, &body, &a).await?
                } else {
                    self.vault_create(key, &body, requester, &a).await?
                };
                json!({"ok":true,"requestId":rid,"itemId":item["id"],"scene":item["scene"],"version":item["version"]})
            }
            Decision::Dismiss => json!({"ok":true,"requestId":rid}),
            Decision::Reveal => {
                let id = string(&r, "item_id")?;
                let item = self.vault_item(id, true).await?;
                if !r["expected_version"].is_null() && r["expected_version"] != item["version"] {
                    return Err(error(409, used).into());
                }
                let values = self.vault_open(key, id).await?;
                json!({"itemId":id,"scene":item["scene"],"form":item["form"],"values":values.reveal(),"revealedAt":now,"ttlMs":30000})
            }
        };
        let updated=sqlx::query("UPDATE app.vault_requests SET status=$3,item_id=coalesce($4,item_id),decided_by_session_id=$5,decided_device=$6,decided_at=$7
            WHERE wid=$1 AND id=$2 AND status='pending' AND expires_at>$7")
            .bind(wid).bind(rid).bind(status).bind(result["itemId"].as_str()).bind(session).bind(device).bind(now)
            .execute(self.connection()).await.map_err(db_error)?;
        if updated.rows_affected() != 1 {
            return Err(error(409, used).into());
        }
        if let Some(quota) = reveal_quota {
            quota.try_reserve(self).await?;
            self.audit_vault(string(&r, "item_id")?, "reveal", &a, now)
                .await?;
        }
        if r["kind"] == "fill" {
            self.queue_vault_wakeup(&r, &result, session, now).await?
        }
        if requester.starts_with("cli:")
            && let Some(cli_id) = r["cli_request_id"].as_str().filter(|s| !s.is_empty())
        {
            self.queue_withdraw("request", cli_id, now).await?;
            self.notify_on_commit(crate::postgres::topics::VAULT_CLI);
            self.notify_push_activity();
        }
        Ok(result)
    }

    pub async fn vault_purge(&mut self) -> Result<bool> {
        let now = self.vault_now().await?;
        let wid = self.context().wid();
        let expired = self.expire_cards(now).await?;
        let removed=sqlx::query("DELETE FROM app.vault_wakeups WHERE wid=$1 AND ctid=ANY(ARRAY(SELECT ctid FROM app.vault_wakeups WHERE wid=$1 AND status IN ('delivered','dead') AND coalesce(delivered_at,created_at)<=$2 ORDER BY coalesce(delivered_at,created_at) LIMIT 256))")
            .bind(wid).bind(now-604800000).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        let cutoff = now - 2_592_000_000;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM app.vault_items WHERE wid=$1 AND deleted_at<=$2
             ORDER BY deleted_at,id LIMIT 32",
        )
        .bind(wid)
        .bind(cutoff)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let more = expired || removed == 256 || ids.len() == 32;
        if ids.is_empty() {
            return Ok(more);
        }
        // A single long-lived item may own many historical cards. Bound
        // that work as well, leaving the parent until its final page.
        let cards: i64 = sqlx::query_scalar(
            "WITH cards AS (
                DELETE FROM app.vault_requests WHERE wid=$1 AND ctid=ANY(ARRAY(
                    SELECT r.ctid FROM app.vault_requests r
                    JOIN app.vault_items v ON v.wid=r.wid AND v.id=r.item_id
                    WHERE r.wid=$1 AND r.item_id=ANY($2) AND v.deleted_at<=$3 LIMIT 128))
                RETURNING id), wakes AS (
                DELETE FROM app.vault_wakeups WHERE wid=$1 AND request_id IN (SELECT id FROM cards))
                SELECT count(*) FROM cards",
        )
        .bind(wid)
        .bind(&ids)
        .bind(cutoff)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        // A restore may have won since candidate selection. Only purge the
        // ciphertext and audit items actually deleted by this transaction.
        let purged: Vec<String> = sqlx::query_scalar(
            "DELETE FROM app.vault_items v WHERE v.wid=$1 AND v.id=ANY($2) AND v.deleted_at<=$3
             AND NOT EXISTS (SELECT FROM app.vault_requests r WHERE r.wid=v.wid AND r.item_id=v.id)
             RETURNING v.id",
        )
        .bind(wid)
        .bind(&ids)
        .bind(cutoff)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if !purged.is_empty() {
            self.vault_masks_changed();
            sqlx::query(
                "WITH items AS (SELECT unnest($2::text[]) AS id), removed AS (
                    DELETE FROM app.secrets WHERE wid=$1 AND id IN (SELECT 'vault:'||id FROM items))
                 INSERT INTO app.vault_events(wid,id,item_id,actor,action,channel,created_at)
                 SELECT $1,gen_random_uuid()::text,id,'system','purge','app',$3 FROM items",
            )
            .bind(wid)
            .bind(&purged)
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        Ok(more || cards == 128)
    }
}
