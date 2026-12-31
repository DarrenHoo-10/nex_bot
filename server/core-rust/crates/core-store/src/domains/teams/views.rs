use super::*;
pub(super) fn projected(w: &V, session: &V, run_live: bool) -> &'static str {
    match (s(w, "status"), s(w, "dispatch"), s(w, "task_status")) {
        ("failed", _, _) => "failed",
        ("stopped", "reported", t)
            if !run_live
                && !matches!(t, "failed" | "cancelled")
                && !matches!(s(w, "phase"), "cancelled" | "failed") =>
        {
            "reported"
        }
        ("stopped", d, "succeeded")
            if !run_live
                && !matches!(d, "stopped" | "failed")
                && !matches!(s(w, "phase"), "cancelled" | "failed") =>
        {
            "reported"
        }
        ("stopped", _, _) | (_, "stopped", _) => "stopped",
        (_, "failed", _) => "failed",
        (_, "unknown", _) | (_, _, "blocked") => "waiting",
        ("starting", _, _) | (_, "starting", _) => "starting",
        _ if !session["pendingRequest"].is_null() || session["waiting"] == true => "waiting",
        (_, _, "failed") => "failed",
        (_, "reported", _) | (_, _, "succeeded") => "reported",
        (_, "running", _) => "running",
        _ => "reported",
    }
}
pub(super) fn label(e: &str) -> &str {
    match e {
        "pi" => "Pi",
        "claude" => "Claude",
        "codex" => "Codex",
        "agy" => "AGY",
        _ => e,
    }
}
pub(super) fn account(d: &V, e: &str, wanted: &str) -> std::result::Result<Option<String>, String> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return Ok(None);
    }
    if d["accountApi"] != true {
        return Err("电脑端版本过旧，升级后可用".into());
    }
    let all = d["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["engine"] == e);
    let item = all.clone().find(|a| a["id"] == wanted).or_else(|| {
        all.filter(|a| s(a, "name").to_lowercase() == wanted.to_lowercase())
            .min_by_key(|a| !(a["team"] == true || a["isDefault"] == true))
    });
    match item {
        Some(a) if a["team"] == true || a["isDefault"] == true => Ok(Some(s(a, "id").into())),
        Some(_) => Err(format!(
            "「{wanted}」没有开启「允许协作使用」。请让用户在该电脑的账号管理里开启，不要改用其他方式启动。"
        )),
        None => Err(format!(
            "{} 没有名为「{wanted}」的账号。运行 `nex agents` 查看可用账号。",
            label(e)
        )),
    }
}
fn catalog(c: &Command<'_>, cfg: &V, max: i64) -> V {
    let a = c.args();
    let models = c.call.command == "models";
    if models && cfg["dispatchMode"] == "off" {
        return fail("协作派活已在设置中关闭");
    }
    let d = match dispatch::select(c.facts, a.get("device")) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    if d["online"] != true {
        return fail("目标电脑离线或未开启 NexAgent");
    }
    if models && d["needsUpgrade"] == true {
        return fail("电脑端版本过旧，升级后可用");
    }
    let requested = field(a, &["agent", "engine"], 32).to_lowercase();
    if models && !requested.is_empty() && !ENGINES.contains(&requested.as_str()) {
        return fail(format!(
            "不支持的 Agent：{requested}。可用：claude, codex, agy, pi"
        ));
    }
    if models && requested.is_empty() && a.get("account").is_some() {
        return fail("`--account` 需要同时指定 Agent，例如 `nex models claude --account <账号名>`");
    }
    let account = if models {
        match account(d, &requested, &field(a, &["account"], 128)) {
            Ok(v) => v,
            Err(e) => return fail(e),
        }
    } else {
        None
    };
    let mut data = if d["id"] == c.device {
        json!({})
    } else {
        json!({"deviceId":d["id"],"deviceName":d["name"]})
    };
    let mut lines = vec![];
    let mut engines = vec![];
    for e in ENGINES {
        let installed = strings(&d["engines"], 4).iter().any(|v| v == e);
        let enabled = installed
            && cfg["dispatchMode"] != "off"
            && strings(&cfg["enabledEngines"], 4).iter().any(|v| v == e);
        if models && (!requested.is_empty() && e != requested || !enabled) {
            continue;
        }
        let catalog = if let Some(key) = &account {
            &d["accountCatalogs"][key]
        } else {
            &d["catalogs"][e]
        };
        let mut entry = json!({"engine":e,"label":label(e)});
        if !models {
            entry["enabled"] = enabled.into();
            entry["installed"] = installed.into();
            entry["permissions"] = json!(["full"]);
            entry["defaultPermission"] = "full".into();
            if enabled {
                entry["accounts"]=d["accounts"].as_array().into_iter().flatten().filter(|x|x["engine"]==e&&(x["team"]==true||x["isDefault"]==true)).map(|x|compact(json!({"name":x["name"],"default":(x["isDefault"]==true).then_some(true),"api":x["apiHost"],"model":x["model"]}))).collect()
            }
        }
        let mut names = vec![];
        if enabled {
            let list: Vec<V> = catalog["models"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| {
                    names.push(s(x, "id"));
                    compact(json!({"id":x["id"],"label":x["label"],"efforts":x["efforts"]}))
                })
                .collect();
            if models || !list.is_empty() {
                entry["models"] = json!(list)
            }
            if !catalog["current"].is_null() {
                entry[if models { "current" } else { "currentModel" }] = catalog["current"].clone()
            }
            if !catalog["currentEffort"].is_null() {
                entry["currentEffort"] = catalog["currentEffort"].clone()
            }
        }
        lines.push(format!(
            "- {} ({e}) {}",
            label(e),
            if !installed {
                "未安装".into()
            } else if !enabled {
                "已停用".into()
            } else {
                names.join("、")
            }
        ));
        engines.push(entry)
    }
    if models {
        data["engines"] = json!(engines)
    } else {
        lines.insert(
            0,
            format!(
                "可派活 Agent（上限 {max}，模式 {}）：",
                s(cfg, "dispatchMode")
            ),
        );
        data["agents"] = json!(engines);
        data["dispatchMode"] = cfg["dispatchMode"].clone();
        data["maxWorkers"] = max.into()
    }
    success(lines.join("\n"), data)
}
impl<M> PgTx<M> {
    pub(super) async fn team_views_batch(
        &mut self,
        runs: &[V],
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        board: bool,
        at: i64,
    ) -> Result<Vec<V>> {
        if runs.is_empty() {
            return Ok(vec![]);
        }
        let run_ids: Vec<String> = runs
            .iter()
            .map(|r| s(r, "id").to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        let mut lead_keys: Vec<String> = runs
            .iter()
            .map(|r| s(r, "lead_key").to_owned())
            .filter(|k| !k.is_empty())
            .collect();
        lead_keys.sort();
        lead_keys.dedup();

        let all_workers: Vec<V> = sqlx::query_scalar(
            "SELECT to_jsonb(w)||jsonb_build_object('task',t.id,'task_status',t.status,'result',t.result,'dispatch',d.status,'started',d.created_at,'settled',d.settled_at,'last',d.updated_at,'reviewer',g.reviewer,'phase',g.phase,'round',g.round,'max',g.max_rounds,'unread',coalesce(u.cnt,0)) FROM app.cli_team_workers w
 LEFT JOIN LATERAL(SELECT * FROM app.cli_team_tasks t WHERE (t.wid,t.worker_id)=(w.wid,w.id) ORDER BY legacy_seq DESC LIMIT 1)t ON true
 LEFT JOIN LATERAL(SELECT status,created_at,settled_at,updated_at FROM app.cli_team_dispatches d WHERE (d.wid,d.worker_id,d.task_id)=(w.wid,w.id,t.id) ORDER BY legacy_seq DESC LIMIT 1)d ON true
 LEFT JOIN app.cli_team_reviews g ON (g.wid,g.run_id)=(w.wid,w.run_id) AND w.id IN (g.implementer,g.reviewer)
 LEFT JOIN (SELECT run_id,recipient,count(*) AS cnt FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=ANY($1) AND read_at IS NULL AND status<>'held' GROUP BY run_id,recipient) u ON u.run_id=w.run_id AND u.recipient='worker:'||w.id
 WHERE w.wid=app.current_wid() AND w.run_id=ANY($1) ORDER BY w.run_id,w.created_at,w.legacy_seq",
        )
        .bind(&run_ids)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut workers_by_run: std::collections::HashMap<String, Vec<V>> =
            std::collections::HashMap::with_capacity(run_ids.len());
        for w in all_workers {
            let entry = workers_by_run
                .entry(s(&w, "run_id").to_owned())
                .or_default();
            if entry.len() < 500 {
                entry.push(w);
            }
        }

        let held_rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT run_id,count(*) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=ANY($1) AND status='held' GROUP BY run_id",
        )
        .bind(&run_ids)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let held_by_run: std::collections::HashMap<String, i64> = held_rows.into_iter().collect();

        let dispatch_rows: Vec<(String, String, String)> = if lead_keys.is_empty() {
            vec![]
        } else {
            sqlx::query_as(
                "SELECT session_key,id,team_runs_json FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND session_key=ANY($1) AND team_runs_json<>'[]' ORDER BY legacy_seq DESC",
            )
            .bind(&lead_keys)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
        };
        let mut dispatch_by_lead_run: std::collections::HashMap<(String, String), V> =
            std::collections::HashMap::new();
        for (lead_key, id, runs_json) in dispatch_rows {
            if let Ok(V::Array(items)) = serde_json::from_str::<V>(&runs_json) {
                for item in items {
                    if let Some(rid) = item["id"].as_str() {
                        dispatch_by_lead_run
                            .entry((lead_key.clone(), rid.to_owned()))
                            .or_insert_with(|| V::String(id.clone()));
                    }
                }
            }
        }

        let mut tasks_by_run: std::collections::HashMap<String, Vec<V>> =
            std::collections::HashMap::new();
        if board {
            let all_tasks: Vec<V> = sqlx::query_scalar(
                "SELECT to_jsonb(t)||jsonb_build_object('name',w.name,'session',w.session_key) FROM app.cli_team_tasks t LEFT JOIN app.cli_team_workers w ON (t.wid,t.worker_id)=(w.wid,w.id) WHERE t.wid=app.current_wid() AND t.run_id=ANY($1) ORDER BY t.run_id,t.created_at,t.legacy_seq",
            )
            .bind(&run_ids)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            for t in all_tasks {
                let entry = tasks_by_run.entry(s(&t, "run_id").to_owned()).or_default();
                if entry.len() < 500 {
                    entry.push(t);
                }
            }
        }

        let empty = vec![];
        let mut out = Vec::with_capacity(runs.len());
        for r in runs {
            let run = s(r, "id");
            let lead = s(r, "lead_key");
            let raw = workers_by_run.get(run).unwrap_or(&empty);
            let held = json!(held_by_run.get(run).copied().unwrap_or(0));
            let dispatch = dispatch_by_lead_run
                .get(&(lead.to_owned(), run.to_owned()))
                .cloned()
                .unwrap_or(V::Null);
            let tasks = tasks_by_run.get(run).unwrap_or(&empty);
            out.push(format_team_view(
                r, raw, held, dispatch, tasks, cipher, facts, board, at,
            )?);
        }
        Ok(out)
    }

