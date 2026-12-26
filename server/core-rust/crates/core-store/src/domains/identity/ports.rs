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
    pub events: T,
    pub network: m::network::Network,
}
impl<T: ModelEvents> m::Links<PgWrite, PgRead> for ModelLinks<T> {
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
impl<T: Send + Sync> c::SessionCheck<PgWrite> for ConnectorLinks<T> {
    fn session<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str, version: i64) -> Pending<'a, bool> {
        Box::pin(tx.check_projection(id, version, true))
    }
}
impl<T: Send + Sync> c::SessionCheck<PgRead> for ConnectorLinks<T> {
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

#[cfg(test)]
mod tests {
    use super::ConnectorLinks;
    use crate::{
        Store, WriteTx,
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };
    use core_domain::domains::connectors::SessionCheck;

    #[tokio::test]
    async fn connector_read_and_write_reject_stale_and_revoked_sessions() {
        isolated(|db| async move {
            let (ctx, _) = workspace(db.wid, 1);
            let store = db.store().await;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store,&ctx,&fence,
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                 INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                 VALUES(app.current_wid(),'s','personal','local-owner','native-v1',9007199254740991,2);"
            ).await;
            let links = ConnectorLinks(());
            for active in [true, false] {
                let mut read = store.read(&ctx).await.unwrap();
                assert!(!links.session(&mut read, "s", 1).await.unwrap());
                assert_eq!(links.session(&mut read, "s", 2).await.unwrap(), active);
                drop(read);
                let mut write = store.write(&ctx,&fence).await.unwrap();
                write.lock_workflow().await.unwrap();
                assert!(!links.session(&mut write, "s", 1).await.unwrap());
                assert_eq!(links.session(&mut write, "s", 2).await.unwrap(), active);
                write.commit().await.unwrap();
                if active {
                    db.seed(&store,&ctx,&fence,
                        "UPDATE app.user_sessions SET revoked_at=1 WHERE id='s'").await;
                }
            }
        }).await;
    }
}
