import type { CoreStore, Row } from './store.ts';

// Where a memory may be shown (docs/plans/memory-v2.md sections 2 and 6).
//   audience     a task is public when its conversation is a public topic (a Feishu group chat), or was started from one
//                (a background job of that topic, or a question another assistant was asked from it); otherwise private
//   public item  what a public task may see: a memory every source of which was said in a public conversation (a topic
//                rests on all the sources of its evidence), an archive of a public conversation, a document an assistant
//                wrote while working for a public conversation. What came from the owner's private chats never reaches a
//                group, whoever asks and however (recall, memory.search, an exact reference, the core memory).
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

export function sensitivityOf(category: unknown, text: string): Sensitivity {
  return (typeof category === 'string' && RESTRICTED_CATEGORIES.has(category)) || RESTRICTED_WORDS.test(text) ? 'restricted' : 'normal';
}

/** The audience of a conversation: its own topic's, or that of the topic it was started from (agent_topic_children). */
export function conversationAudience(store: CoreStore, conversationId: unknown): Audience {
  if (typeof conversationId !== 'string' || !conversationId) return 'private';
  const own = store.get('SELECT audience FROM agent_topics WHERE conversation_id=?', conversationId)?.audience;
  if (own !== undefined) return own === 'public' ? 'public' : 'private';
  const root = store.get('SELECT root_conversation_id FROM agent_topic_children WHERE conversation_id=?', conversationId)?.root_conversation_id;
  return root ? (store.get('SELECT audience FROM agent_topics WHERE conversation_id=?', String(root))?.audience === 'public' ? 'public' : 'private') : 'private';
}

/** The audience of a task: public when its conversation is, or when the task that asked it (a2a) is. */
export function taskAudience(store: CoreStore, taskId: unknown): Audience {
  let current = typeof taskId === 'string' && taskId ? store.get('SELECT id,conversation_id FROM tasks WHERE id=?', taskId) : undefined;
  for (let depth = 0; current && depth < 4; depth++) {
    if (conversationAudience(store, current.conversation_id) === 'public') return 'public';
    const parent = store.get('SELECT parent_task_id FROM a2a_messages WHERE child_task_id=?', String(current.id))?.parent_task_id;
    if (!parent) break;
    current = store.get('SELECT id,conversation_id FROM tasks WHERE id=?', String(parent));
  }
  return 'private';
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

/** Whether a pool row ('memory', 'episode' or 'document') may be shown in a public task. */
export function publicItem(store: CoreStore, kind: string, row: Row): boolean {
  if (kind === 'memory') { const refs = refsOf(row); return refs.length > 0 && refs.every((ref) => !!ref && publicSource(store, ref)); }
  if (kind === 'episode') return conversationAudience(store, row.conversation_id) === 'public';
  if (kind === 'document') {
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
