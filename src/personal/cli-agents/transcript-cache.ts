import { CONVERSATION_TURNS, DETAIL_PAGE_SIZE, MAX_ITEMS_PER_MESSAGE, PAGE_SIZE, parseCliItems, type CliItem, type CliSessionKey, type CliTranslationVerdictRecord } from "../../../shared/cli-agents";
import { localCacheScope, queueLocalCache, readLocalCache, removeLocalCache } from "../local-content-cache";
import { parseConversationItems } from "./api";
import type { CliStream } from "./stream";
import { sameCliItem, type TranscriptSyncState } from "./transcript";

type Settings = { translationEnabled?: boolean | null; translationVerdicts?: Record<string, CliTranslationVerdictRecord> };
export type StoredTail = Settings & { items: CliItem[]; marks: string[]; epoch?: number; view?: "conversation" };
export type ReadingPosition = { id: string; offset: number };
type MemoryPage = TranscriptSyncState & Settings & { marks: string[]; refreshedAt: number; position?: ReadingPosition };

// The stream is owned by one login + Core/boot/privacy generation, never by a global session ID.
const recent = new WeakMap<CliStream, Map<CliSessionKey, MemoryPage>>();

// Execution records can contain command input and output. Never persist them or
// use a record belonging to a different login, session, rewind, or turn.
export type DetailPage = { items: CliItem[]; more: boolean; revision: string };
const details = new WeakMap<CliStream, Map<string, DetailPage & { key: CliSessionKey }>>();
export function cachedDetails(stream: CliStream, key: CliSessionKey, epoch: number, turnId: string): DetailPage | undefined {
  return details.get(stream)?.get(JSON.stringify([key, epoch, turnId]));
}
export function rememberDetails(stream: CliStream, key: CliSessionKey, epoch: number, turnId: string, page: DetailPage) {
  let cache = details.get(stream);
  if (!cache) { cache = new Map(); details.set(stream, cache); }
  const id = JSON.stringify([key, epoch, turnId]);
  cache.delete(id);
  const limit = DETAIL_PAGE_SIZE * 2;
  cache.set(id, { ...page, key, items: page.items.slice(-limit), more: page.more || page.items.length > limit });
  if (cache.size > 8) cache.delete(cache.keys().next().value!);
}

export function cachedTranscript(stream: CliStream, key: CliSessionKey) {
  return recent.get(stream)?.get(key);
}

export function forgetTranscript(stream: CliStream, key: CliSessionKey) {
  recent.get(stream)?.delete(key);
  const cache = details.get(stream);
  cache?.forEach((page, id) => { if (page.key === key) cache.delete(id); });
  removeLocalCache(localCacheScope(), `cli-tail:${key}`);
}

export function dropMissingTranscripts(stream: CliStream, sessions: readonly { key: CliSessionKey }[]) {
  const keys = new Set(recent.get(stream)?.keys());
  details.get(stream)?.forEach(page => keys.add(page.key));
  for (const key of keys) {
    if (!sessions.some(session => session.key === key)) forgetTranscript(stream, key);
  }
}

export async function readTail(scope: string, key: CliSessionKey): Promise<StoredTail | undefined> {
  const tail = await readLocalCache<StoredTail>(scope, `cli-tail:${key}`, true);
  if (!tail || !Array.isArray(tail.marks) || localCacheScope() !== scope) return;
  const items = tail.view === "conversation" ? parseConversationItems(tail.items) : parseCliItems(tail.items);
  if (!items || items.length !== tail.marks.length || items.some(item => item.kind === "tool" || item.kind === "thinking")) return;
  if (!tail.marks.every((mark, i) => typeof mark === "string" && (!mark || (mark.length <= 512 && /^[a-f0-9]{64}:/.test(mark) && mark.slice(65) === items[i].id)))) return;
  return { ...tail, items };
}

// Only a server snapshot certifies a mark. A delta can change an item without changing its ID.
function marksFor(items: CliItem[], known?: StoredTail): string[] {
  const indices = new Map(known?.items.map((item, index) => [item.id, index]));
  return items.map(item => {
    const i = indices.get(item.id);
    return i !== undefined && known && sameCliItem(known.items[i], item) ? known.marks[i] : "";
  });
}

function tailPage(page: TranscriptSyncState & Settings, limit: number, disk: boolean) {
  // Memory keeps the loaded conversation (including reading anchors). The disk
  // preview keeps its newest page, never a slice through a multi-message turn.
  let start = Math.max(0, page.items.length - limit);
  const view = page.view ?? (page.items[0]?.turnId ? "conversation" as const : undefined);
  if (view === "conversation") {
    start = 0;
    if (disk) {
      let turns = 0;
      for (let i = page.items.length - 1; i >= 0; i--) {
        if (page.items[i]!.turnInfo && ++turns === CONVERSATION_TURNS) { start = i; break; }
      }
    }
  }
  const last = page.items.slice(start);
  const items = disk ? last.filter(item => item.kind !== "tool" && item.kind !== "thinking" &&
    !(item.kind === "assistant" && item.replyPhase === "commentary")) : last;
  const translationVerdicts: Record<string, CliTranslationVerdictRecord> = {};
  for (const item of items) {
    const verdict = page.translationVerdicts?.[item.id];
    if (verdict) translationVerdicts[item.id] = verdict;
  }
  return { items, translationEnabled: page.translationEnabled, translationVerdicts, epoch: page.epoch, view };
}

export function rememberTranscript(stream: CliStream, key: CliSessionKey, page: TranscriptSyncState & Settings, known: StoredTail | undefined, refreshedAt: number, position?: ReadingPosition) {
  let cache = recent.get(stream);
  if (!cache) { cache = new Map(); recent.set(stream, cache); }
  const tail = tailPage(page, MAX_ITEMS_PER_MESSAGE, false);
  cache.delete(key);
  cache.set(key, { ...tail, marks: marksFor(tail.items, known), more: page.more || page.items.length > tail.items.length, refreshedAt, position });
  if (cache.size > 8) cache.delete(cache.keys().next().value!);
}

export function persistTranscript(scope: string | undefined, key: CliSessionKey, page: TranscriptSyncState & Settings, known?: StoredTail) {
  if (!scope || scope !== localCacheScope()) return;
  const tail = tailPage(page, PAGE_SIZE, true);
  queueLocalCache(scope, `cli-tail:${key}`, { ...tail, marks: marksFor(tail.items, known) });
}
