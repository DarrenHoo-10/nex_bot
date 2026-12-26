use super::*;
fn active(d: &Device, s: &mut Value, now: i64) -> bool {
    if d.sessions == 0 || d.running > 0 || d.calls > 0 {
        s["busy"] = json!(now)
    }
    d.calls > 0 || (d.sessions > 0 && now - s["busy"].as_i64().unwrap_or(now) < 1_800_000)
}
pub(super) fn expire(s: &mut Value, now: i64) {
    if s["unknown"] == true {
        // Old rows may have lost pending. last is the Core-issued lease sequence.
        let until = s["unknownUntil"].as_i64().unwrap_or_else(|| {
            s["pending"]["startedAt"]
                .as_i64()
                .or_else(|| s["last"].as_i64())
                .unwrap_or(0)
                .saturating_add(660000)
        });
        if now >= until {
            s["unknown"] = json!(false);
            s["retryAt"] = json!(0);
        }
    }
    for (name, ttl) in [("current", 660000), ("pending", 25000)] {
        if s[name]["startedAt"]
            .as_i64()
            .is_some_and(|t| now - t >= ttl)
        {
            s[name] = Value::Null
        }
    }
    if s["release"] == true
        && s["current"].is_null()
        && s["pending"].is_null()
        && s["unknown"] != true
        && s["releasedAt"].as_i64().unwrap_or(0).saturating_add(660000) <= now
    {
        s["release"] = json!(false);
    }
}
impl PgWrite {
    async fn slots(&mut self, device: &str) -> Result<Option<(String, Value)>> {
        let wid = self.context().wid();
        let now = self.external_now().await?;
        let Some(bot)=sqlx::query_scalar::<_,String>("SELECT e.bot_id FROM app.external_bots e JOIN app.bots b ON (b.wid,b.id)=(e.wid,e.bot_id)
 WHERE e.wid=$1 AND e.linked_device_id=$2 AND b.status='active' FOR UPDATE OF e").bind(wid).bind(device).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(None)};
        let mut s:Value=sqlx::query_scalar("SELECT state FROM app.external_holds WHERE wid=$1 AND device_id=$2 AND bot_id=$3 FOR UPDATE").bind(wid).bind(device).bind(&bot).fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or_else(||json!({"busy":now,"release":false,"last":0}));
        expire(&mut s, now);
        Ok(Some((bot, s)))
    }
    async fn save_slots(&mut self, bot: &str, device: &str, state: &Value) -> Result<()> {
        sqlx::query("INSERT INTO app.external_holds(wid,device_id,bot_id,state) VALUES($1,$2,$3,$4) ON CONFLICT(wid,device_id) DO UPDATE SET bot_id=$3,state=$4")
 .bind(self.context().wid()).bind(device).bind(bot).bind(state).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn external_hold_status(
        &mut self,
        port: &Port,
        device: &str,
        input: &Value,
    ) -> Result<Value> {
        if !matches!(self.context().principal(),Principal::Device(d) if d==device) {
            return Err(CoreError::Forbidden);
        }
        let now = self.ext_lock().await?;
        let d = port
            .device(self, device)
            .await?
            .ok_or(CoreError::Forbidden)?;
        let seq = match input.get("seq") {
            None => 0,
            Some(value) => integer(value).ok_or_else(|| invalid("租约序号无效"))?,
        };
        if seq < 0 || seq > now + 60000 {
            return Err(invalid("租约序号无效"));
        }
        let Some((bot, mut s)) = self.slots(device).await? else {
            return Ok(json!({"online":d.online,"active":false,"release":true,"superseded":true}));
        };
        let lease = input["lease"].as_str().unwrap_or("");
        if !lease.is_empty()
            && (lease.len() != 36
                || !lease
                    .bytes()
                    .all(|x| x.is_ascii_digit() || matches!(x, b'a'..=b'f' | b'-')))
        {
            return Err(invalid("租约编号无效"));
        }
        let release = s["release"] == true;
        if !lease.is_empty() && d.online && !release {
            if s["pending"]["leaseId"] == lease {
                s["current"] = s["pending"].take();
                s["retryAt"] = json!(0);
                s["failures"] = json!(0);
                s["unknown"] = json!(false)
            } else if s["pending"].is_null()
                && (s["current"].is_null() || seq > s["current"]["leaseSeq"].as_i64().unwrap_or(0))
            {
                let start = integer(&input["startedAt"])
                    .filter(|n| *n > 0)
                    .unwrap_or(now)
                    .min(now);
                let next = if seq > 0 { seq } else { start };
                if now - start < 660000 && next > s["accepted"].as_i64().unwrap_or(0) {
                    s["current"] = json!({"leaseId":lease,"leaseSeq":next,"startedAt":start});
                    s["last"] = json!(next.max(s["last"].as_i64().unwrap_or_default()));
                    s["unknown"] = json!(false)
                }
            }
        }
        if s["current"].is_object() {
            s["accepted"] = s["current"]["leaseSeq"].clone();
            if s["unknown"] != true {
                s["renewing"] = json!(false);
            }
        }
        let superseded = !lease.is_empty()
            && s["current"].is_object()
            && s["current"]["leaseId"] != lease
            && s["pending"]["leaseId"] != lease;
        let active = active(&d, &mut s, now);
        self.save_slots(&bot, device, &s).await?;
        Ok(
            json!({"deviceId":device,"online":d.online,"active":active,"activeCalls":d.calls,"activeSessions":d.sessions,"release":release||superseded,"superseded":superseded,"latestLeaseId":s["current"]["leaseId"],"serverTime":now}),
        )
    }
    pub(super) async fn external_sleep(&mut self, port: &Port, device: &str) -> Result<Value> {
        let Some((bot, mut s)) = self.slots(device).await? else {
            return Err(error(404, "未关联云电脑"));
        };
        let d = port
            .device(self, device)
            .await?
            .ok_or_else(|| error(404, "未关联云电脑"))?;
        if d.sessions > 0 || d.calls > 0 {
            return Err(error(409, "设备有活跃会话或调用，暂不能休眠"));
        }
        if s["pending"].is_null() && s["current"].is_null() && s["unknown"] != true {
            if d.online {
                return Err(error(409, "设备没有可释放的保活租约"));
            }
            return Ok(json!({"ok":true,"state":"asleep"}));
        }
        s["release"] = json!(true);
        s["releasedAt"] = json!(self.external_now().await?);
        s["renewing"] = json!(false);
        self.save_slots(&bot, device, &s).await?;
        Ok(json!({"ok":true,"state":"releasing"}))
    }
    pub(super) async fn external_hold(
        &mut self,
        svc: &Services<'_>,
        device: &str,
        force: bool,
    ) -> Result<Response> {
        let now = self.external_now().await?;
        let d = svc
            .port
            .device(self, device)
            .await?
            .ok_or_else(|| error(404, "找不到对应的已绑定设备"))?;
        let view = |ok: bool, detail: &str| {
            Response::Json(json!({"ok":ok,"detail":detail,"online":d.online}))
        };
        let info = self.device_wake_info(device).await?;
        if !info.as_ref().is_some_and(|i| i.wakeable) {
            return Ok(view(
                false,
                info.as_ref()
                    .and_then(|i| i.wake_error.as_deref())
                    .unwrap_or("该设备未配置远程唤醒"),
            ));
        }
        let Some((bot, mut s)) = self.slots(device).await? else {
            return Ok(view(false, "该设备未配置远程唤醒"));
        };
        if s["pending"].is_object()
            && s["release"] != true
            && let Some(k) = s["receipt"].as_str()
        {
            let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.external_wakes w JOIN app.outbox o ON (o.wid,o.payload_ref)=(w.wid,w.id)
               WHERE w.wid=$1 AND w.id=$2 AND w.kind='hold' AND o.kind='external.wake'
               AND (w.result->>'ok'='true' OR (w.result IS NULL AND o.state IN ('ready','claimed','sending'))))")
               .bind(self.context().wid()).bind(k).fetch_one(self.connection()).await.map_err(db_error)?;
            if live {
                return Ok(Response::Pending(k.into()));
            }
        }
        if !force && d.online {
            return Ok(view(true, "设备已在线"));
        }
        if s["unknown"] == true && !force {
            return Err(CoreError::UnknownEffect);
        }
        if !force && s["retryAt"].as_i64().unwrap_or_default() > now {
            return Ok(view(false, "唤醒冷却中，请稍后重试"));
        }
        let lease = id();
        let seq = now.max(num(&s, "last")?.checked_add(1).ok_or(CoreError::Internal)?);
        let payload = Payload::Hold {
            lease_id: &lease,
            lease_seq: seq,
            started_at: now,
            device_id: device,
            max_sec: 660,
            idle_sec: 180,
        };
        let result = self
            .external_wake(svc, &bot, &lease, &payload, force)
            .await?;
        if let Response::Pending(ref k) = result {
            s["pending"] = json!({"leaseId":lease,"startedAt":now,"leaseSeq":seq});
            s["receipt"] = json!(k);
            s["last"] = json!(seq);
            s["release"] = json!(false);
            s["renewing"] = json!(s["current"].is_object() || s["renewing"] == true);
            s["unknown"] = json!(true);
            s["unknownUntil"] = json!(now + 660000);
            self.save_slots(&bot, device, &s).await?
        }
        Ok(result)
    }
    pub(super) async fn hold_live(&mut self, bot: &str, v: &Value) -> Result<bool> {
        Ok(self
            .slots(get(v, "deviceId")?)
            .await?
            .is_some_and(|(b, s)| {
                b == bot && s["release"] != true && s["pending"]["leaseId"] == v["leaseId"]
            }))
    }
    pub(super) async fn finish_hold(
        &mut self,
        job: &Dispatch,
        now: i64,
        status: Option<u16>,
    ) -> Result<()> {
        let v: Value = serde_json::from_str(&job.raw).map_err(|_| CoreError::Internal)?;
        let device = get(&v, "deviceId")?;
        if let Some((bot, mut s)) = self.slots(device).await?
            && bot == job.bot
            && s["pending"]["leaseId"] == v["leaseId"]
        {
            s["unknown"] = json!(status.is_none());
            if status.is_some_and(|code| !(200..300).contains(&code)) {
                s["pending"] = Value::Null
            }
            if status.is_some() {
                s["renewing"] = json!(false);
            }
            let failures = s["failures"].as_i64().unwrap_or_default() + 1;
            s["failures"] = json!(failures);
            s["retryAt"] = json!(
                now + if s["current"].is_object() {
                    15000
                } else {
                    wake::delay(failures)
                }
            );
            self.save_slots(&bot, device, &s).await?
        }
        Ok(())
    }
    pub async fn renew_external(&mut self, svc: &Services<'_>) -> Result<()> {
        trusted(self.context())?;
        let now = self.ext_lock().await?;
        let wid = self.context().wid();
        sqlx::query("UPDATE app.external_bot_pairing_codes SET status='expired' WHERE wid=$1 AND status='pending' AND expires_at<=$2").bind(wid).bind(now).execute(self.connection()).await.map_err(db_error)?;
        let ids:Vec<String>=sqlx::query_scalar("SELECT device_id FROM app.external_holds WHERE wid=$1 AND (jsonb_typeof(state->'current')='object' OR jsonb_typeof(state->'pending')='object' OR state->>'unknown'='true' OR state->>'renewing'='true' OR state->>'release'='true')").bind(wid).fetch_all(self.connection()).await.map_err(db_error)?;
        for device in ids {
            let Some((bot, mut s)) = self.slots(&device).await? else {
                continue;
            };
            let Some(d) = svc.port.device(self, &device).await? else {
                continue;
            };
            let renew = (s["renewing"] == true
                || s["current"]["startedAt"]
                    .as_i64()
                    .is_some_and(|t| now - t >= 580000))
                && s["pending"].is_null()
                && s["release"] != true
                && s["unknown"] != true
                && s["retryAt"].as_i64().unwrap_or_default() <= now
                && d.online
                && active(&d, &mut s, now);
            if s["renewing"] == true && s["unknown"] != true {
                s["renewing"] = json!(false);
            }
            self.save_slots(&bot, &device, &s).await?;
            if renew {
                self.external_hold(svc, &device, true).await?;
            }
        }
        sqlx::query("UPDATE app.external_wakes SET envelope=NULL,result='{\"ok\":false,\"detail\":\"唤醒暂时失败，请稍后重试\"}' WHERE wid=$1 AND created_at<$2 AND envelope IS NOT NULL").bind(wid).bind(now-120000).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
