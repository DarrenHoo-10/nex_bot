//! Local D17 controls share D02's transaction-bound session and callback checks.
//! The provider sender and routes that enqueue provider work remain disabled.
use super::{bridge::ConnectorDependencies, domains::connectors::Connectors, missing};
use core_domain::domains::{
    connectors::{
        Config,
        provider::{McpCredentials, Reply, Request, Transport},
    },
    todos::Pending,
};
use core_store::domains::identity::ConnectorLinks;
use serde_json::Value;
use std::net::IpAddr;

pub(super) fn local(origin: String, auth: std::sync::Arc<super::WorkspaceAuth>) -> Connectors {
    Connectors {
        config: Config {
            origin,
            google: None,
            github: None,
            allow_private: false,
        },
        port: Box::new(ConnectorLinks {
            events: ConnectorDependencies,
            auth,
        }),
        transport: Box::new(NoProvider),
    }
}

struct NoProvider;
fn unavailable<'a, T: Send + 'a>() -> Pending<'a, T> {
    Box::pin(async { Err(missing("D17 provider")) })
}
impl Transport for NoProvider {
    fn request<'a>(&'a self, _: Request) -> Pending<'a, Reply> {
        unavailable()
    }
    fn resolve<'a>(&'a self, _: &'a str) -> Pending<'a, Vec<IpAddr>> {
        unavailable()
    }
    fn mcp<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: McpCredentials<'a>,
        _: Vec<IpAddr>,
    ) -> Pending<'a, Value> {
        unavailable()
    }
}
