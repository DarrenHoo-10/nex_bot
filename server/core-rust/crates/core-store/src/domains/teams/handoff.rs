//! Deterministic worker handoff state machine (`requested -> stopping -> launching -> done | failed`).
//! Extends the existing `team_replace` + `team_advance` lifecycle and enforces
//! confirmed stop of the previous session before starting any replacement.
use super::settings::{conflict, invalid, owner};
use super::*;
use std::collections::{HashMap, HashSet};

pub(super) const HANDOFF_STOP_TIMEOUT_MS: i64 = 300_000;
pub(super) const HANDOFF_STOP_MAX_RETRIES: i32 = 5;
pub(super) const HANDOFF_STOP_RETRY_INTERVAL_MS: i64 = 2_000;

fn perm_rank(mode: &str) -> u8 {
    match mode {
        "readonly" => 0,
        "plan" => 1,
        "ask" => 2,
        "default" => 3,
        "auto" => 4,
        _ => 5,
    }
}

fn normalize_perm(mode: &str) -> &'static str {
    match mode {
        "readonly" => "readonly",
        "plan" => "plan",
        "ask" => "ask",
        "default" => "default",
        "auto" => "auto",
        _ => "full",
    }
}

fn quota_exhausted(account: &V, now: i64) -> bool {
    let Some(windows) = account["weekly"].as_array().filter(|w| !w.is_empty()) else {
        return false;
    };
    let is_window_exhausted = |w: &V| {
        let pct = w["usedPercent"]
            .as_f64()
            .or_else(|| w["usedPercent"].as_i64().map(|n| n as f64))
            .unwrap_or(0.0);
        if pct < 100.0 {
            return false;
        }
        w["resetsAt"].as_i64().is_none_or(|at| at > now)
    };
    let mut by_provider: HashMap<&str, Vec<&V>> = HashMap::new();
    for w in windows {
        let provider = w["provider"].as_str().map(str::trim).unwrap_or("");
        by_provider.entry(provider).or_default().push(w);
    }
    let named_providers: Vec<&str> = by_provider
        .keys()
        .copied()
        .filter(|p| !p.is_empty())
        .collect();
    if named_providers.len() > 1 {
        named_providers
            .iter()
            .all(|p| by_provider[p].iter().any(|w| is_window_exhausted(w)))
    } else {
        windows.iter().any(is_window_exhausted)
    }
}

fn account_usable(account: &V, now: i64) -> bool {
    let allowed = account["team"] == true || account["isDefault"] == true;
    let ok_status = account["status"].as_str().is_none_or(|st| st == "ok");
    allowed && ok_status && !quota_exhausted(account, now)
}

fn session_confirmed_stopped(facts: &Snapshot, old: &V, stop_confirmed_at: Option<i64>) -> bool {
    let key = s(old, "session_key");
    if key.is_empty() {
        return true;
    }
    if stop_confirmed_at.is_none() || !facts.synced {
        return false;
    }
    let device_ready = facts.devices.iter().any(|d| {
        d["id"] == old["device_id"]
            && d["online"] == true
            && d["syncing"] != true
            && d["sessionsSynced"] != false
    });
    if !device_ready {
        return false;
    }
    let Some(session) = facts.sessions.get(key) else {
        return false;
    };
    if session["online"] != true || session["synced"] != true {
        return false;
    }
    if session["state"] == "stopped" {
        return true;
    }
    session["state"] == "idle"
        && session["busy"] != true
        && session["pendingRequest"].is_null()
        && session["queued"] != true
}

fn session_snapshot_active(facts: &Snapshot, old: &V) -> bool {
    let key = s(old, "session_key");
    if key.is_empty() || !facts.synced {
        return false;
    }
    let device_ready = facts.devices.iter().any(|d| {
        d["id"] == old["device_id"]
            && d["online"] == true
            && d["syncing"] != true
            && d["sessionsSynced"] != false
    });
    if !device_ready {
        return false;
    }
    facts.sessions.get(key).is_some_and(|session| {
        session["online"] == true
            && session["synced"] == true
            && (matches!(s(session, "state"), "running" | "waiting") || session["busy"] == true)
    })
}

fn format_git_section(old: &V, probe: Option<&V>) -> (i64, String) {
    if let Some(info) = probe.filter(|v| {
        v.is_object() && v["source"] != "failed" && v["ok"] != false
    }) {
        if let Some(statuses) = info["fileStatuses"].as_array() {
            let total = info["fileCount"]
                .as_i64()
                .unwrap_or(statuses.len() as i64);
            if statuses.is_empty() && total == 0 {
                return (0, "当前工作区没有未提交文件。".into());
            }
            let mut lines: Vec<String> = statuses
                .iter()
                .filter_map(|item| {
                    let path = s(item, "path").trim();
                    if path.is_empty() {
                        return None;
                    }
                    let code = s(item, "status").trim();
                    let status = if code.is_empty() { "M" } else { code };
                    Some(format!("- {status} {path}"))
                })
                .collect();
            if total > lines.len() as i64 {
                lines.push(format!("…（共 {total} 个未提交文件）"));
            }
            return (total, lines.join("\n"));
        }
        if let Some(files) = info["files"].as_array() {
            let total = info["fileCount"].as_i64().unwrap_or(files.len() as i64);
            if files.is_empty() && total == 0 {
                return (0, "当前工作区没有未提交文件。".into());
            }
            let mut lines: Vec<String> = files
                .iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|p| !p.is_empty()))
                .map(|p| format!("- {p}"))
                .collect();
            if total > lines.len() as i64 {
                lines.push(format!("…（共 {total} 个未提交文件）"));
            }
            return (total, lines.join("\n"));
        }
        if info["source"] == "none" {
            return (0, "当前目录不是 Git 仓库，没取到未提交文件清单。".into());
        }
    }
    let fallback = parse(old, "git_changes_json")["files"]
        .as_i64()
        .unwrap_or(0);
    (
        fallback,
        "没取到未提交文件清单，请先自行检查当前目录。".into(),
    )
}

impl<M> PgTx<M> {
    pub(super) async fn team_has_stopping_handoff(&mut self, run: &str, worker_a: &str, worker_b: &str) -> Result<bool> {
        Ok(one!(
            self,
            "SELECT to_jsonb(true) FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND run_id=$1 AND status IN ('requested','stopping') AND new_worker_id IN ($2,$3) LIMIT 1",
            run,
            worker_a,
            worker_b
        ) == true)
    }

