use super::*;

fn truncate(text: &str, max: usize) -> String {
    if text.encode_utf16().count() <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut size = 0;
    for ch in text.chars() {
        size += ch.len_utf16();
        if size >= max {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}
fn digest(items: &[Value]) -> String {
    let mut lines = vec![];
    let mut tools = Vec::<(&str, usize)>::new();
    let flush = |tools: &mut Vec<(&str, usize)>, lines: &mut Vec<String>| {
        if !tools.is_empty() {
            let summary = tools
                .drain(..)
                .map(|(k, n)| {
                    if n == 1 {
                        k.to_owned()
                    } else {
                        format!("{k}×{n}")
                    }
                })
                .collect::<Vec<_>>()
                .join("、");
            lines.push(format!("工具：{summary}"));
        }
    };
    for item in items.iter().rev() {
        if item["kind"] == "tool" {
            if let Some(name) = item["name"].as_str() {
                if let Some((_, n)) = tools.iter_mut().find(|(k, _)| *k == name) {
                    *n += 1
                } else {
                    tools.push((name, 1))
                }
            }
            continue;
        }
        let who = match item["kind"].as_str() {
            Some("user") => "用户",
            Some("assistant") => "助手",
            _ => continue,
        };
        let Some(text) = item["text"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        flush(&mut tools, &mut lines);
        lines.push(format!("{who}：{}", truncate(text, 2000)));
    }
    flush(&mut tools, &mut lines);
    let mut out = String::new();
    for line in lines {
        if line.encode_utf16().count() + out.encode_utf16().count() + usize::from(!out.is_empty())
            > 12000
        {
            if out.is_empty() {
                out = truncate(&line, 12000)
            }
            break;
        }
        if !out.is_empty() {
            out.push('\n')
        }
        out.push_str(&line)
    }
    out
}
impl Hub {
    async fn history_for_switch(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        n: usize,
        call: &Call,
    ) -> Result<(Vec<Value>, bool)> {
        let (d, r) = split(key)?;
        let mut before = None;
        let mut items = vec![];
        for _ in 0..n {
            let mut args = json!({"ref":r,"limit":40});
            if let Some(b) = before.take() {
                args["before"] = b
            }
            let res = self.op(ctx, "handoff-history", d, "read", args, call).await;
            let page = match res {
                Ok(p) => p,
                Err(_) if !items.is_empty() => break,
                Err(e) => return Err(e),
            };
            let mut batch = page["items"].as_array().ok_or(CoreError::Invalid)?.clone();
            let id = batch.first().and_then(|i| i.get("id")).cloned();
            batch.append(&mut items);
            items = batch;
            if page["more"] != true {
                return Ok((items, true));
            }
            if id.is_none() {
                break;
            }
            before = id;
        }
        Ok((items, false))
    }
    pub(super) async fn transfer_context(
        &self,
        ctx: &WorkspaceContext,
        board: &Value,
        call: &Call,
    ) -> Result<String> {
        let key = string(board, "session_key")?;
        let (recent, mut start) = self.history_for_switch(ctx, key, 3, call).await?;
        let segments = self
            .0
            .store
            .read(ctx)
            .await?
            .cli_segments(string(board, "id")?)
            .await?;
        let mut initial = &recent;
        let old;
        if let Some(first) = segments
            .first()
            .and_then(|s| s["sessionKey"].as_str())
            .filter(|s| *s != key)
        {
            let (history, reached) = self
                .history_for_switch(ctx, first, 5, call)
                .await
                .unwrap_or_default();
            old = history;
            initial = &old;
            start = reached;
        }
        let mut sections = vec![];
        if start
            && let Some(first) = initial
                .iter()
                .filter(|i| i["kind"] == "user")
                .filter_map(|i| i["text"].as_str())
                .map(str::trim)
                .find(|s| !s.is_empty())
        {
            sections.push(format!("初始任务：{}", truncate(first, 1200)));
        }
        let text = digest(&recent);
        if !text.is_empty() {
            sections.push(format!("最近对话（最新在前）：\n{text}"))
        }
        if sections.is_empty() {
            return Ok(String::new());
        }
        let title = board["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(string(board, "cwd")?);
        sections.insert(
            0,
            format!(
                "[上下文交接] 以下为切换账号前同一会话「{}」的摘要，请基于此继续：",
                truncate(title, 120)
            ),
        );
        Ok(sections.join("\n\n"))
    }
    /// Internal D24 entry after account planning and team authorization.
    pub async fn apply_switch(
        &self,
        ctx: &WorkspaceContext,
        source: &str,
        mut plan: Value,
        call: &Call,
    ) -> Result<Value> {
        self.check(ctx)?;
        let key = string(&plan, "key")?.to_owned();
        let (d, r) = split(&key)?;
        let board = self
            .0
            .store
            .read(ctx)
            .await?
            .cli_resolve_board(&key)
            .await?
            .ok_or(CoreError::NotFound)?;
        if board["id"] != plan["id"]
            || board["version"] != plan["expectedVersion"]
            || board["session_key"] != key
        {
            return Err(CoreError::Conflict);
        }
        let mode = string(&plan, "mode")?.to_owned();
        let socket = self
            .links()?
            .get(d)
            .filter(|l| l.ready)
            .ok_or(err(CliErrorCode::Busy))?
            .socket;
        if mode == "handoff" {
            plan["handoffContext"] = json!(self.transfer_context(ctx, &board, call).await?)
        }
        let change = format!("switch:{source}");
        let _producer;
        if matches!(mode.as_str(), "native" | "handoff") || plan["provisional"] == key {
            let mut tx = self.write(ctx, call).await?;
            tx.cli_connected(d, socket).await?;
            _producer = self
                .guard_boards(
                    &mut tx,
                    &change,
                    &[json!({"id":plan["id"],"version":plan["expectedVersion"]})],
                    std::slice::from_ref(&change),
                )
                .await?;
            tx.commit().await?;
            let stopped = self
                .op_pinned(
                    ctx,
                    &change,
                    (d, Some(socket)),
                    "stop_session",
                    json!({"ref":r,"force":plan["force"]==true}),
                    call,
                )
                .await;
            if !matches!(&stopped,Ok(v) if v["stopped"]==true) {
                _producer.finish().await?;
                return Err(stopped.err().unwrap_or(err(CliErrorCode::Busy)));
            }
            plan["stoppedKey"] = json!(key);
        }
        let mut tx = self.write(ctx, call).await?;
        tx.cli_connected(d, socket).await?;
        tx.cli_release_boards(&change).await?;
        let v = tx.cli_switch(&plan, &self.0.cipher).await?;
        tx.commit().await?;
        self.forget_fresh_auto_context(&key);
        if let Some(stopped) = plan["stoppedKey"].as_str() {
            self.forget_fresh_auto_context(stopped);
        }
        self.overview_mark_workbench_dirty();
        self.sync_overview_best_effort(ctx).await;
        self.publish_board().await?;
        Ok(v)
    }
    pub(super) async fn resume_board(
        &self,
        ctx: &WorkspaceContext,
        source: &str,
        key: &str,
        mut args: Value,
        call: &Call,
    ) -> Result<Value> {
        let human = matches!(ctx.principal(), Principal::User(_));
        if args["permissions"] == "full" && !human {
            return Err(CoreError::Forbidden);
        }
        let mut tx = self.write(ctx, call).await?;
        let board = if let Some(board) = tx.cli_resolve_board(key).await? {
            board
        } else {
            let id = tx.cli_board_id(key).await?;
            tx.cli_resolve_board(&id)
                .await?
                .ok_or(CoreError::NotFound)?
        };
        let id = string(&board, "id")?;
        let current = string(&board, "session_key")?;
        if board["pending_handoff_json"].is_string() {
            tx.cli_launch_options(id, &args, &self.0.cipher).await?;
            tx.commit().await?;
            self.publish_board().await?;
            return Ok(json!({"key":current,"pendingHandoff":true}));
        }
        let (d, r) = split(current)?;
        let online = self.links()?.contains_key(d);
        let meta = if online {
            tx.cli_session_meta(current).await?
        } else {
            None
        };
        tx.commit().await?;
        args["ref"] = json!(r);
        if args["accountId"].is_null() && board["active_account_id"].is_string() {
            args["accountId"] = board["active_account_id"].clone()
        }
        self.awake(ctx, d, source, call).await?;
        // An awakened device may have just restored its directory.
        let meta = match meta {
            Some(meta) => meta,
            None => self
                .0
                .store
                .read(ctx)
                .await?
                .cli_session_meta(current)
                .await?
                .ok_or(CoreError::NotFound)?,
        };
        let (cap, action) = {
            let links = self.links()?;
            let link = links.get(d).ok_or(err(CliErrorCode::DeviceOffline))?;
            let live = link.sessions.get(current);
            let has_send_via = live.is_some_and(|s| !s["sendVia"].is_null());
            let writer_unknown = live.is_some_and(|s| s["writerUnknown"] == true);
            let takeover = launch::is_agy_desktop_takeover(
                human,
                &meta,
                has_send_via,
                writer_unknown,
                "continue",
            );
            (
                link.cap.clone(),
                if takeover {
                    launch::Inherit::DesktopTakeover
                } else {
                    launch::Inherit::Continue
                },
            )
        };
        launch::inherit_settings(&mut args, &meta, &cap, human, action)?;
        let account = args["accountId"].as_str().map(str::to_owned);
        let result = self.op(ctx, source, d, "continue", args, call).await?;
        let new = string(&result, "key")?;
        self.forget_fresh_auto_context(current);
        if current != new {
            self.forget_fresh_auto_context(new);
            let mut tx = self.write(ctx, call).await?;
            tx.cli_continue_board(
                id,
                board["version"].as_i64().ok_or(CoreError::Conflict)?,
                current,
                new,
                account.as_deref(),
                &self.0.cipher,
            )
            .await?;
            tx.commit().await?;
            self.overview_mark_workbench_dirty();
            self.sync_overview_best_effort(ctx).await;
            self.publish_board().await?;
        }
        let _ = self.touch_worktree_for_session(ctx, new, call).await;
        Ok(json!({"key":new}))
    }
}
