import { parseCliPasteRanges, type CliItem, type CliPasteRange } from "../../../shared/cli-agents.ts";
import { LEADING_MEMORY_CONTEXT } from "../../../shared/cli-turn-text.ts";
import { hash, now, type CoreStore } from "../store.ts";

const lf = (text: string) => text.replace(/\r\n?/g, "\n");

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

export function withRecordedPastes(store: CoreStore, key: string, item: UserItem): UserItem {
  // Only Core can establish the correspondence; never trust display ranges from a device.
  if (item.pasteRanges) { item = { ...item }; delete item.pasteRanges; }
  const bound = store.get("SELECT op_id,layout FROM cli_agent_pastes WHERE session_key=? AND item_id=?", key, item.id);
  const rows = bound ? [bound] : store.all(
    `SELECT op_id,layout FROM cli_agent_pastes WHERE session_key=? AND item_id IS NULL AND sent_at BETWEEN ? AND ? ORDER BY sent_at,rowid`,
    key, item.ts - 30 * 60_000, item.ts + 2_000,
  );
  if (!rows.length) return item;
  // A fresh snapshot can include a recently typed identical prompt within the clock-skew allowance.
  if (!bound && store.get(`SELECT 1 FROM cli_agent_items WHERE session_key=? AND item_id=?
    UNION ALL SELECT 1 FROM cli_agent_conversation WHERE session_key=? AND item_id=? LIMIT 1`, key, item.id, key, item.id)) return item;
  const exact = hash(item.text);
  const body = item.text.replace(LEADING_MEMORY_CONTEXT, "").trim();
  const normalizedText = lf(body);
  const normalized = hash(normalizedText);
  for (const row of rows) {
    let layout: { exact: string; normalized: string; ranges: unknown; trimmed: unknown };
    try { layout = JSON.parse(store.decrypt(String(row.layout))); } catch { continue; }
    let ranges: CliPasteRange[] | undefined;
    if (layout?.exact === exact) ranges = parseCliPasteRanges(item.text, layout.ranges);
    else if (layout?.normalized === normalized && body) {
      const trimmed = parseCliPasteRanges(normalizedText, layout.trimmed);
      if (!trimmed) continue;
      const startOfBody = item.text.trimEnd().length - body.length;
      // Each native CRLF contributes one extra UTF-16 unit versus the normalized offsets.
      let cursor = 0, extra = 0;
      const offset = (index: number) => {
        while (cursor < index + extra) {
          if (body[cursor] === "\r" && body[cursor + 1] === "\n") extra++;
          cursor++;
        }
        return startOfBody + cursor;
      };
      ranges = trimmed.map(({ start, length }) => {
        const from = offset(start);
        return { start: from, length: offset(start + length) - from };
      });
    }
    if (!ranges) continue;
    if (!bound) store.run("UPDATE cli_agent_pastes SET item_id=? WHERE op_id=?", item.id, row.op_id);
    return { ...item, pasteRanges: ranges };
  }
  return item;
}