    async fn team_old_session_clear(
        &mut self,
        session_key: &str,
        req: &str,
        stop_attempts: i64,
        fallback_since: i64,
    ) -> Result<bool> {
        if session_key.is_empty() {
            return Ok(true);
        }
        let source = format!("handoff-stop:{req}:{stop_attempts}");
        let stop_issued_at = one!(
            self,
            "SELECT to_jsonb(o.created_at) FROM app.cli_team_deliveries d
             JOIN app.cli_agent_ops o ON (o.wid,o.id)=(d.wid,d.op_id)
             WHERE d.wid=app.current_wid() AND d.operation='stop' AND d.source=$1
               AND o.session_key=$2
             ORDER BY o.created_at DESC LIMIT 1",
            &source,
            session_key
        )
        .as_i64()
        .unwrap_or(fallback_since);
        Ok(one!(
            self,
            "SELECT to_jsonb(
                NOT EXISTS(
                    SELECT FROM app.cli_agent_ops
                    WHERE wid=app.current_wid() AND session_key=$1
                      AND op IN ('send','steer','continue')
                      AND status='sent'
                      AND created_at>=$2
                )
                AND NOT EXISTS(
                    SELECT FROM app.cli_agent_outbox q
                    LEFT JOIN app.cli_agent_queue_state qs
                      ON (qs.wid,qs.workbench_id)=(q.wid,q.workbench_id)
                    WHERE q.wid=app.current_wid() AND q.session_key=$1
                      AND q.status IN ('pending','claimed')
                      AND coalesce(qs.paused,0)=0
                )
            )",
            session_key,
            stop_issued_at
        ) == true)
    }

    async fn device_accounts(&mut self, device_id: &str, facts: &Snapshot) -> Result<(bool, Vec<V>)> {
        let device = facts.devices.iter().find(|d| s(d, "id") == device_id);
        let account_api = device.is_some_and(|d| d["accountApi"] == true);
        let mut from_facts: Vec<V> = device
            .and_then(|d| d["accounts"].as_array())
            .cloned()
            .unwrap_or_default();
        let db_rows = rows!(
            self,
            "SELECT jsonb_build_object('id',account_id,'engine',engine,'name',name,'isDefault',is_default,'team',team,'status',status,'quota_json',quota_json)
             FROM app.cli_agent_accounts WHERE wid=app.current_wid() AND device_id=$1
             ORDER BY engine,is_default DESC,built_in DESC,lower(name),account_id LIMIT 128",
            device_id
        );
        let mut db_by_id: HashMap<String, V> = HashMap::new();
        for mut row in db_rows {
            if let Some(raw) = row["quota_json"].as_str()
                && let Ok(parsed) = serde_json::from_str::<V>(raw)
                && parsed.as_array().is_some_and(|a| !a.is_empty())
            {
                row["weekly"] = parsed;
            }
            if let Some(obj) = row.as_object_mut() {
                obj.remove("quota_json");
            }
            db_by_id.insert(s(&row, "id").to_owned(), row);
        }
        if from_facts.is_empty() {
            let mut list: Vec<V> = db_by_id.into_values().collect();
            list.sort_by(|a, b| {
                s(a, "engine")
                    .cmp(s(b, "engine"))
                    .then_with(|| (b["isDefault"] == true).cmp(&(a["isDefault"] == true)))
                    .then_with(|| s(a, "name").to_lowercase().cmp(&s(b, "name").to_lowercase()))
                    .then_with(|| s(a, "id").cmp(s(b, "id")))
            });
            return Ok((account_api || !list.is_empty(), list));
        }
        for item in &mut from_facts {
            if let Some(db) = db_by_id.get(s(item, "id")) {
                if item["weekly"].is_null() && db["weekly"].is_array() {
                    item["weekly"] = db["weekly"].clone();
                }
                if item["status"].is_null() && db["status"].is_string() {
                    item["status"] = db["status"].clone();
                }
            }
        }
        Ok((account_api, from_facts))
    }

    pub(super) async fn team_handoff_suggestions(
        &mut self,
        cfg: &V,
        facts: &Snapshot,
        old: &V,
        now: i64,
    ) -> Result<Vec<V>> {
        let enabled = strings(&cfg["enabledEngines"], ENGINES.len());
        let device = facts.devices.iter().find(|d| s(d, "id") == s(old, "device_id"));
        let installed = device
            .map(|d| strings(&d["engines"], ENGINES.len()))
            .unwrap_or_default();
        let (account_api, accounts) = self.device_accounts(s(old, "device_id"), facts).await?;
        let old_engine = s(old, "engine");
        let ordered = ENGINES
            .iter()
            .copied()
            .filter(|&e| e != old_engine)
            .chain(ENGINES.iter().copied().filter(|&e| e == old_engine));
        let mut suggestions = Vec::new();
        for engine in ordered {
            if !enabled.iter().any(|e| e == engine) || !installed.iter().any(|e| e == engine) {
                continue;
            }
            let engine_accounts: Vec<&V> = accounts
                .iter()
                .filter(|a| s(a, "engine") == engine)
                .collect();
            if !engine_accounts.is_empty() {
                for acct in engine_accounts {
                    if !account_usable(acct, now) {
                        continue;
                    }
                    suggestions.push(compact(json!({
                        "engine": engine,
                        "accountId": acct["id"],
                        "accountName": acct["name"],
                    })));
                }
            } else if !account_api || engine == "pi" || accounts.is_empty() {
                suggestions.push(json!({"engine": engine}));
            } else {
                // Device supports multi-account API but has no explicit account rows for this engine:
                // still allow default engine fallback unless accounts are known exhausted.
                suggestions.push(json!({"engine": engine}));
            }
        }
        Ok(suggestions)
    }

    /// Single deterministic handoff brief builder shared by GET preview and actual launch.
    /// Walks `review_replaced_by` backwards to the root worker so a 2nd+ handoff never
    /// nests a previous handoff template.
    pub(super) async fn team_build_handoff_brief(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        run: &str,
        old: &V,
        note: &str,
    ) -> Result<(String, i64)> {
        let all_workers = rows!(
            self,
            "SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid() AND run_id=$1 ORDER BY created_at,legacy_seq LIMIT 500",
            run
        );
        let mut chain = vec![old.clone()];
        let mut seen = HashSet::from([s(old, "id").to_owned()]);
        let mut cursor = s(old, "id").to_owned();
        while chain.len() < 32 {
            let Some(prev) = all_workers
                .iter()
                .find(|w| s(w, "review_replaced_by") == cursor && !seen.contains(s(w, "id")))
            else {
                break;
            };
            let prev_id = s(prev, "id").to_owned();
            seen.insert(prev_id.clone());
            chain.push(prev.clone());
            cursor = prev_id;
        }
        chain.reverse(); // [root, ..., old]
        let root = &chain[0];
        let old_id = s(old, "id");
        let mut gate = self.team_gate(old_id).await?;
        if gate.is_null()
            && let Some(next_id) = old["review_replaced_by"].as_str()
        {
            gate = self.team_gate(next_id).await?;
        }

        // 1. Original task spec from the root worker (never nested from prior handoff).
        let root_task = one!(
            self,
            "SELECT to_jsonb(t) FROM app.cli_team_tasks t WHERE wid=app.current_wid() AND worker_id=$1 ORDER BY legacy_seq ASC LIMIT 1",
            s(root, "id")
        );
        let mut original_spec = if !root_task.is_null() && root_task["spec"].is_string() {
            cipher.decrypt(s(&root_task, "spec"))?.to_string()
        } else {
            String::new()
        };
        if original_spec.is_empty() && !gate.is_null() {
            let imp_task = one!(
                self,
                "SELECT to_jsonb(t) FROM app.cli_team_tasks t WHERE wid=app.current_wid() AND worker_id=$1 ORDER BY legacy_seq ASC LIMIT 1",
                s(&gate, "implementer")
            );
            if !imp_task.is_null() && imp_task["spec"].is_string() {
                original_spec = cipher.decrypt(s(&imp_task, "spec"))?.to_string();
            }
        }

        // 2. Lead follow-up messages (send / reply) sent to any worker in the chain, chronological.
        let recipients: Vec<String> = chain
            .iter()
            .map(|w| format!("worker:{}", s(w, "id")))
            .collect();
        let lead_mail = rows!(
            self,
            "SELECT to_jsonb(m) FROM app.cli_team_mail m
             WHERE wid=app.current_wid() AND run_id=$1 AND sender='lead'
               AND type IN ('message','answer') AND recipient=ANY($2)
             ORDER BY created_at ASC, seq ASC LIMIT 50",
            run,
            &recipients
        );
        let mut supplements = Vec::new();
        for m in lead_mail {
            let body = cipher.decrypt(s(&m, "body"))?.trim().to_owned();
            if !body.is_empty() {
                supplements.push(body);
            }
        }

        // 3. Unresolved review findings (file, line, severity).
        let mut findings_lines = Vec::new();
        if !gate.is_null() && gate["phase"] != "accepted" {
            let mut reviewer_chain = vec![s(&gate, "reviewer").to_owned()];
            let mut rev_seen = HashSet::from([s(&gate, "reviewer").to_owned()]);
            let mut rev_cursor = s(&gate, "reviewer").to_owned();
            while reviewer_chain.len() < 32 {
                let Some(prev) = all_workers.iter().find(|w| {
                    s(w, "review_replaced_by") == rev_cursor && !rev_seen.contains(s(w, "id"))
                }) else {
                    break;
                };
                let pid = s(prev, "id").to_owned();
                rev_seen.insert(pid.clone());
                reviewer_chain.push(pid.clone());
                rev_cursor = pid;
            }
            let latest_result = one!(
                self,
                "SELECT to_jsonb(t.result) FROM app.cli_team_tasks t
                 WHERE wid=app.current_wid() AND run_id=$1 AND worker_id=ANY($2) AND t.result IS NOT NULL
                 ORDER BY t.updated_at DESC, t.legacy_seq DESC LIMIT 1",
                run,
                &reviewer_chain
            );
            if let Some(enc) = latest_result.as_str() {
                let decoded: V = cipher.decrypt_json(enc)?;
                if decoded["verdict"] != "pass" {
                    if let Some(items) = decoded["findings"].as_array() {
                        for f in items.iter().take(50) {
                            let file = s(f, "file").trim();
                            let issue = s(f, "issue").trim();
                            if file.is_empty() && issue.is_empty() {
                                continue;
                            }
                            let sev = s(f, "severity").trim();
                            let sev_label = if sev.is_empty() {
                                "MEDIUM".to_owned()
                            } else {
                                sev.to_ascii_uppercase()
                            };
                            let loc = match f["line"].as_i64().filter(|n| *n > 0) {
                                Some(line) => format!("{file}:{line}"),
                                None => file.to_owned(),
                            };
                            findings_lines.push(format!("- [{sev_label}] {loc} {issue}"));
                        }
                    }
                    if findings_lines.is_empty()
                        && decoded["verdict"] == "fail"
                        && !s(&decoded, "brief").trim().is_empty()
                    {
                        findings_lines.push(s(&decoded, "brief").trim().to_owned());
                    }
                }
            }
        }

        // 4. Last progress note from old worker (walking newest -> oldest in chain).
        let mut progress = String::new();
        for w in chain.iter().rev() {
            if let Some(enc) = w["progress_note"].as_str() {
                let text = cipher.decrypt(enc)?.trim().to_owned();
                if !text.is_empty() {
                    progress = text;
                    break;
                }
            }
        }

        // 5. Uncommitted file list (path + status; non-blocking if unavailable).
        let probe_key = format!("handoff:{old_id}");
        let (file_count, git_body) = format_git_section(old, facts.probes.get(&probe_key));

        // Assemble in the exact contracted order:
        // 1) 原任务全文 -> 2) 主控后续补充 -> 3) 未解决的审查意见 -> 4) 旧工人最后进展说明
        // -> 5) 未提交文件清单 -> 6) 用户这次的补充说明 -> 7) 同一目录接着做，先运行 nex task。
        let mut sections = Vec::new();
        sections.push(format!("## 原任务全文\n{}", original_spec.trim()));
        if !supplements.is_empty() {
            let formatted = supplements
                .iter()
                .enumerate()
                .map(|(i, text)| format!("{}. {text}", i + 1))
                .collect::<Vec<_>>()
                .join("\n\n");
            sections.push(format!("## 主控后续补充\n{formatted}"));
        }
        if !findings_lines.is_empty() {
            sections.push(format!("## 未解决的审查意见\n{}", findings_lines.join("\n")));
        }
        if !progress.is_empty() {
            sections.push(format!("## 旧工人最后进展\n{progress}"));
        }
        sections.push(format!("## 未提交文件清单（{file_count} 个）\n{git_body}"));
        let note = note.trim();
        if !note.is_empty() {
            sections.push(format!("## 补充说明\n{note}"));
        }
        sections.push("同一目录接着做，先运行 nex task。".into());
        Ok((sections.join("\n\n"), file_count))
    }
}

