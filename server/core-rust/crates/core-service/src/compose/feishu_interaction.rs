//! D19 Feishu group interaction decision client (`feishuInteraction`) matching
//! legacy `decisions.ts` + `server/decider/{service,jev}.ts`.
//! Never retries automatically; trips a 30s breaker after 3 consecutive failures.
use super::missing;
use core_domain::domains::finance::Reply;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde_json::{Map, Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use url::Url;
use zeroize::Zeroizing;

const DEFAULT_BASE_URL: &str = "https://api.typesafe.ai";
const PERSONAL_JEV_MODEL: &str = "jev-1.14.0";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_CONCURRENCY: usize = 8;
const BREAKER_THRESHOLD: u32 = 3;
const BREAKER_COOLDOWN: Duration = Duration::from_secs(30);
const TRANSLATION_MAX_CONCURRENCY: usize = 3;
const TRANSLATION_BREAKER_THRESHOLD: u32 = 11;
const TRANSLATION_BREAKER_COOLDOWN: Duration = Duration::from_secs(3600);
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const SUM_TOLERANCE: f64 = 0.1;
const EPSILON: f64 = 1e-9;

struct Account {
    key: Zeroizing<String>,
    endpoint: Url,
    client: reqwest::Client,
}

#[derive(Default)]
struct Breaker {
    failures: u32,
    resume_at: Option<(Instant, i64)>,
}

fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(super) struct FeishuInteraction {
    account: Option<Arc<Account>>,
    slots: Arc<Semaphore>,
    breaker: Arc<Mutex<Breaker>>,
}

pub(super) struct TranslationJev {
    account: Option<Arc<Account>>,
    slots: Arc<Semaphore>,
    breaker: Arc<Mutex<Breaker>>,
}

impl FeishuInteraction {
    pub(super) fn from_env(public_core: &str, workspace_core: &str) -> Self {
        let account = resolve_env_account(public_core, workspace_core);
        Self {
            account,
            slots: Arc::new(Semaphore::new(MAX_CONCURRENCY)),
            breaker: Arc::new(Mutex::new(Breaker::default())),
        }
    }

    #[cfg(test)]
    pub(super) fn with_account(key: &str, base_url: &str) -> Self {
        let account = build_account(key.to_owned(), Some(base_url), None);
        Self {
            account,
            slots: Arc::new(Semaphore::new(MAX_CONCURRENCY)),
            breaker: Arc::new(Mutex::new(Breaker::default())),
        }
    }

    pub(super) fn configured(&self) -> bool {
        self.account.is_some()
    }

    pub(super) fn judge<'a>(&'a self, input: &'a Value) -> Reply<'a, Value> {
        Box::pin(async move {
            let Some(account) = &self.account else {
                return Err(missing("D19 feishuInteraction"));
            };
            if self.cooling_down() {
                return Ok(json!({"ok": false, "reason": "overloaded"}));
            }
            let Ok(_permit) = self.slots.try_acquire() else {
                return Ok(json!({"ok": false, "reason": "overloaded"}));
            };
            let Some(wire_body) = build_wire_body(input) else {
                return Ok(json!({"ok": false, "reason": "misconfigured"}));
            };
            let has_assets = input.get("assets").is_some_and(|v| !v.is_null());
            let questions = &input["questions"];
            let outcome = tokio::time::timeout(
                REQUEST_TIMEOUT,
                send_once(account, wire_body, has_assets, questions),
            )
            .await
            .unwrap_or_else(|_| json!({"ok": false, "reason": "timeout"}));
            self.record_outcome(outcome["ok"] == true);
            Ok(outcome)
        })
    }

    fn cooling_down(&self) -> bool {
        let guard = self.breaker.lock().unwrap_or_else(|e| e.into_inner());
        guard.resume_at.is_some_and(|(at, _)| Instant::now() < at)
    }

    fn record_outcome(&self, ok: bool) {
        let mut guard = self.breaker.lock().unwrap_or_else(|e| e.into_inner());
        if ok {
            guard.failures = 0;
            guard.resume_at = None;
        } else {
            guard.failures = guard.failures.saturating_add(1);
            if guard.failures >= BREAKER_THRESHOLD {
                guard.failures = 0;
                let ms = i64::try_from(BREAKER_COOLDOWN.as_millis()).unwrap_or(30_000);
                guard.resume_at = Some((
                    Instant::now() + BREAKER_COOLDOWN,
                    now_epoch_ms().saturating_add(ms),
                ));
            }
        }
    }
}

impl TranslationJev {
    pub(super) fn from_env(workspace_core: &str) -> Self {
        Self::from_account(resolve_translation_env_account(workspace_core))
    }

    pub(super) fn for_group_work(workspace_core: &str) -> Self {
        Self::from_account(resolve_group_work_account(workspace_core, env_trimmed))
    }

    #[cfg(test)]
    pub(super) fn with_account(key: &str, base_url: &str) -> Self {
        Self::from_account(build_account(key.to_owned(), Some(base_url), None))
    }

    fn from_account(account: Option<Arc<Account>>) -> Self {
        Self {
            account,
            slots: Arc::new(Semaphore::new(TRANSLATION_MAX_CONCURRENCY)),
            breaker: Arc::new(Mutex::new(Breaker::default())),
        }
    }

    pub(super) fn configured(&self) -> bool {
        self.account.is_some()
    }

    pub(super) fn resume_at_ms(&self) -> i64 {
        let guard = self.breaker.lock().unwrap_or_else(|e| e.into_inner());
        match guard.resume_at {
            Some((at, ms)) if Instant::now() < at => ms,
            _ => 0,
        }
    }

    pub(super) async fn ask(
        &self,
        input: &Value,
        timeout: Duration,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Value {
        let Some(account) = &self.account else {
            return json!({"ok": false, "reason": "no_key"});
        };
        if cancel.is_cancelled() {
            return json!({"ok": false, "reason": "cancelled"});
        }
        if self.resume_at_ms() > 0 {
            return json!({"ok": false, "reason": "overloaded"});
        }
        let Ok(_permit) = self.slots.try_acquire() else {
            return json!({"ok": false, "reason": "overloaded"});
        };
        let Some(wire_body) = build_wire_body(input) else {
            return json!({"ok": false, "reason": "misconfigured"});
        };
        let clamped = timeout.clamp(Duration::from_millis(50), Duration::from_secs(30));
        let questions = &input["questions"];
        let outcome = tokio::select! {
            _ = cancel.cancelled() => json!({"ok": false, "reason": "cancelled"}),
            res = tokio::time::timeout(
                clamped,
                send_once(account, wire_body, false, questions),
            ) => res.unwrap_or_else(|_| json!({"ok": false, "reason": "timeout"})),
        };
        if outcome["ok"] != true && outcome["reason"] != "cancelled" {
            let mut guard = self.breaker.lock().unwrap_or_else(|e| e.into_inner());
            guard.failures = guard.failures.saturating_add(1);
            if guard.failures >= TRANSLATION_BREAKER_THRESHOLD {
                guard.failures = 0;
                let ms =
                    i64::try_from(TRANSLATION_BREAKER_COOLDOWN.as_millis()).unwrap_or(3_600_000);
                guard.resume_at = Some((
                    Instant::now() + TRANSLATION_BREAKER_COOLDOWN,
                    now_epoch_ms().saturating_add(ms),
                ));
            }
        }
        outcome
    }
}

fn env_trimmed(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn account_allowed(public_core: &str, workspace_core: &str, allowlist: Option<&str>) -> bool {
    if workspace_core.is_empty() {
        return false;
    }
    if workspace_core == public_core {
        return true;
    }
    allowlist.is_some_and(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .any(|id| id == workspace_core)
    })
}

fn resolve_env_account(public_core: &str, workspace_core: &str) -> Option<Arc<Account>> {
    let allowlist = env_trimmed("NEX_JEV_ALLOWED_CORE_IDS");
    if !account_allowed(public_core, workspace_core, allowlist.as_deref()) {
        return None;
    }
    let key = env_trimmed("TYPESAFE_API_KEY").or_else(|| env_trimmed("OMB_JEV_API_KEY"))?;
    let base = env_trimmed("TYPESAFE_JEV_BASE_URL");
    let proxy =
        env_trimmed("TYPESAFE_JEV_PROXY").or_else(|| env_trimmed("NEX_TRANSLATION_JEV_PROXY"));
    build_account(key, base.as_deref(), proxy.as_deref())
}

fn resolve_translation_account_from(
    workspace_core: &str,
    allowed_core: Option<&str>,
    primary_key: Option<String>,
    base_url: Option<&str>,
    proxy: Option<&str>,
) -> Option<Arc<Account>> {
    if workspace_core.is_empty() {
        return None;
    }
    if allowed_core != Some(workspace_core) {
        return None;
    }
    // Private transcripts require the primary TYPESAFE_API_KEY.
    let key = primary_key?;
    build_account(key, base_url, proxy)
}

fn resolve_translation_env_account(workspace_core: &str) -> Option<Arc<Account>> {
    let allowed = env_trimmed("NEX_TRANSLATION_JEV_CORE_ID");
    let key = env_trimmed("TYPESAFE_API_KEY");
    let base = env_trimmed("TYPESAFE_JEV_BASE_URL");
    let proxy = env_trimmed("NEX_TRANSLATION_JEV_PROXY");
    resolve_translation_account_from(
        workspace_core,
        allowed.as_deref(),
        key,
        base.as_deref(),
        proxy.as_deref(),
    )
}

// A CLI translation grant or Feishu allowlist cannot authorize native group text.
fn resolve_group_work_account(
    workspace_core: &str,
    get: impl Fn(&str) -> Option<String>,
) -> Option<Arc<Account>> {
    let allowed = get("NEX_GROUP_WORK_JEV_CORE_ID")?;
    resolve_translation_account_from(
        workspace_core,
        Some(&allowed),
        get("TYPESAFE_API_KEY"),
        get("TYPESAFE_JEV_BASE_URL").as_deref(),
        get("TYPESAFE_JEV_PROXY").as_deref(),
    )
}

fn jev_endpoint(base_url: Option<&str>) -> Option<Url> {
    let root = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_BASE_URL)
        .trim_end_matches('/');
    let url = Url::parse(&format!("{root}/v1/systemone")).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.scheme() {
        "https" => Some(url),
        "http" => {
            let host = url.host_str()?;
            matches!(host, "127.0.0.1" | "localhost" | "[::1]").then_some(url)
        }
        _ => None,
    }
}

fn build_account(key: String, base_url: Option<&str>, proxy: Option<&str>) -> Option<Arc<Account>> {
    let endpoint = jev_endpoint(base_url)?;
    let builder = if let Some(proxy_url) = proxy {
        let cfg =
            core_domain::outbound::ProxyConfig::from_parts(Some(proxy_url), Some(proxy_url), None);
        if !cfg.has_proxy() {
            return None;
        }
        cfg.client_builder()
    } else {
        core_domain::outbound::client_builder()
    };
    let client = builder.build().ok()?;
    Some(Arc::new(Account {
        key: Zeroizing::new(key),
        endpoint,
        client,
    }))
}

fn build_wire_body(input: &Value) -> Option<Value> {
    let questions = input["questions"].as_object()?;
    if questions.is_empty() {
        return None;
    }
    let mut wire = Map::new();
    for (id, q) in questions {
        let instructions = q["instructions"].as_str()?;
        let item = match q["type"].as_str()? {
            "choice" => {
                let options = q["options"].as_object()?;
                if !(2..=255).contains(&options.len()) {
                    return None;
                }
                json!({
                    "type": "choice",
                    "instructions": instructions,
                    "criteria": Value::Object(options.clone()),
                })
            }
            "score" => {
                let levels = q["levels"].as_array()?;
                if !(2..=10).contains(&levels.len()) {
                    return None;
                }
                json!({
                    "type": "score",
                    "instructions": instructions,
                    "criteria": Value::Array(levels.clone()),
                })
            }
            "yesno" => {
                let mut obj = Map::new();
                obj.insert("type".into(), json!("noul"));
                obj.insert("instructions".into(), json!(instructions));
                let yes = q["criteria"]["yes"].as_str().filter(|s| !s.is_empty());
                let no = q["criteria"]["no"].as_str().filter(|s| !s.is_empty());
                if yes.is_some() || no.is_some() {
                    let mut c = Map::new();
                    if let Some(y) = yes {
                        c.insert("true".into(), json!(y));
                    }
                    if let Some(n) = no {
                        c.insert("false".into(), json!(n));
                    }
                    obj.insert("criteria".into(), Value::Object(c));
                }
                Value::Object(obj)
            }
            _ => return None,
        };
        wire.insert(id.clone(), item);
    }
    let mut body = json!({
        "state": input["state"],
        "model": PERSONAL_JEV_MODEL,
        "questions": Value::Object(wire),
    });
    if let Some(assets) = input.get("assets").filter(|v| !v.is_null()) {
        body["assets"] = assets.clone();
    }
    Some(body)
}

fn is_prob(v: &Value) -> Option<f64> {
    v.as_f64()
        .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
}

fn parse_choice(raw: &Value, question: &Value) -> Option<Value> {
    if raw["type"] != "choice" {
        return None;
    }
    let offered = question["options"].as_object()?;
    let choice = raw["choice"].as_str()?;
    if !offered.contains_key(choice) {
        return None;
    }
    let raw_probs = raw["probabilities"].as_object()?;
    if raw_probs.len() != offered.len() {
        return None;
    }
    let mut probs = Map::new();
    let mut sum = 0.0;
    let mut p_top = 0.0;
    let mut runner_up = 0.0_f64;
    for (k, v) in raw_probs {
        if !offered.contains_key(k) {
            return None;
        }
        let p = is_prob(v)?;
        sum += p;
        if k == choice {
            p_top = p;
        } else if p > runner_up {
            runner_up = p;
        }
        probs.insert(k.clone(), json!(p));
    }
    if (sum - 1.0).abs() > SUM_TOLERANCE || p_top + EPSILON < runner_up {
        return None;
    }
    Some(json!({
        "type": "choice",
        "choice": choice,
        "pTop": p_top,
        "margin": (p_top - runner_up).max(0.0),
        "probabilities": Value::Object(probs),
    }))
}

fn parse_score(raw: &Value, question: &Value) -> Option<Value> {
    if raw["type"] != "score" {
        return None;
    }
    let levels = question["levels"].as_array()?.len();
    let score = raw["score"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= -EPSILON && *n <= (levels - 1) as f64 + EPSILON)?;
    let raw_probs = raw["probabilities"].as_object()?;
    let mut probs = vec![0.0; levels];
    for (k, v) in raw_probs {
        let index: usize = k.parse().ok()?;
        if index >= levels || index.to_string() != *k {
            return None;
        }
        probs[index] = is_prob(v)?;
    }
    let sum: f64 = probs.iter().sum();
    if (sum - 1.0).abs() > SUM_TOLERANCE {
        return None;
    }
    let level = probs
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
        .map_or(0, |(idx, _)| idx);
    Some(json!({
        "type": "score",
        "score": score,
        "level": level,
        "probabilities": probs,
    }))
}

fn parse_yesno(raw: &Value) -> Option<Value> {
    if raw["type"] != "noul" {
        return None;
    }
    let p = is_prob(&raw["noul"])?;
    Some(json!({"type": "yesno", "p": p}))
}

fn parse_jev_response(body: &Value, questions: &Value) -> Option<Value> {
    let raw_answers = body["answers"].as_object()?;
    let q_map = questions.as_object()?;
    let mut parsed = Map::new();
    for (id, q) in q_map {
        let raw = raw_answers.get(id)?;
        let answer = match q["type"].as_str()? {
            "choice" => parse_choice(raw, q)?,
            "score" => parse_score(raw, q)?,
            "yesno" => parse_yesno(raw)?,
            _ => return None,
        };
        parsed.insert(id.clone(), answer);
    }
    Some(json!({
        "ok": true,
        "provider": "jev",
        "answers": Value::Object(parsed),
    }))
}

async fn send_once(
    account: &Account,
    wire_body: Value,
    has_assets: bool,
    questions: &Value,
) -> Value {
    let bearer = Zeroizing::new(format!("Bearer {}", account.key.as_str()));
    let Ok(mut auth) = HeaderValue::from_str(bearer.as_str()) else {
        return json!({"ok": false, "reason": "misconfigured"});
    };
    auth.set_sensitive(true);
    let mut builder = account
        .client
        .post(account.endpoint.clone())
        .header(AUTHORIZATION, auth)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .body(wire_body.to_string());
    if has_assets {
        builder = builder.header("TypeSafe-Danger-Zone-Images", "true");
    }
    let Ok(mut response) = builder.send().await else {
        return json!({"ok": false, "reason": "unreachable"});
    };
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let reason = match status {
            401 | 403 => "rejected",
            429 => "rate_limited",
            503 | 529 => "overloaded",
            _ => "http_error",
        };
        return json!({"ok": false, "reason": reason, "status": status});
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    return json!({"ok": false, "reason": "malformed"});
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => return json!({"ok": false, "reason": "unreachable"}),
        }
    }
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        return json!({"ok": false, "reason": "malformed"});
    };
    parse_jev_response(&body, questions)
        .unwrap_or_else(|| json!({"ok": false, "reason": "malformed"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use core_domain::{
        CoreError,
        domains::{
            feishu::jev,
            shared_feishu::{digest, source},
            vault::VaultKey,
        },
        legacy_crypto::WorkspaceCipher,
    };
    use core_store::{
        Store, WriteTx,
        domains::runtime::bridge::Workspace,
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };
    use core_wire::{
        domains::shared_feishu::{Delivery, Outcome, Scope},
        internal::{RouteTarget, Target},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn feishu_interaction_judges_via_stub_and_trips_breaker_without_retrying() {
        let unconfigured = FeishuInteraction {
            account: None,
            slots: Arc::new(Semaphore::new(MAX_CONCURRENCY)),
            breaker: Arc::new(Mutex::new(Breaker::default())),
        };
        assert!(!unconfigured.configured());
        assert!(unconfigured.judge(&json!({})).await.is_err());

        let calls = Arc::new(AtomicUsize::new(0));
        let hit = calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                "/v1/systemone",
                post(move |Json(body): Json<Value>| {
                    let hit = hit.clone();
                    async move {
                        let n = hit.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(body["model"], PERSONAL_JEV_MODEL);
                        if n == 0 {
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "answers": {
                                        "recipient": {
                                            "type": "choice",
                                            "choice": "assistant",
                                            "probabilities": {
                                                "assistant": 0.85,
                                                "group": 0.05,
                                                "others": 0.05,
                                                "unclear": 0.05
                                            }
                                        },
                                        "wantsSilence": {"type": "noul", "noul": 0.02},
                                        "needsAnswer": {"type": "noul", "noul": 0.9},
                                        "named": {"type": "noul", "noul": 0.8},
                                        "followup": {"type": "noul", "noul": 0.1},
                                        "banter": {"type": "noul", "noul": 0.05}
                                    }
                                })),
                            )
                        } else {
                            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})))
                        }
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });

        let client = FeishuInteraction::with_account("SYNTHETIC_JEV_KEY", &base);
        assert!(client.configured());
        let gate_input = jev::gate(&json!({
            "groupName": "研发群",
            "assistantName": "助手",
            "aliases": [],
            "config": jev::defaults(),
            "currentMessage": {"text": "助手帮我查一下"},
            "recentMessages": []
        }));
        let res = client.judge(&gate_input).await.unwrap();
        assert_eq!(res["ok"], true);
        let parsed = jev::scores(res).unwrap();
        assert_eq!(jev::wake(&parsed, &jev::defaults(), None), (true, "named"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 3 consecutive failures trip the circuit breaker; 4th call never hits the stub.
        for _ in 0..3 {
            let fail = client.judge(&gate_input).await.unwrap();
            assert_eq!(fail["ok"], false);
            assert_eq!(fail["reason"], "overloaded");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        let short_circuit = client.judge(&gate_input).await.unwrap();
        assert_eq!(short_circuit["ok"], false);
        assert_eq!(short_circuit["reason"], "overloaded");
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        server.abort();
    }

    const CHANNEL_INPUT: &str = r#"
        INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
          VALUES(app.current_wid(),'task-1','b','owner','owner-task:task-1');
        INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'b','local-owner');
        INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
          VALUES(app.current_wid(),'conv','b','private','{"channel":"feishu","appId":"app-1","chatId":"chat-p2p","chatType":"p2p"}',1);
        INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
          VALUES(app.current_wid(),'in','personal','b','local-owner',1,'user','message','agent-input:b:feishu:1','hello',1,'conv','task-1');
        INSERT INTO app.agent_topic_inputs(wid,bot_id,client_id,request_hash,conversation_id,message_id,content,session_id,status,task_id)
          VALUES(app.current_wid(),'b','feishu:1','r','conv','in','hello','desktop-owner','accepted','task-1');
        INSERT INTO app.personal_feishu_messages(wid,message_id,app_id,chat_id,chat_type,sender_open_id,created_at,state,task_id,conversation_id,client_id,input_message_id,receiver_instance)
          SELECT app.current_wid(),'msg-1','app-1','chat-p2p','p2p','alice',1,'routed','task-1','conv','feishu:1','in',receiver_instance
          FROM app.personal_feishu_apps WHERE app_id='app-1';
    "#;

    #[tokio::test]
    async fn feishu_direct_approval_owner_only_once_and_runs_d09() {
        isolated(|db| async move {
            let store = db.store().await;
            let (ctx, _) = workspace(db.wid, 1);
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let ok_args = json!({"action": "skill.delete", "skillId": "skill-1"});
            let ok_env = core_domain::legacy_digest::canonical(&json!({
                "version": 1,
                "callId": "call-ok",
                "botId": "b",
                "taskId": "task-1",
                "capability": "skill.delete",
                "targetId": "skill-1",
                "arguments": ok_args,
            }));
            let digest_hex = core_domain::legacy_digest::hash(&ok_env);
            let ok_args_json = ok_args.to_string();
            let ok_snapshot = json!({
                "channel": "feishu",
                "public": false,
                "policyVersion": 1,
                "modeVersion": 0,
                "resourceVersion": 0,
                "requireApproval": true,
                "vaultVersions": {},
                "secretOriginMismatch": false,
                "rememberDisabled": false,
            })
            .to_string();
            let secret_digest = "b".repeat(64);
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships(wid,workspace_id,user_id,status)
                       VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                       VALUES(app.current_wid(),'desktop-owner','personal','local-owner','local',9007199254740991,1);
                     INSERT INTO app.bots(wid,id,owner_user_id,status)
                       VALUES(app.current_wid(),'b','local-owner','active');
                     INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
                       VALUES(app.current_wid(),'b','personal','local-owner','{{\"inheritDefaults\":true}}','ask',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                       VALUES(app.current_wid(),'conv','b','local-owner','open','personal');
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,
                       storage_key,sdk_version,format_version,status,created_at)
                       VALUES(app.current_wid(),'rs','personal','local-owner','conv','b','rs','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,authorized_session_id,status,created_at,deadline_at)
                       VALUES(app.current_wid(),'task-1','personal','b','local-owner','conv','desktop-owner','awaiting_approval',1,9007199254740991);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
                       runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,
                       model_id,status,started_at)
                       VALUES(app.current_wid(),'run-1','task-1','personal','local-owner','conv','b',
                         'rs',1,'w','c',1,'m','active',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
                       bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,
                       target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
                       VALUES
                         (app.current_wid(),'call-ok','task-1','run-1','personal','local-owner','conv','b','rs','e1','p1',
                          'skill.delete','1','connector','skill-1','{ok_args_json}','{ok_env}','{digest_hex}','awaiting_approval','{ok_snapshot}',2),
                         (app.current_wid(),'call-secret','task-1','run-1','personal','local-owner','conv','b','rs','e2','p2',
                          'secret.read','1','connector','conn-1','{{\"action\":\"secret.read\"}}','{{}}','{secret_digest}','awaiting_approval','{{}}',3);
                     INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
                       VALUES
                         (app.current_wid(),'apr-ok','call-ok','personal','local-owner','{digest_hex}',1,'pending',2,9007199254740991),
                         (app.current_wid(),'apr-sec','call-secret','personal','local-owner','{secret_digest}',1,'pending',3,9007199254740991);
                     INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at)
                       VALUES(app.current_wid(),'conn-f','feishu','','http','feishu',1);
                     INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,owner_open_id,app_secret,bot_id,created_at)
                       VALUES(app.current_wid(),'conn-f','app-1','feishu','alice','enc','b',1);
                     INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id,enabled)
                       VALUES(app.current_wid(),'app-1','chat-p2p','p2p','alice',1);
                     {CHANNEL_INPUT}"
                ),
            )
            .await;

            let vault = Arc::new(VaultKey::from_root(&[5; 32], None).unwrap());
            let auth = Arc::new(crate::domains::identity::WorkspaceAuth {
                store: store.clone(),
                wid: db.wid,
                epoch: 1,
                incoming: core_domain::domains::identity::Key::new(
                    &core_domain::domains::identity::random::<32>().unwrap(),
                )
                .unwrap(),
                outgoing: core_domain::domains::identity::Key::new(
                    &core_domain::domains::identity::random::<32>().unwrap(),
                )
                .unwrap(),
                endpoint: crate::domains::identity::EdgeEndpoint::Loopback(
                    "127.0.0.1:1".parse().unwrap(),
                ),
            });
            let links = Arc::new(
                super::super::adapters::Links::new(
                    auth,
                    "http://127.0.0.1:1".into(),
                    Arc::new(WorkspaceCipher::from_root(&[5; 32], None).unwrap()),
                    store.clone(),
                )
                .unwrap(),
            );
            let ws = Workspace {
                bots: links,
                tools: Arc::new(super::super::tools::Registry::new().unwrap()),
                origin: "http://127.0.0.1:1".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(WorkspaceCipher::from_root(&[5; 32], None).unwrap()),
                vault: vault.clone(),
                zone: "Asia/Shanghai".into(),
                allowed_private_model_hosts: vec![],
            };

            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let caller = tx.tool_caller("task-1").await.unwrap();
            assert_eq!(caller.channel, Some("feishu"));
            assert_eq!(caller.source, core_domain::domains::runtime::source::Source::ChannelOwner);
            assert!(!caller.public);
            assert_eq!(tx.scan_feishu_approvals(&ws, &vault).await.unwrap(), 2);
            // Mark the non-secret approval card as sent.
            let ok_part = tx.claim_feishu_part().await.unwrap().unwrap();
            let ok_part = if ok_part.part.source_key == "approval:apr-ok" {
                ok_part
            } else {
                tx.claim_feishu_part().await.unwrap().unwrap()
            };
            assert_eq!(ok_part.part.source_key, "approval:apr-ok");
            tx.settle_feishu(
                &ok_part,
                &Outcome {
                    state: "sent".into(),
                    message_id: Some("om_card_1".into()),
                    evidence: None,
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            // Secret approval card must have no interactive action buttons.
            let sec_card: String = sqlx::query_scalar(
                "SELECT content FROM app.feishu_delivery_parts WHERE wid=$1 AND source_key='approval:apr-sec'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(!sec_card.contains("\"actions\""));

            let make_click = |actor: &str, msg_id: &str, decision: &str| {
                let scope = Scope {
                    app_id: "app-1".into(),
                    tenant_key: "t".into(),
                    chat_id: "chat-p2p".into(),
                    actor_open_id: actor.into(),
                    group: false,
                    binding_version: 0,
                    identity_version: 0,
                };
                let mut d = Delivery {
                    source_key: source(&scope, "card", msg_id),
                    destination: RouteTarget {
                        wid: db.wid,
                        target: Target::Workspace,
                    },
                    scope,
                    message_id: msg_id.into(),
                    kind: "card".into(),
                    event: json!({
                        "context": {"open_message_id": "om_card_1"},
                        "operator": {"open_id": actor},
                        "action": {"value": {"kind": "approval", "id": "apr-ok", "hash": digest_hex, "decision": decision}}
                    }),
                    digest: String::new(),
                };
                d.digest = digest(&d);
                d
            };

            // 1. Non-owner click must be rejected; approval remains pending.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(
                tx.accept_feishu(None, &make_click("bob", "click-bob", "allow"), &ws)
                    .await
                    .err(),
                Some(CoreError::Forbidden)
            );
            drop(tx);

            // 2. Bound owner approves -> D09 transitions approval and tool_call.
            let click1 = make_click("alice", "click-1", "allow");
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let receipt1 = tx.accept_feishu(None, &click1, &ws).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(
                receipt1.response,
                Some(json!({"toast": {"type": "success", "content": "已同意"}}))
            );
            let (apr_status, call_status): (String, String) = sqlx::query_as(
                "SELECT a.status, c.status FROM app.approvals a
                 JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id)
                 WHERE a.wid=$1 AND a.id='apr-ok'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!((apr_status.as_str(), call_status.as_str()), ("approved", "ready"));

            // 3. Replaying the exact same click returns the original receipt.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let replay = tx.accept_feishu(None, &click1, &ws).await.unwrap();
            assert_eq!(replay.receipt_id, receipt1.receipt_id);
            tx.commit().await.unwrap();

            // 4. Clicking the same card a second time (new event id, opposite decision) fails cleanly and does not flip state.
            let click2 = make_click("alice", "click-2", "deny");
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let receipt2 = tx.accept_feishu(None, &click2, &ws).await.unwrap();
            tx.commit().await.unwrap();
            assert_eq!(
                receipt2.response.as_ref().and_then(|v| v["toast"]["type"].as_str()),
                Some("error")
            );
            let still_approved: String = sqlx::query_scalar(
                "SELECT status FROM app.approvals WHERE wid=$1 AND id='apr-ok'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(still_approved, "approved");
        })
        .await;
    }

    struct DeviceTestTools(super::super::tools::Registry);
    impl core_store::domains::runtime::bridge::ToolBindings for DeviceTestTools {
        fn rule(&self, name: &str) -> Option<core_store::domains::runtime::bridge::ToolRule> {
            if name == "device.exec" {
                Some(core_store::domains::runtime::bridge::ToolRule {
                    remote: true,
                    scope: core_store::domains::runtime::bridge::ToolScope::Task,
                    gate: core_store::domains::runtime::bridge::ToolGate::Standard,
                })
            } else {
                self.0.rule(name)
            }
        }
        fn local<'a>(
            &'a self,
            w: &'a Workspace,
            tx: &'a mut core_store::postgres::PgWrite,
            c: core_store::domains::runtime::bridge::ToolContext<'a>,
        ) -> core_domain::domains::conversations::Pending<
            'a,
            Option<core_wire::runner::v1::ToolResult>,
        > {
            self.0.local(w, tx, c)
        }
        fn outbound<'a>(
            &'a self,
            w: &'a Workspace,
            tx: &'a mut core_store::postgres::PgWrite,
            op: &'a core_domain::domains::runtime::Operation,
        ) -> core_domain::domains::conversations::Pending<
            'a,
            Option<core_domain::domains::runtime::Outbound>,
        > {
            self.0.outbound(w, tx, op)
        }
        fn dispatch<'a>(
            &'a self,
            op: &'a core_domain::domains::runtime::Operation,
            call: &'a core_domain::ports::Call,
        ) -> core_domain::domains::conversations::Pending<'a, core_domain::domains::runtime::Dispatch>
        {
            self.0.dispatch(op, call)
        }
    }

    #[tokio::test]
    async fn feishu_device_approval_reads_local_version_and_rejects_grant_drift() {
        isolated(|db| async move {
            let store = db.store().await;
            let (ctx, _) = workspace(db.wid, 1);
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let args = json!({"action": "device.exec", "deviceId": "dev-1", "command": "ls"});
            let args_json = args.to_string();
            let mk_call = |call_id: &str| {
                let env = core_domain::legacy_digest::canonical(&json!({
                    "version": 1,
                    "callId": call_id,
                    "botId": "b",
                    "taskId": "task-1",
                    "capability": "device.exec",
                    "targetId": "dev-1",
                    "arguments": args,
                }));
                let digest_hex = core_domain::legacy_digest::hash(&env);
                (env, digest_hex)
            };
            let (env_v3, hash_v3) = mk_call("call-v3");
            let (env_leg, hash_leg) = mk_call("call-leg");
            let (env_drift, hash_drift) = mk_call("call-drift");
            let snap_v3 = json!({
                "channel": "feishu",
                "public": false,
                "policyVersion": 1,
                "modeVersion": 0,
                "resourceVersion": 3,
                "localVersion": 3,
                "requireApproval": true,
                "vaultVersions": {},
                "secretOriginMismatch": false,
                "rememberDisabled": false,
            })
            .to_string();
            let snap_leg = json!({
                "channel": "feishu",
                "public": false,
                "policyVersion": 1,
                "modeVersion": 0,
                "resourceVersion": 3,
                "localPolicyVersion": 3,
                "requireApproval": true,
                "vaultVersions": {},
                "secretOriginMismatch": false,
                "rememberDisabled": false,
            })
            .to_string();
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships(wid,workspace_id,user_id,status)
                       VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                       VALUES(app.current_wid(),'desktop-owner','personal','local-owner','local',9007199254740991,1);
                     INSERT INTO app.bots(wid,id,owner_user_id,status)
                       VALUES(app.current_wid(),'b','local-owner','active');
                     INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
                       VALUES(app.current_wid(),'b','personal','local-owner','{{\"inheritDefaults\":true}}','ask',1);
                     INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version)
                       VALUES(app.current_wid(),'dev-1','personal','local-owner','测试机','macos','1','bound','[]',1,1);
                     INSERT INTO app.device_local_grants(wid,device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at)
                       VALUES(app.current_wid(),'dev-1','shared','personal','local-owner',3,'{{}}','active',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                       VALUES(app.current_wid(),'conv','b','local-owner','open','personal');
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,
                       storage_key,sdk_version,format_version,status,created_at)
                       VALUES(app.current_wid(),'rs','personal','local-owner','conv','b','rs','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,authorized_session_id,status,created_at,deadline_at)
                       VALUES(app.current_wid(),'task-1','personal','b','local-owner','conv','desktop-owner','awaiting_approval',1,9007199254740991);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
                       runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,
                       model_id,status,started_at)
                       VALUES(app.current_wid(),'run-1','task-1','personal','local-owner','conv','b',
                         'rs',1,'w','c',1,'m','active',1);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
                       bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,
                       target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
                       VALUES
                         (app.current_wid(),'call-v3','task-1','run-1','personal','local-owner','conv','b','rs','e1','p1',
                          'device.exec','1','device','dev-1','{args_json}','{env_v3}','{hash_v3}','awaiting_approval','{snap_v3}',2),
                         (app.current_wid(),'call-leg','task-1','run-1','personal','local-owner','conv','b','rs','e2','p2',
                          'device.exec','1','device','dev-1','{args_json}','{env_leg}','{hash_leg}','awaiting_approval','{snap_leg}',3),
                         (app.current_wid(),'call-drift','task-1','run-1','personal','local-owner','conv','b','rs','e3','p3',
                          'device.exec','1','device','dev-1','{args_json}','{env_drift}','{hash_drift}','awaiting_approval','{snap_v3}',4);
                     INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
                       VALUES
                         (app.current_wid(),'apr-v3','call-v3','personal','local-owner','{hash_v3}',1,'pending',2,9007199254740991),
                         (app.current_wid(),'apr-leg','call-leg','personal','local-owner','{hash_leg}',1,'pending',3,9007199254740991),
                         (app.current_wid(),'apr-drift','call-drift','personal','local-owner','{hash_drift}',1,'pending',4,9007199254740991);
                     INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at)
                       VALUES(app.current_wid(),'conn-f','feishu','','http','feishu',1);
                     INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,owner_open_id,app_secret,bot_id,created_at)
                       VALUES(app.current_wid(),'conn-f','app-1','feishu','alice','enc','b',1);
                     INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id,enabled)
                       VALUES(app.current_wid(),'app-1','chat-p2p','p2p','alice',1);
                     {CHANNEL_INPUT}"
                ),
            )
            .await;

            let vault = Arc::new(VaultKey::from_root(&[6; 32], None).unwrap());
            let auth = Arc::new(crate::domains::identity::WorkspaceAuth {
                store: store.clone(),
                wid: db.wid,
                epoch: 1,
                incoming: core_domain::domains::identity::Key::new(
                    &core_domain::domains::identity::random::<32>().unwrap(),
                )
                .unwrap(),
                outgoing: core_domain::domains::identity::Key::new(
                    &core_domain::domains::identity::random::<32>().unwrap(),
                )
                .unwrap(),
                endpoint: crate::domains::identity::EdgeEndpoint::Loopback(
                    "127.0.0.1:1".parse().unwrap(),
                ),
            });
            let links = Arc::new(
                super::super::adapters::Links::new(
                    auth,
                    "http://127.0.0.1:1".into(),
                    Arc::new(WorkspaceCipher::from_root(&[6; 32], None).unwrap()),
                    store.clone(),
                )
                .unwrap(),
            );
            let ws = Workspace {
                bots: links,
                tools: Arc::new(DeviceTestTools(super::super::tools::Registry::new().unwrap())),
                origin: "http://127.0.0.1:1".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(WorkspaceCipher::from_root(&[6; 32], None).unwrap()),
                vault: vault.clone(),
                zone: "Asia/Shanghai".into(),
                allowed_private_model_hosts: vec![],
            };

            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(tx.scan_feishu_approvals(&ws, &vault).await.unwrap(), 3);
            let mut card_ids = std::collections::HashMap::new();
            for i in 1..=3 {
                let part = tx.claim_feishu_part().await.unwrap().unwrap();
                let mid = format!("om_dev_{i}");
                card_ids.insert(part.part.source_key.clone(), mid.clone());
                tx.settle_feishu(
                    &part,
                    &Outcome {
                        state: "sent".into(),
                        message_id: Some(mid),
                        evidence: None,
                    },
                )
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();

            let make_click = |card_mid: &str, msg_id: &str, apr_id: &str, hash_val: &str| {
                let scope = Scope {
                    app_id: "app-1".into(),
                    tenant_key: "t".into(),
                    chat_id: "chat-p2p".into(),
                    actor_open_id: "alice".into(),
                    group: false,
                    binding_version: 0,
                    identity_version: 0,
                };
                let mut d = Delivery {
                    source_key: source(&scope, "card", msg_id),
                    destination: RouteTarget {
                        wid: db.wid,
                        target: Target::Workspace,
                    },
                    scope,
                    message_id: msg_id.into(),
                    kind: "card".into(),
                    event: json!({
                        "context": {"open_message_id": card_mid},
                        "operator": {"open_id": "alice"},
                        "action": {"value": {"kind": "approval", "id": apr_id, "hash": hash_val, "decision": "allow"}}
                    }),
                    digest: String::new(),
                };
                d.digest = digest(&d);
                d
            };

            // 1. Modern snapshot (`localVersion`) matches device_local_grants.policy_version -> approved.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let r1 = tx
                .accept_feishu(
                    None,
                    &make_click(&card_ids["approval:apr-v3"], "dev-click-1", "apr-v3", &hash_v3),
                    &ws,
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert_eq!(r1.response, Some(json!({"toast": {"type": "success", "content": "已同意"}})));

            // 2. Current snapshot using the equivalent alias (`localPolicyVersion`) also matches policy_version -> approved.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let r2 = tx
                .accept_feishu(
                    None,
                    &make_click(&card_ids["approval:apr-leg"], "dev-click-2", "apr-leg", &hash_leg),
                    &ws,
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert_eq!(r2.response, Some(json!({"toast": {"type": "success", "content": "已同意"}})));

            // 3. Grant version drift (3 -> 4) rejects approval and keeps it pending.
            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.device_local_grants SET policy_version=4 WHERE wid=app.current_wid() AND device_id='dev-1'",
            )
            .await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let r3 = tx
                .accept_feishu(
                    None,
                    &make_click(
                        &card_ids["approval:apr-drift"],
                        "dev-click-3",
                        "apr-drift",
                        &hash_drift,
                    ),
                    &ws,
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert_eq!(
                r3.response.as_ref().and_then(|v| v["toast"]["type"].as_str()),
                Some("error")
            );
            assert!(!r3.response.as_ref().unwrap()["toast"]["content"].as_str().unwrap().contains("密钥"));
            let statuses: Vec<(String, String)> = sqlx::query_as(
                "SELECT id, status FROM app.approvals WHERE wid=$1 ORDER BY id",
            )
            .bind(db.wid)
            .fetch_all(&db.admin)
            .await
            .unwrap();
            assert_eq!(
                statuses,
                vec![
                    ("apr-drift".into(), "pending".into()),
                    ("apr-leg".into(), "approved".into()),
                    ("apr-v3".into(), "approved".into()),
                ]
            );
        })
        .await;
    }

    #[test]
    fn jev_allowlist_and_proxy_policy_enforce_workspace_isolation() {
        assert!(account_allowed("core-main", "core-main", None));
        assert!(account_allowed("core-main", "core-main", Some("ws-canary")));
        assert!(!account_allowed("core-main", "ws-canary", None));
        assert!(!account_allowed(
            "core-main",
            "ws-canary",
            Some("core-main")
        ));
        assert!(account_allowed(
            "core-main",
            "ws-canary",
            Some("ws-other, ws-canary")
        ));
        assert!(!account_allowed("core-main", "", Some("")));

        assert!(
            build_account(
                "SYNTHETIC_JEV_KEY".into(),
                Some("https://api.typesafe.ai"),
                Some("socks5://127.0.0.1:12001"),
            )
            .is_none()
        );
        assert!(
            build_account(
                "SYNTHETIC_JEV_KEY".into(),
                Some("http://127.0.0.1:18999"),
                Some("http://127.0.0.1:12001"),
            )
            .is_some()
        );

        let breaker_client = FeishuInteraction {
            account: None,
            slots: Arc::new(Semaphore::new(MAX_CONCURRENCY)),
            breaker: Arc::new(Mutex::new(Breaker::default())),
        };
        for _ in 0..BREAKER_THRESHOLD {
            breaker_client.record_outcome(false);
        }
        let guard = breaker_client.breaker.lock().unwrap();
        assert_eq!(guard.failures, 0);
        assert!(guard.resume_at.is_some());
    }

    #[tokio::test]
    async fn feishu_group_approval_delivers_once_to_owner_p2p_without_cross_audience_alias_and_blocks_after_revoke()
     {
        isolated(|db| async move {
            let store = db.store().await;
            let (ctx, _) = workspace(db.wid, 1);
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let args = json!({"action": "skill.delete", "skillId": "skill-1"});
            let args_json = args.to_string();
            let mk_call = |call_id: &str, task_id: &str| {
                let env = core_domain::legacy_digest::canonical(&json!({
                    "version": 1,
                    "callId": call_id,
                    "botId": "b",
                    "taskId": task_id,
                    "capability": "skill.delete",
                    "targetId": "skill-1",
                    "arguments": args,
                }));
                let digest_hex = core_domain::legacy_digest::hash(&env);
                (env, digest_hex)
            };
            let (env_grp, hash_grp) = mk_call("call-grp", "task-grp");
            let (env_p2p, hash_p2p) = mk_call("call-p2p", "task-p2p");
            let snap_grp = json!({
                "channel": "feishu",
                "public": true,
                "policyVersion": 1,
                "modeVersion": 0,
                "resourceVersion": 0,
                "requireApproval": true,
                "vaultVersions": {},
                "secretOriginMismatch": false,
                "rememberDisabled": false,
            })
            .to_string();
            let snap_p2p = json!({
                "channel": "feishu",
                "public": false,
                "policyVersion": 1,
                "modeVersion": 0,
                "resourceVersion": 0,
                "requireApproval": true,
                "vaultVersions": {},
                "secretOriginMismatch": false,
                "rememberDisabled": false,
            })
            .to_string();
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                     INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships(wid,workspace_id,user_id,status)
                       VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                       VALUES(app.current_wid(),'desktop-owner','personal','local-owner','local',9007199254740991,1);
                     INSERT INTO app.bots(wid,id,owner_user_id,status)
                       VALUES(app.current_wid(),'b','local-owner','active');
                     INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
                       VALUES(app.current_wid(),'b','personal','local-owner','{{\"inheritDefaults\":true}}','ask',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
                       VALUES
                         (app.current_wid(),'conv-grp','b','local-owner','open','personal'),
                         (app.current_wid(),'conv-p2p','b','local-owner','open','personal');
                     INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,
                       storage_key,sdk_version,format_version,status,created_at)
                       VALUES
                         (app.current_wid(),'rs-grp','personal','local-owner','conv-grp','b','rs-grp','1','1','active',1),
                         (app.current_wid(),'rs-p2p','personal','local-owner','conv-p2p','b','rs-p2p','1','1','active',1);
                     INSERT INTO app.tasks(wid,id,workspace_id,bot_id,owner_user_id,conversation_id,authorized_session_id,status,created_at,deadline_at)
                       VALUES
                         (app.current_wid(),'task-grp','personal','b','local-owner','conv-grp','desktop-owner','awaiting_approval',1,9007199254740991),
                         (app.current_wid(),'task-p2p','personal','b','local-owner','conv-p2p','desktop-owner','awaiting_approval',2,9007199254740991);
                     INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
                       runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,
                       model_id,status,started_at)
                       VALUES
                         (app.current_wid(),'run-grp','task-grp','personal','local-owner','conv-grp','b','rs-grp',1,'w','c',1,'m','active',1),
                         (app.current_wid(),'run-p2p','task-p2p','personal','local-owner','conv-p2p','b','rs-p2p',1,'w','c',1,'m','active',2);
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
                       bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,
                       target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
                       VALUES
                         (app.current_wid(),'call-grp','task-grp','run-grp','personal','local-owner','conv-grp','b','rs-grp','e1','p1',
                          'skill.delete','1','connector','skill-1','{args_json}','{env_grp}','{hash_grp}','awaiting_approval','{snap_grp}',2),
                         (app.current_wid(),'call-p2p','task-p2p','run-p2p','personal','local-owner','conv-p2p','b','rs-p2p','e2','p2',
                          'skill.delete','1','connector','skill-1','{args_json}','{env_p2p}','{hash_p2p}','awaiting_approval','{snap_p2p}',3);
                     INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
                       VALUES
                         (app.current_wid(),'apr-grp','call-grp','personal','local-owner','{hash_grp}',1,'pending',2,9007199254740991),
                         (app.current_wid(),'apr-p2p','call-p2p','personal','local-owner','{hash_p2p}',1,'pending',3,9007199254740991);
                     INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at)
                       VALUES(app.current_wid(),'conn-f','feishu','','http','feishu',1);
                     INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,owner_open_id,app_secret,bot_id,created_at)
                       VALUES(app.current_wid(),'conn-f','app-1','feishu','alice','enc','b',1);
                     INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id,enabled)
                       VALUES
                         (app.current_wid(),'app-1','chat-p2p','p2p','alice',1),
                         (app.current_wid(),'app-1','chat-grp','group','alice',1);
                     INSERT INTO app.feishu_group_settings(wid,app_id,chat_id,name,kind,trigger,in_group,updated_at)
                       VALUES(app.current_wid(),'app-1','chat-grp','测试群','group','jev',1,1);
                     INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'b','local-owner');
                     INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                       VALUES
                         (app.current_wid(),'conv-grp','b','public','{{\"channel\":\"feishu\",\"appId\":\"app-1\",\"chatId\":\"chat-grp\",\"chatType\":\"group\"}}',1),
                         (app.current_wid(),'conv-p2p','b','private','{{\"channel\":\"feishu\",\"appId\":\"app-1\",\"chatId\":\"chat-p2p\",\"chatType\":\"p2p\"}}',2);
                     INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
                       VALUES
                         (app.current_wid(),'task-grp','b','owner','owner-task:task-grp'),
                         (app.current_wid(),'task-p2p','b','owner','owner-task:task-p2p');
                     INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
                       VALUES
                         (app.current_wid(),'in-grp','personal','b','local-owner',1,'user','message','agent-input:b:feishu:grp','hello grp',1,'conv-grp','task-grp'),
                         (app.current_wid(),'in-p2p','personal','b','local-owner',2,'user','message','agent-input:b:feishu:p2p','hello p2p',2,'conv-p2p','task-p2p');
                     INSERT INTO app.agent_topic_inputs(wid,bot_id,client_id,request_hash,conversation_id,message_id,content,session_id,status,task_id)
                       VALUES
                         (app.current_wid(),'b','feishu:grp','r1','conv-grp','in-grp','hello grp','desktop-owner','accepted','task-grp'),
                         (app.current_wid(),'b','feishu:p2p','r2','conv-p2p','in-p2p','hello p2p','desktop-owner','accepted','task-p2p');
                     INSERT INTO app.personal_feishu_messages(wid,message_id,app_id,chat_id,chat_type,sender_open_id,created_at,state,task_id,conversation_id,client_id,input_message_id,receiver_instance)
                       SELECT app.current_wid(),'msg-grp-1','app-1','chat-grp','group','bob',1,'routed','task-grp','conv-grp','feishu:grp','in-grp',receiver_instance
                       FROM app.personal_feishu_apps WHERE app_id='app-1';
                     INSERT INTO app.personal_feishu_messages(wid,message_id,app_id,chat_id,chat_type,sender_open_id,created_at,state,task_id,conversation_id,client_id,input_message_id,receiver_instance)
                       SELECT app.current_wid(),'msg-p2p-1','app-1','chat-p2p','p2p','alice',2,'routed','task-p2p','conv-p2p','feishu:p2p','in-p2p',receiver_instance
                       FROM app.personal_feishu_apps WHERE app_id='app-1';"
                ),
            )
            .await;

            let vault = Arc::new(VaultKey::from_root(&[7; 32], None).unwrap());
            let auth = Arc::new(crate::domains::identity::WorkspaceAuth {
                store: store.clone(),
                wid: db.wid,
                epoch: 1,
                incoming: core_domain::domains::identity::Key::new(
                    &core_domain::domains::identity::random::<32>().unwrap(),
                )
                .unwrap(),
                outgoing: core_domain::domains::identity::Key::new(
                    &core_domain::domains::identity::random::<32>().unwrap(),
                )
                .unwrap(),
                endpoint: crate::domains::identity::EdgeEndpoint::Loopback(
                    "127.0.0.1:1".parse().unwrap(),
                ),
            });
            let links = Arc::new(
                super::super::adapters::Links::new(
                    auth,
                    "http://127.0.0.1:1".into(),
                    Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap()),
                    store.clone(),
                )
                .unwrap(),
            );
            let ws = Workspace {
                bots: links,
                tools: Arc::new(super::super::tools::Registry::new().unwrap()),
                origin: "http://127.0.0.1:1".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap()),
                vault: vault.clone(),
                zone: "Asia/Shanghai".into(),
                allowed_private_model_hosts: vec![],
            };

            // 1. Scan queues each approval card once; rescan produces no duplicates.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(tx.scan_feishu_approvals(&ws, &vault).await.unwrap(), 2);
            assert_eq!(tx.scan_feishu_approvals(&ws, &vault).await.unwrap(), 0);
            let mut card_ids = std::collections::HashMap::new();
            for i in 1..=2 {
                let part = tx.claim_feishu_part().await.unwrap().unwrap();
                assert_eq!(part.part.chat_id, "chat-p2p");
                if part.part.source_key == "approval:apr-p2p" {
                    assert_eq!(part.part.root_id.as_deref(), Some("msg-p2p-1"));
                } else {
                    assert_eq!(part.part.source_key, "approval:apr-grp");
                    assert_eq!(part.part.root_id, None);
                }
                let mid = format!("om_mix_{i}");
                card_ids.insert(part.part.source_key.clone(), mid.clone());
                tx.settle_feishu(
                    &part,
                    &Outcome {
                        state: "sent".into(),
                        message_id: Some(mid),
                        evidence: None,
                    },
                )
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();

            // 2. Group approval delivered to owner p2p must not leak a cross-audience topic alias or pollute chat history.
            let leaked_alias: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.feishu_topic_aliases WHERE wid=$1 AND chat_id='chat-p2p' AND conversation_id='conv-grp'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(leaked_alias, 0);
            let card_history: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.feishu_chat_history WHERE wid=$1 AND app_id='app-1'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(card_history, 0);

            let make_click = |card_mid: &str, msg_id: &str, apr_id: &str, hash_val: &str| {
                let scope = Scope {
                    app_id: "app-1".into(),
                    tenant_key: "t".into(),
                    chat_id: "chat-p2p".into(),
                    actor_open_id: "alice".into(),
                    group: false,
                    binding_version: 0,
                    identity_version: 0,
                };
                let mut d = Delivery {
                    source_key: source(&scope, "card", msg_id),
                    destination: RouteTarget {
                        wid: db.wid,
                        target: Target::Workspace,
                    },
                    scope,
                    message_id: msg_id.into(),
                    kind: "card".into(),
                    event: json!({
                        "context": {"open_message_id": card_mid},
                        "operator": {"open_id": "alice"},
                        "action": {"value": {"kind": "approval", "id": apr_id, "hash": hash_val, "decision": "allow"}}
                    }),
                    digest: String::new(),
                };
                d.digest = digest(&d);
                d
            };

            // 3. Disabling the originating group destination blocks deciding the group approval.
            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.feishu_destinations SET enabled=0 WHERE wid=app.current_wid() AND chat_id='chat-grp'",
            )
            .await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let blocked = tx
                .accept_feishu(
                    None,
                    &make_click(&card_ids["approval:apr-grp"], "grp-click-1", "apr-grp", &hash_grp),
                    &ws,
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert_eq!(
                blocked.response,
                Some(json!({"toast": {"type": "error", "content": "授权已变化"}}))
            );
            let still_pending: String = sqlx::query_scalar(
                "SELECT status FROM app.approvals WHERE wid=$1 AND id='apr-grp'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(still_pending, "pending");

            // 4. Re-enabling the group destination lets owner decide the approval once.
            db.seed(
                &store,
                &ctx,
                &fence,
                "UPDATE app.feishu_destinations SET enabled=1 WHERE wid=app.current_wid() AND chat_id='chat-grp'",
            )
            .await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let ok = tx
                .accept_feishu(
                    None,
                    &make_click(&card_ids["approval:apr-grp"], "grp-click-2", "apr-grp", &hash_grp),
                    &ws,
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert_eq!(
                ok.response,
                Some(json!({"toast": {"type": "success", "content": "已同意"}}))
            );
        })
        .await;
    }

    #[test]
    fn group_work_requires_its_own_workspace_grant_and_primary_key() {
        let resolve = |grant: Option<&str>, primary: bool| {
            resolve_group_work_account("core-a", |name| {
                match name {
                    "NEX_TRANSLATION_JEV_CORE_ID" | "NEX_JEV_ALLOWED_CORE_IDS" => Some("core-a"),
                    "NEX_GROUP_WORK_JEV_CORE_ID" => grant,
                    "TYPESAFE_API_KEY" => primary.then_some("SYNTHETIC_PRIMARY"),
                    "OMB_JEV_API_KEY" => Some("SYNTHETIC_FALLBACK"),
                    "TYPESAFE_JEV_BASE_URL" => Some("http://127.0.0.1:9999"),
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        assert!(resolve(None, true).is_none());
        assert!(resolve(Some("core-b"), true).is_none());
        assert!(resolve(Some("core-a,core-b"), true).is_none());
        assert!(resolve(Some("core-a"), false).is_none());
        let account = resolve(Some("core-a"), true).unwrap();
        assert_eq!(
            account.endpoint.as_str(),
            "http://127.0.0.1:9999/v1/systemone"
        );
    }

    #[test]
    fn group_work_honors_typesafe_proxy_and_ignores_translation_proxy() {
        let resolve = |proxy: Option<&str>| {
            resolve_group_work_account("core-a", |name| {
                match name {
                    "NEX_GROUP_WORK_JEV_CORE_ID" => Some("core-a"),
                    "TYPESAFE_API_KEY" => Some("SYNTHETIC_PRIMARY"),
                    "TYPESAFE_JEV_PROXY" => proxy,
                    "NEX_TRANSLATION_JEV_PROXY" => Some("invalid proxy"),
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        assert!(resolve(None).is_some());
        assert!(resolve(Some("invalid proxy")).is_none());
        assert!(resolve(Some("http://127.0.0.1:9999")).is_some());
    }

    #[test]
    fn translation_jev_account_requires_matching_core_id_and_primary_key() {
        assert!(
            resolve_translation_account_from(
                "core-a",
                None,
                Some("SYNTHETIC_KEY".into()),
                Some("http://127.0.0.1:9999"),
                None,
            )
            .is_none()
        );
        assert!(
            resolve_translation_account_from(
                "core-a",
                Some("core-b"),
                Some("SYNTHETIC_KEY".into()),
                Some("http://127.0.0.1:9999"),
                None,
            )
            .is_none()
        );
        assert!(
            resolve_translation_account_from(
                "core-a",
                Some("core-a"),
                None,
                Some("http://127.0.0.1:9999"),
                None,
            )
            .is_none()
        );
        assert!(
            resolve_translation_account_from(
                "",
                Some(""),
                Some("SYNTHETIC_KEY".into()),
                Some("http://127.0.0.1:9999"),
                None,
            )
            .is_none()
        );
        assert!(
            resolve_translation_account_from(
                "core-a",
                Some("core-a"),
                Some("SYNTHETIC_KEY".into()),
                Some("http://127.0.0.1:9999"),
                None,
            )
            .is_some()
        );
    }
}
