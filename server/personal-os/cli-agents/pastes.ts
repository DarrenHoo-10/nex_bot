import { parseCliPasteRanges, type CliItem, type CliPasteRange } from "../../../shared/cli-agents.ts";
import { LEADING_MEMORY_CONTEXT } from "../../../shared/cli-turn-text.ts";
import { hash, now, type CoreStore } from "../store.ts";

const lf = (text: string) => text.replace(/\r\n?/g, "\n");

/** Item times come from the device's clock, `sent_at` from Core's. A computer whose time sync has stopped runs seconds behind. */
const DEVICE_CLOCK_BEHIND_MS = 5 * 60_000;

/** Only keep whole pasted blocks outside the edited span. */
export function editedPastes(previous: string, ranges: CliPasteRange[] | undefined, text: string): CliPasteRange[] | undefined {
  if (!ranges || previous === text) return ranges;
  const limit = Math.min(previous.length, text.length);
  let prefix = 0, suffix = 0;
  while (prefix < limit && previous[prefix] === text[prefix]) prefix++;
  while (suffix < limit - prefix && previous.at(-1 - suffix) === text.at(-1 - suffix)) suffix++;
  const kept: CliPasteRange[] = [];
  for (const range of ranges) {
    if (range.start + range.length <= prefix) kept.push(range);
    else if (range.start >= previous.length - suffix) kept.push({ ...range, start: range.start + text.length - previous.length });
  }
  return kept.length ? kept : undefined;
}

// A native transcript doesn't carry the request id. Bind the first matching echo once,
// before caching it, so a later hand-typed copy of the same words stays ordinary text.
export function recordPastes(store: CoreStore, key: string, opId: string, text: string, ranges: CliPasteRange[]) {
  const normalized = lf(text);
  const left = normalized.length - normalized.trimStart().length;
  const right = normalized.trimEnd().length;
  let raw = 0, normalizedOffset = 0;
  const offset = (index: number) => {
    while (raw < index) {
      if (text[raw] === "\r" && text[raw + 1] === "\n") raw++;
      raw++;
      normalizedOffset++;
    }
    return normalizedOffset;
  };
  const trimmed = ranges.map(({ start, length }) => {
    const from = Math.max(left, offset(start));
    return { start: from - left, length: Math.min(right, offset(start + length)) - from };
  });
  store.insert("cli_agent_pastes", {
    op_id: opId, session_key: key, sent_at: now(),
    layout: store.encrypt(JSON.stringify({ exact: hash(text), ranges, normalized: hash(normalized.trim()), trimmed })),
  });
}

type UserItem = Extract<CliItem, { kind: "user" }>;

/** The recorded ranges placed in `text`, when `text` is the message that was sent. */
function recordedRanges(store: CoreStore, encrypted: unknown, text: string): CliPasteRange[] | undefined {
  let layout: { exact: string; normalized: string; ranges: unknown; trimmed: unknown };
  try { layout = JSON.parse(store.decrypt(String(encrypted))); } catch { return undefined; }
  if (layout?.exact === hash(text)) return parseCliPasteRanges(text, layout.ranges);
  const body = text.replace(LEADING_MEMORY_CONTEXT, "").trim();
  const normalizedText = lf(body);
  if (!body || layout?.normalized !== hash(normalizedText)) return undefined;
  const trimmed = parseCliPasteRanges(normalizedText, layout.trimmed);
  if (!trimmed) return undefined;
  const startOfBody = text.trimEnd().length - body.length;
  // Each native CRLF contributes one extra UTF-16 unit versus the normalized offsets.
  let cursor = 0, extra = 0;
  const offset = (index: number) => {
    while (cursor < index + extra) {
      if (body[cursor] === "\r" && body[cursor + 1] === "\n") extra++;
      cursor++;
    }
    return startOfBody + cursor;
  };
  return trimmed.map(({ start, length }) => {
    const from = offset(start);
    return { start: from, length: offset(start + length) - from };
  });
}

export function withRecordedPastes(store: CoreStore, key: string, item: UserItem): UserItem {
  // Only Core can establish the correspondence; never trust display ranges from a device.
  if (item.pasteRanges) { item = { ...item }; delete item.pasteRanges; }
  const bound = store.get("SELECT op_id,layout FROM cli_agent_pastes WHERE session_key=? AND item_id=?", key, item.id);
  // AGY shows a sent message under a temporary id, then under its own `agy:<step>`, so the latter also takes a record bound to the former.
  const rows = bound ? [{ ...bound, item_id: item.id }] : store.all(
    `SELECT op_id,item_id,layout FROM cli_agent_pastes WHERE session_key=? AND (item_id IS NULL OR (item_id NOT LIKE 'agy:%' AND ? LIKE 'agy:%'))
     AND sent_at BETWEEN ? AND ? ORDER BY sent_at,rowid`,
    key, item.id, item.ts - 30 * 60_000, item.ts + DEVICE_CLOCK_BEHIND_MS,
  );
  if (!rows.length) return item;
  // A fresh snapshot can include a recently typed identical prompt within the clock-skew allowance.
  const seen = !bound && !!store.get(`SELECT 1 FROM cli_agent_items WHERE session_key=? AND item_id=?
    UNION ALL SELECT 1 FROM cli_agent_conversation WHERE session_key=? AND item_id=? LIMIT 1`, key, item.id, key, item.id);
  for (const row of rows) {
    if (row.item_id === null && seen) continue;
    const ranges = recordedRanges(store, row.layout, item.text);
    if (!ranges) continue;
    if (row.item_id === null) store.run("UPDATE cli_agent_pastes SET item_id=? WHERE op_id=?", item.id, row.op_id);
    return { ...item, pasteRanges: ranges };
  }
  return item;
}
