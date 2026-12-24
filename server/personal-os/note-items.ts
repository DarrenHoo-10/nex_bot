import type { FileEntry } from '@earendil-works/pi-coding-agent';
import type { ProjectionStore } from './projection.ts';
import { CoreStore, id, now, type Row } from './store.ts';
import { tokens } from './token-estimate.ts';
import { maskText, type MaskEntry } from '../../shared/secrets.ts';

export type NoteKind = 'rule' | 'open' | 'fact';
export const NOTE_KINDS: readonly NoteKind[] = ['rule', 'open', 'fact'];
export const NOTE_ITEM_MAX_CHARS = 1000;
export const NOTE_REASON_MAX_CHARS = 500;
export const NOTE_SOURCE_MAX_CHARS = 200;
export const NOTE_REMINDER_TOKENS = 3000;
export const LEGACY_NOTE_PREFIX = '升级前的整篇笔记，更新时请把仍有效的要求和未完成事项拆成单独条目，再删掉本条';

export type NoteChange =
  | { op: 'add'; kind: NoteKind; text: string; source?: string }
  | { op: 'edit'; id: string; text: string; source?: string }
  | { op: 'remove'; id: string; reason: string; source?: string };

export interface NoteItem {
  conversationId: string;
  id: string;
  seq: number;
  botId: string;
  kind: NoteKind;
  text: string;
  source: string | null;
  taskId: string;
  createdAt: number;
  updatedAt: number;
}

const KIND_PREFIX: Record<NoteKind, string> = { rule: 'r', open: 'o', fact: 'f' };
const KIND_HEADING: Record<NoteKind, string> = { rule: '要求', open: '没做完', fact: '已知' };
const SOURCE_REF_RE = /^(message|entry):[\w-]{1,100}$/;

export const LEGACY_WRITE_EXAMPLE =
  'memory.write(scope="context", changes=[' +
  '{"op":"add","kind":"rule","text":"不要自动部署","source":"message:<id>"},' +
  '{"op":"add","kind":"open","text":"待确认发布时间"},' +
  '{"op":"edit","id":"f1","text":"更新后的事实"},' +
  '{"op":"remove","id":"o2","reason":"已完成"}' +
  '])';

export const noteItemsSchema = `
CREATE TABLE IF NOT EXISTS conversation_note_items (
  conversation_id TEXT NOT NULL,
  id TEXT NOT NULL,
  seq INTEGER NOT NULL CHECK(seq > 0),
  bot_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('rule','open','fact')),
  text TEXT NOT NULL,
  source TEXT,
  task_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  deleted_at INTEGER,
  delete_reason TEXT,
  deleted_by_task_id TEXT,
  delete_source TEXT,
  PRIMARY KEY (conversation_id, id),
  UNIQUE (conversation_id, seq)
) STRICT;
CREATE INDEX IF NOT EXISTS conversation_note_items_conv ON conversation_note_items(conversation_id, deleted_at, seq);
CREATE INDEX IF NOT EXISTS conversation_note_items_bot ON conversation_note_items(bot_id);
CREATE INDEX IF NOT EXISTS conversation_note_items_task ON conversation_note_items(task_id);
CREATE INDEX IF NOT EXISTS conversation_note_items_deleted_task ON conversation_note_items(deleted_by_task_id) WHERE deleted_by_task_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS conversation_note_item_history (
  id TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL,
  item_id TEXT NOT NULL,
  bot_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('rule','open','fact')),
  text TEXT NOT NULL,
  source TEXT,
  task_id TEXT NOT NULL,
  edited_by_task_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  archived_at INTEGER NOT NULL,
  FOREIGN KEY (conversation_id, item_id) REFERENCES conversation_note_items(conversation_id, id) ON DELETE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS conversation_note_item_history_item ON conversation_note_item_history(conversation_id, item_id, archived_at);
CREATE INDEX IF NOT EXISTS conversation_note_item_history_bot ON conversation_note_item_history(bot_id);
CREATE INDEX IF NOT EXISTS conversation_note_item_history_task ON conversation_note_item_history(task_id);
CREATE INDEX IF NOT EXISTS conversation_note_item_history_editor ON conversation_note_item_history(edited_by_task_id);
CREATE TABLE IF NOT EXISTS conversation_note_counters (
  conversation_id TEXT PRIMARY KEY,
  bot_id TEXT NOT NULL,
  next_seq INTEGER NOT NULL CHECK(next_seq >= 1)
) STRICT;
CREATE INDEX IF NOT EXISTS conversation_note_counters_bot ON conversation_note_counters(bot_id);
`;

