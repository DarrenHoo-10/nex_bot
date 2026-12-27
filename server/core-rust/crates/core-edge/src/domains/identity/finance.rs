//! D21 requests may only finish through the signed W -> G check. Keep a
//! receipt for the lifetime of the HTTP request, never the Stock credential.
use super::{routing::Check, *};
use crate::domains::finance::{FinanceEdge, FinanceRequest};
use core_domain::access::Session;
use std::sync::Mutex;

#[derive(Default)]
pub(super) struct InFlight(Mutex<HashMap<Uuid, Arc<Delegation>>>);
struct Delegation {
    edge: Arc<FinanceEdge>,
    session: Session,
    scope: String,
    checks: Mutex<Checks>,
}
#[derive(Default)]
struct Checks {
    pending: usize,
    result: Option<Result<()>>,
}
impl Checks {
    fn start(&mut self) -> Result<()> {
        if let Some(Err(prior)) = &self.result {
            return Err(prior.clone());
        }
        self.result = None;
        self.pending += 1;
        Ok(())
    }
    fn finish(&mut self, checked: Result<()>) -> Result<()> {
        self.pending -= 1;
        if let Some(Err(prior)) = &self.result {
            return Err(prior.clone());
        }
        // A cancelled check stays outstanding until the request is dropped.
        // A concurrent successful check cannot release its response.
        if checked.is_err() || self.pending == 0 {
            self.result = Some(checked.clone());
        }
        checked
    }
}
struct PendingCheck<'a>(&'a InFlight, Uuid);
impl Drop for PendingCheck<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.0.lock() {
            active.remove(&self.1);
        }
    }
}
impl InFlight {
    fn begin(&self, id: Uuid, entry: Arc<Delegation>) -> Result<PendingCheck<'_>> {
        let mut active = self.0.lock().map_err(|_| CoreError::Busy)?;
        if active.contains_key(&id) {
            return Err(CoreError::Conflict);
        }
        active.insert(id, entry);
        Ok(PendingCheck(self, id))
    }
    pub(super) async fn recheck(
        &self,
        g: &Gateway,
        id: Uuid,
        session: &Session,
        scope: &str,
    ) -> Result<()> {
        let entry = self
            .0
            .lock()
            .map_err(|_| CoreError::Busy)?
            .get(&id)
            .cloned()
            .ok_or(CoreError::Unauthorized)?;
        if entry.session != *session || entry.scope != scope {
            return Err(CoreError::Unauthorized);
        }
        // The caller committed consumption of W's nonce. Do not hold a
        // registry guard, a connection or a write transaction across I/O.
        entry.checks.lock().map_err(|_| CoreError::Busy)?.start()?;
        let checked = entry
            .edge
            .recheck_proxy(g, session, scope, |d| g.bindings.protection.check(d))
            .await;
        entry
            .checks
            .lock()
            .map_err(|_| CoreError::Busy)?
            .finish(checked)
    }
}

impl Gateway {
    pub(super) async fn finance_proxy(
        &self,
        state: &http::AppState,
        selected: zeroize::Zeroizing<String>,
        request: Request,
        id: Uuid,
    ) -> ResultResponse {
        let edge = state
            .optional_service::<FinanceEdge>()
            .ok_or_else(|| error(503, "此 Core 尚未连接 Stock"))?;
        if edge.primary != self.network.primary {
            return Err(CoreError::Busy.into());
        }
        // A legacy locator is never authority to forward a delegation to N.
        if self
            .read()
            .await?
            .legacy(&sha(selected.as_bytes()))
            .await?
            .is_some()
        {
            return Err(error(403, core_domain::domains::finance::FORBIDDEN).into());
        }
        let FinanceRequest {
            request,
            session,
            scope,
        } = edge
            .authorize_proxy(self, state, &selected, request, |d| {
                self.bindings.protection.check(d)
            })
            .await?;
        let digest = hash(&selected);
        drop(selected);
        let entry = Arc::new(Delegation {
            edge,
            session: session.clone(),
            scope: scope.clone(),
            checks: Mutex::default(),
        });
        let _pending = self.finance.begin(id, entry.clone())?;
        let response = self
            .network
            .route(
                self.network.main(),
                &Check::Finance { session, scope },
                request,
                id,
            )
            .await?;
        // Neither an unchecked success nor a backend error body can override
        // the result of the authenticated, request-specific return check.
        entry
            .checks
            .lock()
            .map_err(|_| CoreError::Busy)?
            .result
            .take()
            .ok_or(CoreError::Busy)??;
        self.bindings.protection.check(&digest)?;
        Ok(response)
    }
}
