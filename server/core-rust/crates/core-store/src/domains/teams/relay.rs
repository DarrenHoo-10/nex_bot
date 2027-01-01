//! Build Bot collaboration cards from explicit links only. One read per table
//! for all visible dispatches. No reverse lookup by lead session or time.
use super::*;
use std::collections::{HashMap, HashSet};
fn n(v: &V, k: &str) -> i64 {
    v[k].as_i64().unwrap_or_default()
}

fn ended(v: &V) -> bool {
    matches!(
        s(v, "status"),
        "completed" | "failed" | "cancelled" | "accepted"
    )
}
fn lead_status(status: &str, reason: &str, waiting: bool) -> &'static str {
    match status {
        "cancelled" => "stopped",
        "failed" => "failed",
        "reviewing" if reason == "error" => "failed",
        _ if waiting || status == "needs_user" => "waiting",
        "running" => "running",
        "reviewing" if reason == "interrupted" => "stopped",
        _ => "reported",
    }
}
fn directory(device: &str, cwd: &str) -> String {
    let cwd = cwd.trim_end_matches(['/', '\\']);
    let key = if cwd.as_bytes().get(1) == Some(&b':') || cwd.starts_with("\\\\") {
        cwd.replace('\\', "/").to_lowercase()
    } else {
        cwd.into()
    };
    format!("{device}:{key}")
}
fn changes<'a>(samples: impl Iterator<Item = &'a V>) -> V {
    let mut result = V::Null;
    for v in samples {
        for (field, name) in [
            ("files", "files"),
            ("added", "additions"),
            ("removed", "deletions"),
        ] {
            result[name] = n(&result, name)
                .saturating_add(n(v, field))
                .saturating_add(n(&v["committed"], field))
                .into();
        }
    }
    result
}
fn label(state: &str, active: &str, done: &str) -> String {
    match state {
        "failed" => "没做成",
        "stopped" => "已停",
        "done" => done,
        _ => active,
    }
    .into()
}
fn finish(steps: &mut Vec<V>, d: &V, engine: &str, waiting: bool, assigned: &HashSet<i64>) {
    let records = parse(d, "relay_json");
    let old = records.as_array().map(Vec::as_slice).unwrap_or_default();
    let solo =
        steps.is_empty() && (d["status"] == "running" || d["result_at"].is_number() || ended(d));
    let first = json!({"round":0,"at":d["created_at"]});
    let start = solo && (d["rework_count"] == 0 || old.first().is_some_and(|v| v["round"] == 1));
    let by_round: HashMap<_, _> = old.iter().map(|turn| (n(turn, "round"), turn)).collect();
    for turn in start.then_some(&first).into_iter().chain(old) {
        let round = n(turn, "round");
        if round > 0 && assigned.contains(&round) {
            continue;
        }
        let next = by_round.get(&(round + 1)).copied();
        let (reason, at) = if let Some(next) = next {
            (s(next, "reason"), next["previous"].as_i64())
        } else {
            (
                s(d, "result_reason"),
                d["result_at"]
                    .as_i64()
                    .filter(|at| d["status"] != "running" && *at >= n(d, "sent_at")),
            )
        };
        let state =
            if at.is_some() && reason == "error" || next.is_none() && d["status"] == "failed" {
                "failed"
            } else if d["status"] == "cancelled" && next.is_none()
                || at.is_some() && reason == "interrupted"
            {
                "stopped"
            } else if next.is_some() || at.is_some() || ended(d) {
                "done"
            } else if waiting {
                "waiting"
            } else {
                "active"
            };
        let (kind, active, done) = if turn["followup"] == true {
            ("work", "继续处理", "已完成")
        } else if round > 0 {
            ("fix", "在返工", "返工好了")
        } else {
            ("work", "在做", "做完了")
        };
        steps.push(json!({"id":format!("{}:{round}",s(d,"id")),"member":"lead","engine":engine,"kind":kind,"state":state,"label":label(state,active,done),"startedAt":turn["at"],"endedAt":at.or_else(||ended(d).then_some(n(d,"updated_at")))}))
    }
    steps.sort_by_key(|v| n(v, "startedAt"));
    let mut until = HashMap::<String, i64>::new();
    for step in steps.iter_mut() {
        let start = n(step, "startedAt");
        until.retain(|_, end| *end > start);
        if until.keys().any(|k| k != s(step, "member")) {
            step["parallel"] = true.into()
        }
        let end = step["endedAt"].as_i64().unwrap_or_else(|| {
            if matches!(s(step, "state"), "active" | "waiting") {
                i64::MAX
            } else {
                0
            }
        });
        if end > start {
            let slot = until.entry(s(step, "member").to_owned()).or_default();
            *slot = end.max(*slot)
        }
    }
    if steps.len() > 40 {
        steps.drain(..steps.len() - 40);
    }
}
fn step(a: &V, w: &V, report: &V, live: bool, waiting: bool, reviewer: bool) -> V {
    let open = matches!(s(a, "status"), "starting" | "running" | "unknown");
    let state = if a["status"] == "failed"
        || report["outcome"] == "failed"
        || a["task_status"] == "failed" && report.is_null()
    {
        "failed"
    } else if a["status"] == "stopped" || open && !live {
        "stopped"
    } else if !open {
        "done"
    } else if waiting {
        "waiting"
    } else {
        "active"
    };
    let role = s(w, "role").to_lowercase();
    let follow = a["followup"] == true;
    let review = reviewer || report["phase"] == "reviewing" || report["cardKind"] == "review";
    let fix = report["phase"] == "fixing"
        || follow && w["implementer"] == w["id"]
        || matches!(role.as_str(), "修改" | "修复" | "fix");
    let repeat = follow
        || role.contains("复审")
        || role.contains("复查")
        || report["round"].as_i64().unwrap_or(n(w, "round")) > 1;
    let coding = ["实现", "开发", "编程", "写代码", "implement", "coding"]
        .iter()
        .any(|t| role.contains(t))
        || role.is_empty() && w["title"] == "实现";
    let count = report["findings"]
        .as_array()
        .filter(|a| !a.is_empty())
        .map_or_else(
            || {
                report["findingCounts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| n(v, "count"))
                    .sum()
            },
            |v| v.len() as i64,
        );
    let findings = format!("提了 {count} 处");
    let (kind, action, done) = if review {
        (
            "review",
            if repeat { "复查中" } else { "审查中" },
            if count > 0 {
                findings.as_str()
            } else if report["verdict"] == "pass" {
                "通过"
            } else {
                "审完了"
            },
        )
    } else if fix {
        ("fix", "在改", "改好了")
    } else if coding {
        ("work", "在写", "写好了")
    } else {
        ("work", "在做", "做完了")
    };
    json!({"id":a["id"],"member":w["name"],"engine":w["engine"],"kind":kind,"state":state,"label":label(state,action,done),"startedAt":a["created_at"],"endedAt":a["settled_at"]})
}
fn activity(detail: &str, session: &V, default: &str) -> String {
    let line = if !detail.trim().is_empty() {
        detail
    } else if session["state"] == "running" && !s(session, "activity").is_empty() {
        s(session, "activity")
    } else {
        default
    };
    let text = line
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("~~~") && !l.starts_with("\x60\x60\x60"))
        .unwrap_or_default();
    if text.starts_with("正在读取 ") {
        return "正在读取文件".into();
    }
    if text.starts_with("正在修改 ") {
        return "正在修改文件".into();
    }
    summary::clip(text, 80)
}
fn gather(requests: &mut Vec<V>, session: &V) -> bool {
    let mut waiting = session["waiting"] == true || session["attention"]["phase"] == "needs_you";
    for p in std::iter::once(&session["pendingRequest"])
        .chain(session["requests"].as_array().into_iter().flatten())
    {
        if p["heldByLead"] == true
            || p["hidden"] == true
            || p["id"].is_null()
            || session["state"] == "stopped" && p["trust"] == true
        {
            continue;
        }
        waiting = true;
        if !requests.iter().any(|v| v["id"] == p["id"]) {
            requests.push(p.clone())
        }
    }
    waiting
}
#[derive(Default)]
struct History {
    workers: HashMap<String, Vec<V>>,
    attempts: HashMap<String, Vec<V>>,
    decisions: HashMap<String, Vec<V>>,
    seen: HashMap<String, i64>,
    reports: HashMap<String, V>,
}
impl PgRead {
    pub(super) async fn team_collaborations(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        params: &V,
        now: i64,
    ) -> Result<V> {
        let mut list = self.team_dispatch_views(params, now, false).await?;
        self.team_project_dispatches(cipher, facts, &mut list)
            .await?;
        Ok(json!({"collaborations":list}))
    }
}
impl<M: Send> PgTx<M> {
    pub(super) async fn team_project_dispatches(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        list: &mut [V],
    ) -> Result<()> {
        if list.is_empty() {
            return Ok(());
        }
        let ids: Vec<&str> = list.iter().map(|d| s(d, "id")).collect();
        let mut history = History::default();
        let mut runs = HashSet::new();
        for row in rows!(self,"SELECT coalesce(to_jsonb(w),'{}')||jsonb_build_object('owner',d.id,'linked',r.id,'live',r.status IN ('active','paused'),'lead_cwd',r.cwd,'link_round',link.value->'round','summary',CASE WHEN (link.value->>'round')=d.rework_count::text THEN r.summary END,'reviewer',g.reviewer,'implementer',g.implementer,'phase',g.phase,'round',g.round,'max',g.max_rounds,'decision',g.decision_id,'task_status',t.status,'task_title',t.title,'rounds',t.rounds,'result',t.result,'handoff_status',h.status)
 FROM app.bot_cli_dispatches d CROSS JOIN LATERAL jsonb_array_elements(d.team_runs_json::jsonb) WITH ORDINALITY link(value,ord)
 JOIN app.cli_team_runs r ON (r.wid,r.id,r.lead_key)=(d.wid,link.value->>'id',d.session_key)
 LEFT JOIN app.cli_team_workers w ON (w.wid,w.run_id)=(r.wid,r.id)
 LEFT JOIN app.cli_team_reviews g ON (g.wid,g.run_id)=(w.wid,w.run_id) AND w.id IN (g.implementer,g.reviewer)
 LEFT JOIN LATERAL(SELECT t.status,t.title,t.rounds,t.result FROM app.cli_team_tasks t WHERE (t.wid,t.worker_id)=(w.wid,w.id) ORDER BY (t.status='running') DESC,t.legacy_seq DESC LIMIT 1)t ON true
 LEFT JOIN LATERAL(SELECT h.status FROM app.cli_team_handoffs h WHERE (h.wid,h.new_worker_id)=(w.wid,w.id) ORDER BY h.created_at DESC LIMIT 1)h ON true
 WHERE d.wid=app.current_wid() AND d.id=ANY($1) ORDER BY d.id,link.ord,w.created_at,w.legacy_seq",&ids){
 runs.insert(s(&row,"linked").to_owned());
 history.workers.entry(s(&row,"owner").into()).or_default().push(row);
 }
        let runs: Vec<_> = runs.into_iter().collect();
        if !runs.is_empty() {
            for row in rows!(
                self,
                "SELECT jsonb_build_object('worker',a.worker_id,'id',a.id,'status',a.status,'created_at',a.created_at,'settled_at',a.settled_at,'review_result',a.review_result,'followup',a.followup_spec IS NOT NULL,'task_status',t.status) FROM app.cli_team_tasks t JOIN app.cli_team_dispatches a ON (a.wid,a.task_id,a.worker_id)=(t.wid,t.id,t.worker_id) WHERE t.wid=app.current_wid() AND t.run_id=ANY($1) ORDER BY (a.status IN ('starting','running','unknown')),t.legacy_seq,a.legacy_seq",
                &runs
            ) {
                history
                    .attempts
                    .entry(s(&row, "worker").into())
                    .or_default()
                    .push(row);
            }
            for row in rows!(
                self,
                "SELECT jsonb_build_object('id',id,'run',run_id,'sender',sender,'type',type,'created_at',created_at,'payload',CASE WHEN type IN ('report','escalation') THEN payload_json END) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=ANY($1) AND (sender LIKE 'worker:%' OR type='escalation') ORDER BY created_at,seq",
                &runs
            ) {
                let payload = parse(&row, "payload");
                if let Some(worker) = s(&row, "sender").strip_prefix("worker:") {
                    history
                        .seen
                        .insert(worker.to_owned(), n(&row, "created_at"));
                    if row["type"] == "report" {
                        let mut attempts = history
                            .attempts
                            .get(worker)
                            .into_iter()
                            .flatten()
                            .filter(|a| a["status"] == "reported");
                        let id = payload["assignmentId"].as_str().or_else(|| {
                            let only = attempts.next()?;
                            attempts.next().is_none().then(|| s(only, "id"))
                        });
                        if let Some(id) = id {
                            history.reports.insert(id.into(), payload);
                        }
                    }
                } else if row["sender"] == "nex" && payload["assignmentId"].is_string() {
                    history.decisions.entry(s(&row,"run").into()).or_default().push(json!({"id":row["id"],"created_at":row["created_at"],"token":payload["assignmentId"],"decided":payload["decidedAt"]}));
                }
            }
        }
        for item in list.iter_mut() {
            history.project(cipher, facts, item)?
        }
        Ok(())
    }
}
impl History {
    fn project(&self, cipher: &WorkspaceCipher, facts: &Snapshot, item: &mut V) -> Result<()> {
        let d = item
            .as_object_mut()
            .and_then(|v| v.remove("_dispatch"))
            .ok_or(CoreError::Internal)?;
        let key = s(&d, "session_key");
        let mut parts = key.split(':');
        let device = parts.next().unwrap_or_default();
        let engine = parts.next().unwrap_or_default();
        let session = |key: &str, live: bool| {
            facts
                .sessions
                .get(key)
                .filter(|v| !ended(item) && live && v["hidden"] != true && v["archived"] != true)
                .unwrap_or(&V::Null)
        };
        let lead = session(key, true);
        let mut requests = Vec::new();
        let waiting = gather(&mut requests, lead);
        let status = lead_status(s(item, "status"), s(&d, "result_reason"), waiting);
        let workers = self
            .workers
            .get(s(item, "id"))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut people: Vec<V> = vec![];
        let mut samples = HashMap::<String, (i64, V)>::new();
        let mut steps = vec![];
        let mut assigned = HashSet::new();
        let mut next = None;
        let mut seen_runs = HashSet::new();
        for raw in workers {
            let run = s(raw, "linked");
            if seen_runs.insert(run) {
                for decision in self.decisions.get(run).into_iter().flatten() {
                    let done = decision["decided"].is_number();
                    if !done
                        && !workers.iter().any(|w| {
                            w["decision"] == decision["token"] && w["phase"] == "needs_decision"
                        })
                    {
                        continue;
                    }
                    let state = if done {
                        "done"
                    } else if ended(item) {
                        "stopped"
                    } else {
                        "active"
                    };
                    steps.push(json!({"id":decision["id"],"member":"lead","engine":engine,"kind":"lead","state":state,"label":label(state,"在定","定了"),"startedAt":decision["created_at"],"endedAt":decision["decided"]}));
                }
            }
            let id = s(raw, "id");
            if id.is_empty() {
                continue;
            }
            let mut w = raw.clone();
            let attempts = self.attempts.get(id).map(Vec::as_slice).unwrap_or_default();
            let last = attempts.last().unwrap_or(&V::Null);
            w["dispatch"] = last["status"].clone();
            let replaced = w["review_replaced_by"].is_string();
            let live = !ended(item) && w["live"] == true;
            let current = session(
                s(&w, "session_key"),
                live && !replaced && w["parked"] != true,
            );
            let role = s(&w, "role").to_lowercase();
            let reviewer = w["reviewer"] == id
                || ["审查", "复审", "review"].iter().any(|t| role.contains(t));
            let planned = matches!(s(&w, "task_status"), "waiting" | "ready");
            let reserved = w["reviewer"] == id
                && attempts.is_empty()
                && w["status"] == "starting"
                && w["phase"] != "needs_decision";
            if live && !replaced && next.is_none() && (planned || reserved) {
                let task = if reviewer {
                    if n(&w, "round") > 1 {
                        "复查"
                    } else {
                        "审查"
                    }
                } else {
                    w["task_title"].as_str().unwrap_or_else(|| s(&w, "title"))
                };
                if !task.is_empty() {
                    next = Some(summary::clip(&format!("{} {task}", s(&w, "name")), 40))
                }
            }
            let handed_to = workers
                .iter()
                .find(|other| other["id"] == w["review_replaced_by"])
                .map(|other| other["name"].clone());
            let prev_worker = workers
                .iter()
                .find(|other| other["review_replaced_by"] == id);
            let taken_from = prev_worker.map(|other| other["name"].clone());
            let handoff_pending = taken_from.is_some() && w["status"] == "starting";
            if !handoff_pending
                && attempts.is_empty()
                && (replaced
                    || reserved
                    || w["session_key"].is_null() && (planned || w["status"] == "stopped"))
            {
                continue;
            }
            let result: V = match w["result"].as_str() {
                Some(enc) => cipher.decrypt_json(enc)?,
                None => V::Null,
            };
            let waiting = gather(&mut requests, current);
            let state = if replaced && last["status"] == "reported" {
                "reported"
            } else if waiting {
                "waiting"
            } else {
                views::projected(&w, current, live)
            };
            let round = n(&w, "rounds").max(1);
            let active = matches!(state, "running" | "starting" | "waiting");
            let note = if active {
                w["progress_note"]
                    .as_str()
                    .map(|enc| cipher.decrypt(enc))
                    .transpose()?
                    .map(|v| v.to_string())
                    .unwrap_or_default()
            } else {
                s(&result, "summary").to_owned()
            };
            let handoff_activity: String;
            let task = if handoff_pending {
                if w["handoff_status"] == "launching" {
                    "正在启动"
                } else if let Some(prev) = prev_worker {
                    handoff_activity = format!("等 {} 停下后开始", views::label(s(prev, "engine")));
                    handoff_activity.as_str()
                } else {
                    "正在启动"
                }
            } else {
                match s(&w, "phase") {
                    "fixing" if active => "按意见修改",
                    "reviewing" if active && n(&w, "round") > 1 => "复查修改",
                    _ => w["title"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .unwrap_or("协作任务"),
                }
            };
            let seen = n(&w, "progress_at")
                .max(n(last, "settled_at"))
                .max(self.seen.get(id).copied().unwrap_or(0))
                .max(n(current, "lastActivityAt"));
            let can_handoff = w["live"] == true
                && w["review_replaced_by"].is_null()
                && w["parked"] != true
                && !matches!(s(&w, "phase"), "accepted" | "cancelled")
                && matches!(state, "running" | "waiting" | "failed" | "reported");
            let stop_unconfirmed_resolved = w["stop_json"].is_object()
                && s(&w["stop_json"], "text").starts_with("停止未确认")
                && facts.synced
                && current["online"] == true
                && current["synced"] == true
                && current["state"] == "stopped";
            let stop_view = (w["stop_json"].is_object()
                && !stop_unconfirmed_resolved
                && (w["status"] == "failed"
                    || w["status"] == "stopped"
                    || w["phase"] == "needs_decision"))
                .then(|| {
                    let mut v = w["stop_json"].clone();
                    v["text"] = stop::display(&v).into();
                    v
                });
            let mut member = compact(
                json!({"name":w["name"],"lead":false,"engine":w["engine"],"role":w["role"].as_str().filter(|v|!v.is_empty()).unwrap_or("工人"),"status":state,"round":round,"phase":w["phase"],"reviewRound":w["round"],"reviewRounds":w["max"],"replaced":replaced.then_some(true),"findings":result["findings"].as_array().map(Vec::len).filter(|_|reviewer),"activity":activity(&note,current,task),"seenAt":(seen>=n(&w,"created_at")&&seen>0).then_some(seen),"runId":w["linked"],"stop":stop_view,"handedTo":handed_to,"takenFrom":taken_from,"canHandoff":can_handoff.then_some(true)}),
            );
            member["sessionKey"] = w["session_key"].clone();
            if w["phase"].is_string() {
                let findings = workers
                    .iter()
                    .find(|v| v["id"] == w["reviewer"])
                    .and_then(|v| v["result"].as_str())
                    .map(|enc| cipher.decrypt_json::<V>(enc))
                    .transpose()?
                    .unwrap_or_default();
                member["reviewIssues"]=findings["findings"].as_array().into_iter().flatten().take(5).map(|f|json!({"severity":f["severity"],"issue":summary::clip(s(f,"issue"),200)})).collect();
            }
            if let Some(old) = people.iter_mut().find(|p| p["name"] == w["name"]) {
                *old = member
            } else {
                people.push(member)
            }
            let stat = cards::stats(&w, current, 0);
            if stat["changes"].is_object() {
                let path = directory(s(&w, "device_id"), s(&w, "cwd"));
                let at = n(&current["git"], "sampledAt").max(n(&w, "updated_at"));
                if samples.get(&path).is_none_or(|(time, _)| at >= *time) {
                    samples.insert(path, (at, stat["changes"].clone()));
                }
            }
            if handoff_pending && attempts.is_empty() {
                let from_label = prev_worker
                    .map(|p| views::label(s(p, "engine")))
                    .unwrap_or("");
                let to_label = views::label(s(&w, "engine"));
                let handoff_label = if from_label.is_empty() {
                    format!("{to_label} 接手中")
                } else {
                    format!("{from_label} → {to_label} 接手中")
                };
                steps.push(json!({
                    "id": format!("handoff:{id}"),
                    "member": w["name"],
                    "engine": w["engine"],
                    "kind": if reviewer { "review" } else { "work" },
                    "state": "active",
                    "label": handoff_label,
                    "startedAt": w["created_at"],
                    "endedAt": V::Null,
                }));
            }
            for (idx, a) in attempts.iter().enumerate() {
                assigned.insert(n(&w, "link_round"));
                let report = a["review_result"]
                    .as_str()
                    .map(|enc| cipher.decrypt_json::<V>(enc))
                    .transpose()?
                    .or_else(|| self.reports.get(s(a, "id")).cloned())
                    .unwrap_or_default();
                let mut item_step = step(a, &w, &report, live, waiting, reviewer);
                if idx == 0
                    && let Some(prev) = prev_worker
                {
                    let from_label = views::label(s(prev, "engine"));
                    let to_label = views::label(s(&w, "engine"));
                    if matches!(s(&item_step, "state"), "active" | "waiting") {
                        item_step["label"] = format!("{from_label} → {to_label} 接手").into();
                    }
                }
                steps.push(item_step)
            }
        }
        let git = parse(&d, "git_changes_json");
        let last = workers.last().unwrap_or(&V::Null);
        let path = directory(
            device,
            last["lead_cwd"].as_str().unwrap_or_else(|| s(lead, "cwd")),
        );
        if git.is_object() && (item["status"] != "running" || !samples.contains_key(&path)) {
            samples.insert(path, (n(&d, "updated_at"), git));
        }
        let result = if item["status"] == "running" {
            String::new()
        } else if !s(&d, "result_text").is_empty() {
            s(&d, "result_text").into()
        } else {
            last["summary"]
                .as_str()
                .map(|v| cipher.decrypt(v))
                .transpose()?
                .map(|v| v.to_string())
                .unwrap_or_default()
        };
        let seen = n(&d, "result_at").max(n(lead, "lastActivityAt"));
        people.insert(0,compact(json!({"name":"lead","lead":true,"role":"把关","sessionKey":key,"engine":engine,"status":status,"round":n(&d,"rework_count")+1,"activity":activity(&result,lead,s(item,"title")),"seenAt":(seen>=n(&d,"created_at")&&seen>0).then_some(seen)})));
        requests.sort_by(|a, b| {
            n(a, "createdAt")
                .cmp(&n(b, "createdAt"))
                .then_with(|| s(a, "id").cmp(s(b, "id")))
        });
        finish(&mut steps, &d, engine, status == "waiting", &assigned);
        *item = json!({"id":item["id"],"botId":item["botId"],"title":item["title"],"status":item["status"],"lead":{"type":"session","sessionKey":key},"members":people,"requests":requests,"question":item["question"],"changes":changes(samples.values().map(|(_,v)|v)),"createdAt":item["createdAt"],"endedAt":item["endedAt"],"steps":steps,"next":next,"options":item["options"],"answer":item["answer"],"questionId":item["questionId"],"shots":item["shots"],"group":item["group"]});
        if let Some(obj) = item.as_object_mut() {
            obj.retain(|k, v| {
                !v.is_null() || matches!(k.as_str(), "question" | "endedAt" | "changes")
            })
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relay_matches_status_changes_and_rework_from_previous_core() {
        let fixture: V = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/D23/legacy.json"
        )))
        .unwrap();
        let data = &fixture["relay"];
        for v in data["statuses"].as_array().unwrap() {
            assert_eq!(
                v["expected"],
                lead_status(s(v, "status"), s(v, "reason"), v["waiting"] == true)
            )
        }
        assert_eq!(
            data["changes"],
            changes(data["samples"].as_array().unwrap().iter())
        );
        let mut steps = vec![];
        finish(&mut steps, &data["row"], "pi", false, &HashSet::new());
        assert_eq!(json!({"steps":steps}), data["progress"]);
    }
}
