import { str, type RecordRow } from './api';
import { messagePreview } from './message-media';

export interface FinanceTopic {
  conversationId: string;
  title: string;
  audience: 'public' | 'private';
  sourceContext: { chatId?: string; chatName?: string; channel?: string; chatType?: string; inline?: boolean };
  last_activity_at: number;
  message_count: number;
  messages?: RecordRow[];
  read_seq?: number;
  unread_count: number;
  activeTask: { id: string; status: string } | null;
}

export type ExternalGroupChannel = 'feishu' | 'wecom' | 'other';

export interface ExternalGroupChat {
  key: string;
  channel: ExternalGroupChannel;
  channelLabel: string;
  name: string;
  lastActivityAt: number;
  topics: FinanceTopic[];
}

function nonEmptyText(value: unknown): string {
  return typeof value === 'string' ? value.trim() : '';
}

function shortChatId(chatId: string): string {
  const trimmed = chatId.trim();
  if (trimmed.length <= 10) return trimmed;
  return trimmed.slice(-6);
}

/** External group chats (Feishu / WeCom groups) live silently in the right-hand inspector. */
export function isExternalGroupTopic(topic: FinanceTopic): boolean {
  return topic.audience === 'public' || topic.sourceContext?.chatType === 'group';
}

export function groupExternalTopics(topics: FinanceTopic[]): ExternalGroupChat[] {
  const buckets = new Map<string, { channel: ExternalGroupChannel; channelLabel: string; name: string; hasExplicitName: boolean; topics: FinanceTopic[] }>();
  for (const topic of topics) {
    if (!isExternalGroupTopic(topic)) continue;
    const source = topic.sourceContext ?? {};
    const channel: ExternalGroupChannel = source.channel === 'feishu' ? 'feishu' : source.channel === 'wecom' ? 'wecom' : 'other';
    const channelLabel = channel === 'feishu' ? '飞书' : channel === 'wecom' ? '企微' : '群聊';
    const chatId = nonEmptyText(source.chatId);
    const chatName = nonEmptyText(source.chatName);
    const key = chatId ? `${channel}:${chatId}` : chatName ? `${channel}:name:${chatName}` : `${channel}:topic:${topic.conversationId}`;
    const fallbackName = channel === 'wecom'
      ? (chatId ? `企业微信群 · ${shortChatId(chatId)}` : '企业微信群')
      : channel === 'feishu'
        ? (chatId ? `飞书群 · ${shortChatId(chatId)}` : '飞书群')
        : (topic.title || '外部群聊');
    const existing = buckets.get(key);
    if (existing) {
      existing.topics.push(topic);
      if (chatName && !existing.hasExplicitName) {
        existing.name = chatName;
        existing.hasExplicitName = true;
      }
    } else {
      buckets.set(key, { channel, channelLabel, name: chatName || fallbackName, hasExplicitName: Boolean(chatName), topics: [topic] });
    }
  }
  const groups: ExternalGroupChat[] = [];
  for (const [key, bucket] of buckets) {
    bucket.topics.sort((a, b) => {
      const inlineDiff = (a.sourceContext?.inline === true ? 0 : 1) - (b.sourceContext?.inline === true ? 0 : 1);
      if (inlineDiff !== 0) return inlineDiff;
      return Number(b.last_activity_at || 0) - Number(a.last_activity_at || 0);
    });
    const lastActivityAt = bucket.topics.reduce((latest, item) => Math.max(latest, Number(item.last_activity_at || 0)), 0);
    groups.push({
      key,
      channel: bucket.channel,
      channelLabel: bucket.channelLabel,
      name: bucket.name,
      lastActivityAt,
      topics: bucket.topics,
    });
  }
  return groups.sort((a, b) => b.lastActivityAt - a.lastActivityAt);
}

export function externalGroupSummary(group: ExternalGroupChat): string {
  const count = group.topics.length;
  if (count <= 1) {
    return `${group.channelLabel} · ${group.topics[0]?.message_count ?? 0} 条消息`;
  }
  const inlineCount = group.topics.filter((item) => item.sourceContext?.inline === true).length;
  const threadCount = count - inlineCount;
  if (inlineCount > 0 && threadCount > 0) {
    return `${group.channelLabel} · 主群 + ${threadCount} 个话题`;
  }
  return `${group.channelLabel} · ${count} 个话题`;
}

