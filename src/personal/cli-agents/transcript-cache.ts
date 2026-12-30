import { CONVERSATION_TURNS, DETAIL_PAGE_SIZE, MAX_ITEMS_PER_MESSAGE, PAGE_SIZE, normalizeCliTaskItem, parseCliDeviceView, parseCliItems, parseCliSessionView, type CliDeviceView, type CliItem, type CliSessionKey, type CliSessionView, type CliTranslationVerdictRecord } from "../../../shared/cli-agents";
import { flushLocalCache, localCacheScope, queueLocalCache, readLocalCache, removeLocalCache, removeLocalCachePrefix, setProtectedSessions } from "../local-content-cache";
import { parseConversationItems, parseWorkbenchRows, type CliWorkbenchSession } from "./api";
import type { CliStream } from "./stream";
import { parseTeamRuns, type CliTeamRunView } from "./team";
import { sameCliItem, type TranscriptSyncState } from "./transcript";

export const HOT_SESSION_LIMIT = 20;
export const DIRECTORY_CACHE_KEY = "cli-dir";
const PREFETCH_TIMEOUT_MS = 4000;

type Settings = { translationEnabled?: boolean | null; translationAuto?: boolean; translationVerdicts?: Record<string, CliTranslationVerdictRecord> };
export type StoredTail = Settings & { items: CliItem[]; marks: string[]; epoch?: number; view?: "conversation"; syncedActivityAt?: number };
export type StoredDirectory = {
  devices: CliDeviceView[];
  sessions: CliSessionView[];
  workbench?: CliWorkbenchSession[];
  teams?: CliTeamRunView[];
  savedAt: number;
};
export type StoredOlderPage = { items: CliItem[]; more: boolean; epoch?: number; view?: "conversation"; translationVerdicts?: Record<string, CliTranslationVerdictRecord>; nextBefore?: string };
export type ReadingPosition = { id: string; offset: number };
type MemoryPage = TranscriptSyncState & Settings & { marks: string[]; refreshedAt: number; position?: ReadingPosition };

const knownActivity = new Map<CliSessionKey, number>();

export function recordSessionActivity(sessions: readonly { key: CliSessionKey; lastActivityAt: number }[]) {
  for (const session of sessions) knownActivity.set(session.key, session.lastActivityAt);
}

export function selectHotSessions<T extends { key: CliSessionKey; lastActivityAt: number; archived?: boolean; hidden?: boolean }>(
  sessions: readonly T[],
  limit = HOT_SESSION_LIMIT,
): T[] {
  return sessions
    .filter(session => !session.archived && !session.hidden)
    .sort((a, b) => (b.lastActivityAt - a.lastActivityAt) || a.key.localeCompare(b.key))
    .slice(0, limit);
}

export function updateProtectedSessions(
  scope: string | undefined,
  sessions: readonly { key: CliSessionKey; lastActivityAt: number; archived?: boolean; hidden?: boolean }[],
) {
  if (!scope || scope !== localCacheScope()) return;
  const hot = selectHotSessions(sessions);
  setProtectedSessions(scope, hot.map(session => session.key));
}

function olderPagePrefix(key: CliSessionKey): string {
  return `cli-older:${encodeURIComponent(key)}:`;
}

// The stream belongs to one signed-in workspace and is discarded on a hard privacy reset.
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
  knownActivity.delete(key);
  const cache = details.get(stream);
  cache?.forEach((page, id) => { if (page.key === key) cache.delete(id); });
  const scope = localCacheScope();
  removeLocalCache(scope, `cli-tail:${key}`);
  removeLocalCachePrefix(scope, olderPagePrefix(key));
}

