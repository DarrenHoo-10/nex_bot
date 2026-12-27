//! D02 supplies authorization. Domain owners supply task state, delivery,
//! finance testing and audit sinks in the same W transaction.
use super::*;
use crate::postgres::PgRead;
use core_domain::domains::{connectors as c, models as m};

pub trait ModelEvents: Send + Sync {
    // D08 supplies both operations together. An unconnected runtime
    // must fail task resolution before a paid request can be dispatched.
    fn image_task<'a>(&'a self, _tx: &'a mut PgWrite, _operation: &'a str) -> Pending<'a, String> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn save_image<'a>(
        &'a self,
        _tx: &'a mut PgWrite,
        _operation: &'a str,
        _model_id: &'a str,
        _mime: &'a str,
        _bytes: &'a [u8],
    ) -> Pending<'a, String> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn running<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, bool>;
    fn changed<'a>(&'a self, tx: &'a mut PgWrite, event: m::Change<'a>) -> Pending<'a, ()>;
}
pub struct ModelLinks<T> {
    pub auth: std::sync::Arc<dyn m::SessionCheck>,
    pub events: T,
    pub network: m::network::Network,
}
impl<T: ModelEvents> m::Links<PgWrite, PgRead> for ModelLinks<T> {
    fn recheck<'a>(&'a self, ctx: &'a core_domain::access::WorkspaceContext) -> Pending<'a, ()> {
        self.auth.recheck(ctx)
    }
    fn recheck_image<'a>(
        &'a self,
        ctx: &'a core_domain::access::WorkspaceContext,
        session: Option<(&'a str, i64)>,
    ) -> Pending<'a, ()> {
        self.auth.recheck_job(ctx, session)
    }
    fn image_task<'a>(&'a self, tx: &'a mut PgWrite, operation: &'a str) -> Pending<'a, String> {
        self.events.image_task(tx, operation)
    }
    fn save_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        operation: &'a str,
        model_id: &'a str,
        mime: &'a str,
        bytes: &'a [u8],
    ) -> Pending<'a, String> {
        self.events.save_image(tx, operation, model_id, mime, bytes)
    }
    fn authorize_read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: Option<&'a str>,
    ) -> Pending<'a, m::Account> {
        Box::pin(tx.account(bot, &self.network, false))
    }
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: Option<&'a str>,
    ) -> Pending<'a, m::Account> {
        Box::pin(tx.account(bot, &self.network, true))
    }
    fn authorize_image_read<'a>(
        &'a self,
        tx: &'a mut PgRead,
        operation: &'a str,
    ) -> Pending<'a, (m::Account, Option<(String, i64)>)> {
        Box::pin(tx.image_account(operation, None, &self.network, false))
    }
    fn authorize_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        operation: &'a str,
        bot: &'a str,
    ) -> Pending<'a, (m::Account, Option<(String, i64)>)> {
        Box::pin(tx.image_account(operation, Some(bot), &self.network, true))
    }
    fn running<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, bool> {
        self.events.running(tx, id)
    }
    fn changed<'a>(&'a self, tx: &'a mut PgWrite, event: m::Change<'a>) -> Pending<'a, ()> {
        self.events.changed(tx, event)
    }
    fn reassign<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        old: Option<&'a str>,
        new: Option<&'a str>,
    ) -> Pending<'a, ()> {
        Box::pin(tx.reassign_visible_models(old, new))
    }
}

pub trait ConnectorEvents: Send + Sync {
    fn deliver<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        event: c::Delivery<'a>,
    ) -> Pending<'a, Option<String>>;
    fn audit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'static str,
        id: &'a str,
    ) -> Pending<'a, ()>;
    fn finance_test<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, Value>;
}
/// Connector callbacks and device-flow completions may run without a user
/// request. A W projection alone cannot establish that G still accepts it.
pub trait ConnectorSessionCheck: Send + Sync {
    fn active<'a>(
        &'a self,
        ctx: &'a core_domain::access::WorkspaceContext,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, bool>;
}
pub struct ConnectorLinks<T> {
    pub events: T,
    pub auth: std::sync::Arc<dyn ConnectorSessionCheck>,
}
impl<T: ConnectorEvents> c::SessionCheck<PgRead> for ConnectorLinks<T> {
    fn session<'a>(&'a self, tx: &'a mut PgRead, id: &'a str, version: i64) -> Pending<'a, bool> {
        Box::pin(tx.check_projection(id, version, false))
    }
}
impl<T: ConnectorEvents> c::SessionCheck<PgWrite> for ConnectorLinks<T> {
    fn session<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str, version: i64) -> Pending<'a, bool> {
        Box::pin(tx.check_projection(id, version, true))
    }
}
impl<T: ConnectorEvents> c::Runtime<PgWrite, PgRead> for ConnectorLinks<T> {
    fn active<'a>(
        &'a self,
        ctx: &'a core_domain::access::WorkspaceContext,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, bool> {
        self.auth.active(ctx, id, version)
    }
    fn route<'a>(&'a self, tx: &'a mut PgWrite, change: c::RouteChange<'a>) -> Pending<'a, ()> {
        Box::pin(tx.queue_callback(change))
    }
    fn deliver<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        event: c::Delivery<'a>,
    ) -> Pending<'a, Option<String>> {
        self.events.deliver(tx, event)
    }
    fn audit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'static str,
        id: &'a str,
    ) -> Pending<'a, ()> {
        self.events.audit(tx, action, id)
    }
    fn finance_test<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, Value> {
        self.events.finance_test(tx, id, version)
    }
}
