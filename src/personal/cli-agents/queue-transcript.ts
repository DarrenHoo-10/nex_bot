import { useMemo, useState } from "react";
import { parseCliKey, type CliItem } from "../../../shared/cli-agents";
import type { CliQueueEntry } from "./api";
import { plainPendingText } from "./transcript";
import { isOutgoingQueueEntry, isVisibleQueueEntry } from "./use-queue";

const empty: readonly CliQueueEntry[] = [];

/** A handed-over message and the last recorded item at that moment, which it follows until its own record arrives. */
type HandedEntry = CliQueueEntry & { afterId?: string };

/**
 * Track handed-over entries (`claimed` / `sent` / `confirmed`) in the transcript so a message
 * leaving the queue stays visible until the CLI appends its native user record.
 * Waiting and failed entries are rendered in the docked `QueueTray` directly above the
 * composer instead.
 */
interface TrackedQueueState {
  key: string;
  snapshot: readonly CliQueueEntry[];
  /** Entries in the tray, kept to detect handoffs that skip `claimed`. */
  active: readonly CliQueueEntry[];
  /** Handed-over entries waiting for their native user echo in the transcript. */
  delivered: readonly HandedEntry[];
}

function advanceDelivered(
  previousActive: readonly CliQueueEntry[],
  previousDelivered: readonly HandedEntry[],
  snapshot: readonly CliQueueEntry[],
  afterId?: string,
): { active: readonly CliQueueEntry[]; delivered: readonly HandedEntry[] } {
  const byId = new Map<string, CliQueueEntry>();
  for (const entry of snapshot) {
    byId.set(entry.id, entry);
    if (entry.clientMessageId) byId.set(entry.clientMessageId, entry);
  }
  const active = snapshot.filter(isVisibleQueueEntry);
  const deliveredMap = new Map<string, HandedEntry>();
  for (const row of previousDelivered) {
    const current = byId.get(row.id);
    // Failed, or put back by a busy device: the tray shows it again.
    if (current && (isVisibleQueueEntry(current) || current.status === "withdrawn")) continue;
    deliveredMap.set(row.id, row);
  }
  for (const entry of snapshot) {
    if (isOutgoingQueueEntry(entry) && !deliveredMap.has(entry.id)) deliveredMap.set(entry.id, { ...entry, afterId });
  }
  for (const before of previousActive) {
    const current = byId.get(before.id) ?? (before.clientMessageId ? byId.get(before.clientMessageId) : undefined);
    if (current?.status === "sent" || current?.status === "confirmed") deliveredMap.set(current.id, current);
  }
  const delivered = [...deliveredMap.values()].sort((a, b) => a.seq - b.seq);
  return { active, delivered };
}

function lastRecordedId(items: readonly CliItem[]): string | undefined {
  for (let index = items.length - 1; index >= 0; index--) {
    const { id } = items[index];
    if (!id.startsWith("pending:") && !id.startsWith("guide:")) return id;
  }
}

export function useQueueTranscript(
  key: string,
  entries: readonly CliQueueEntry[] | undefined,
  items: readonly CliItem[],
  guided: ReadonlySet<string>,
) {
  // Codex projects async answers as plain user records. A matching label or a
  // missing claim cannot link them to an outbox row. The tray still tracks IDs.
  const snapshot = parseCliKey(key)?.engine === "codex" ? empty : entries ?? empty;
  const [tracked, setTracked] = useState<TrackedQueueState>(() => ({
    key,
    snapshot,
    ...advanceDelivered([], [], snapshot, lastRecordedId(items)),
  }));
  if (tracked.key !== key || tracked.snapshot !== snapshot) {
    const next = advanceDelivered(
      tracked.key === key ? tracked.active : [],
      tracked.key === key ? tracked.delivered : [],
      snapshot,
      lastRecordedId(items),
    );
    setTracked({ key, snapshot, ...next });
  }
  const projection = useMemo(() => {
    const bubbles = new Map<string, CliQueueEntry>();
    const inserts = new Map<number, CliItem[]>();
    if (!tracked.delivered.length) return { bubbles, timeline: items };
    const matched = new Set<string>();
    const replaced = new Set<string>();
    const users = items.flatMap((item, at) =>
      item.kind === "user" && !item.id.startsWith("pending:") && !item.id.startsWith("guide:")
        ? [{ item, at, text: plainPendingText(item.text) }] : [],
    );
    for (const entry of tracked.delivered) {
      if (guided.has(entry.id)) continue;
      const id = `outbox:${entry.clientMessageId ?? entry.id}`;
      let recorded: CliItem | undefined;
      const text = plainPendingText(entry.text);
      const after = entry.afterId ? items.findIndex(item => item.id === entry.afterId) : -1;
      // The computer's clock can run behind Core's, so a record below the handover point counts whatever its time.
      const record = users.find(({ item, at, text: body }) =>
        (item.ts >= entry.createdAt || (after >= 0 && at > after)) && body === text && !matched.has(item.id));
      if (record) {
        matched.add(record.item.id);
        if (record.item.turnId) continue;
        replaced.add(record.item.id);
        recorded = record.item;
      }
      if (!recorded) bubbles.set(id, entry);
      let index = after + 1;
      if (after < 0) {
        index = entry.createdAt ? 0 : items.length;
        while (index < items.length && items[index].ts <= entry.createdAt) index++;
      }
      const group = inserts.get(index) ?? [];
      group.push(recorded ?? { kind: "user", id, text: "", queued: true, ts: entry.createdAt });
      inserts.set(index, group);
    }
    if (!inserts.size) return { bubbles, timeline: items };
    const timeline: CliItem[] = [];
    items.forEach((item, index) => {
      const before = inserts.get(index);
      if (before) timeline.push(...before);
      if (!replaced.has(item.id)) timeline.push(item);
    });
    timeline.push(...(inserts.get(items.length) ?? []));
    return { bubbles, timeline };
  }, [tracked.delivered, items, guided]);
  return projection;
}