export function topicDisplayTitle(topic?: FinanceTopic, group?: ExternalGroupChat): string {
  if (!topic) return '';
  const source = topic.sourceContext ?? {};
  const explicitName = nonEmptyText(source.chatName);
  if (source.inline === true) {
    const name = group?.name || explicitName;
    if (name) return name;
  }
  if (source.channel === 'wecom' && source.chatType === 'group' && (!group || group.topics.length <= 1) && explicitName) {
    return explicitName;
  }
  return topic.title;
}

export function topicContextBarSubtitle(topic?: FinanceTopic, group?: ExternalGroupChat): string {
  if (!topic) return '';
  const source = topic.sourceContext ?? {};
  const title = topicDisplayTitle(topic, group);
  const chatName = nonEmptyText(source.chatName);
  if (source.channel === 'feishu' && source.inline === true && chatName && title === chatName) {
    return '回复到飞书群';
  }
  if (source.channel === 'wecom' && source.chatType === 'group' && group?.name && title !== group.name && group.name !== '企业微信群') {
    return group.name.startsWith('企业微信群') ? group.name : `企业微信群聊 · ${group.name}`;
  }
  return topicContextSubtitle(topic);
}

export function topicTimeline(messages: RecordRow[], topics: FinanceTopic[]) {
  const ids = new Set(topics.map(topic => topic.conversationId));
  const rows = messages.filter(message => !ids.has(str(message.conversation_id)));
  for (const topic of topics) {
    if (isExternalGroupTopic(topic)) continue;
    const rawPreview = str(topic.messages?.filter(message => message.role === "assistant").at(-1)?.content ?? "");
    rows.push({ id: topic.conversationId, kind: 'finance-topic', role: 'user', content: topic.title,
      preview: rawPreview ? messagePreview(rawPreview) : "",
      created_at: topic.last_activity_at, count: topic.message_count, unread: topic.unread_count, audience: topic.audience, source: topicSource(topic) });
  }
  return rows.sort((a, b) => Number(a.created_at) - Number(b.created_at));
}

/** Where a topic came from: the Feishu group's name, a Feishu private chat, or the app itself. */
export function topicSource(topic: FinanceTopic) {
  const source = topic.sourceContext ?? {};
  const chatName = nonEmptyText(source.chatName);
  if (source.channel === 'wecom') return source.chatType === 'group' ? '企业微信群聊' : '企业微信私聊';
  if (source.channel === 'feishu') return chatName ? '飞书 · ' + chatName : source.chatType === 'p2p' ? '飞书私聊' : '飞书话题';
  return topic.audience === 'public' ? '飞书话题' : '私人话题';
}

export function topicContextSubtitle(topic?: FinanceTopic) {
  const source = topic?.sourceContext;
  const chatName = nonEmptyText(source?.chatName);
  if (topic && source?.channel === 'wecom') return topicSource(topic);
  if (topic?.audience !== 'public') return '私人话题';
  const label = source?.inline === true ? '回复到飞书群' : '回复到飞书话题';
  return chatName ? label + ' · ' + chatName : label;
}

export function TopicBubble({ row, open }: { row: RecordRow; open: () => void }) {
  const unread = Number(row.unread) || 0;
  return <article className="message user" data-topic-id={str(row.id)} data-unread={unread > 0 ? "true" : undefined}><div className="message-body"><button type="button" className="bubble topic-bubble" onClick={open}>
    <strong>{row.content}</strong>{row.preview ? <span className="topic-preview">{str(row.preview)}</span> : null}<small className="topic-meta"><span>{row.source ?? (row.audience === 'public' ? '飞书话题' : '私人话题')} · {row.count} 条消息</span>{unread > 0 ? <span className="topic-unread-badge">{unread} 未读</span> : null}<span className="topic-chevron" aria-hidden="true">›</span></small>
  </button></div></article>;
}
