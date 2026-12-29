use super::*;
use crate::{
    domains::devices::Gateway,
    http::{AppState, jobs},
};
use core_domain::{
    access::WriteFence,
    domains::{
        connectors::Runtime,
        devices::{Identity, Login, ReceiptReview, Resolution},
    },
};
use core_store::postgres::{PgRead, PgWrite};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

pub struct DeviceIdentity {
    pub auth: Arc<WorkspaceAuth>,
    pub local_node: bool,
    pub platform: Option<String>,
}
impl Identity for DeviceIdentity {
    fn owner<'a>(&'a self, ctx: &'a WorkspaceContext, call: &'a Call) -> Pending<'a, Login> {
        Box::pin(async move {
            self.auth.recheck(ctx, call).await?;
            self.auth
                .store
                .read(ctx)
                .await?
                .verified_login(self.local_node, self.platform.clone())
                .await
        })
    }
    fn phone_active<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        session: &'a str,
        call: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            call.check()?;
            if ctx.wid() != self.auth.wid || ctx.cut_epoch() != self.auth.epoch {
                return Err(CoreError::Forbidden);
            }
            let Some(version) = self
                .auth
                .store
                .read(ctx)
                .await?
                .projected_version(session)
                .await?
            else {
                return Ok(false);
            };
            self.auth.active_session(ctx, session, version, call).await
        })
    }
}
impl core_domain::domains::models::SessionCheck for WorkspaceAuth {
    fn recheck<'a>(&'a self, ctx: &'a WorkspaceContext) -> Pending<'a, ()> {
        Box::pin(async move {
            let call = Call {
                deadline: Instant::now() + Duration::from_millis(TTL as u64),
                cancel: tokio_util::sync::CancellationToken::new(),
            };
            WorkspaceAuth::recheck(self, ctx, &call).await
        })
    }
    fn recheck_job<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        auth: &'a core_domain::domains::models::ImageAuth,
    ) -> Pending<'a, ()> {
        use core_domain::domains::models::ImageAuth;
        Box::pin(async move {
            if !matches!(ctx.principal(), Principal::Job(name) if name == "workspace") {
                return core_domain::domains::models::SessionCheck::recheck(self, ctx).await;
            }
            if ctx.wid() != self.wid || ctx.cut_epoch() != self.epoch {
                return Err(CoreError::Forbidden);
            }
            let (sessions, channel_fallback) = match auth {
                ImageAuth::User => {
                    return core_domain::domains::models::SessionCheck::recheck(self, ctx).await;
                }
                ImageAuth::Channel => return Ok(()),
                ImageAuth::Sessions(list) => (list.as_slice(), false),
                ImageAuth::SessionsOrChannel(list) => (list.as_slice(), true),
                ImageAuth::SharedFeishu { sessions, .. } => (sessions.as_slice(), false),
            };
            let (live, transient) = self.check_job_sessions(ctx, sessions).await?;
            if live || channel_fallback {
                return Ok(());
            }
            Err(transient.unwrap_or(CoreError::Unauthorized))
        })
    }
}
impl core_store::domains::identity::ConnectorSessionCheck for WorkspaceAuth {
    fn active<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            // The caller has already released the W snapshot. G may need
            // its full upstream status check after the session cache expires.
            let call = Call {
                deadline: Instant::now() + Duration::from_millis(TTL as u64),
                cancel: tokio_util::sync::CancellationToken::new(),
            };
            self.active_session(ctx, id, version, &call).await
        })
    }
}
impl WorkspaceAuth {
    pub(crate) async fn check_job_sessions(
        &self,
        ctx: &WorkspaceContext,
        sessions: &[(String, i64)],
    ) -> Result<(bool, Option<CoreError>)> {
        if !matches!(ctx.principal(), Principal::Job(name) if name == "workspace") {
            return Err(CoreError::Forbidden);
        }
        if ctx.wid() != self.wid || ctx.cut_epoch() != self.epoch {
            return Err(CoreError::Forbidden);
        }
        let mut transient = None;
        for (id, version) in sessions {
            let call = Call {
                deadline: Instant::now() + Duration::from_millis(TTL as u64),
                cancel: tokio_util::sync::CancellationToken::new(),
            };
            match self.active_session(ctx, id, *version, &call).await {
                Ok(true) => return Ok((true, None)),
                Ok(false) => {}
                Err(e) => {
                    if transient.is_none() {
                        transient = Some(e);
                    }
                }
            }
        }
        Ok((false, transient))
    }
    async fn active_session(
        &self,
        ctx: &WorkspaceContext,
        session: &str,
        version: i64,
        call: &Call,
    ) -> Result<bool> {
        if ctx.wid() != self.wid || ctx.cut_epoch() != self.epoch || version <= 0 {
            return Err(CoreError::Forbidden);
        }
        let back = envelope(
            RouteTarget {
                wid: ctx.wid(),
                target: Target::Workspace,
            },
            ctx.cut_epoch(),
            ctx.request_id(),
            Some(&Session {
                id: session.into(),
                version: version as u64,
            }),
            format!("POST {CHECK}"),
            CHECK,
        )?;
        let result = tokio::select! {
            _=call.cancel.cancelled()=>return Err(CoreError::Busy),
            r=tokio::time::timeout_at(call.deadline,self.confirm(&back))=>r.map_err(|_|CoreError::Busy)?,
        };
        match result {
            Err(CoreError::Unauthorized) => Ok(false),
            Ok((Principal::User(owner), Some(f)))
                if owner == "local-owner" && f.session == session && f.version == version =>
            {
                Ok(f.revoked.is_none() && f.expires > now())
            }
            _ => Err(CoreError::Busy),
        }
    }
}
/// D04's two methods repeat the Identity::owner check on the supplied
/// context and verify the receipt against the stored evidence.
pub async fn pending_reviews(
    app: &AppState,
    ctx: &WorkspaceContext,
    call: &Call,
) -> Result<Vec<ReceiptReview>> {
    Gateway::pending_reviews(app, ctx, call).await
}
pub async fn resolve_review(
    app: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    call: &Call,
    review: &ReceiptReview,
    decision: Resolution,
    evidence: &str,
) -> Result<()> {
    Gateway::resolve_review(app, ctx, fence, call, review, decision, evidence).await
}

