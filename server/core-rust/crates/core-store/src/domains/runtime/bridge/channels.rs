//! D19 mutations share the workflow transaction with the connector, session
//! projection, D07 inbox and D21 publication. No calls to the edge here.
use super::*;
use core_domain::domains::{
    approvals::{self, Decision, Via},
    feishu::{self, Connector, Hooks},
};
use core_wire::domains::feishu::{Approval, Report};

impl<M: Send> ToolPolicy<PgTx<M>> for Workspace {
    fn policy<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        op: &'a Operation,
        _remember: bool,
    ) -> Pending<'a, Policy> {
        Box::pin(async move {
            type Row = (String, String, Option<String>, i64);
            let row: Option<Row> = get!(
                tx,
                "SELECT c.target_kind,c.target_id,c.authorization_snapshot_json,p.version
                 FROM app.tool_calls c
                 JOIN app.bot_policies p ON (p.wid,p.bot_id)=(c.wid,c.bot_id)
                 WHERE c.wid=app.current_wid() AND c.id=$1",
                &op.call_id
            );
            let (target_kind, target_id, raw_snapshot, bot_version) =
                row.ok_or(CoreError::NotFound)?;
            let snapshot: Value = raw_snapshot
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(Value::Null);
            let local_snapshot = snapshot["localPolicyVersion"].as_i64();
            let mismatch = snapshot["secretOriginMismatch"] == true;
            let remember_disabled = snapshot["rememberDisabled"] == true;
            let (local_active, resource_version) =
                if target_kind == "device" && !op.action.starts_with("cli.") {
                    let local: Option<(i64, String)> = get!(
                        tx,
                        "SELECT policy_version,status FROM app.device_local_grants
                         WHERE wid=app.current_wid() AND device_id=$1 AND local_grant_id='shared'",
                        &target_id
                    );
                    let active = local.filter(|(_, s)| s == "active").map(|(v, _)| v);
                    (active, active.unwrap_or(1))
                } else if op.action == "connector.call" {
                    let version: Option<(i64,)> = get!(
                        tx,
                        "SELECT version FROM app.personal_connectors
                         WHERE wid=app.current_wid() AND id=$1",
                        &target_id
                    );
                    (None, version.map_or(1, |(v,)| v))
                } else {
                    (None, 1)
                };
            Ok(Policy {
                bot_version,
                resource_version,
                local_active,
                local_snapshot,
                remember_disabled,
                mismatch,
                phone_allowed: false,
            })
        })
    }

    fn secret<'a>(&'a self, _: &'a mut PgTx<M>, op: &'a Operation) -> Pending<'a, Option<Value>> {
        Box::pin(async move {
            let args = Value::Object(op.args.clone()).to_string();
            if approvals::app_only(&op.action, &args, false) {
                return Err(workspace::dependency("D16 tool secrets"));
            }
            Ok(None)
        })
    }
}

impl Workspace {
    pub async fn channel_profile(&self, tx: &mut PgRead, bot: &str) -> Result<String> {
        let (name, _, external) = self.profile_row(tx, bot).await?;
        if external {
            return Err(CoreError::Forbidden);
        }
        Ok(name)
    }
    async fn check_receiver(&self, tx: &mut PgWrite, bot: &str) -> Result<()> {
        let current: Option<(String,)> = get!(tx,"SELECT b.id FROM app.bots b WHERE b.wid=app.current_wid() AND b.id=$1
            AND b.workspace_id='personal' AND b.owner_user_id='local-owner' AND b.status='active'
            AND NOT EXISTS (SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id)) FOR UPDATE", bot);
        current.map(|_| ()).ok_or(CoreError::Forbidden)
    }
}

