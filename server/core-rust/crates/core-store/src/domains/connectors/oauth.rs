use super::*;
pub struct Attempt<'a> {
    pub digest: &'a str,
    pub verifier: &'a str,
    pub redirect: &'a str,
    pub data: &'a Value,
    pub device: Option<&'a Value>,
    pub expires: i64,
}
impl<M: Send> PgTx<M> {
    pub async fn oauth_status(&mut self, aid: &str, session: &Session) -> Result<Value> {
        one!(self,"SELECT jsonb_strip_nulls(jsonb_build_object('id',id,'expiresAt',expires_at,'status',status,'connectorId',connector_id,'error',error,'userCode',device->'userCode','verificationUri',device->'verificationUri')) FROM app.connector_attempts WHERE wid=$1 AND id=$2 AND session_id=$3 AND session_version=$4 AND expires_at>$5",aid,&session.id,session.version as i64,now()).ok_or_else(||error(MISSING))
    }
}
impl PgWrite {
    pub async fn oauth_start(&mut self, session: &Session, a: Attempt<'_>) -> Result<String> {
        self.connector_owner().await?;
        let provider = text(&a.data["provider"], 20)?;
        let target = a.data["id"].as_str();
        let version = a.data["version"].as_i64();
        if let Some(cid) = target {
            let c = self.connector(cid).await?;
            if c["version"] != a.data["version"] || c["provider"] != provider {
                return Err(error(STALE));
            }
        }
        run!(
            self,
            "DELETE FROM app.connector_attempts WHERE wid=$1 AND expires_at<=$2",
            now()
        );
        run!(
            self,
            "UPDATE app.connector_attempts SET status='cancelled',verifier=NULL,device=NULL WHERE wid=$1 AND session_id=$2 AND provider=$3 AND target IS NOT DISTINCT FROM $4 AND status IN ('pending','exchanging')",
            &session.id,
            provider,
            target
        );
        if one!(
            self,
            "SELECT to_jsonb(count(*)) FROM app.connector_attempts WHERE wid=$1 HAVING count(*)>=20"
        )
        .is_some()
        {
            return Err(error("连接请求过多，请稍后重试"));
        }
        if one!(self,"SELECT to_jsonb(id) FROM app.connector_effects WHERE wid=$1 AND action='revoke' AND state='sending' LIMIT 1").is_some(){return Err(error("正在断开连接，请稍后重试"))}
        let aid = id();
        run!(
            self,
            "INSERT INTO app.connector_attempts(wid,id,digest,provider,session_id,session_version,target,target_version,verifier,redirect_uri,expires_at,status,device,next_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'pending',$12,$13)",
            &aid,
            a.digest,
            provider,
            &session.id,
            session.version as i64,
            target,
            version,
            a.verifier,
            a.redirect,
            a.expires,
            a.device,
            a.device
                .map(|d| now() + d["interval"].as_i64().unwrap_or(5000))
        );
        Ok(aid)
    }
    pub async fn oauth_cancel(&mut self, aid: Option<&str>, session: &Session) -> Result<()> {
        if let Some(aid) = aid {
            self.oauth_status(aid, session).await?;
        }
        run!(
            self,
            "UPDATE app.connector_attempts SET status='cancelled',verifier=NULL,device=NULL WHERE wid=$1 AND session_id=$2 AND session_version=$3 AND ($4::text IS NULL OR id=$4) AND status IN ('pending','exchanging')",
            &session.id,
            session.version as i64,
            aid
        );
        Ok(())
    }
    pub async fn oauth_consume(
        &mut self,
        provider: &str,
        digest: &str,
        aid: &str,
    ) -> Result<Value> {
        one!(self,"UPDATE app.connector_attempts AS a SET status='exchanging' WHERE wid=$1 AND provider=$2 AND digest=$3 AND id=$4 AND expires_at>$5 AND status='pending' AND device IS NULL RETURNING to_jsonb(a)-'wid'",provider,digest,aid,now()).ok_or_else(||error(MISSING))
    }
    pub async fn oauth_device(&mut self) -> Result<Option<Value>> {
        Ok(one!(
            self,
            "UPDATE app.connector_attempts AS a SET status='exchanging' WHERE wid=$1 AND id=(SELECT id FROM app.connector_attempts WHERE wid=$1 AND status='pending' AND expires_at>$2 AND next_at<=$2 AND device IS NOT NULL ORDER BY next_at LIMIT 1 FOR UPDATE SKIP LOCKED) RETURNING to_jsonb(a)-'wid'",
            now()
        ))
    }
    pub async fn oauth_wait(&mut self, a: &Value, slow: bool) -> Result<()> {
        let mut device = a["device"].clone();
        let delay =
            (device["interval"].as_i64().unwrap_or(5000) + if slow { 5000 } else { 0 }).min(30000);
        device["interval"] = json!(delay);
        run!(
            self,
            "UPDATE app.connector_attempts SET status='pending',device=$3,next_at=$4 WHERE wid=$1 AND id=$2 AND status='exchanging'",
            s(&a["id"]),
            device,
            now() + delay
        );
        Ok(())
    }
    pub async fn oauth_fail(&mut self, aid: &str, message: &str) -> Result<()> {
        run!(
            self,
            "UPDATE app.connector_attempts SET status='error',error=$3,verifier=NULL,device=NULL WHERE wid=$1 AND id=$2 AND status='exchanging'",
            aid,
            message
        );
        Ok(())
    }
    pub async fn oauth_finish(
        &mut self,
        a: &Value,
        account: &str,
        cipher: &str,
        tools: &Value,
    ) -> Result<()> {
        self.connector_owner().await?;
        let cid = a["target"].as_str().map_or_else(id, String::from);
        let gh = a["provider"] == "github";
        if run!(
            self,
            "UPDATE app.connector_attempts SET status='connected',connector_id=$3,verifier=NULL,device=NULL WHERE wid=$1 AND id=$2 AND status='exchanging' AND expires_at>$4",
            s(&a["id"]),
            &cid,
            now()
        ) != 1
        {
            return Err(error(MISSING));
        }
        if one!(self,"SELECT to_jsonb(id) FROM app.connector_effects WHERE wid=$1 AND action='revoke' AND lower(account)=lower($2) AND state='sending' LIMIT 1",account).is_some(){return Err(error("正在断开该账号，请稍后重新连接"))}
        if one!(self,"SELECT to_jsonb(id) FROM app.personal_connectors WHERE wid=$1 AND provider=$2 AND lower(account)=lower($3) AND id<>$4 LIMIT 1",s(&a["provider"]),account,&cid).is_some(){return Err(error(if gh{"此账号已连接，请在已有连接中重新授权"}else{"此邮箱已连接，请在已有连接中重新授权"}))}
        if a["target"].is_string() {
            let old = self.connector(&cid).await?;
            if old["account"]
                .as_str()
                .is_some_and(|v| !v.eq_ignore_ascii_case(account))
            {
                return Err(error(if gh {
                    "请选择原账号重新授权，其他账号请添加为新连接"
                } else {
                    "请选择原邮箱重新授权，其他邮箱请添加为新连接"
                }));
            }
            if run!(
                self,
                "UPDATE app.personal_connectors SET credential=$4,account=$5,tools_json=$6,checked_at=$7,error=NULL,version=version+1 WHERE wid=$1 AND id=$2 AND version=$3 AND provider=$8",
                &cid,
                a["target_version"].as_i64(),
                cipher,
                account,
                tools,
                now(),
                s(&a["provider"])
            ) != 1
            {
                return Err(error(STALE));
            }
        } else {
            run!(
                self,
                "INSERT INTO app.personal_connectors(wid,id,name,url,provider,account,tools_json,credential,checked_at,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$9)",
                &cid,
                if gh { "GitHub" } else { "Gmail" },
                if gh { GH } else { MAIL },
                s(&a["provider"]),
                account,
                tools,
                cipher,
                now()
            );
        }
        Ok(())
    }
    pub async fn connector_effect(&mut self, c: &Value, action: &str) -> Result<String> {
        let effect = id();
        if action == "refresh" {
            one!(self,"SELECT to_jsonb(id) FROM app.personal_connectors WHERE wid=$1 AND id=$2 AND version=$3 AND credential=$4 AND enabled FOR UPDATE",s(&c["id"]),c["version"].as_i64(),s(&c["credential"])).ok_or_else(||error(STALE))?;
        }
        run!(
            self,
            "INSERT INTO app.connector_effects(wid,id,connector_id,version,account,action,state,created_at) VALUES($1,$2,$3,$4,$5,$6,'sending',$7)",
            &effect,
            s(&c["id"]),
            c["version"].as_i64(),
            c["account"].as_str(),
            action,
            now()
        );
        Ok(effect)
    }
    pub async fn connector_complete(&mut self, effect: &str, outcome: &str) -> Result<()> {
        if run!(
            self,
            "UPDATE app.connector_effects SET state=$3 WHERE wid=$1 AND id=$2 AND state='sending'",
            effect,
            outcome
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn connector_refreshed(&mut self, c: &Value, encrypted: Option<&str>) -> Result<()> {
        if run!(
            self,
            "UPDATE app.personal_connectors SET credential=$5,version=version+CASE WHEN $5::text IS NULL THEN 1 ELSE 0 END,error=CASE WHEN $5 IS NULL THEN CASE WHEN provider='gmail' THEN 'Gmail 授权已失效，请重新连接' ELSE 'GitHub 授权已失效，请重新连接' END ELSE NULL END WHERE wid=$1 AND id=$2 AND version=$3 AND credential=$4 AND enabled",
            s(&c["id"]),
            c["version"].as_i64(),
            s(&c["credential"]),
            encrypted
        ) != 1
        {
            return Err(error(STALE));
        }
        Ok(())
    }
    pub async fn connector_checked(
        &mut self,
        c: &Value,
        account: Option<&str>,
        tools: &Value,
    ) -> Result<()> {
        if run!(
            self,
            "UPDATE app.personal_connectors SET account=coalesce(account,$4),tools_json=$5,checked_at=$6,error=NULL,version=version+1 WHERE wid=$1 AND id=$2 AND version=$3",
            s(&c["id"]),
            c["version"].as_i64(),
            account,
            tools,
            now()
        ) != 1
        {
            return Err(error("连接器已变化，请重新测试"));
        }
        Ok(())
    }
    pub async fn connector_recover(&mut self) -> Result<bool> {
        run!(
            self,
            "DELETE FROM app.connector_attempts WHERE wid=$1 AND expires_at<=$2",
            now()
        );
        run!(
            self,
            "UPDATE app.connector_effects SET state='unknown' WHERE wid=$1 AND state='sending' AND created_at<$2",
            now() - 60000
        );
        Ok(run!(
            self,
            "DELETE FROM app.personal_connector_deliveries WHERE wid=$1 AND legacy_seq IN (SELECT legacy_seq FROM app.personal_connector_deliveries WHERE wid=$1 AND delivered_at<$2 ORDER BY delivered_at LIMIT 500)",
            now() - 604800000
        ) == 500)
    }
}