function toNoteItem(row: Row): NoteItem {
  return {
    conversationId: String(row.conversation_id),
    id: String(row.id),
    seq: Number(row.seq),
    botId: String(row.bot_id),
    kind: row.kind as NoteKind,
    text: String(row.text),
    source: row.source == null ? null : String(row.source),
    taskId: String(row.task_id),
    createdAt: Number(row.created_at),
    updatedAt: Number(row.updated_at),
  };
}

export function listActiveNoteItems(store: CoreStore, conversationId: string): NoteItem[] {
  return store
    .all(
      'SELECT conversation_id,id,seq,bot_id,kind,text,source,task_id,created_at,updated_at FROM conversation_note_items WHERE conversation_id=? AND deleted_at IS NULL ORDER BY seq ASC',
      conversationId,
    )
    .map(toNoteItem);
}

export function listActiveRuleItems(store: CoreStore, conversationId: string): NoteItem[] {
  return store
    .all(
      "SELECT conversation_id,id,seq,bot_id,kind,text,source,task_id,created_at,updated_at FROM conversation_note_items WHERE conversation_id=? AND kind='rule' AND deleted_at IS NULL ORDER BY seq ASC",
      conversationId,
    )
    .map(toNoteItem);
}

function formatLine(item: Pick<NoteItem, 'id' | 'text' | 'source'>): string {
  return `- [${item.id}] ${item.text}${item.source ? `（出处：${item.source}）` : ''}`;
}

/** Shared formatter for working notes: grouped by 要求 / 没做完 / 已知 with rule first, never truncated. */
export function formatNoteItemList(items: readonly NoteItem[], includeReminder = true): string | null {
  if (!items.length) return null;
  const sections: string[] = [];
  for (const kind of NOTE_KINDS) {
    const group = items.filter((item) => item.kind === kind);
    if (!group.length) continue;
    sections.push(`${KIND_HEADING[kind]}：\n${group.map(formatLine).join('\n')}`);
  }
  if (!sections.length) return null;
  const body = sections.join('\n');
  if (includeReminder && tokens(body) > NOTE_REMINDER_TOKENS) {
    return `${body}\n（提醒：当前工作笔记已超过 ${NOTE_REMINDER_TOKENS} Token，请用 memory.write(scope="context") 删掉已过时或已完成的 open 和 fact 条目。）`;
  }
  return body;
}

export function formatWorkingNote(
  store: CoreStore,
  conversationId: string | null | undefined,
  options?: { includeReminder?: boolean },
): string | null {
  if (!conversationId) return null;
  return formatNoteItemList(listActiveNoteItems(store, conversationId), options?.includeReminder ?? true);
}

export function formatRuleItems(store: CoreStore, conversationId: string | null | undefined): string | null {
  if (!conversationId) return null;
  const rules = listActiveRuleItems(store, conversationId);
  if (!rules.length) return null;
  return rules.map(formatLine).join('\n');
}

function allocateShortId(store: CoreStore, conversationId: string, botId: string, kind: NoteKind): { seq: number; id: string } {
  const existing = store.get('SELECT next_seq FROM conversation_note_counters WHERE conversation_id=?', conversationId);
  const seq = existing ? Number(existing.next_seq) : 1;
  if (existing) {
    store.run('UPDATE conversation_note_counters SET next_seq=? WHERE conversation_id=?', seq + 1, conversationId);
  } else {
    store.insert('conversation_note_counters', { conversation_id: conversationId, bot_id: botId, next_seq: seq + 1 });
  }
  return { seq, id: `${KIND_PREFIX[kind]}${seq}` };
}

