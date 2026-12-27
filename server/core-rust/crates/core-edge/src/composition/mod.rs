//! The G identity authority is the sole producer of W handoff proofs.
use crate::{
    EdgeState,
    domains::{
        finance::{FinanceEdge, Transfer},
        identity::Gateway,
    },
};
use core_domain::{
    CoreError, Result,
    access::Session,
    domains::finance::{Reply, Stock, field},
};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

pub enum Destination {
    Accept,
    Verify(u64),
}
pub trait SignedWorkspace: Send + Sync {
    fn post<'a>(
        &'a self,
        wid: Uuid,
        request: Destination,
        session: &'a str,
        body: &'a Value,
    ) -> Reply<'a, Value>;
}
struct Handoff {
    primary: Uuid,
    client: Arc<dyn SignedWorkspace>,
}
impl Handoff {
    async fn bot(
        &self,
        wid: Uuid,
        session: &str,
        request: Destination,
        body: &Value,
    ) -> Result<String> {
        if wid != self.primary || wid.is_nil() || session.trim().is_empty() {
            return Err(CoreError::Forbidden);
        }
        field(&body["issuer"], 2048)?;
        field(&body["subject"], 250)?;
        let reply = self.client.post(wid, request, session, body).await?;
        Ok(field(&reply["botId"], 250)?.to_owned())
    }
}
impl Transfer for Handoff {
    fn accept<'a>(&'a self, wid: Uuid, session: &'a str, grant: &'a Value) -> Reply<'a, String> {
        Box::pin(self.bot(wid, session, Destination::Accept, grant))
    }
    fn verify<'a>(
        &'a self,
        wid: Uuid,
        session: &'a Session,
        issuer: &'a str,
        subject: &'a str,
    ) -> Reply<'a, String> {
        Box::pin(async move {
            if session.version == 0 {
                return Err(CoreError::Unauthorized);
            }
            self.bot(
                wid,
                &session.id,
                Destination::Verify(session.version),
                &json!({"issuer":issuer,"subject":subject}),
            )
            .await
        })
    }
}
impl EdgeState {
    /// Install on both listeners after Gateway, using the same primary peer.
    pub fn with_finance(self, stock: Stock) -> Result<Self> {
        let client = self.service::<Arc<Gateway>>()?.as_ref().clone();
        let primary = client.primary_workspace();
        Ok(self.with_service(FinanceEdge {
            primary,
            stock,
            transfer: Arc::new(Handoff { primary, client }),
        }))
    }
}
pub mod feishu;
