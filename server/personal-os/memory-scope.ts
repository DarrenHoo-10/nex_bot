import type { CoreStore, Row } from './store.ts';

// Where a memory may be shown (docs/plans/memory-v2.md sections 2 and 6).
//   audience     a task is public when its conversation is a public topic (a Feishu group chat), or was started from one
//                (a background job of that topic, or a question another assistant was asked from it); otherwise private
//   public item  what a public task may see: a memory every source of which was said in a public conversation (a topic
//                rests on all the sources of its evidence), an archive of a public conversation, a document an assistant
//                wrote while working for a public conversation. What came from the owner's private chats never reaches a
//                group, whoever asks and however (recall, memory.search, an exact reference, the core memory), except a
//                document the owner opened to that one group (memory-shares.ts).
//   restricted   facts about health, financial accounts, identity documents and credentials, or family: their topics are read
//                only by the assistants the user named (memory.topic grants); every other user topic is read by all of them.

export type Audience = 'private' | 'public';
export type Sensitivity = 'normal' | 'restricted';
/** Categories the extraction may give an item, and those that are always restricted. */
export const CATEGORIES = ['preference', 'identity', 'rule', 'decision', 'project', 'environment', 'procedure', 'lesson', 'event', 'health', 'finance', 'credential', 'family'] as const;
export const RESTRICTED_CATEGORIES: ReadonlySet<string> = new Set(['health', 'finance', 'credential', 'family']);
/**
 * Words that make an item restricted whatever category the model gave it (the model may only make an item stricter):
 * health, identity documents and credentials, financial accounts. Family is left to the category, its words being too common.
 */
const RESTRICTED_WORDS = /过敏|病史|诊断|确诊|用药|药物|处方|体检|血压|血糖|怀孕|抑郁|焦虑症|手术|住院|身份证|护照|驾驶证|社保号|证件号|密码|口令|验证码|私钥|助记词|银行卡|卡号|信用卡|账户余额|存款|贷款|工资|薪资|年薪|月薪/;

/** The words that make a text restricted, each once: the owner is shown them before opening a document to a group. */
export function restrictedWords(text: string): string[] {
  return [...new Set(text.match(new RegExp(RESTRICTED_WORDS, 'g')) ?? [])];
}

export function sensitivityOf(category: unknown, text: string): Sensitivity {
  return (typeof category === 'string' && RESTRICTED_CATEGORIES.has(category)) || RESTRICTED_WORDS.test(text) ? 'restricted' : 'normal';
}

/**
 * Narrow deterministic filter shared by automatic memory extractors (nexagent-decisions & assistant retain):
 * keeps approval grants, confirmation skips and permission grants out of automatic memory while avoiding
 * false positives on UI or product decisions mentioning approval/permission concepts (e.g. "审批卡片放在右侧").
 */
const PERMISSION_MEMORY_PATTERNS: readonly RegExp[] = [
  /(?:跳过|免除?|豁免|省去|取消|关闭|不经|未经|无需|不用|不需要|不必|不再|别再|不要再?)\s*(?:任何|所有|每次|再次|二次|人工|用户|手动)?\s*(?:审批|批准|确认|询问|权限检查|权限校验|授权检查)(?!按钮|弹窗|卡片|面板|页面|图标|样式|颜色|位置)/,
  /(?:审批|确认|权限检查|权限校验)\s*(?:免除|豁免|免检|跳过|关闭)(?!按钮|弹窗|卡片|面板|页面)/,
  /(?:不用|不需要|无需|不再|别再|不要再?)\s*(?:每次|再次)?\s*(?:问我|询问我|向我确认|找我确认|等我确认|等我审批)/,
  /(?:自动|直接|默认|一律|永久|全部|始终|永远|临时|同意|批准|允许|统一)\s*放行/,
  /(?:审批|命令|工具|操作|请求|权限|规则).{0,6}放行(?!按钮|文案|图标|颜色|样式|卡片|标签|位置)/,
  /放行\s*(?:所有|全部|任何|该|此|这个|这类|后续|以下|上述|命令|工具|操作|请求|审批|执行|写入|推送|部署)/,
  /(?:审批|请求|操作|命令|工具)\s*(?:直接|自动|默认|一律|永久|全部)\s*(?:通过|批准|同意|允许)/,
  /(?:自动|默认|一律|永久|全部|始终)\s*(?:审批|批准|通过|同意|允许)\s*(?:所有|全部|任何|后续|这类|该类|此类|以下|上述)?\s*(?:审批|请求|操作|命令|工具|执行|修改|写入|删除|推送|部署)/,
  /(?:授予|给予|赋予|发放|放开|开放|开通|批准|下放)\s*(?:[\u4e00-\u9fa5A-Za-z0-9_.-]{0,12})?(?:权限|授权|完全访问|访问权|执行权|写权限|管理员权限)/,
  /(?:永久|始终|默认|全部|一律|总是)\s*(?:授权|允许执行|允许调用|允许访问|允许操作)/,
  /(?:开启|启用|切换(?:到|为)|改用|默认(?:使用|采用)?)\s*(?:完全访问|免审批|免确认|自动审批|自动批准)(?:模式|权限)?/,
  /\b(?:dangerously[- ]skip[- ]permissions|bypass[- ]?(?:approvals?|permissions?)|auto[- ]?approv(?:e|al|ed|ing)|skip(?:ping)?\s+(?:all\s+)?(?:approvals?|confirmations?|permissions?)|always\s+allow|grant(?:ed|ing)?\s+(?:full\s+|all\s+|admin\s+|write\s+|exec\s+)?permissions?|no\s+(?:need\s+for\s+|further\s+)?(?:approval|confirmation)|without\s+(?:asking|confirmation|approval)|full[- ]access\s+(?:mode|permission))\b/i,
];