impl PgRead {
    /// Lookup target worker info so routes can probe device git outside DB tx before `team_handoff_brief`.
    pub async fn team_handoff_target(&mut self, run: &str, name: &str) -> Result<Option<(String, String)>> {
        owner(self.context(), false)?;
        let row = one!(
            self,
            "SELECT jsonb_build_object('id',w.id,'key',w.session_key)
             FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
             WHERE w.wid=app.current_wid() AND w.run_id=$1 AND w.name=$2",
            run,
            name
        );
        if row.is_null() {
            return Ok(None);
        }
        let id = s(&row, "id").to_owned();
        let key = s(&row, "key").to_owned();
        Ok(Some((id, key)))
    }

    pub async fn team_handoff_brief(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        run: &str,
        name: &str,
    ) -> Result<V> {
        owner(self.context(), false)?;
        let r = one!(
            self,
            "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1",
            run
        );
        if r.is_null() {
            return Err(CoreError::NotFound);
        }
        if !matches!(s(&r, "status"), "active" | "paused") {
            return Err(conflict("协作已结束，无法换人接手"));
        }
        let w = self.team_worker(run, name).await?;
        if w.is_null() {
            return Err(CoreError::NotFound);
        }
        if !w["review_replaced_by"].is_null()
            || one!(
                self,
                "SELECT to_jsonb(true) FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND run_id=$1 AND old_worker_id=$2 AND status<>'failed' LIMIT 1",
                run,
                s(&w, "id")
            ) == true
        {
            return Err(conflict("这个工人已经换人接手"));
        }
        let now = self.team_time().await?;
        let cfg = self.team_settings().await?;
        let (brief, files) = self
            .team_build_handoff_brief(cipher, facts, run, &w, "")
            .await?;
        let suggestions = self
            .team_handoff_suggestions(&cfg, facts, &w, now)
            .await?;
        Ok(json!({"brief": brief, "files": files, "suggestions": suggestions}))
    }
}

