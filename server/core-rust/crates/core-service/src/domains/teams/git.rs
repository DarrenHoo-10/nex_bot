//! Device I/O runs outside any database transaction. Check the same
//! connection, turn, directory and review generation again before settlement.
use super::*;
use core_domain::legacy_digest::{JsValue, hash, json_stringify};
use futures_util::{StreamExt, stream};

fn version(token: &Value, session: &Value, info: &Value) -> Option<Value> {
    if !info.is_object() || info["source"] == "failed" || info["ok"] == false {
        return None;
    }
    let cwd = session
        .get("cwd")
        .filter(|v| v.is_string())
        .unwrap_or(&token["cwd"]);
    if token["action"] != "baseline" && *cwd != token["cwd"] {
        return None;
    }
    let changes = info.get("changes").cloned().unwrap_or(Value::Null);
    let fingerprint = if let Some(f) = info["fingerprint"].as_str() {
        f.to_owned()
    } else {
        let raw: JsValue =
            serde_json::from_value(json!([info["head"], info["files"], changes])).ok()?;
        hash(&json_stringify(&raw)?)
    };
    let mut v = json!({"cwd":cwd,"base":token["base"],"head":info["head"],"changes":changes,"fingerprint":fingerprint});
    if let Some(map) = v.as_object_mut() {
        map.retain(|k, v| k == "base" || !v.is_null())
    }
    Some(v)
}
fn ready(s: &Value) -> bool {
    s["online"] == true
        && s["state"] == "idle"
        && s["queued"] != true
        && s["pendingRequest"].is_null()
        && s["synced"] != false
}
async fn probe(
    port: &dyn Sessions,
    ctx: &WorkspaceContext,
    facts: &Snapshot,
    token: Value,
) -> Option<(String, Value)> {
    let key = token["key"].as_str()?;
    let before = facts.sessions.get(key)?;
    if !ready(before) {
        return None;
    }
    let request = json!({"key":key,"baseRef":if token["action"]=="baseline"{&Value::Null}else{&token["base"]},"fingerprint":token["action"]!="baseline","actor":format!("team:{}",token["runId"].as_str()?)});
    let info = tokio::time::timeout(Duration::from_secs(3), port.git(ctx, &request))
        .await
        .ok()?
        .ok()?;
    let after = port.snapshot(ctx).ok()?;
    if !after.synced || after.automation_paused || after.generation != facts.generation {
        return None;
    }
    let now = after.sessions.get(key)?;
    if !ready(now)
        || ["generation", "turn", "cwd", "lastActivityAt"]
            .iter()
            .any(|n| before[*n] != now[*n])
    {
        return None;
    }
    let version = version(&token, now, &info)?;
    Some((
        token["implementer"].as_str()?.to_owned(),
        json!({"token":token,"version":version,"strong":info["fingerprint"].as_str().is_some_and(|s|!s.is_empty())}),
    ))
}
pub(super) async fn refresh(
    state: &AppState,
    ctx: &WorkspaceContext,
    facts: &mut Snapshot,
    manual: Option<(&str, &str, &str)>,
) -> Result<()> {
    facts.probes.clear();
    if !facts.synced || facts.automation_paused {
        return Ok(());
    }
    let targets = state.store()?.read(ctx).await?.team_probes(manual).await?;
    if targets.is_empty() {
        return Ok(());
    }
    let sessions = state.service::<Teams>()?;
    let probes = stream::iter(targets)
        .map(|token| probe(&*sessions.0, ctx, facts, token))
        .buffer_unordered(6)
        .collect::<Vec<_>>()
        .await;
    let current = sessions.0.snapshot(ctx)?;
    if current.generation != facts.generation || !current.synced || current.automation_paused {
        return Err(core_domain::CoreError::Conflict);
    }
    for (w, p) in probes.into_iter().flatten() {
        if let Some(key) = p["token"]["key"].as_str()
            && facts.sessions.get(key) == current.sessions.get(key)
        {
            facts.probes.insert(w, p);
        }
    }
    facts.sessions = current.sessions;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::domains::teams::Reply;
    struct Live(Snapshot);
    impl Sessions for Live {
        fn snapshot(&self, _: &WorkspaceContext) -> Result<Snapshot> {
            Ok(self.0.clone())
        }
        fn publish(&self, _: &WorkspaceContext, _: &Value) -> Result<()> {
            unreachable!()
        }
        fn git<'a>(&'a self, _: &'a WorkspaceContext, request: &'a Value) -> Reply<'a> {
            Box::pin(async move {
                assert_eq!(request["actor"], "team:r");
                assert_eq!(request["fingerprint"], true);
                Ok(json!({"source":"live","head":"now","fingerprint":"checked"}))
            })
        }
        fn perform<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a WriteFence,
            _: &'a Value,
        ) -> Reply<'a> {
            unreachable!()
        }
        fn perform_device<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a WriteFence,
            _: uuid::Uuid,
            _: &'a Value,
        ) -> Reply<'a> {
            unreachable!()
        }
        fn reconcile<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Value) -> Reply<'a> {
            unreachable!()
        }
    }
    #[tokio::test]
    async fn live_queries_discard_reconnected_sessions() {
        let (ctx, _) = core_store::test_support::workspace(uuid::Uuid::new_v4(), 1);
        let mut facts = Snapshot {
            generation: Some(uuid::Uuid::new_v4()),
            synced: true,
            ..Default::default()
        };
        facts.sessions.insert(
            "d:pi:w".into(),
            json!({"state":"idle","cwd":"/src","online":true,"turn":4}),
        );
        let token =
            json!({"key":"d:pi:w","action":"review","cwd":"/src","implementer":"pi-1","runId":"r"});
        let mut port = Live(facts.clone());
        let (_, valid) = probe(&port, &ctx, &facts, token.clone()).await.unwrap();
        assert_eq!(valid["version"]["fingerprint"], "checked");
        port.0.generation = Some(uuid::Uuid::new_v4());
        assert!(probe(&port, &ctx, &facts, token).await.is_none());
    }
    #[test]
    fn failed_git_or_wrong_directory_is_not_an_accept() {
        let t = json!({"cwd":"/work","action":"review"});
        let session = json!({"cwd":"/work"});
        assert!(version(&t, &session, &json!({"source":"failed"})).is_none());
        assert!(version(&t, &json!({"cwd":"/other"}), &json!({"head":"h"})).is_none());
        let v = version(
            &t,
            &session,
            &json!({"head":"a","files":["x"],"fingerprint":"test"}),
        )
        .unwrap();
        assert_eq!(v["fingerprint"], "test");
    }
}
