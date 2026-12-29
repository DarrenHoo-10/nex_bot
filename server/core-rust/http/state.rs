use super::*;
use axum::http::{Method, request::Parts};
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
pub type UnavailableRoutes = std::collections::HashMap<(Method, &'static str), &'static str>;
struct Unavailable(UnavailableRoutes);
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
    pub fn with_service<T: Send + Sync + 'static>(self, service: T) -> Self {
        self.with_service_arc(Arc::new(service))
    }

    pub(crate) fn with_service_arc<T: Send + Sync + 'static>(mut self, service: Arc<T>) -> Self {
        Arc::make_mut(&mut self.services).insert(service);
        self
    }

    /// Missing domains are decided at composition time. Protected requests
    /// still pass through the normal credential and CSRF checks first.
    pub fn with_unavailable(self, routes: UnavailableRoutes) -> Self {
        self.with_service(Unavailable(routes))
    }

    pub(super) fn unavailable(&self, method: &Method, path: &'static str) -> Option<&'static str> {
        let method = if method == Method::HEAD {
            Method::GET
        } else {
            method.clone()
        };
        self.services
            .get::<Arc<Unavailable>>()?
            .0
            .get(&(method, path))
            .copied()
    }

    pub fn optional_service<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.services.get::<Arc<T>>().cloned()
    }

    /// Used by the process composition roots before acquiring the write lease.
    #[cfg(feature = "site")]
    pub(crate) fn require<T: Send + Sync + 'static>(&self) -> std::io::Result<()> {
        if self.services.get::<Arc<T>>().is_none() {
            return Err(std::io::Error::other(format!(
                "missing application service {}",
                std::any::type_name::<T>()
            )));
        }
        Ok(())
    }

    pub fn service<T: Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        self.optional_service::<T>().ok_or_else(|| {
            eprintln!(
                "ERROR: missing application service {}",
                std::any::type_name::<T>()
            );
            CoreError::MissingService
        })
    }

    pub(super) fn protection_log(
        &self,
    ) -> Option<&Arc<core_store::domains::identity::protection::ProtectionLog>> {
        self.services.get()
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
