use super::*;
use crate::domains::cli_environment::CommandReceipt;
use crate::postgres::PgRead;
use core_domain::domains::cli_environment::calls::{Command, Live, Request, SESSION_ENDED, Secret};

pub enum Outcome {
    Saved(Value),
    Waiting(String, tokio::time::Instant),
    Material(Value),
    Ack,
    Replay(String),
}

pub fn target<'a>(req: &Request<'a>) -> &'a str {
    let args = req.args;
    let other = if matches!(req.command, Command::Secret(Secret::Put | Secret::Request)) {
        "update"
    } else {
        "id"
    };
    ["itemId", other]
        .into_iter()
        .find_map(|k| args[k].as_str().map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("")
}
fn normalize(req: &Request<'_>) -> Value {
    let mut body = json!({"itemId":target(req)});
    for key in ["scene", "form", "values"] {
        if let Some(value) = req.args.get(key) {
            body[key] = value.clone()
        }
    }
    if req.args.get("form").is_none()
        && let Some(fields) = req.args.get("fields")
    {
        body["form"] = json!({"fields":fields})
    }
    if let Some(v) = req
        .args
        .get("expectedVersion")
        .or_else(|| req.args.get("version"))
    {
        body["expectedVersion"] = v.clone()
    }
    body
}
impl PgWrite {
    pub async fn nex_vault_write(
        &mut self,
        key: &VaultKey,
        live: &Live,
        req: &Request<'_>,
        receipt: &str,
    ) -> Result<Outcome> {
        let Command::Secret(op) = req.command else {
            return Err(CoreError::Forbidden);
        };
        // Only the authenticated D24 router can bind the live session guard.
        // cli_accept_command checks it under the lock and again on commit.
        if req.write_check().is_none() {
            return Err(SESSION_ENDED);
        }
        self.lock_workflow().await?;
        if let Some(previous) = self.cli_accept_command(req, receipt).await? {
            return Ok(Outcome::Replay(previous));
        }
        let started = tokio::time::Instant::now();
        let now = self.vault_lock().await?;
        let actor = req.actor();
        let audit = Audit::app(&actor, None);
        let requester = format!("cli:{}", req.key);
        let mut body = normalize(req);
        let id = target(req);
        let mut wait_until = None;
        let mut target_id = None;
        let mut saved_version = None;
        let result = match op {
            Secret::Request | Secret::Reveal => {
                body["cliRequestId"] = json!(format!("sec-req-{}", Uuid::new_v4()));
                let out = self
                    .vault_issue(&requester, op == Secret::Reveal, &body)
                    .await?;
                let request = string(&out, "requestId")?.to_owned();
                target_id = Some(request.clone());
                self.notify_on_commit(crate::postgres::topics::VAULT_CLI);
                if op == Secret::Request && req.args["wait"] == true {
                    let delay = req.args["timeoutMs"]
                        .as_f64()
                        .unwrap_or(540000.)
                        .round()
                        .clamp(1000., 540000.) as i64;
                    wait_until = Some(now + delay);
                    Outcome::Waiting(
                        request,
                        started + std::time::Duration::from_millis(delay as u64),
                    )
                } else {
                    Outcome::Saved(out["card"].clone())
                }
            }
            Secret::Ack => {
                let rid = req.args["requestId"].as_str().unwrap_or("");
                sqlx::query("UPDATE app.vault_wakeups SET status='delivered',delivered_at=$3 WHERE wid=$1 AND request_id=$2 AND target_kind='cli'
                    AND target_id=$4 AND status='pending' AND EXISTS(SELECT FROM app.vault_cli_receipts
                    WHERE wid=$1 AND target=$2 AND session_key=$4 AND generation=$5 AND wait_until IS NOT NULL)")
                    .bind(self.context().wid()).bind(rid).bind(now).bind(&req.key).bind(live.generation).execute(self.connection()).await.map_err(db_error)?;
                Outcome::Ack
            }
            Secret::Material => {
                let item = self
                    .vault_item(req.args["itemId"].as_str().unwrap_or("").trim(), true)
                    .await?;
                let defs = fields(&item["form"])?;
                let keys =
                    if let Some(list) = req.args["fields"].as_array().filter(|v| !v.is_empty()) {
                        list.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    } else {
                        let values = self.vault_open(key, id).await?;
                        defs.iter()
                            .filter_map(|f| f["key"].as_str())
                            .filter(|k| values.field(k).is_some_and(|v| !v.is_empty()))
                            .map(str::to_owned)
                            .collect()
                    };
                let values = if keys.is_empty() {
                    json!({})
                } else {
                    let a = Audit {
                        sink: Some("cli-run"),
                        ..audit
                    };
                    self.vault_resolve(key, id, version(&item["version"])?, &keys, &a)
                        .await?
                        .reveal()
                };
                let mut mask = vec![];
                let mut seen = std::collections::HashSet::new();
                for k in &keys {
                    if !seen.insert(k) {
                        continue;
                    }
                    let def = defs
                        .iter()
                        .find(|f| f["key"] == *k)
                        .ok_or(CoreError::Invalid)?;
                    mask.push(json!({"value":values[k],"label":format!("{}·{}",string(&item,"scene")?,string(def,"label")?)}));
                }
                Outcome::Material(
                    json!({"itemId":id,"scene":item["scene"],"values":values,"mask":mask}),
                )
            }
            Secret::Put | Secret::Rename | Secret::Delete => {
                let item = if op == Secret::Put && id.is_empty() {
                    self.vault_create(key, &body, &requester, &audit).await?
                } else {
                    if matches!(op, Secret::Put | Secret::Delete) {
                        let item = self.vault_item(id, true).await?;
                        let current = version(&item["version"])?;
                        if req.approved() != Some((id, current)) {
                            return Err(CoreError::Conflict);
                        }
                        body["expectedVersion"] = json!(current)
                    }
                    let mode = match op {
                        Secret::Put => Edit::Direct,
                        Secret::Rename => Edit::Rename,
                        _ => Edit::Delete,
                    };
                    self.vault_edit(key, id, mode, &body, &audit).await?
                };
                target_id = Some(string(&item, "id")?.to_owned());
                saved_version = Some(version(&item["version"])?);
                Outcome::Saved(item)
            }
            _ => return Err(CoreError::Forbidden),
        };
        sqlx::query("INSERT INTO app.vault_cli_receipts(wid,receipt,session_key,generation,operation,target,version,wait_until)
                VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(self.context().wid()).bind(receipt).bind(&req.key).bind(live.generation).bind(req.command.wire_name())
            .bind(target_id).bind(saved_version).bind(wait_until).execute(self.connection()).await.map_err(db_error)?;
        Ok(result)
    }
    pub async fn release_cli_wait(&mut self, session: &str, id: &str) -> Result<()> {
        let now = self.vault_lock().await?;
        sqlx::query("UPDATE app.vault_wakeups SET next_at=$4 WHERE wid=$1 AND request_id=$2 AND target_id=$3 AND target_kind='cli' AND status='pending'")
            .bind(self.context().wid()).bind(id).bind(session).bind(now).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit("vault.wake");
        Ok(())
    }
}
impl PgRead {
    pub async fn nex_vault_replay(
        &mut self,
        live: &Live,
        req: &Request<'_>,
        receipt: &str,
    ) -> Result<Outcome> {
        if self.cli_command_receipt(req).await? != CommandReceipt::Committed(receipt.to_owned()) {
            return Err(CoreError::Forbidden);
        }
        let started = tokio::time::Instant::now();
        let (id, prior, remaining): (Option<String>, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT target,version,wait_until-floor(extract(epoch FROM clock_timestamp())*1000)::bigint FROM app.vault_cli_receipts
            WHERE wid=$1 AND receipt=$2 AND session_key=$3 AND generation=$4 AND operation=$5",
        )
        .bind(self.context().wid())
        .bind(receipt)
        .bind(&req.key)
        .bind(live.generation)
        .bind(req.command.wire_name())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Forbidden)?;
        let Command::Secret(op) = req.command else {
            return Err(CoreError::Forbidden);
        };
        if op == Secret::Ack {
            return Ok(Outcome::Ack);
        }
        if op == Secret::Material {
            return Err(error(409, "密钥材料已签发，请重新发起请求"));
        }
        let id = id.ok_or(CoreError::Forbidden)?;
        if op == Secret::Delete {
            let deleted:Value=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'version',version,'deletedAt',deleted_at)
                FROM app.vault_items WHERE wid=$1 AND id=$2 AND version=$3 AND deleted_at IS NOT NULL")
                .bind(self.context().wid()).bind(id).bind(prior)
                .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Conflict)?;
            return Ok(Outcome::Saved(deleted));
        }
        if matches!(op, Secret::Request | Secret::Reveal) {
            let card = self
                .vault_card(CardLookup::Id(&id))
                .await?
                .ok_or(CoreError::NotFound)?;
            if let Some(item) = card["itemId"].as_str() {
                self.vault_item(item, true).await?;
            }
            let status = card["status"].as_str();
            if let Some(left) = remaining {
                match status {
                    Some("pending") if left <= 0 => return Err(error(408, "等待用户填写超时")),
                    Some("pending" | "provided" | "dismissed") => {
                        return Ok(Outcome::Waiting(
                            id,
                            started
                                + std::time::Duration::from_millis(left.clamp(0, 540000) as u64),
                        ));
                    }
                    _ => return Err(error(409, "该卡片已处理或已失效")),
                }
            }
            if status != Some("pending") {
                return Err(error(409, "该卡片已处理或已失效"));
            }
            return Ok(Outcome::Saved(card));
        }
        let item = self.vault_item(&id, true).await?;
        if item["version"].as_i64() != prior {
            return Err(CoreError::Conflict);
        }
        Ok(Outcome::Saved(item))
    }
}
