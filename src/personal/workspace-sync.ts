import type { RecordRow, State } from "./api";

type Sync = State["sync"];

export type HistoryWindow = {
  botId: string; key: string; messages: RecordRow[]; sync: Sync;
  olderEnd?: boolean; incomplete?: boolean; refreshFrom?: number;
};

export function sameDurableHistory(first: Sync | undefined, second: Sync) {
  return first?.coreId === second.coreId && first.privacyEpoch === second.privacyEpoch;
}

export function sameHistory(first: Sync | undefined, second: Sync) {
  return sameDurableHistory(first, second) && first?.bootId === second.bootId;
}

export function isCallRetention(previous: Sync, next: Sync) {
  const batch = next.callRetention;
  return previous.coreId === next.coreId && previous.privacyEpoch < next.privacyEpoch && !!batch
    && Number.isSafeInteger(batch.since) && batch.since >= 0 && batch.since <= previous.privacyEpoch
    && Array.isArray(batch.tasks) && batch.tasks.length > 0 && batch.tasks.every(id => typeof id === "string" && !!id);
}

// These fields are projected from tool calls, not from the durable message body.
const callFields = ["tool_steps", "asks", "references", "todo", "todos", "stream_progress"];

export function expireCallDetails(previous: Sync, next: Sync) {
  // After a missed batch the latest task IDs alone cannot bound the affected rows.
  const tasks = previous.privacyEpoch + 1 === next.privacyEpoch ? new Set(next.callRetention?.tasks) : undefined;
  const scrub = (messages: RecordRow[]) => {
    let result = messages;
    for (const [index, row] of messages.entries()) {
      if (tasks && !tasks.has(String(row.task_id))) continue;
      if (!callFields.some(field => field in row)) continue;
      if (result === messages) result = messages.slice();
      const clean = { ...row };
      for (const field of callFields) delete clean[field];
      result[index] = clean;
    }
    return result;
  };
  const update = (entry: HistoryWindow): HistoryWindow => {
    const messages = scrub(entry.messages);
    const changed = messages.findIndex((row, index) => row !== entry.messages[index]);
    const refreshFrom = changed < 0 ? entry.refreshFrom : Math.min(entry.refreshFrom ?? Infinity, Number(messages[changed].seq));
    return { ...entry, messages, refreshFrom, sync: { ...entry.sync, privacyEpoch: next.privacyEpoch } };
  };
  return { scrub, update };
}