impl Hooks<PgWrite, PgRead> for Workspace {
    fn check_connector<'a>(
        &'a self,
        tx: &'a mut PgRead,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let valid:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.personal_connectors WHERE wid=app.current_wid() AND id=$1
                AND kind='feishu' AND workspace_id='personal' AND owner_user_id='local-owner' AND version=$2)",id,version);
            if valid {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            }
        })
    }
    fn connector<'a>(&'a self, tx: &'a mut PgWrite, change: Connector<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let rows = match change {
                Connector::ValidateBot(bot)=>return self.check_receiver(tx,bot).await,
                Connector::Create{id,brand,bot}=>{
                    self.check_receiver(tx,bot).await?;
                    let url=match brand {"lark"=>"https://open.larksuite.com","feishu"=>"https://open.feishu.cn",_=>return Err(CoreError::Invalid)};
                    exec!(tx,"INSERT INTO app.personal_connectors(wid,id,kind,name,url,transport,created_at)
                         VALUES(app.current_wid(),$1,'feishu','飞书',$2,'http',$3)",id,url,now())
                }
                Connector::Receiver{id,version,bot}=>{
                    self.check_receiver(tx,bot).await?;
                    exec!(tx,"UPDATE app.personal_connectors SET version=version+1 WHERE wid=app.current_wid()
                        AND id=$1 AND version=$2 AND kind='feishu' AND workspace_id='personal' AND owner_user_id='local-owner'",id,version)
                }
                Connector::Toggle{id,version,enabled}=>exec!(tx,"UPDATE app.personal_connectors SET version=version+1,enabled=$3
                     WHERE wid=app.current_wid() AND id=$1 AND version=$2 AND kind='feishu' AND workspace_id='personal' AND owner_user_id='local-owner'",id,version,i64::from(enabled)),
                Connector::Delete{id,version}=>exec!(tx,"DELETE FROM app.personal_connectors WHERE wid=app.current_wid()
                    AND id=$1 AND version=$2 AND kind='feishu' AND workspace_id='personal' AND owner_user_id='local-owner'",id,version),
            };
            if rows == 1 {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            }
        })
    }
    fn session<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        app: &'a str,
        chat: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async move {
            // Never borrow a browser login, a financial delegation or another
            // user's session for an inbound channel.
            if app.is_empty() || chat.is_empty() {
                return Err(CoreError::Forbidden);
            }
            let row:Option<(String,)>=get!(tx,"SELECT s.id FROM app.user_sessions s JOIN app.memberships m USING(wid,workspace_id,user_id)
                JOIN app.users u ON (u.wid,u.id)=(s.wid,s.user_id)
                WHERE s.wid=app.current_wid() AND s.workspace_id='personal' AND s.user_id='local-owner'
                  AND s.id='desktop-owner' AND s.protocol='local' AND s.expires_at>$1 AND s.revoked_at IS NULL
                  AND m.status='active' AND u.status='active' FOR SHARE OF s,m,u",now());
            row.map(|r| r.0).ok_or(CoreError::Unauthorized)
        })
    }
    fn pending<'a>(&'a self, tx: &'a mut PgWrite, limit: usize) -> Pending<'a, Vec<Approval>> {
        Box::pin(async move {
            type Row = (
                String,
                String,
                String,
                String,
                String,
                Option<String>,
                Option<String>,
            );
            let rows: Vec<Row> = rows!(
                tx,
                "SELECT a.id,a.argument_hash,c.task_id,c.tool_name,c.arguments_json,
                        c.authorization_snapshot_json,j.title
                 FROM app.approvals a
                 JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id)
                 JOIN app.tasks t ON (t.wid,t.id)=(c.wid,c.task_id)
                 LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id)=(t.wid,t.conversation_id)
                 WHERE a.wid=app.current_wid() AND a.workspace_id='personal' AND a.owner_user_id='local-owner'
                   AND a.status='pending' AND a.expires_at>$1
                   AND NOT EXISTS(SELECT FROM app.personal_feishu_outbound o
                     WHERE o.wid=a.wid AND o.source_key='approval:'||a.id)
                   AND NOT EXISTS(SELECT FROM app.approval_reviews r
                     WHERE r.wid=a.wid AND r.source='NexBot' AND r.request_id=a.id AND r.deadline>$1)
                 ORDER BY a.created_at,a.legacy_seq LIMIT $2",
                now(),
                limit.min(16) as i64
            );
            Ok(rows
                .into_iter()
                .map(|(id, digest, task, tool, args, raw_snapshot, job_title)| {
                    let snapshot = raw_snapshot
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok());
                    let blocked = snapshot.as_ref().is_none_or(|v| {
                        !v.is_object()
                            || v["secretOriginMismatch"] == true
                            || v["rememberDisabled"] == true
                    });
                    let app_only = approvals::app_only(&tool, &args, blocked)
                        || approvals::sensitive(&tool)
                        || approvals::sensitive(&args);
                    let label = if app_only {
                        "请在 NexBot 应用内审批".into()
                    } else {
                        let prefix = job_title
                            .as_deref()
                            .filter(|t| !t.is_empty())
                            .map(|t| format!("后台任务「{t}」\n"))
                            .unwrap_or_default();
                        let preview = feishu::clip(&args, 800);
                        format!("{prefix}请求批准：{tool}\n{preview}")
                    };
                    Approval {
                        id,
                        digest,
                        task,
                        label,
                        app_only,
                    }
                })
                .collect())
        })
    }
    fn decide<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        task: &'a str,
        action: &'a Value,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            match action["kind"].as_str() {
                Some("approval") => {
                    let id = action["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or(CoreError::Invalid)?;
                    let digest = action["hash"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or(CoreError::Invalid)?;
                    let allow = match action["decision"].as_str() {
                        Some("allow") => true,
                        Some("deny") => false,
                        _ => return Err(CoreError::Invalid),
                    };
                    let belongs: bool = val!(
                        tx,
                        "SELECT EXISTS(SELECT FROM app.approvals a
                         JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id)
                         WHERE a.wid=app.current_wid() AND a.id=$1 AND c.task_id=$2)",
                        id,
                        task
                    );
                    if !belongs {
                        return Ok(json!({"toast":{"type":"error","content":"审批已失效"}}));
                    }
                    let bridge = self.bridge();
                    match tx
                        .decide_approval(
                            &bridge,
                            &Decision {
                                id,
                                hash: digest,
                                allow,
                                remember: false,
                                discuss: false,
                                session: "desktop-owner",
                                via: Via::Channel,
                            },
                        )
                        .await
                    {
                        Ok(()) => Ok(json!({
                            "toast": {
                                "type": "success",
                                "content": if allow { "已同意" } else { "已拒绝" }
                            }
                        })),
                        Err(CoreError::Legacy { message, .. }) => Ok(json!({
                            "toast": {
                                "type": "error",
                                "content": message
                            }
                        })),
                        Err(CoreError::Forbidden) => Ok(json!({
                            "toast": {
                                "type": "error",
                                "content": "涉及密钥的审批请在 NexBot 应用内处理"
                            }
                        })),
                        Err(err) => Err(err),
                    }
                }
                Some("stop") => {
                    if action["taskId"].as_str() != Some(task) {
                        return Err(CoreError::Forbidden);
                    }
                    let bridge = self.bridge();
                    if !tx
                        .stop_todo_job(&bridge, task, "主人已在飞书停止后台任务")
                        .await?
                    {
                        super::cancel(tx, self, task, "主人已在飞书停止任务").await?;
                    }
                    Ok(json!({"toast":{"type":"success","content":"已停止"}}))
                }
                _ => Err(CoreError::Forbidden),
            }
        })
    }
    fn report_topic<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        r: &'a Report,
        bot: &'a str,
        audience: &'a str,
        body: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async move {
            if !matches!(audience, "private" | "public")
                || body.is_empty()
                || !r.views.iter().any(|v| v.verified && v.audience == audience)
            {
                return Err(CoreError::Forbidden);
            }
            tx.lock_workflow().await?;
            self.check_receiver(tx, bot).await?;
            let key = format!(
                "stock-report:{}",
                hash(&canonical(&json!([
                    r.instance_id,
                    audience,
                    r.report_id,
                    r.version,
                    bot
                ])))
            );
            let prior: Option<(Option<String>,)> = get!(
                tx,
                "SELECT conversation_id FROM app.message WHERE wid=app.current_wid() AND bot_id=$1 AND source_key=$2",
                bot,
                &key
            );
            if let Some((conv,)) = prior {
                let conv = conv.ok_or(CoreError::Conflict)?;
                let active:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.agent_topics t JOIN app.conversations c ON (t.wid,t.conversation_id)=(c.wid,c.id)
                    WHERE t.wid=app.current_wid() AND t.bot_id=$1 AND t.conversation_id=$2 AND t.audience=$3 AND c.status='open')",bot,&conv,audience);
                return if active {
                    Ok(conv)
                } else {
                    Err(CoreError::Conflict)
                };
            }
            let conv = tx.open_conversation(bot, "Stock 报告").await?;
            let context = canonical(
                &json!({"source":"nex_stock","reportId":r.report_id,"kind":r.kind,"version":r.version}),
            );
            exec!(tx,"INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                VALUES(app.current_wid(),$1,$2,$3,$4,$5)",&conv,bot,audience,context,now());
            tx.publish_chat(Publication {
                bot,
                role: "assistant",
                kind: "message",
                content: body,
                source: &key,
                task: None,
                conversation: Some(&conv),
                sender: None,
            })
            .await?;
            Ok(conv)
        })
    }
}
