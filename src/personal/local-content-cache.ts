import type { State } from "./api";
import { isPrivacyUpdate, syncWorkspaceId } from "./workspace-sync";

type Row = { key: string; scope: string; size: number; used: number; value: unknown };
type Write = { scope: string; key: string; value: unknown };
type ScheduledHandle =
  | { kind: "idle"; id: number }
  | { kind: "timeout"; id: ReturnType<typeof setTimeout> }
  | { kind: "urgent" };
const maxPreviewEntry = 2 * 1024 * 1024;
const maxNexAgentSessions = 200;
const maxQueued = 48;
const readTimeoutMs = 400;
const touchIntervalMs = 60_000;
const evictEveryWrites = 8;
const evictIntervalMs = 15_000;
const evictTrailingDelayMs = 5_000;
const idleWriteTimeoutMs = 1_500;
const fallbackWriteDelayMs = 250;
const lastScopeStorageKey = "nexbot.cacheScope.v1";
const dirtyEvictStorageKey = "nexbot.cacheEvictDirty.v1";
// IndexedDB writes are deferred and can be unavailable during the handoff to the server echo.
const sentPreviews = new Map<string, Blob>();
const protectedSessions = new Set<string>();
const pendingTouches = new Set<string>();
const lastTouchMs = new Map<string, number>();
let store: Promise<IDBDatabase | undefined> | undefined;
let active: string | undefined;
let authorization: { sync: State["sync"]; sessionId: string; agentScope: string } | undefined;
let generation = 0;
let scheduled: ScheduledHandle | undefined;
let urgentFlushGen: number | undefined;
let urgentPriorityFullKey: string | undefined;
let evictTimer: ReturnType<typeof setTimeout> | undefined;
let writing = false;
let queue: Write[] = [];
let inFlightWrite: Write | undefined;
let cleanup = false;
let needsEvict = false;
let evictRequested = false;
let agentWritesSinceEvict = 0;
let lastEvictAt = 0;

