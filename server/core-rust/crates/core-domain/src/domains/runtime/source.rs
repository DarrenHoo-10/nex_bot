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
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Permission {
    Denied,
    Allowed,
    Scoped,
}
pub struct Rule {
    allowed: &'static [Source],
    scoped: &'static [Source],
}
// The catalog checks for a rule at startup. Scoped actions must also pass
// their domain's audience, conversation, target or membership checks.
pub fn sources(action: &str) -> Option<Rule> {
    Some(match action {
        "user.avatar" => Rule {
            allowed: &[OwnerChat, PrivateTopic, ExternalBot],
            scoped: &[],
        },
        "group.create" | "group.list" | "group.get" | "group.update" | "group.delete" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                PublicTopic,
                Group,
                Job,
                Routine,
                Delegated,
                ExternalBot,
            ],
            scoped: &[],
        },
        "group.history" | "group.send" | "group.file" | "group.board.read" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                PublicTopic,
                Job,
                Routine,
                Delegated,
                ExternalBot,
            ],
            scoped: &[Group],
        },
        "group.board.write" | "group.work.search" | "group.work.create" | "group.work.attach"
        | "group.work.update" => Rule {
            allowed: &[],
            scoped: &[Group],
        },
        // Reserved for old Stock report proposals. No private D19 operation
        // consumes these subscriptions, even when the destination was a DM.
        "agent.feishuDelivery" => Rule {
            allowed: &[],
            scoped: &[],
        },
        "tool.search" | "todo.list" | "todo.save" | "todo.delete" | "secret.list"
        | "secret.rename" | "secret.delete" | "agent.create" | "agent.update"
        | "device.inventory" | "device.wake" | "device.info" | "device.list" | "device.read"
        | "device.exec" | "device.computer" | "routine.list" | "routine.save"
        | "routine.toggle" | "routine.delete" | "routine.run" | "image.models"
        | "image.generate" | "html.render" | "web.fetch" | "connector.list" | "skill.list"
        | "skill.read" | "skill.create" | "skill.update" | "skill.delete" => Rule {
            allowed: &[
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
            ],
            scoped: &[],
        },
        "memory.find" | "memory.open" | "memory.source" | "memory.reflect"
        | "memory.core.update" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                ChannelOwner,
                Job,
                Routine,
                Delegated,
                ExternalBot,
                Finance,
            ],
            scoped: &[PublicTopic, ChannelOther],
        },
        "memory.save" | "memory.delete" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                Job,
                Delegated,
                ExternalBot,
                Finance,
            ],
            scoped: &[PublicTopic, ChannelOwner, ChannelOther, Routine],
        },
        "memory.access" | "memory.topic" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                ChannelOwner,
                Job,
                Routine,
                Delegated,
                ExternalBot,
                Finance,
            ],
            scoped: &[],
        },
        "memory.write" | "job.message" | "job.stop" => Rule {
            allowed: &[OwnerChat, PrivateTopic, Finance],
            scoped: &[
                PublicTopic,
                ChannelOwner,
                ChannelOther,
                Job,
                Routine,
                Delegated,
                ExternalBot,
            ],
        },
        "secret.request" | "secret.reveal" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                PublicTopic,
                Group,
                Job,
                Routine,
                Delegated,
                ExternalBot,
                Finance,
            ],
            scoped: &[],
        },
        "agent.directory" | "cli.start" | "cli.send" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                ChannelOwner,
                Job,
                Routine,
                Delegated,
                ExternalBot,
                Finance,
            ],
            scoped: &[PublicTopic, ChannelOther, Group],
        },
        "agent.delegate" | "attachment.read" | "cli.approve" | "job.start" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                PublicTopic,
                ChannelOwner,
                ChannelOther,
                Job,
                Routine,
                Delegated,
                ExternalBot,
                Finance,
            ],
            scoped: &[],
        },
        "device.linux_command" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                ChannelOwner,
                Group,
                Job,
                Routine,
                Delegated,
                ExternalBot,
                Finance,
            ],
            scoped: &[],
        },
        "device.phone" => Rule {
            allowed: &[OwnerChat, PrivateTopic],
            scoped: &[],
        },
        "sticker.save" => Rule {
            allowed: &[OwnerChat, PrivateTopic, PublicTopic, ExternalBot, Finance],
            scoped: &[],
        },
        "connector.tools" | "connector.call" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                ChannelOwner,
                Group,
                Job,
                Routine,
                Delegated,
                ExternalBot,
                Finance,
            ],
            scoped: &[PublicTopic, ChannelOther],
        },
        "cli.status" => Rule {
            allowed: &[OwnerChat, ExternalBot],
            scoped: &[PrivateTopic, PublicTopic, Group, Job, Delegated],
        },
        "cli.list" | "cli.read" | "cli.review" | "cli.interrupt" => Rule {
            allowed: &[
                OwnerChat,
                PrivateTopic,
                PublicTopic,
                ChannelOwner,
                ChannelOther,
                Job,
                Routine,
                Delegated,
                ExternalBot,
                Finance,
            ],
            scoped: &[Group],
        },
        "job.split" | "job.keep" | "job.archive" | "job.restore" => Rule {
            allowed: &[OwnerChat, PrivateTopic, Finance],
            scoped: &[],
        },
        "job.list" => Rule {
            allowed: &[OwnerChat, PrivateTopic, Finance],
            scoped: &[
                PublicTopic,
                ChannelOwner,
                ChannelOther,
                Job,
                Routine,
                Delegated,
            ],
        },
        "job.report" | "job.progress" => Rule {
            allowed: &[Job],
            scoped: &[],
        },
        "plan.propose" | "ask.choice" | "ask.connect" | "plan.update" => Rule {
            allowed: &[OwnerChat, ExternalBot],
            scoped: &[],
        },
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
        matches!(self, OwnerChat | PrivateTopic)
    }
    pub fn allows(self, action: &str) -> bool {
        self.permission(action) != Permission::Denied
    }
    pub fn permission(self, action: &str) -> Permission {
        match sources(action) {
            Some(rule) if rule.allowed.contains(&self) => Permission::Allowed,
            Some(rule) if rule.scoped.contains(&self) => Permission::Scoped,
            _ => Permission::Denied,
        }
    }
    /// A child job may report its own progress, but cannot shed inherited
    /// channel/finance restrictions by changing its role to "job".
    pub fn permits(self, role: Origin, action: &str) -> bool {
        if matches!(action, "job.report" | "job.progress") {
            return role == Origin::Job
                && !matches!(self, Unknown | Finance | Group)
                && Job.allows(action);
        }
        // Background work inherits channel restrictions, never the owner's
        // management rights. The caller may still report its own progress.
        if role != Origin::Owner
            && matches!(
                action,
                "device.phone"
                    | "sticker.save"
                    | "user.avatar"
                    | "ask.choice"
                    | "ask.connect"
                    | "plan.propose"
                    | "plan.update"
                    | "job.split"
                    | "job.keep"
                    | "job.archive"
                    | "job.restore"
            )
        {
            return false;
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
                let expected = match cell {
                    "1" => Permission::Allowed,
                    "s" => Permission::Scoped,
                    "0" => Permission::Denied,
                    _ => panic!("bad permission {cell}"),
                };
                assert_eq!(source.permission(name), expected, "{name} {source:?}");
                let role = match source {
                    Job => Origin::Job,
                    Group => Origin::Group,
                    Routine => Origin::Routine,
                    Delegated | Unknown => Origin::Delegated,
                    _ => Origin::Owner,
                };
                assert_eq!(source.permits(role, name), cell != "0", "{name} {source:?}");
            }
            assert!(cells.next().is_none());
        }
        assert!(actions.is_empty(), "{actions:?}");
        assert!(sources("job.future").is_none());
    }
}
