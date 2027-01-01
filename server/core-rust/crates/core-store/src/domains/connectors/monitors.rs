use super::*;
use crate::{
    Store,
    domains::routines::{WorkflowBatch, WorkflowItem},
    postgres::PgStore,
};
use core_domain::access::{WorkspaceContext, WriteFence};
use monitor::{Event, accepted};
use tokio_util::sync::CancellationToken;
pub(super) const CLEANUP:[(&str,i64);3]=[
    ("DELETE FROM app.personal_connector_deliveries WHERE wid=$1 AND ctid = ANY(ARRAY
        (SELECT ctid FROM app.personal_connector_deliveries WHERE wid=$1 AND delivered_at<$2 ORDER BY delivered_at LIMIT 500 FOR UPDATE SKIP LOCKED))",604800000),
    ("DELETE FROM app.connector_matches WHERE wid=$1 AND ctid = ANY(ARRAY
        (SELECT ctid FROM app.connector_matches WHERE wid=$1 AND seen_at<$2 ORDER BY seen_at LIMIT 500 FOR UPDATE SKIP LOCKED))",604800000),
    ("DELETE FROM app.connector_work WHERE wid=$1 AND ctid = ANY(ARRAY
        (SELECT ctid FROM app.connector_work WHERE wid=$1 AND result IS NOT NULL AND (result->>'unknown') IS DISTINCT FROM 'true'
        AND created_at<$2 ORDER BY created_at LIMIT 500 FOR UPDATE SKIP LOCKED))",3600000),
];
#[derive(Clone, Copy)]
enum Step {
    Recover,
    Expiry,
    Unknown,
    Authorization,
    Abandoned,
    Devices,
    Admit,
    AutoEvents,
    Cleanup((&'static str, i64)),
    Monitors,
}

// Rotate independent lanes. Keep the outbox recovery chain in causal
// order so an unknown exchange can still close its OAuth state this tick.
// Each step, including those in that chain, keeps its own transaction.
const LANES: &[&[Step]] = &[
    &[Step::Expiry],
    &[
        Step::Recover,
        Step::Unknown,
        Step::Authorization,
        Step::Abandoned,
    ],
    &[Step::Devices],
    &[Step::Admit],
    &[Step::AutoEvents, Step::Monitors],
];

impl PgStore {
    /// Each step gets its own transaction and batch budget.
    /// A contended first page cannot consume the next step's allowance.
    pub async fn connector_tick(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        svc: &Services<'_>,
        stop: &CancellationToken,
    ) -> Result<(WorkflowBatch, u64)> {
        if stop.is_cancelled() {
            return Ok((WorkflowBatch::Complete, 1));
        }
        let mut tx = self.write(ctx, fence).await?;
        job(&tx)?;
        // Persist the cursor before executing any maintenance. A failing
        // first step must not choose itself again on the next tick.
        let start: i64 = sqlx::query_scalar(
            "INSERT INTO app.workflow_page AS p(wid,lane,position)
             VALUES($1,'connectors.rotation','0'::jsonb)
             ON CONFLICT(wid,lane) DO UPDATE SET position=to_jsonb((p.position::bigint+1)%$2)
             RETURNING position::bigint",
        )
        .bind(ctx.wid())
        .bind((LANES.len() + CLEANUP.len()) as i64)
        .fetch_one(tx.connection())
        .await
        .map_err(db_error)?;
        tx.commit().await?;
        let start = start as usize;
        let (before, after) = LANES.split_at(start % LANES.len());
        // Each cleanup gets one turn at the front. Otherwise keep cleanup
        // after the producers so newly finalized history can be pruned.
        let mut cleanup = CLEANUP.map(Step::Cleanup);
        let first_cleanup = start.checked_sub(LANES.len());
        cleanup.rotate_left(first_cleanup.unwrap_or(start % CLEANUP.len()));
        let (early, late) = cleanup.split_at(usize::from(first_cleanup.is_some()));
        let mut order = Vec::from(early);
        for lane in after.iter().chain(before) {
            order.extend_from_slice(lane);
        }
        order.extend_from_slice(late);
        let mut steps = order.into_iter().peekable();
        if stop.is_cancelled() {
            return Ok((WorkflowBatch::Complete, 1));
        }
        tx = self.write(ctx, fence).await?;
        let mut deferred = false;
        let mut more = false;
        while let Some(step) = steps.next() {
            if stop.is_cancelled() {
                return Ok((WorkflowBatch::Complete, 1));
            }
            more |= tx.connector_step(svc, step).await?;
            if steps.peek().is_none() {
                break;
            }
            deferred |= tx.commit_workflow_step().await?;
            if stop.is_cancelled() {
                return Ok((WorkflowBatch::Complete, 1));
            }
            tx = self.write(ctx, fence).await?;
        }
        let delay = if more {
            1
        } else {
            tx.next_connector_tick().await?
        };
        if deferred {
            tx.defer_batch().await?;
        }
        Ok((tx.commit_workflow_batch(TICK).await?, delay))
    }
}

#[derive(Debug, PartialEq)]
pub enum HookAnswer {
    Reply(monitor::HookResult),
    Identify(String),
}
impl PgRead {
    pub async fn connector_monitors(&mut self, svc: &Services<'_>) -> Result<Value> {
        let session = subject(self)?;
        if !svc.port.session(self, &session.0, session.1).await? {
            return Err(CoreError::Unauthorized);
        }
        self.monitor_views().await
    }

    pub async fn state_connector_monitors(&mut self) -> Result<Value> {
        let (id, version) = subject(self)?;
        if !self.check_projection(&id, version, false).await? {
            return Err(CoreError::Unauthorized);
        }
        self.monitor_views().await
    }

    async fn monitor_views(&mut self) -> Result<Value> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(m) FROM
            (SELECT id,connector_id,bot_id,name,repos_json,ci_mode,muted_repos_json,ignore_branches_json,delivery,enabled,interval_seconds,
            secret_enc IS NOT NULL AS has_secret,last_run_at,last_error,version,created_at,legacy_seq
            FROM app.personal_connector_monitors WHERE wid=$1) m ORDER BY created_at,legacy_seq")
            .bind(self.context().wid()).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(json!({"monitors":rows.iter().map(monitor::view).collect::<Vec<_>>()}))
    }
}
impl PgWrite {
    async fn monitor_row(&mut self, id: &str) -> Result<Value> {
        sqlx::query_scalar("SELECT to_jsonb(m) FROM app.personal_connector_monitors m WHERE m.wid=$1 AND id=$2 FOR UPDATE")
 .bind(self.context().wid()).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid("监视配置不存在"))
    }
    pub async fn monitor_command(
        &mut self,
        svc: &Services<'_>,
        action: &str,
        v: &Value,
    ) -> Result<Value> {
        let session = subject(self)?;
        let wid = self.context().wid();
        let now = self.connector_now().await?;
        if !svc.port.session(self, &session.0, session.1).await? {
            return Err(CoreError::Unauthorized);
        }
        let prev = if action == "save" && (v["id"].is_null() || v["id"] == "") {
            Value::Null
        } else {
            self.monitor_row(text(&v["id"], 100)?).await?
        };
        if !prev.is_null() && prev["version"] != v["version"] {
            return Err(invalid(MONITOR_STALE));
        }
        let mid = match prev["id"].as_str() {
            Some(id) => id.to_owned(),
            None => core_domain::site::account::try_monitor_id()?,
        };
        match action {
            "delete" => {
                self.close_unknown_work(svc, &mid, Some("scan")).await?;
                self.cancel_pending_auto_events_for_monitor(&mid, now)
                    .await?;
                svc.port
                    .route(self, RouteChange::Monitor(&mid, false))
                    .await?;
                sqlx::query("DELETE FROM app.personal_connector_monitors WHERE wid=$1 AND id=$2")
                    .bind(wid)
                    .bind(&mid)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                svc.port.audit(self, "monitor.delete", &mid).await?;
            }
            "toggle" => {
                let enabled = v["enabled"]
                    .as_bool()
                    .ok_or_else(|| invalid(MONITOR_STALE))?;
                sqlx::query("UPDATE app.personal_connector_monitors SET enabled=$3,version=version+1 WHERE wid=$1 AND id=$2").bind(wid).bind(&mid).bind(i64::from(enabled)).execute(self.connection()).await.map_err(db_error)?;
                if !enabled {
                    self.cancel_pending_auto_events_for_monitor(&mid, now)
                        .await?;
                }
                svc.port
                    .route(
                        self,
                        RouteChange::Monitor(&mid, enabled && prev["secret_enc"].is_string()),
                    )
                    .await?;
                svc.port.audit(self, "monitor.toggle", &mid).await?;
            }
            "save" => {
                if prev.is_null()
                    && sqlx::query_scalar::<_, i64>(
                        "SELECT count(*) FROM app.personal_connector_monitors WHERE wid=$1",
                    )
                    .bind(wid)
                    .fetch_one(self.connection())
                    .await
                    .map_err(db_error)?
                        >= 20
                {
                    return Err(invalid("最多可建 20 个监视配置"));
                }
                let field =
                    |k: &str, old: &str| v.get(k).filter(|x| !x.is_null()).unwrap_or(&prev[old]);
                let connector = text(field("connectorId", "connector_id"), 100)?;
                if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.personal_connectors WHERE wid=$1 AND id=$2 AND enabled=1 AND provider='github')").bind(wid).bind(connector).fetch_one(self.connection()).await.map_err(db_error)?{return Err(invalid("监视必须挂在已启用的 GitHub 连接器上"))}
                let bot = text(field("botId", "bot_id"), 100)?;
                if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND owner_user_id='local-owner' AND status='active' FOR SHARE)").bind(wid).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?{return Err(invalid("投递目标助手不存在"))}
                let name = field("name", "name");
                let name = if name.is_null() {
                    "GitHub 监视"
                } else {
                    text(name, 80)?
                };
                let repos = monitor::repos(&v["repos"]);
                if repos.is_empty() {
                    return Err(invalid("请至少指定一个要监听的仓库（owner/name）"));
                }
                let muted = monitor::repos(&v["mutedRepos"]);
                let branches = monitor::branches(&v["ignoreBranches"]);
                let ci = v["ciMode"]
                    .as_str()
                    .filter(|s| matches!(*s, "mine" | "off" | "all" | "default_branch"))
                    .unwrap_or("mine");
                let mode = if v["delivery"] == "task" {
                    "task"
                } else {
                    "notify"
                };
                let interval = core_domain::domains::external_bots::clamp(
                    &v["intervalSeconds"],
                    300,
                    60,
                    3600,
                );
                let generate = v["regenerateWebhookSecret"] == true
                    || prev.is_null() && v["enableWebhook"] == true;
                let secret = if generate {
                    Some(core_domain::domains::external_bots::secret()?[..40].to_string())
                } else {
                    None
                };
                let encrypted = secret.as_ref().map(|s| svc.key.encrypt(s)).transpose()?;
                sqlx::query("INSERT INTO app.personal_connector_monitors AS m(wid,id,connector_id,bot_id,name,repos_json,ci_mode,muted_repos_json,ignore_branches_json,delivery,interval_seconds,secret_enc,created_at)
 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) ON CONFLICT(wid,id) DO UPDATE SET connector_id=$3,bot_id=$4,name=$5,repos_json=$6,ci_mode=$7,muted_repos_json=$8,ignore_branches_json=$9,delivery=$10,interval_seconds=$11,secret_enc=coalesce($12,m.secret_enc),version=m.version+1")
 .bind(wid).bind(&mid).bind(connector).bind(bot).bind(name).bind(json!(repos).to_string()).bind(ci).bind(json!(muted).to_string()).bind(json!(branches).to_string()).bind(mode).bind(interval).bind(encrypted).bind(now).execute(self.connection()).await.map_err(db_error)?;
                if !prev.is_null() {
                    // Any edit to monitor repos/filters/delivery/bot bumps version; cancel stale pending batches
                    // without modifying or cancelling already-running tasks.
                    self.cancel_pending_auto_events_for_monitor(&mid, now)
                        .await?;
                }
                let mut out = monitor::view(&self.monitor_row(&mid).await?);
                svc.port
                    .route(
                        self,
                        RouteChange::Monitor(
                            &mid,
                            out["enabled"] == true && out["webhookConfigured"] == true,
                        ),
                    )
                    .await?;
                svc.port.audit(self, "monitor.save", &mid).await?;
                if let Some(secret) = secret {
                    out["webhookSecret"] = json!(secret);
                    // The UI prepends its own origin. Keep the external mount path.
                    out["webhookPath"] = json!(webhook_endpoint(&svc.config.origin, &mid)?.path());
                }
                self.notify_on_commit(TICK);
                return Ok(out);
            }
            _ => return Err(CoreError::NotFound),
        }
        Ok(json!({"ok":true}))
    }
}

