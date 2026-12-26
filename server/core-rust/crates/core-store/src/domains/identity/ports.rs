//! D02 supplies authorization. Domain owners supply task state, delivery,
//! finance testing and audit sinks in the same W transaction.
use super::*;
use crate::postgres::PgRead;
use core_domain::domains::{connectors as c, models as m};

pub trait ModelEvents: Send + Sync {
    fn running<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, bool>;
    fn changed<'a>(&'a self, tx: &'a mut PgWrite, event: m::Change<'a>) -> Pending<'a, ()>;
}
pub struct ModelLinks<T> {
    pub events: T,
    pub network: m::network::Network,
}
impl<T: ModelEvents> m::Links<PgWrite, PgRead> for ModelLinks<T> {
    // D15 must register the actual D08 task and D14 result in this transaction.
    fn image_task<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, String> {
        Box::pin(async { Err(core_domain::CoreError::MissingService) })
    }
    fn save_image<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: &'a [u8],
    ) -> Pending<'a, String> {
        Box::pin(async { Err(core_domain::CoreError::MissingService) })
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
pub struct ConnectorLinks<T>(pub T);
impl<T: ConnectorEvents> c::SessionCheck<PgWrite> for ConnectorLinks<T> {
    fn session<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str, version: i64) -> Pending<'a, bool> {
        Box::pin(tx.check_projection(id, version, true))
    }
}
impl<T: ConnectorEvents> c::SessionCheck<PgRead> for ConnectorLinks<T> {
    fn session<'a>(&'a self, tx: &'a mut PgRead, id: &'a str, version: i64) -> Pending<'a, bool> {
        Box::pin(tx.check_projection(id, version, false))
    }
}
impl<T: ConnectorEvents> c::Runtime<PgWrite, PgRead> for ConnectorLinks<T> {
    fn route<'a>(&'a self, tx: &'a mut PgWrite, change: c::RouteChange<'a>) -> Pending<'a, ()> {
        Box::pin(tx.queue_callback(change))
    }
    fn deliver<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        event: c::Delivery<'a>,
    ) -> Pending<'a, Option<String>> {
        self.0.deliver(tx, event)
    }
    fn audit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'static str,
        id: &'a str,
    ) -> Pending<'a, ()> {
        self.0.audit(tx, action, id)
    }
    fn finance_test<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, Value> {
        self.0.finance_test(tx, id, version)
    }
}
