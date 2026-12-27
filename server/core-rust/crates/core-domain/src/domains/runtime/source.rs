//! Source ceiling for broker actions. Domain-specific checks (the target
//! job, group, approval, grant, audience and resource version) still apply.
//! No action inherits the permissions of a prefix.
use super::catalog::Origin;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    OwnerChat,
    PrivateTopic,
    PublicTopic,
    ChannelOwner,
    ChannelOther,
    Group,
    Job,
    Routine,
    Delegated,
    ExternalBot,
    Finance,
    Unknown,
}
use Source::*;
const PRIVATE: &[Source] = &[OwnerChat, PrivateTopic];
const LOCAL: &[Source] = &[OwnerChat, PrivateTopic, Job, Routine, Delegated];
const PERSONAL: &[Source] = &[
    OwnerChat,
    PrivateTopic,
    ChannelOwner,
    Job,
    Routine,
    Delegated,
];
const CHAT: &[Source] = &[
    OwnerChat,
    PrivateTopic,
    PublicTopic,
    ChannelOwner,
    ChannelOther,
    Group,
    Job,
    Routine,
    Delegated,
    ExternalBot,
];
const ALL_KNOWN: &[Source] = &[
    OwnerChat,
    PrivateTopic,
    PublicTopic,
    ChannelOwner,
    ChannelOther,
    Group,
    Job,
    Routine,
    Delegated,
    ExternalBot,
    Finance,
];

pub fn sources(action: &str) -> Option<&'static [Source]> {
    Some(match action {
        "tool.search" | "html.render" | "web.fetch" | "connector.list" | "connector.tools"
        | "connector.call" => ALL_KNOWN,
        "plan.propose" | "plan.update" | "ask.choice" | "ask.connect" => &[OwnerChat],
        "user.avatar" | "device.phone" | "sticker.save" | "agent.create" | "agent.update"
        | "job.split" | "job.keep" | "job.archive" | "job.restore" => PRIVATE,
        "group.create" | "group.list" | "group.get" | "group.history" | "group.update"
        | "group.delete" | "group.send" | "group.file" => {
            &[OwnerChat, PrivateTopic, Group, Job, Routine, Delegated]
        }
        "job.start" => &[
            OwnerChat,
            PrivateTopic,
            Job,
            Routine,
            Delegated,
            ExternalBot,
            ChannelOwner,
        ],
        "job.list" => LOCAL,
        "job.message" | "job.stop" => &[
            OwnerChat,
            PrivateTopic,
            Job,
            Routine,
            Delegated,
            ExternalBot,
        ],
        "job.report" | "job.progress" => &[Job],
        "todo.list"
        | "todo.save"
        | "todo.delete"
        | "routine.list"
        | "routine.save"
        | "routine.toggle"
        | "routine.run"
        | "routine.delete"
        | "skill.create"
        | "skill.update"
        | "skill.delete"
        | "agent.feishuDelivery"
        | "device.linux_command"
        | "memory.access"
        | "memory.core.update"
        | "memory.topic"
        | "secret.rename"
        | "secret.delete" => PERSONAL,
        "secret.request" | "secret.reveal" => LOCAL,
        "device.exec" | "device.computer" | "device.wake" | "device.info" | "device.list"
        | "device.read" | "device.inventory" | "attachment.read" | "agent.delegate"
        | "cli.approve" | "secret.list" => PERSONAL,
        "cli.status" | "cli.list" | "cli.read" | "cli.start" | "cli.send" | "cli.review"
        | "cli.interrupt" => &[
            OwnerChat,
            PrivateTopic,
            ChannelOwner,
            Group,
            Job,
            Routine,
            Delegated,
        ],
        "agent.directory" | "skill.list" | "skill.read" | "image.models" | "image.generate" => CHAT,
        "memory.find" | "memory.open" | "memory.source" | "memory.save" | "memory.write"
        | "memory.reflect" | "memory.delete" => &[
            OwnerChat,
            PrivateTopic,
            PublicTopic,
            ChannelOwner,
            ChannelOther,
            Job,
            Routine,
            Delegated,
            ExternalBot,
        ],
        _ => return None,
    })
}
impl Source {
    pub fn for_role(role: Origin) -> Self {
        match role {
            Origin::Owner => OwnerChat,
            Origin::Group => Group,
            Origin::Job => Job,
            Origin::Routine => Routine,
            Origin::Delegated => Delegated,
        }
    }
    pub fn owner(self) -> bool {
        PRIVATE.contains(&self)
    }
    pub fn allows(self, action: &str) -> bool {
        sources(action).is_some_and(|list| list.contains(&self))
    }
    /// A child job may report its own progress, but cannot shed inherited
    /// channel/finance restrictions by changing its role to "job".
    pub fn permits(self, role: Origin, action: &str) -> bool {
        if matches!(action, "job.report" | "job.progress") {
            return role == Origin::Job
                && !matches!(self, Unknown | Finance | Group)
                && Job.allows(action);
        }
        self.allows(action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_broker_actions_match_the_source_matrix() {
        let columns = [
            OwnerChat,
            PrivateTopic,
            PublicTopic,
            ChannelOwner,
            ChannelOther,
            Group,
            Job,
            Routine,
            Delegated,
            ExternalBot,
            Finance,
            Unknown,
        ];
        let mut rows = include_str!("../../../../../fixtures/D08/tool-sources.tsv").lines();
        let header = rows.next().unwrap().split('\t').skip(1).collect::<Vec<_>>();
        assert_eq!(header, columns.map(|s| format!("{s:?}")));
        let mut actions = super::super::catalog::actions()
            .unwrap()
            .collect::<std::collections::HashSet<_>>();
        for line in rows {
            let mut cells = line.split('\t');
            let name = cells.next().unwrap();
            assert!(actions.remove(name), "{name}");
            assert!(sources(name).is_some(), "{name}");
            for source in columns {
                let cell = cells.next().unwrap();
                assert!(matches!(cell, "0" | "1"));
                assert_eq!(source.allows(name), cell == "1", "{name} {source:?}");
            }
            assert!(cells.next().is_none());
        }
        assert!(actions.is_empty(), "{actions:?}");
        assert!(sources("job.future").is_none());
    }
}
