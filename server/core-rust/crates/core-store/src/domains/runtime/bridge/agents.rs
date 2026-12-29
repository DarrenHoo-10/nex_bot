//! D06 is the only creator. Cap new grants to those of the recruiting bot
//! before committing the inbox, audit and D08 receipt.
use super::*;
use crate::domains::conversations::Publication;
use core_domain::domains::bots::{self, Access, Action};

impl Workspace {
    pub async fn recruit_peer(
        &self,
        tx: &mut PgWrite,
        creator: &str,
        data: &Value,
    ) -> Result<String> {
        tx.lock_workflow().await?;
        let (_, _, external) = self.profile_row(tx, creator).await?;
        if external {
            return Err(CoreError::Forbidden);
        }
        let tags = bots::expertise(data)?.unwrap_or_default();
        let id = tx.create_bot(&*self.bots, data, false).await?;
        let policy:(String,)=get!(tx,"SELECT policy_json FROM app.bot_policies WHERE wid=app.current_wid() AND bot_id=$1 AND workspace_id='personal' AND owner_user_id='local-owner'",creator).ok_or(CoreError::Forbidden)?;
        exec!(
            tx,
            "UPDATE app.bot_policies SET policy_json=$2 WHERE wid=app.current_wid() AND bot_id=$1",
            &id,
            policy.0
        );
        if let Some((mode, _)) = tx.approval_mode(creator).await? {
            tx.set_approval_mode(&id, &mode, 0).await?;
        }
        exec!(
            tx,
            "UPDATE app.bot_public_profiles SET expertise_json=$2 WHERE wid=app.current_wid() AND bot_id=$1",
            &id,
            json!(tags).to_string()
        );
        Ok(id)
    }
    pub async fn peer_tool(
        &self,
        tx: &mut PgWrite,
        c: &ToolContext<'_>,
        args: &Value,
    ) -> Result<Value> {
        let op = c.operation;
        let changing = op.action == "agent.update";
        let mut data = json!({});
        if let Some(v) = args.get("expertise") {
            data["expertise"] = v.clone()
        }
        let mut result = if changing {
            let id = args["botId"].as_str().ok_or(CoreError::Invalid)?;
            let (_, _, external) = self.profile_row(tx, id).await?;
            if external {
                return Err(CoreError::Forbidden);
            }
            let current = tx.lock_bot(id).await?;
            let instructions: String = val!(
                tx,
                "SELECT instructions FROM app.bots WHERE wid=app.current_wid() AND id=$1",
                id
            );
            if args
                .get("expectedVersion")
                .is_some_and(|v| v != current.version)
            {
                return Err(CoreError::Conflict);
            }
            data["id"] = json!(id);
            data["version"] = json!(current.version);
            data["name"] = args.get("name").cloned().unwrap_or(json!(current.name));
            data["instructions"] = args
                .get("instructions")
                .cloned()
                .unwrap_or(json!(instructions));
            tx.update_bot(
                &*self.bots,
                &self.cipher,
                Action::Profile,
                &Access {
                    owner: true,
                    platform: None,
                    finance_bot: None,
                },
                &data,
            )
            .await?;
            json!({"updated":true,"botId":id,"version":current.version+1})
        } else {
            data["name"] = args["name"].clone();
            data["instructions"] = args.get("instructions").cloned().unwrap_or(json!(""));
            let id = self.recruit_peer(tx, &c.bot, &data).await?;
            json!({"created":true,"botId":id})
        };
        let name = bots::text(&data["name"], 80)?;
        result["name"] = json!(name);
        result["instructions"] = json!(bots::instructions(&data["instructions"])?);
        if let Some(tags) = bots::expertise(&data)? {
            result["expertise"] = json!(tags)
        }
        let (verb, title) = if changing {
            ("update", "已更新同伴资料")
        } else {
            ("create", "已招募新同伴")
        };
        tx.publish_chat(Publication {
            bot: &c.bot,
            role: "system",
            kind: "activity",
            content: &format!("{title}：{name}"),
            source: &format!("steward-{verb}:{}", op.call_id),
            task: Some(&op.task),
            conversation: Some(&c.conversation),
            sender: None,
        })
        .await?;
        Ok(result)
    }
}
impl PgWrite {
    pub async fn peer_directory(&mut self, bot: &str) -> Result<Value> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',b.id,'bot_id',b.id,'name',b.name,
         'instructions',coalesce(nullif(e.intro,''),b.instructions),'description',coalesce(nullif(e.intro,''),b.instructions),
         'version',b.version,'profile_version',b.version,'capability_version',p.version,'expertise',x.expertise_json::jsonb,
         'availability',CASE WHEN e.bot_id IS NULL AND EXISTS(SELECT FROM app.tasks t WHERE (t.wid,t.bot_id)=(b.wid,b.id) AND t.ended_at IS NULL) THEN 'busy' ELSE 'ready' END,
         'capabilities', CASE WHEN e.bot_id IS NULL THEN p.policy_json::jsonb->'tools' ELSE jsonb_build_array('external_chat','group','memory','kb','todo','cli') END)
         || CASE WHEN e.bot_id IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('external',true,'platform',e.platform,'reply_mode',CASE WHEN e.platform='dot' THEN 'scheduled' ELSE 'realtime' END) END
         FROM app.bots b JOIN app.bot_policies p ON (p.wid,p.bot_id)=(b.wid,b.id)
          JOIN app.bot_public_profiles x ON (x.wid,x.bot_id)=(b.wid,b.id) LEFT JOIN app.external_bots e ON (e.wid,e.bot_id)=(b.wid,b.id)
          WHERE b.wid=app.current_wid() AND b.workspace_id='personal' AND b.owner_user_id='local-owner' AND b.id<>$1 AND b.status='active'
          AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(b.wid,b.id) AND r.role='finance_assistant') ORDER BY b.created_at,b.id")
          .bind(bot).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(json!({"agents":rows}))
    }
}