    pub(super) async fn team_view(
        &mut self,
        r: &V,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        board: bool,
    ) -> Result<V> {
        let at = if board { 0 } else { self.team_time().await? };
        let mut out = self
            .team_views_batch(std::slice::from_ref(r), cipher, facts, board, at)
            .await?;
        out.pop().ok_or(CoreError::NotFound)
    }
}

#[allow(clippy::too_many_arguments)]
fn format_team_view(
    r: &V,
    raw: &[V],
    held: V,
    dispatch: V,
    tasks: &[V],
    cipher: &WorkspaceCipher,
    facts: &Snapshot,
    board: bool,
    at: i64,
) -> Result<V> {
    let run = s(r, "id");
    let mut name = clean_name(s(r, "title"));
    if name.is_empty() {
        name = run_name(raw.iter().map(|w| s(w, "title")))
    }
    let mut v = compact(
        json!({"id":run,"dispatchId":dispatch,"leadKey":r["lead_key"],"title":name,"status":r["status"],"heldCount":(held!=0).then_some(held),"createdAt":r["created_at"],"updatedAt":r["updated_at"],"finishedAt":r["finished_at"]}),
    );
    if let Some(enc) = r["summary"].as_str() {
        v["summary"] = cipher.decrypt(enc)?.to_string().into()
    }
    if board {
        let mut items = vec![];
        let by_name: std::collections::HashMap<_, _> =
            tasks.iter().map(|t| (s(t, "name"), t)).collect();
        for t in tasks {
            let result: V = if let Some(enc) = t["result"].as_str() {
                cipher.decrypt_json(enc)?
            } else {
                V::Null
            };
            let mut item = compact(
                json!({"id":t["id"],"runId":run,"dispatchId":dispatch,"title":t["title"],"role":t["role"],"status":t["status"],"workerName":t["name"],"after":strings(&parse(t,"after_json"),20).iter().filter_map(|name|by_name.get(name.as_str()).map(|t|&t["id"])).collect::<Vec<_>>(),"rounds":t["rounds"],"updatedAt":t["updated_at"]}),
            );
            item["sessionKey"] = t["session"].clone();
            let note = match s(t, "status") {
                "blocked" => {
                    let dependencies = strings(&parse(t, "after_json"), 20);
                    let upstream = dependencies
                        .iter()
                        .filter_map(|n| by_name.get(n.as_str()))
                        .find(|v| matches!(s(v, "status"), "failed" | "cancelled" | "blocked"));
                    upstream.map_or_else(
                        || "前置任务未完成".into(),
                        |v| {
                            format!(
                                "前置任务「{}」{}",
                                s(v, "title"),
                                match s(v, "status") {
                                    "failed" => "失败",
                                    "cancelled" => "已取消",
                                    _ => "已阻塞",
                                }
                            )
                        },
                    )
                }
                "failed" | "succeeded" => [
                    s(&result, "brief"),
                    s(&result, "summary"),
                    s(&result, "body"),
                ]
                .into_iter()
                .find(|v| !v.is_empty())
                .unwrap_or(if t["status"] == "failed" {
                    "任务执行失败"
                } else {
                    ""
                })
                .to_string(),
                _ => String::new(),
            };
            if !note.is_empty() {
                item["note"] = summary::clip(&note, 200).into()
            }
            items.push(item)
        }
        v["tasks"] = json!(items);
    } else {
        let run_live = matches!(s(r, "status"), "active" | "paused");
        let mut workers = vec![];
        for w in raw {
            // A reused session's live requests and counters belong to its new seat.
            let session = if run_live && w["parked"] != true {
                facts.sessions.get(s(w, "session_key")).unwrap_or(&V::Null)
            } else {
                &V::Null
            };
            let result: V = if let Some(enc) = w["result"].as_str() {
                cipher.decrypt_json(enc)?
            } else {
                V::Null
            };
            let mut item = compact(
                json!({"id":w["id"],"runId":run,"dispatchId":dispatch,"taskId":w["task"],"name":w["name"],"engine":w["engine"],"deviceId":w["device_id"],"cwd":w["cwd"],"role":w["role"],"title":w["title"],"permissions":w["permissions"],"model":w["model"],"status":projected(w,session,run_live),"phase":w["phase"],"reviewRound":w["round"],"reviewRounds":w["max"],"summary":result["summary"],"unreadCount":(w["unread"]!=0).then_some(&w["unread"]),"findingsCount":result["findings"].as_array().map(Vec::len).filter(|n|*n>0),"context":session["context"],"createdAt":w["created_at"],"updatedAt":w["updated_at"]}),
            );
            item["sessionKey"] = w["session_key"].clone();
            let stats = cards::stats(w, session, at);
            if stats.as_object().is_some_and(|v| !v.is_empty()) {
                item["stats"] = stats
            }
            if !w["review_replaced_by"].is_null() {
                item["replaced"] = true.into()
            }
            if matches!(s(w, "status"), "failed" | "stopped") && w["stop_json"].is_object() {
                let unconfirmed = s(&w["stop_json"], "text").starts_with("停止未确认");
                let confirmed_stopped = unconfirmed
                    && facts.synced
                    && session["online"] == true
                    && session["synced"] == true
                    && session["state"] == "stopped";
                if !confirmed_stopped {
                    let mut stop_view = w["stop_json"].clone();
                    stop_view["text"] = stop::display(&stop_view).into();
                    item["stop"] = stop_view;
                }
            }
            if let Some(next) = raw.iter().find(|other| other["id"] == w["review_replaced_by"]) {
                item["handedTo"] = next["name"].clone();
            }
            if let Some(previous) = raw.iter().find(|other| other["review_replaced_by"] == w["id"]) {
                item["takenFrom"] = previous["name"].clone();
            } else if w["status"] == "stopped"
                && w["session_key"].is_null()
                && w["task"].is_null()
                && w["review_replaced_by"].is_null()
            {
                item["unused"] = true.into();
            }
            if matches!(s(r, "status"), "active" | "paused")
                && w["review_replaced_by"].is_null()
                && w["parked"] != true
                && !matches!(s(w, "phase"), "accepted" | "cancelled")
                && matches!(s(&item, "status"), "running" | "waiting" | "failed" | "reported")
            {
                item["canHandoff"] = true.into();
            }
            if let Some(reviewer) = raw.iter().find(|other| other["id"] == w["reviewer"]) {
                let review: V = if let Some(enc) = reviewer["result"].as_str() {
                    cipher.decrypt_json(enc)?
                } else {
                    V::Null
                };
                item["reviewIssues"]=review["findings"].as_array().into_iter().flatten().take(5).map(|f|json!({"severity":f["severity"],"issue":summary::clip(&s(f,"issue").split_whitespace().filter(|word|!word.contains(['/','\\','`'])).collect::<Vec<_>>().join(" "),200)})).collect();
            }
            let p = &session["pendingRequest"];
            if !p.is_null() && p["heldByLead"] != true {
                item["pendingRequest"] =
                    json!({"id":p["id"],"kind":p["kind"],"tool":p["tool"],"summary":p["summary"]})
            }
            if let Some(enc) = w["progress_note"].as_str() {
                item["progressNote"] = cipher.decrypt(enc)?.to_string().into();
                item["progressAt"] = w["progress_at"].clone()
            }
            workers.push(item)
        }
        v["workers"] = json!(workers);
        v["limit"] = parse(r, "limits_json")["maxWorkers"]
            .as_i64()
            .unwrap_or(5)
            .clamp(1, 20)
            .into();
        if !r["limit_hit"].is_null() {
            v["limitHit"] = r["limit_hit"].clone()
        }
    }
    Ok(v)
}

