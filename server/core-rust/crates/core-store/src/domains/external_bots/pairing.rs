use super::*;
impl PgWrite {
    pub async fn external_owner(
        &mut self,
        svc: &Services<'_>,
        op: Op,
        data: &Value,
    ) -> Result<Response> {
        use Op::*;
        owner(
            self,
            match op {
                PairStart => "此账号没有接入外部 Bot 的权限",
                PairStatus => "无权查看外部 Bot 状态",
                Wake => "无权唤醒设备",
                Sleep => "无权休眠设备",
                Remove => "无权删除外部 Bot",
                _ => return Err(CoreError::Forbidden),
            },
        )?;
        let now = self.ext_lock().await?;
        let wid = self.context().wid();
        Ok(Response::Json(match op {
            PairStart => {
                let p = data["platform"].as_str().unwrap_or("");
                platform(p)?;
                let name = optional(&data["name"], 80)?;
                let rebind = data["botId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(bot) = rebind
                    && self.ext_row(bot).await?.is_none_or(|r| r["platform"] != p)
                {
                    return Err(error(404, "外部 Bot 不存在"));
                }
                let code = code()?;
                let digest = code_hash(&json!(code)).ok_or(CoreError::Internal)?;
                let expires = now + DAY;
                sqlx::query("UPDATE app.external_bot_pairing_codes SET status='expired' WHERE wid=$1 AND status='pending' AND expires_at<=$2").bind(wid).bind(now).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("DELETE FROM app.external_bot_pairing_codes WHERE wid=$1 AND code_hash IN (SELECT code_hash FROM app.external_bot_pairing_codes
 WHERE wid=$1 AND status='pending' ORDER BY created_at DESC,code_hash DESC OFFSET 19)").bind(wid).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("INSERT INTO app.external_bot_pairing_codes(wid,code_hash,platform,display_name,rebind_bot_id,status,created_at,expires_at) VALUES($1,$2,$3,$4,$5,'pending',$6,$7)")
 .bind(wid).bind(&digest).bind(p).bind(name).bind(rebind).bind(now).bind(expires).execute(self.connection()).await.map_err(db_error)?;
                svc.port
                    .directory(
                        self,
                        Directory::Code {
                            digest: &digest,
                            expires,
                        },
                    )
                    .await?;
                let url = format!("{}/connect/{p}.md", svc.origin.trim_end_matches('/'));
                json!({"platform":p,"code":code,"connectUrl":url,"instruction":format!("按 {url} 接入我的 NexBot，配对码 {code}"),"expiresAt":expires})
            }
            PairStatus => {
                let code = code_hash(&data["code"]).ok_or_else(|| error(404, "配对码无效"))?;
                let r:Value=sqlx::query_scalar("SELECT to_jsonb(c) FROM app.external_bot_pairing_codes c WHERE wid=$1 AND code_hash=$2").bind(wid).bind(code).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(404,"配对码不存在"))?;
                let mut v = json!({"code":data["code"],"platform":r["platform"],"status":if r["status"]=="paired"{"paired"}else if num(&r,"expires_at")?<=now{"expired"}else{"pending"},"expiresAt":r["expires_at"]});
                if v["status"] == "paired"
                    && let Some(bot) = r["paired_bot_id"].as_str()
                {
                    v["botId"] = json!(bot);
                    let ext = self.ext_row(bot).await?.unwrap_or(Value::Null);
                    if ext.is_object() {
                        v["botName"] = ext["bot_name"].clone();
                        v["wakeStatus"] = ext["wake_status"].clone()
                    }
                    for (k, f) in [
                        ("linkedDeviceId", "linked_device_id"),
                        ("wakeError", "wake_error"),
                        ("signalLastSeenAt", "signal_last_seen_at"),
                        ("checkinEveryMinutes", "checkin_every_minutes"),
                    ] {
                        v[k] = ext[f].clone()
                    }
                }
                v
            }
            Remove => {
                let b = text(&data["botId"], 100)?;
                if self.ext_row(b).await?.is_none() {
                    return Err(error(404, "外部 Bot 不存在"));
                }
                self.organizer_release(b).await?;
                svc.port.directory(self, Directory::Revoke(b)).await?;
                svc.port.lifecycle(self, Lifecycle::Remove(b)).await?;
                sqlx::query("DELETE FROM app.external_bots WHERE wid=$1 AND bot_id=$2")
                    .bind(wid)
                    .bind(b)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                self.notify_on_commit(SIGNAL);
                json!({"ok":true})
            }
            Sleep => {
                self.external_sleep(svc.port, text(&data["deviceId"], 100)?)
                    .await?
            }
            Wake => {
                let device = optional(&data["deviceId"], 100)?;
                let bot = optional(&data["botId"], 100)?;
                if !device.is_empty() {
                    return self.external_hold(svc, device, true).await;
                }
                if bot.is_empty() {
                    return Err(invalid("请指定 deviceId 或 botId"));
                }
                return self
                    .external_wake(
                        svc,
                        bot,
                        &id(),
                        &Payload::Chat {
                            chat_id: "dm",
                            group_id: None,
                            bot_id: bot,
                            message_id: None,
                            from_bot_id: None,
                            from_bot_name: None,
                            preview: None,
                        },
                        false,
                    )
                    .await;
            }
            _ => return Err(CoreError::Forbidden),
        }))
    }
    pub async fn external_pair(&mut self, svc: &Services<'_>, data: &Value) -> Result<Value> {
        if !matches!(self.context().principal(),Principal::Callback(s) if s=="external.pair") {
            return Err(CoreError::Forbidden);
        }
        let code = code_hash(&data["code"]).ok_or_else(|| invalid("缺少有效的配对码"))?;
        let now = self.ext_lock().await?;
        let wid = self.context().wid();
        let row:Value=sqlx::query_scalar("SELECT to_jsonb(c) FROM app.external_bot_pairing_codes c WHERE wid=$1 AND code_hash=$2 AND status='pending' AND expires_at>$3 FOR UPDATE")
 .bind(wid).bind(&code).bind(now).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(404,"配对码无效或已过期，请在 NexBot 中重新生成"))?;
        let p = get(&row, "platform")?;
        if data.get("platform").is_some_and(|x| x != p) {
            return Err(invalid("配对平台不匹配"));
        }
        let name = [
            get(&row, "display_name")?.trim(),
            optional(&data["name"], 80)?,
            platform(p)?,
        ]
        .into_iter()
        .find(|n| !n.is_empty())
        .ok_or(CoreError::Internal)?;
        let rebind = row["rebind_bot_id"].as_str();
        if let Some(b) = rebind
            && self.ext_row(b).await?.is_none_or(|r| r["platform"] != p)
        {
            return Err(error(404, "待重新绑定的外部 Bot 不存在"));
        }
        let bot = svc
            .port
            .lifecycle(
                self,
                Lifecycle::Pair(Pairing {
                    name,
                    platform: p,
                    rebind,
                    origin: svc.origin,
                }),
            )
            .await?
            .ok_or(CoreError::Internal)?;
        if rebind.is_some_and(|b| b != bot.id) {
            return Err(CoreError::Forbidden);
        }
        let bearer = token(false)?;
        let digest = sha(&bearer);
        let mut reply = json!({"name":name,"platform":p,"botId":bot.id,"token":bearer});
        let mut signal = None;
        let mut encrypted = None;
        if p == "muse" {
            let s = token(true)?;
            signal = Some(sha(&s));
            reply["signalKey"] = json!(s)
        }
        if p == "grok" {
            let s = secret()?;
            encrypted = Some(svc.key.encrypt(&s)?);
            reply["signingSecret"] = json!(s);
            reply["signatureHeader"] = json!(HEADER);
            if let Some((command, code)) = bot.install {
                reply["linuxInstallCommand"] = json!(command);
                reply["linuxPairingCode"] = json!(code)
            }
        }
        if rebind.is_some() {
            sqlx::query("UPDATE app.external_bots SET token_hash=$3,pending_secret_enc=$4,signal_key_hash=$5,signal_last_seen_at=NULL,last_seen_at=$6,updated_at=$6 WHERE wid=$1 AND bot_id=$2")
 .bind(wid).bind(&bot.id).bind(&digest).bind(encrypted).bind(&signal).bind(now).execute(self.connection()).await.map_err(db_error)?;
        } else {
            sqlx::query("INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,wake_secret_enc,last_seen_at,signal_key_hash,inbox_read_seq,created_at,updated_at)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$6,$6)")
 .bind(wid).bind(&bot.id).bind(p).bind(&digest).bind(encrypted).bind(now).bind(&signal).bind(bot.read).execute(self.connection()).await.map_err(db_error)?;
        }
        let affected=sqlx::query("UPDATE app.external_bot_pairing_codes SET status='paired',paired_bot_id=$3,paired_device_id=(SELECT linked_device_id FROM app.external_bots WHERE wid=$1 AND bot_id=$3) WHERE wid=$1 AND code_hash=$2 AND status='pending' AND expires_at>floor(extract(epoch FROM clock_timestamp())*1000)").bind(wid).bind(&code).bind(&bot.id).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if affected != 1 {
            return Err(error(409, "配对码已使用或过期"));
        }
        svc.port
            .directory(
                self,
                Directory::Bind {
                    code: &code,
                    bot: &bot.id,
                    token: &digest,
                    signal: signal.as_deref(),
                },
            )
            .await?;
        self.notify_on_commit(SIGNAL);
        Ok(reply)
    }
    pub(super) async fn external_profile(
        &mut self,
        svc: &Services<'_>,
        r: &Value,
        op: Op,
        v: &Value,
    ) -> Result<Response> {
        use Op::*;
        let bot = get(r, "bot_id")?;
        let wid = self.context().wid();
        let now = self.external_now().await?;
        Ok(Response::Json(match op {
            Me => {
                json!({"botId":bot,"name":r["bot_name"],"platform":r["platform"],"intro":r["intro"],"linkedDeviceId":r["linked_device_id"],"wakeStatus":r["wake_status"],"checkinEveryMinutes":r["checkin_every_minutes"],"signalLastSeenAt":r["signal_last_seen_at"]})
            }
            UpdateMe => {
                let name = if let Some(n) = v.get("name") {
                    let n = text(n, 80)?;
                    svc.port.lifecycle(self, Lifecycle::Rename(bot, n)).await?;
                    n
                } else {
                    get(r, "bot_name")?
                };
                let intro = if let Some(i) = v.get("intro") {
                    let i = optional(i, 4000)?;
                    sqlx::query("UPDATE app.external_bots SET intro=$3,updated_at=$4 WHERE wid=$1 AND bot_id=$2").bind(wid).bind(bot).bind(i).bind(now).execute(self.connection()).await.map_err(db_error)?;
                    i
                } else {
                    get(r, "intro")?
                };
                json!({"botId":bot,"name":name,"intro":intro})
            }
            Checkin => {
                let every = match v.get("every") {
                    Some(Value::Null) => None,
                    _ => Some(
                        integer(&v["every"])
                            .filter(|n| (1..=1440).contains(n))
                            .ok_or_else(|| invalid("巡检间隔需为 1 到 1440 之间的整数分钟"))?,
                    ),
                };
                sqlx::query("UPDATE app.external_bots SET checkin_every_minutes=$3,updated_at=$4 WHERE wid=$1 AND bot_id=$2").bind(wid).bind(bot).bind(every).bind(now).execute(self.connection()).await.map_err(db_error)?;
                json!({"every":every})
            }
            Link => {
                if r["platform"] != "grok" {
                    return Err(error(403, "平台不支持云电脑"));
                }
                let (device, name) = svc
                    .port
                    .machine(self, &machine(&v["machineId"])?)
                    .await?
                    .ok_or_else(|| error(404, "找不到对应的已配对设备"))?;
                if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.external_bots WHERE wid=$1 AND linked_device_id=$2 AND bot_id<>$3)").bind(wid).bind(&device).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?{return Err(error(409,"该设备已关联其他 Bot"))}
                sqlx::query(
                    "DELETE FROM app.external_holds WHERE wid=$1 AND bot_id=$2 AND device_id<>$3",
                )
                .bind(wid)
                .bind(bot)
                .bind(&device)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                sqlx::query("UPDATE app.external_bots SET linked_device_id=$3,updated_at=$4 WHERE wid=$1 AND bot_id=$2").bind(wid).bind(bot).bind(&device).bind(now).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("UPDATE app.external_bot_pairing_codes SET paired_device_id=$3 WHERE wid=$1 AND paired_bot_id=$2").bind(wid).bind(bot).bind(&device).execute(self.connection()).await.map_err(db_error)?;
                json!({"linked":true,"deviceId":device,"name":name})
            }
            Rotate | SetWake => {
                if r["platform"] != "grok" {
                    return Err(error(403, "平台不支持唤醒"));
                }
                if op == SetWake {
                    return self.test_external_wake(svc, r, v).await;
                }
                let secret = secret()?;
                sqlx::query("UPDATE app.external_bots SET pending_secret_enc=$3,updated_at=$4 WHERE wid=$1 AND bot_id=$2").bind(wid).bind(bot).bind(svc.key.encrypt(&secret)?).bind(now).execute(self.connection()).await.map_err(db_error)?;
                json!({"secret":secret,"signatureHeader":HEADER,"format":"t=<unix_seconds>,v1=<hex_hmac_sha256_of_\"<t>.<raw_body>\">"})
            }
            _ => return Err(CoreError::Forbidden),
        }))
    }
}