function isUserProjectionEntry(store: CoreStore, conversationId: string, entry: FileEntry): boolean {
  if (entry.type === 'message') {
    return entry.message.role === 'user';
  }
  if (entry.type === 'custom_message' && entry.customType === 'nex.input') {
    const inputId = (entry.details as { inputId?: unknown } | undefined)?.inputId;
    if (typeof inputId !== 'string' || !inputId) return false;
    const input = store.get(
      `SELECT content_json FROM conversation_inputs
       WHERE id=? AND conversation_id=?
         AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=conversation_inputs.task_id)`,
      inputId,
      conversationId,
    );
    if (!input) return false;
    try {
      const payload = JSON.parse(String(input.content_json)) as { role?: unknown; text?: unknown };
      return payload.role !== 'system' && payload.text !== '[已遗忘]';
    } catch {
      return false;
    }
  }
  if (entry.type === 'custom_message' && entry.customType === 'nex.history') {
    try {
      const payload = JSON.parse(String(entry.content)) as { role?: unknown; content?: unknown };
      return payload.role === 'user' && payload.content !== '[已遗忘]';
    } catch {
      return false;
    }
  }
  return false;
}

/** Validates that `ref` points to a real, unforgotten user message in this conversation (message:<id> or entry:<id>). */
export function verifyConversationUserSource(
  store: CoreStore,
  projection: ProjectionStore,
  conversationId: string,
  botId: string,
  ref: unknown,
): string {
  if (typeof ref !== 'string' || !SOURCE_REF_RE.test(ref.trim())) {
    throw new Error('rule 条目必须提供本会话真实用户消息的出处 source（message:<id> 或 entry:<id>）');
  }
  const normalized = ref.trim();
  if (normalized.startsWith('message:')) {
    const messageId = normalized.slice(8);
    const row = store.get(
      `SELECT id FROM visible_agent_messages
       WHERE id=? AND bot_id=? AND conversation_id=? AND role='user' AND content<>'[已遗忘]'
         AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=visible_agent_messages.task_id)`,
      messageId,
      botId,
      conversationId,
    );
    if (!row) {
      throw new Error(`出处 ${normalized} 不存在、不是本会话的用户消息或已遗忘`);
    }
    return normalized;
  }
  const entryId = normalized.slice(6);
  const sessions = store.all('SELECT id FROM runtime_sessions WHERE conversation_id=?', conversationId);
  for (const session of sessions) {
    const entry = projection.entry(String(session.id), entryId);
    if (entry && isUserProjectionEntry(store, conversationId, entry)) {
      return normalized;
    }
  }
  throw new Error(`出处 ${normalized} 不存在、不是本会话的用户消息或已遗忘`);
}

function optionalSource(raw: unknown): string | null {
  if (raw === undefined || raw === null || raw === '') return null;
  if (typeof raw !== 'string') throw new Error('source 须为字符串');
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.length > NOTE_SOURCE_MAX_CHARS) {
    throw new Error(`source 长度不能超过 ${NOTE_SOURCE_MAX_CHARS} 字`);
  }
  return trimmed;
}

function requireNoteText(raw: unknown): string {
  if (typeof raw !== 'string') throw new Error('正文 text 须为非空字符串');
  const trimmed = raw.trim();
  if (!trimmed) throw new Error('正文 text 不能为空');
  if (trimmed.length > NOTE_ITEM_MAX_CHARS) {
    throw new Error(`单条工作笔记正文不能超过 ${NOTE_ITEM_MAX_CHARS} 字（当前 ${trimmed.length} 字），请精简或拆成多条`);
  }
  return trimmed;
}

function requireReason(raw: unknown): string {
  if (typeof raw !== 'string') throw new Error('删除条目必须提供原因 reason');
  const trimmed = raw.trim();
  if (!trimmed) throw new Error('删除条目必须提供原因 reason');
  if (trimmed.length > NOTE_REASON_MAX_CHARS) {
    throw new Error(`删除原因 reason 不能超过 ${NOTE_REASON_MAX_CHARS} 字`);
  }
  return trimmed;
}

