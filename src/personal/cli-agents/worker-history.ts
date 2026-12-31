// Pure types, wire parsers, batching, and selection state helpers for organizing
// historical collaboration worker sessions (`POST /api/cli-agents/sessions/worker-history`).
import { isCliEngine } from "../../../shared/cli-agents";
import { AGENT_LABEL } from "./session-model";

export const WORKER_HISTORY_BATCH_LIMIT = 50;
export const CLI_SESSIONS_REFRESH_EVENT = "nex-cli-sessions-refresh";

export interface WorkerHistoryItem {
  key: string;
  title: string;
  engine: string;
  lastActivityAt: number;
  archived: boolean;
}

export type WorkerHistoryMutationAction = "archive" | "restore";

export interface WorkerHistoryTarget {
  key: string;
  lastActivityAt: number;
}

export interface WorkerHistoryBatchResult {
  succeeded: string[];
  failed: string[];
}

export interface WorkerHistoryBatchOutcome extends WorkerHistoryBatchResult {
  /** Set when a later batch threw after earlier items had already completed. */
  error?: unknown;
}

export type WorkerHistoryFilter = "all" | "unarchived" | "archived";

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : null;
}

export function parseWorkerHistoryPreview(raw: unknown): WorkerHistoryItem[] | null {
  const root = asRecord(raw);
  if (!root || !Array.isArray(root.items)) return null;
  const seen = new Set<string>();
  const items: WorkerHistoryItem[] = [];
  for (const entry of root.items) {
    const row = asRecord(entry);
    if (!row) continue;
    if (typeof row.key !== "string" || !row.key.trim()) continue;
    if (typeof row.archived !== "boolean") continue;
    if (typeof row.lastActivityAt !== "number" || !Number.isSafeInteger(row.lastActivityAt) || row.lastActivityAt < 1) continue;
    if (seen.has(row.key)) continue;
    seen.add(row.key);
    items.push({
      key: row.key,
      title: typeof row.title === "string" ? row.title : "",
      engine: typeof row.engine === "string" ? row.engine.trim() : "",
      lastActivityAt: row.lastActivityAt,
      archived: row.archived,
    });
  }
  items.sort((a, b) => b.lastActivityAt - a.lastActivityAt || a.key.localeCompare(b.key));
  return items;
}

export function parseWorkerHistoryBatchResult(
  raw: unknown,
  requestedKeys?: readonly string[],
): WorkerHistoryBatchResult | null {
  const root = asRecord(raw);
  if (!root || !Array.isArray(root.succeeded) || !Array.isArray(root.failed)) return null;
  const failedSet = new Set<string>();
  for (const entry of root.failed) {
    if (typeof entry === "string" && entry.trim()) failedSet.add(entry);
  }
  const succeededSet = new Set<string>();
  for (const entry of root.succeeded) {
    if (typeof entry === "string" && entry.trim() && !failedSet.has(entry)) {
      succeededSet.add(entry);
    }
  }
  if (requestedKeys) {
    for (const key of requestedKeys) {
      if (!succeededSet.has(key) && !failedSet.has(key)) {
        failedSet.add(key);
      }
    }
  }
  return { succeeded: [...succeededSet], failed: [...failedSet] };
}

export function workerHistoryEngineLabel(engine: string): string {
  const normalized = engine.trim();
  if (isCliEngine(normalized)) return AGENT_LABEL[normalized];
  return normalized || "CLI";
}

export function chunkWorkerHistoryTargets(
  items: readonly WorkerHistoryTarget[],
  batchSize = WORKER_HISTORY_BATCH_LIMIT,
): WorkerHistoryTarget[][] {
  const limit = Math.max(1, Math.min(WORKER_HISTORY_BATCH_LIMIT, Math.trunc(batchSize)));
  const seen = new Set<string>();
  const unique: WorkerHistoryTarget[] = [];
  for (const item of items) {
    if (!item.key.trim() || seen.has(item.key)) continue;
    seen.add(item.key);
    unique.push({ key: item.key, lastActivityAt: item.lastActivityAt });
  }
  const chunks: WorkerHistoryTarget[][] = [];
  for (let i = 0; i < unique.length; i += limit) {
    chunks.push(unique.slice(i, i + limit));
  }
  return chunks;
}

