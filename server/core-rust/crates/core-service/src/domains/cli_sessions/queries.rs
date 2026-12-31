use super::*;
use tokio::sync::oneshot;

/// Keep file contents, search results and temporary authentication queries out
/// of the mutation ledger. Their receivers die with the originating socket.
pub(super) type PendingReads = HashMap<(Uuid, String), oneshot::Sender<Value>>;
pub(super) fn read_only(op: &str, args: &Value) -> bool {
    matches!(
        op,
        "read"
            | "watch"
            | "unwatch"
            | "dispatch_checks"
            | "search"
            | "history_image"
            | "attach"
            | "models"
            | "skills"
            | "dirs"
            | "branches"
            | "file"
            | "probe"
            // D24 account_probe projects a snapshot. Its receipt must survive
            // the socket so recovery can look it up by the original source.
            | "account_shell_scan"
            | "account_pool_scan"
            | "harness_status"
    ) || op == "git" && args["action"] == "info"
}
struct Guard<'a>(&'a Hub, Uuid, String);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.0.0.queries.lock() {
            pending.remove(&(self.1, self.2.clone()));
        }
    }
}
impl Hub {
    pub(super) fn cancel_queries(&self, socket: Uuid) {
        if let Ok(mut pending) = self.0.queries.lock() {
            pending.retain(|k, _| k.0 != socket)
        }
    }
    pub(super) fn resolve_query(&self, socket: Uuid, v: &Value) -> Result<bool> {
        let id = string(v, "opId")?;
        if let Some(tx) = self
            .0
            .queries
            .lock()
            .map_err(|_| CoreError::Internal)?
            .remove(&(socket, id.into()))
        {
            let _ = tx.send(v.clone());
            return Ok(true);
        }
        Ok(false)
    }
    pub(super) async fn query_op(
        &self,
        device: &str,
        socket: Uuid,
        op: &str,
        args: Value,
        call: &Call,
    ) -> Result<Value> {
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.0.queries.lock().map_err(|_| CoreError::Internal)?;
            if pending.len() >= 256 {
                return Err(CoreError::Busy);
            }
            pending.insert((socket, id.clone()), tx);
        }
        let _guard = Guard(self, socket, id.clone());
        let pi = pi_time::is_pi(&args["ref"]);
        let model_key = (op == "models").then(|| {
            (
                args["engine"].as_str().map(str::to_owned),
                args["accountId"].as_str().map(str::to_owned),
            )
        });
        let timeout = timeout_ms(op);
        call.check()?;
        self.dispatch(
            Dispatch {
                device: device.into(),
                id,
                op: op.into(),
                args,
                timeout,
            },
            socket,
        )
        .await?;
        let reply = tokio::select! {
        _=call.cancel.cancelled()=>return Err(CoreError::Busy),
        _=tokio::time::sleep_until(call.deadline.min(Instant::now()+Duration::from_millis(timeout as u64)))=>return Err(CoreError::Timeout),
        r=rx=>r.map_err(|_|err(CliErrorCode::DeviceOffline))?
        };
        if !self.current(device, socket) {
            return Err(err(CliErrorCode::DeviceOffline));
        }
        if reply["ok"] != true {
            return Err(err(serde_json::from_value(reply["error"]["code"].clone())
                .unwrap_or(CliErrorCode::Unknown)));
        }
        let mut result = reply["result"].clone();
        if !result.is_object() {
            return Err(CoreError::Invalid);
        }
        if op == "read"
            && (!result["more"].is_boolean()
                || result["items"].as_array().is_none_or(|a| a.len() > 200))
        {
            return Err(CoreError::Invalid);
        }
        if pi {
            pi_time::result(op, &mut result);
        }
        if let Some(v) = result.get("capability") {
            result["capability"] = json!(CliAgentsCapability::parse(v).ok_or(CoreError::Invalid)?)
        }
        if let Some((Some(engine), account_id)) = model_key {
            self.cache_model_catalog(device, socket, &engine, account_id.as_deref(), &result);
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mutation_boundary() {
        assert!(read_only("git", &json!({"action":"info"})));
        assert!(!read_only("git", &json!({"action":"worktree"})));
        assert!(read_only("history_image", &Value::Null));
        assert!(!read_only("send", &Value::Null));
        assert!(!read_only("stop_session", &Value::Null));
    }
}