function missingItemError(itemId: string, existingBefore: readonly NoteItem[], alreadyDeleted: boolean): Error {
  const list = formatNoteItemList(existingBefore, false);
  const summary = list ? `当前有效条目：\n${list}` : '当前没有有效条目。';
  return new Error(`条目 ${itemId} ${alreadyDeleted ? '已被删除' : '不存在'}。${summary}`);
}

/**
 * Applies `memory.write(scope="context", changes=[...])` atomically inside one transaction.
 * Rejects legacy `content` payloads with a concrete example of the new `changes` syntax.
 */
export function applyModelNoteChanges(
  store: CoreStore,
  projection: ProjectionStore,
  params: {
    conversationId: string;
    botId: string;
    taskId: string;
    args: Record<string, unknown>;
    canMutateRule: boolean;
  },
) {
  const { conversationId, botId, taskId, args, canMutateRule } = params;
  if (args.content !== undefined) {
    throw new Error(
      `工作笔记已改为逐条更新，不再支持传 content 整篇覆盖或 expectedVersion。请改传 changes 数组，例如：\n${LEGACY_WRITE_EXAMPLE}`,
    );
  }
  if (!Array.isArray(args.changes) || args.changes.length === 0) {
    throw new Error(
      `工作笔记更新必须提供非空数组 changes（不再使用 content 或 expectedVersion）。示例：\n${LEGACY_WRITE_EXAMPLE}`,
    );
  }
  const changes: unknown[] = args.changes;

  const snapshotBefore = listActiveNoteItems(store, conversationId);
  const added: string[] = [];
  const edited: string[] = [];
  const removed: string[] = [];

  store.transaction(() => {
    for (let index = 0; index < changes.length; index++) {
      const raw = changes[index];
      if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
        throw new Error(`changes[${index}] 须为对象`);
      }
      const change = raw as Record<string, unknown>;
      const op = change.op;
      if (op === 'add') {
        const kind = change.kind;
        if (kind !== 'rule' && kind !== 'open' && kind !== 'fact') {
          throw new Error(`changes[${index}] 的 kind 须为 rule、open 或 fact`);
        }
        const body = requireNoteText(change.text);
        const source =
          kind === 'rule'
            ? verifyConversationUserSource(store, projection, conversationId, botId, change.source)
            : optionalSource(change.source);
        const allocated = allocateShortId(store, conversationId, botId, kind);
        const ts = now();
        store.insert('conversation_note_items', {
          conversation_id: conversationId,
          id: allocated.id,
          seq: allocated.seq,
          bot_id: botId,
          kind,
          text: body,
          source,
          task_id: taskId,
          created_at: ts,
          updated_at: ts,
          deleted_at: null,
          delete_reason: null,
          deleted_by_task_id: null,
          delete_source: null,
        });
        added.push(allocated.id);
      } else if (op === 'edit') {
        const targetId = typeof change.id === 'string' ? change.id.trim() : '';
        if (!targetId) throw new Error(`changes[${index}] 缺少条目编号 id`);
        const existing = store.get(
          'SELECT * FROM conversation_note_items WHERE conversation_id=? AND id=?',
          conversationId,
          targetId,
        );
        if (!existing || existing.deleted_at !== null) {
          throw missingItemError(targetId, snapshotBefore, Boolean(existing));
        }
        const kind = existing.kind as NoteKind;
        if (kind === 'rule' && !canMutateRule) {
          throw new Error('修改或删除 rule 仅限主人的 NexBot 私聊；当前渠道请新增一条 rule，两条冲突时以较新的为准');
        }
        const body = requireNoteText(change.text);
        const source =
          kind === 'rule'
            ? verifyConversationUserSource(store, projection, conversationId, botId, change.source)
            : change.source === undefined
              ? (existing.source == null ? null : String(existing.source))
              : optionalSource(change.source);
        const ts = Math.max(now(), Number(existing.updated_at) + 1);
        store.insert('conversation_note_item_history', {
          id: id(),
          conversation_id: conversationId,
          item_id: targetId,
          bot_id: botId,
          kind,
          text: String(existing.text),
          source: existing.source == null ? null : String(existing.source),
          task_id: String(existing.task_id),
          edited_by_task_id: taskId,
          created_at: Number(existing.updated_at),
          archived_at: ts,
        });
        store.run(
          'UPDATE conversation_note_items SET text=?,source=?,task_id=?,updated_at=? WHERE conversation_id=? AND id=?',
          body,
          source,
          taskId,
          ts,
          conversationId,
          targetId,
        );
        edited.push(targetId);
      } else if (op === 'remove') {
        const targetId = typeof change.id === 'string' ? change.id.trim() : '';
        if (!targetId) throw new Error(`changes[${index}] 缺少条目编号 id`);
        const existing = store.get(
          'SELECT * FROM conversation_note_items WHERE conversation_id=? AND id=?',
          conversationId,
          targetId,
        );
        if (!existing || existing.deleted_at !== null) {
          throw missingItemError(targetId, snapshotBefore, Boolean(existing));
        }
        const kind = existing.kind as NoteKind;
        if (kind === 'rule' && !canMutateRule) {
          throw new Error('修改或删除 rule 仅限主人的 NexBot 私聊；当前渠道请新增一条 rule，两条冲突时以较新的为准');
        }
        const reason = requireReason(change.reason);
        const source =
          kind === 'rule'
            ? verifyConversationUserSource(store, projection, conversationId, botId, change.source)
            : optionalSource(change.source);
        const ts = Math.max(now(), Number(existing.updated_at) + 1);
        store.run(
          'UPDATE conversation_note_items SET deleted_at=?,delete_reason=?,deleted_by_task_id=?,delete_source=?,updated_at=? WHERE conversation_id=? AND id=?',
          ts,
          reason,
          taskId,
          source,
          ts,
          conversationId,
          targetId,
        );
        removed.push(targetId);
      } else {
        throw new Error(`changes[${index}] 的 op 须为 add、edit 或 remove`);
      }
    }
  });

  const active = listActiveNoteItems(store, conversationId);
  const formatted = formatNoteItemList(active, false);
  const overReminder = formatted ? tokens(formatted) > NOTE_REMINDER_TOKENS : false;
  return {
    saved: true,
    added,
    edited,
    removed,
    items: active.map((item) => ({
      id: item.id,
      kind: item.kind,
      text: item.text,
      ...(item.source ? { source: item.source } : {}),
    })),
    ...(overReminder
      ? { notice: `当前工作笔记已超过 ${NOTE_REMINDER_TOKENS} Token，请及时删掉过时的 open 和 fact 条目。` }
      : {}),
  };
}

