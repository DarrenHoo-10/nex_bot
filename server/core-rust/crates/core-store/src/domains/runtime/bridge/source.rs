//! A task can be a background job and still act for a remote chat.
use super::*;
use core_domain::domains::runtime::{catalog::Origin, source::Source};

pub struct Caller {
    pub source: Source,
    pub role: Origin,
    pub topic: Option<String>,
    pub external: bool,
    /// Audience is independent of the authenticated source (including Finance).
    pub public: bool,
    pub channel: Option<&'static str>,
}
impl Caller {
    pub(crate) fn manage_jobs(&self) -> bool {
        self.role == Origin::Owner
            && !self.public
            && self.channel.is_none()
            && (self.source.owner() || self.source == Source::Finance)
    }
    pub(crate) fn permits(&self, action: &str) -> bool {
        if !self.source.permits(self.role, action) {
            return false;
        }
        if self.public
            && matches!(
                action,
                "memory.topic" | "memory.access" | "device.linux_command"
            )
            && self.source != Source::Group
        {
            return false;
        }
        match action {
            "plan.propose" | "plan.update" | "ask.choice" | "ask.connect" => {
                self.topic.is_none() && !self.public
            }
            "job.split" | "job.keep" | "job.archive" | "job.restore" => self.manage_jobs(),
            "secret.request" | "secret.reveal" | "sticker.save" => self.channel.is_none(),
            "agent.feishuDelivery" => self.channel.is_none() || !self.public,
            _ => true,
        }
    }
}
impl<M: Send> PgTx<M> {
    pub async fn tool_caller(&mut self, task: &str) -> Result<Caller> {
        let (conversation,link,topic,job,delegated,external):
            (String,Option<String>,Option<String>,bool,bool,bool)=get!(self,
            "SELECT t.conversation_id,l.origin,coalesce(p.conversation_id,ch.root_conversation_id),
              EXISTS(SELECT FROM app.agent_jobs j WHERE (j.wid,j.conversation_id)=(t.wid,t.conversation_id)),
              EXISTS(SELECT FROM app.a2a_messages a WHERE (a.wid,a.child_task_id)=(t.wid,t.id)),
              EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(t.wid,t.bot_id))
            FROM app.tasks t LEFT JOIN app.agent_task_links l ON (l.wid,l.bot_id,l.task_id)=(t.wid,t.bot_id,t.id)
            LEFT JOIN app.agent_topic_children ch ON (ch.wid,ch.conversation_id)=(t.wid,t.conversation_id)
            LEFT JOIN app.agent_topics p ON (p.wid,p.conversation_id)=(t.wid,t.conversation_id)
            WHERE t.wid=app.current_wid() AND t.id=$1",task).ok_or(CoreError::Forbidden)?;
        let (trace, ids) = origin::lineage(self, Some(&conversation), task, true).await?;
        if trace == origin::Origin::Unknown {
            return Ok(Caller {
                source: Source::Unknown,
                // Recovery still has to settle a stored job. Unknown grants no tools.
                role: if job { Origin::Job } else { Origin::Delegated },
                topic,
                external,
                public: true,
                channel: None,
            });
        }
        let (finance,public,group,feishu_marker,wecom_marker):(bool,bool,bool,bool,bool)=get!(self,
           "SELECT bool_or(EXISTS(SELECT FROM app.stock_finance_sessions z WHERE (z.wid,z.session_id)=(t.wid,t.authorized_session_id))),
              bool_or(EXISTS(SELECT FROM app.chat_external h WHERE h.conversation_id IN (t.conversation_id,ch.root_conversation_id))),
              bool_or(EXISTS(SELECT FROM app.group_task_origins g WHERE (g.wid,g.task_id)=(t.wid,t.id) AND g.execution=1)
                OR EXISTS(SELECT FROM app.chat_group_executions g WHERE (g.wid,g.conversation_id)=(t.wid,t.conversation_id))
                OR EXISTS(SELECT FROM app.group_conversations g WHERE (g.wid,g.conversation_id)=(t.wid,t.conversation_id))),
              bool_or(EXISTS(SELECT FROM app.personal_feishu_messages m WHERE (m.wid,m.task_id)=(t.wid,t.id))
                OR EXISTS(SELECT FROM app.agent_topic_inputs i JOIN app.personal_feishu_messages m
                  ON (i.wid,i.client_id)=(m.wid,m.client_id) WHERE (i.wid,i.task_id)=(t.wid,t.id) AND i.status='accepted')
                OR channel.name IS NOT DISTINCT FROM 'feishu'),
              bool_or(channel.name IS NOT DISTINCT FROM 'wecom')
            FROM app.tasks t LEFT JOIN app.agent_topic_children ch ON (ch.wid,ch.conversation_id)=(t.wid,t.conversation_id)
            LEFT JOIN app.agent_topics p ON p.wid=t.wid AND p.conversation_id IN (t.conversation_id,ch.root_conversation_id)
            CROSS JOIN LATERAL (SELECT CASE WHEN p.source_context IS JSON THEN p.source_context::jsonb->>'channel' END AS name) channel
            WHERE t.wid=app.current_wid() AND t.id=ANY($1)",&ids).ok_or(CoreError::Forbidden)?;
        let role = match link.as_deref() {
            _ if group => Origin::Group,
            _ if job => Origin::Job,
            _ if delegated => Origin::Delegated,
            Some("job") => Origin::Job,
            Some("routine") => Origin::Routine,
            Some("owner") => Origin::Owner,
            _ if trace == origin::Origin::External => Origin::Owner,
            _ => Origin::Delegated,
        };
        // Group chats also have a public topic. Resolve the actual inbound
        // channel first, using precisely the already validated ancestors.
        let mut channel = None;
        let inbound = if let Some(m) = self.wecom_lineage_origin(&ids).await? {
            channel = Some("wecom");
            if m["chat_type"] == "single" && self.check_wecom_origin(task, &m).await? {
                Source::ChannelOwner
            } else {
                Source::ChannelOther
            }
        } else if let Some(m) = self.feishu_lineage_origin(&ids).await? {
            channel = Some("feishu");
            if m["chat_type"] == "p2p" {
                match self.check_feishu_origin(Some(m), true, false, None).await {
                    Ok(Some(_)) => Source::ChannelOwner,
                    Ok(None) | Err(CoreError::Forbidden) => Source::ChannelOther,
                    Err(e) => return Err(e),
                }
            } else {
                Source::ChannelOther
            }
        } else if feishu_marker && wecom_marker {
            // No verified origin can disambiguate this broken chain.
            Source::Unknown
        } else if feishu_marker || wecom_marker {
            // Retained topic metadata identifies the channel, never its owner.
            channel = Some(if feishu_marker { "feishu" } else { "wecom" });
            Source::ChannelOther
        } else if group {
            Source::Group
        } else if external || trace == origin::Origin::External {
            Source::ExternalBot
        } else if public {
            Source::PublicTopic
        } else {
            match role {
                Origin::Owner if topic.is_some() => Source::PrivateTopic,
                Origin::Delegated if !delegated => Source::Unknown,
                _ => Source::for_role(role),
            }
        };
        Ok(Caller {
            source: if finance && inbound != Source::Unknown {
                Source::Finance
            } else {
                inbound
            },
            public: public || group || matches!(inbound, Source::ChannelOther | Source::Unknown),
            role,
            topic,
            external,
            channel,
        })
    }
}
