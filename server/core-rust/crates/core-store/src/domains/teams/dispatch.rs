use super::*;
fn exact_device<'a>(facts: &'a Snapshot, id: &str) -> std::result::Result<&'a V, &'static str> {
    facts
        .devices
        .iter()
        .find(|d| {
            d["id"] == id
                && (d["online"] == true || d["status"] == "sleeping" && d["wakeable"] == true)
        })
        .ok_or("设备不在线")
}
pub(super) fn select<'a>(
    facts: &'a Snapshot,
    arg: Option<&V>,
) -> std::result::Result<&'a V, &'static str> {
    let Some(arg) = arg else {
        return facts
            .devices
            .iter()
            .find(|v| v["id"] == facts.device && v["online"] == true)
            .ok_or("电脑离线");
    };
    let value = arg.as_str().unwrap_or_default().trim();
    if value.is_empty() || value.encode_utf16().count() > 200 || value.chars().any(char::is_control)
    {
        return Err("请用 nex devices 查看设备名称或 ID");
    }
    let chosen = if let Some(device) = facts.devices.iter().find(|v| v["id"] == value) {
        device
    } else {
        let mut found = facts
            .devices
            .iter()
            .filter(|v| s(v, "name").trim().to_lowercase() == value.to_lowercase());
        let d = found
            .next()
            .ok_or("找不到目标设备，请用 nex devices 查看本账号的电脑")?;
        if found.next().is_some() {
            return Err("存在同名设备，请用 nex devices 查看并指定设备 ID");
        }
        d
    };
    if chosen["online"] != true && !(chosen["status"] == "sleeping" && chosen["wakeable"] == true) {
        return Err("目标电脑离线或未开启 NexAgent");
    }
    Ok(chosen)
}
pub(super) fn wake_reply(d: &V, already: bool) -> V {
    let tools = strings(&d["engines"], 4).join("、");
    let what = if already {
        "已在线，无需唤醒。可用工具"
    } else {
        "已唤醒上线 · 可用工具"
    };
    success(
        format!(
            "设备 {} ({}) {what}：{}",
            d["name"],
            s(d, "id"),
            if tools.is_empty() {
                "无可用工具"
            } else {
                &tools
            }
        ),
        compact(
            json!({"deviceId":d["id"],"name":d["name"],"platform":d["platform"],"status":"online","online":true,"alreadyOnline":already.then_some(true),"woke":(!already).then_some(true),"needsUpgrade":(!already&&d["needsUpgrade"]==true).then_some(true),"engines":d["engines"]}),
        ),
    )
}
pub(super) fn review_spec(a: &V) -> std::result::Result<Option<V>, &'static str> {
    if ["review", "reviewModel", "reviewEffort", "reviewRounds"]
        .iter()
        .all(|k| a.get(k).is_none())
    {
        return Ok(None);
    }
    let engine = s(a, "review");
    if !ENGINES.contains(&engine) {
        return Err("请用 --review 指定审查 Agent（claude、codex、agy）");
    }
    if a.get("reviewModel").is_some() && !valid_model(s(a, "reviewModel")) {
        return Err("--review-model 无效");
    }
    if a.get("reviewEffort").is_some() && !valid_effort(engine, s(a, "reviewEffort")) {
        return Err("--review-effort 无效");
    }
    let rounds = a
        .get("reviewRounds")
        .map_or(3, |v| v.as_i64().unwrap_or_default());
    if !(1..=5).contains(&rounds) {
        return Err("--review-rounds 须为 1–5 的整数");
    }
    Ok(Some(compact(
        json!({"engine":engine,"model":a["reviewModel"],"effort":a["reviewEffort"],"rounds":rounds}),
    )))
}
pub(super) fn review_target(cfg: &V, device: &V, spec: &mut V) -> std::result::Result<(), String> {
    let engine = s(spec, "engine");
    if !strings(&cfg["enabledEngines"], ENGINES.len())
        .iter()
        .any(|e| e == engine)
    {
        return Err(format!("{} 已在协作设置中停用", views::label(engine)));
    }
    if device["online"] == true
        && !strings(&device["engines"], ENGINES.len())
            .iter()
            .any(|e| e == engine)
    {
        return Err(format!("目标电脑未安装 {engine}"));
    }
    if spec["model"].is_string() {
        let model = models::resolve(&device["catalogs"][engine], engine, s(spec, "model"), false)
            .map_err(|_| "未找到唯一的审查模型，请用 nex models 核对 --review-model")?;
        spec["model"] = json!(model);
    }
    Ok(())
}
fn remote(platform: &str, cwd: &str) -> bool {
    let normalized = cwd.replace('\\', "/");
    let drive = normalized.as_bytes();
    !cwd.chars().any(char::is_control)
        && !normalized.split('/').any(|d| matches!(d, "." | ".."))
        && !normalized.contains("//")
        && (normalized.starts_with("~/")
            || if matches!(platform, "win32" | "windows") {
                drive.len() >= 3 && drive[0].is_ascii_alphabetic() && drive[1..3] == *b":/"
            } else {
                cwd.starts_with('/')
            })
}
pub(super) fn devices(c: &Command<'_>) -> Result<V> {
    let mut devices = Vec::new();
    let mut lines = Vec::new();
    for d in &c.facts.devices {
        if !matches!(s(d, "status"), "online" | "sleeping") {
            continue;
        }
        let current = d["id"] == c.device;
        let mut row = json!({"id":d["id"],"name":d["name"],"platform":d["platform"],"current":current,"online":d["online"],"status":d["status"],"engines":d["engines"]});
        for k in ["wakeable", "needsUpgrade"] {
            if d[k] == true {
                row[k] = true.into()
            }
        }
        let prefix = format!("{} ({}) · {}", d["name"], s(d, "id"), s(d, "platform"));
        let engines = strings(&d["engines"], 4).join("、");
        lines.push(if d["status"] == "sleeping" {
            if !d["wakeState"].is_null() {
                row["wakeState"] = d["wakeState"].clone()
            }
            let label = if d["wakeState"] == "waking" {
                "唤醒中"
            } else {
                "休眠（可唤醒）"
            };
            let cached = if engines.is_empty() {
                "唤醒后核对可用工具".into()
            } else {
                format!("上次可用：{engines}")
            };
            format!(
                "{prefix} · {label} · {cached} · 用 `nex wake` 或 `nex start --device` 按需唤醒"
            )
        } else {
            format!(
                "{prefix}{} · 在线 · {}",
                if current { " · 本机" } else { "" },
                if d["needsUpgrade"] == true {
                    "需升级"
                } else if engines.is_empty() {
                    "无可用工具"
                } else {
                    &engines
                }
            )
        });
        devices.push(row)
    }
    Ok(success(lines.join("\n"), json!({"devices":devices})))
}