export async function applyWorkerHistoryBatches(
  action: WorkerHistoryMutationAction,
  items: readonly WorkerHistoryTarget[],
  runBatch: (
    action: WorkerHistoryMutationAction,
    batch: readonly WorkerHistoryTarget[],
    signal?: AbortSignal,
  ) => Promise<WorkerHistoryBatchResult>,
  options?: {
    batchSize?: number;
    signal?: AbortSignal;
    onProgress?: (completed: number, total: number) => void;
  },
): Promise<WorkerHistoryBatchOutcome> {
  const chunks = chunkWorkerHistoryTargets(items, options?.batchSize ?? WORKER_HISTORY_BATCH_LIMIT);
  if (!chunks.length) return { succeeded: [], failed: [] };
  const total = chunks.reduce((sum, chunk) => sum + chunk.length, 0);
  const succeeded = new Set<string>();
  const failed = new Set<string>();
  let completed = 0;

  for (let i = 0; i < chunks.length; i += 1) {
    options?.signal?.throwIfAborted();
    const chunk = chunks[i]!;
    try {
      const result = await runBatch(action, chunk, options?.signal);
      for (const key of result.succeeded) succeeded.add(key);
      for (const key of result.failed) {
        if (!succeeded.has(key)) failed.add(key);
      }
      for (const target of chunk) {
        if (!succeeded.has(target.key) && !failed.has(target.key)) {
          failed.add(target.key);
        }
      }
      completed += chunk.length;
      options?.onProgress?.(completed, total);
    } catch (error) {
      if (options?.signal?.aborted) throw error;
      if (succeeded.size === 0 && failed.size === 0) throw error;
      for (let rest = i; rest < chunks.length; rest += 1) {
        for (const target of chunks[rest]!) {
          if (!succeeded.has(target.key)) failed.add(target.key);
        }
      }
      return { succeeded: [...succeeded], failed: [...failed], error };
    }
  }

  return { succeeded: [...succeeded], failed: [...failed] };
}

export function workerHistoryCounts(items: readonly WorkerHistoryItem[]): {
  total: number;
  unarchived: number;
  archived: number;
} {
  let archived = 0;
  for (const item of items) {
    if (item.archived) archived += 1;
  }
  return { total: items.length, unarchived: items.length - archived, archived };
}

export function filterWorkerHistory(
  items: readonly WorkerHistoryItem[],
  filter: WorkerHistoryFilter,
): WorkerHistoryItem[] {
  if (filter === "unarchived") return items.filter((item) => !item.archived);
  if (filter === "archived") return items.filter((item) => item.archived);
  return [...items];
}

export function reconcileWorkerHistorySelection(
  currentSelected: ReadonlySet<string>,
  succeeded: readonly string[],
  failed: readonly string[],
  refreshedItems: readonly WorkerHistoryItem[],
): Set<string> {
  const available = new Set(refreshedItems.map((item) => item.key));
  const succeededSet = new Set(succeeded);
  const next = new Set<string>();
  for (const key of currentSelected) {
    if (available.has(key) && !succeededSet.has(key)) next.add(key);
  }
  for (const key of failed) {
    if (available.has(key)) next.add(key);
  }
  return next;
}

export function optimisticallyApplyWorkerHistory(
  items: readonly WorkerHistoryItem[],
  action: WorkerHistoryMutationAction,
  succeededKeys: readonly string[],
): WorkerHistoryItem[] {
  if (!succeededKeys.length) return [...items];
  const changed = new Set(succeededKeys);
  const archived = action === "archive";
  return items.map((item) => (changed.has(item.key) ? { ...item, archived } : item));
}

export function isWorkerHistoryUnsupportedStatus(status: number, code?: string): boolean {
  return !code && (status === 404 || status === 405 || status === 501);
}

export function notifyCliSessionsChanged(): void {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(CLI_SESSIONS_REFRESH_EVENT));
  }
}
