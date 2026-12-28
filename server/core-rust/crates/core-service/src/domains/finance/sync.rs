use super::*;

/// Retry only a safe refresh. The regular public/private report feeds
/// remain independent. A foreground action or a new lease can resume it.
#[derive(Default)]
pub struct Renewal {
    lease_hash: String,
    failures: u8,
    next: Option<Instant>,
}
impl Renewal {
    fn due(&self, key: &str) -> bool {
        key != self.lease_hash
            || self.failures == 0
            || self.next.is_some_and(|t| Instant::now() >= t)
    }
    fn defer(&mut self, key: String) {
        if self.lease_hash != key {
            self.failures = 0;
        }
        self.lease_hash = key;
        self.failures = self.failures.saturating_add(1);
        self.next = (self.failures < 6)
            .then(|| Instant::now() + Duration::from_secs(30 << (self.failures - 1)));
    }
}

impl Finance {
    pub(super) async fn verify_binding(&self, b: &Value) -> Result<()> {
        let lease = self.key.decrypt(s(&b["lease"]))?;
        let key = hash(&canonical(&json!([scope(b), b["grant_id"], hash(&lease)])));
        self.verification
            .join(key, async || {
                let result = self
                    .stock
                    .request(
                        "delegations/verify",
                        Some(json!({})),
                        Auth::Delegation(&lease),
                        None,
                    )
                    .await?;
                self.stock.check(&result, s(&b["issuer"]), Some(b))
            })
            .await
    }
}
impl Work<'_> {
    pub(super) async fn binding(&self) -> Result<Value> {
        self.db
            .read(self.ctx)
            .await?
            .finance_binding(&self.api.stock.instance)
            .await?
            .ok_or(error(401, "Stock 历史未绑定"))
    }
    pub(super) async fn live(&self) -> Result<Value> {
        let previous = self.binding().await?;
        if previous["expires_at"].as_i64().unwrap_or(0) > now() + 5000 {
            return Ok(previous);
        }
        let mut guard = self.api.renewal.lock().await;
        let row = self.binding().await?;
        if previous["grant_id"] != row["grant_id"] {
            return Err(error(409, "金融授权已变化，请刷新"));
        }
        if row["expires_at"].as_i64().unwrap_or(0) > now() + 5000 {
            return Ok(row);
        }
        let key = hash(s(&row["lease"]));
        if self.ctx.session().is_none() && !guard.due(&key) {
            return Err(error(503, "自动续期已暂缓，请稍后重试或手动检查连接器"));
        }
        // Cancellation can drop the refresh future after its HTTP write.
        // Preserve the existing refresh backoff in that case. It is independent
        // of the still-unsent tools/call and never makes its result known.
        struct Refresh<'a>(&'a mut Renewal, Option<String>);
        impl Drop for Refresh<'_> {
            fn drop(&mut self) {
                if let Some(key) = self.1.take() {
                    self.0.defer(key);
                }
            }
        }
        let mut refresh = Refresh(&mut guard, Some(key));
        let result = self.renew(&row).await;
        if result.is_ok() {
            refresh.1 = None;
            *refresh.0 = Renewal::default();
        }
        result
    }
    async fn renew(&self, row: &Value) -> Result<Value> {
        let refresh = self.api.key.decrypt(
            row["renewal"]
                .as_str()
                .ok_or(error(401, "请在 Stock 重新连接金融助手"))?,
        )?;
        // Refresh is repeatable. Serialize only renewals of this binding
        // and compare the old lease/version again when installing the result.
        let v = self
            .api
            .stock
            .request(
                "delegations/renew",
                Some(json!({"delegationId":row["grant_id"],"refreshToken":refresh.as_str()})),
                Auth::Service,
                None,
            )
            .await?;
        self.api.stock.check(&v, s(&row["issuer"]), Some(row))?;
        let lease = self.api.key.encrypt(field(&v["delegationToken"], 1024)?)?;
        self.db
            .register_result(
                self.ctx,
                self.fence,
                &RenewedLease {
                    binding: row,
                    lease: &lease,
                    expires: number(&v["expiresAt"]).ok_or(CoreError::Invalid)?,
                },
            )
            .await?;
        let result = self.binding().await?;
        if result["lease"] != lease {
            return Err(error(409, "金融授权已变化，请刷新"));
        }
        Ok(result)
    }
    async fn page(
        &self,
        session: &str,
        b: &Value,
        h: &History<'_>,
        after: i64,
        version: i64,
    ) -> Result<bool> {
        let lease = self.api.key.decrypt(s(&b["lease"]))?;
        let v = self
            .api
            .stock
            .request(
                &format!("history?after={after}&limit=100"),
                None,
                Auth::Delegation(&lease),
                Some("private"),
            )
            .await?;
        self.recheck(b, Some(session)).await?;
        self.api.verify_binding(b).await?;
        let page = if version == 1 && after > 0 && v["cursorVersion"] == 2 {
            HistoryPage {
                version: 2,
                next: 0,
                more: true,
                tombstones: false,
                messages: vec![],
            }
        } else {
            HistoryPage::parse(&v, after, version)?
        };
        let mut tx = self.write().await?;
        let more = tx.finance_import(h, b, after, &page).await?;
        tx.commit().await?;
        Ok(more)
    }
    pub(super) async fn sync(&self, session: &str, pages: usize) -> Result<(Value, String, bool)> {
        let row = self.live().await?;
        self.recheck(&row, Some(session)).await?;
        let bot = self
            .db
            .read(self.ctx)
            .await?
            .finance_bot()
            .await?
            .ok_or(error(404, "金融助手尚未连接"))?;
        let key = scope(&row);
        let grant = &row["grant_id"];
        let more = if pages == 0 {
            self.api.verify_binding(&row).await?;
            false
        } else {
            self.api
                .history
                .join(hash(&canonical(&json!([key, grant, bot]))), async || {
                    let h = self.history(&bot, &key);
                    for _ in 0..pages {
                        let current = self.live().await?;
                        if scope(&current) != key || current["grant_id"] != *grant {
                            return Err(error(409, "金融授权已变化，请刷新"));
                        }
                        self.recheck(&current, Some(session)).await?;
                        let saved = self.db.read(self.ctx).await?.finance_progress(&key).await?;
                        let after = number(&saved["cursor"]).unwrap_or(0);
                        let version = number(&saved["cursor_version"]).unwrap_or(1);
                        match self.page(session, &current, &h, after, version).await {
                            Ok(true) => (),
                            Ok(false) => return Ok(false),
                            Err(e) => {
                                let reason = if matches!(e, CoreError::Identity { status: 502, .. })
                                {
                                    "invalid_source"
                                } else {
                                    "source_unavailable"
                                };
                                let mut tx = self.write().await?;
                                tx.finance_failure(&key, after, reason).await?;
                                tx.commit().await?;
                                return Err(e);
                            }
                        }
                    }
                    Ok(true)
                })
                .await?
        };
        let current = self.binding().await?;
        if scope(&current) != key
            || current["grant_id"] != *grant
            || self.db.read(self.ctx).await?.finance_bot().await?.as_ref() != Some(&bot)
        {
            return Err(error(409, "金融授权已变化，请刷新"));
        }
        self.recheck(&current, Some(session)).await?;
        Ok((current, bot, more))
    }
    pub(super) async fn feed(&self, feed: Feed) -> Result<()> {
        let stock = &self.api.stock;
        let Some(after) = self
            .db
            .read(self.ctx)
            .await?
            .finance_cursor(&stock.instance, feed)
            .await?
        else {
            return Ok(());
        };
        let (row, auth) = if feed == Feed::Public {
            (self.binding().await?, "renewal")
        } else {
            (self.live().await?, "lease")
        };
        self.recheck(&row, None).await?;
        let secret = self.api.key.decrypt(
            row[auth]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(error(401, "请在 Stock 重新连接金融助手"))?,
        )?;
        let data = stock
            .request(
                &format!("{}?after={after}", feed.path()),
                None,
                if feed == Feed::Public {
                    Auth::Subscription(&secret)
                } else {
                    Auth::Delegation(&secret)
                },
                None,
            )
            .await?;
        self.recheck(&row, None).await?;
        self.db
            .register_result(
                self.ctx,
                self.fence,
                &ReportBatch {
                    binding: &row,
                    feed,
                    after,
                    data: &data,
                    reports: self.api.reports.as_ref(),
                },
            )
            .await
    }
}
pub(super) async fn reports(run: jobs::Run) -> Result<Option<Instant>> {
    let w = Work::new(&run.state, &run.context, &run.fence)?;
    loop {
        let mut tx = w.write().await?;
        let more = tx.finance_recover(false).await?;
        tx.commit().await?;
        if !more {
            break;
        }
    }
    if !matches!(run.phase, jobs::Phase::Recover) {
        // An unavailable managed channel must not pause the report feeds.
        let _ = recovery::check(&w).await;
    }
    if !matches!(run.phase, jobs::Phase::Recover)
        && w.db
            .read(w.ctx)
            .await?
            .finance_binding(&w.api.stock.instance)
            .await?
            .is_some()
    {
        let public = w.feed(Feed::Public).await;
        let private = w.feed(Feed::Private).await;
        let mut status = json!({"checkedAt":now()});
        if let Err(e) = public.and(private) {
            status["error"] = json!(match &e {
                CoreError::Identity { message, .. } => message.as_ref(),
                _ => "报告状态等待恢复",
            })
        }
        *w.api.report_status.write().await = status
    }
    Ok(None)
}
pub(super) async fn history(run: jobs::Run) -> Result<Option<Instant>> {
    let w = Work::new(&run.state, &run.context, &run.fence)?;
    if !matches!(run.phase, jobs::Phase::Recover)
        && let Ok(row) = w.binding().await
    {
        let ids =
            w.db.read(w.ctx)
                .await?
                .finance_sessions(&w.api.stock.instance, "")
                .await?;
        for id in &ids {
            let id = s(id);
            // Retire only definitive session rejection from G. Stock
            // failures or a disconnected gateway are not session evidence.
            match w
                .api
                .identity
                .active(w.ctx.wid(), Some(id), s(&row["issuer"]), s(&row["subject"]))
                .await
            {
                Err(CoreError::Unauthorized | CoreError::Identity { status: 401, .. }) => {
                    let mut tx = w.write().await?;
                    tx.finance_retire_history_session(id).await?;
                    tx.commit().await?;
                    continue;
                }
                Err(_) => return Ok(Some(Instant::now() + Duration::from_secs(30))),
                Ok(()) => {
                    let delay = if matches!(w.sync(id, 20).await, Ok((_, _, true))) {
                        500
                    } else {
                        30000
                    };
                    return Ok(Some(Instant::now() + Duration::from_millis(delay)));
                }
            }
        }
        if ids.len() == 32 {
            return Ok(Some(Instant::now() + Duration::from_secs(2)));
        }
    }
    Ok(Some(Instant::now() + Duration::from_secs(30)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn renewals_back_off_then_stop_for_the_same_lease() {
        let mut state = Renewal::default();
        for delay in [30, 60, 120, 240, 480] {
            assert!(state.due("old"));
            state.defer("old".into());
            tokio::time::advance(Duration::from_secs(delay - 1)).await;
            assert!(!state.due("old"));
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        state.defer("old".into());
        tokio::time::advance(Duration::from_secs(86400)).await;
        assert!(!state.due("old"));
        assert!(state.due("new"));
    }
}