impl PgWrite {
    async fn team_rebind_downstream(
        &mut self,
        run: &str,
        from: &str,
        to: &str,
        now: i64,
    ) -> Result<()> {
        exec!(
            self,
            "UPDATE app.cli_team_tasks t SET
                after_json=CASE WHEN after_json::jsonb ? $2 THEN
                    (SELECT jsonb_agg(CASE WHEN dep=$2 THEN $3 ELSE dep END ORDER BY pos)::text
                    FROM jsonb_array_elements_text(t.after_json::jsonb) WITH ORDINALITY a(dep,pos))
                    ELSE after_json END,
                launch_json=CASE WHEN launch_json::jsonb->>'inTarget'=$2 THEN
                    jsonb_set(launch_json::jsonb,'{inTarget}',to_jsonb($3::text))::text ELSE launch_json END,
                updated_at=$4
             WHERE wid=app.current_wid() AND run_id=$1 AND status IN ('waiting','ready')
             AND (after_json::jsonb ? $2 OR launch_json::jsonb->>'inTarget'=$2)",
            run,
            from,
            to,
            now
        );
        Ok(())
    }

    async fn stage_handoff_stop(
        &mut self,
        cipher: &WorkspaceCipher,
        req: &str,
        attempt: i32,
        run: &str,
        old_id: &str,
        session_key: &str,
        now: i64,
    ) -> Result<()> {
        self.team_stage(
            cipher,
            json!({
                "op": "stop",
                "id": format!("handoff-stop:{req}:{attempt}"),
                "handoffId": req,
                "workerId": old_id,
                "runId": run,
                "sessionKey": session_key,
                "force": true,
                "withdrawTeamOutbox": true,
            }),
            now,
        )
        .await
    }