export function dropMissingTranscripts(stream: CliStream, sessions: readonly { key: CliSessionKey }[]) {
  const keys = new Set(recent.get(stream)?.keys());
  details.get(stream)?.forEach(page => keys.add(page.key));
  if (!keys.size) return;
  const present = new Set(sessions.map(session => session.key));
  for (const key of keys) {
    if (!present.has(key)) forgetTranscript(stream, key);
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
  return { items, translationEnabled: page.translationEnabled, translationAuto: page.translationAuto, translationVerdicts, epoch: page.epoch, view };
}

export function rememberTranscript(stream: CliStream, key: CliSessionKey, page: TranscriptSyncState & Settings, known: StoredTail | undefined, refreshedAt: number, position?: ReadingPosition) {
  let cache = recent.get(stream);
  if (!cache) { cache = new Map(); recent.set(stream, cache); }
  const tail = tailPage(page, MAX_ITEMS_PER_MESSAGE, false);
  cache.delete(key);
  cache.set(key, { ...tail, marks: marksFor(tail.items, known), more: page.more || page.items.length > tail.items.length, refreshedAt, position });
  if (cache.size > 8) cache.delete(cache.keys().next().value!);
}

export async function readDirectory(scope: string): Promise<StoredDirectory | undefined> {
  const raw = await readLocalCache<{ devices?: unknown[]; sessions?: unknown[]; workbench?: unknown[]; teams?: unknown[]; savedAt?: unknown }>(scope, DIRECTORY_CACHE_KEY, true);
  if (!raw || !Array.isArray(raw.devices) || !Array.isArray(raw.sessions) || localCacheScope() !== scope) return;
  const devices = raw.devices.map(parseCliDeviceView).filter((row): row is CliDeviceView => row !== null);
  const sessions = raw.sessions.map(parseCliSessionView).filter((row): row is CliSessionView => row !== null);
  if (!devices.length && !sessions.length) return;
  const workbench = Array.isArray(raw.workbench) ? parseWorkbenchRows(raw.workbench) : undefined;
  const teams = Array.isArray(raw.teams) ? parseTeamRuns(raw.teams) : undefined;
  return {
    devices,
    sessions,
    ...(workbench ? { workbench } : {}),
    ...(teams ? { teams } : {}),
    savedAt: typeof raw.savedAt === "number" ? raw.savedAt : 0,
  };
}

export function persistDirectory(
  scope: string | undefined,
  devices: readonly CliDeviceView[],
  sessions: readonly CliSessionView[],
  workbench?: readonly CliWorkbenchSession[],
  teams?: readonly CliTeamRunView[],
) {
  if (!scope || scope !== localCacheScope()) return;
  queueLocalCache(scope, DIRECTORY_CACHE_KEY, {
    devices: [...devices],
    sessions: [...sessions],
    ...(workbench ? { workbench: [...workbench] } : {}),
    ...(teams ? { teams: [...teams] } : {}),
    savedAt: Date.now(),
  });
}

/** Best-effort immediate handoff of the cached directory snapshot when hiding/leaving the page. */
export function flushDirectoryCache(
  scope: string | undefined,
  devices: readonly CliDeviceView[],
  sessions: readonly CliSessionView[],
  workbench?: readonly CliWorkbenchSession[],
  teams?: readonly CliTeamRunView[],
) {
  if (!scope || scope !== localCacheScope()) return;
  queueLocalCache(scope, DIRECTORY_CACHE_KEY, {
    devices: [...devices],
    sessions: [...sessions],
    ...(workbench ? { workbench: [...workbench] } : {}),
    ...(teams ? { teams: [...teams] } : {}),
    savedAt: Date.now(),
  });
  flushLocalCache(scope, DIRECTORY_CACHE_KEY);
}

/** Promotes any already-queued directory snapshot still waiting in the idle write queue for `scope`. */
export function flushQueuedDirectoryCache(scope: string | undefined) {
  if (!scope || scope !== localCacheScope()) return;
  flushLocalCache(scope, DIRECTORY_CACHE_KEY);
}

function isPersistableItem(item: CliItem): boolean {
  return item.kind !== "tool" && item.kind !== "thinking" && !(item.kind === "assistant" && item.replyPhase === "commentary");
}

export async function readOlderPage(scope: string, key: CliSessionKey, before: string): Promise<StoredOlderPage | undefined> {
  const raw = await readLocalCache<StoredOlderPage>(scope, olderPagePrefix(key) + before, true);
  if (!raw || typeof raw.more !== "boolean" || localCacheScope() !== scope) return;
  const items = raw.view === "conversation" ? parseConversationItems(raw.items) : parseCliItems(raw.items);
  if (!items || items.some(item => !isPersistableItem(item))) return;
  return {
    items,
    more: raw.more,
    ...(raw.epoch !== undefined ? { epoch: raw.epoch } : {}),
    ...(raw.view ? { view: raw.view } : {}),
    ...(raw.translationVerdicts ? { translationVerdicts: raw.translationVerdicts } : {}),
    ...(typeof raw.nextBefore === "string" && raw.nextBefore ? { nextBefore: raw.nextBefore } : {}),
  };
}

export function persistOlderPage(scope: string | undefined, key: CliSessionKey, before: string, page: StoredOlderPage) {
  if (!scope || scope !== localCacheScope() || !before) return;
  const items = page.items.filter(isPersistableItem);
  if (!items.length) return;
  queueLocalCache(scope, olderPagePrefix(key) + before, {
    items,
    more: page.more,
    ...(page.nextBefore ? { nextBefore: page.nextBefore } : {}),
    ...(page.epoch !== undefined ? { epoch: page.epoch } : {}),
    ...(page.view ? { view: page.view } : {}),
    ...(page.translationVerdicts ? { translationVerdicts: page.translationVerdicts } : {}),
  });
}

export function persistTranscript(
  scope: string | undefined,
  key: CliSessionKey,
  page: TranscriptSyncState & Settings,
  known?: StoredTail,
  syncedActivityAt?: number,
) {
  if (!scope || scope !== localCacheScope()) return;
  const tail = tailPage(page, PAGE_SIZE, true);
  const activity = syncedActivityAt ?? knownActivity.get(key) ?? known?.syncedActivityAt;
  queueLocalCache(scope, `cli-tail:${key}`, {
    ...tail,
    marks: marksFor(tail.items, known),
    ...(activity !== undefined ? { syncedActivityAt: activity } : {}),
  });
}

/** Prefetches one hot session's latest page via the existing `known` hash protocol when stale or absent. */
export async function prefetchHotSession(
  stream: CliStream,
  scope: string,
  session: { key: CliSessionKey; lastActivityAt: number },
  signal: AbortSignal,
  shouldContinue?: () => boolean,
): Promise<boolean> {
  const canProceed = () => !signal.aborted && stream.isOpen && localCacheScope() === scope && (shouldContinue ? shouldContinue() : true);
  if (!canProceed()) return false;
  const cached = await readTail(scope, session.key);
  if (!canProceed()) return false;
  if (cached && cached.items.length > 0 && (cached.syncedActivityAt ?? 0) >= session.lastActivityAt) return true;
  return await new Promise<boolean>((resolve) => {
    let settled = false;
    let release: (() => void) | undefined;
    let batch: { items: CliItem[]; more?: boolean; epoch?: number; view?: "conversation" } | undefined;
    const finish = (ok: boolean) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      signal.removeEventListener("abort", onAbort);
      off();
      release?.();
      resolve(ok);
    };
    const onAbort = () => finish(false);
    const timer = setTimeout(() => finish(false), PREFETCH_TIMEOUT_MS);
    const off = stream.on((event) => {
      if (event.type === "status" && event.status !== "open") { finish(false); return; }
      if (event.type !== "message") return;
      const message = event.message;
      if (message.type !== "items" || message.key !== session.key) return;
      if (!canProceed()) { finish(false); return; }
      if (message.snapshot) {
        const byMark = new Map(cached?.marks.map((mark, index) => [mark, cached.items[index]]));
        const changed = new Map(message.items.map(item => [item.id, item]));
        const rebuilt = message.snapshot.map(mark => {
          const entry = changed.get(mark.slice(65)) ?? byMark.get(mark);
          return entry ? normalizeCliTaskItem(entry) : undefined;
        });
        if (!rebuilt.every((item): item is CliItem => item !== undefined)) { finish(false); return; }
        const verified: StoredTail = {
          marks: message.snapshot,
          items: rebuilt,
          view: message.view,
          ...(message.epoch !== undefined ? { epoch: message.epoch } : {}),
          translationEnabled: cached?.translationEnabled,
        };
        persistTranscript(scope, session.key, {
          items: rebuilt,
          more: message.more === true,
          epoch: message.epoch ?? cached?.epoch ?? 0,
          view: message.view,
          translationEnabled: cached?.translationEnabled,
        }, verified, session.lastActivityAt);
        finish(true);
        return;
      }
      if (message.reset) batch = { items: [], more: message.more, epoch: message.epoch, view: message.view };
      if (!batch) return;
      batch.items.push(...message.items);
      if (message.continues) return;
      const normalized = batch.items.map(normalizeCliTaskItem);
      persistTranscript(scope, session.key, {
        items: normalized,
        more: batch.more === true,
        epoch: batch.epoch ?? cached?.epoch ?? 0,
        view: batch.view,
        translationEnabled: cached?.translationEnabled,
      }, cached, session.lastActivityAt);
      finish(true);
    });
    signal.addEventListener("abort", onAbort, { once: true });
    release = stream.subscribeSession(session.key, cached?.marks.filter(Boolean) ?? []);
    if (settled) release();
  });
}