pub trait SessionCloser: Send + Sync {
    fn close_session(&self, id: &str);
}
impl SessionCloser for Gateway {
    fn close_session(&self, id: &str) {
        Gateway::close_session(self, id)
    }
}
pub struct WorkspaceChanges {
    pub store: PgStore,
    pub context: WorkspaceContext,
    pub devices: Arc<dyn SessionCloser>,
    pub connectors: Arc<dyn Runtime<PgWrite, PgRead>>,
    pub downstream: Arc<dyn IdentityChanges>,
}
impl IdentityChanges for WorkspaceChanges {
    fn deliver<'a>(&'a self, change: &'a Change, call: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            if matches!(change.kind.as_str(), "login" | "revoked" | "rotated") {
                let f = change.facts.as_ref().ok_or(CoreError::Invalid)?;
                if f.session != change.reference
                    || change.session_version != Some(f.version)
                    || (change.kind == "revoked" && f.revoked.is_none())
                {
                    return Err(CoreError::InputMismatch);
                }
                let fence = self.context.claim(&self.store, call).await?;
                let mut tx = self.store.write(&self.context, &fence).await?;
                tx.lock_workflow().await?;
                tx.project_session(f).await?;
                if f.revoked.is_some() {
                    tx.cancel_connector_session(self.connectors.as_ref(), &f.session)
                        .await?;
                }
                tx.commit().await?;
                if f.revoked.is_some() {
                    self.devices.close_session(&f.session);
                }
            }
            self.downstream.deliver(change, call).await
        })
    }
}
pub struct Publisher(pub Arc<dyn CallbackSink>);
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "identity.callbacks",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Cancel,
    wake_topics: &["identity.callbacks"],
    run: |run| {
        Box::pin(async move {
            let store = run.state.store()?;
            let publisher = run.state.service::<Publisher>()?;
            if matches!(run.phase, jobs::Phase::Recover) {
                let mut tx = store.write(&run.context, &run.fence).await?;
                tx.recover_callbacks().await?;
                tx.commit().await?;
            }
            for _ in 0..32 {
                let Some(route) = store.read(&run.context).await?.pending_callback().await? else {
                    return Ok(Some(Instant::now() + Duration::from_secs(5)));
                };
                let call = Call {
                    deadline: Instant::now() + Duration::from_secs(5),
                    cancel: run.stop.clone(),
                };
                let result = tokio::time::timeout_at(
                    call.deadline,
                    publisher
                        .0
                        .publish(run.context.wid(), run.context.cut_epoch(), &route, &call),
                )
                .await;
                let rejection = match result.unwrap_or(Err(CoreError::Timeout)) {
                    Ok(()) => None,
                    Err(error) => match Rejection::from_error(&error) {
                        Some(reason) => Some(reason),
                        // Leave the original head pending. Do not send the
                        // next 31 entries into the same outage.
                        None => return Ok(Some(Instant::now() + Duration::from_secs(1))),
                    },
                };
                let mut tx = store.write(&run.context, &run.fence).await?;
                match rejection {
                    Some(reason) => tx.reject_callback(&route, reason).await?,
                    None => tx.ack_callback(&route).await?,
                }
                tx.commit().await?;
            }
            Ok(Some(Instant::now()))
        })
    },
}];