    /// Phase 1 (`requested`): validate, reserve replacement worker, retire old worker,
    /// rebind gate & downstream dependencies, persist handoff row, and stage stop effect.
    pub(super) async fn team_worker_handoff(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        r: &V,
        name: &str,
        input: &V,
        call_request: Option<&str>,
        now: i64,
    ) -> Result<V> {
        let req = call_request
            .or_else(|| input["requestId"].as_str())
            .unwrap_or_default()
            .trim()
            .to_owned();
        let engine = field(input, &["engine", "to"], 32).to_lowercase();
        let note_raw = input["note"].as_str().unwrap_or_default();
        let note = note_raw.trim();
        let run = s(r, "id");
        if req.is_empty() || req.len() > 128 {
            return Err(invalid("缺少有效的 requestId"));
        }
        if !ENGINES.contains(&engine.as_str()) {
            return Err(invalid(format!(
                "不支持的 Agent：{}。可用：claude, codex, agy, pi",
                if engine.is_empty() { "(空)" } else { &engine }
            )));
        }
        if note_raw.encode_utf16().count() > 4000 {
            return Err(invalid("补充说明最多 4000 字"));
        }
        let model_arg = field(input, &["model"], 200);
        if !model_arg.is_empty() && !valid_model(&model_arg) {
            return Err(invalid("模型名称格式无效"));
        }
        let effort_arg = field(input, &["effort"], 32);
        if !effort_arg.is_empty() && !valid_effort(&engine, &effort_arg) {
            return Err(invalid(format!("{engine} 不支持推理强度：{effort_arg}")));
        }

        // Idempotent replay by request_id (before conflict checks).
        let existing = one!(
            self,
            "SELECT to_jsonb(h)||jsonb_build_object('new_name',w.name,'old_name',o.name)
             FROM app.cli_team_handoffs h
             JOIN app.cli_team_workers w ON (w.wid,w.id)=(h.wid,h.new_worker_id)
             JOIN app.cli_team_workers o ON (o.wid,o.id)=(h.wid,h.old_worker_id)
             WHERE h.wid=app.current_wid() AND h.request_id=$1",
            &req
        );
        if !existing.is_null() {
            if s(&existing, "run_id") != run || s(&existing, "old_name") != name {
                return Err(conflict("该 requestId 已被其他交接请求使用"));
            }
            if existing["status"] == "failed" {
                let reason = existing["failure"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("上次交接未能完成，请使用新请求重试");
                return Err(conflict(reason));
            }
            return Ok(success(
                format!("任务已交接给 {}。", s(&existing, "new_name")),
                json!({"worker": s(&existing, "new_name")}),
            ));
        }

        if !matches!(s(r, "status"), "active" | "paused") {
            return Err(conflict("协作已结束，无法换人接手"));
        }
        let old = self.team_worker(run, name).await?;
        if old.is_null() {
            return Err(CoreError::NotFound);
        }
        if old["parked"] == true {
            return Err(conflict("该工人已释放名额，无法换人接手"));
        }
        let old_id = s(&old, "id");
        if !old["review_replaced_by"].is_null()
            || one!(
                self,
                "SELECT to_jsonb(true) FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND run_id=$1 AND old_worker_id=$2 AND status<>'failed' LIMIT 1",
                run,
                old_id
            ) == true
        {
            return Err(conflict("这个工人已经换人接手"));
        }
        let gate = self.team_gate(old_id).await?;
        if !gate.is_null() && matches!(s(&gate, "phase"), "accepted" | "cancelled") {
            return Err(conflict("该审查关卡已结束，无法换人接手"));
        }

        // Permission must never escalate above old worker's permission.
        let old_perm = normalize_perm(s(&old, "permissions"));
        let req_perm = input["permissions"].as_str().map(str::trim).unwrap_or("");
        let effective_perm = if req_perm.is_empty() {
            old_perm
        } else {
            let candidate = normalize_perm(req_perm);
            if perm_rank(candidate) > perm_rank(old_perm) {
                return Err(invalid("接手权限不能高于旧工人"));
            }
            candidate
        };

        // Engine enabled, installed, account authorized, quota available.
        let cfg = self.team_settings().await?;
        if !strings(&cfg["enabledEngines"], ENGINES.len()).contains(&engine) {
            return Err(invalid(format!("{} 已在协作设置中停用", views::label(&engine))));
        }
        let device_id = s(&old, "device_id");
        let device = facts.devices.iter().find(|d| s(d, "id") == device_id);
        let installed = device
            .map(|d| strings(&d["engines"], ENGINES.len()))
            .unwrap_or_default();
        if let Some(d) = device
            && (d["online"] == true || !installed.is_empty())
            && !installed.contains(&engine)
        {
            return Err(invalid(format!("目标电脑未安装 {engine}")));
        }

        let (account_api, accounts) = self.device_accounts(device_id, facts).await?;
        let account_arg = field(input, &["accountId", "account"], 128);
        let account_id: Option<String> = if !account_arg.is_empty() {
            let synthetic = json!({"accountApi": account_api, "accounts": accounts});
            let resolved = views::account(&synthetic, &engine, &account_arg)
                .map_err(invalid)?;
            if let Some(aid) = &resolved
                && let Some(acct) = accounts.iter().find(|a| s(a, "id") == aid)
            {
                if acct["status"].as_str().is_some_and(|st| st != "ok") {
                    return Err(invalid("所选账号未登录或状态异常"));
                }
                if quota_exhausted(acct, now) {
                    return Err(invalid("所选账号额度已用完，请换其他账号或引擎"));
                }
            }
            resolved
        } else {
            let engine_accounts: Vec<&V> = accounts
                .iter()
                .filter(|a| s(a, "engine") == engine)
                .collect();
            if !engine_accounts.is_empty() {
                let default_acct = engine_accounts
                    .iter()
                    .find(|a| a["isDefault"] == true)
                    .copied();
                if let Some(def) = default_acct {
                    if !account_usable(def, now) {
                        if engine_accounts.iter().any(|a| account_usable(a, now)) {
                            return Err(invalid(format!(
                                "{} 默认账号当前不可用或额度已用完，请指定其他可用账号或引擎",
                                views::label(&engine)
                            )));
                        }
                        return Err(invalid(format!(
                            "{} 当前可用账号额度已用完或未登录",
                            views::label(&engine)
                        )));
                    }
                    Some(s(def, "id").to_owned())
                } else {
                    let first_usable = engine_accounts
                        .iter()
                        .find(|a| account_usable(a, now))
                        .copied();
                    let Some(chosen) = first_usable else {
                        return Err(invalid(format!(
                            "{} 当前没有可用的协作账号或额度已用完",
                            views::label(&engine)
                        )));
                    };
                    Some(s(chosen, "id").to_owned())
                }
            } else {
                None
            }
        };

        let resolved_model = if model_arg.is_empty() {
            None
        } else if let Some(d) = device {
            let catalog = if let Some(aid) = &account_id {
                &d["accountCatalogs"][aid]
            } else {
                &d["catalogs"][&engine]
            };
            if catalog["models"].as_array().is_some_and(|m| !m.is_empty()) {
                models::resolve(catalog, &engine, &model_arg, false).map_err(invalid)?
            } else {
                Some(model_arg.clone())
            }
        } else {
            Some(model_arg.clone())
        };

        // Acquire the run row lock with optimistic version check BEFORE mutating
        // any child rows (workers, tasks, reviews, handoffs), matching the lock
        // order of team_start, team_stop, team_cancel, and team_sweep.
        self.team_apply_run(r, now, true).await?;
        exec!(
            self,
            "UPDATE app.cli_team_runs SET next_check=0 WHERE wid=app.current_wid() AND id=$1",
            run
        );

        // Reserve replacement worker (reusing team_reserve_worker; does not check maxWorkers or paused).
        let reserve_spec = compact(json!({
            "engine": engine,
            "deviceId": device_id,
            "cwd": old["cwd"],
            "role": old["role"],
            "permissions": effective_perm,
            "model": resolved_model,
            "effort": (!effort_arg.is_empty()).then_some(&effort_arg),
        }));
        let (new_id, new_name) = self
            .team_reserve_worker(run, &reserve_spec, s(&old, "title"), now)
            .await?;
        if let Some(base) = old["base_ref"].as_str().filter(|v| !v.is_empty()) {
            exec!(
                self,
                "UPDATE app.cli_team_workers SET base_ref=$2 WHERE wid=app.current_wid() AND id=$1",
                &new_id,
                base
            );
        }

        // Retire old worker in DB so it exits seat occupancy, leaves any pool
        // eligibility permanently disabled, and old session can be stopped cleanly.
        self.team_pool_disable(old_id, now).await?;
        self.cli_cancel_supervision(s(&old, "session_key"), "handoff", now)
            .await?;
        self.team_close_scope(closure::Scope::Worker(run, old_id), now)
            .await?;
        self.team_release_run(cipher, run, Some(old_id), now)
            .await?;
        exec!(
            self,
            "UPDATE app.cli_team_workers SET status='stopped',review_replaced_by=$2,updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
            old_id,
            &new_id,
            now
        );
        exec!(
            self,
            "UPDATE app.cli_team_dispatches SET status='stopped',updated_at=$2,settled_at=coalesce(settled_at,$2) WHERE wid=app.current_wid() AND worker_id=$1 AND status IN ('starting','running','unknown')",
            old_id,
            now
        );
        exec!(
            self,
            "UPDATE app.cli_team_tasks SET status='cancelled',updated_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status IN ('waiting','ready','running','blocked')",
            old_id,
            now
        );
        exec!(
            self,
            "UPDATE app.cli_team_mail SET status='read',read_at=coalesce(read_at,$3),hold_reason='cancelled' WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND status IN ('pending','queued','held')",
            run,
            format!("worker:{old_id}"),
            now
        );

        // Rebind waiting/ready downstream dependencies from old_name to new_name.
        self.team_rebind_downstream(run, name, &new_name, now)
            .await?;

        // Rebind ONLY the single review gate row matching old_id; close old decision mail.
        let mut gate_role: Option<&'static str> = None;
        let mut prev_phase: Option<String> = None;
        let mut prev_action: Option<String> = None;
        let mut prev_pending: Option<String> = None;
        let mut prev_dec_id: Option<String> = None;
        let mut prev_dec_kind: Option<String> = None;
        let mut prev_dec_reason: Option<String> = None;
        if !gate.is_null() {
            self.team_close_decision(&gate, now, false).await?;
            prev_phase = gate["phase"].as_str().map(str::to_owned);
            prev_action = gate["action"].as_str().map(str::to_owned);
            prev_pending = gate["pending_phase"].as_str().map(str::to_owned);
            prev_dec_id = gate["decision_id"].as_str().map(str::to_owned);
            prev_dec_kind = gate["decision_kind"].as_str().map(str::to_owned);
            prev_dec_reason = gate["decision_reason"].as_str().map(str::to_owned);
            let gate_imp = s(&gate, "implementer");
            if gate_imp == old_id {
                gate_role = Some("implementer");
                exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET implementer=$2,action=NULL,pending_phase=NULL,decision_id=NULL,decision_kind=NULL,decision_reason=NULL,decision_version_json=NULL,stalled_at=NULL,updated_at=$3 WHERE wid=app.current_wid() AND run_id=$1 AND implementer=$4",
                    run,
                    &new_id,
                    now,
                    old_id
                );
            } else if s(&gate, "reviewer") == old_id {
                gate_role = Some("reviewer");
                exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET reviewer=$2,action=NULL,pending_phase=NULL,decision_id=NULL,decision_kind=NULL,decision_reason=NULL,decision_version_json=NULL,stalled_at=NULL,updated_at=$3 WHERE wid=app.current_wid() AND run_id=$1 AND implementer=$4 AND reviewer=$5",
                    run,
                    &new_id,
                    now,
                    gate_imp,
                    old_id
                );
            }
        }

