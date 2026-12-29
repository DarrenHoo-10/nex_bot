use super::*;
pub struct Attempt {
    pub part: Part,
    pub attempt: Uuid,
}
pub struct Intent<'a> {
    pub source: &'a str,
    pub app: &'a str,
    pub chat: &'a str,
    pub conversation: &'a str,
    pub actor: &'a str,
    pub audience: &'a str,
    pub root: Option<&'a str>,
    pub target: Option<&'a str>,
    pub job: Option<&'a str>,
    pub subscription: Option<(&'a str, i64)>,
    pub kind: Option<&'a str>,
    pub scenario: &'a str,
    pub inline: bool,
    pub part: i64,
    pub content: String,
    pub msg_type: &'a str,
}
fn part(v: Value) -> Result<Part> {
    serde_json::from_value(v).map_err(|_| CoreError::Internal)
}

impl<M: Send> PgTx<M> {
    pub async fn feishu_part(&mut self, id: &str) -> Result<Part> {
        let w = self.context().wid();
        let data:Value=opt!(self,"SELECT to_jsonb(p) FROM app.feishu_delivery_parts p JOIN app.feishu_destinations d USING(wid,app_id,chat_id)
 LEFT JOIN app.personal_feishu_apps a USING(wid,app_id)
 WHERE p.wid=$1 AND p.id=$2 AND p.binding IS NULL AND p.subscription_id IS NULL AND p.source_key NOT LIKE 'report:%'
   AND NOT EXISTS(SELECT FROM app.feishu_shared_apps s WHERE (s.wid,s.app_id)=(p.wid,p.app_id)) AND d.binding IS NULL AND a.owner_open_id=d.actor_open_id",w,id).ok_or(error("没有管理此投递的权限"))?;
        let mut p = part(data)?;
        if p.part > 0 && p.root_id.is_none() {
            p.root_id = opt!(
                self,
                "SELECT message_id FROM app.feishu_delivery_parts WHERE wid=$1 AND source_key=$2 AND app_id=$3 AND chat_id=$4 AND part=0 AND state='sent' AND message_id IS NOT NULL",
                w,
                &p.source_key,
                &p.app_id,
                &p.chat_id
            );
        }
        Ok(p)
    }
    // Owner-only cancellation can discard an orphan after its destination was
    // disabled. Never expose this unrestricted projection to a listing or retry.
    pub async fn feishu_close_candidate(&mut self, id: &str) -> Result<Part> {
        let w = self.context().wid();
        part(opt!(self,"SELECT to_jsonb(p) FROM app.feishu_delivery_parts p WHERE wid=$1 AND p.binding IS NULL AND p.subscription_id IS NULL AND p.source_key NOT LIKE 'report:%'
   AND NOT EXISTS(SELECT FROM app.feishu_shared_apps s WHERE (s.wid,s.app_id)=(p.wid,p.app_id)) AND id=$2 AND state IN ('unknown','needs_reconciliation','cancelled') AND NOT EXISTS(SELECT FROM app.feishu_cleanup q WHERE q.wid=p.wid AND q.app_id=p.app_id)",w,id).ok_or(CoreError::NotFound)?)
    }
    pub async fn feishu_next_lookup(&mut self) -> Result<Option<i64>> {
        let w = self.context().wid();
        Ok(opt!(
            self,
            "SELECT next_at FROM app.feishu_delivery_parts WHERE wid=$1 AND state='unknown' AND binding IS NOT NULL AND lookup_count<8 ORDER BY next_at,id LIMIT 1",
            w
        ))
    }
    pub async fn feishu_deliveries(&mut self) -> Result<Value> {
        let w = self.context().wid();
        let at = now();
        let rows=list!(self,"SELECT (to_jsonb(p)-ARRAY['wid','attempt','started_at','claim_epoch','binding','lookup_count','send_receipt','confirmation']) ||
 jsonb_build_object('dedupUntil',p.first_post_at+3600000,'state',CASE WHEN p.state='unknown' OR
 (p.state='pending' AND p.operation='send' AND ((p.attempts>0 AND p.post_tracking_version=0) OR p.first_post_at>$2 OR p.first_post_at<=$2-3600000)) THEN 'needs_reconciliation' ELSE p.state END,
 'reconciliation',COALESCE((SELECT jsonb_agg(to_jsonb(h)-'id' ORDER BY h.recorded_at,h.id) FROM
 (SELECT action,actor,evidence,message_id,previous_uuid,recorded_at,id FROM app.feishu_delivery_reconciliations WHERE wid=p.wid AND part_id=p.id ORDER BY recorded_at,id) h),'[]'))
 FROM app.feishu_delivery_parts p JOIN app.feishu_destinations d USING(wid,app_id,chat_id)
 LEFT JOIN app.personal_feishu_apps a USING(wid,app_id)
 WHERE p.wid=$1 AND p.binding IS NULL AND p.subscription_id IS NULL AND p.source_key NOT LIKE 'report:%'
   AND NOT EXISTS(SELECT FROM app.feishu_shared_apps s WHERE (s.wid,s.app_id)=(p.wid,p.app_id)) AND d.binding IS NULL AND a.owner_open_id=d.actor_open_id
 ORDER BY p.created_at DESC,p.source_key,p.part,p.id",w,at);
        // Keep orphan IDs available for owner cancellation without exposing
        // private content from the previous binding.
        let unresolved:Vec<String>=sqlx::query_scalar("SELECT id FROM app.feishu_delivery_parts p WHERE wid=$1 AND p.binding IS NULL AND p.subscription_id IS NULL AND p.source_key NOT LIKE 'report:%'
   AND NOT EXISTS(SELECT FROM app.feishu_shared_apps s WHERE (s.wid,s.app_id)=(p.wid,p.app_id)) AND
          (state IN ('unknown','needs_reconciliation') OR (state='pending' AND operation='send'
           AND ((attempts>0 AND post_tracking_version=0) OR first_post_at>$2 OR first_post_at<=$2-3600000)))
          AND NOT EXISTS(SELECT FROM app.feishu_cleanup q WHERE q.wid=p.wid AND q.app_id=p.app_id)
          ORDER BY created_at DESC,id").bind(w).bind(at).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(json!({"parts":rows,"unresolvedIds":unresolved}))
    }
    pub async fn feishu_send_allowed(&mut self, p: &Part) -> Result<bool> {
        let w = self.context().wid();
        if p.binding.is_some() || p.subscription_id.is_some() || p.source_key.starts_with("report:")
        {
            return Ok(false);
        }
        if p.source_key.starts_with("progress:")
            && val!(
                self,
                "SELECT EXISTS(SELECT FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND operation='patch' AND target_id=$4 AND source_key NOT LIKE 'progress:%')",
                w,
                &p.app_id,
                &p.chat_id,
                &p.target_id
            )
        {
            return Ok(false);
        }
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.feishu_destinations d LEFT JOIN app.personal_feishu_apps a USING(wid,app_id)
 WHERE d.wid=$1 AND d.app_id=$2 AND d.chat_id=$3 AND d.enabled=1
 AND NOT EXISTS(SELECT FROM app.feishu_cleanup q WHERE q.wid=d.wid AND q.app_id=d.app_id)
 AND d.binding IS NULL AND a.connection<>'disabled' AND a.owner_open_id=d.actor_open_id
 AND EXISTS(SELECT FROM app.bots b WHERE (b.wid,b.id)=(a.wid,a.bot_id) AND b.status='active')
 AND NOT EXISTS(SELECT FROM app.feishu_shared_apps h WHERE (h.wid,h.app_id)=(d.wid,d.app_id))
 AND (($4='private' AND d.chat_type='p2p' AND d.actor_open_id=$5) OR ($4='public' AND d.chat_type='group'))
 AND NOT EXISTS(SELECT FROM app.conversations c WHERE c.wid=d.wid AND c.id=$6 AND c.status='deleted'))",
 w,&p.app_id,&p.chat_id,&p.audience,&p.actor_open_id,&p.conversation_id))
    }
    pub async fn feishu_next_send(&mut self) -> Result<i64> {
        let w = self.context().wid();
        Ok(opt!(self,"SELECT next_at FROM app.feishu_delivery_parts p WHERE wid=$1 AND p.binding IS NULL AND p.subscription_id IS NULL AND p.source_key NOT LIKE 'report:%'
   AND NOT EXISTS(SELECT FROM app.feishu_shared_apps s WHERE (s.wid,s.app_id)=(p.wid,p.app_id)) AND state='pending' ORDER BY next_at LIMIT 1",w).unwrap_or(now()+30000))
    }
}
impl PgWrite {
    async fn wake_feishu_reply(&mut self, p: &Part) -> Result<()> {
        if p.source_key.starts_with("placeholder:") {
            let w = self.context().wid();
            exec!(
                self,
                "UPDATE app.feishu_reply_waiting SET next_at=0,waiting_for=NULL WHERE wid=$1 AND waiting_for=$2",
                w,
                &p.id
            );
            self.notify_on_commit(PUBLISH);
        }
        Ok(())
    }
    async fn cancel_following(&mut self, p: &Part) -> Result<()> {
        let w = self.context().wid();
        // Only untouched successors of this reply depend on the failed part.
        exec!(
            self,
            "UPDATE app.feishu_delivery_parts SET state='cancelled',error='previous_part_closed' WHERE wid=$1 AND source_key=$2 AND app_id=$3 AND chat_id=$4 AND part>$5 AND state='pending' AND (attempts=0 OR next_at=9223372036854775807)",
            w,
            &p.source_key,
            &p.app_id,
            &p.chat_id,
            p.part
        );
        self.wake_feishu_reply(p).await
    }
    pub async fn enqueue_feishu(&mut self, m: &Intent<'_>) -> Result<bool> {
        let w = self.context().wid();
        if m.subscription.is_some() || m.source.starts_with("report:") {
            return Err(CoreError::Forbidden);
        }
        let key = part_key(m.source, m.app, m.chat, m.part);
        let n=exec!(self,"INSERT INTO app.feishu_delivery_parts(wid,id,source_key,app_id,chat_id,conversation_id,root_id,job_id,content,msg_type,part,operation,target_id,uuid,actor_open_id,audience,subscription_id,subscription_version,content_kind,scenario,created_at,post_tracking_version,inline,binding)
 SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,1,$22,binding FROM app.feishu_destinations WHERE wid=$1 AND app_id=$4 AND chat_id=$5 AND enabled=1
 AND binding IS NULL AND NOT EXISTS(SELECT FROM app.feishu_shared_apps WHERE wid=$1 AND app_id=$4) AND NOT EXISTS(SELECT FROM app.feishu_cleanup WHERE wid=$1 AND app_id=$4) ON CONFLICT DO NOTHING",
 w,&key,m.source,m.app,m.chat,m.conversation,m.root,m.job,&m.content,m.msg_type,m.part,if m.target.is_some(){"patch"}else{"send"},m.target,&key[..32],m.actor,m.audience,m.subscription.map(|t|t.0),m.subscription.map(|t|t.1),m.kind,m.scenario,now(),i64::from(m.inline));
        if n == 1 {
            exec!(
                self,
                "INSERT INTO app.personal_feishu_outbound(wid,source_key,app_id,chat_id,created_at,job_id) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
                w,
                m.source,
                m.app,
                m.chat,
                now(),
                m.job
            );
            self.notify_on_commit(SEND)
        }
        Ok(n == 1)
    }
    /// A user can act immediately on an expired part, even when hundreds of
    /// earlier rows still await the background recovery batch.
    pub async fn expire_feishu_part(&mut self, id: &str) -> Result<()> {
        let w = self.context().wid();
        if exec!(self,"UPDATE app.feishu_delivery_parts SET state='unknown',lookup_count=0,next_at=$3,
          error=CASE WHEN post_tracking_version=0 THEN 'legacy_unknown_post_time' ELSE 'uuid_window_expired' END
          WHERE wid=$1 AND id=$2 AND state='pending' AND operation='send' AND
          ((attempts>0 AND post_tracking_version=0) OR first_post_at>$3 OR first_post_at<=$3-3600000)",w,id,now())>0 {
            self.notify_on_commit("feishu.receipts");
        }
        Ok(())
    }
    pub async fn recover_feishu_parts(&mut self) -> Result<bool> {
        let w = self.context().wid();
        let n=exec!(self,"WITH batch AS (SELECT id FROM app.feishu_delivery_parts WHERE wid=$1 AND
 ((state='sending' AND (claim_epoch IS DISTINCT FROM $2 OR started_at IS NULL OR started_at<$3-60000 OR started_at>$3))
 OR (state='pending' AND operation='send' AND ((attempts>0 AND post_tracking_version=0) OR first_post_at>$3 OR first_post_at<=$3-3600000)))
 LIMIT 64 FOR UPDATE SKIP LOCKED)
 UPDATE app.feishu_delivery_parts p SET state='unknown',lookup_count=0,next_at=$3,error=CASE WHEN state='sending' THEN 'interrupted' WHEN post_tracking_version=0 THEN 'legacy_unknown_post_time' ELSE 'uuid_window_expired' END WHERE wid=$1 AND id IN (SELECT id FROM batch)",w,self.fence().epoch() as i64,now());
        if n > 0 {
            self.notify_on_commit("feishu.receipts");
        }
        Ok(n == 64)
    }
    pub async fn claim_feishu_part(&mut self) -> Result<Option<Attempt>> {
        let w = self.context().wid();
        let at = now();
        let raw: Option<Value> = opt!(
            self,
            "SELECT to_jsonb(p) FROM app.feishu_delivery_parts p WHERE wid=$1 AND p.binding IS NULL AND p.subscription_id IS NULL AND p.source_key NOT LIKE 'report:%'
   AND NOT EXISTS(SELECT FROM app.feishu_shared_apps s WHERE (s.wid,s.app_id)=(p.wid,p.app_id)) AND state='pending' AND next_at<=$2 ORDER BY next_at,created_at,part,id LIMIT 1 FOR UPDATE SKIP LOCKED",
            w,
            at
        );
        let Some(v) = raw else { return Ok(None) };
        let mut p = part(v)?;
        if p.operation == "patch" {
            // Different cards can progress concurrently. Only one request can
            // be in flight for this target, even across multiple claimers.
            let target = p.target_id.as_ref().ok_or(CoreError::Invalid)?;
            let busy: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.feishu_delivery_parts WHERE wid=$1 AND app_id=$2 AND chat_id=$3 AND target_id=$4 AND operation='patch' AND state='sending')",
                w,
                &p.app_id,
                &p.chat_id,
                target
            );
            if busy {
                exec!(
                    self,
                    "UPDATE app.feishu_delivery_parts SET next_at=$3 WHERE wid=$1 AND id=$2",
                    w,
                    &p.id,
                    at + 1000
                );
                return Ok(None);
            }
        }
        let expired = p.operation == "send"
            && (p
                .first_post_at
                .is_some_and(|t| !(t..t.saturating_add(3600000)).contains(&at))
                || (p.attempts > 0
                    && p.first_post_at.is_none()
                    && p.state == "pending"
                    && val!(
                        self,
                        "SELECT post_tracking_version=0 FROM app.feishu_delivery_parts WHERE wid=$1 AND id=$2",
                        w,
                        &p.id
                    )));
        if expired || !self.feishu_send_allowed(&p).await? {
            exec!(
                self,
                "UPDATE app.feishu_delivery_parts SET state=$3,error=$4 WHERE wid=$1 AND id=$2",
                w,
                &p.id,
                if expired || p.first_post_at.is_some() {
                    "unknown"
                } else {
                    "cancelled"
                },
                if expired {
                    "uuid_window_expired"
                } else {
                    "rules_changed"
                }
            );
            if expired || p.first_post_at.is_some() {
                self.notify_on_commit("feishu.receipts");
            } else {
                self.cancel_following(&p).await?;
            }
            return Ok(None);
        }
        if p.part > 0 {
            let prev: Option<String> = opt!(
                self,
                "SELECT state FROM app.feishu_delivery_parts WHERE wid=$1 AND source_key=$2 AND app_id=$3 AND chat_id=$4 AND part=$5 FOR SHARE SKIP LOCKED",
                w,
                &p.source_key,
                &p.app_id,
                &p.chat_id,
                p.part - 1
            );
            if prev.as_deref() != Some("sent") {
                let locked = prev.is_none()
                    && val!(
                        self,
                        "SELECT EXISTS(SELECT FROM app.feishu_delivery_parts WHERE wid=$1 AND source_key=$2 AND app_id=$3 AND chat_id=$4 AND part=$5)",
                        w,
                        &p.source_key,
                        &p.app_id,
                        &p.chat_id,
                        p.part - 1
                    );
                if !locked && matches!(prev.as_deref(), None | Some("cancelled" | "failed")) {
                    exec!(
                        self,
                        "UPDATE app.feishu_delivery_parts SET state='cancelled',error='previous_part_closed' WHERE wid=$1 AND id=$2",
                        w,
                        &p.id
                    );
                    self.cancel_following(&p).await?;
                } else {
                    // A terminal predecessor wakes or closes its direct successors.
                    exec!(
                        self,
                        "UPDATE app.feishu_delivery_parts SET next_at=$3 WHERE wid=$1 AND id=$2",
                        w,
                        &p.id,
                        if locked { at + 1000 } else { i64::MAX }
                    );
                }
                return Ok(None);
            }
            if p.root_id.is_none() {
                p.root_id = self.feishu_part(&p.id).await?.root_id;
                if p.root_id.is_none() {
                    exec!(
                        self,
                        "UPDATE app.feishu_delivery_parts SET state='cancelled',error='missing_first_part' WHERE wid=$1 AND id=$2",
                        w,
                        &p.id
                    );
                    self.cancel_following(&p).await?;
                    return Ok(None);
                }
            }
        }
        let attempt = Uuid::new_v4();
        exec!(
            self,
            "UPDATE app.feishu_delivery_parts SET state='sending',lookup_count=0,send_receipt=NULL,confirmation=NULL,attempt=$3,claim_epoch=$4,started_at=$5,attempts=attempts+1,root_id=$6,first_post_at=CASE WHEN operation='send' THEN coalesce(first_post_at,$5) ELSE first_post_at END,post_tracking_version=1 WHERE wid=$1 AND id=$2",
            w,
            &p.id,
            attempt,
            self.fence().epoch() as i64,
            at,
            &p.root_id
        );
        Ok(Some(Attempt { part: p, attempt }))
    }
    async fn record_feishu_delivery(&mut self, p: &Part, mid: &str) -> Result<()> {
        if mid.is_empty() {
            return Err(CoreError::Invalid);
        }
        let w = self.context().wid();
        if p.msg_type == "upload_image" {
            let meta = parse(&p.content);
            let key = text(&meta["sticker"], 100)?;
            let n=exec!(self,"INSERT INTO app.feishu_sticker_keys(wid,sticker_id,app_id,image_key,updated_at)
 SELECT wid,id,$3,$4,$5 FROM app.feishu_stickers WHERE wid=$1 AND id=$2 AND content_hash=$6
 ON CONFLICT(wid,sticker_id,app_id) DO UPDATE SET image_key=excluded.image_key,updated_at=excluded.updated_at",w,key,&p.app_id,mid,now(),value(&meta["digest"]));
            if n != 1 {
                return Err(CoreError::Forbidden);
            }
            // A manually reconciled upload may have rotated its UUID.
            // Derive the image send identity independently of that attempt.
            let send_id = match &p.fallback {
                Some(kind) => part_key(
                    &format!("fallback:{kind}:{}", p.id),
                    &p.app_id,
                    &p.chat_id,
                    p.part,
                ),
                None => p.id.clone(),
            };
            exec!(
                self,
                "UPDATE app.feishu_delivery_parts SET msg_type='image',uuid=left($4,32),content=$3,first_post_at=NULL,next_at=0,attempts=0,state='pending',error=NULL WHERE wid=$1 AND id=$2",
                w,
                &p.id,
                json!({"image_key":mid}).to_string(),
                send_id
            );
            self.notify_on_commit(SEND);
            return Ok(());
        }
        let alias_allowed = if p.source_key.starts_with("approval:") {
            val!(
                self,
                "SELECT NOT EXISTS(SELECT FROM app.agent_topics WHERE wid=$1 AND conversation_id=$2 AND audience<>$3)",
                w,
                &p.conversation_id,
                &p.audience
            )
        } else {
            true
        };
        if p.msg_type != "reaction" && alias_allowed {
            let root = if p.inline == 1 {
                mid
            } else {
                p.root_id.as_deref().unwrap_or(mid)
            };
            let n=exec!(self,"INSERT INTO app.feishu_topic_aliases AS a(wid,app_id,chat_id,alias,conversation_id,root_id,job_id) VALUES($1,$2,$3,$4,$5,$6,$7)
 ON CONFLICT(wid,app_id,chat_id,alias) DO UPDATE SET root_id=excluded.root_id,job_id=excluded.job_id WHERE a.conversation_id=excluded.conversation_id",w,&p.app_id,&p.chat_id,mid,&p.conversation_id,root,&p.job_id);
            if n != 1 {
                return Err(CoreError::Conflict);
            }
        }
        exec!(
            self,
            "UPDATE app.feishu_delivery_parts SET state='sent',message_id=$3,root_id=$4,error=NULL WHERE wid=$1 AND id=$2",
            w,
            &p.id,
            mid,
            &p.root_id
        );
        exec!(
            self,
            "UPDATE app.personal_feishu_outbound SET message_id=COALESCE(message_id,$5) WHERE wid=$1 AND source_key=$2 AND app_id=$3 AND chat_id=$4",
            w,
            &p.source_key,
            &p.app_id,
            &p.chat_id,
            mid
        );
        exec!(
            self,
            "UPDATE app.feishu_delivery_parts SET next_at=0 WHERE wid=$1 AND source_key=$2 AND app_id=$3 AND chat_id=$4 AND part=$5 AND state='pending' AND (attempts=0 OR next_at=9223372036854775807)",
            w,
            &p.source_key,
            &p.app_id,
            &p.chat_id,
            p.part + 1
        );
        self.wake_feishu_reply(p).await?;
        if let Some(call) = p.source_key.strip_prefix("tool:") {
            exec!(
                self,
                "UPDATE app.feishu_task_actions SET message_id=$3 WHERE wid=$1 AND id=$2",
                w,
                call,
                mid
            );
        }
        if !p.source_key.starts_with("placeholder:")
            && !p.source_key.starts_with("progress:")
            && !p.source_key.starts_with("approval:")
            && p.msg_type != "reaction"
        {
            let content = extract(&json!({"message_type":p.msg_type,"content":p.content}));
            if !content.is_empty() && self.feishu_delivery_history_visible(p).await? {
                exec!(self,"INSERT INTO app.feishu_chat_history(wid,app_id,chat_id,message_id,sender_open_id,sender_name,is_bot,msg_type,text_content,parent_id,root_id,created_at)
 VALUES($1,$2,$3,$4,coalesce((SELECT bot_open_id FROM app.personal_feishu_apps WHERE wid=$1 AND app_id=$2),(SELECT bot_open_id FROM app.feishu_shared_apps WHERE wid=$1 AND app_id=$2),$2),'助手',1,$5,$6,$7,$8,$9)
 ON CONFLICT(wid,app_id,chat_id,message_id) DO UPDATE SET text_content=excluded.text_content,legacy_seq=NULL,created_at=excluded.created_at",w,&p.app_id,&p.chat_id,mid,&p.msg_type,clip(&content,1200),&p.root_id,if p.inline==1{mid}else{p.root_id.as_deref().unwrap_or(mid)},now());
                self.trim_feishu_history(&p.app_id, &p.chat_id).await?;
            }
        }
        self.notify_on_commit(SEND);
        self.notify_on_commit(PUBLISH);
        Ok(())
    }
    // Only a provider's definitive rejection may switch the representation.
    // Neither the registration retry nor a timeout can start another send.
    async fn feishu_fallback(&mut self, p: &Part, outcome: &Outcome) -> Result<bool> {
        let w = self.context().wid();
        if outcome.state != "failed" || outcome.message_id.is_some() || p.fallback.is_some() {
            return Ok(false);
        }
        let evidence = outcome.evidence.as_deref().unwrap_or_default();
        let rejection = evidence
            .strip_prefix("api:")
            .and_then(|s| s.parse::<i64>().ok())
            .is_some_and(|n| n != 0)
            || evidence
                .strip_prefix("http:")
                .and_then(|s| s.parse::<u16>().ok())
                .is_some_and(|n| (400..500).contains(&n) && !matches!(n, 408 | 429));
        let (kind, msg, content) = if p.operation == "patch"
            && p.msg_type == "interactive"
            && p.source_key.starts_with("reply:")
            && evidence == "api:230011"
        {
            ("card", "interactive", p.content.clone())
        } else if p.operation == "send" && p.msg_type == "sticker" && rejection {
            let payload = parse(&p.content);
            let Some(file) = payload["file_key"].as_str().filter(|s| !s.is_empty()) else {
                return Ok(false);
            };
            type Row = (String, Option<String>, String, Option<String>, bool);
            let candidates: Vec<Row> = sqlx::query_as(
                "SELECT s.id,nullif(k.image_key,''),s.mime,s.content_hash,i.sticker_id IS NOT NULL
                 FROM app.feishu_sticker_keys k JOIN app.feishu_stickers s ON (s.wid,s.id)=(k.wid,k.sticker_id)
                 LEFT JOIN app.feishu_images i ON (i.wid,i.sticker_id)=(k.wid,k.sticker_id)
                 WHERE k.wid=$1 AND k.app_id=$2 AND k.sticker_file_key=$3 LIMIT 2")
                .bind(w).bind(&p.app_id).bind(file).fetch_all(self.connection()).await.map_err(db_error)?;
            let [(sticker, image, mime, digest, local)] = candidates.as_slice() else {
                return Ok(false);
            };
            if let Some(key) = image {
                ("sticker", "image", json!({"image_key":key}).to_string())
            } else if *local && let Some(digest) = digest {
                (
                    "sticker",
                    "upload_image",
                    json!({"sticker":sticker,"digest":digest,"mime":mime}).to_string(),
                )
            } else {
                return Ok(false);
            }
        } else {
            return Ok(false);
        };
        let source = format!("fallback:{kind}:{}", p.id);
        let uuid = part_key(&source, &p.app_id, &p.chat_id, p.part);
        let n = exec!(
            self,
            "UPDATE app.feishu_delivery_parts SET fallback=$3,msg_type=$4,content=$5,
            uuid=$6,operation='send',target_id=NULL,state='pending',error=$7,
            first_post_at=NULL,next_at=0,attempts=0,lookup_count=0,post_tracking_version=1
            WHERE wid=$1 AND id=$2 AND fallback IS NULL AND uuid=$8",
            w,
            &p.id,
            kind,
            msg,
            content,
            &uuid[..32],
            evidence,
            &p.uuid
        );
        if n != 1 {
            return Err(CoreError::StaleFence);
        }
        self.notify_on_commit(SEND);
        Ok(true)
    }

    pub async fn settle_feishu(&mut self, a: &Attempt, outcome: &Outcome) -> Result<()> {
        let w = self.context().wid();
        let p = &a.part;
        let found: Option<i64> = opt!(
            self,
            "SELECT attempts FROM app.feishu_delivery_parts WHERE wid=$1 AND id=$2 AND (state='sending' OR (state='unknown' AND error='interrupted' AND send_receipt IS NULL AND $6)) AND attempt=$3 AND claim_epoch=$4 AND uuid=$5 FOR UPDATE",
            w,
            &p.id,
            a.attempt,
            self.fence().epoch() as i64,
            &p.uuid,
            outcome.state == "sent" && outcome.message_id.as_ref().is_some_and(|s| !s.is_empty())
        );
        let attempts = found.ok_or(CoreError::StaleFence)?;
        if outcome.state == "sent"
            && let Some(mid) = &outcome.message_id
        {
            return self.record_feishu_delivery(p, mid).await;
        }
        if self.feishu_fallback(p, outcome).await? {
            return Ok(());
        }
        let state = match outcome.state.as_str() {
            "retry" if p.source_key.starts_with("progress:") => "failed",
            "failed" => "failed",
            "cancelled" => "cancelled",
            "retry" if attempts < 8 => "pending",
            "retry" => "failed",
            _ => "unknown",
        };
        exec!(
            self,
            "UPDATE app.feishu_delivery_parts SET state=$3,next_at=$4,error=$5,
             first_post_at=CASE WHEN $5='before_send' AND $3<>'unknown' THEN $6 ELSE first_post_at END WHERE wid=$1 AND id=$2",
            w,
            &p.id,
            state,
            now() + (500_i64 << attempts.clamp(0, 7)).min(60000),
            &outcome.evidence,
            p.first_post_at
        );
        match state {
            "pending" => self.notify_on_commit(SEND),
            "unknown" if p.binding.is_some() => self.notify_on_commit("feishu.receipts"),
            "failed" | "cancelled" => self.cancel_following(p).await?,
            _ => {}
        }
        Ok(())
    }
    pub async fn reconcile_feishu(
        &mut self,
        prior: &Part,
        r: &Reconcile,
        actor: &str,
    ) -> Result<Value> {
        self.reconcile_feishu_decision(prior, r, actor, None).await
    }
    pub async fn reconcile_feishu_decision(
        &mut self,
        prior: &Part,
        r: &Reconcile,
        actor: &str,
        replacement: Option<String>,
    ) -> Result<Value> {
        let mid = validate_reconciliation(r)?;
        let w = self.context().wid();
        let cancel = r.action.trim() == "cancel";
        if r.id != prior.id {
            return Err(CoreError::InputMismatch);
        }
        if cancel && prior.state == "cancelled" {
            return Ok(json!({"id":prior.id,"state":"cancelled"}));
        }
        let lock: Option<String> = opt!(
            self,
            "SELECT id FROM app.feishu_delivery_parts WHERE wid=$1 AND id=$2 AND uuid=$3 AND state IN ('unknown','needs_reconciliation') FOR UPDATE",
            w,
            &r.id,
            &prior.uuid
        );
        if lock.is_none() {
            return Err(error("此分段当前无需对账，请刷新状态"));
        }
        let p = if cancel {
            self.feishu_close_candidate(&r.id).await?
        } else {
            self.feishu_part(&r.id).await?
        };
        if p.id != prior.id
            || p.attempts != prior.attempts
            || p.msg_type != prior.msg_type
            || request(&p).content != prior.content
            || p.binding != prior.binding
            || p.root_id != prior.root_id
        {
            return Err(error("投递状态或权限已改变，请刷新"));
        }
        let state = if cancel {
            exec!(
                self,
                "UPDATE app.feishu_delivery_parts SET state='cancelled',error='closed_unknown' WHERE wid=$1 AND id=$2",
                w,
                &r.id
            );
            self.cancel_following(&p).await?;
            "cancelled"
        } else if let Some(mid) = mid {
            if p.part > 0 && p.root_id.is_none() {
                return Err(error("首段尚未确认送达，无法核验后续分段话题"));
            }
            self.record_feishu_delivery(&p, mid).await?;
            "sent"
        } else {
            if !self.feishu_send_allowed(&p).await? {
                return Err(error("当前投递规则不允许重试，请先核对目的地与订阅"));
            }
            // Only an explicit negative decision rotates the provider UUID.
            // G owns the rotation for shared deliveries and replays it on ACK loss.
            let new = match (p.binding.is_some(), replacement) {
                (false, None) => id(),
                (true, Some(uuid)) if uuid != p.uuid && Uuid::parse_str(&uuid).is_ok() => uuid,
                _ => return Err(CoreError::InputMismatch),
            };
            exec!(
                self,
                "UPDATE app.feishu_delivery_parts SET state='pending',uuid=$3,attempt=NULL,claim_epoch=NULL,started_at=NULL,lookup_count=0,first_post_at=NULL,post_tracking_version=1,next_at=0,error=NULL WHERE wid=$1 AND id=$2",
                w,
                &r.id,
                new
            );
            self.notify_on_commit(SEND);
            "pending"
        };
        exec!(
            self,
            "INSERT INTO app.feishu_delivery_reconciliations(wid,id,part_id,action,actor,evidence,message_id,previous_uuid,first_post_at,recorded_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            w,
            id(),
            &r.id,
            r.action.trim(),
            actor,
            r.evidence.trim(),
            mid,
            &request(&p).uuid,
            p.first_post_at,
            now()
        );
        Ok(json!({"id":p.id,"state":state}))
    }
}

impl PgWrite {
    /// An interrupted W send may already have completed on G. Only ask for
    /// its receipt. No caller of this function is allowed to start a new send.
    pub async fn feishu_lookup_due(&mut self) -> Result<Option<Part>> {
        let w = self.context().wid();
        let row:Option<Value>=opt!(self,"WITH due AS (SELECT id FROM app.feishu_delivery_parts WHERE wid=$1 AND state='unknown' AND binding IS NOT NULL AND lookup_count<8 AND next_at<=$2 ORDER BY next_at,id LIMIT 1 FOR UPDATE SKIP LOCKED)
 UPDATE app.feishu_delivery_parts p SET lookup_count=lookup_count+1,next_at=$2+(5000::bigint << lookup_count) WHERE wid=$1 AND id IN (SELECT id FROM due) RETURNING to_jsonb(p)",w,now());
        row.map(part).transpose()
    }
    pub async fn feishu_accept_lookup(&mut self, p: &Part, o: &Outcome) -> Result<()> {
        let w = self.context().wid();
        if !matches!(o.state.as_str(), "sent" | "failed" | "cancelled") {
            return Ok(());
        }
        let found: Option<String> = opt!(
            self,
            "SELECT id FROM app.feishu_delivery_parts WHERE wid=$1 AND id=$2 AND state IN ('unknown','needs_reconciliation') AND uuid=$3 AND binding=$4 AND attempts=$5 AND msg_type=$6 AND content=$7 AND first_post_at IS NOT DISTINCT FROM $8 FOR UPDATE",
            w,
            &p.id,
            &p.uuid,
            json!(p.binding),
            p.attempts,
            &p.msg_type,
            &p.content,
            p.first_post_at
        );
        if found.is_none() || p.binding.is_none() {
            return Ok(());
        }
        let action = if o.state == "sent" {
            let mid = o.message_id.as_deref().ok_or(CoreError::Invalid)?;
            self.record_feishu_delivery(p, mid).await?;
            "delivered"
        } else if self.feishu_fallback(p, o).await? {
            // The failed request is now closed. A new, separately keyed
            // outbound operation is pending, never a replay of the old one.
            "closed"
        } else {
            exec!(
                self,
                "UPDATE app.feishu_delivery_parts SET state=$3,error='gateway_closed' WHERE wid=$1 AND id=$2",
                w,
                &p.id,
                &o.state
            );
            self.cancel_following(p).await?;
            "closed"
        };
        exec!(
            self,
            "INSERT INTO app.feishu_delivery_reconciliations(wid,id,part_id,action,actor,evidence,message_id,previous_uuid,first_post_at,recorded_at) VALUES($1,$2,$3,$4,'gateway',$5,$6,$7,$8,$9)",
            w,
            id(),
            &p.id,
            action,
            o.evidence.as_deref().unwrap_or("gateway_receipt"),
            &o.message_id,
            &p.uuid,
            p.first_post_at,
            now()
        );
        Ok(())
    }
}
