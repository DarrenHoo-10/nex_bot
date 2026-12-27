//! D19 mutations share the workflow transaction with the connector, session
//! projection, D07 inbox and D21 publication. No calls to the edge here.
use super::*;
use core_domain::domains::feishu::{Connector, Hooks};
use core_wire::domains::feishu::{Approval, Report};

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
            // Never export arguments or approve on a bearer card until D09
            // supplies the channel-specific policy and validated action.
            let rows:Vec<(String,String,String)>=rows!(tx,"SELECT a.id,a.argument_hash,c.task_id FROM app.approvals a
                JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id)
                WHERE a.wid=app.current_wid() AND a.workspace_id='personal' AND a.owner_user_id='local-owner'
                AND a.status='pending' AND a.expires_at>$1 AND NOT EXISTS(SELECT FROM app.approval_reviews r
                WHERE r.wid=a.wid AND r.source='NexBot' AND r.request_id=a.id AND r.deadline>$1)
                ORDER BY a.created_at,a.legacy_seq LIMIT $2",now(),limit.min(16) as i64);
            Ok(rows
                .into_iter()
                .map(|(id, digest, task)| Approval {
                    id,
                    digest,
                    task,
                    label: "请在 NexBot 应用内审批".into(),
                    app_only: true,
                })
                .collect())
        })
    }
    fn decide<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a Value) -> Pending<'a, Value> {
        Box::pin(async { Err(workspace::dependency("D09 Feishu approval")) })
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