        let old_key = s(&old, "session_key");
        let needs_stop = !old_key.is_empty();
        let initial_status = if needs_stop { "stopping" } else { "launching" };
        let confirmed_at = (!needs_stop).then_some(now);
        let encrypted_note = (!note.is_empty())
            .then(|| cipher.encrypt(note))
            .transpose()?;

        let last_stop_at = needs_stop.then_some(now);
        exec!(
            self,
            "INSERT INTO app.cli_team_handoffs(wid,request_id,run_id,old_worker_id,new_worker_id,status,engine,account_id,model,effort,note,stop_attempts,last_stop_at,stop_confirmed_at,gate_role,prev_gate_phase,prev_gate_action,prev_gate_pending_phase,prev_gate_decision_id,prev_gate_decision_kind,prev_gate_decision_reason,created_at,updated_at)
             VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,0,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$20)",
            &req,
            run,
            old_id,
            &new_id,
            initial_status,
            &engine,
            account_id.as_deref(),
            resolved_model.as_deref(),
            (!effort_arg.is_empty()).then_some(effort_arg.as_str()),
            encrypted_note.as_deref(),
            last_stop_at,
            confirmed_at,
            gate_role,
            prev_phase.as_deref(),
            prev_action.as_deref(),
            prev_pending.as_deref(),
            prev_dec_id.as_deref(),
            prev_dec_kind.as_deref(),
            prev_dec_reason.as_deref(),
            now
        );

        if needs_stop {
            self.stage_handoff_stop(cipher, &req, 0, run, old_id, old_key, now)
                .await?;
        }
        Ok(success(
            format!("已发起交接，将由 {new_name} 接手。"),
            json!({"worker": new_name}),
        ))
    }

    pub(super) async fn team_handoff_stop_settled(
        &mut self,
        op: &V,
        reply: &V,
        ok: bool,
        uncertain: bool,
        now: i64,
    ) -> Result<()> {
        let Some(req) = op["handoffId"].as_str().filter(|v| !v.is_empty()) else {
            return Ok(());
        };
        if uncertain {
            return Ok(());
        }
        let attempt = s(op, "id")
            .rsplit(':')
            .next()
            .and_then(|v| v.parse::<i32>().ok());
        if ok {
            let updated = exec!(
                self,
                "UPDATE app.cli_team_handoffs SET stop_confirmed_at=coalesce(stop_confirmed_at,$2),failure=NULL,updated_at=$2
                 WHERE wid=app.current_wid() AND request_id=$1 AND status IN ('requested','stopping')
                   AND ($3::integer IS NULL OR stop_attempts=$3)",
                req,
                now,
                attempt
            );
            let run = s(op, "runId");
            if updated > 0 && !run.is_empty() {
                exec!(
                    self,
                    "UPDATE app.cli_team_runs SET next_check=0,updated_at=greatest(updated_at,$2) WHERE wid=app.current_wid() AND id=$1",
                    run,
                    now
                );
            }
        } else {
            let err_text = reply["error"].as_str().filter(|v| !v.is_empty());
            exec!(
                self,
                "UPDATE app.cli_team_handoffs SET failure=coalesce($2,failure),updated_at=$3
                 WHERE wid=app.current_wid() AND request_id=$1 AND status IN ('requested','stopping')
                   AND ($4::integer IS NULL OR stop_attempts=$4)",
                req,
                err_text,
                now,
                attempt
            );
        }
        Ok(())
    }

    pub(super) async fn team_handoff_fail_for_new_worker(
        &mut self,
        cipher: &WorkspaceCipher,
        new_worker_id: &str,
        reason: &str,
        now: i64,
    ) -> Result<bool> {
        let h = one!(
            self,
            "SELECT to_jsonb(h) FROM app.cli_team_handoffs h WHERE wid=app.current_wid() AND new_worker_id=$1 AND status IN ('requested','stopping','launching') LIMIT 1",
            new_worker_id
        );
        if h.is_null() {
            return Ok(false);
        }
        let old = self.team_member(s(&h, "old_worker_id")).await?;
        let new = self.team_member(new_worker_id).await?;
        self.team_handoff_fail(cipher, &h, &old, &new, reason, now)
            .await?;
        Ok(true)
    }

    async fn team_handoff_fail(
        &mut self,
        cipher: &WorkspaceCipher,
        h: &V,
        old: &V,
        new: &V,
        reason: &str,
        now: i64,
    ) -> Result<()> {
        let req = s(h, "request_id");
        let run = s(h, "run_id");
        let old_id = s(h, "old_worker_id");
        let new_id = s(h, "new_worker_id");
        exec!(
            self,
            "UPDATE app.cli_team_handoffs SET status='failed',failure=$2,updated_at=$3 WHERE wid=app.current_wid() AND request_id=$1",
            req,
            reason,
            now
        );
        exec!(
            self,
            "WITH stale AS (
                UPDATE app.outbox o SET state='cancelled',claim_until=NULL
                FROM app.cli_team_effects e
                WHERE o.wid=app.current_wid() AND (e.wid,e.effect_key)=(o.wid,o.effect_key)
                  AND e.run_id=$1 AND e.worker_id=$2 AND e.operation='stop'
                  AND o.state='ready' AND starts_with(o.payload_ref,'handoff-stop:'||$3||':')
                RETURNING o.effect_key
             )
             DELETE FROM app.cli_team_effects e USING stale s
             WHERE e.wid=app.current_wid() AND e.effect_key=s.effect_key",
            run,
            old_id,
            req
        );
        exec!(
            self,
            "DELETE FROM app.cli_team_effects e USING app.outbox o
             WHERE e.wid=app.current_wid() AND (o.wid,o.effect_key)=(e.wid,e.effect_key)
               AND e.run_id=$1 AND e.worker_id=$2 AND e.operation='stop'
               AND o.state='unknown' AND starts_with(o.payload_ref,'handoff-stop:'||$3||':')",
            run,
            old_id,
            req
        );
        exec!(
            self,
            "UPDATE app.cli_team_workers SET status='stopped',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
            new_id,
            now
        );
        let stop_json = json!({
            "kind": "crashed",
            "text": summary::clip(reason, 120),
        });
        exec!(
            self,
            "UPDATE app.cli_team_workers SET status='failed',stop_json=$4,review_replaced_by=NULL,updated_at=$2 WHERE wid=app.current_wid() AND id=$1 AND review_replaced_by=$3",
            old_id,
            now,
            new_id,
            &stop_json
        );
        self.team_rebind_downstream(run, s(new, "name"), s(old, "name"), now)
            .await?;

        if let Some(role) = h["gate_role"].as_str() {
            let decision_id = id();
            let encrypted_reason = cipher.encrypt(reason)?;
            let updated = if role == "implementer" {
                one!(
                    self,
                    "UPDATE app.cli_team_reviews g SET implementer=$2,phase='needs_decision',action=NULL,pending_phase=$3,stalled_at=NULL,decision_id=$4,decision_kind='error',decision_reason=$5,decision_version_json=NULL,updated_at=$6
                     WHERE wid=app.current_wid() AND run_id=$1 AND implementer=$7 RETURNING to_jsonb(g)",
                    run,
                    old_id,
                    h["prev_gate_pending_phase"].as_str(),
                    &decision_id,
                    &encrypted_reason,
                    now,
                    new_id
                )
            } else {
                one!(
                    self,
                    "UPDATE app.cli_team_reviews g SET reviewer=$2,phase='needs_decision',action=NULL,pending_phase=$3,stalled_at=NULL,decision_id=$4,decision_kind='error',decision_reason=$5,decision_version_json=NULL,updated_at=$6
                     WHERE wid=app.current_wid() AND run_id=$1 AND reviewer=$7 RETURNING to_jsonb(g)",
                    run,
                    old_id,
                    h["prev_gate_pending_phase"].as_str(),
                    &decision_id,
                    &encrypted_reason,
                    now,
                    new_id
                )
            };
            if !updated.is_null() {
                self.team_decision_notice(cipher, &updated, now).await?;
            }
        } else {
            self.team_notice(
                cipher,
                run,
                &format!("{} 换人接手失败：{reason}", s(old, "name")),
                now,
            )
            .await?;
        }
        Ok(())
    }

    async fn resolve_current_worker_name(&mut self, run: &str, name: &str) -> Result<String> {
        let mut current = self.team_worker(run, name).await?;
        if current.is_null() {
            return Ok(name.to_owned());
        }
        let mut seen = HashSet::from([s(&current, "id").to_owned()]);
        while let Some(next_id) = current["review_replaced_by"]
            .as_str()
            .filter(|v| !v.is_empty())
        {
            if !seen.insert(next_id.to_owned()) {
                break;
            }
            let next = self.team_member(next_id).await?;
            if next.is_null() {
                break;
            }
            current = next;
        }
        Ok(s(&current, "name").to_owned())
    }

    /// Drives persistent handoffs across `stopping -> launching` and 5-minute timeout rollback.
    /// Runs during `team_sweep`, including after Core restart.
    pub(super) async fn team_handoff_tick(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        run: &str,
        now: i64,
        automate: bool,
    ) -> Result<bool> {
        let pending = rows!(
            self,
            "SELECT to_jsonb(h) FROM app.cli_team_handoffs h
             WHERE wid=app.current_wid() AND run_id=$1
               AND (status IN ('requested','stopping')
                    OR status='launching' AND NOT EXISTS(SELECT FROM app.cli_team_tasks t WHERE t.wid=h.wid AND t.worker_id=h.new_worker_id))
             ORDER BY created_at ASC, request_id ASC LIMIT 20",
            run
        );
        if pending.is_empty() {
            return Ok(false);
        }
        let mut changed = false;
        for mut h in pending {
            let req = s(&h, "request_id").to_owned();
            let old_id = s(&h, "old_worker_id").to_owned();
            let new_id = s(&h, "new_worker_id").to_owned();
            let old = self.team_member(&old_id).await?;
            let new = self.team_member(&new_id).await?;
            if old.is_null() || new.is_null() {
                continue;
            }
            if matches!(s(&h, "status"), "requested" | "stopping") {
                if h["stop_confirmed_at"].is_i64() && session_snapshot_active(facts, &old) {
                    exec!(
                        self,
                        "UPDATE app.cli_team_handoffs SET stop_confirmed_at=NULL,updated_at=$2
                         WHERE wid=app.current_wid() AND request_id=$1 AND status IN ('requested','stopping')",
                        &req,
                        now
                    );
                    h["stop_confirmed_at"] = V::Null;
                    changed = true;
                }
                if session_confirmed_stopped(facts, &old, h["stop_confirmed_at"].as_i64())
                    && self
                        .team_old_session_clear(
                            s(&old, "session_key"),
                            &req,
                            h["stop_attempts"].as_i64().unwrap_or(0),
                            h["stop_confirmed_at"]
                                .as_i64()
                                .unwrap_or_else(|| h["created_at"].as_i64().unwrap_or(now)),
                        )
                        .await?
                {
                    exec!(
                        self,
                        "UPDATE app.cli_team_handoffs SET status='launching',stop_confirmed_at=coalesce(stop_confirmed_at,$2),failure=NULL,updated_at=$2 WHERE wid=app.current_wid() AND request_id=$1",
                        &req,
                        now
                    );
                    h["status"] = "launching".into();
                    h["stop_confirmed_at"] = h["stop_confirmed_at"].as_i64().unwrap_or(now).into();
                    changed = true;
                } else if now - h["created_at"].as_i64().unwrap_or(now) >= HANDOFF_STOP_TIMEOUT_MS {
                    let device_online = facts
                        .devices
                        .iter()
                        .any(|d| d["id"] == old["device_id"] && d["online"] == true);
                    let reason = if let Some(msg) = h["failure"].as_str().filter(|v| !v.is_empty()) {
                        format!("无法确认旧会话停止：{msg}")
                    } else if !device_online {
                        "旧会话所在设备离线超过 5 分钟，无法确认停止，交接已取消".into()
                    } else if !facts.synced {
                        "设备状态未同步超过 5 分钟，无法确认旧会话停止，交接已取消".into()
                    } else {
                        "等待旧会话停止确认超时（5 分钟），交接已取消".into()
                    };
                    self.team_handoff_fail(cipher, &h, &old, &new, &reason, now)
                        .await?;
                    changed = true;
                    continue;
                } else {
                    // Retry stop effect if previous attempt settled failed and device is now ready.
                    let old_key = s(&old, "session_key");
                    let device_ready = facts.synced
                        && facts.devices.iter().any(|d| {
                            d["id"] == old["device_id"]
                                && d["online"] == true
                                && d["syncing"] != true
                        });
                    if h["stop_confirmed_at"].is_null()
                        && !old_key.is_empty()
                        && device_ready
                        && facts.sessions.contains_key(old_key)
                    {
                        let inflight = one!(
                            self,
                            "SELECT to_jsonb(true) FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
                             WHERE e.wid=app.current_wid() AND e.run_id=$1 AND e.worker_id=$2 AND e.operation='stop'
                               AND (o.state IN ('ready','claimed','sending')
                                    OR (o.state='unknown' AND e.lookup_attempts=0))
                             LIMIT 1",
                            run,
                            &old_id
                        ) == true;
                        if !inflight {
                            let attempts = h["stop_attempts"].as_i64().unwrap_or(0) as i32;
                            if attempts >= HANDOFF_STOP_MAX_RETRIES {
                                let reason = if let Some(msg) =
                                    h["failure"].as_str().filter(|v| !v.is_empty())
                                {
                                    format!("多次重试仍无法停止旧会话：{msg}")
                                } else {
                                    "多次重试仍无法确认旧会话停止，交接已取消".into()
                                };
                                self.team_handoff_fail(cipher, &h, &old, &new, &reason, now)
                                    .await?;
                                changed = true;
                            } else {
                                let last_stop_at = h["last_stop_at"]
                                    .as_i64()
                                    .or_else(|| h["created_at"].as_i64())
                                    .unwrap_or(now);
                                if now - last_stop_at >= HANDOFF_STOP_RETRY_INTERVAL_MS {
                                    let next_attempt = attempts + 1;
                                    exec!(
                                        self,
                                        "DELETE FROM app.cli_team_effects e USING app.outbox o
                                         WHERE e.wid=app.current_wid() AND (o.wid,o.effect_key)=(e.wid,e.effect_key)
                                           AND e.run_id=$1 AND e.worker_id=$2 AND e.operation='stop'
                                           AND o.state='unknown' AND e.lookup_attempts>0",
                                        run,
                                        &old_id
                                    );
                                    exec!(
                                        self,
                                        "UPDATE app.cli_team_handoffs SET stop_attempts=$2,last_stop_at=$3,updated_at=$3 WHERE wid=app.current_wid() AND request_id=$1",
                                        &req,
                                        next_attempt,
                                        now
                                    );
                                    self.stage_handoff_stop(
                                        cipher,
                                        &req,
                                        next_attempt,
                                        run,
                                        &old_id,
                                        old_key,
                                        now,
                                    )
                                    .await?;
                                    changed = true;
                                }
                            }
                        }
                    }
                    continue;
                }
            }

            if h["status"] == "launching" && automate {
                // Single-launch guard: once the task is created for new_worker,
                // never create a duplicate task or launch a second time.
                if new["status"] != "starting" {
                    continue;
                }
                let existing_task = self.team_task(&new_id).await?;
                if !existing_task.is_null() {
                    continue;
                }
                let mut old_task = self.team_task(&old_id).await?;
                if old_task.is_null() {
                    let mut cursor = old_id.clone();
                    let mut seen = HashSet::from([cursor.clone()]);
                    while seen.len() < 32 {
                        let prev_id = one!(
                            self,
                            "SELECT to_jsonb(w.id) FROM app.cli_team_workers w
                             WHERE w.wid=app.current_wid() AND w.run_id=$1 AND w.review_replaced_by=$2 LIMIT 1",
                            run,
                            &cursor
                        );
                        let Some(pid) = prev_id.as_str().filter(|v| !v.is_empty()) else {
                            break;
                        };
                        if !seen.insert(pid.to_owned()) {
                            break;
                        }
                        let candidate = self.team_task(pid).await?;
                        if !candidate.is_null() {
                            old_task = candidate;
                            break;
                        }
                        cursor = pid.to_owned();
                    }
                }
                let rounds = old_task["rounds"].as_i64().unwrap_or(1).max(1);
                let raw_deps = strings(&parse(&old_task, "after_json"), 20);
                let mut deps = Vec::with_capacity(raw_deps.len());
                for dep in &raw_deps {
                    deps.push(self.resolve_current_worker_name(run, dep).await?);
                }
                let after_json = json!(&deps).to_string();
                let deps_ready = matches!(
                    self.team_dependencies(run, &deps).await?,
                    DepState::Ready
                );
                if deps_ready {
                    let device_ready = facts.synced
                        && facts.devices.iter().any(|d| {
                            d["id"] == new["device_id"]
                                && d["online"] == true
                                && d["syncing"] != true
                        });
                    if !device_ready {
                        continue;
                    }
                }
                let note = match h["note"].as_str() {
                    Some(enc) => cipher.decrypt(enc)?.to_string(),
                    None => String::new(),
                };
                let (brief, _) = self
                    .team_build_handoff_brief(cipher, facts, run, &old, &note)
                    .await?;
                let old_launch = parse(&old_task, "launch_json");
                let raw_in_target = s(&old_launch, "inTarget");
                let in_target = if old["session_key"].is_null()
                    && !matches!(raw_in_target, "" | "here")
                {
                    if raw_in_target == "worktree" {
                        "worktree".to_owned()
                    } else {
                        self.resolve_current_worker_name(run, raw_in_target).await?
                    }
                } else {
                    "here".to_owned()
                };
                let launch_spec = compact(json!({
                    "engine": h["engine"],
                    "deviceId": new["device_id"],
                    "cwd": new["cwd"],
                    "inTarget": in_target,
                    "permissions": new["permissions"],
                    "model": h["model"],
                    "effort": h["effort"],
                    "role": new["role"],
                    "accountId": h["account_id"],
                    "callRequestId": &req,
                    "reuse": "never",
                }));
                let task_status = if deps_ready { "ready" } else { "waiting" };
                let task_id = id();
                exec!(
                    self,
                    "INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,role,title,spec,launch_json,after_json,status,rounds,created_at,updated_at)
                     VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$11)",
                    &task_id,
                    run,
                    &new_id,
                    new["role"].as_str(),
                    s(&new, "title"),
                    cipher.encrypt(&brief)?,
                    launch_spec.to_string(),
                    &after_json,
                    task_status,
                    rounds,
                    now
                );
                if !deps_ready {
                    // Keep review gate waiting until dependencies pass and recover.rs releases the task.
                    if h["gate_role"].as_str() == Some("implementer") {
                        let action = h["prev_gate_action"]
                            .as_str()
                            .filter(|v| !v.is_empty())
                            .unwrap_or("baseline");
                        exec!(
                            self,
                            "UPDATE app.cli_team_reviews SET phase='waiting',action=$2,stalled_at=NULL,updated_at=$3
                             WHERE wid=app.current_wid() AND run_id=$1 AND implementer=$4",
                            run,
                            action,
                            now,
                            &new_id
                        );
                    }
                } else if let Some(role) = h["gate_role"].as_str() {
                    if role == "reviewer" {
                        exec!(
                            self,
                            "UPDATE app.cli_team_reviews SET phase='reviewing',action='review',stalled_at=NULL,updated_at=$2
                             WHERE wid=app.current_wid() AND run_id=$1 AND reviewer=$3",
                            run,
                            now,
                            &new_id
                        );
                    } else {
                        let phase = if h["prev_gate_pending_phase"] == "fixing"
                            || h["prev_gate_phase"] == "fixing"
                            || (h["prev_gate_phase"] == "needs_decision"
                                && h["prev_gate_decision_kind"] == "fail")
                        {
                            "fixing"
                        } else {
                            "implementing"
                        };
                        exec!(
                            self,
                            "UPDATE app.cli_team_reviews SET phase=$2,action='fix',stalled_at=NULL,updated_at=$3
                             WHERE wid=app.current_wid() AND run_id=$1 AND implementer=$4",
                            run,
                            phase,
                            now,
                            &new_id
                        );
                    }
                    // Gated handoff workers are dispatched once by `team_advance`.
                } else {
                    self.team_launch(cipher, facts, &new_id, &task_id, json!({}), now)
                        .await?;
                }
                changed = true;
            }
        }
        Ok(changed)
    }
}