/** Lenient parser for summarizer `noteChanges`: invalid individual items are dropped without failing compaction. */
export function parseNoteChanges(raw: unknown): NoteChange[] {
  if (!Array.isArray(raw)) return [];
  const parsed: NoteChange[] = [];
  for (const item of raw) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const entry = item as Record<string, unknown>;
    const op = entry.op;
    const source =
      typeof entry.source === 'string' && entry.source.trim() && entry.source.trim().length <= NOTE_SOURCE_MAX_CHARS
        ? entry.source.trim()
        : undefined;
    if (op === 'add') {
      const kind = entry.kind;
      if (kind !== 'rule' && kind !== 'open' && kind !== 'fact') continue;
      if (typeof entry.text !== 'string') continue;
      const body = entry.text.trim();
      if (!body || body.length > NOTE_ITEM_MAX_CHARS) continue;
      parsed.push({ op: 'add', kind, text: body, ...(source ? { source } : {}) });
    } else if (op === 'edit') {
      if (typeof entry.id !== 'string' || !entry.id.trim()) continue;
      if (typeof entry.text !== 'string') continue;
      const body = entry.text.trim();
      if (!body || body.length > NOTE_ITEM_MAX_CHARS) continue;
      parsed.push({ op: 'edit', id: entry.id.trim(), text: body, ...(source ? { source } : {}) });
    } else if (op === 'remove') {
      if (typeof entry.id !== 'string' || !entry.id.trim()) continue;
      if (typeof entry.reason !== 'string') continue;
      const reason = entry.reason.trim();
      if (!reason || reason.length > NOTE_REASON_MAX_CHARS) continue;
      parsed.push({ op: 'remove', id: entry.id.trim(), reason, ...(source ? { source } : {}) });
    }
  }
  return parsed;
}

