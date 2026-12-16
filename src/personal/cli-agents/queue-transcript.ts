import { useCallback, useMemo, useState } from "react";
import type { CliItem } from "../../../shared/cli-agents";
import type { CliQueueEntry } from "./api";
import { plainPendingText } from "./transcript";
import { isVisibleQueueEntry } from "./use-queue";

const empty: readonly CliQueueEntry[] = [];

/** An acknowledged send can leave the live outbox before the CLI appends its user record. */
function advanceQueue(previous: readonly CliQueueEntry[], snapshot: readonly CliQueueEntry[], editing: ReadonlySet<string>) {
  const byId = new Map(snapshot.map(entry => [entry.id, entry]));
  const rows = snapshot.filter(isVisibleQueueEntry);
  for (const before of previous) {
    const current = byId.get(before.id);
    if (current && isVisibleQueueEntry(current)) continue;
    if (current?.status === "sent" || current?.status === "confirmed") rows.push(current);
    else if (!current && (before.status === "claimed" || before.status === "sent" || before.status === "confirmed")) {
      rows.push(before.status === "confirmed" ? before : { ...before, status: "confirmed" });
    } else if (editing.has(before.id)) rows.push(current ?? { ...before, status: "withdrawn" });
  }
  return rows.sort((a, b) => a.seq - b.seq);
}

/** A provisional reply can get a newer timestamp on each chunk. Its preview
 * is rendered after the projected records, including any captured guide. */
function liveStreamEnd(items: readonly CliItem[]) {
  for (let i = items.length - 1; i >= 0; i--) {
    const info = items[i].turnInfo;
    if (!info) continue;
    if (info.state !== "running") return 0;
    if (!info.provisionalId) return info.preview ? items.length : 0;
    for (let j = items.length - 1; j > i; j--) {
      if (items[j].id === info.provisionalId) return j + 1;
    }
    return i + 1;
  }
  return 0;
}

export function useQueueTranscript(key: string, entries: readonly CliQueueEntry[] | undefined, items: readonly CliItem[], guided: ReadonlySet<string>) {
  const snapshot = entries ?? empty;
  const [editing, setEditing] = useState<ReadonlySet<string>>(() => new Set());
  const [tracked, setTracked] = useState(() => ({ key, snapshot, editing, rows: snapshot.filter(isVisibleQueueEntry) }));
  if (tracked.key !== key || tracked.snapshot !== snapshot || tracked.editing !== editing) {
    setTracked({ key, snapshot, editing, rows: advanceQueue(tracked.key === key ? tracked.rows : [], snapshot, editing) });
  }
  const setEditor = useCallback((id: string, open: boolean) => setEditing(previous => {
    if (previous.has(id) === open) return previous;
    const next = new Set(previous);
    if (open) next.add(id); else next.delete(id);
    return next;
  }), []);
  const projection = useMemo(() => {
    const bubbles = new Map<string, CliQueueEntry>();
    const inserts = new Map<number, CliItem[]>();
    const streamEnd = tracked.rows.some(entry => entry.status === "pending") ? liveStreamEnd(items) : 0;
    const matched = new Set<string>();
    const replaced = new Set<string>();
    let users: Array<{ item: Extract<CliItem, { kind: "user" }>; text: string }> | undefined;
    for (const entry of tracked.rows) {
      if (guided.has(entry.id)) continue;
      const id = `outbox:${entry.clientMessageId ?? entry.id}`;
      let recorded: CliItem | undefined;
      if (["claimed", "sent", "confirmed"].includes(entry.status)) {
        users ??= items.flatMap(item => item.kind === "user" && !item.id.startsWith("pending:") && !item.id.startsWith("guide:")
          ? [{ item, text: plainPendingText(item.text) }] : []);
        const text = plainPendingText(entry.text);
        const record = users.find(({ item, text: body }) => item.ts >= entry.createdAt && body === text && !matched.has(item.id));
        if (record) {
          matched.add(record.item.id);
          // Do not move the anchor (and its metadata) into a different turn
          // just because the message was originally queued during that turn.
          if (record.item.turnId && !editing.has(entry.id)) continue;
          replaced.add(record.item.id);
          if (!editing.has(entry.id)) recorded = record.item;
        }
      }
      if (!recorded) bubbles.set(id, entry);
      const floor = entry.status === "pending" ? streamEnd : 0;
      let index = entry.createdAt ? floor : items.length;
      while (index < items.length && items[index].ts <= entry.createdAt) index++;
      const group = inserts.get(index) ?? [];
      // Keep placeholders out of command parsing and native turn calculations.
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
  }, [tracked.rows, items, guided, editing]);
  return { ...projection, setEditor };
}
