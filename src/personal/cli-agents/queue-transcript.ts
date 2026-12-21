import { useMemo, useState } from "react";
import { parseCliKey, type CliItem } from "../../../shared/cli-agents";
import type { CliQueueEntry } from "./api";
import { plainPendingText } from "./transcript";
import { isVisibleQueueEntry } from "./use-queue";

const empty: readonly CliQueueEntry[] = [];

/**
 * Track only delivered (`sent` / `confirmed`) handoff entries in the transcript so a newly
 * dispatched queued message stays visible until the CLI appends its native user record.
 * Active entries (`pending` / `claimed` / `uncertain` / `failed`) are rendered in the docked
 * `QueueTray` directly above the composer instead.
 */
interface TrackedQueueState {
  key: string;
  snapshot: readonly CliQueueEntry[];
  /** Active entries observed so far, kept to detect claimed -> disappeared handoffs. */
  active: readonly CliQueueEntry[];
  /** Delivered entries waiting for their native user echo in the transcript. */
  delivered: readonly CliQueueEntry[];
}

function advanceDelivered(
  previousActive: readonly CliQueueEntry[],
  previousDelivered: readonly CliQueueEntry[],
  snapshot: readonly CliQueueEntry[],
): { active: readonly CliQueueEntry[]; delivered: readonly CliQueueEntry[] } {
  const byId = new Map<string, CliQueueEntry>();
  for (const entry of snapshot) {
    byId.set(entry.id, entry);
    if (entry.clientMessageId) byId.set(entry.clientMessageId, entry);
  }
  const active = snapshot.filter(isVisibleQueueEntry);
  const deliveredMap = new Map<string, CliQueueEntry>();
  for (const row of previousDelivered) deliveredMap.set(row.id, row);
  for (const before of previousActive) {
    const current = byId.get(before.id) ?? (before.clientMessageId ? byId.get(before.clientMessageId) : undefined);
    if (current && isVisibleQueueEntry(current)) continue;
    if (current?.status === "sent" || current?.status === "confirmed") {
      deliveredMap.set(current.id, current);
    } else if (!current && (before.status === "claimed" || before.status === "sent" || before.status === "confirmed")) {
      deliveredMap.set(before.id, before.status === "confirmed" ? before : { ...before, status: "confirmed" });
    }
  }
  const delivered = [...deliveredMap.values()].sort((a, b) => a.seq - b.seq);
  return { active, delivered };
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
    active: snapshot.filter(isVisibleQueueEntry),
    delivered: [],
  }));
  if (tracked.key !== key || tracked.snapshot !== snapshot) {
    const next = advanceDelivered(
      tracked.key === key ? tracked.active : [],
      tracked.key === key ? tracked.delivered : [],
      snapshot,
    );
    setTracked({ key, snapshot, ...next });
  }
  const projection = useMemo(() => {
    const bubbles = new Map<string, CliQueueEntry>();
    const inserts = new Map<number, CliItem[]>();
    if (!tracked.delivered.length) return { bubbles, timeline: items };
    const matched = new Set<string>();
    const replaced = new Set<string>();
    const users = items.flatMap(item =>
      item.kind === "user" && !item.id.startsWith("pending:") && !item.id.startsWith("guide:")
        ? [{ item, text: plainPendingText(item.text) }] : [],
    );
    for (const entry of tracked.delivered) {
      if (guided.has(entry.id)) continue;
      const id = `outbox:${entry.clientMessageId ?? entry.id}`;
      let recorded: CliItem | undefined;
      const text = plainPendingText(entry.text);
      const record = users.find(({ item, text: body }) => item.ts >= entry.createdAt && body === text && !matched.has(item.id));
      if (record) {
        matched.add(record.item.id);
        if (record.item.turnId) continue;
        replaced.add(record.item.id);
        recorded = record.item;
      }
      if (!recorded) bubbles.set(id, entry);
      let index = entry.createdAt ? 0 : items.length;
      while (index < items.length && items[index].ts <= entry.createdAt) index++;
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