export function maskNoteChanges(changes: readonly NoteChange[], mask: readonly MaskEntry[]): NoteChange[] {
  if (!mask.length || !changes.length) return [...changes];
  return changes.map((change) => {
    if (change.op === 'add') {
      return { ...change, text: maskText(change.text, mask).text };
    }
    if (change.op === 'edit') {
      return { ...change, text: maskText(change.text, mask).text };
    }
    return { ...change, reason: maskText(change.reason, mask).text };
  });
}

/**
 * Computes the set of real user-input `entry:<id>` refs that appeared in the summarizer's `资料`.
 */
export function summarizerUserEntryRefs(
  store: CoreStore,
  conversationId: string,
  sourceItems: readonly { ref?: unknown; role?: unknown }[],
  entries: readonly FileEntry[] | undefined,
  known: ReadonlySet<string>,
): Set<string> {
  const byId = new Map<string, FileEntry>();
  for (const entry of entries ?? []) {
    if (entry.type !== 'session') byId.set(entry.id, entry);
  }
  const refs = new Set<string>();
  for (const item of sourceItems) {
    if (item.role !== 'user' || typeof item.ref !== 'string' || !item.ref.startsWith('entry:')) continue;
    const entryId = item.ref.slice(6);
    if (!known.has(entryId)) continue;
    const entry = byId.get(entryId);
    if (entry && !isUserProjectionEntry(store, conversationId, entry)) continue;
    refs.add(item.ref);
  }
  return refs;
}

/**
 * Applies summarizer `noteChanges` item by item inside the caller's transaction:
 * - Can add rule/open/fact; adding rule requires `source` in `validUserEntryRefs` (`entry:<id>` from input).
 * - Can edit/remove open and fact only; editing/removing rule is ignored.
 * - Items modified by the model after `snapshotUpdatedAt` are skipped so the model's write wins.
 * - Any single invalid change is dropped without failing the compaction.
 */
