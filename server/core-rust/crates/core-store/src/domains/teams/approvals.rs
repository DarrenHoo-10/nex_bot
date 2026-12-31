//! Decide who may answer a D25 request before the first card is published.
//! A hold is never recreated on reconnect, even if the request id repeats.
use super::*;

pub(super) fn deadline(req: &V, now: i64) -> Option<i64> {
    let left = req["expiresAt"].as_i64()?.checked_sub(now)?;
    if left <= 20_000
        || req["kind"] != "permission"
        || s(req, "tool").starts_with("nexbot:")
        || req["sensitive"] == true
        || req["trust"] == true
    {
        return None;
    }
    now.checked_add((left - 15_000).clamp(15_000, 120_000))
}
pub(super) fn can_push(session: &V) -> bool {
    session["online"] == true
        && session["state"] != "stopped"
        && session["archived"] != true
        && session["hidden"] != true
        && session["pushable"] != false
        && (session["pushable"] == true
            || session["liveIn"] == "nexbot" && session["terminal"].is_string()
            || matches!(
                s(session, "sendVia"),
                "rpc" | "daemon" | "host" | "inbox" | "acp"
            ))
}
fn approval_text(req: &V, name: &str, held: bool) -> (String, String) {
    let tool = s(req, "tool");
    let id = s(req, "id");
    if !held {
        return if req["trust"] == true {
            (
                format!("{name} 停在目录信任确认上"),
                format!(
                    "工人 {name} 需要用户在 NexBot 里确认目录信任。确认后会自动继续，主会话结束本轮等待即可。"
                ),
            )
        } else {
            (
                format!("{name} 在等用户审批"),
                format!("工人 {name} 触发了审批请求（{tool}），已展示给用户处理。"),
            )
        };
    }
    let always = if req["always"] == true {
        "（可加 `--always` 允许本会话同类操作）"
    } else {
        ""
    };
    let detail = s(req, "detail");
    let extra = if detail.is_empty() {
        String::new()
    } else {
        format!(
            "\n详情：\n{}{}",
            detail.chars().take(1200).collect::<String>(),
            if detail.chars().count() > 1200 {
                "…"
            } else {
                ""
            }
        )
    };
    (
        format!("{name} 请求审批（{tool}）"),
        format!(
            "工人 {name} 触发了权限审批请求，已暂挂由你审核（未直接展示给用户）。\n请求 ID：{id}\n工具：{tool}\n摘要：{}{extra}\n请判断风险后执行：\n- 常规/低风险：`nex approve {id}`{always} 或拒绝 `nex approve {id} --deny --reason <原因>`\n- 高危/不可逆/不确定：`nex approve {id} --escalate --reason <原因>` 转交用户本人审批",
            s(req, "summary")
        ),
    )
}
impl<M> PgTx<M> {
    // The approval lane can lag behind a worker reassignment. Validate on
    // the workflow transaction, before inserting a device request or
    // issuing a notification. A reservation has no execution rights yet.
    pub(in crate::domains) async fn team_approval_matches(
        &mut self,
        key: &str,
        request: &V,
    ) -> Result<bool> {
        let owner=one!(self,"SELECT jsonb_build_object('state',p.state,'binding',w.binding_id,
            'run',r.status,'worker',w.status)
            FROM app.cli_team_worker_pool p
            LEFT JOIN app.cli_team_workers w ON (w.wid,w.id,w.session_key)=(p.wid,p.reserved_worker_id,p.session_key)
            LEFT JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
            WHERE p.wid=app.current_wid() AND p.session_key=$1",key);
        let binding = request.get("teamBindingId");
        Ok(match s(&owner, "state") {
            "reserved" => false,
            "bound" => {
                matches!(s(&owner, "run"), "active" | "paused")
                    && owner["worker"] == "active"
                    && owner["binding"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty() && binding.and_then(V::as_str) == Some(id))
            }
            _ => binding.is_none(),
        })
    }