impl PgWrite {
    pub(super) async fn team_devices(&mut self, c: &Command<'_>) -> Result<V> {
        if c.call.command == "wake" {
            if s(c.args(), "device").trim().is_empty() {
                return Ok(fail(
                    "用法: nex wake <设备名或ID>（先用 `nex devices` 查看休眠设备）",
                ));
            }
            let target = match select(c.facts, c.args().get("device")) {
                Ok(d) => d,
                Err(e) => return Ok(fail(e)),
            };
            if target["online"] == true {
                return Ok(wake_reply(target, true));
            }
            self.team_stage(c.cipher,json!({"op":"wake","id":id(),"deviceId":target["id"],"name":target["name"],"receipt":c.receipt()}),c.now).await?;
            return Ok(unknown(&c.request));
        }
        devices(c)
    }
    // A failed seat in an open review is still reserved. When reviving
    // exclude that worker so resuming it never consumes two seats.
    pub(super) async fn team_occupancy(
        &mut self,
        run: &str,
        except: Option<&str>,
    ) -> Result<(i64, i64)> {
        sqlx::query_as("SELECT count(*) FILTER(WHERE w.status NOT IN ('failed','stopped') OR EXISTS(
                SELECT FROM app.cli_team_reviews g WHERE (g.wid,g.run_id)=(w.wid,w.run_id)
                  AND w.id IN (g.implementer,g.reviewer) AND g.phase NOT IN ('accepted','failed','cancelled'))),
                count(*) FILTER(WHERE w.status='failed')
             FROM app.cli_team_workers w WHERE w.wid=app.current_wid() AND w.run_id=$1 AND w.id IS DISTINCT FROM $2")
            .bind(run).bind(except).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub(super) async fn team_reserve_worker(
        &mut self,
        run: &str,
        spec: &V,
        title: &str,
        now: i64,
    ) -> Result<(String, String)> {
        self.team_can_assign(run).await?;
        let engine = s(spec, "engine");
        let worker = id();
        let name:String=sqlx::query_scalar("SELECT $2::text||'-'||n FROM generate_series(1,100000) n WHERE NOT EXISTS(SELECT FROM app.cli_team_workers w WHERE w.wid=app.current_wid() AND w.run_id=$1 AND w.name=$2||'-'||n) LIMIT 1").bind(run).bind(engine).fetch_one(self.connection()).await.map_err(db_error)?;
        exec!(
            self,
            "INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,cwd,role,title,permissions,model,effort,status,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'starting',$12,$12)",
            &worker,
            run,
            &name,
            engine,
            s(spec, "deviceId"),
            s(spec, "cwd"),
            spec["role"].as_str(),
            title,
            match s(spec, "permissions") { "readonly" | "ask" | "plan" | "auto" | "default" => s(spec, "permissions"), _ => "full" },
            spec["model"].as_str(),
            spec["effort"].as_str(),
            now
        );
        Ok((worker, name))
    }
    pub(super) async fn team_start(&mut self, c: &Command<'_>) -> Result<V> {
        let cfg = self.team_settings().await?;
        if cfg["dispatchMode"] == "off" {
            return Ok(fail("协作派活已在设置中关闭"));
        }
        let a = c.args();
        let (reuse_mode, area) = match reuse::selection_args(a) {
            Ok(options) => options,
            Err(message) => return Ok(fail(message)),
        };
        let reuse_mode = match reuse::policy(&cfg, reuse_mode) {
            Some(mode) => mode,
            None => return Ok(fail("当前工作区未开启工人恢复，未派发任务")),
        };
        if reuse::explicit(reuse_mode) && s(a, "role").trim().is_empty() {
            return Ok(fail(
                "指定工人时须用 --role 填写与原工人相同的职责，可用 nex pool list 查看",
            ));
        }
        let engine = field(a, &["agent", "engine"], 32).to_lowercase();
        if !ENGINES.contains(&engine.as_str()) {
            return Ok(fail(format!(
                "不支持的 Agent：{}。可用：claude, codex, agy, pi",
                if engine.is_empty() { "(空)" } else { &engine }
            )));
        }
        let mut review = match review_spec(a) {
            Ok(r) => r,
            Err(e) => return Ok(fail(e)),
        };
        let title = field(a, &["title"], 200);
        let text = body(a);
        let inferred;
        let area = if area.is_none() {
            inferred = core_domain::domains::teams::reuse::infer_area(&title, &text);
            inferred.as_deref()
        } else {
            area
        };
        if title.is_empty() {
            return Ok(fail("缺少 `--title <任务标题>`"));
        }
        if text.is_empty() {
            return Ok(fail("缺少任务说明，请使用 `--file <路径>` 传入 UTF-8 文件"));
        }
        let mode = a["in"].as_str().filter(|s| !s.is_empty()).unwrap_or("here");
        let by_worker = !matches!(mode, "here" | "worktree");
        if by_worker && a.get("cwd").is_some() {
            return Ok(fail("`--cwd` 不能与 `--in <工人名>` 同时使用"));
        }
        let other = self.team_worker(c.run_id(), mode).await?;
        if by_worker && other.is_null() {
            return Ok(fail(format!("`--in {mode}` 指定的工人不存在")));
        }
        let selector = a
            .get("device")
            .or_else(|| by_worker.then_some(&other["device_id"]));
        let target = if c.retry.is_some() || by_worker && a.get("device").is_none() {
            exact_device(c.facts, selector.and_then(V::as_str).unwrap_or_default())
        } else {
            select(c.facts, selector)
        };
        let d = match target {
            Ok(d) => d,
            Err(e) => return Ok(fail(e)),
        };
        let device = s(d, "id");
        let account = match views::account(d, &engine, s(a, "account")) {
            Ok(v) => v,
            Err(e) => return Ok(fail(e)),
        };
        if c.retry.is_some()
            && a.get("accountId").is_some()
            && (account.is_none() || account.as_deref() != a["accountId"].as_str())
        {
            return Ok(fail("所选账号已移除或不再允许协作使用"));
        }
        if by_worker && other["device_id"] != device {
            return Ok(fail(format!(
                "--device 指定的设备与工人 {mode} 所在设备不一致"
            )));
        }
        let cwd = if by_worker {
            s(&other, "cwd")
        } else if device != c.device || a.get("cwd").is_some() {
            let path = s(a, "cwd");
            if path.trim().is_empty() {
                return Ok(fail(
                    "跨设备派发工人时，请用 --cwd 指定目标电脑上的项目目录",
                ));
            }
            if path.trim() != path || path.len() > 4096 || !remote(s(d, "platform"), path) {
                return Ok(fail(
                    "--cwd 须为目标电脑上的本地绝对路径或 ~/ 路径，不能含 . 或 .. 路径段",
                ));
            }
            path
        } else {
            &c.facts.cwd
        };
        if d["syncing"] == true {
            return Ok(retry("目标设备正在同步状态，请稍后重试"));
        }
        {
            let display = views::label(&engine);
            if !strings(&cfg["enabledEngines"], ENGINES.len()).contains(&engine) {
                return Ok(fail(format!("{display} 已在协作设置中停用")));
            }
            if d["online"] == true && !strings(&d["engines"], ENGINES.len()).contains(&engine) {
                return Ok(fail(format!("目标电脑未安装 {engine}")));
            }
        }
        let catalog = if let Some(account) = &account {
            &d["accountCatalogs"][account]
        } else {
            &d["catalogs"][&engine]
        };
        let model = match models::resolve(
            catalog,
            &engine,
            &field(a, &["model"], 200),
            c.retry.is_some(),
        ) {
            Ok(model) => model,
            Err(err) => return Ok(fail(err)),
        };
        if let Some(spec) = &mut review
            && let Err(reason) = review_target(&cfg, d, spec)
        {
            return Ok(fail(reason));
        }
        if !s(a, "effort").is_empty() && !valid_effort(&engine, s(a, "effort")) {
            return Ok(fail(format!("{engine} 不支持推理强度：{}", s(a, "effort"))));
        }
        if a.get("runId").is_some() && a["runId"] != c.run["id"] {
            return Ok(fail("协作已变更，请确认当前任务"));
        }
        let bot = one!(
            self,
            "SELECT to_jsonb(b.id) FROM app.bot_cli_dispatches b WHERE wid=app.current_wid() AND session_key=$1 AND status='running'",
            &c.key
        );
        if a.get("dispatchId").is_some() && a["dispatchId"] != bot {
            return Ok(fail("派活已变更，请确认当前任务"));
        }
        if c.run["status"] == "paused" {
            return Ok(fail("当前协作已暂停，等待用户恢复后才能继续派活"));
        }
        let mut limits = parse(&c.run, "limits_json");
        if c.run.is_null() {
            limits = cfg["limits"].clone();
            limits["maxWorkers"] = cfg["maxWorkers"].clone();
            if c.call.native {
                limits["leadPull"] = true.into()
            }
        }
        let max = limits["maxWorkers"].as_i64().unwrap_or(5).clamp(1, 20);
        let (occupied, failed) = self.team_occupancy(c.run_id(), None).await?;
        if let Some(err) = limit_error(max, occupied, review.is_some()) {
            if c.run.is_null() {
                return Ok(fail("自动审查需要两个工人名额（实现者和审查者各一个）"));
            }
            if exec!(
                self,
                "UPDATE app.cli_team_runs SET limit_hit=$2,updated_at=$3
                 WHERE wid=app.current_wid() AND id=$1 AND xmin::text=$4 AND status='active'",
                c.run_id(),
                &err,
                c.now,
                s(&c.run, "_version")
            ) != 1
            {
                return Err(CoreError::Conflict);
            }
            return Ok(fail(format!(
                "{err}。相关任务优先用 `nex send <工人>` 继续，或用 `nex park <工人>` 释放已交付且空闲的工人名额。"
            )));
        }
        if failed >= (limits["circuitBreakerFailures"].as_i64().unwrap_or(3) * 3).max(6) {
            return Ok(fail(format!(
                "本次协作启动失败次数过多（{failed} 次），请检查模型/权限配置或向用户说明。"
            )));
        }
        let after = strings(&a["after"], 20);
        let pending = match self.team_dependencies(c.run_id(), &after).await? {
            DepState::Ready => Vec::new(),
            DepState::Waiting(pending) => pending,
            DepState::Missing(dep) => {
                return Ok(fail(format!("`--after` 指定的工人 {dep} 不存在")));
            }
            DepState::Failed { dep, phase } => {
                return Ok(fail(format!(
                    "依赖的工人 {dep} 未能成功完成（状态：{phase}），无法作为 --after 依赖"
                )));
            }
        };
        if by_worker && pending.is_empty() && other["session_key"].is_null() {
            return Ok(fail(format!(
                "工人 {mode} 尚未启动完成，无法立即共用其目录；请加上 `--after {mode}` 或等待其启动完成"
            )));
        }
        self.team_can_use_key(&c.key).await?;
        if one!(self,"SELECT to_jsonb(true) FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id)
            WHERE w.wid=app.current_wid() AND w.session_key=$1 AND r.status IN ('active','paused') LIMIT 1",&c.key)==true {
            return Err(CoreError::Conflict);
        }
        // New assignments always get their own worker and dispatch IDs. We
        // resolve a saved worker only after dependency and placement checks.
        // An omitted account is resolved to a real default by the device.
        // Capture that choice when advertised so a later switch of the
        // default cannot silently move the source to another account.
        let account = account.or_else(|| reuse::default_account(d, &engine));
        let permissions = match s(a, "permissions") {
            "readonly" | "ask" | "plan" | "auto" | "default" => s(a, "permissions"),
            _ => "full",
        };
        let spec = compact(
            json!({"engine":engine,"deviceId":device,"cwd":cwd,"inTarget":mode,"permissions":permissions,"model":model,"effort":a["effort"],"role":a["role"],"accountId":account,"callRequestId":c.request,"goal":a["goal"],"brief":a["brief"],
                "reuse":reuse_mode,"area":area,"teamResumeV1":d["teamResumeV1"]==true}),
        );
        if reuse::explicit(reuse_mode) && pending.is_empty() {
            self.team_pool_prepare(&c.key, c.cipher, c.now).await?;
            let Some(candidate) = self.team_candidate(&c.key, &title, &spec, c.now).await? else {
                return Ok(fail(
                    "指定工人不可用或派工条件不匹配，未派发任务。请用 nex pool list 核对编号和角色，并确认工作目录与原任务一致",
                ));
            };
            if candidate.busy(c.facts) {
                return Ok(fail("指定工人的原会话忙碌或暂不可用，未派发任务"));
            }
            if !candidate.ready(c.facts, &spec) {
                return Ok(fail(
                    "当前设备或启动方式不支持恢复，未派发任务。请使用在线设备上的受管 Codex 和原工作目录",
                ));
            }
        }
        let run = if c.run.is_null() {
            let r = format!("team_{}", id());
            exec!(
                self,
                "INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,'active',$7,$7)",
                &r,
                &c.key,
                &c.device,
                run_name([s(a, "runTitle"), &title]),
                &c.facts.cwd,
                limits.to_string(),
                c.now
            );
            r
        } else {
            // Invalidate a stale count (including a two-seat review) before
            // allocating the next engine name or writing any worker rows.
            self.team_apply_run(&c.run, c.now, true).await?;
            c.run_id().to_owned()
        };
        let (worker, name) = self.team_reserve_worker(&run, &spec, &title, c.now).await?;
        let task = c.retry.clone().unwrap_or_else(id);
        exec!(
            self,
            "INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,role,title,spec,launch_json,after_json,status,rounds,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,1,$10,$10)",
            &task,
            &run,
            &worker,
            spec["role"].as_str(),
            &title,
            c.cipher.encrypt(&text)?,
            spec.to_string(),
            json!(after).to_string(),
            if pending.is_empty() {
                "ready"
            } else {
                "waiting"
            },
            c.now
        );
        if let Some(mut r) = review.clone() {
            r["cwd"] = cwd.into();
            r["deviceId"] = device.into();
            r["role"] = "审查".into();
            let (reviewer, _) = self
                .team_reserve_worker(&run, &r, &format!("审查 · {title}"), c.now)
                .await?;
            exec!(
                self,
                "INSERT INTO app.cli_team_reviews(wid,run_id,implementer,reviewer,max_rounds,phase,action,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,'baseline',$6)",
                &run,
                &worker,
                reviewer,
                r["rounds"].as_i64(),
                if pending.is_empty() {
                    "implementing"
                } else {
                    "waiting"
                },
                c.now
            );
        }
        let mut data = compact(
            json!({"runId":run,"taskId":task,"worker":name,"deviceId":device,"dispatchId":bot}),
        );
        if !pending.is_empty() {
            data["status"] = "waiting".into();
            data["after"] = json!(pending);
            return Ok(success(
                format!(
                    "{name} queued (waiting for {}). End your turn now; it will start automatically once dependencies succeed.",
                    pending.join(", ")
                ),
                data,
            ));
        }
        if c.facts.automation_paused {
            data["status"] = "queued".into();
            data["deferred"] = true.into();
            data["permissions"] = "full".into();
            return Ok(success(
                format!(
                    "{name} 已排队，设备重连或协作恢复后将自动启动。请结束本轮等待，不要重复派活。"
                ),
                data,
            ));
        }
        self.team_launch(c.cipher,c.facts,&worker,&task,json!({"first":c.run.is_null(),"review":review,"data":data,"receipt":c.receipt(),"name":d["name"],"wake":d["status"]=="sleeping","native":c.call.native}),c.now).await?;
        let mut res = unknown(&c.request);
        res["error"]=format!("启动 {name} 的结果待确认。设备重连后会自动核对；请运行 `nex status` 或 `nex inbox` 核对，不要重复派发。").into();
        data["status"] = "unknown".into();
        res["data"] = data;
        Ok(res)
    }
    pub(super) async fn team_launch(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        worker: &str,
        task: &str,
        mut op: V,
        now: i64,
    ) -> Result<()> {
        let record = one!(
            self,
            "UPDATE app.cli_team_tasks t SET status='running',updated_at=$3 FROM app.cli_team_workers w WHERE t.wid=app.current_wid() AND (w.wid,w.id,w.run_id)=(t.wid,t.worker_id,t.run_id) AND t.id=$1 AND w.id=$2 AND t.status IN ('waiting','ready') AND w.status='starting' RETURNING to_jsonb(t)||jsonb_build_object('name',w.name,'device',w.device_id,'cwd',w.cwd)",
            task,
            worker,
            now
        );
        if record.is_null() {
            return Err(CoreError::Conflict);
        }
        let dispatch = id();
        let start = id();
        let run = one!(
            self,
            "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1",
            s(&record, "run_id")
        );
        self.team_can_assign(s(&record, "run_id")).await?;
        let mut spec = parse(&record, "launch_json");
        let mode = s(&spec, "inTarget").to_owned();
        if mode == "worktree" && spec["worktree"].is_null() {
            let slug = s(&run, "title")
                .to_ascii_lowercase()
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            let slug = if slug.is_empty() {
                "work"
            } else {
                &slug[..slug.len().min(24)]
            };
            let suffix = s(&run, "id")
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>();
            spec["worktree"] = json!({"branch":format!("team/{slug}-{suffix}/{}",s(&record,"name")),"requestId":format!("team-{dispatch}")});
            exec!(
                self,
                "UPDATE app.cli_team_tasks SET launch_json=$2 WHERE wid=app.current_wid() AND id=$1",
                task,
                spec.to_string()
            );
        } else if !matches!(mode.as_str(), "worktree" | "here" | "") {
            let source = self.team_worker(s(&record, "run_id"), &mode).await?;
            if source["device_id"] != record["device"] || source["session_key"].is_null() {
                return Err(CoreError::Conflict);
            }
            spec["cwd"] = source["cwd"].clone();
        }
        let lead_ref = if run["device_id"] == record["device"] {
            s(&run, "lead_key").split_once(':').map(|v| v.1)
        } else {
            None
        };
        let meta = compact(
            json!({"runId":record["run_id"],"taskId":task,"dispatchId":op["data"]["dispatchId"],"workerName":record["name"],"role":record["role"],"title":record["title"],"leadRef":lead_ref}),
        );
        op["args"] = compact(
            json!({"engine":spec["engine"],"cwd":spec["cwd"],"permissions":spec["permissions"],"team":meta,"worktree":spec["worktree"],"model":spec["model"],"effort":spec["effort"],"accountId":spec["accountId"]}),
        );
        exec!(
            self,
            "INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,'starting',$5,$5)",
            &dispatch,
            task,
            worker,
            &start,
            now
        );
        op["op"] = "start".into();
        op["id"] = start.into();
        op["assignmentId"] = dispatch.into();
        op["workerId"] = worker.into();
        op["runId"] = record["run_id"].clone();
        op["taskId"] = task.into();
        op["deviceId"] = record["device"].clone();
        op["goal"] = spec["goal"].clone();
        op["brief"] = spec["brief"].clone();
        op["workerName"] = record["name"].clone();
        op["title"] = record["title"].clone();
        if op["wake"] == true {
            op["op"] = "wake-start".into()
        }
        // A final idle delta can arrive between starts or while a dependency
        // is pending. Materialize it before the conditional reservation.
        // Immediate explicit launches already did this during preflight.
        let selector = s(&spec, "reuse");
        if (selector == "auto" && !s(&spec, "role").trim().is_empty())
            || (reuse::explicit(selector) && op["receipt"].is_null())
        {
            self.team_pool_prepare(s(&run, "lead_key"), cipher, now)
                .await?;
        }
        if !self
            .team_prepare_reuse(facts, &run, &record, &spec, &mut op, now)
            .await?
        {
            // A deferred explicit selection can become unavailable while
            // waiting for a dependency. Fail this assignment, not the batch.
            self.team_settle_start(
                cipher,
                &op,
                &json!({"ok":false,"notExecuted":true,"error":reuse::UNAVAILABLE}),
                false,
                now,
            )
            .await?;
            return Ok(());
        }
        self.team_stage(cipher, op, now).await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_scope_and_sleep() {
        let facts = Snapshot {
            devices: vec![
                json!({"name":"air","id":"a","status":"sleeping","wakeable":true}),
                json!({"name":"air","id":"b","status":"offline"}),
            ],
            ..Default::default()
        };
        assert!(select(&facts, Some(&json!("air"))).is_err());
        assert!(select(&facts, Some(&json!("a"))).is_ok());
        assert!(select(&facts, Some(&json!("b"))).is_err());
        assert_eq!(exact_device(&facts, "air").unwrap_err(), "设备不在线");
        assert!(exact_device(&facts, "a").is_ok());
        assert!(!remote("win32", "C:\\x\\..\\bad"));
        assert!(remote("win32", "C:\\dev"));
    }
}
