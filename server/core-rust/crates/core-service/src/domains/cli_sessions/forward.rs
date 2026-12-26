use super::*;
use core_domain::domains::cli_environment::calls::{Family, LiveSessions};

/// Exactly one owner of the cancellation callback until the writer confirms
/// the final websocket send. This also covers task cancellation and timeout.
struct Delivery(Option<DeliveryFailure>);
impl Drop for Delivery {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f()
        }
    }
}

impl Hub {
    pub(super) async fn forward(&self, d: &str, socket: Uuid, v: Value) {
        if !self.current(d, socket) {
            return;
        }
        let Some(kind) = v["type"].as_str() else {
            return;
        };
        let family = Family::parse(kind);
        let reply = kind.replace(".call", ".result");
        let key = v["ref"].as_str().map(|r| format!("{d}:{r}"));
        let team_call = kind == "cli.team.call";
        let stamp = key.as_ref().and_then(|k| self.nex_stamp(k, socket));
        if team_call
            && !self.links().is_ok_and(|links| {
                links.get(d).is_some_and(|l| {
                    l.socket == socket
                        && l.ready
                        && key
                            .as_deref()
                            .and_then(|key| l.sessions.get(key))
                            .is_some_and(|s| s["state"] != "stopped")
                })
            })
        {
            return;
        }
        let is_call = kind.ends_with(".call");
        let id = v["callId"].clone();
        let fallback = || json!({"ok":false,"error":family.map(|f|format!("{}命令处理失败",f.name())).unwrap_or("操作失败".into())});
        // D24 owns waiting for the initial directory (including its queue
        // limit), command validation and denials. Do not drop a stopped call.
        let (mut response, cleanup) = self
            .0
            .ext
            .handle(d, socket, v)
            .await
            .unwrap_or_else(|_| (fallback(), None));
        let mut delivery = Delivery(cleanup);
        if !is_call || !self.current(d, socket) || self.0.store.revoked().is_cancelled() {
            return;
        }
        if team_call
            && let Some(k) = key.as_deref()
            && (!self.links().is_ok_and(|links| {
                links.get(d).is_some_and(|l| {
                    l.ready && l.sessions.get(k).is_some_and(|s| s["state"] != "stopped")
                })
            }) || self.nex_stamp(k, socket) != stamp)
        {
            return;
        }
        let mut original = response.is_object() && response["ok"].is_boolean();
        if !original {
            response = fallback()
        }
        if let Some(f) = family
            && response["ok"] == true
        {
            let Some(k) = key.as_deref() else { return };
            let current = self.lookup(&self.0.job, k, socket).await.ok().flatten();
            if current.as_ref().is_none_or(|live| {
                stamp.as_ref().is_some_and(|s| s.0 != live.generation)
                    || matches!(f, Family::Memory | Family::Kb)
                        && matches!(
                            live.group,
                            core_domain::domains::cli_environment::calls::GroupScope::External
                                | core_domain::domains::cli_environment::calls::GroupScope::Deleted
                        )
            }) {
                response =
                    json!({"ok":false,"error":format!("会话已结束，拒绝返回{}结果",f.name())});
                original = false;
            }
        }
        response["type"] = json!(reply);
        response["callId"] = id;
        if !self.current(d, socket) || self.0.store.revoked().is_cancelled() {
            return;
        }
        let written = if family.is_some() {
            matches!(
                tokio::time::timeout(
                    Duration::from_secs(6),
                    self.0.ext.write_result(d, socket, response)
                )
                .await,
                Ok(Ok(()))
            )
        } else {
            self.frame(d, socket, response).is_ok()
        };
        if original && written {
            delivery.0.take();
        }
    }
}
