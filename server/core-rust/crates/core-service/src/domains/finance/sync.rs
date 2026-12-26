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
        let result = self.renew(&row).await;
        if result.is_err() {
            guard.defer(key)
        } else {
            *guard = Renewal::default()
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
        let mut tx = self.write().await?;
        tx.finance_current(row).await?;
        tx.finance_renew(
            row,
            &lease,
            number(&v["expiresAt"]).ok_or(CoreError::Invalid)?,
        )
        .await?;
        tx.commit().await?;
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
        let _lock = self.api.history.lock().await;
        let row = self.live().await?;
        self.recheck(&row, Some(session)).await?;
        self.api.verify_binding(&row).await?;
        let bot = self
            .api
            .connected(self.db, self.ctx)
            .await?
            .ok_or(error(404, "金融助手尚未连接"))?;
        let key = scope(&row);
        let h = self.history(&bot, &key);
        let mut more = false;
        for _ in 0..pages {
            let saved = self.db.read(self.ctx).await?.finance_progress(&key).await?;
            let after = number(&saved["cursor"]).unwrap_or(0);
            let version = number(&saved["cursor_version"]).unwrap_or(1);
            match self.page(session, &row, &h, after, version).await {
                Ok(next) => {
                    more = next;
                    if !more {
                        break;
                    }
                }
                Err(e) => {
                    let reason = if matches!(e, CoreError::Identity { status: 502, .. }) {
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
        self.recheck(&row, Some(session)).await?;
        Ok((row, bot, more))
    }
    async fn feed(&self, feed: Feed) -> Result<()> {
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
        let secret = self.api.key.decrypt(s(&row[auth]))?;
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
        let mut tx = self.write().await?;
        tx.finance_reports(&row, feed, after, &data, self.api.reports.as_ref())
            .await?;
        tx.commit().await?;
        Ok(())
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
    let mut after = String::new();
    if !matches!(run.phase, jobs::Phase::Recover) {
        loop {
            let ids =
                w.db.read(w.ctx)
                    .await?
                    .finance_sessions(&w.api.stock.instance, &after)
                    .await?;
            for v in &ids {
                after = s(v).into();
                match w.sync(&after, 20).await {
                    Ok((_, _, more)) => {
                        return Ok(Some(
                            Instant::now() + Duration::from_millis(if more { 500 } else { 30000 }),
                        ));
                    }
                    Err(
                        CoreError::Unauthorized
                        | CoreError::Identity {
                            status: 401 | 403, ..
                        },
                    ) => continue,
                    Err(_) => return Ok(Some(Instant::now() + Duration::from_secs(30))),
                }
            }
            if ids.len() < 32 {
                break;
            }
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