impl<M: Send> crate::postgres::PgTx<M> {
    pub async fn monitor_history(&mut self, connector: &str, mid: &str) -> Result<Vec<Value>> {
        core_domain::domains::routines::trusted(self.context())?;
        // Verify ownership and read the bounded history in the same snapshot.
        // A lookup must not take the configuration row ahead of a workflow.
        let (owner,rows):(String,Vec<Value>)=sqlx::query_as(
            "SELECT m.connector_id, ARRAY(
               SELECT jsonb_build_object('kind',d.kind,'summary',d.summary,'recordedAt',d.delivered_at)
               FROM app.personal_connector_deliveries d
               WHERE d.wid=m.wid AND d.monitor_id=m.id AND m.connector_id=$3
               ORDER BY d.delivered_at DESC,d.legacy_seq DESC LIMIT 50)
             FROM app.personal_connector_monitors m WHERE m.wid=$1 AND m.id=$2"
        ).bind(self.context().wid()).bind(mid).bind(connector)
        .fetch_optional(self.connection()).await.map_err(db_error)?
        .ok_or_else(||invalid("监视配置不存在"))?;
        if owner != connector {
            return Err(invalid("监视不属于此连接器"));
        }
        Ok(rows)
    }
}
impl PgWrite {
    async fn record_delivery(
        &mut self,
        mid: &str,
        fingerprint: &str,
        kind: &str,
        summary: &str,
        now: i64,
        expected: Option<&Value>,
    ) -> Result<bool> {
        let inserted=sqlx::query("INSERT INTO app.personal_connector_deliveries(wid,monitor_id,fingerprint,kind,summary,delivered_at)
 SELECT $1,$2,$3,$4,$5,$6 WHERE $7::text IS NULL OR EXISTS(
     SELECT FROM app.personal_connector_monitors m JOIN app.personal_connectors c
       ON (m.wid,m.connector_id)=(c.wid,c.id)
     WHERE m.wid=$1 AND m.id=$2 AND m.enabled=1 AND c.id=$7 AND c.provider='github' AND c.enabled=1
       AND c.version=$8 AND encode(sha256(convert_to(c.credential,'UTF8')),'hex')=$9 AND c.account IS NOT DISTINCT FROM $10 AND c.checked_at IS NOT DISTINCT FROM $11
 ) ON CONFLICT(wid,monitor_id,fingerprint) DO NOTHING")
 .bind(self.context().wid()).bind(mid).bind(fingerprint).bind(kind).bind(summary).bind(now)
 .bind(expected.and_then(|c|c["id"].as_str())).bind(expected.and_then(|c|c["version"].as_i64()))
 .bind(expected.map(stamp)).bind(expected.and_then(|c|c["account"].as_str()))
 .bind(expected.and_then(|c|c["checked_at"].as_i64()))
 .execute(self.connection()).await.map_err(db_error)?.rows_affected()==1;
        if !inserted && let Some(snapshot) = expected {
            self.check_monitor_connector(snapshot).await?;
        }
        Ok(inserted)
    }
    async fn deliver_monitor(
        &mut self,
        svc: &Services<'_>,
        m: &Value,
        e: Event,
        snapshot: Option<&Value>,
        now: i64,
    ) -> Result<()> {
        let hook = snapshot.is_some();
        let wid = self.context().wid();
        let mid = get(m, "id")?;
        let bot = get(m, "botId")?;
        let task = m["delivery"] == "task";
        let (summary, body) = e.content(task);
        if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND status='active' AND owner_user_id='local-owner' FOR SHARE)").bind(wid).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?{return Ok(())}
        if let Some(identity)=&e.shared&&sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.connector_matches WHERE wid=$1 AND monitor_id=$2 AND identity=$3 AND fingerprint=$4 AND paired)")
            .bind(wid).bind(mid).bind(identity).bind(&e.fingerprint).fetch_one(self.connection()).await.map_err(db_error)?{return Ok(())}
        if !self
            .record_delivery(mid, &e.fingerprint, &e.kind, &summary, now, snapshot)
            .await?
        {
            return Ok(());
        }
        if let Some(identity) = &e.shared {
            // Old hook and poll fingerprints can differ. Match each opposite-source observation
            // at most once, without merging later independent comments on the same pull request.
            let paired=sqlx::query("UPDATE app.connector_matches SET paired=true WHERE wid=$1 AND monitor_id=$2 AND identity=$3 AND fingerprint=(
 SELECT fingerprint FROM app.connector_matches WHERE wid=$1 AND monitor_id=$2 AND identity=$3 AND via_hook<>$4 AND NOT paired AND seen_at>=$5 ORDER BY seen_at LIMIT 1 FOR UPDATE)")
 .bind(wid).bind(mid).bind(identity).bind(hook).bind(now-(m["intervalSeconds"].as_i64().unwrap_or(300)+15)*1000).execute(self.connection()).await.map_err(db_error)?.rows_affected()==1;
            if paired {
                sqlx::query("INSERT INTO app.connector_matches(wid,monitor_id,identity,fingerprint,via_hook,seen_at,paired) VALUES($1,$2,$3,$4,$5,$6,true)
                ON CONFLICT(wid,monitor_id,identity,fingerprint) DO UPDATE SET seen_at=$6,paired=true").bind(wid).bind(mid).bind(identity).bind(&e.fingerprint).bind(hook).bind(now).execute(self.connection()).await.map_err(db_error)?;
                // Keep both old-format fingerprints for a rollback to the legacy sender.
                return Ok(());
            }
            sqlx::query("INSERT INTO app.connector_matches(wid,monitor_id,identity,fingerprint,via_hook,seen_at) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(wid,monitor_id,identity,fingerprint) DO UPDATE SET paired=false,seen_at=$6,via_hook=$5")
 .bind(wid).bind(mid).bind(identity).bind(&e.fingerprint).bind(hook).bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        if let Some(plan) =
            core_domain::domains::auto_events::github_monitor_policy(task, mid, bot, &e)
        {
            let connector_version: Option<i64> = if let Some(c) = snapshot {
                Some(num(c, "version")?)
            } else if let Some(cid) = m["connectorId"].as_str() {
                sqlx::query_scalar(
                    "SELECT version FROM app.personal_connectors WHERE wid=$1 AND id=$2",
                )
                .bind(wid)
                .bind(cid)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?
            } else {
                None
            };
            let source_key = format!("github-monitor:{mid}:{}", e.fingerprint);
            let title = format!("GitHub {}", e.label());
            let auto_event = core_domain::domains::auto_events::AutoEvent {
                domain: core_domain::domains::auto_events::DOMAIN_GITHUB_MONITOR.into(),
                policy: plan.policy,
                agg_key: plan.agg_key,
                bot_id: bot.to_owned(),
                monitor_id: Some(mid.to_owned()),
                monitor_version: m["version"].as_i64(),
                connector_version,
                event_id: e.fingerprint.clone(),
                event_kind: e.kind.clone(),
                title,
                summary,
                body,
                source_key,
                occurred_at: now,
                flush_now: plan.flush_now,
            };
            if let EnqueueOutcome::Buffered {
                batch_id,
                flush_now,
            } = self.enqueue_auto_event(&auto_event, now).await?
                && flush_now
            {
                let _ = self.try_flush_auto_event_batch(svc, &batch_id, now).await?;
            }
            return Ok(());
        }
        let accepted = svc
            .port
            .deliver(
                self,
                Delivery {
                    bot,
                    source: &format!("github-monitor:{mid}:{}", e.fingerprint),
                    title: &format!("GitHub {}", e.label()),
                    content: &body,
                    task,
                },
            )
            .await?;
        if let Some(task) = accepted {
            sqlx::query("UPDATE app.personal_connector_deliveries SET task_id=$4 WHERE wid=$1 AND monitor_id=$2 AND fingerprint=$3").bind(wid).bind(mid).bind(e.fingerprint).bind(task).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
}
impl<M: Send> crate::postgres::PgTx<M> {
    pub async fn known_hook(&mut self, id: &str) -> Result<bool> {
        if !matches!(self.context().principal(),Principal::Callback(s) if s==&format!("github.hook:{id}"))
        {
            return Err(CoreError::Forbidden);
        }
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.personal_connector_monitors m JOIN app.personal_connectors c ON (m.wid,m.connector_id)=(c.wid,c.id) WHERE m.wid=$1 AND m.id=$2 AND m.enabled=1 AND m.secret_enc IS NOT NULL AND c.enabled=1 AND c.provider='github' AND c.credential IS NOT NULL)")
 .bind(self.context().wid()).bind(id).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    async fn monitor_connector(&mut self, id: &str) -> Result<Value> {
        let c = self.read_connector(id, false).await?;
        if c["provider"] != "github" || c["enabled"] != 1 || !c["credential"].is_string() {
            return Err(CoreError::Conflict);
        }
        Ok(c)
    }
    // Admission is conditional on the original version. Recheck any
    // changes visible before return. Later changes are checked at execution.
    async fn check_monitor_connector(&mut self, previous: &Value) -> Result<()> {
        let current = self.monitor_connector(get(previous, "id")?).await?;
        if [
            "version",
            "credential",
            "account",
            "checked_at",
            "scan_stamp",
            "scan_refreshed",
        ]
        .iter()
        .any(|key| previous[*key] != current[*key])
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn github_hook(&mut self, svc: &Services<'_>, h: &Hook<'_>) -> Result<HookAnswer> {
        use HookAnswer::{Identify, Reply};
        let now = self.connector_now().await?;
        let mid = h.monitor;
        if !self.known_hook(mid).await? {
            return Ok(Reply(Err("unknown monitor")));
        }
        let row = self.monitor_row(mid).await?;
        let m = monitor::view(&row);
        let p = match monitor::payload(h, svc.key.decrypt(get(&row, "secret_enc")?)?.as_bytes()) {
            Ok(p) => p,
            Err(reason) => return Ok(Reply(Err(reason))),
        };
        let repo = clipped(&p["repository"]["full_name"], 250);
        if !monitor::watched(&m, &repo) {
            return Ok(Reply(Ok(accepted("repo not watched"))));
        }
        let fingerprint = format!(
            "webhook:{}",
            if h.delivery.is_empty() {
                sha(&String::from_utf8_lossy(h.raw))
            } else {
                sha(h.delivery)
            }
        );
        let kind = format!("webhook.{}", prefix(h.event, 64));
        let summary = json!({"repo":repo,"deliveryId":prefix(h.delivery,100),"hookId":h.hook,"outcome":if h.event=="ping"{"received"}else{"processed"}});
        if h.event != "ping" {
            let c = self.monitor_connector(get(&row, "connector_id")?).await?;
            let state = decode(&row, "state_json");
            let login = c["account"]
                .as_str()
                .filter(|_| !c["checked_at"].is_null())
                .or_else(|| {
                    state["accountLogin"]
                        .as_str()
                        .filter(|_| state["accountStamp"] == stamp(&c))
                })
                .unwrap_or("");
            if login.is_empty()
                && matches!(
                    (h.event, p["action"].as_str()),
                    ("issue_comment", Some("created")) | ("pull_request", Some("review_requested"))
                )
            {
                // A fresh PAT may not have been tested or scanned yet. Only
                // signed, watched events can request this bounded /user lookup.
                let prior:Option<String>=sqlx::query_scalar("SELECT id FROM app.connector_work
                    WHERE wid=$1 AND operation='identify' AND result IS NULL AND monitor_id=$2 AND target=$3 AND stamp=$4 AND version=$5 LIMIT 1")
                    .bind(self.context().wid()).bind(mid).bind(get(&c,"id")?).bind(stamp(&c)).bind(num(&c,"version")?).fetch_optional(self.connection()).await.map_err(db_error)?;
                let ticket = match prior {
                    Some(id) => id,
                    None => {
                        self.queue_connector(
                            svc,
                            work::Intent::connector("identify", &c, &json!({"monitorId":mid}))?,
                            now,
                        )
                        .await?
                    }
                };
                self.check_monitor_connector(&c).await?;
                return Ok(Identify(ticket));
            }
            let e = match monitor::webhook(&m, h, &p, &repo, login) {
                Ok(e) => e,
                Err(reason) => return Ok(Reply(Ok(accepted(reason)))),
            };
            if !self
                .record_delivery(
                    mid,
                    &fingerprint,
                    &kind,
                    &summary.to_string(),
                    now,
                    Some(&c),
                )
                .await?
            {
                return Ok(Reply(Ok(accepted(""))));
            }
            self.deliver_monitor(svc, &m, e, Some(&c), now).await?;
            self.check_monitor_connector(&c).await?;
        } else {
            self.record_delivery(mid, &fingerprint, &kind, &summary.to_string(), now, None)
                .await?;
        }
        Ok(Reply(Ok(accepted(""))))
    }
    async fn connector_step(&mut self, svc: &Services<'_>, step: Step) -> Result<bool> {
        job(self)?;
        let now = self.connector_now().await?;
        if self.batch_full() {
            return Ok(true);
        }
        match step {
            Step::Recover => {
                self.begin_item().await?;
                let result = self.recover_effects().await;
                self.finish_maintenance(result).await?;
                Ok(false)
            }
            Step::Expiry => self.prune_oauth(svc.port, now).await,
            Step::Unknown => self.close_unknown_connectors().await,
            Step::Authorization => self.fail_unknown_oauth().await,
            Step::Abandoned => self.close_abandoned_oauth(svc, now).await,
            Step::Devices => self.poll_connector_devices(svc, now).await,
            Step::Admit => self.admit_scans(svc, now).await,
            Step::AutoEvents => self.flush_due_auto_events(svc, now).await,
            Step::Cleanup((sql, age)) => {
                self.begin_item().await?;
                let removed = sqlx::query(sql)
                    .bind(self.context().wid())
                    .bind(now - age)
                    .execute(self.connection())
                    .await
                    .map_err(db_error);
                let item = self.finish_maintenance(removed).await?;
                Ok(matches!(item, WorkflowItem::Done(done) if done.rows_affected() == 500))
            }
            Step::Monitors => self.scan_due_monitors(svc, now).await,
        }
    }
    async fn scan_due_monitors(&mut self, svc: &Services<'_>, now: i64) -> Result<bool> {
        let wid = self.context().wid();
        let mut page = self.workflow_page("connectors.monitors").await?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(m) FROM app.personal_connector_monitors m JOIN app.personal_connectors c ON (c.wid,c.id)=(m.wid,m.connector_id)
 WHERE m.wid=$1 AND c.enabled=1 AND c.provider='github' AND c.credential IS NOT NULL AND m.enabled=1 AND (m.last_run_at IS NULL OR m.last_run_at+m.interval_seconds*1000<=$2)
 AND c.error IS DISTINCT FROM $5 AND (c.scan_retry_at IS NULL OR c.scan_retry_at<=$2)
 AND NOT EXISTS(SELECT FROM app.connector_work w WHERE w.wid=c.wid AND w.operation='refresh' AND w.target=c.id AND w.version=c.version AND w.result IS NULL)
 AND NOT EXISTS(SELECT FROM app.connector_work w WHERE w.wid=m.wid AND w.operation='scan' AND w.target=m.id AND w.result IS NULL)
 AND ($3::bigint IS NULL OR (coalesce(m.last_run_at,-1),m.legacy_seq)>($3,$4))
 ORDER BY m.last_run_at NULLS FIRST,m.legacy_seq LIMIT 20").bind(wid).bind(now).bind(page.after[0].as_i64()).bind(page.after[1].as_i64()).bind(GH_REFRESH_UNKNOWN).fetch_all(self.connection()).await.map_err(db_error)?;
        let full = rows.len() == 20;
        for m in rows {
            if self.batch_full() {
                break;
            }
            let mid = get(&m, "id")?;
            self.begin_item().await?;
            let result = async {
                sqlx::query(
                    "SELECT FROM app.personal_connector_monitors WHERE wid=$1 AND id=$2 FOR UPDATE",
                )
                .bind(wid)
                .bind(mid)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                self.schedule_monitor_scan(svc, &m, now).await
            }
            .await;
            let item = self.finish_workflow_item(result).await?;
            page.advance(
                json!([m["last_run_at"].as_i64().unwrap_or(-1), m["legacy_seq"]]),
                &item,
            );
            if item.failed() {
                sqlx::query("UPDATE app.personal_connector_monitors SET last_error='轮询失败',last_run_at=$3 WHERE wid=$1 AND id=$2")
                    .bind(wid).bind(mid).bind(now).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        page.finish(self, full).await
    }
    async fn schedule_monitor_scan(
        &mut self,
        svc: &Services<'_>,
        m: &Value,
        now: i64,
    ) -> Result<String> {
        let cid = get(m, "connector_id")?;
        let c = self.monitor_connector(cid).await?;
        let credentials = secret(svc, &c, now)?;
        let same = c["scan_stamp"] == stamp(&c);
        let refreshed = same && c["scan_refreshed"] == true;
        if refreshable("github", &credentials)
            && ((same && !refreshed)
                || credentials["expiresAt"]
                    .as_i64()
                    .is_none_or(|at| at <= now + 60000))
        {
            // Refresh deduplication is a read-modify-write decision. Preserve
            // its original lock and recheck every input after acquiring it.
            let locked = self.connector(cid).await?;
            if locked != c {
                return Err(CoreError::Conflict);
            }
            return self.refresh_connector(svc, &locked, now).await;
        }
        let data = json!({"monitor":monitor::view(m),"state":decode(m,"state_json"),"connector":c["id"],"version":c["version"],"refreshed":refreshed,"scanStamp":c["scan_stamp"],"scanRefreshed":c["scan_refreshed"]});
        let ticket = self
            .queue_connector(
                svc,
                work::Intent {
                    op: "scan",
                    target: get(m, "id")?,
                    version: num(m, "version")?,
                    stamp: stamp(&c),
                    provider: "github",
                    args: &data,
                },
                now,
            )
            .await?;
        self.check_monitor_connector(&c).await?;
        Ok(ticket)
    }
    /// Recover a committed observation even when its sender lost the COMMIT
    /// reply. Recheck the monitor and credential before admitting any task.
    async fn admit_scans(&mut self, svc: &Services<'_>, now: i64) -> Result<bool> {
        let wid = self.context().wid();
        if self.batch_full() {
            return Ok(true);
        }
        let mut page = self.workflow_page("connectors.admit").await?;
        let rows: Vec<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(w) FROM app.connector_work w
            WHERE wid=$1 AND pending_scan IS NOT NULL AND ($2::bigint IS NULL OR (created_at,id)>($2,$3)) ORDER BY created_at,id LIMIT 4",
        )
        .bind(wid).bind(page.after[0].as_i64()).bind(page.after[1].as_str())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let more = rows.len() == 4;
        for r in rows {
            if self.batch_full() {
                break;
            }
            self.begin_item().await?;
            let applied = async {
                sqlx::query("SELECT FROM app.connector_work WHERE wid=$1 AND id=$2 FOR UPDATE")
                    .bind(wid)
                    .bind(get(&r, "id")?)
                    .fetch_one(self.connection())
                    .await
                    .map_err(db_error)?;
                if !self.valid_work(svc, None, &r, now, true).await? {
                    return Ok(json!({"error":CHANGED}));
                }
                let data: Value = serde_json::from_str(&svc.key.decrypt(get(&r, "material")?)?)
                    .map_err(|_| CoreError::Internal)?;
                let scan = serde_json::from_str(&svc.key.decrypt(get(&r, "pending_scan")?)?)
                    .map_err(|_| CoreError::Internal)?;
                self.apply_scan(svc, &data["monitor"], scan, get(&r, "stamp")?, now)
                    .await?;
                sqlx::query(
                    "UPDATE app.personal_connectors SET scan_stamp=NULL,scan_refreshed=false
                    WHERE wid=$1 AND id=$2 AND scan_stamp=$3 AND scan_refreshed",
                )
                .bind(wid)
                .bind(get(&data, "connector")?)
                .bind(get(&r, "stamp")?)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                Ok(json!({"ok":true}))
            }
            .await;
            let item = self.finish_workflow_item(applied).await?;
            page.advance(json!([r["created_at"], r["id"]]), &item);
            let result = match item {
                WorkflowItem::Deferred => continue,
                WorkflowItem::Done(answer) => answer,
                WorkflowItem::Failed => {
                    sqlx::query("UPDATE app.personal_connector_monitors SET last_error='轮询失败',last_run_at=$3
                        WHERE wid=$1 AND id=$2 AND version=$4").bind(wid).bind(get(&r,"target")?)
                        .bind(now).bind(num(&r,"version")?).execute(self.connection()).await.map_err(db_error)?;
                    json!({"error":"轮询失败"})
                }
            };
            sqlx::query("UPDATE app.connector_work SET result=$3,material=NULL,pending_scan=NULL WHERE wid=$1 AND id=$2")
                .bind(wid).bind(get(&r,"id")?).bind(result).execute(self.connection()).await.map_err(db_error)?;
            self.notify_on_commit("connector.result");
        }
        page.finish(self, more).await
    }
    async fn apply_scan(
        &mut self,
        svc: &Services<'_>,
        m: &Value,
        mut scan: monitor::Scan,
        credential_stamp: &str,
        now: i64,
    ) -> Result<()> {
        let wid = self.context().wid();
        let mid = get(m, "id")?;
        for fingerprint in scan.clear {
            sqlx::query("DELETE FROM app.connector_matches WHERE wid=$1 AND monitor_id=$2 AND fingerprint=$3").bind(wid).bind(mid).bind(&fingerprint).execute(self.connection()).await.map_err(db_error)?;
            sqlx::query("DELETE FROM app.personal_connector_deliveries WHERE wid=$1 AND monitor_id=$2 AND fingerprint=$3").bind(wid).bind(mid).bind(fingerprint).execute(self.connection()).await.map_err(db_error)?;
        }
        for event in scan.events {
            self.deliver_monitor(svc, m, event, None, now).await?
        }
        scan.state["accountLogin"] = json!(scan.login);
        scan.state["accountStamp"] = json!(credential_stamp);
        sqlx::query("UPDATE app.personal_connector_monitors SET last_error=NULL,state_json=$3,last_run_at=$5 WHERE wid=$1 AND id=$2 AND version=$4").bind(wid).bind(mid).bind(scan.state.to_string()).bind(num(m,"version")?).bind(now).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
