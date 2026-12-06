import type { Row } from './store.ts';
import { sensitivityOf, type Sensitivity } from './memory-scope.ts';

// What an extracted memory is (docs/plans/memory-v2.md section 4): who said it, what it is about, and its category. Shared by
// the extraction (assistant-memory.ts) and the one-time cleanup of older rows (memory-cleanup.ts).

/** The rules both instructions give the model for the three fields. */
export const CLASS_RULES = 'speaker 是信息出自谁：用户（或对话里的其他人）说的为 user，助手自己的结论或做法为 assistant，工具或系统的输出为 tool。助手转述、确认或照做用户的话时仍是 user，并把那条用户消息列进 sources；不把助手声称完成当已验证。\nabout 是信息关于什么：用户本人（身份、偏好、习惯、健康、家庭等）为 user；项目、服务、设备、账号、人和组织、环境与约定为 world，包括它们的做法和规则，不论是谁总结的；只有与具体项目无关的助手自身做法、工具用法和教训才是 assistant。\ncategory 取一个：preference、identity、rule、decision、project、environment、procedure、lesson、event、health、finance、credential、family。';

/** What an extracted item is, from what the model said and the roles of the sources it cites. */
export interface ItemClass { kind: 'fact' | 'experience'; assertedBy: 'user' | 'assistant' | 'tool'; about: 'user' | 'world' | 'assistant'; sensitivity: Sensitivity }

/**
 * Classifies one extracted item. Where it belongs follows what it is about: about the user or the world (projects, services,
 * devices, people, conventions) it is a fact, whoever wrote it down; only the assistant's own way of working is an experience.
 * Who said it is the model's reading, held to the sources: a user statement must cite a message of the user. An item in the
 * old shape (`kind` only) keeps its kind. The category may only make an item stricter, never looser. Undefined: not an item.
 */
export function classifyItem(raw: Record<string, unknown>, roles: ReadonlyArray<string>, content: string): ItemClass | undefined {
  const legacy = raw.kind === 'fact' || raw.kind === 'experience' ? raw.kind : undefined;
  const about = raw.about === 'user' || raw.about === 'world' || raw.about === 'assistant' ? raw.about : legacy === 'experience' ? 'assistant' : legacy === 'fact' ? 'world' : undefined;
  if (!about) return;
  const claimed = raw.speaker === 'user' || raw.speaker === 'assistant' || raw.speaker === 'tool' ? raw.speaker : roles.includes('user') ? 'user' : 'assistant';
  const assertedBy = claimed === 'user' && !roles.includes('user') ? 'assistant' : claimed;
  return { kind: about === 'assistant' ? 'experience' : 'fact', assertedBy, about, sensitivity: sensitivityOf(raw.category, content) };
}

/** How sure a recalled memory is: a topic is synthesized; a fact is the user's word or an assistant's reading (rows from before migration 81 by their kind). */
export function sourceClassOf(row: Row): 'synthesized' | 'user_stated' | 'agent_inferred' {
  if (row.kind === 'topic') return 'synthesized';
  if (row.asserted_by) return row.asserted_by === 'user' ? 'user_stated' : 'agent_inferred';
  return row.kind === 'experience' ? 'agent_inferred' : 'user_stated';
}