impl<M> PgTx<M> {
    pub(super) async fn team_query(&mut self, c: &Command<'_>) -> Result<V> {
        let cfg = self.team_settings().await?;
        let max = parse(&c.run, "limits_json")["maxWorkers"]
            .as_i64()
            .or(cfg["maxWorkers"].as_i64())
            .unwrap_or(5);
        match c.call.command.as_str() {
            "agents" | "models" => {
                let mut result = catalog(c, &cfg, max);
                // This is a planning hint for the lead only. Ordinary
                // prompts, worker calls and the client tree never receive it.
                if c.call.command == "agents"
                    && result["ok"] == true
                    && c.worker.is_null()
                    && cfg["dispatchMode"] != "off"
                    && cfg["workerReuse"] != "off"
                    && c.run.is_null()
                    && c.args().get("device").is_none()
                    && c.facts
                        .devices
                        .iter()
                        .any(|d| d["id"] == c.device && d["teamResumeV1"] == true)
                {
                    let pool = self.team_pool_list(c).await?;
                    let suggestions: Vec<_> = pool["data"]["pool"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|p| {
                            p["state"] == "available"
                                && p["parked"] != true
                                && p["engine"] == "codex"
                        })
                        .take(3)
                        .map(|p| {
                            format!("{} {} {}", s(p, "poolWorkerId"), s(p, "role"), s(p, "area"))
                                .trim()
                                .to_owned()
                        })
                        .collect();
                    if !suggestions.is_empty() {
                        let line = summary::clip(&suggestions.join("、"), 360);
                        result["text"] = json!(format!(
                            "{}\n近期候选（派工时复核） {line}",
                            s(&result, "text")
                        ));
                    }
                }
                return Ok(result);
            }
            "guide" => return Ok(help::guide(&cfg, max, c.call.native, !c.worker.is_null())),
            _ => {}
        }
        let r = if c.run.is_null() {
            one!(
                self,
                "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND lead_key=$1 ORDER BY created_at DESC,legacy_seq DESC LIMIT 1",
                &c.key
            )
        } else {
            c.run.clone()
        };
        if c.call.command == "read" {
            if r.is_null() {
                return Ok(fail("当前会话没有协作记录"));
            }
            let name = field(c.args(), &["worker", "target"], 64);
            if name.is_empty() {
                return Ok(fail("缺少工人名称：`nex read <工人>`"));
            }
            let w = self.team_worker(s(&r, "id"), &name).await?;
            if w["session_key"].is_null() {
                return Ok(fail(format!("找不到已启动的工人 {name}")));
            }
            if !matches!(s(&r, "status"), "active" | "paused")
                || w["parked"] == true
                || self.team_history_detached(&w).await?
            {
                let task = self.team_task(s(&w, "id")).await?;
                let summary = match task["result"].as_str() {
                    Some(result) => c.cipher.decrypt_json::<V>(result)?["summary"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    None => String::new(),
                };
                return Ok(success(
                    if summary.is_empty() {
                        "本场没有可用的交付摘要".to_owned()
                    } else {
                        summary.clone()
                    },
                    json!({"worker":name,"runId":r["id"],"summary":summary,"items":[]}),
                ));
            }
            let limit = c.args()["limit"]
                .as_f64()
                .unwrap_or(20.)
                .round()
                .clamp(1., 40.) as usize;
            let session = c
                .facts
                .sessions
                .get(s(&w, "session_key"))
                .unwrap_or(&V::Null);
            let list = session["items"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let items = &list[list.len().saturating_sub(limit)..];
            let text = items
                .iter()
                .map(|i| match s(i, "kind") {
                    "turn" => format!("--- turn {} ---", s(i, "phase")),
                    "tool" => format!(
                        "[tool:{}] {} {}",
                        s(i, "name"),
                        s(i, "status"),
                        field(i, &["input"], 120)
                    ),
                    k => format!("[{k}] {}", s(i, "text")),
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(success(
                if text.is_empty() {
                    format!("{name} 暂无对话记录。")
                } else {
                    text
                },
                json!({"worker":name,"items":items,"more":session["more"]==true||list.len()>limit}),
            ));
        }
        if r.is_null() {
            return Ok(success(
                "当前会话尚未开启协作。运行 `nex start <agent> --run-title <协作名> --title <工人任务> --file <任务文件>` 开始。",
                json!({"run":null}),
            ));
        }
        let v = self.team_view(&r, c.cipher, c.facts, false).await?;
        let unread = one!(
            self,
            "SELECT to_jsonb(count(*)) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient='lead' AND read_at IS NULL AND status<>'held'",
            s(&r, "id")
        );
        let mut lines = vec![format!(
            "协作：{}（{}，上限 {}）",
            s(&v, "title"),
            s(&v, "status"),
            v["limit"]
        )];
        for w in v["workers"].as_array().into_iter().flatten() {
            let mut tags = Vec::new();
            if w["stop"].is_object() {
                let reason = stop::display(&w["stop"]);
                if !reason.is_empty() {
                    tags.push(format!("原因={reason}"));
                }
            }
            if let Some(to) = w["handedTo"].as_str().filter(|x| !x.is_empty()) {
                tags.push(format!("已交给 {to}"));
            }
            if let Some(from) = w["takenFrom"].as_str().filter(|x| !x.is_empty()) {
                tags.push(format!("接手自 {from}"));
            }
            let extra = if tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", tags.join(" · "))
            };
            let follow = v["status"] == "active"
                && w["status"] == "reported"
                && w["phase"].is_null()
                && w["sessionKey"].is_string()
                && w["replaced"] != true
                && w["unused"] != true;
            let extra = if follow {
                if extra.is_empty() {
                    "（相关任务可用 `nex send` 跟进）".to_owned()
                } else {
                    format!("{extra}（相关任务可用 `nex send` 跟进）")
                }
            } else {
                extra
            };
            lines.push(format!(
                "- {} ({}) {} 状态={}{} {}",
                s(w, "name"),
                s(w, "engine"),
                s(w, "title"),
                s(w, "status"),
                extra,
                s(w, "summary")
            ));
            if w["phase"] == "needs_decision" {
                let g = self.team_gate(s(w, "id")).await?;
                if g["implementer"] == w["id"] {
                    lines.push(format!(
                        "运行 nex decide {} accept|extend|cancel --assignment {}。",
                        s(w, "name"),
                        s(&g, "decision_id")
                    ))
                }
            }
        }
        let holds = rows!(
            self,
            "SELECT to_jsonb(a)||jsonb_build_object('name',w.name) FROM app.cli_team_approvals a JOIN app.cli_team_workers w ON (w.wid,w.id)=(a.wid,a.worker_id) WHERE a.wid=app.current_wid() AND a.run_id=$1 AND a.state='held' AND a.due_at>$2 ORDER BY a.updated_at,a.request_id LIMIT 100",
            s(&r, "id"),
            c.now
        );
        if !holds.is_empty() {
            lines.push("待你审批的工人权限请求：".into());
            for hold in holds {
                if let Some(session) = c.facts.sessions.get(s(&hold, "session_key"))
                    && let Some(req) = std::iter::once(&session["pendingRequest"])
                        .chain(session["requests"].as_array().into_iter().flatten())
                        .find(|p| p["id"] == hold["request_id"])
                {
                    lines.push(format!(
                        "- {} · {} · {} · {}",
                        s(req, "id"),
                        s(&hold, "name"),
                        s(req, "tool"),
                        field(req, &["summary"], 80)
                    ))
                }
            }
            lines.push("使用 `nex approve <请求ID> [--deny|--escalate] [--reason <原因>]` 处理（高危请 `--escalate` 转交用户）。".into())
        }
        if unread.as_i64().unwrap_or_default() > 0 {
            lines.push(format!("未读消息：{unread} 条，运行 `nex inbox` 读取。"))
        } else if v["workers"]
            .as_array()
            .is_some_and(|ws| ws.iter().any(|w| w["phase"] == "needs_decision"))
        {
            lines.push("请先裁决待处理的审查。".into())
        } else if matches!(s(&v, "status"), "active" | "paused") {
            lines.push(if c.call.native{"下一步：若还有活跃工人，结束本轮（启用钩子时下轮自动附带汇报，否则请运行 `nex inbox` 查看）；全部结算且无需跟进后运行 `nex done --file <摘要>`。"}else{"下一步：若还有活跃工人，结束本轮等待回报；全部结算且无需跟进后运行 `nex done --file <摘要>`。"}.into())
        }
        Ok(success(lines.join("\n"), json!({"run":v,"unread":unread})))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn account_preflight_matches_legacy_errors_and_first_authorized_alias() {
        for sample in legacy_cases()["accounts"].as_array().unwrap() {
            let result = match account(&sample["device"], "pi", s(sample, "name")) {
                Ok(id) => json!({"ok":true,"id":id}),
                Err(error) => json!({"ok":false,"error":error}),
            };
            assert_eq!(result, sample["expected"]);
        }
    }
    #[test]
    fn account_id_precedes_name() {
        let d = json!({"accountApi":true,"accounts":[{"engine":"pi","id":"private","team":false},{"engine":"pi","name":"private","team":true,"id":"public"}]});
        assert!(account(&d, "pi", "private").is_err());
        assert_eq!(
            account(&d, "pi", "public").unwrap().as_deref(),
            Some("public")
        );
    }
    #[test]
    fn unknown_is_not_running() {
        assert_eq!(
            projected(
                &json!({"dispatch":"unknown","status":"starting"}),
                &V::Null,
                true
            ),
            "waiting"
        );
    }
    #[test]
    fn finished_run_preserves_reported_status_after_seat_retirement() {
        let reported = json!({"status":"stopped","dispatch":"reported","task_status":"succeeded"});
        // Active run keeps seat-released worker as "stopped" so follow-up/stop controls stay accurate.
        assert_eq!(projected(&reported, &V::Null, true), "stopped");
        // Finished/closed run keeps completed workers as "reported" instead of misleading "stopped".
        assert_eq!(projected(&reported, &V::Null, false), "reported");

        let accepted_review = json!({"status":"stopped","dispatch":"reported","task_status":"succeeded","phase":"accepted"});
        assert_eq!(projected(&accepted_review, &V::Null, false), "reported");

        // Workers actually cancelled, stopped mid-flight, or failed remain stopped/failed.
        let aborted = json!({"status":"stopped","dispatch":"stopped","task_status":"cancelled"});
        assert_eq!(projected(&aborted, &V::Null, false), "stopped");

        let cancelled_review = json!({"status":"stopped","dispatch":"reported","task_status":"succeeded","phase":"cancelled"});
        assert_eq!(projected(&cancelled_review, &V::Null, false), "stopped");

        let failed_report =
            json!({"status":"stopped","dispatch":"reported","task_status":"failed"});
        assert_eq!(projected(&failed_report, &V::Null, false), "stopped");
    }
}
