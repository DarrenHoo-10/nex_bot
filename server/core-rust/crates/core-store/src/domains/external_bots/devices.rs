use super::*;

impl<M: Send> PgTx<M> {
    async fn wake_rows(&mut self, device: Option<&str>) -> Result<Vec<(String, DeviceWakeInfo)>> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('device',d.id,'bot',e.bot_id,'name',b.name,'platform',e.platform,
          'wakeable',coalesce(e.wake_url<>'',false) AND e.wake_status='active','error',nullif(e.wake_error,''),
          'state',CASE WHEN coalesce((h.state->>'release')::boolean,false)=false AND (h.state->'pending'->>'startedAt')::bigint > floor(extract(epoch FROM clock_timestamp())*1000)-25000
                    THEN 'waking' WHEN e.wake_status='failed' THEN 'failed' ELSE 'idle' END)
          FROM app.external_bots e JOIN app.bots b ON (b.wid,b.id)=(e.wid,e.bot_id)
          JOIN app.devices d ON (d.wid,d.id,d.owner_user_id)=(e.wid,e.linked_device_id,e.owner_user_id)
          LEFT JOIN app.external_holds h ON (h.wid,h.device_id,h.bot_id)=(e.wid,d.id,e.bot_id)
          WHERE e.wid=$1 AND b.status='active' AND d.status='bound' AND b.owner_user_id='local-owner'
          AND ($2::text IS NULL OR d.id=$2) ORDER BY d.id")
          .bind(self.context().wid()).bind(device).fetch_all(self.connection()).await.map_err(db_error)?;
        rows.iter()
            .map(|r| {
                Ok((
                    get(r, "device")?.into(),
                    DeviceWakeInfo {
                        wakeable: r["wakeable"] == true,
                        wake_error: r["error"].as_str().map(str::to_owned),
                        wake_state: match get(r, "state")? {
                            "waking" => "waking",
                            "failed" => "failed",
                            _ => "idle",
                        },
                        external_bot_id: get(r, "bot")?.into(),
                        external_bot_platform: get(r, "platform")?.into(),
                        external_bot_name: get(r, "name")?.into(),
                    },
                ))
            })
            .collect()
    }
    pub async fn external_device_wake_info(
        &mut self,
        device: &str,
    ) -> Result<Option<DeviceWakeInfo>> {
        trusted(self.context())?;
        self.device_wake_info(device).await
    }
    pub(super) async fn device_wake_info(
        &mut self,
        device: &str,
    ) -> Result<Option<DeviceWakeInfo>> {
        Ok(self
            .wake_rows(Some(device))
            .await?
            .pop()
            .map(|(_, info)| info))
    }
    pub async fn external_wakeable_devices(&mut self) -> Result<Vec<String>> {
        trusted(self.context())?;
        Ok(self
            .wake_rows(None)
            .await?
            .into_iter()
            .filter(|(_, i)| i.wakeable)
            .map(|(device, _)| device)
            .collect())
    }
}
impl PgWrite {
    /// D04 calls in the device revocation transaction, after lock_workflow.
    pub async fn external_forget_device(&mut self, device: &str) -> Result<()> {
        trusted(self.context())?;
        let now = self.ext_lock().await?;
        let wid = self.context().wid();
        sqlx::query("UPDATE app.external_bots SET linked_device_id=NULL,updated_at=$3 WHERE wid=$1 AND linked_device_id=$2").bind(wid).bind(device).bind(now).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("DELETE FROM app.external_holds WHERE wid=$1 AND device_id=$2")
            .bind(wid)
            .bind(device)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.notify_on_commit(SIGNAL);
        Ok(())
    }
    /// D06 lifecycle hook. Does not recursively invoke the lifecycle adapter.
    pub async fn remove_external(&mut self, port: &Port, bot: &str) -> Result<bool> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        let wid = self.context().wid();
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.external_bots WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(wid)
        .bind(bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?
        {
            return Ok(false);
        }
        // All deletion paths (including D06) release the organizer in the
        // same transaction as credential revocation.
        self.organizer_release(bot).await?;
        port.directory(self, Directory::Revoke(bot)).await?;
        sqlx::query("UPDATE app.external_bot_pairing_codes SET status='expired',expires_at=0 WHERE wid=$1 AND rebind_bot_id=$2 AND status='pending'").bind(wid).bind(bot).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("DELETE FROM app.external_bots WHERE wid=$1 AND bot_id=$2")
            .bind(wid)
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.notify_on_commit(SIGNAL);
        Ok(true)
    }
}
impl<M: Send> PgTx<M> {
    /// Recheck identity during the online wait, without updating last_seen_at.
    pub async fn external_wait_state(
        &mut self,
        device: &str,
        auth: Option<&str>,
    ) -> Result<(bool, bool)> {
        if let Some(hash) = auth {
            self.verify_external(hash, false, true).await?;
        } else {
            owner(self, "无权唤醒设备")?;
        }
        let info = self.device_wake_info(device).await?;
        let released=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.external_holds WHERE wid=$1 AND device_id=$2 AND state->>'release'='true')").bind(self.context().wid()).bind(device).fetch_one(self.connection()).await.map_err(db_error)?;
        Ok((info.is_some_and(|i| i.wakeable), released))
    }
}
