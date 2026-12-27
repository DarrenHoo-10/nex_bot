use super::*;

pub enum Reservation {
    Start(Uuid),
    Recorded(Outcome),
}

impl<M: Send> PgTx<M> {
    /// A signed status query does not take the channel or delivery lock.
    pub async fn feishu_send_status(
        &mut self,
        target: Uuid,
        s: &SendPart,
    ) -> Result<Option<Outcome>> {
        self.feishu_live(target, &s.scope).await?;
        let row=sqlx::query_as::<_,(String,String,Option<String>,Option<String>,i64)>(
            "SELECT digest,state,message_id,evidence,first_at FROM control.feishu_sends WHERE wid=$1 AND target_wid=$2 AND source_key=$3 AND app_id=$4 AND chat_id=$5 AND part=$6")
            .bind(self.context().wid()).bind(target).bind(&s.source_key).bind(&s.scope.app_id).bind(&s.scope.chat_id).bind(s.part)
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((digest, mut state, message_id, evidence, first)) = row else {
            return Ok(None);
        };
        if digest != send_digest(s) {
            return Err(CoreError::InputMismatch);
        }
        if state == "retry" && !(first..first.saturating_add(3600000)).contains(&now()) {
            state = "unknown".into()
        }
        Ok(Some(Outcome {
            state,
            message_id,
            evidence,
        }))
    }
}
impl PgWrite {
    /// Terminal tombstone, including when a delayed send is still authenticating.
    /// An old binding may only close its exact operation, never read or retry it.
    pub async fn close_feishu_send(
        &mut self,
        target: Uuid,
        s: &SendPart,
        evidence: &str,
    ) -> Result<Outcome> {
        if evidence.trim().is_empty()
            || evidence.encode_utf16().count() > 2000
            || s.uuid.is_empty()
            || s.source_key.is_empty()
            || s.part < 0
        {
            return Err(CoreError::Invalid);
        }
        let w = self.context().wid();
        let digest = send_digest(s);
        let at = now();
        let changed=sqlx::query("UPDATE control.feishu_sends SET state='cancelled',evidence=$4,closed_at=$5
          WHERE wid=$1 AND target_wid=$2 AND app_id=$6 AND source_key=$8 AND chat_id=$9 AND part=$10 AND ((digest=$3 AND provider_uuid=$7 AND state IN ('unknown','pending','retry')) OR (state='pending' AND replacements->-1->>'digest'=$3))")
            .bind(w).bind(target).bind(&digest).bind(evidence).bind(at).bind(&s.scope.app_id).bind(&s.uuid).bind(&s.source_key).bind(&s.scope.chat_id).bind(s.part)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if changed == 0 {
            let current=sqlx::query_scalar::<_,String>("SELECT state FROM control.feishu_sends WHERE wid=$1 AND target_wid=$2 AND app_id=$4 AND source_key=$6 AND chat_id=$7 AND part=$8 AND ((digest=$3 AND provider_uuid=$5) OR (state='cancelled' AND replacements->-1->>'digest'=$3))")
                .bind(w).bind(target).bind(&digest).bind(&s.scope.app_id).bind(&s.uuid).bind(&s.source_key).bind(&s.scope.chat_id).bind(s.part)
                .fetch_optional(self.connection()).await.map_err(db_error)?;
            match current.as_deref() {
                Some("cancelled") => {}
                Some(_) => return Err(CoreError::Conflict),
                None => {
                    self.lock_channel(&s.scope.app_id).await?;
                    self.feishu_live(target, &s.scope).await?;
                    let n=sqlx::query("INSERT INTO control.feishu_sends(wid,target_wid,source_key,app_id,chat_id,part,payload,digest,provider_uuid,attempt,epoch,state,first_at,started_at,closed_at,evidence)
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'cancelled',$12,$12,$12,$13) ON CONFLICT DO NOTHING")
                      .bind(w).bind(target).bind(&s.source_key).bind(&s.scope.app_id).bind(&s.scope.chat_id).bind(s.part).bind(json!({"scope":s.scope})).bind(digest).bind(&s.uuid)
                      .bind(Uuid::new_v4()).bind(self.fence().epoch() as i64).bind(at).bind(evidence)
                      .execute(self.connection()).await.map_err(db_error)?.rows_affected();
                    if n != 1 {
                        return Err(CoreError::Conflict);
                    }
                }
            }
        }
        Ok(Outcome {
            state: "cancelled".into(),
            message_id: None,
            evidence: None,
        })
    }

    /// Replayed command after a lost ACK returns the existing record. The
    /// uuid is part of the digest. Only an explicit non-delivery decision can rotate it.
    pub async fn reserve_feishu(
        &mut self,
        target: Uuid,
        s: &SendPart,
        start: bool,
    ) -> Result<Reservation> {
        let w = self.context().wid();
        if s.uuid.is_empty()
            || s.source_key.is_empty()
            || s.part < 0
            || !matches!(s.operation.as_str(), "send" | "patch")
        {
            return Err(CoreError::Invalid);
        }
        self.lock_channel(&s.scope.app_id).await?;
        self.feishu_live(target, &s.scope).await?;
        let digest = send_digest(s);
        let retired=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.feishu_sends WHERE wid=$1 AND app_id=$2 AND replacements<>'[]'::jsonb AND replacements @> $3)")
          .bind(w).bind(&s.scope.app_id).bind(json!([{"uuid":s.uuid}])).fetch_one(self.connection()).await.map_err(db_error)?;
        if retired {
            return Err(CoreError::InputMismatch);
        }
        let prev=sqlx::query_as::<_,(String,String,Option<String>,Option<String>,i64)>("SELECT digest,state,message_id,evidence,first_at FROM control.feishu_sends WHERE wid=$1 AND target_wid=$2 AND source_key=$3 AND app_id=$4 AND chat_id=$5 AND part=$6 FOR UPDATE")
 .bind(w).bind(target).bind(&s.source_key).bind(&s.scope.app_id).bind(&s.scope.chat_id).bind(s.part).fetch_optional(self.connection()).await.map_err(db_error)?;
        let at = now();
        if let Some((old, state, message_id, evidence, first)) = prev {
            if old != digest {
                return Err(CoreError::InputMismatch);
            }
            let expired = state == "retry" && !(first..first.saturating_add(3600000)).contains(&at);
            if !start || expired || !matches!(state.as_str(), "pending" | "retry") {
                return Ok(Reservation::Recorded(Outcome {
                    state: if expired { "unknown".into() } else { state },
                    message_id,
                    evidence,
                }));
            }
        } else if !start {
            return Err(CoreError::NotFound);
        }
        if let Some(id) = &s.target_id {
            let ok=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.feishu_sends WHERE wid=$1 AND target_wid=$2 AND app_id=$3 AND chat_id=$4 AND message_id=$5 AND state='sent' AND payload->'scope'=$6)
 OR ($7 AND EXISTS(SELECT FROM control.feishu_router_inbox WHERE wid=$1 AND target_wid=$2 AND app_id=$3 AND chat_id=$4 AND message_id=$5 AND state='routed' AND binding_version=$8 AND identity_version=$9 AND tenant_key=$10 AND actor_open_id=$11))")
 .bind(w).bind(target).bind(&s.scope.app_id).bind(&s.scope.chat_id).bind(id).bind(json!(s.scope)).bind(s.operation=="send").bind(s.scope.binding_version).bind(s.scope.identity_version).bind(&s.scope.tenant_key).bind(&s.scope.actor_open_id).fetch_one(self.connection()).await.map_err(db_error)?;
            if !ok {
                return Err(CoreError::Forbidden);
            }
        } else if s.operation == "patch" {
            return Err(CoreError::Invalid);
        }
        let attempt = Uuid::new_v4();
        sqlx::query("INSERT INTO control.feishu_sends AS f(wid,target_wid,source_key,app_id,chat_id,part,payload,digest,provider_uuid,attempt,epoch,state,first_at,started_at)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'sending',$12,$12)
 ON CONFLICT(wid,target_wid,source_key,app_id,chat_id,part) DO UPDATE SET state='sending',attempt=excluded.attempt,epoch=excluded.epoch,started_at=excluded.started_at,
 first_at=CASE WHEN f.state='pending' THEN excluded.first_at ELSE f.first_at END")
 .bind(w).bind(target).bind(&s.source_key).bind(&s.scope.app_id).bind(&s.scope.chat_id).bind(s.part).bind(json!({"scope":s.scope})).bind(digest).bind(&s.uuid).bind(attempt).bind(self.fence().epoch() as i64).bind(at).execute(self.connection()).await.map_err(db_error)?;
        Ok(Reservation::Start(attempt))
    }
    pub async fn confirm_feishu(&mut self, attempt: Uuid, o: &Outcome) -> Result<()> {
        if !matches!(o.state.as_str(), "sent" | "unknown" | "failed" | "retry")
            || o.state == "sent" && o.message_id.as_ref().is_none_or(String::is_empty)
        {
            return Err(CoreError::Invalid);
        }
        let n=sqlx::query("UPDATE control.feishu_sends SET state=$4,message_id=$5,evidence=$6 WHERE wid=$1 AND attempt=$2 AND epoch=$3 AND (state='sending' OR (state='unknown' AND $4='sent'))")
 .bind(self.context().wid()).bind(attempt).bind(self.fence().epoch() as i64).bind(&o.state).bind(&o.message_id).bind(&o.evidence).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        (n == 1).then_some(()).ok_or(CoreError::StaleFence)
    }
    /// A repeated manual decision after a lost acknowledgement must return
    /// exactly the same replacement, never issue a second UUID.
    pub async fn decide_feishu(
        &mut self,
        target: Uuid,
        s: &SendPart,
        evidence: &str,
        id: Option<&str>,
    ) -> Result<Reconciled> {
        if evidence.trim().is_empty() || evidence.encode_utf16().count() > 2000 {
            return Err(CoreError::Invalid);
        }
        let w = self.context().wid();
        self.lock_channel(&s.scope.app_id).await?;
        self.feishu_live(target, &s.scope).await?;
        if id.is_none() {
            if s.uuid.is_empty()
                || s.source_key.is_empty()
                || s.part < 0
                || !matches!(s.operation.as_str(), "send" | "patch")
            {
                return Err(CoreError::Invalid);
            }
            // W can lose its request before G creates a send row. Fence the
            // original key in this transaction so a delayed packet cannot run.
            sqlx::query("INSERT INTO control.feishu_sends(wid,target_wid,source_key,app_id,chat_id,part,payload,digest,provider_uuid,attempt,epoch,state,first_at,started_at)
                VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'unknown',$12,$12) ON CONFLICT DO NOTHING")
                .bind(w).bind(target).bind(&s.source_key).bind(&s.scope.app_id).bind(&s.scope.chat_id).bind(s.part).bind(json!({"scope":s.scope})).bind(send_digest(s)).bind(&s.uuid)
                .bind(Uuid::new_v4()).bind(self.fence().epoch() as i64).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        }
        let (state,digest,current,first,previous,old_evidence,mid)=sqlx::query_as::<_,(String,String,String,i64,Option<String>,Option<String>,Option<String>)>(
          "SELECT state,digest,provider_uuid,first_at,replacements->-1->>'digest',evidence,message_id FROM control.feishu_sends
            WHERE wid=$1 AND target_wid=$2 AND source_key=$3 AND app_id=$4 AND chat_id=$5 AND part=$6 FOR UPDATE")
            .bind(w).bind(target).bind(&s.source_key).bind(&s.scope.app_id).bind(&s.scope.chat_id).bind(s.part)
            .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let prior = send_digest(s);
        let next = if id.is_some() { "sent" } else { "pending" };
        let receipt = |replacement_uuid| Reconciled {
            outcome: Outcome {
                state: next.into(),
                message_id: id.map(str::to_owned),
                evidence: Some(evidence.into()),
            },
            replacement_uuid,
        };
        if id.is_none()
            && state == "pending"
            && previous.as_deref() == Some(&prior)
            && old_evidence.as_deref() == Some(evidence)
        {
            return Ok(receipt(Some(current)));
        }
        if digest != prior || current != s.uuid {
            return Err(CoreError::InputMismatch);
        }
        if state == "sent"
            && id.is_some()
            && mid.as_deref() == id
            && old_evidence.as_deref() == Some(evidence)
        {
            return Ok(receipt(None));
        }
        let at = now();
        if state != "unknown"
            && (state != "retry" || (first..first.saturating_add(3600000)).contains(&at))
        {
            return Err(CoreError::Conflict);
        }
        let mut replacement = s.clone();
        let history = if id.is_none() {
            replacement.uuid = Uuid::new_v4().to_string();
            json!([{"uuid":current,"digest":digest,"firstAt":first,"evidence":evidence,"at":at,"next":replacement.uuid}])
        } else {
            json!([])
        };
        let n=sqlx::query("UPDATE control.feishu_sends SET state=$5,evidence=$6,message_id=$7,provider_uuid=$8,digest=$9,replacements=replacements || $10
               WHERE wid=$1 AND target_wid=$2 AND provider_uuid=$3 AND digest=$4")
            .bind(w).bind(target).bind(current).bind(prior).bind(next).bind(evidence).bind(id).bind(&replacement.uuid).bind(send_digest(&replacement)).bind(history)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(receipt(id.is_none().then_some(replacement.uuid)))
    }
    pub async fn expire_feishu_sends(&mut self) -> Result<bool> {
        let count=sqlx::query("UPDATE control.feishu_sends SET state='unknown' WHERE ctid IN (
        SELECT ctid FROM control.feishu_sends WHERE wid=$1 AND state='sending' AND (epoch<>$2 OR started_at<$3 OR started_at>$3+60000)
        LIMIT 128 FOR UPDATE SKIP LOCKED)")
            .bind(self.context().wid()).bind(self.fence().epoch() as i64).bind(now()-60000).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        Ok(count == 128)
    }
    /// Commit after each batch. Frozen entries have no target_wid and must
    /// never derive their owner from the current chat alone.
    pub async fn recover_feishu(&mut self) -> Result<bool> {
        let w = self.context().wid();
        let expiry = self.expire_feishu_sends().await?;
        let parked=sqlx::query("UPDATE control.feishu_router_inbox SET dispatch_count=0,next_at=0 WHERE ctid IN(
            SELECT ctid FROM control.feishu_router_inbox WHERE wid=$1 AND state='pending' AND dispatch_count>=10 LIMIT 128 FOR UPDATE SKIP LOCKED)")
            .bind(w).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        let count=sqlx::query_scalar::<_,i64>("WITH batch AS MATERIALIZED (
            SELECT ctid AS tid,r.*,CASE WHEN pg_input_is_valid(payload,'jsonb') THEN payload::jsonb->'message' END AS msg
            FROM control.feishu_router_inbox r WHERE wid=$1 AND state='pending' AND target_wid IS NULL
            LIMIT 128 FOR UPDATE SKIP LOCKED),
        resolved AS (
            SELECT r.tid,i.target_wid,i.version,coalesce(g.actor_open_id,p.open_id) actor,r.msg,
              CASE WHEN r.skip_reason IS NOT NULL THEN r.skip_reason
              WHEN coalesce(r.binding_version,0)<=0 THEN
                CASE WHEN (CASE WHEN pg_input_is_valid(r.msg->>'content','jsonb') THEN ltrim((r.msg->>'content')::jsonb->>'text') END) LIKE 'NEX-%'
                   THEN 'unversioned_binding_request' ELSE 'missing_binding_version' END
              WHEN r.msg IS NULL OR (r.msg->>'chat_type') IS NULL THEN 'invalid_payload'
              WHEN i.target_wid IS NULL OR (g.actor_open_id IS NULL AND p.open_id IS NULL) THEN 'unproven_target' END reason
            FROM batch r LEFT JOIN control.identity i ON i.wid=r.wid AND i.issuer=r.target_issuer AND i.subject=r.target_subject AND i.revoked_at IS NULL
            LEFT JOIN control.feishu_group_claims g ON r.msg->>'chat_type'='group' AND g.wid=r.wid AND g.app_id=r.app_id AND g.tenant_key=r.tenant_key AND g.chat_id=r.chat_id AND g.enabled
              AND g.issuer=i.issuer AND g.subject=i.subject AND g.version=r.binding_version
            LEFT JOIN control.feishu_account_bindings p ON r.msg->>'chat_type'='p2p' AND p.wid=r.wid AND p.app_id=r.app_id AND p.tenant_key=r.tenant_key AND p.open_id=r.actor_open_id AND p.enabled
              AND p.issuer=i.issuer AND p.subject=i.subject AND p.version=r.binding_version),
        fixed AS (
            UPDATE control.feishu_router_inbox r SET state=CASE WHEN d.reason IS NULL THEN 'pending' ELSE 'ignored' END,
                payload=CASE WHEN d.reason IS NULL THEN r.payload ELSE '{}' END,skip_reason=d.reason,
                target_wid=CASE WHEN d.reason IS NULL THEN d.target_wid END,identity_version=CASE WHEN d.reason IS NULL THEN d.version END,
                actor_open_id=CASE WHEN d.reason IS NULL THEN d.actor END,parent_id=CASE WHEN d.reason IS NULL THEN d.msg->>'parent_id' END
            FROM resolved d WHERE r.ctid=d.tid AND r.wid=$1
            RETURNING r.wid,r.app_id,r.tenant_key,r.chat_id,r.actor_open_id,r.binding_version,r.state,d.msg->>'chat_type' AS kind),
        pins AS (INSERT INTO control.feishu_private_chats SELECT DISTINCT wid,app_id,tenant_key,chat_id,actor_open_id,binding_version FROM fixed WHERE state='pending' AND kind='p2p' ON CONFLICT DO NOTHING)
        SELECT count(*) FROM fixed").bind(w).fetch_one(self.connection()).await.map_err(db_error)?;
        if count > 0 || parked > 0 {
            self.wake_feishu()
        }
        Ok(expiry || parked == 128 || count == 128)
    }
    pub async fn handoff_feishu(
        &mut self,
        app: &str,
        generation: Uuid,
        last: Option<&str>,
        disconnected: i64,
        authenticated: i64,
        catchup: &str,
    ) -> Result<()> {
        if authenticated < disconnected || disconnected <= 0 || catchup.is_empty() {
            return Err(CoreError::Invalid);
        }
        self.lock_channel(app).await?;
        sqlx::query("INSERT INTO control.feishu_handoffs(wid,app_id,generation,last_key,disconnected_at,authenticated_at,catchup,pending_count,sending_count,unknown_count,unprocessed_count,missing_version_count,skip_counts,registration_hash)
 SELECT $1,$2,$3,coalesce((SELECT latest_key FROM control.feishu_handoffs WHERE wid=$1 AND app_id=$2 AND latest_key IS NOT NULL ORDER BY authenticated_at DESC LIMIT 1),$4),
 coalesce((SELECT closed_at FROM control.feishu_handoffs WHERE wid=$1 AND app_id=$2 ORDER BY authenticated_at DESC LIMIT 1),$5),$6,$7,
 (SELECT count(*) FROM control.feishu_router_inbox WHERE wid=$1 AND app_id=$2 AND state='pending'),
 (SELECT count(*) FROM control.feishu_sends WHERE wid=$1 AND app_id=$2 AND state='sending'),
 (SELECT count(*) FROM control.feishu_sends WHERE wid=$1 AND app_id=$2 AND state='unknown'),
 (SELECT count(*) FROM control.feishu_router_inbox WHERE wid=$1 AND app_id=$2 AND skip_reason IS NOT NULL),
 (SELECT count(*) FROM control.feishu_router_inbox WHERE wid=$1 AND app_id=$2 AND skip_reason IN ('missing_binding_version','unversioned_binding_request')),
 (SELECT coalesce(jsonb_object_agg(skip_reason,n),'{}') FROM (SELECT skip_reason,count(*) n FROM control.feishu_router_inbox WHERE wid=$1 AND app_id=$2 AND skip_reason IS NOT NULL GROUP BY skip_reason) reasons),$8
 ON CONFLICT DO NOTHING")
 .bind(self.context().wid()).bind(app).bind(generation).bind(last).bind(disconnected).bind(authenticated).bind(catchup).bind(handoff_hash(last,disconnected,authenticated,catchup)).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn first_feishu(&mut self, app: &str, generation: Uuid, key: &str) -> Result<()> {
        sqlx::query("UPDATE control.feishu_handoffs SET first_key=COALESCE(first_key,$4),latest_key=$4 WHERE wid=$1 AND app_id=$2 AND generation=$3 AND closed_at IS NULL")
 .bind(self.context().wid()).bind(app).bind(generation).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
