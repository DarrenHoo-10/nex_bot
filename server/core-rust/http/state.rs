use super::*;
use axum::http::request::Parts;
use core_domain::{Result, access::WorkspaceContext};
use core_store::postgres::PgStore;
use futures_util::future::BoxFuture;
use std::{sync::Arc, time::SystemTime};

/// Trusted composition-root adapter. G resolves a credential. W verifies the
/// signed method/template, target, nonce, revocation and session via Authorize.
/// No body is available at this stage. Public credential exchanges and webhooks
/// that depend on the body use BoundedBody in their handler.
pub trait RequestAuth: Send + Sync {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        parts: &'a Parts,
        call: &'a Call,
    ) -> BoxFuture<'a, Result<WorkspaceContext>>;
}

#[derive(Clone)]
pub struct Config {
    pub core_id: Arc<str>,
    pub now: fn() -> SystemTime,
}

// This module is compiled separately in G and W. Their state, verifier,
// configuration and store are never shared across a process boundary.
#[derive(Clone)]
pub struct AppState {
    pub shutdown: CancellationToken,
    configured: Option<Arc<Services>>,
    services: Arc<axum::http::Extensions>,
}
struct Services {
    config: Config,
    store: PgStore,
    auth: Arc<dyn RequestAuth>,
}
impl AppState {
    /// Before the identity and local controller adapters are installed,
    /// protected routes must stay closed, even in development.
    pub fn locked(shutdown: CancellationToken) -> Self {
        Self {
            shutdown,
            services: Arc::default(),
            configured: None,
        }
    }
    pub fn new(
        shutdown: CancellationToken,
        config: Config,
        store: PgStore,
        auth: Arc<dyn RequestAuth>,
    ) -> Self {
        Self {
            shutdown,
            services: Arc::default(),
            configured: Some(Arc::new(Services {
                config,
                store,
                auth,
            })),
        }
    }
    /// Register in the composition root before cloning the state into routers.
    pub fn with_service<T: Send + Sync + 'static>(mut self, service: T) -> Self {
        Arc::make_mut(&mut self.services).insert(Arc::new(service));
        self
    }

    pub fn optional_service<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.services.get::<Arc<T>>().cloned()
    }

    pub fn service<T: Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        self.services.get::<Arc<T>>().cloned().ok_or_else(|| {
            eprintln!(
                "ERROR: missing application service {}",
                std::any::type_name::<T>()
            );
            CoreError::MissingService
        })
    }

    pub fn store(&self) -> Result<&PgStore> {
        self.configured
            .as_ref()
            .map(|s| &s.store)
            .ok_or(CoreError::Busy)
    }
    pub fn config(&self) -> Result<&Config> {
        self.configured
            .as_ref()
            .map(|s| &s.config)
            .ok_or(CoreError::Busy)
    }
    pub(crate) async fn authorize(
        &self,
        route: RouteId,
        parts: &Parts,
        call: &Call,
    ) -> Result<WorkspaceContext> {
        let services = self.configured.as_ref().ok_or(CoreError::Unauthorized)?;
        services.auth.authorize(route, parts, call).await
    }
}
