//! The client authenticates the workspace independently of every request body.
//! Return only a verified success body. Preserve 503, unsent and CAS conflicts.
use crate::{
    WorkspaceState,
    domains::{
        attachments::Files,
        feishu::Feishu,
        finance::{Finance, Flights, Renewal},
        wecom::Wecom,
    },
};
use core_domain::{
    CoreError, Result,
    access::WorkspaceId,
    domains::{approvals::Runtime, finance::*, vault::VaultKey, wecom::Registry},
    legacy_crypto::WorkspaceCipher,
    legacy_digest::{canonical, hash},
};
use core_store::{
    ReadTx,
    domains::conversations::Services,
    postgres::{PgRead, PgWrite},
};
use core_wire::domains::feishu::Report;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::{Mutex, Notify, RwLock};
mod receiver;
use receiver::Channel;
pub(crate) use receiver::ReceiverGate;

pub enum EdgeRequest<'a> {
    /// POST /internal/wecom/registry, service principal wecom:<wid>.
    Wecom(Value),
    /// D02 verifies the live owner and, when present, this exact session.
    ActiveDelegation {
        session: &'a str,
        issuer: &'a str,
        subject: &'a str,
    },
    Active {
        session: Option<&'a str>,
        issuer: &'a str,
        subject: &'a str,
    },
    Revoke {
        session: &'a str,
    },
    Ownership {
        app: &'a str,
    },
    Transfer {
        app: &'a str,
        version: i64,
        owner: &'a str,
    },
}
pub trait SignedEdge: Send + Sync {
    fn call<'a>(&'a self, wid: WorkspaceId, request: EdgeRequest<'a>) -> Reply<'a, Value>;
}
/// The workspace auxiliary completion service owns D15 usage and model
/// selection. It must never execute tools or publish to the conversation.
pub trait SummaryModel: Send + Sync {
    fn complete<'a>(
        &'a self,
        wid: WorkspaceId,
        conversation: &'a str,
        instruction: &'a str,
        source: Value,
        max_output: i64,
    ) -> Reply<'a, String>;
}
#[derive(Clone)]
struct Peer {
    wid: WorkspaceId,
    client: Arc<dyn SignedEdge>,
}
impl Peer {
    fn check(&self, wid: WorkspaceId) -> Result<()> {
        if wid.is_nil() || self.wid != wid {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
    async fn ack(&self, wid: WorkspaceId, request: EdgeRequest<'_>) -> Result<()> {
        self.check(wid)?;
        let v = self.client.call(wid, request).await?;
        if v["ok"] != true {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}
impl Identity for Peer {
    fn active_delegation<'a>(
        &'a self,
        wid: WorkspaceId,
        session: &'a str,
        issuer: &'a str,
        subject: &'a str,
    ) -> Reply<'a, u64> {
        Box::pin(async move {
            self.check(wid)?;
            if [session, issuer, subject]
                .iter()
                .any(|s| s.trim().is_empty())
            {
                return Err(CoreError::Unauthorized);
            }
            let v = self
                .client
                .call(
                    wid,
                    EdgeRequest::ActiveDelegation {
                        session,
                        issuer,
                        subject,
                    },
                )
                .await?;
            // Older G returns only {ok:true} after checking an ordinary owner.
            if v["ok"] != true || v["delegated"] != true {
                return Err(CoreError::Unauthorized);
            }
            v["version"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or(CoreError::Unauthorized)
        })
    }
    fn active<'a>(
        &'a self,
        wid: WorkspaceId,
        session: Option<&'a str>,
        issuer: &'a str,
        subject: &'a str,
    ) -> Reply<'a, ()> {
        Box::pin(async move {
            if session.is_some_and(|id| id.trim().is_empty())
                || issuer.trim().is_empty()
                || subject.trim().is_empty()
            {
                return Err(CoreError::Unauthorized);
            }
            self.ack(
                wid,
                EdgeRequest::Active {
                    session,
                    issuer,
                    subject,
                },
            )
            .await
        })
    }
    fn revoke<'a>(&'a self, wid: WorkspaceId, session: &'a str) -> Reply<'a, ()> {
        Box::pin(async move {
            if session.trim().is_empty() || session == "desktop-owner" {
                return Err(CoreError::Forbidden);
            }
            self.ack(wid, EdgeRequest::Revoke { session }).await
        })
    }
}
impl Registry for Peer {
    fn verified<'a>(
        &'a self,
        wid: WorkspaceId,
        after: &'a str,
    ) -> Reply<'a, Vec<(String, String)>> {
        Box::pin(async move {
            self.check(wid)?;
            let mut reply = self
                .client
                .call(
                    wid,
                    EdgeRequest::Wecom(json!({"action":"verified","after":after})),
                )
                .await?;
            let rows: Vec<(String, String)> =
                serde_json::from_value(reply["items"].take()).map_err(|_| CoreError::Invalid)?;
            let mut prev = after;
            if rows.len() > 64 {
                return Err(CoreError::Invalid);
            }
            for (bot, connector) in &rows {
                if bot.as_str() <= prev
                    || bot.trim() != bot
                    || connector.trim().is_empty()
                    || bot.encode_utf16().count() > 128
                    || connector.encode_utf16().count() > 100
                {
                    return Err(CoreError::Invalid);
                }
                prev = bot;
            }
            Ok(rows)
        })
    }
    fn update<'a>(
        &'a self,
        wid: WorkspaceId,
        action: &'static str,
        bot: &'a str,
        connector: &'a str,
    ) -> Reply<'a, ()> {
        Box::pin(async move {
            if !matches!(
                action,
                "held" | "dial" | "available" | "claim" | "verify" | "cancel" | "release"
            ) || bot.trim().is_empty()
                || connector.trim().is_empty()
            {
                return Err(CoreError::Invalid);
            }
            self.ack(
                wid,
                EdgeRequest::Wecom(json!({"action":action,"botId":bot,"connectorId":connector})),
            )
            .await
        })
    }
}
pub struct WorkspaceWecom {
    pub wid: WorkspaceId,
    pub edge: Arc<dyn SignedEdge>,
    pub key: WorkspaceCipher,
    pub vault: VaultKey,
    pub chat: Arc<Services>,
    pub approvals: Arc<dyn Runtime<PgWrite>>,
    pub session: String,
}
pub struct WorkspaceFinance {
    pub wid: WorkspaceId,
    pub edge: Arc<dyn SignedEdge>,
    pub stock: Stock,
    pub key: WorkspaceCipher,
    pub chat: Arc<Services>,
    pub model: Arc<dyn SummaryModel>,
}
#[cfg(all(test, feature = "local-compose"))]
impl WorkspaceFinance {
    pub(crate) fn test_identity(
        wid: WorkspaceId,
        client: Arc<dyn SignedEdge>,
    ) -> Arc<dyn Identity> {
        Arc::new(Peer { wid, client })
    }
}
struct Publisher {
    wid: WorkspaceId,
    instance: String,
    feishu: Arc<Feishu>,
}
fn report(instance: &str, key: &str, v: &Value) -> Result<Report> {
    let report: Report = serde_json::from_value(v.clone()).map_err(|_| CoreError::Invalid)?;
    let audience = &report.views.first().ok_or(CoreError::Invalid)?.audience;
    let expected = format!(
        "stock-report:{}",
        hash(&canonical(&json!([
            instance,
            audience,
            report.report_id,
            report.version
        ])))
    );
    if instance != report.instance_id
        || key != expected
        || !matches!(audience.as_str(), "public" | "private")
        || report
            .views
            .iter()
            .any(|view| !view.verified || &view.audience != audience)
        || report.scenario.is_some()
        || report.conversation_id.is_some()
    {
        return Err(CoreError::Forbidden);
    }
    Ok(report)
}
impl Reports<PgWrite> for Publisher {
    fn stage<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str, v: &'a Value) -> Reply<'a, ()> {
        Box::pin(async move {
            if self.wid != tx.context().wid() {
                return Err(CoreError::Forbidden);
            }
            let r = report(&self.instance, key, v)?;
            tx.feishu_report(&r, &self.feishu.vault, self.feishu.hooks.as_ref())
                .await?;
            Ok(())
        })
    }
}
struct History {
    chat: Arc<Services>,
    wid: WorkspaceId,
    model: Arc<dyn SummaryModel>,
}
impl Assistant<PgRead, PgWrite> for History {
    fn projection<'a>(&'a self, tx: &'a mut PgRead, conv: &'a str) -> Reply<'a, Value> {
        Box::pin(async move {
            if self.wid != tx.context().wid() {
                return Err(CoreError::Forbidden);
            }
            tx.stock_projection(conv).await
        })
    }
    fn summarize<'a>(
        &'a self,
        conv: &'a str,
        instruction: &'a str,
        source: Value,
        limit: i64,
    ) -> Reply<'a, String> {
        Box::pin(async move {
            if !(1..=4096).contains(&limit) || source.as_array().is_none_or(Vec::is_empty) {
                return Err(CoreError::Invalid);
            }
            self.model
                .complete(self.wid, conv, instruction, source, limit)
                .await
        })
    }
    fn compact<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        conv: &'a str,
        original: &'a str,
        summary: &'a str,
        first: &'a str,
    ) -> Reply<'a, String> {
        Box::pin(async move {
            if self.wid != tx.context().wid() {
                return Err(CoreError::Forbidden);
            }
            tx.stock_compact(conv, original, summary, first).await
        })
    }
    fn invalidate<'a>(&'a self, tx: &'a mut PgWrite, conv: &'a str) -> Reply<'a, ()> {
        Box::pin(async move {
            if self.wid != tx.context().wid() {
                return Err(CoreError::Forbidden);
            }
            tx.stock_invalidate(conv, self.chat.as_ref()).await
        })
    }
}
impl WorkspaceState {
    pub fn with_wecom(self, c: WorkspaceWecom) -> Result<Self> {
        if c.wid.is_nil() || c.session.is_empty() {
            return Err(CoreError::Invalid);
        }
        let files = self.service::<Files>()?;
        Ok(self.with_service(Wecom {
            registry: Arc::new(Peer {
                wid: c.wid,
                client: c.edge,
            }),
            key: c.key,
            vault: c.vault,
            chat: c.chat,
            files,
            approvals: c.approvals,
            session: c.session,
            changed: Notify::new(),
            endpoint: core_domain::domains::wecom::ENDPOINT.into(),
        }))
    }
    pub fn with_finance(self, c: WorkspaceFinance) -> Result<Self> {
        if c.wid.is_nil() {
            return Err(CoreError::Invalid);
        }
        let peer = Peer {
            wid: c.wid,
            client: c.edge,
        };
        let feishu = self.service::<Feishu>()?;
        let gate = ReceiverGate::new(c.stock.managed.clone(), peer.clone());
        let reports = Arc::new(Publisher {
            wid: c.wid,
            instance: c.stock.instance.clone(),
            feishu,
        });
        Ok(self.with_service(gate.clone()).with_service(Finance {
            stock: c.stock,
            key: c.key,
            identity: Arc::new(peer),
            assistant: Arc::new(History {
                chat: c.chat.clone(),
                wid: c.wid,
                model: c.model,
            }),
            chat: c.chat,
            reports,
            managed: Arc::new(Channel(gate)),
            channel: Mutex::new(()),
            renewal: Mutex::new(Renewal::default()),
            history: Flights::default(),
            verification: Flights::default(),
            report_status: RwLock::new(Value::Null),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Client;
    impl SignedEdge for Client {
        fn call<'a>(&'a self, _: WorkspaceId, request: EdgeRequest<'a>) -> Reply<'a, Value> {
            Box::pin(async move {
                match request {
                    EdgeRequest::Wecom(v) if v["action"] == "verified" => {
                        Ok(json!({"items":[["b","c"]]}))
                    }
                    EdgeRequest::Wecom(v)
                        if v == json!({"action":"claim","botId":"b","connectorId":"c"}) =>
                    {
                        Ok(json!({"ok":true}))
                    }
                    EdgeRequest::Active {
                        session: Some("s"),
                        issuer: "iss",
                        subject: "u",
                    } => Ok(json!({"ok":true})),
                    EdgeRequest::ActiveDelegation { .. } => Ok(json!({"ok":true})),
                    EdgeRequest::Revoke { .. } => Err(CoreError::Busy),
                    _ => Err(CoreError::Forbidden),
                }
            })
        }
    }
    #[tokio::test]
    async fn scoped_registry_and_identity_refuse_stale_pages_wrong_workspace_and_invalid_actions() {
        let wid = WorkspaceId::new_v4();
        let other = WorkspaceId::new_v4();
        let peer = Peer {
            wid,
            client: Arc::new(Client),
        };
        assert_eq!(
            peer.verified(wid, "").await.unwrap(),
            [("b".into(), "c".into())]
        );
        assert!(peer.verified(wid, "b").await.is_err());
        peer.update(wid, "claim", "b", "c").await.unwrap();
        assert!(peer.update(other, "claim", "b", "c").await.is_err());
        assert!(peer.update(wid, "verified", "b", "c").await.is_err());
        peer.active(wid, Some("s"), "iss", "u").await.unwrap();
        assert!(peer.active_delegation(wid, "s", "iss", "u").await.is_err());
        assert!(peer.active(wid, Some("s"), "iss", "other").await.is_err());
        assert!(peer.active(other, Some("s"), "iss", "u").await.is_err());
        assert!(matches!(peer.revoke(wid, "s").await, Err(CoreError::Busy)));
    }
    #[test]
    fn reports_bind_the_receipt_to_one_instance_and_verified_audience() {
        let key = format!(
            "stock-report:{}",
            hash(&canonical(&json!(["i", "public", "r", "1"])))
        );
        let mut event = json!({"instanceId":"i","reportId":"r","kind":"day","version":"1",
            "views":[{"audience":"public","verified":true,"content":"report"}]});
        assert!(report("i", &key, &event).is_ok());
        assert!(report("other", &key, &event).is_err());
        assert!(report("i", "different", &event).is_err());
        event["views"][0]["verified"] = json!(false);
        assert!(report("i", &key, &event).is_err());
        event["views"][0]["verified"] = json!(true);
        event["views"]
            .as_array_mut()
            .unwrap()
            .push(json!({"audience":"private","verified":true,"content":"hidden"}));
        assert!(report("i", &key, &event).is_err());
    }
}