impl Workspace {
    pub async fn delegate_peer(
        &self,
        tx: &mut PgWrite,
        c: &ToolContext<'_>,
        args: &Value,
    ) -> Result<Value> {
        let op = c.operation;
        let target = bots::text(&args["botId"], 100)?;
        let message = bots::text(&args["message"], 16000)?;
        let message = tx.vault_redact(&self.vault, message).await?;
        let (_, _, external) = self.profile_row(tx, target).await?;
        let bridge = self.bridge();
        let (root,depth,cycle):(String,i64,bool)=get!(tx,"WITH RECURSIVE chain(parent_task_id,sender_bot_id,root_task_id,depth) AS (
            SELECT parent_task_id,sender_bot_id,root_task_id,depth FROM app.a2a_messages WHERE wid=app.current_wid() AND child_task_id=$1
            UNION SELECT a.parent_task_id,a.sender_bot_id,a.root_task_id,a.depth FROM app.a2a_messages a JOIN chain c ON c.parent_task_id=a.child_task_id WHERE a.wid=app.current_wid())
            SELECT coalesce(max(root_task_id),$1),coalesce(max(depth),0)+1,coalesce(bool_or(sender_bot_id=$2),false) FROM chain",&op.task,target).ok_or(CoreError::Forbidden)?;
        if depth > 3 || cycle || target == c.bot {
            return Err(invalid("委派深度超限或形成循环"));
        }
        if external {
            if args.get("topic").is_some() {
                return Err(invalid("外部助手不能接收私有主题委派"));
            }
            return tx
                .delegate_external(
                    &crate::domains::external_bots::Services {
                        port: &bridge,
                        key: &self.vault,
                        origin: &self.origin,
                        groups: Some(&bridge),
                    },
                    &op.call_id,
                    &op.task,
                    &c.bot,
                    target,
                    &message,
                )
                .await;
        }
        let existing:Option<(String,String,Option<String>,Option<i64>)>=get!(tx,"SELECT t.id,t.status,t.result_summary,t.ended_at FROM app.a2a_messages a JOIN app.tasks t ON (t.wid,t.id,t.bot_id)=(a.wid,a.child_task_id,a.receiver_bot_id)
          WHERE a.wid=app.current_wid() AND a.call_id=$1 AND a.parent_task_id=$2 AND a.receiver_bot_id=$3
          AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)",&op.call_id,&op.task,target);
        if let Some((task, status, summary, ended)) = existing {
            let result = json!({"agentId":target,"taskId":task,"status":status,"result":if status=="failed"{Some("委派任务执行失败".to_owned())}else{summary}});
            if let Some(at) = ended {
                let state = match status.as_str() {
                    "succeeded" => "succeeded",
                    "cancelled" => "cancelled",
                    _ => "failed",
                };
                exec!(
                    tx,
                    "UPDATE app.a2a_messages SET status=$2,result=$3,finished_at=$4 WHERE wid=app.current_wid() AND call_id=$1 AND status IN ('queued','running')",
                    &op.call_id,
                    state,
                    result.to_string(),
                    at
                );
            }
            return Ok(result);
        }
        if val!(
            tx,
            "SELECT EXISTS(SELECT FROM app.a2a_messages WHERE wid=app.current_wid() AND call_id=$1)",
            &op.call_id
        ) {
            return Err(CoreError::Forbidden);
        }
        if let Some(topic) = args.get("topic") {
            if c.public || !tx.memory_local_request(&op.task).await? {
                return Err(CoreError::Forbidden);
            }
            tx.note_topic_delegation(&op.task, &op.call_id, target, bots::text(topic, 200)?)
                .await?;
        }
        let (creator, _, _) = self.profile_row(tx, &c.bot).await?;
        let (conv, child) = bridge
            .start(
                tx,
                Intake {
                    bot: target,
                    title: &format!("来自 {creator} 的委派"),
                    conversation: None,
                    source: &format!("a2a:{}", op.call_id),
                    session: &c.session,
                    prompt: &format!(
                        "这是委派子任务。只处理以下目标，将结果返回主 Agent：\n{message}"
                    ),
                    origin: None,
                },
            )
            .await?
            .ok_or_else(|| invalid("目标助手不可用"))?;
        exec!(tx,"INSERT INTO app.a2a_messages(wid,id,call_id,parent_task_id,sender_bot_id,receiver_bot_id,child_conversation_id,child_task_id,root_task_id,depth,status,payload,created_at)
          VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,'queued',$10,$11)",id(),&op.call_id,&op.task,&c.bot,target,conv,&child,root,depth,message,now());
        Ok(json!({"taskId":child,"status":"queued"}))
    }
}