export function applySummarizerNoteChanges(
  store: CoreStore,
  params: {
    conversationId: string;
    botId: string;
    owner: string;
    changes: readonly NoteChange[];
    snapshotUpdatedAt: ReadonlyMap<string, number>;
    validUserEntryRefs: ReadonlySet<string>;
  },
): number {
  const { conversationId, botId, owner, changes, snapshotUpdatedAt, validUserEntryRefs } = params;
  if (!changes.length) return 0;
  const expectedTimes = new Map(snapshotUpdatedAt);
  let applied = 0;

  for (const change of changes) {
    if (change.op === 'add') {
      const body = change.text.trim();
      if (!body || body.length > NOTE_ITEM_MAX_CHARS) continue;
      if (change.kind === 'rule') {
        if (!change.source || !validUserEntryRefs.has(change.source)) continue;
      }
      const allocated = allocateShortId(store, conversationId, botId, change.kind);
      const ts = now();
      store.insert('conversation_note_items', {
        conversation_id: conversationId,
        id: allocated.id,
        seq: allocated.seq,
        bot_id: botId,
        kind: change.kind,
        text: body,
        source: change.source ?? null,
        task_id: owner,
        created_at: ts,
        updated_at: ts,
        deleted_at: null,
        delete_reason: null,
        deleted_by_task_id: null,
        delete_source: null,
      });
      expectedTimes.set(allocated.id, ts);
      applied++;
    } else if (change.op === 'edit') {
      const body = change.text.trim();
      if (!body || body.length > NOTE_ITEM_MAX_CHARS) continue;
      const expected = expectedTimes.get(change.id);
      if (expected === undefined) continue;
      const existing = store.get(
        'SELECT * FROM conversation_note_items WHERE conversation_id=? AND id=? AND deleted_at IS NULL',
        conversationId,
        change.id,
      );
      if (!existing || existing.kind === 'rule' || Number(existing.updated_at) !== expected) continue;
      const ts = Math.max(now(), Number(existing.updated_at) + 1);
      store.insert('conversation_note_item_history', {
        id: id(),
        conversation_id: conversationId,
        item_id: change.id,
        bot_id: botId,
        kind: String(existing.kind),
        text: String(existing.text),
        source: existing.source == null ? null : String(existing.source),
        task_id: String(existing.task_id),
        edited_by_task_id: owner,
        created_at: Number(existing.updated_at),
        archived_at: ts,
      });
      store.run(
        'UPDATE conversation_note_items SET text=?,source=?,task_id=?,updated_at=? WHERE conversation_id=? AND id=? AND updated_at=?',
        body,
        change.source ?? (existing.source == null ? null : String(existing.source)),
        owner,
        ts,
        conversationId,
        change.id,
        expected,
      );
      expectedTimes.set(change.id, ts);
      applied++;
    } else if (change.op === 'remove') {
      const reason = change.reason.trim();
      if (!reason || reason.length > NOTE_REASON_MAX_CHARS) continue;
      const expected = expectedTimes.get(change.id);
      if (expected === undefined) continue;
      const existing = store.get(
        'SELECT * FROM conversation_note_items WHERE conversation_id=? AND id=? AND deleted_at IS NULL',
        conversationId,
        change.id,
      );
      if (!existing || existing.kind === 'rule' || Number(existing.updated_at) !== expected) continue;
      const ts = Math.max(now(), Number(existing.updated_at) + 1);
      store.run(
        'UPDATE conversation_note_items SET deleted_at=?,delete_reason=?,deleted_by_task_id=?,delete_source=?,updated_at=? WHERE conversation_id=? AND id=? AND updated_at=?',
        ts,
        reason,
        owner,
        change.source ?? null,
        ts,
        conversationId,
        change.id,
        expected,
      );
      expectedTimes.delete(change.id);
      applied++;
    }
  }

  return applied;
}

/** Permanently deletes every note item and pre-edit revision written (or removed) by a forgotten task. */
export function deleteNotesForTask(store: CoreStore, taskId: string) {
  store.run('DELETE FROM conversation_note_item_history WHERE task_id=? OR edited_by_task_id=?', taskId, taskId);
  store.run('DELETE FROM conversation_note_items WHERE task_id=? OR deleted_by_task_id=?', taskId, taskId);
}

/** Permanently deletes all note items, pre-edit history and counters of an assistant. */
export function deleteNotesForBot(store: CoreStore, botId: string) {
  store.run('DELETE FROM conversation_note_item_history WHERE bot_id=?', botId);
  store.run('DELETE FROM conversation_note_items WHERE bot_id=?', botId);
  store.run('DELETE FROM conversation_note_counters WHERE bot_id=?', botId);
}

/** Permanently deletes all note items, pre-edit history and counters of a single conversation. */
export function deleteNotesForConversation(store: CoreStore, conversationId: string) {
  store.run('DELETE FROM conversation_note_item_history WHERE conversation_id=?', conversationId);
  store.run('DELETE FROM conversation_note_items WHERE conversation_id=?', conversationId);
  store.run('DELETE FROM conversation_note_counters WHERE conversation_id=?', conversationId);
}

/** Permanently deletes all note items, pre-edit history and counters for conversations matching a SQL subquery. */
export function deleteNotesForConversations(store: CoreStore, conversationsSubquery: string, ...params: Array<string | number | null>) {
  store.run(`DELETE FROM conversation_note_item_history WHERE conversation_id IN (${conversationsSubquery})`, ...params);
  store.run(`DELETE FROM conversation_note_items WHERE conversation_id IN (${conversationsSubquery})`, ...params);
  store.run(`DELETE FROM conversation_note_counters WHERE conversation_id IN (${conversationsSubquery})`, ...params);
}
