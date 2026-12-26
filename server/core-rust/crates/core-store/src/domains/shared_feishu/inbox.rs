use super::*;
use sqlx::Row;

impl<M: Send> PgTx<M> {
    /// A short lived snapshot covers the gap while an external identity
    /// authority confirms the actor. Never carry its verdict across a rebind.
    pub async fn feishu_observation(&mut self, x: &Incoming) -> Result<Value> {
        sqlx::query_scalar("SELECT jsonb_build_array(
        (SELECT jsonb_build_array(b.issuer,b.subject,b.enabled,b.version,i.target_wid,i.version,i.revoked_at)
          FROM control.feishu_account_bindings b LEFT JOIN control.identity i USING(wid,issuer,subject)
          WHERE b.wid=$1 AND b.app_id=$2 AND b.tenant_key=$3 AND b.open_id=$4),
        (SELECT jsonb_build_array(c.issuer,c.subject,c.enabled,c.version,i.target_wid,i.version,i.revoked_at)
          FROM control.feishu_group_claims c LEFT JOIN control.identity i USING(wid,issuer,subject)
          WHERE c.wid=$1 AND c.app_id=$2 AND c.tenant_key=$3 AND c.chat_id=$5))")
        .bind(self.context().wid()).bind(&x.app).bind(&x.tenant).bind(&x.actor).bind(&x.chat).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn binding_candidate(&mut self, x: &Incoming, primary: Uuid) -> Result<Option<Uuid>> {
        sqlx::query_scalar("SELECT i.target_wid FROM control.identity i JOIN control.shared_feishu_apps f USING(wid)
 WHERE i.wid=$1 AND f.app_id=$2 AND i.revoked_at IS NULL AND NOT EXISTS(SELECT FROM control.feishu_cleanup q WHERE q.wid=i.wid AND q.issuer=i.issuer AND q.subject=i.subject) AND
 ((i.target_wid=$3 AND f.owner_open_id=$4 AND $5::text IS NULL)
 OR EXISTS(SELECT FROM control.feishu_account_codes c WHERE c.wid=i.wid AND c.app_id=$2 AND c.code_hash=$5 AND c.issuer=i.issuer AND c.subject=i.subject AND c.consumed_at IS NULL AND c.expires_at>$6)
 OR ($5 IS NULL AND EXISTS(SELECT FROM control.feishu_account_bindings b WHERE b.wid=i.wid AND b.app_id=$2 AND b.open_id=$4 AND b.tenant_key=$7 AND b.enabled AND b.issuer=i.issuer AND b.subject=i.subject)))
 LIMIT 1").bind(self.context().wid()).bind(&x.app).bind(primary).bind(&x.actor).bind(&x.code_hash).bind(now()).bind(&x.tenant).fetch_optional(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    /// authorized is a fresh D02 session (or bound finance owner) proof, never an event field.
    pub async fn feishu_receive(
        &mut self,
        x: &Incoming,
        authorized: Option<&Account>,
        primary: Uuid,
    ) -> Result<bool> {
        self.feishu_receive_checked(x, authorized, primary, None)
            .await
    }
    pub async fn feishu_receive_checked(
        &mut self,
        x: &Incoming,
        authorized: Option<&Account>,
        primary: Uuid,
        observed: Option<&Value>,
    ) -> Result<bool> {
        let w = self.context().wid();
        let (bot, owner) = self.lock_channel(&x.app).await?;
        let tenant:Option<String>=sqlx::query_scalar("SELECT tenant_key FROM control.feishu_account_bindings WHERE wid=$1 AND app_id=$2 LIMIT 1")
 .bind(w).bind(&x.app).fetch_optional(self.connection()).await.map_err(db_error)?;
        let new=sqlx::query("INSERT INTO control.feishu_router_inbox(wid,app_id,tenant_key,chat_id,message_id,payload,state,actor_open_id,kind) VALUES($1,$2,$3,$4,$5,'{}','ignored',$6,$7) ON CONFLICT DO NOTHING")
 .bind(w).bind(&x.app).bind(&x.tenant).bind(&x.chat).bind(&x.id).bind(&x.actor).bind(x.kind).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if new == 0 {
            return Ok(false);
        }
        // Preserve the dedup key on business rejection. Roll back any partial
        // membership, binding or code consumption, not the durable ignored row.
        if tenant.as_ref().is_some_and(|t| t != &x.tenant) {
            return Ok(true);
        }
        sqlx::query("SAVEPOINT feishu_business")
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let result = self
            .pin_feishu(x, authorized, primary, observed, (bot, owner))
            .await;
        let handled = matches!(result, Err(CoreError::Unauthorized | CoreError::Forbidden))
            || matches!(&result,Err(CoreError::Legacy{message,..}) if matches!(message.as_ref(),"group_already_claimed"|"actor_already_bound"|"binding_required"|"verified_group_membership_required"));
        if handled {
            sqlx::query("ROLLBACK TO SAVEPOINT feishu_business")
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        } else {
            result?;
        }
        sqlx::query("RELEASE SAVEPOINT feishu_business")
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(true)
    }
    async fn pin_feishu(
        &mut self,
        x: &Incoming,
        authorized: Option<&Account>,
        primary: Uuid,
        observed: Option<&Value>,
        channel: (Option<String>, Option<String>),
    ) -> Result<bool> {
        let w = self.context().wid();
        let (bot, owner) = channel;
        if let Some(prior) = observed
            && self.feishu_observation(x).await? != *prior
        {
            // Preserve the dedup key but never reassign the old event.
            return Ok(true);
        }
        if let Some(a) = authorized
            && self.feishu_account(a.wid).await? != *a
        {
            return Err(CoreError::Unauthorized);
        }
        let is_code = x.code_hash.is_some();
        if is_code && authorized.is_none() {
            return Ok(true);
        }
        if let Some(a) = authorized
            && (is_code
                || (x.kind == "message" && owner.as_ref() == Some(&x.actor) && a.wid == primary))
        {
            let ok = if let Some(h) = &x.code_hash {
                sqlx::query("UPDATE control.feishu_account_codes SET consumed_at=$6 WHERE wid=$1 AND code_hash=$2 AND app_id=$3 AND issuer=$4 AND subject=$5 AND consumed_at IS NULL AND expires_at>$6")
 .bind(w).bind(h).bind(&x.app).bind(&a.issuer).bind(&a.subject).bind(now()).execute(self.connection()).await.map_err(db_error)?.rows_affected()==1
            } else {
                true
            };
            if !ok {
                return Ok(true);
            }
            if ok {
                // Keep old disabled actors as tombstones so cycling through two actors
                // cannot restore an old binding version.
                let n=sqlx::query("INSERT INTO control.feishu_account_bindings AS b(wid,app_id,tenant_key,open_id,issuer,subject) SELECT $1,$2,$3,$4,$5,$6
 WHERE NOT EXISTS(SELECT FROM control.feishu_account_bindings WHERE wid=$1 AND app_id=$2 AND tenant_key=$3 AND issuer=$5 AND subject=$6 AND open_id<>$4 AND enabled)
 ON CONFLICT(wid,app_id,tenant_key,open_id) DO UPDATE SET enabled=true,version=b.version+1,issuer=excluded.issuer,subject=excluded.subject
 WHERE $7 AND (NOT b.enabled OR (b.issuer=excluded.issuer AND b.subject=excluded.subject))")
 .bind(w).bind(&x.app).bind(&x.tenant).bind(&x.actor).bind(&a.issuer).bind(&a.subject).bind(is_code).execute(self.connection()).await.map_err(db_error)?.rows_affected();
                if is_code && n == 0 {
                    return Err(bad("actor_already_bound"));
                }
            }
        }
        let mut pin=sqlx::query_as::<_,(String,String,i64,String)>("SELECT issuer,subject,version,open_id FROM control.feishu_account_bindings WHERE wid=$1 AND app_id=$2 AND tenant_key=$3 AND open_id=$4 AND enabled FOR SHARE")
 .bind(w).bind(&x.app).bind(&x.tenant).bind(&x.actor).fetch_optional(self.connection()).await.map_err(db_error)?;
        if x.group {
            let claim=sqlx::query_as::<_,(String,String,i64,String)>("SELECT issuer,subject,version,actor_open_id FROM control.feishu_group_claims WHERE wid=$1 AND app_id=$2 AND tenant_key=$3 AND chat_id=$4 AND enabled")
 .bind(w).bind(&x.app).bind(&x.tenant).bind(&x.chat).fetch_optional(self.connection()).await.map_err(db_error)?;
            if pin.is_some() || claim.is_some() {
                sqlx::query("INSERT INTO control.feishu_group_members VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(wid,app_id,tenant_key,chat_id,open_id) DO UPDATE SET seen_at=excluded.seen_at")
 .bind(w).bind(&x.app).bind(&x.tenant).bind(&x.chat).bind(&x.actor).bind(now()).execute(self.connection()).await.map_err(db_error)?;
            }
            if claim.is_none()
                && let (Some(a), Some(b), Some(bot)) = (authorized, &pin, bot)
                && a.issuer == b.0
                && a.subject == b.1
                && x.event["message"]["mentions"]
                    .as_array()
                    .is_some_and(|ms| ms.iter().any(|m| m["id"]["open_id"] == bot))
            {
                let claimed = self.feishu_change(a, "claim", &x.app, &x.chat).await?;
                let version = claimed["version"].as_i64().ok_or(CoreError::Internal)?;
                pin = Some((b.0.clone(), b.1.clone(), version, b.3.clone()));
            } else {
                pin = claim
            }
        }
        let Some((issuer, subject, version, actor)) = pin else {
            return Ok(true);
        };
        let Some((target,iv))=sqlx::query_as::<_,(Uuid,i64)>("SELECT target_wid,version FROM control.identity i WHERE wid=$1 AND issuer=$2 AND subject=$3 AND revoked_at IS NULL AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE d.wid=i.wid AND d.issuer=i.issuer AND d.subject=i.subject) FOR SHARE")
 .bind(w).bind(&issuer).bind(&subject).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(true)};
        if x.kind == "card" {
            // Old cards must not cross a rebind, including a rebind to the same owner.
            let original = field(&x.event["context"]["open_message_id"])?;
            let valid=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.feishu_sends WHERE wid=$1 AND target_wid=$2 AND app_id=$3 AND chat_id=$4 AND message_id=$5 AND state='sent' AND payload->'scope'=$6)")
 .bind(w).bind(target).bind(&x.app).bind(&x.chat).bind(original).bind(json!(Scope{app_id:x.app.clone(),tenant_key:x.tenant.clone(),chat_id:x.chat.clone(),actor_open_id:actor.clone(),group:false,binding_version:version,identity_version:iv})).fetch_one(self.connection()).await.map_err(db_error)?;
            if !valid {
                return Ok(true);
            }
        } else if !x.group {
            sqlx::query("INSERT INTO control.feishu_private_chats VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(wid,app_id,tenant_key,chat_id) DO UPDATE SET open_id=excluded.open_id,version=excluded.version")
 .bind(w).bind(&x.app).bind(&x.tenant).bind(&x.chat).bind(&actor).bind(version).execute(self.connection()).await.map_err(db_error)?;
        }
        sqlx::query("UPDATE control.feishu_router_inbox SET state=$6,target_issuer=$7,target_subject=$8,target_wid=$9,identity_version=$10,binding_version=$11,actor_open_id=$12,payload=$13,parent_id=$14
 WHERE wid=$1 AND app_id=$2 AND tenant_key=$3 AND chat_id=$4 AND message_id=$5")
 .bind(w).bind(&x.app).bind(&x.tenant).bind(&x.chat).bind(&x.id).bind(if is_code{"bound"}else{"pending"}).bind(issuer).bind(subject).bind(target).bind(iv).bind(version).bind(actor).bind(if is_code{"{}".into()}else{x.event.to_string()}).bind(x.event["message"]["parent_id"].as_str()).execute(self.connection()).await.map_err(db_error)?;
        self.wake_feishu();
        Ok(true)
    }
    /// Lock one row per transaction. Expiry redelivers the same receipt key.
    pub async fn next_feishu(&mut self, route: RouteTarget, at: i64) -> Result<Option<Delivery>> {
        if let Some(d) = self.next_feishu_lane(route, at, true).await? {
            return Ok(Some(d));
        }
        self.next_feishu_lane(route, at, false).await
    }
    pub async fn next_feishu_lane(
        &mut self,
        route: RouteTarget,
        at: i64,
        card: bool,
    ) -> Result<Option<Delivery>> {
        Ok(self
            .claim_feishu_dispatch(route, at, card)
            .await?
            .map(|(d, _)| d))
    }
    pub async fn claim_feishu_dispatch(
        &mut self,
        route: RouteTarget,
        at: i64,
        card: bool,
    ) -> Result<Option<(Delivery, Uuid)>> {
        let w = self.context().wid();
        let row=sqlx::query("WITH due AS (SELECT wid,app_id,tenant_key,chat_id,message_id FROM control.feishu_router_inbox WHERE wid=$1 AND target_wid=$2 AND state='pending' AND dispatch_count<12 AND (kind='card')=$4 AND next_at<=$3 ORDER BY next_at,app_id,tenant_key,chat_id,message_id LIMIT 1 FOR UPDATE SKIP LOCKED)
 UPDATE control.feishu_router_inbox i SET dispatch_attempt=gen_random_uuid(),dispatch_count=dispatch_count+1,next_at=$3+CASE WHEN dispatch_count>=9 THEN 1200000 << least(1,dispatch_count-9) ELSE least(300000,5000 << least(6,dispatch_count)) END FROM due d WHERE (i.wid,i.app_id,i.tenant_key,i.chat_id,i.message_id)=(d.wid,d.app_id,d.tenant_key,d.chat_id,d.message_id) RETURNING i.*")
 .bind(w).bind(route.wid).bind(at).bind(card).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(r) = row else { return Ok(None) };
        let get = |k: &str| r.try_get::<String, _>(k).map_err(db_error);
        let event: Value =
            serde_json::from_str(&get("payload")?).map_err(|_| CoreError::Invalid)?;
        let kind = get("kind")?;
        let scope = Scope {
            app_id: get("app_id")?,
            tenant_key: get("tenant_key")?,
            chat_id: get("chat_id")?,
            actor_open_id: get("actor_open_id")?,
            group: kind == "claim" || event["message"]["chat_type"] == "group",
            binding_version: r.try_get("binding_version").map_err(db_error)?,
            identity_version: r.try_get("identity_version").map_err(db_error)?,
        };
        let message_id = get("message_id")?;
        let mut d = Delivery {
            source_key: source(&scope, &kind, &message_id),
            destination: route,
            scope,
            message_id,
            kind,
            event,
            digest: String::new(),
        };
        d.digest = digest(&d);
        match self.feishu_live(route.wid, &d.scope).await {
            Ok(()) => Ok(Some((d, r.try_get("dispatch_attempt").map_err(db_error)?))),
            Err(CoreError::Forbidden) => {
                self.finish_feishu(&d, None).await?;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
    pub async fn finish_feishu(&mut self, d: &Delivery, r: Option<&Receipt>) -> Result<bool> {
        if let Some(r) = r
            && (r.source_key != d.source_key || r.digest != d.digest || r.receipt_id.is_empty())
        {
            return Err(CoreError::InputMismatch);
        }
        let s = &d.scope;
        let response = r
            .and_then(|ack| ack.response.as_ref())
            .filter(|_| d.kind == "card")
            .and_then(|v| v.get("toast"))
            .and_then(|toast| {
                let content = toast["content"].as_str()?;
                let kind = toast["type"].as_str()?;
                (content.len() <= 2048 && matches!(kind, "success" | "info" | "error" | "warning"))
                    .then(|| json!({"toast":{"content":content,"type":kind}}))
            });
        if d.kind == "card" {
            self.notify_on_commit("feishu.card")
        }
        let finished=sqlx::query("UPDATE control.feishu_router_inbox SET payload='{}',state=$8,receipt_id=$9,digest=$10,card_response=$12,receipt_hash=$13 WHERE wid=$1 AND app_id=$2 AND tenant_key=$3 AND chat_id=$4 AND message_id=$5 AND target_wid=$6 AND binding_version=$7 AND state='pending' AND identity_version=$11")
 .bind(self.context().wid()).bind(&s.app_id).bind(&s.tenant_key).bind(&s.chat_id).bind(&d.message_id).bind(d.destination.wid).bind(s.binding_version).bind(if r.is_some(){"routed"}else{"ignored"}).bind(r.map(|v|&v.receipt_id)).bind(&d.digest).bind(s.identity_version).bind(response).bind(r.map(receipt_hash)).execute(self.connection()).await.map_err(db_error)?.rows_affected()==1;
        if finished && r.is_some() {
            // A real receipt proves this particular destination is reachable again.
            sqlx::query("WITH parked AS (SELECT ctid FROM control.feishu_router_inbox WHERE wid=$1 AND target_wid=$2 AND state='pending' AND dispatch_count>=10 LIMIT 16 FOR UPDATE SKIP LOCKED)
                UPDATE control.feishu_router_inbox SET dispatch_count=0,next_at=0 WHERE wid=$1 AND ctid IN (SELECT ctid FROM parked)")
                .bind(self.context().wid()).bind(d.destination.wid).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(finished)
    }
}

impl<M: Send> PgTx<M> {
    pub async fn feishu_card_result(&mut self, event: &Incoming) -> Result<Option<Value>> {
        let row:Option<(String,Option<Value>)>=sqlx::query_as("SELECT state,card_response FROM control.feishu_router_inbox WHERE wid=$1 AND app_id=$2 AND tenant_key=$3 AND chat_id=$4 AND message_id=$5 AND kind='card'").bind(self.context().wid()).bind(&event.app).bind(&event.tenant).bind(&event.chat).bind(&event.id).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(match row {
            Some((state, response)) if state == "routed" => {
                Some(response.unwrap_or_else(|| json!({})))
            }
            Some((state, _)) if state == "pending" => None,
            _ => Some(json!({"toast":{"type":"error","content":"账号绑定已失效，请重新登录"}})),
        })
    }
}

impl<M: Send> PgTx<M> {
    /// Parent and child IDs come from the persisted provider event. Do not
    /// expose unrelated channels, messages from prior bindings or credentials.
    pub async fn feishu_resource_parent(
        &mut self,
        target: Uuid,
        s: &Scope,
        id: &str,
    ) -> Result<Option<String>> {
        self.feishu_live(target, s).await?;
        sqlx::query_scalar::<_,Option<String>>("SELECT parent_id FROM control.feishu_router_inbox WHERE wid=$1 AND target_wid=$2 AND app_id=$3 AND tenant_key=$4 AND chat_id=$5 AND message_id=$6 AND actor_open_id=$7 AND binding_version=$8 AND identity_version=$9 AND kind='message' AND state IN ('pending','routed')")
          .bind(self.context().wid()).bind(target).bind(&s.app_id).bind(&s.tenant_key).bind(&s.chat_id).bind(id)
          .bind(&s.actor_open_id).bind(s.binding_version).bind(s.identity_version).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)
    }
}