impl PgWrite {
    pub async fn avatar_input(
        &mut self,
        c: &ToolContext<'_>,
        file: Option<&str>,
    ) -> Result<(String, i64)> {
        self.lock_workflow().await?;
        let (content,version):(String,i64)=get!(self,"SELECT m.content,(a.authorization_snapshot_json::jsonb->>'avatarVersion')::bigint
            FROM app.chat_visible m JOIN app.tool_calls a ON (a.task_id,a.bot_id,a.conversation_id)=(m.task_id,m.bot_id,m.conversation_id)
            WHERE a.wid=app.current_wid() AND a.id=$1 AND a.status='executing' AND a.tool_name='user.avatar' AND m.task_id=$2
              AND m.role='user' AND m.kind='message' AND m.source_key LIKE 'agent-input:%' ORDER BY m.seq DESC LIMIT 1",&c.operation.call_id,&c.operation.task).ok_or(CoreError::Forbidden)?;
        if let Some(id)=file && !val!(self,"SELECT EXISTS(SELECT FROM app.chat_attachments a JOIN app.chat_visible m ON (m.id,m.bot_id)=(a.message_id,a.bot_id)
            WHERE a.wid=app.current_wid() AND a.id=$1 AND a.bot_id=$2 AND m.conversation_id=$3 AND a.size<=10485760
            AND ((m.role='user' AND m.kind='message' AND m.source_key LIKE 'agent-input:%') OR (m.role='assistant' AND m.source_key LIKE 'image:%'))
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id))",id,&c.bot,&c.conversation){return Err(CoreError::Forbidden)}
        Ok((content, version))
    }
}

impl Workspace {
    pub async fn archive_peer(&self, tx: &mut PgWrite, bot: &str) -> Result<()> {
        tx.lock_workflow().await?;
        tx.retire_group_lead(&self.bridge(), bot).await?;
        tx.archive_team_bot(&self.cipher, bot).await?;
        let time = now();
        tx.stop_archived_jobs(bot, time).await?;
        tx.archive_routines(bot, time).await
    }
}