    pub async fn team_approval_held(&mut self, key: &str, req: &str) -> Result<bool> {
        Ok(one!(
            self,
            "SELECT to_jsonb(true) FROM (SELECT state,due_at FROM app.cli_team_approvals WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 UNION ALL SELECT state,due_at FROM app.bot_cli_approvals WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2) a WHERE state IN ('held','deciding') AND due_at>floor(extract(epoch FROM clock_timestamp())*1000)::bigint LIMIT 1",
            key,
            req
        ) == true)
    }
}
impl PgWrite {
    /// Called in the transaction recording the original device request. D25
    /// suppresses the owner card only after commit and only for a true result.
    pub async fn team_request_created(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        key: &str,
        req: &V,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        let id = s(req, "id");
        if id.is_empty() || req.get("key").is_some_and(|k| k != key) {
            return Err(CoreError::Invalid);
        }
        let w=one!(self,"SELECT to_jsonb(w)||jsonb_build_object('lead',r.lead_key) FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
 WHERE w.wid=app.current_wid() AND w.session_key=$1 AND w.status='active' AND r.status='active' LIMIT 1",key);
        if w.is_null()
            || w["binding_id"].as_str() != req["teamBindingId"].as_str()
            || w["parked"] == true
        {
            return Ok(false);
        }
        let now = self.team_time().await?;
        let run = s(&w, "run_id");
        let worker = s(&w, "id");
        let name = s(&w, "name");
        let due = deadline(req, now).filter(|_| {
            facts.synced
                && !facts.automation_paused
                && facts.sessions.get(s(&w, "lead")).is_some_and(can_push)
        });
        let held = due.is_some();
        if exec!(self,"INSERT INTO app.cli_team_approvals(wid,session_key,request_id,worker_id,run_id,due_at,state,updated_at)
 VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING",key,id,worker,run,due,if held{"held"}else{"visible"},now)==0{return self.team_approval_held(key,id).await}
        let (subject, body) = approval_text(req, name, held);
        self.team_mail(cipher,run,json!({"sender":"nex","recipient":"lead","type":"notice","subject":subject,"body":body,
 "payload":compact(json!({"cardKind":"nudge","actorEngine":w["engine"],"sourceSessionKey":key,"workerName":name,"approvalRequestId":id,"approvalLeadHeld":held.then_some(true)}))}),now).await?;
        exec!(
            self,
            "UPDATE app.cli_team_reviews SET stalled_at=NULL WHERE wid=app.current_wid() AND $1 IN (implementer,reviewer)",
            worker
        );
        self.team_changed(now).await?;
        Ok(held)
    }
    async fn team_close_notice(&mut self, key: &str, req: &str, now: i64) -> Result<()> {
        exec!(
            self,
            "UPDATE app.cli_team_mail SET status='read',read_at=coalesce(read_at,$3),hold_reason='cancelled' WHERE wid=app.current_wid() AND recipient='lead' AND type='notice' AND status='pending' AND payload_json::jsonb->>'approvalRequestId'=$1 AND payload_json::jsonb->>'sourceSessionKey'=$2",
            req,
            key,
            now
        );
        Ok(())
    }
    pub async fn team_request_closed(&mut self, key: &str, req: &str) -> Result<()> {
        self.lock_workflow().await?;
        let now = self.team_time().await?;
        if exec!(
            self,
            "UPDATE app.bot_cli_approvals SET state='closed',updated_at=$3 WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND state<>'closed'",
            key,
            req,
            now
        ) > 0
        {
            self.team_changed(now).await?;
        }
        if exec!(
            self,
            "UPDATE app.cli_team_approvals SET state='closed',updated_at=$3 WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND state<>'closed'",
            key,
            req,
            now
        ) > 0
        {
            self.team_close_notice(key, req, now).await?;
            self.team_changed(now).await?
        }
        Ok(())
    }
    pub(super) async fn team_handoff(
        &mut self,
        cipher: &WorkspaceCipher,
        key: &str,
        req: &str,
        reason: &str,
        now: i64,
    ) -> Result<()> {
        let hold = one!(
            self,
            "UPDATE app.cli_team_approvals a SET state='visible',updated_at=$3 WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND state IN ('held','deciding') RETURNING to_jsonb(a)",
            key,
            req,
            now
        );
        if hold.is_null() {
            return self.team_bot_handoff(cipher, key, req, reason, now).await;
        }
        self.team_close_notice(key, req, now).await?;
        self.team_stage(cipher,json!({"op":"publish-requests","id":format!("release:{}:{req}",s(&hold,"worker_id")),"sessionKey":key,"requestId":req,"reason":reason}),now).await?;
        self.team_changed(now).await
    }
    pub(super) async fn team_release_run(
        &mut self,
        cipher: &WorkspaceCipher,
        run: &str,
        worker: Option<&str>,
        now: i64,
    ) -> Result<()> {
        for a in rows!(
            self,
            "SELECT to_jsonb(a) FROM app.cli_team_approvals a WHERE wid=app.current_wid() AND run_id=$1 AND ($2::text IS NULL OR worker_id=$2) AND state IN ('held','deciding') ORDER BY due_at LIMIT 100",
            run,
            worker
        ) {
            self.team_handoff(
                cipher,
                s(&a, "session_key"),
                s(&a, "request_id"),
                "协作已暂停或结束，待审批请求已转交用户",
                now,
            )
            .await?
        }
        Ok(())
    }
    pub(super) async fn team_approval_tick(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        now: i64,
    ) -> Result<bool> {
        let holds=rows!(self,"SELECT to_jsonb(a)||jsonb_build_object('lead',r.lead_key,'status',r.status) FROM app.cli_team_approvals a JOIN app.cli_team_runs r ON (a.wid,a.run_id)=(r.wid,r.id)
 WHERE a.wid=app.current_wid() AND a.state IN ('held','deciding') AND (a.due_at<=$1 OR a.next_check<=$1) ORDER BY least(a.next_check,a.due_at) LIMIT 32 FOR UPDATE OF a SKIP LOCKED",now);
        for a in &holds {
            if self.batch_full() {
                return Ok(true);
            }
            let key = s(a, "session_key");
            let id = s(a, "request_id");
            let reason = if a["due_at"].as_i64().unwrap_or_default() <= now {
                Some("主会话超时未处理，已自动转交用户")
            } else if facts.automation_paused
                || a["status"] != "active"
                || facts.synced && !facts.sessions.get(s(a, "lead")).is_some_and(can_push)
            {
                Some("主会话不可用，已转交用户")
            } else {
                None
            };
            if let Some(msg) = reason {
                self.team_handoff(cipher, key, id, msg, now).await?
            } else {
                exec!(
                    self,
                    "UPDATE app.cli_team_approvals SET next_check=$3 WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2",
                    key,
                    id,
                    now + 5000
                );
            }
        }
        Ok(holds.len() == 32)
    }
    pub(super) async fn team_claim_decision(
        &mut self,
        run: &str,
        key: &str,
        id: &str,
        now: i64,
    ) -> Result<bool> {
        Ok(exec!(
            self,
            "UPDATE app.cli_team_approvals SET state='deciding',updated_at=$4 WHERE wid=app.current_wid() AND run_id=$1 AND session_key=$2 AND request_id=$3 AND state='held' AND due_at>$4",
            run,
            key,
            id,
            now
        ) == 1)
    }
}

impl PgWrite {
    /// Worker holds take priority over bot delegation. The original device
    /// request and either kind of hold commit or roll back together.
    pub async fn team_route_request(
        &mut self,
        cipher: &WorkspaceCipher,
        bots: &dyn BotInputs<PgWrite>,
        facts: &Snapshot,
        key: &str,
        request: &V,
    ) -> Result<bool> {
        if self
            .team_request_created(cipher, facts, key, request)
            .await?
        {
            return Ok(true);
        }
        self.team_bot_request_created(bots, facts, key, request)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worker_and_bot_hold_windows_match_the_two_legacy_timers() {
        for row in legacy_cases()["holds"].as_array().unwrap() {
            let req = json!({"kind":"permission","tool":"ls","expiresAt":row["left"]});
            let hold = json!(deadline(&req, 0));
            assert_eq!(hold, row["bot"]);
            assert_eq!(hold, row["lead"]);
        }
    }
    #[test]
    fn ordinary_permissions_only_and_owner_buffer() {
        let now = 1234;
        assert_eq!(
            deadline(
                &json!({"kind":"permission","tool":"ls","trust":true,"expiresAt":now+60000}),
                now
            ),
            None
        );
        assert!(can_push(&json!({"online":true,"sendVia":"rpc"})));
        assert!(!can_push(
            &json!({"online":true,"sendVia":"rpc","pushable":false})
        ));
        for (left, expected) in [
            (20000, None),
            (20001, Some(15000)),
            (60000, Some(45000)),
            (600000, Some(120000)),
        ] {
            let mut req = json!({"kind":"permission","tool":"ls","expiresAt":now+left});
            assert_eq!(deadline(&req, now), expected.map(|v| now + v));
            req["tool"] = "nexbot:secret".into();
            assert_eq!(deadline(&req, now), None);
            req["kind"] = "question".into();
            assert_eq!(deadline(&req, now), None);
        }
    }
}
