//! A task may be a background job and still be acting for a remote chat.
//! Resolve the role and the initiating channel before applying action grants.
use super::*;
use core_domain::domains::runtime::{catalog::Origin, source::Source};

pub struct Caller {
    pub source: Source,
    pub role: Origin,
    pub topic: Option<String>,
    pub external: bool,
}
impl<M: Send> PgTx<M> {
    pub async fn tool_caller(&mut self, task: &str) -> Result<Caller> {
        let (conversation, link, topic, dangling, job, delegated, external):
            (String, Option<String>, Option<String>, bool, bool, bool, bool) = get!(self,
            "SELECT t.conversation_id,l.origin,coalesce(p.conversation_id,ch.root_conversation_id),
              ch.conversation_id IS NOT NULL AND p.conversation_id IS NULL,
              EXISTS(SELECT FROM app.agent_jobs j WHERE (j.wid,j.conversation_id)=(t.wid,t.conversation_id)),
              EXISTS(SELECT FROM app.a2a_messages a WHERE (a.wid,a.child_task_id)=(t.wid,t.id)),
              EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(t.wid,t.bot_id))
            FROM app.tasks t LEFT JOIN app.agent_task_links l ON (l.wid,l.bot_id,l.task_id)=(t.wid,t.bot_id,t.id)
            LEFT JOIN app.agent_topic_children ch ON (ch.wid,ch.conversation_id)=(t.wid,t.conversation_id)
            LEFT JOIN app.agent_topics p ON (p.wid,p.conversation_id)=(t.wid,coalesce(ch.root_conversation_id,t.conversation_id))
            WHERE t.wid=app.current_wid() AND t.id=$1",task).ok_or(CoreError::Forbidden)?;
        let (trace, ids) = origin::lineage(self, &conversation, task).await?;
        // A child cannot gain privileges by starting a background task or
        // delegating into a new conversation without a channel marker.
        let (finance,public,group,channel):(bool,bool,bool,bool)=get!(self,
           "SELECT bool_or(EXISTS(SELECT FROM app.stock_finance_sessions z WHERE (z.wid,z.session_id)=(t.wid,t.authorized_session_id))),
              bool_or(EXISTS(SELECT FROM app.chat_external h WHERE h.conversation_id IN (t.conversation_id,ch.root_conversation_id))),
              bool_or(EXISTS(SELECT FROM app.group_task_origins g WHERE (g.wid,g.task_id)=(t.wid,t.id) AND g.execution=1)
                OR EXISTS(SELECT FROM app.group_conversations g WHERE (g.wid,g.conversation_id)=(t.wid,t.conversation_id))),
              bool_or(EXISTS(SELECT FROM app.personal_feishu_messages m WHERE (m.wid,m.task_id)=(t.wid,t.id))
                OR EXISTS(SELECT FROM app.personal_wecom_task_origins w WHERE (w.wid,w.task_id)=(t.wid,t.id)))
            FROM app.tasks t LEFT JOIN app.agent_topic_children ch ON (ch.wid,ch.conversation_id)=(t.wid,t.conversation_id)
            WHERE t.wid=app.current_wid() AND t.id=ANY($1)",&ids).ok_or(CoreError::Forbidden)?;
        let role = match link.as_deref() {
            _ if group => Origin::Group,
            _ if job => Origin::Job,
            _ if delegated => Origin::Delegated,
            Some("job") => Origin::Job,
            Some("routine") => Origin::Routine,
            Some("owner") if trace == origin::Origin::Local => Origin::Owner,
            _ => Origin::Delegated,
        };
        let source = if finance {
            Source::Finance
        } else if dangling {
            Source::Unknown
        } else if external || trace == origin::Origin::External {
            Source::ExternalBot
        } else if public {
            Source::PublicTopic
        } else if let Some(m) = self.wecom_origin(task).await? {
            if m["chat_type"] == "single" && self.wecom_authorization(task).await? == Some(true) {
                Source::ChannelOwner
            } else {
                Source::ChannelOther
            }
        } else if let Some(m) = self.feishu_origin(task).await? {
            if m["chat_type"] == "p2p" {
                match self.feishu_authorize_tool(task, true, false, None).await {
                    Ok(Some(_)) => Source::ChannelOwner,
                    Ok(None) | Err(CoreError::Forbidden) => Source::ChannelOther,
                    Err(e) => return Err(e),
                }
            } else {
                Source::ChannelOther
            }
        } else if channel {
            Source::ChannelOther
        } else if group {
            Source::Group
        } else if trace == origin::Origin::Unknown {
            Source::Unknown
        } else {
            match role {
                Origin::Owner if topic.is_some() => Source::PrivateTopic,
                Origin::Delegated if !delegated => Source::Unknown,
                _ => Source::for_role(role),
            }
        };
        Ok(Caller {
            source,
            role,
            topic,
            external,
        })
    }
}