function database() {
  if (typeof indexedDB === "undefined") return Promise.resolve(undefined);
  return store ??= new Promise<IDBDatabase | undefined>((resolve) => {
    const request = indexedDB.open("nexbot-private-cache-v1", 1);
    request.onupgradeneeded = () => {
      const db = request.result;
      db.createObjectStore("records", { keyPath: "key" });
      db.createObjectStore("sizes", { keyPath: "key" });
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = request.onblocked = () => resolve(undefined);
  }).catch(() => undefined);
}

function parseFullKey(fullKey: string): [string, string] | undefined {
  try {
    const parsed = JSON.parse(fullKey) as unknown;
    if (Array.isArray(parsed) && parsed.length === 2 && typeof parsed[0] === "string" && typeof parsed[1] === "string") {
      return [parsed[0], parsed[1]];
    }
  } catch { /* ignore malformed key */ }
  return undefined;
}

function nexAgentSessionId(rawKey: string): string | undefined {
  if (rawKey.startsWith("cli-tail:")) return rawKey.slice(9);
  if (rawKey.startsWith("cli-older:")) {
    const sep = rawKey.indexOf(":", 10);
    if (sep <= 10) return undefined;
    try { return decodeURIComponent(rawKey.slice(10, sep)); } catch { return undefined; }
  }
  return undefined;
}

function estimateSize(value: unknown): number {
  const pending = [value];
  let size = 0;
  while (pending.length) {
    const part = pending.pop();
    size += 16;
    if (part instanceof Blob) size += part.size;
    else if (typeof part === "string") size += part.length * 2;
    else if (part && typeof part === "object") {
      for (const [key, child] of Object.entries(part)) {
        size += key.length * 2;
        pending.push(child);
      }
    }
  }
  return size;
}

function isAgentFullKey(fullKey: string): boolean {
  const parsed = parseFullKey(fullKey);
  return Boolean(parsed && nexAgentSessionId(parsed[1]));
}

function readDirtyEvictFlag(scope: string): boolean {
  try { return typeof window !== "undefined" && window.localStorage.getItem(dirtyEvictStorageKey) === scope; }
  catch { return false; }
}

function writeDirtyEvictFlag(scope: string | undefined) {
  try {
    if (typeof window === "undefined") return;
    if (scope) window.localStorage.setItem(dirtyEvictStorageKey, scope);
    else window.localStorage.removeItem(dirtyEvictStorageKey);
  } catch { /* ignore unavailable storage */ }
}

function cancelScheduled() {
  if (!scheduled) return;
  if (scheduled.kind === "idle" && typeof window !== "undefined" && typeof window.cancelIdleCallback === "function") {
    window.cancelIdleCallback(scheduled.id);
  } else if (scheduled.kind === "timeout") {
    clearTimeout(scheduled.id);
  }
  scheduled = undefined;
}

function clearEvictTimer() {
  if (evictTimer === undefined) return;
  clearTimeout(evictTimer);
  evictTimer = undefined;
}

function scheduleTrailingEvict(expectedGen: number) {
  if (!needsEvict || evictTimer !== undefined || !active) return;
  evictTimer = setTimeout(() => {
    evictTimer = undefined;
    if (expectedGen !== generation || !needsEvict || !active) return;
    evictRequested = true;
    schedule();
  }, evictTrailingDelayMs);
}

function batch(
  db: IDBDatabase,
  write: Write | undefined,
  purge: boolean,
  touches: string[] = [],
  evict = false,
  expectedGen = generation,
): Promise<{ evictDone: boolean }> {
  return new Promise((resolve) => {
    if (expectedGen !== generation) { resolve({ evictDone: false }); return; }
    const transaction = db.transaction(["records", "sizes"], "readwrite");
    const records = transaction.objectStore("records");
    const sizes = transaction.objectStore("sizes");
    let evictDone = false;
    let settled = false;
    const finish = (ok: boolean) => {
      if (settled) return;
      settled = true;
      resolve({ evictDone: ok && evictDone });
    };
    transaction.oncomplete = () => finish(true);
    transaction.onabort = transaction.onerror = () => finish(false);
    const discard = (key: string) => { records.delete(key); sizes.delete(key); };
    const now = Date.now();
    if (write && write.scope === active && expectedGen === generation) {
      const { key, scope, value } = write;
      const meta = { key, scope, size: estimateSize(value), used: now };
      records.put({ ...meta, value });
      sizes.put(meta);
    }
    const touchSet = new Set(touches);
    if (touchSet.size && active && expectedGen === generation) {
      for (const fullKey of touchSet) {
        const req = sizes.get(fullKey);
        req.onsuccess = () => {
          if (expectedGen !== generation) return;
          const row = req.result as Omit<Row, "value"> | undefined;
          if (row && row.scope === active && now - row.used >= touchIntervalMs) {
            sizes.put({ ...row, used: now });
          }
        };
      }
    }
    if (!purge && !evict) return;
    const scan = sizes.getAll();
    scan.onsuccess = () => {
      if (expectedGen !== generation) return;
      const sessions = new Map<string, { lastUsed: number; keys: string[] }>();
      for (const row of scan.result as Omit<Row, "value">[]) {
        if (purge && row.scope !== active) { discard(row.key); continue; }
        if (!evict || row.scope !== active) continue;
        const parsed = parseFullKey(row.key);
        const sessionId = parsed ? nexAgentSessionId(parsed[1]) : undefined;
        if (!sessionId) continue;
        const used = touchSet.has(row.key) ? now : row.used;
        const entry = sessions.get(sessionId);
        if (entry) {
          if (used > entry.lastUsed) entry.lastUsed = used;
          entry.keys.push(row.key);
        } else {
          sessions.set(sessionId, { lastUsed: used, keys: [row.key] });
        }
      }
      if (evict) {
        if (sessions.size > maxNexAgentSessions) {
          const ranked = [...sessions.entries()].sort(([idA, a], [idB, b]) => {
            const hotA = protectedSessions.has(idA) ? 1 : 0;
            const hotB = protectedSessions.has(idB) ? 1 : 0;
            return hotA !== hotB ? hotB - hotA : b.lastUsed - a.lastUsed;
          });
          for (const [, entry] of ranked.slice(maxNexAgentSessions)) {
            for (const key of entry.keys) discard(key);
          }
        }
        evictDone = true;
      }
    };
  });
}

function runScheduled(expectedGen: number) {
  if (expectedGen !== generation || writing) return;
  scheduled = undefined;
  writing = true;
  void (async () => {
    const db = await database();
    if (expectedGen !== generation) return;
    const purge = cleanup;
    cleanup = false;
    // Keep invalidation flushes urgent; defer regular queued writes to the next idle turn.
    const write = purge ? undefined : queue.shift();
    if (write && urgentFlushGen === expectedGen && urgentPriorityFullKey === write.key) {
      urgentFlushGen = undefined;
      urgentPriorityFullKey = undefined;
    }
    if (write && isAgentFullKey(write.key)) {
      if (!needsEvict) {
        needsEvict = true;
        writeDirtyEvictFlag(active);
      }
      agentWritesSinceEvict++;
    }
    const touches = purge ? [] : [...pendingTouches];
    if (!purge) pendingTouches.clear();
    const now = Date.now();
    const evictDue = needsEvict && Boolean(active) && (
      purge ||
      evictRequested ||
      agentWritesSinceEvict >= evictEveryWrites ||
      (lastEvictAt > 0 && now - lastEvictAt >= evictIntervalMs)
    );
    if (evictDue) {
      evictRequested = false;
      clearEvictTimer();
    }
    if (!db) {
      if (expectedGen === generation) {
        needsEvict = false;
        evictRequested = false;
        agentWritesSinceEvict = 0;
        clearEvictTimer();
        writeDirtyEvictFlag(undefined);
      }
      return;
    }
    if (!write && !purge && !touches.length && !evictDue) return;
    inFlightWrite = write;
    try {
      const result = await batch(db, write, purge, touches, evictDue, expectedGen);
      if (expectedGen !== generation) return;
      if (evictDue && result.evictDone) {
        needsEvict = false;
        agentWritesSinceEvict = 0;
        lastEvictAt = Date.now();
        clearEvictTimer();
        writeDirtyEvictFlag(undefined);
      } else if (evictDue) {
        lastEvictAt = Date.now();
      } else if (needsEvict) {
        scheduleTrailingEvict(expectedGen);
      }
    } finally {
      if (inFlightWrite === write) inFlightWrite = undefined;
    }
  })().catch(() => {}).finally(() => { writing = false; schedule(); });
}

function schedule() {
  if (writing || (!cleanup && !queue.length && !pendingTouches.size && !evictRequested)) return;
  const expectedGen = generation;
  if (cleanup || urgentFlushGen === expectedGen) {
    if (urgentFlushGen === expectedGen) {
      if (urgentPriorityFullKey && !queue.some((item) => item.key === urgentPriorityFullKey)) {
        urgentFlushGen = undefined;
        urgentPriorityFullKey = undefined;
      } else if (!urgentPriorityFullKey && !queue.length && !pendingTouches.size) {
        urgentFlushGen = undefined;
      }
    }
    if (cleanup || urgentFlushGen === expectedGen) {
      if (scheduled?.kind === "urgent") return;
      cancelScheduled();
      scheduled = { kind: "urgent" };
      queueMicrotask(() => runScheduled(expectedGen));
      return;
    }
  }
  if (scheduled !== undefined) return;
  // Normal writes run during browser idle time and never participate in the login or fetch promise.
  if (typeof window !== "undefined" && typeof window.requestIdleCallback === "function") {
    scheduled = {
      kind: "idle",
      id: window.requestIdleCallback(() => runScheduled(expectedGen), { timeout: idleWriteTimeoutMs }),
    };
  } else {
    scheduled = {
      kind: "timeout",
      id: setTimeout(() => runScheduled(expectedGen), fallbackWriteDelayMs),
    };
  }
}

function resetScope(nextScope: string | undefined, removeStoredScope: boolean) {
  generation++;
  urgentFlushGen = undefined;
  urgentPriorityFullKey = undefined;
  cancelScheduled();
  clearEvictTimer();
  active = nextScope;
  authorization = undefined;
  queue = [];
  inFlightWrite = undefined;
  sentPreviews.clear();
  protectedSessions.clear();
  pendingTouches.clear();
  lastTouchMs.clear();
  needsEvict = nextScope ? readDirtyEvictFlag(nextScope) : false;
  evictRequested = false;
  agentWritesSinceEvict = 0;
  lastEvictAt = 0;
  if (!needsEvict) writeDirtyEvictFlag(undefined);
  if (removeStoredScope) {
    try { window.localStorage.removeItem(lastScopeStorageKey); } catch { /* ignore */ }
  }
  cleanup = true;
}

/** Re-opens the last confirmed durable scope for cold-start preview before `state` arrives. */
export function restoreLocalCacheScope(sessionId: string | undefined): string | undefined {
  if (active) return active;
  if (!sessionId) return undefined;
  try {
    const saved = window.localStorage.getItem(lastScopeStorageKey);
    if (!saved) return undefined;
    const parsed = JSON.parse(saved) as unknown;
    if (Array.isArray(parsed) && parsed.length === 3 && parsed[0] === sessionId && typeof parsed[1] === "string" && parsed[1].length > 0 && Number.isSafeInteger(parsed[2])) {
      active = saved;
      if (readDirtyEvictFlag(saved)) {
        needsEvict = true;
        scheduleTrailingEvict(generation);
      }
      return saved;
    }
  } catch { /* ignore unavailable storage */ }
  return undefined;
}

export function authorizeLocalCache(sync: State["sync"], sessionId: string | undefined) {
  const workspaceId = syncWorkspaceId(sync);
  if (!sessionId || !workspaceId || !Number.isSafeInteger(sync.privacyEpoch)) return;
  const scope = JSON.stringify([sessionId, workspaceId, sync.privacyEpoch]);
  try { window.localStorage.setItem(lastScopeStorageKey, scope); } catch { /* ignore */ }
  if (scope === active) {
    authorization ??= { sync, sessionId, agentScope: scope };
    return;
  }
  const agentScope = authorization?.sessionId === sessionId && isPrivacyUpdate(authorization.sync, sync)
    ? authorization.agentScope : scope;
  resetScope(scope, false);
  authorization = { sync, sessionId, agentScope };
  if (needsEvict) scheduleTrailingEvict(generation);
  schedule();
}

/** In-flight sends and uploads belong to the live login. Persistent reads always use localCacheScope. */
export function agentWorkspaceScope() { return authorization?.agentScope ?? active; }

export function setProtectedSessions(scope: string | undefined, sessionKeys: Iterable<string>) {
  if (!scope || scope !== active) return;
  protectedSessions.clear();
  for (const key of sessionKeys) protectedSessions.add(key);
}

export function clearLocalCache() {
  resetScope(undefined, true);
  schedule();
}

export async function purgeLocalCache() {
  resetScope(undefined, true);
  const expectedGen = generation;
  const db = await database();
  if (db && expectedGen === generation) {
    cleanup = false;
    await batch(db, undefined, true, [], false, expectedGen).catch(() => {});
  }
}

export function localCacheScope() { return active; }

export function rememberSentPreview(scope: string | undefined, path: string, bytes: Blob) {
  if (!scope || scope !== active || !bytes.size || bytes.size > maxPreviewEntry) return;
  const key = "image:" + path + "?preview=1";
  sentPreviews.delete(key);
  sentPreviews.set(key, bytes);
  if (sentPreviews.size > maxQueued) sentPreviews.delete(sentPreviews.keys().next().value!);
  queueLocalCache(scope, key, bytes);
}

export function sentPreview(scope: string | undefined, url: string) {
  return scope && scope === active ? sentPreviews.get("image:" + url) : undefined;
}

export function queueLocalCache(scope: string | undefined, key: string, value: unknown) {
  if (!scope || scope !== active) return;
  const fullKey = JSON.stringify([scope, key]);
  queue = [...queue.filter((item) => item.key !== fullKey), { scope, key: fullKey, value }].slice(-maxQueued);
  schedule();
}

export function scheduleWorkspaceSnapshot(
  scope: string, state: State, signature: string, saved: { current: string | undefined }, isCurrent: () => boolean,
) {
  const expectedGen = generation;
  const sig = `${expectedGen}\n${signature}`;
  if (saved.current === sig || scope !== active) return;
  const save = (urgent = false) => {
    if (scope !== active || generation !== expectedGen || !isCurrent()) return;
    if (saved.current !== sig) {
      queueLocalCache(scope, "workspace-state", state);
      saved.current = sig;
    }
    if (urgent) flushLocalCache(scope, "workspace-state");
  };
  const hide = () => save(true);
  const visibility = () => { if (document.hidden) hide(); };
  const timer = setTimeout(save, 500);
  window.addEventListener("pagehide", hide);
  document.addEventListener("visibilitychange", visibility);
  if (document.hidden) hide();
  return () => {
    clearTimeout(timer);
    window.removeEventListener("pagehide", hide);
    document.removeEventListener("visibilitychange", visibility);
  };
}

/** Best-effort prompt handoff to IndexedDB (e.g. on pagehide/visibilitychange).
 * Promotes `priorityKey` to the front of `queue` and drains urgently within the captured scope generation. */
export function flushLocalCache(scope: string | undefined, priorityKey?: string) {
  if (!scope || scope !== active) return;
  const expectedGen = generation;
  let priorityFullKey: string | undefined;
  if (priorityKey) {
    priorityFullKey = JSON.stringify([scope, priorityKey]);
    const idx = queue.findIndex((item) => item.key === priorityFullKey);
    if (idx > 0) {
      const [entry] = queue.splice(idx, 1);
      if (entry) queue.unshift(entry);
    }
    if (idx < 0) return;
  } else if (!queue.length && !pendingTouches.size) {
    return;
  }
  urgentFlushGen = expectedGen;
  urgentPriorityFullKey = priorityFullKey;
  if (writing) return;
  if (scheduled?.kind === "urgent") return;
  cancelScheduled();
  scheduled = { kind: "urgent" };
  queueMicrotask(() => runScheduled(expectedGen));
}

export function removeLocalCache(scope: string | undefined, key: string) {
  if (!scope || scope !== active) return;
  const fullKey = JSON.stringify([scope, key]);
  sentPreviews.delete(key);
  queue = queue.filter(entry => entry.key !== fullKey);
  if (inFlightWrite?.key === fullKey) inFlightWrite = undefined;
  void database().then(db => {
    if (!db) return;
    const tx = db.transaction(["records", "sizes"], "readwrite");
    tx.objectStore("records").delete(fullKey);
    tx.objectStore("sizes").delete(fullKey);
  }).catch(() => {});
}

export function removeLocalCachePrefix(scope: string | undefined, prefix: string) {
  if (!scope || scope !== active || !prefix) return;
  queue = queue.filter(entry => {
    const parsed = parseFullKey(entry.key);
    return !(parsed && parsed[0] === scope && parsed[1].startsWith(prefix));
  });
  if (inFlightWrite) {
    const parsed = parseFullKey(inFlightWrite.key);
    if (parsed && parsed[0] === scope && parsed[1].startsWith(prefix)) inFlightWrite = undefined;
  }
  void database().then(db => {
    if (!db) return;
    const tx = db.transaction(["records", "sizes"], "readwrite");
    const records = tx.objectStore("records");
    const sizes = tx.objectStore("sizes");
    const scan = sizes.getAllKeys();
    scan.onsuccess = () => {
      for (const rawKey of scan.result) {
        if (typeof rawKey !== "string") continue;
        const parsed = parseFullKey(rawKey);
        if (parsed && parsed[0] === scope && parsed[1].startsWith(prefix)) {
          records.delete(rawKey);
          sizes.delete(rawKey);
        }
      }
    };
  }).catch(() => {});
}

export async function readLocalCache<T>(scope: string | undefined, key: string, includePending = false): Promise<T | undefined> {
  if (!scope || scope !== active) return;
  const expectedGen = generation;
  if (includePending) {
    const fullKey = JSON.stringify([scope, key]);
    const pending = queue.find((entry) => entry.key === fullKey)
      ?? (inFlightWrite?.key === fullKey && inFlightWrite.scope === scope ? inFlightWrite : undefined);
    if (pending) return pending.value as T;
  }
  const lookup = async () => {
    const db = await database();
    if (!db || scope !== active || expectedGen !== generation) return;
    const row = await new Promise<Row | undefined>((resolve) => {
      const request = db.transaction("records").objectStore("records").get(JSON.stringify([scope, key]));
      request.onsuccess = () => resolve(request.result as Row | undefined);
      request.onerror = () => resolve(undefined);
    });
    if (scope === active && expectedGen === generation && row) {
      if (nexAgentSessionId(key)) {
        const fullKey = JSON.stringify([scope, key]);
        const now = Date.now();
        const prev = Math.max(row.used, lastTouchMs.get(fullKey) ?? 0);
        if (now - prev >= touchIntervalMs) {
          lastTouchMs.set(fullKey, now);
          pendingTouches.add(fullKey);
          schedule();
        }
      }
      return row.value as T | undefined;
    }
  };
  let deadline: number | undefined;
  try {
    return await Promise.race([
      lookup(),
      new Promise<undefined>((resolve) => { deadline = window.setTimeout(() => resolve(undefined), readTimeoutMs); }),
    ]);
  } catch { /* A disabled or full cache must not affect the app. */ }
  finally { window.clearTimeout(deadline); }
}
