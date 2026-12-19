import { useState } from "react";
import { ChevronDown, ChevronRight, MessagesSquare } from "lucide-react";
import { externalGroupSummary, type ExternalGroupChat, type FinanceTopic } from "../FinanceTopics";

function formatShortTime(value: number): string {
  if (!value) return "";
  const date = new Date(value);
  const now = new Date();
  return date.toDateString() === now.toDateString()
    ? date.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" })
    : date.toLocaleDateString("zh-CN", { month: "numeric", day: "numeric" });
}

function subtopicLabel(topic: FinanceTopic): { kind: string; isInline: boolean; title: string } {
  const isInline = topic.sourceContext?.inline === true;
  return {
    kind: isInline ? "主群" : "话题",
    isInline,
    title: isInline ? "群内对话" : (topic.title || "未命名话题"),
  };
}

export function InspectorGroupChats({
  groups,
  currentTopicId,
  onOpenTopic,
}: {
  groups: ExternalGroupChat[];
  currentTopicId?: string;
  onOpenTopic: (conversationId: string) => void;
}) {
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  if (!groups.length) return null;

  const toggleGroup = (key: string, defaultOpen: boolean) => {
    setExpanded((previous) => ({ ...previous, [key]: !(previous[key] ?? defaultOpen) }));
  };

  return (
    <section className="group-chats-section" aria-label="群聊">
      <div className="group-chats-heading">
        <h2>群聊</h2>
        <span>{groups.length} 个群</span>
      </div>
      <div className="group-chat-list" aria-label="群聊列表">
        {groups.map((group) => {
          const single = group.topics.length === 1;
          const activeTopic = currentTopicId
            ? group.topics.find((item) => item.conversationId === currentTopicId)
            : undefined;
          const isOpen = !single && (expanded[group.key] ?? Boolean(activeTopic));
          return (
            <div className="group-chat-entry" key={group.key} data-group-key={group.key}>
              <button
                type="button"
                className={`group-chat-row${single && activeTopic ? " is-active" : ""}${!single && activeTopic ? " has-active" : ""}`}
                aria-expanded={single ? undefined : isOpen}
                onClick={() => {
                  if (single) {
                    onOpenTopic(group.topics[0].conversationId);
                  } else {
                    toggleGroup(group.key, Boolean(activeTopic));
                  }
                }}
              >
                <span className={`group-chat-icon channel-${group.channel}`} aria-hidden="true">
                  <MessagesSquare size={15}/>
                </span>
                <span className="group-chat-main">
                  <span className="group-chat-name">{group.name}</span>
                  <span className="group-chat-meta">{externalGroupSummary(group)}</span>
                </span>
                <span className="group-chat-trail">
                  {group.lastActivityAt ? <time className="group-chat-time">{formatShortTime(group.lastActivityAt)}</time> : null}
                  {single
                    ? <ChevronRight size={14} className="group-chat-chevron" aria-hidden="true"/>
                    : isOpen
                      ? <ChevronDown size={14} className="group-chat-chevron" aria-hidden="true"/>
                      : <ChevronRight size={14} className="group-chat-chevron" aria-hidden="true"/>}
                </span>
              </button>
              {isOpen ? (
                <div className="group-chat-subtopics" role="list" aria-label={`${group.name} 话题列表`}>
                  {group.topics.map((item) => {
                    const label = subtopicLabel(item);
                    const active = item.conversationId === currentTopicId;
                    return (
                      <button
                        type="button"
                        key={item.conversationId}
                        role="listitem"
                        className={`group-chat-subtopic${active ? " is-active" : ""}`}
                        aria-current={active ? "true" : undefined}
                        onClick={() => onOpenTopic(item.conversationId)}
                      >
                        <span className={`group-chat-kind${label.isInline ? " is-inline" : ""}`}>{label.kind}</span>
                        <span className="group-chat-subtopic-title">{label.title}</span>
                        <span className="group-chat-subtopic-meta">
                          {item.message_count} 条{item.last_activity_at ? ` · ${formatShortTime(item.last_activity_at)}` : ""}
                        </span>
                      </button>
                    );
                  })}
                </div>
              ) : null}
            </div>
          );
        })}
      </div>
    </section>
  );
}

export function GroupTopicSwitcher({
  group,
  currentTopicId,
  onSelect,
}: {
  group: ExternalGroupChat;
  currentTopicId: string;
  onSelect: (conversationId: string) => void;
}) {
  if (group.topics.length <= 1) return null;
  return (
    <div className="group-topic-switcher" role="tablist" aria-label={`${group.name} 话题切换`}>
      {group.topics.map((item) => {
        const isInline = item.sourceContext?.inline === true;
        const active = item.conversationId === currentTopicId;
        const label = isInline ? "主群" : (item.title || "未命名话题");
        return (
          <button
            type="button"
            key={item.conversationId}
            role="tab"
            aria-selected={active}
            className={`group-topic-pill${active ? " is-active" : ""}`}
            onClick={() => onSelect(item.conversationId)}
          >
            {label}
          </button>
        );
      })}
    </div>
  );
}