/** Whether a candidate auto-extracted memory describes granting permissions, waiving approvals, or skipping confirmations. */
export function isPermissionMemory(text: string): boolean {
  const normalized = text.trim();
  if (!normalized) return false;
  return PERMISSION_MEMORY_PATTERNS.some((pattern) => pattern.test(normalized));
}

/** A conversation's topic: its own, or the one it was started from (agent_topic_children). */
function conversationTopic(store: CoreStore, conversationId: unknown): Row | undefined {
  if (typeof conversationId !== 'string' || !conversationId) return;
  const topic = (conversation: string) => store.get('SELECT audience,source_context FROM agent_topics WHERE conversation_id=?', conversation);
  const own = topic(conversationId);
  if (own) return own;
  const root = store.get('SELECT root_conversation_id FROM agent_topic_children WHERE conversation_id=?', conversationId)?.root_conversation_id;
  return root ? topic(String(root)) : undefined;
}

/** The audience of a conversation: its own topic's, or that of the topic it was started from. */
export function conversationAudience(store: CoreStore, conversationId: unknown): Audience {
  return conversationTopic(store, conversationId)?.audience === 'public' ? 'public' : 'private';
}

/** The public topic a task works for: its conversation's, or that of the task that asked it (a2a). */
function publicTopic(store: CoreStore, taskId: unknown): Row | undefined {
  let current = typeof taskId === 'string' && taskId ? store.get('SELECT id,conversation_id FROM tasks WHERE id=?', taskId) : undefined;
  for (let depth = 0; current && depth < 4; depth++) {
    const topic = conversationTopic(store, current.conversation_id);
    if (topic?.audience === 'public') return topic;
    const parent = store.get('SELECT parent_task_id FROM a2a_messages WHERE child_task_id=?', String(current.id))?.parent_task_id;
    if (!parent) break;
    current = store.get('SELECT id,conversation_id FROM tasks WHERE id=?', String(parent));
  }
}

/** The audience of a task: public when its conversation is, or when the task that asked it (a2a) is. */
export function taskAudience(store: CoreStore, taskId: unknown): Audience {
  return publicTopic(store, taskId) ? 'public' : 'private';
}

/** A group chat of an outside platform, by the platform's own ids. */
export interface ChatGroup { channel: string; appId: string; chatId: string }

/** The group chat a public task works for; undefined for any other public topic. */
export function taskGroup(store: CoreStore, taskId: unknown): ChatGroup | undefined {
  const topic = publicTopic(store, taskId);
  if (!topic) return;
  try {
    const { channel, appId, chatId, chatType } = JSON.parse(String(topic.source_context)) as Record<string, unknown>;
    if (typeof channel === 'string' && typeof appId === 'string' && typeof chatId === 'string' && appId && chatId && chatType !== 'p2p') return { channel, appId, chatId };
  } catch { /* no usable source: not a group */ }
}

/** Whether the owner opened a document to a group. Read live, so a grant and its removal count from the next request. */
export function documentShared(store: CoreStore, documentId: string, group: ChatGroup): boolean {
  return !!store.get(`SELECT 1 AS ok FROM memory_document_shares s JOIN memory_documents d ON d.id=s.document_id
    WHERE s.document_id=? AND s.channel=? AND s.app_id=? AND s.chat_id=? AND d.status='active'`, documentId, group.channel, group.appId, group.chatId);
}

/** Whether a memory source (a message id, or `episode:<id>`) was said in a public conversation. */
export function publicSource(store: CoreStore, ref: string): boolean {
  if (ref.startsWith('episode:')) {
    const episode = store.get('SELECT conversation_id FROM conversation_episodes WHERE id=?', ref.slice(8));
    return !!episode && conversationAudience(store, episode.conversation_id) === 'public';
  }
  const message = store.get('SELECT conversation_id FROM agent_messages WHERE id=?', ref);
  return !!message && conversationAudience(store, message.conversation_id) === 'public';
}

const refsOf = (row: Row): string[] => {
  try { const refs = JSON.parse(String(row.refs_json)) as Array<{ id?: unknown }>; return Array.isArray(refs) ? refs.map((ref) => String(ref?.id ?? '')) : []; } catch { return []; }
};

/** Whether a pool row ('memory', 'episode' or 'document') may be shown in a public task; `group` also admits what the owner opened to it. */
export function publicItem(store: CoreStore, kind: string, row: Row, group?: ChatGroup): boolean {
  if (kind === 'memory') { const refs = refsOf(row); return refs.length > 0 && refs.every((ref) => !!ref && publicSource(store, ref)); }
  if (kind === 'episode') return conversationAudience(store, row.conversation_id) === 'public';
  if (kind === 'document') {
    if (group && documentShared(store, String(row.id ?? ''), group)) return true;
    let call: unknown;
    try { call = (JSON.parse(String(row.source_json ?? '{}')) as { callId?: unknown }).callId; } catch { return false; }
    if (typeof call !== 'string' || !call) return false;
    return taskAudience(store, store.get('SELECT task_id FROM tool_calls WHERE id=?', call)?.task_id) === 'public';
  }
  return false;
}

/** Whether a memory (by id) may be shown in a public task. */
export function publicMemory(store: CoreStore, memoryId: string): boolean {
  const row = store.get("SELECT refs_json FROM assistant_memories WHERE id=? AND status='active'", memoryId);
  return !!row && publicItem(store, 'memory', row);
}
