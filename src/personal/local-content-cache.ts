import type { State } from "./api";

type Row = { key: string; scope: string; size: number; used: number; value: unknown };
type Write = { scope: string; key: string; value: unknown };
const maxPreviewEntry = 2 * 1024 * 1024;
const maxNexAgentSessions = 200;
const maxQueued = 48;
const readTimeoutMs = 400;
const touchIntervalMs = 60_000;
const lastScopeStorageKey = "nexbot.cacheScope.v1";
// IndexedDB writes are deferred and can be unavailable during the handoff to the server echo.
const sentPreviews = new Map<string, Blob>();
const protectedSessions = new Set<string>();
const pendingTouches = new Set<string>();
const lastTouchMs = new Map<string, number>();
let store: Promise<IDBDatabase | undefined> | undefined;
let active: string | undefined;
let timer: ReturnType<typeof setTimeout> | undefined;
let writing = false;
let queue: Write[] = [];
let cleanup = false;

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

function batch(db: IDBDatabase, write: Write | undefined, purge: boolean, touches: string[] = []) {
  return new Promise<void>((resolve) => {
    const transaction = db.transaction(["records", "sizes"], "readwrite");
    const records = transaction.objectStore("records");
    const sizes = transaction.objectStore("sizes");
    transaction.oncomplete = transaction.onabort = transaction.onerror = () => resolve();
    const discard = (key: string) => { records.delete(key); sizes.delete(key); };
    const now = Date.now();
    let wroteAgent = false;
    if (write && write.scope === active) {
      const { key, scope, value } = write;
      const meta = { key, scope, size: estimateSize(value), used: now };
      records.put({ ...meta, value });
      sizes.put(meta);
      const parsed = parseFullKey(key);
      if (parsed && nexAgentSessionId(parsed[1])) wroteAgent = true;
    }
    const touchSet = new Set(touches);
    if (touchSet.size && active) {
      for (const fullKey of touchSet) {
        const req = sizes.get(fullKey);
        req.onsuccess = () => {
          const row = req.result as Omit<Row, "value"> | undefined;
          if (row && row.scope === active && now - row.used >= touchIntervalMs) {
            sizes.put({ ...row, used: now });
          }
        };
      }
    }
    if (!purge && !wroteAgent) return;
    const scan = sizes.getAll();
    scan.onsuccess = () => {
      const sessions = new Map<string, { lastUsed: number; keys: string[] }>();
      for (const row of scan.result as Omit<Row, "value">[]) {
        if (purge && row.scope !== active) { discard(row.key); continue; }
        if (!wroteAgent || row.scope !== active) continue;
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
      if (sessions.size <= maxNexAgentSessions) return;
      const ranked = [...sessions.entries()].sort(([idA, a], [idB, b]) => {
        const hotA = protectedSessions.has(idA) ? 1 : 0;
        const hotB = protectedSessions.has(idB) ? 1 : 0;
        return hotA !== hotB ? hotB - hotA : b.lastUsed - a.lastUsed;
      });
      for (const [, entry] of ranked.slice(maxNexAgentSessions)) {
        for (const key of entry.keys) discard(key);
      }
    };
  });
}

function schedule() {
  if (timer !== undefined || writing || (!cleanup && !queue.length && !pendingTouches.size)) return;
  // This runs after rendering and never participates in the login or fetch promise.
  timer = setTimeout(() => {
    timer = undefined;
    writing = true;
    void (async () => {
      const db = await database();
      const purge = cleanup;
      cleanup = false;
      const write = queue.shift();
      const touches = [...pendingTouches];
      pendingTouches.clear();
      if (db) await batch(db, write, purge, touches);
    })().catch(() => {}).finally(() => { writing = false; schedule(); });
  }, 250);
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
      return saved;
    }
  } catch { /* ignore unavailable storage */ }
  return undefined;
}

export function authorizeLocalCache(sync: State["sync"], sessionId: string | undefined) {
  if (!sessionId || !sync?.coreId || !Number.isSafeInteger(sync.privacyEpoch)) return;
  const scope = JSON.stringify([sessionId, sync.coreId, sync.privacyEpoch]);
  try { window.localStorage.setItem(lastScopeStorageKey, scope); } catch { /* ignore */ }
  if (scope === active) return;
  active = scope;
  queue = [];
  sentPreviews.clear();
  protectedSessions.clear();
  pendingTouches.clear();
  lastTouchMs.clear();
  cleanup = true;
  schedule();
}

export function setProtectedSessions(scope: string | undefined, sessionKeys: Iterable<string>) {
  if (!scope || scope !== active) return;
  protectedSessions.clear();
  for (const key of sessionKeys) protectedSessions.add(key);
}

export function clearLocalCache() {
  active = undefined;
  queue = [];
  sentPreviews.clear();
  protectedSessions.clear();
  pendingTouches.clear();
  lastTouchMs.clear();
  try { window.localStorage.removeItem(lastScopeStorageKey); } catch { /* ignore */ }
  cleanup = true;
  schedule();
}

export async function purgeLocalCache() {
  clearLocalCache();
  const db = await database();
  if (db) await batch(db, undefined, true).catch(() => {});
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

export function removeLocalCache(scope: string | undefined, key: string) {
  if (!scope || scope !== active) return;
  const fullKey = JSON.stringify([scope, key]);
  sentPreviews.delete(key);
  queue = queue.filter(entry => entry.key !== fullKey);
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
  if (includePending) {
    const fullKey = JSON.stringify([scope, key]);
    const pending = queue.find((entry) => entry.key === fullKey);
    if (pending) return pending.value as T;
  }
  const lookup = async () => {
    const db = await database();
    if (!db || scope !== active) return;
    const row = await new Promise<Row | undefined>((resolve) => {
      const request = db.transaction("records").objectStore("records").get(JSON.stringify([scope, key]));
      request.onsuccess = () => resolve(request.result as Row | undefined);
      request.onerror = () => resolve(undefined);
    });
    if (scope === active && row) {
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
