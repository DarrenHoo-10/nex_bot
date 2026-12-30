use super::*;
fn findings(a: &V) -> Vec<V> {
    a["findings"].as_array().into_iter().flatten().take(100).filter_map(|v|{
 let file=field(v,&["file"],500);let issue=field(v,&["issue"],2000);
 if file.is_empty()||issue.is_empty(){return None}
 let severity=field(v,&["severity"],32).to_lowercase();
 Some(compact(json!({"file":file,"issue":issue,"line":v["line"].as_u64().filter(|n|*n>0),"severity":if severity.is_empty(){"medium"}else{&severity}})))
 }).collect()
}
fn verdict(a: &V, parsed: &[V]) -> bool {
    match s(a, "verdict") {
        "pass" => a
            .get("findings")
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)),
        "fail" if !parsed.is_empty() => a["findings"].as_array().is_some_and(|items| {
            items.len() == parsed.len()
                && items.iter().zip(parsed).all(|(item, f)| {
                    item.get("line")
                        .is_none_or(|l| l.is_u64() && *l == f["line"])
                        && item.get("severity").is_none_or(|v| {
                            matches!(
                                v.as_str().unwrap_or_default().to_lowercase().as_str(),
                                "p0" | "p1" | "p2" | "p3" | "critical" | "high" | "medium" | "low"
                            )
                        })
                })
        }),
        _ => false,
    }
}
impl PgWrite {
    pub(super) async fn team_report(&mut self, c: &Command<'_>) -> Result<V> {
        let a = c.args();
        let run = c.run_id();
        let worker = s(&c.worker, "id");
        if !matches!(s(&c.run, "status"), "active" | "paused") {
            return Ok(fail("当前协作已结束，无需再汇报"));
        }
        let outcome = field(a, &["outcome"], 32).to_lowercase();
        if !matches!(outcome.as_str(), "succeeded" | "failed") {
            return Ok(fail(
                "缺少或无效的 `--outcome`（必须为 `succeeded` 或 `failed`）",
            ));
        }
        let text = field(a, &["body", "text", "brief", "summary"], 64000);
        if text.is_empty() {
            return Ok(fail(
                "缺少汇报内容，请使用 `--file <路径>`、`--brief` 或 `--text`",
            ));
        }
        let task = self.team_task(worker).await?;
        let gate = self.team_gate(worker).await?;
        let assign = s(&task, "assignment_id").trim();
        let task_id = s(&task, "id");
        if assign.is_empty() {
            return Ok(fail("没有找到待汇报的指派"));
        }
        let launch_json = parse(&task, "launch_json");
        let handoff_count = launch_json["a2a"]["handoffCount"].as_i64().unwrap_or(0);
        let has_superseded = launch_json["a2a"]["supersededAssignments"]
            .as_array()
            .is_some_and(|items| !items.is_empty());
        let req_assign = a.get("assignmentId").and_then(V::as_str).map(str::trim);
        let assign_superseded = req_assign.is_some_and(|id| {
            launch_json["a2a"]["supersededAssignments"]
                .as_array()
                .is_some_and(|items| items.iter().any(|v| v.as_str().map(str::trim) == Some(id)))
        });
        if (!gate.is_null()
            || task["rounds"].as_i64().unwrap_or(1) > 1
            || handoff_count > 0
            || has_superseded
            || a.get("assignmentId").is_some())
            && (assign_superseded || req_assign != Some(assign))
            || a.get("round").is_some_and(|n| *n != gate["round"])
        {
            return Ok(fail(
                "指派编号缺失或已过期，请核对 nex task，禁止用新编号补交旧报告",
            ));
        }
        if task["assignment_status"] == "reported" {
            let encrypted_result = task["result"]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned);
            let fallback_review_result = if encrypted_result.is_none() && !gate.is_null() {
                one!(
                    self,
                    "SELECT to_jsonb(review_result) FROM app.cli_team_dispatches WHERE wid=app.current_wid() AND id=$1",
                    assign
                )
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
            } else {
                None
            };
            let prior = if let Some(enc) = encrypted_result.or(fallback_review_result) {
                Some(c.cipher.decrypt_json::<V>(&enc)?)
            } else {
                None
            };
            let prior_outcome = prior
                .as_ref()
                .and_then(|v| v["outcome"].as_str())
                .map(|v| v.trim().to_lowercase())
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    matches!(s(&task, "status"), "succeeded" | "failed")
                        .then(|| s(&task, "status").to_owned())
                });
            let prior_verdict = prior
                .as_ref()
                .and_then(|v| v["verdict"].as_str())
                .map(|v| v.trim().to_lowercase())
                .filter(|v| !v.is_empty());
            let req_verdict = a.get("verdict").filter(|v| !v.is_null()).map(|v| {
                v.as_str()
                    .map(|raw| raw.trim().to_lowercase())
                    .filter(|raw| !raw.is_empty())
                    .unwrap_or_else(|| "__invalid__".into())
            });
            let same_outcome = prior_outcome.as_deref().is_none_or(|po| po == outcome);
            let same_verdict = if prior.is_some() {
                req_verdict == prior_verdict
            } else {
                true
            };
            if same_outcome && same_verdict {
                return Ok(success(
                    "本次指派已经汇报过，无需重复提交。请停下等待主会话安排。",
                    json!({"runId":run,"taskId":task_id,"idempotent":true}),
                ));
            }
            return Ok(json!({
                "ok": false,
                "error": "该指派已提交过不同结论的汇报，不能以新结果覆盖已结算记录",
                "data": { "code": "idempotency_conflict" },
            }));
        }
        if !matches!(s(&task, "assignment_status"), "running" | "starting") {
            return Ok(fail(format!(
                "当前指派状态为 {}，无法提交汇报",
                s(&task, "assignment_status")
            )));
        }
        let found = findings(a);
        let reviewer = gate["reviewer"] == worker;
        let ok = outcome == "succeeded";
        if !gate.is_null() {
            if reviewer && ok {
                if !c.facts.synced {
                    return Ok(retry("当前电脑的会话尚未同步，请稍后重试"));
                }
                let author = one!(
                    self,
                    "SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid() AND id=$1",
                    s(&gate, "implementer")
                );
                let idle = c
                    .facts
                    .sessions
                    .get(s(&author, "session_key"))
                    .is_some_and(|v| v["state"] == "idle" && v["online"] == true);
                if !c.facts.active
                    || author["cwd"] != c.facts.cwd
                    || !idle && gate["implementer_inputs"] == 0
                {
                    return Ok(fail(
                        "无法确认审查目录或实现者仍在工作，请核对设备和会话后再审查",
                    ));
                }
            }
            let phase = gate["pending_phase"]
                .as_str()
                .unwrap_or_else(|| s(&gate, "phase"));
            if !gate["action"].is_null()
                || if reviewer {
                    phase != "reviewing"
                } else {
                    !matches!(phase, "implementing" | "fixing")
                }
            {
                return Ok(fail("当前阶段不接受该指派的报告"));
            }
            if reviewer && ok && !verdict(a, &found) {
                return Ok(fail(
                    "审查必须明确 --verdict pass 或 fail。pass 不得附问题，fail 必须提供有效的 --findings 数组（file、issue、可选 line 和 severity）。",
                ));
            }
            if (!reviewer || !ok) && a.get("verdict").is_some() {
                return Ok(fail("仅完成审查后可给出 --verdict"));
            }
            let queued = one!(
                self,
                "SELECT to_jsonb(true) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND sender='lead' AND type='message' AND status IN ('pending','queued') AND read_at IS NULL AND coalesce(delivery_request_id,'') NOT LIKE 'team-steer:%' AND coalesce(hold_reason,'') NOT IN ('denied','cancelled','withdrawn') AND coalesce(payload_json::jsonb->>'deliveryMode','')<>'steer' LIMIT 1",
                run,
                format!("worker:{worker}")
            );
            if ok && c.run["status"] == "active" && !c.facts.automation_paused && queued == true {
                return Ok(retry(
                    "主会话还有排队的补充消息，请先用 nex inbox 读取并处理，再提交汇报。",
                ));
            }
        }
        let lead_mail = gate.is_null()
            || !ok
            || !gate["pending_phase"].is_null()
            || reviewer
                && (a["verdict"] == "pass" && gate["implementer_inputs"] == 0
                    || a["verdict"] == "fail"
                        && gate["round"].as_i64() >= gate["max_rounds"].as_i64());
        if let Some(error) = self.team_mail_budget(c, lead_mail).await? {
            return Ok(error);
        }
        let review = reviewer
            || !found.is_empty()
            || ["role", "title"].iter().any(|key| {
                let v = s(&c.worker, key);
                v.contains('审') || v.to_lowercase().contains("review")
            });
        let (brief, counts) = summary::report(
            &text,
            &field(a, &["brief", "summary"], 2000),
            &found,
            review,
            !ok,
        );
        let (blocker, needs) = summary::blockers(
            &text,
            &field(a, &["blocker", "reason"], 600),
            &field(a, &["needsHelp", "needs"], 600),
        );
        let files = strings(&a["files"], 100);
        let mut result = compact(
            json!({"outcome":outcome,"brief":brief,"summary":brief,"findingCounts":counts,"body":text,"files":files,"findings":found,"verdict":reviewer.then_some(&a["verdict"]),"callRequestId":c.request}),
        );
        exec!(
            self,
            "UPDATE app.cli_team_tasks SET status=$2,result=$3,updated_at=$4 WHERE wid=app.current_wid() AND id=$1",
            task_id,
            &outcome,
            c.cipher.encrypt_json(&result)?,
            c.now
        );
        exec!(
            self,
            "UPDATE app.cli_team_workers SET updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
            worker,
            c.now
        );
        let review_result = if gate.is_null() {
            None
        } else {
            result["phase"] = gate["phase"].clone();
            result["round"] = gate["round"].clone();
            result["version"] = gate["version_json"].clone();
            Some(c.cipher.encrypt_json(&result)?)
        };
        if exec!(
            self,
            "UPDATE app.cli_team_dispatches SET status='reported',updated_at=$2,settled_at=$2,review_result=$3 WHERE wid=app.current_wid() AND id=$1 AND status IN ('running','starting')",
            assign,
            c.now,
            review_result
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        let mut notify = true;
        let mut decision_mail = None;
        if !gate.is_null() {
            exec!(
                self,
                "UPDATE app.cli_team_mail SET read_at=coalesce(read_at,$3),status=CASE WHEN delivery_request_id LIKE 'team-steer:%' AND (status='queued' OR hold_reason='uncertain') THEN status ELSE 'read' END WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND status IN ('pending','queued','held')",
                run,
                format!("worker:{worker}"),
                c.now
            );
            let pending = !gate["pending_phase"].is_null() && ok && !reviewer;
            let (phase, action) = if pending {
                ("needs_decision", None)
            } else if !ok {
                if reviewer {
                    ("needs_decision", None)
                } else {
                    ("failed", None)
                }
            } else if !reviewer {
                ("reviewing", Some("review"))
            } else if a["verdict"] == "fail" {
                if gate["round"].as_i64() >= gate["max_rounds"].as_i64() {
                    ("needs_decision", None)
                } else {
                    ("fixing", Some("fix"))
                }
            } else if gate["implementer_inputs"] != 0 {
                ("reviewing", Some("recheck"))
            } else {
                ("accepted", None)
            };
            let decide = phase == "needs_decision";
            notify = matches!(phase, "failed" | "accepted");
            if phase == "failed" {
                self.team_end_review(c.cipher, &gate, true, c.now).await?;
            } else {
                if pending {
                    self.team_close_decision(&gate, c.now, false).await?;
                }
                let decision_id = decide.then(|| if pending { id() } else { assign.to_owned() });
                exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET phase=$2,action=$3,round=round+$4,decision_id=$5,decision_kind=$6,decision_reason=$7,pending_phase=NULL,decision_version_json=NULL,stalled_at=NULL,updated_at=$8 WHERE wid=app.current_wid() AND implementer=$1",
                    s(&gate, "implementer"),
                    phase,
                    action,
                    i64::from(ok && !reviewer),
                    decision_id,
                    decide.then_some(if ok && !pending { "fail" } else { "error" }),
                    if pending {
                        gate["decision_reason"].as_str().map(str::to_owned)
                    } else if decide {
                        Some(c.cipher.encrypt(&brief)?)
                    } else {
                        None
                    },
                    c.now
                );
            }
            if decide {
                let fresh = self.team_gate(worker).await?;
                decision_mail = Some(self.team_decision_notice(c.cipher, &fresh, c.now).await?);
            }
        }
        let mut data = compact(
            json!({"runId":run,"taskId":task_id,"assignmentId":(!gate.is_null()).then_some(assign),"outcome":outcome}),
        );
        if let Some(mid) = decision_mail {
            data["mailId"] = mid.into()
        }
        if notify {
            let mid=self.team_mail(c.cipher,run,json!({"sender":format!("worker:{worker}"),"recipient":"lead","type":"report","subject":task["title"],"body":text,"payload":compact(json!({"assignmentId":assign,"outcome":outcome,"workerId":worker,"workerName":c.worker["name"],"sourceSessionKey":c.key,"actorEngine":c.worker["engine"],"taskTitle":task["title"],"cardKind":if review{"review"}else{"report"},"role":c.worker["role"],"actorLabel":c.worker["name"],"brief":brief,"findingCounts":counts,"blocker":(!blocker.is_empty()).then_some(blocker),"needsHelp":(!needs.is_empty()).then_some(needs),"findings":found,"files":files,"callRequestId":c.request}))}),c.now).await?;
            data["mailId"] = mid.into()
        }
        Ok(success(
            format!("汇报已提交（{outcome}）。请停止并等待主会话后续安排，不要轮询。"),
            data,
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_reviewer_verdict() {
        for (a, valid) in [
            (json!({"verdict":"pass"}), true),
            (json!({"verdict":"pass","findings":[{}]}), false),
            (json!({"verdict":"fail","findings":[]}), false),
            (
                json!({"verdict":"fail","findings":[{"file":"a","issue":"b","severity":"P1","line":5}]}),
                true,
            ),
            (
                json!({"verdict":"fail","findings":[{"file":"a","issue":"b","line":-1}]}),
                false,
            ),
        ] {
            assert_eq!(verdict(&a, &findings(&a)), valid)
        }
    }
}
