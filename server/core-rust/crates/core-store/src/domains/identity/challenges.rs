use super::*;
use core_wire::domains::identity::Challenge;

pub struct PendingLogin {
    pub id: String,
    pub step: String,
    pub kind: String,
    pub binding: String,
    pub state: Option<String>,
    pub expires: i64,
    pub secret: Challenge,
    pub attempts: i64,
    pub version: i64,
}
impl<M: Send> PgTx<M> {
    pub async fn pending_login(
        &mut self,
        id: Option<&str>,
        state: Option<&str>,
        vault: &Vault,
        poll_binding: Option<&str>,
    ) -> Result<PendingLogin> {
        let sql = "SELECT t.id,t.client_binding_hash,t.state_hash,t.nonce_hash,t.expires_at,t.attempts,t.version,t.challenge_json,k.ciphertext,t.status
                   FROM control.login_transactions t
                   LEFT JOIN control.identity_secrets k ON k.wid=t.wid AND k.id=t.secret_ref
                   WHERE t.wid=$1 AND (t.id=$2 OR (t.state_hash=$3 AND t.protocol='oidc')) AND t.provider_id='1'";
        let (id, binding, state, nonce, expires, attempts, version, step, cipher, status) =
            sqlx::query_as::<
                _,
                (
                    String,
                    String,
                    Option<String>,
                    String,
                    i64,
                    i64,
                    i64,
                    Option<String>,
                    Option<String>,
                    String,
                ),
            >(sql)
            .bind(self.context().wid())
            .bind(id)
            .bind(state)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or_else(invalid_challenge)?;
        let step: Value = step
            .as_deref()
            .and_then(|v| serde_json::from_str(v).ok())
            .unwrap_or(Value::Null);
        if let Some(b) = poll_binding {
            if binding != b || state.is_none() {
                return Err(invalid_challenge());
            }
            match status.as_str() {
                "consumed" => return Err(error(401, "登录事务已使用，请重新登录")),
                "expired" => return Err(error(410, "登录已过期，请重新登录")),
                "pending" if expires <= now() => return Err(error(410, "登录已过期，请重新登录")),
                "pending" => {}
                _ => {
                    if let Some(msg) = step["errorMessage"].as_str().filter(|s| !s.is_empty()) {
                        let code = step["errorStatus"]
                            .as_u64()
                            .filter(|s| matches!(s, 400 | 401 | 403 | 409 | 410))
                            .unwrap_or(401);
                        return Err(CoreError::Identity {
                            status: code as u16,
                            message: msg.to_owned().into(),
                            code: None,
                        });
                    }
                    return Err(error(401, "登录未完成，请重试"));
                }
            }
        }
        if status != "pending" || expires <= now() {
            return Err(invalid_challenge());
        }
        let secret: Challenge =
            vault.open(&cipher.ok_or(error(401, "登录事务已失效，请重新登录"))?)?;
        if hash(&secret.nonce) != nonce
            || !matches!(secret.purpose.as_str(), "login" | "link")
            || self.provider().await?.version != secret.version
        {
            return Err(error(409, "用户中心配置已变化，请重新登录"));
        }
        Ok(PendingLogin {
            id,
            binding,
            state,
            expires,
            attempts,
            version,
            secret,
            step: step["stepId"]
                .as_str()
                .ok_or_else(invalid_challenge)?
                .into(),
            kind: step["type"].as_str().ok_or_else(invalid_challenge)?.into(),
        })
    }
}
impl PgWrite {
    pub async fn open_login(
        &mut self,
        p: &PendingLogin,
        vault: &Vault,
        bucket: &str,
    ) -> Result<()> {
        // Bound challenges even across restarts. Lock only the public provider,
        // never hold it across SMS or identity provider I/O.
        let scope = self.context().wid();
        sqlx::query("SELECT id FROM control.identity_provider WHERE wid=$1 AND id=1 FOR UPDATE")
            .bind(scope)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "SELECT count(*),count(*) FILTER(WHERE challenge_json::jsonb->>'bucket'=$3) FROM control.login_transactions
                   WHERE wid=$1 AND status='pending' AND expires_at>$2";
        let (total, client): (i64, i64) = sqlx::query_as(sql)
            .bind(scope)
            .bind(now())
            .bind(bucket)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        if total >= 1000 {
            return Err(error(429, "登录事务过多，请稍后重试"));
        }
        if client >= 10 {
            return Err(error(429, "当前登录请求过多，请稍后重试"));
        }
        let w = self.context().wid();
        let reference = format!("identity-login:{}", p.id);
        sqlx::query("INSERT INTO control.identity_secrets VALUES($1,$2,$3)")
            .bind(w)
            .bind(&reference)
            .bind(vault.seal(&p.secret)?)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "INSERT INTO control.login_transactions(wid,id,provider_id,protocol,client_binding_hash,nonce_hash,status,state_hash,secret_ref,challenge_json,created_at,expires_at)
                   VALUES($1,$2,'1',$3,$4,$5,'pending',$6,$7,$8,$9,$10)";
        sqlx::query(sql)
            .bind(w)
            .bind(&p.id)
            .bind(if p.state.is_some() {
                "oidc"
            } else {
                "native-v1"
            })
            .bind(&p.binding)
            .bind(hash(&p.secret.nonce))
            .bind(&p.state)
            .bind(reference)
            .bind(serde_json::json!({"type":p.kind,"stepId":p.step,"bucket":bucket}).to_string())
            .bind(now())
            .bind(p.expires)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn claim_login(&mut self, p: &PendingLogin, max: i64) -> Result<()> {
        let sql = "UPDATE control.login_transactions SET attempts=attempts+1,version=version+1
                   WHERE wid=$1 AND id=$2 AND version=$3 AND attempts<$4 AND expires_at>$5 AND status='pending'";
        let count = sqlx::query(sql)
            .bind(self.context().wid())
            .bind(&p.id)
            .bind(p.version)
            .bind(max)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if count == 0 {
            return Err(error(401, "登录事务已使用，请重新登录"));
        }
        Ok(())
    }
    pub async fn hold_login(&mut self, p: &PendingLogin, vault: &Vault) -> Result<()> {
        let sql = "UPDATE control.identity_secrets k SET ciphertext=$3 FROM control.login_transactions t
                   WHERE t.wid=$1 AND k.wid=t.wid AND t.secret_ref=k.id AND t.id=$2 AND t.status='pending' AND t.expires_at>$4 AND t.attempts=1 AND t.version=$5";
        let n = sqlx::query(sql)
            .bind(self.context().wid())
            .bind(&p.id)
            .bind(vault.seal(&p.secret)?)
            .bind(now())
            .bind(p.version + 1)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(invalid_challenge());
        }
        Ok(())
    }
    pub async fn close_login(&mut self, id: &str) -> Result<()> {
        let w = self.context().wid();
        let sql = "UPDATE control.login_transactions SET status='denied',secret_ref=NULL,version=version+1
                   WHERE wid=$1 AND id=$2 AND status='pending' AND expires_at>$3";
        let n = sqlx::query(sql)
            .bind(w)
            .bind(id)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(error(401, "登录事务已使用，请重新登录"));
        }
        sqlx::query("DELETE FROM control.identity_secrets WHERE wid=$1 AND id=$2")
            .bind(w)
            .bind(format!("identity-login:{id}"))
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn terminal_login(&mut self, id: &str, status: u16, message: &str) -> Result<()> {
        sqlx::query("UPDATE control.login_transactions SET challenge_json=(coalesce(challenge_json,'{}')::jsonb || $3::jsonb)::text WHERE wid=$1 AND id=$2 AND status='denied'")
            .bind(self.context().wid()).bind(id).bind(serde_json::json!({"errorStatus":status,"errorMessage":message}))
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn consume_login(&mut self, id: &str) -> Result<()> {
        let sql = "UPDATE control.login_transactions SET status='consumed',consumed_at=$3
                   WHERE wid=$1 AND id=$2 AND status='denied' AND expires_at>$3";
        let n = sqlx::query(sql)
            .bind(self.context().wid())
            .bind(id)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(invalid_challenge());
        }
        Ok(())
    }
    pub async fn maintain_identity(&mut self, recover: bool) -> Result<Option<(String, String)>> {
        let w = self.context().wid();
        let at = now();
        // Never retry a side effect left in 'sending' by a dead process.
        let sql = "UPDATE control.identity_effect SET state='unknown'
                   WHERE wid=$1 AND state='sending' AND ($2 OR updated_at<$3)";
        sqlx::query(sql)
            .bind(w)
            .bind(recover)
            .bind(at - 120_000)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("DELETE FROM control.identity_nonce WHERE wid=$1 AND deadline<$2")
            .bind(w)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "DELETE FROM control.login_transactions
                   WHERE wid=$1 AND status<>'pending' AND expires_at<$2";
        sqlx::query(sql)
            .bind(w)
            .bind(at - 86_400_000)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "UPDATE control.login_transactions SET status='expired',secret_ref=NULL
                   WHERE wid=$1 AND status='pending' AND expires_at<=$2
                   RETURNING id";
        let expired: Vec<String> = sqlx::query_scalar(sql)
            .bind(w)
            .bind(at)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        for id in expired {
            self.queue_identity("expire_login", &id).await?;
        }
        let sql = "INSERT INTO control.identity_effect SELECT wid,'logout:'||session_id,'logout',session_id,'ready',$2 FROM control.identity_revocations
                   WHERE wid=$1 AND next_attempt_at<=$2
                   ON CONFLICT DO NOTHING";
        sqlx::query(sql)
            .bind(w)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "SELECT id,ref FROM control.identity_effect
                   WHERE wid=$1 AND kind IN ('expire_login','logout') AND state='ready'
                   ORDER BY updated_at LIMIT 1
                   FOR UPDATE SKIP LOCKED";
        let row = sqlx::query_as::<_, (String, String)>(sql)
            .bind(w)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        let Some((id, r)) = row else { return Ok(None) };
        let reference = if id.starts_with("logout:") {
            let sql = "SELECT secret_ref FROM control.identity_revocations
                       WHERE wid=$1 AND session_id=$2";
            sqlx::query_scalar(sql)
                .bind(w)
                .bind(&r)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?
        } else {
            format!("identity-login:{r}")
        };
        let cipher: String = sqlx::query_scalar(
            "SELECT ciphertext FROM control.identity_secrets WHERE wid=$1 AND id=$2",
        )
        .bind(w)
        .bind(reference)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let sql = "UPDATE control.identity_effect SET state='sending',updated_at=$3
                   WHERE wid=$1 AND id=$2";
        sqlx::query(sql)
            .bind(w)
            .bind(&id)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(Some((id, cipher)))
    }
    pub async fn finish_revoke(&mut self, id: &str) -> Result<()> {
        self.finish_identity_effect(id, "done").await?;
        let w = self.context().wid();
        let reference = if let Some(s) = id.strip_prefix("logout:") {
            let sql = "DELETE FROM control.identity_revocations
                       WHERE wid=$1 AND session_id=$2
                       RETURNING secret_ref";
            sqlx::query_scalar(sql)
                .bind(w)
                .bind(s)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?
        } else {
            format!(
                "identity-login:{}",
                id.strip_prefix("expire_login:").ok_or(CoreError::Invalid)?
            )
        };
        sqlx::query("DELETE FROM control.identity_secrets WHERE wid=$1 AND id=$2")
            .bind(w)
            .bind(reference)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}
