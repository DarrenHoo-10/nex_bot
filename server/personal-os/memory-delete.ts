import { poolRows } from './retrieval-index.ts';
import type { CoreStore, Row } from './store.ts';

// Deleting an automatic memory (assistant_memories: topics, facts, experiences) with `memory.delete`. The user's word is
// enough, whichever assistant holds the memory and whichever is asked (user decision, 2026-12-23), so nothing here looks at
// ownership. Only a request made in NexBot itself counts for now (runtime.ts); what an outside channel may do waits for
// trusted senders. Documents are deleted as before, by id and version (memory.ts).

/** How long a deleted memory is named to the extraction step as not to be recorded again, and how many are named. */
const REMEMBER_DELETED_MS = 90 * 86_400_000;
const REMEMBER_DELETED = 40;

/** The id in a reference as the tools return it: `personal:<id>` or `memory:<id>`. */
export const memoryId = (value: string) => value.trim().replace(/^(?:personal|memory):/, '');
const term = (value: string) => value.normalize('NFKC').toLocaleLowerCase().replace(/[\s\p{P}\p{S}]+/gu, '');
const label = (row: Row) => `「${row.title}」（${row.bot}，personal:${row.id}）`;

function active(store: CoreStore): Row[] {
  return store.all(`SELECT m.id,m.bot_id,m.kind,m.title,m.version,m.sensitivity,b.name AS bot,t.role,t.special FROM assistant_memories m
    JOIN bots b ON b.id=m.bot_id LEFT JOIN assistant_topics t ON t.topic_id=m.id
    WHERE m.status='active' AND b.workspace_id=? AND b.owner_user_id=? AND b.status<>'deleted' ORDER BY m.rowid`, store.workspace, store.owner);
}

/** Owner actions in the library must never fall back to a title when an id has gone stale. */
export function ownerMemory(store: CoreStore, reference: string): Row {
  const row = active(store).find(row => `memory:${row.id}` === reference);
  if (!row || !['topic', 'fact', 'experience'].includes(String(row.kind))) throw new Error('自动记忆不存在');
  return row;
}

/**
 * The automatic memory a request names, of any assistant: by reference, else by its exact title (punctuation and case
 * aside; a topic before the facts it rests on). A title that several share, or that none has, is refused with the
 * references to choose from; restricted memories of other assistants are not listed there.
 */
export function automaticMemory(store: CoreStore, botId: string, value: string): Row {
  const wanted = memoryId(value), rows = active(store), byId = rows.find((row) => row.id === wanted);
  if (byId) return byId;
  const key = term(wanted), named = key ? rows.filter((row) => term(String(row.title)) === key) : [];
  const topics = named.filter((row) => row.kind === 'topic'), found = topics.length ? topics : named;
  if (found.length === 1) return found[0];
  if (found.length) throw new Error(`有 ${found.length} 条同名记忆，请用引用指明：${found.slice(0, 5).map(label).join('、')}`);
  // A topic stands for the facts of the same title under it; suggest only rows this assistant may read.
  const readableIds = key.length < 2 ? undefined : new Set(poolRows(store, 'memory', botId).map((row) => String(row.id)));
  const near = !readableIds ? [] : rows.filter((row) => term(String(row.title)).includes(key) && readableIds.has(String(row.id)))
    .filter((row, _, all) => row.kind === 'topic' || !all.some((other) => other.kind === 'topic' && other.bot_id === row.bot_id && other.title === row.title)).slice(0, 5);
  throw new Error(near.length ? `记忆不存在；名称相近的有：${near.map(label).join('、')}` : '记忆不存在；先用 memory.search 找到它，再传返回的 ref');
}

/** Checks a `memory.delete` of an automatic memory. The version is optional: search results do not carry it. */
export function assertDeletable(store: CoreStore, row: Row, expectedVersion: unknown, asOwner = false) {
  if (expectedVersion !== undefined && row.version !== expectedVersion) throw new Error('记忆版本已变化');
  if (row.special === 'about_me') throw new Error(asOwner ? '「关于我」不能整篇删除' : '「关于我」不能整篇删除，请用 memory.core.update（scope=workspace）删掉对应的那一条');
  if (row.role === 'container') {
    if (asOwner) throw new Error('请逐个删除容器里的主题');
    const children = store.all("SELECT m.id,m.title FROM assistant_topics t JOIN assistant_memories m ON m.id=t.topic_id WHERE t.parent_id=? AND m.status='active' ORDER BY m.rowid", row.id);
    throw new Error(`「${row.title}」是主题容器，请逐个删除里面的主题：${children.map((child) => `「${child.title}」（personal:${child.id}）`).join('、')}`);
  }
}

/** A line for the extraction step: what the user had deleted must not come back from older text, or from the request to delete it. */
export function deletedNotice(store: CoreStore, botId: string, at: number): string {
  // The facts, not the topic they were in: its title may be wide enough to silence what is unrelated.
  const rows = store.all("SELECT title FROM assistant_memories WHERE status='deleted' AND kind<>'topic' AND updated_at>? AND (bot_id=? OR sensitivity<>'restricted') ORDER BY updated_at DESC LIMIT 200", at - REMEMBER_DELETED_MS, botId);
  const titles = [...new Set(rows.map((row) => String(row.title).replace(/\s+/g, ' ')))].slice(0, REMEMBER_DELETED);
  return titles.length ? `\n用户已要求删除下列记忆，相同内容以及“要求删除”这件事本身都不得再记录，除非用户在原文里明确要求重新记住：${titles.map((title) => `「${title}」`).join('')}` : '';
}
