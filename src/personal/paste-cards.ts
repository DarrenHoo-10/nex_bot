import { MAX_SEND_TEXT, utf8ByteLength } from "../../shared/cli-agents";

export const PASTE_CARD_THRESHOLD = 200;
export const PASTE_CARD_LABEL = "粘贴文本";
export const PASTE_CARD_PREVIEW_LIMIT = 36;

export interface PastedTextCard {
  id: string;
  content: string;
}

const cardBytes = new WeakMap<PastedTextCard, number>();
const segmentBytes = new WeakMap<readonly string[], number>();

/** Strictly more than 200 Unicode code points triggers a text card, inspecting at most 201 code points. */
export function isLongTextPaste(text: string): boolean {
  if (text.length <= PASTE_CARD_THRESHOLD) return false;
  if (text.length > PASTE_CARD_THRESHOLD * 2) return true;
  let count = 0;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
      const next = text.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) i += 1;
    }
    if (++count > PASTE_CARD_THRESHOLD) return true;
  }
  return false;
}

/** True when clipboard data contains any file entry so non-media file pastes are not treated as plain text. */
export function hasClipboardFiles(
  clipboardData: { items?: ArrayLike<{ kind?: string }> | null; files?: ArrayLike<unknown> | null } | null | undefined,
): boolean {
  if (clipboardData?.files?.length) return true;
  const items = clipboardData?.items;
  if (!items) return false;
  for (let i = 0; i < items.length; i += 1) {
    if (items[i]?.kind === "file") return true;
  }
  return false;
}

export function createPastedTextCard(content: string): PastedTextCard {
  return { id: crypto.randomUUID(), content };
}

/** Keep the composer card cheap to lay out even when the first line is huge. */
export function pastedTextPreview(content: string, limit = PASTE_CARD_PREVIEW_LIMIT): string {
  let offset = 0;
  while (offset <= content.length) {
    const newline = content.indexOf("\n", offset);
    const line = content.slice(offset, newline < 0 ? content.length : newline).trim();
    if (line) {
      if (limit < 2) return "…";
      let end = 0;
      let count = 0;
      for (const character of line) {
        if (count >= limit - 1) return `${line.slice(0, end)}…`;
        end += character.length;
        count += 1;
      }
      return line;
    }
    if (newline < 0) break;
    offset = newline + 1;
  }
  return PASTE_CARD_LABEL;
}

/** Return trimmed `[start, end)` UTF-16 bounds without allocating a sliced copy. */
export function trimmedBounds(text: string): { start: number; end: number } {
  let start = 0;
  let end = text.length;
  while (start < end && /\s/.test(text[start])) start += 1;
  while (end > start && /\s/.test(text[end - 1])) end -= 1;
  return { start, end };
}

function cachedCardBytes(card: PastedTextCard): number {
  let bytes = cardBytes.get(card);
  if (bytes === undefined) {
    bytes = utf8ByteLength(card.content);
    cardBytes.set(card, bytes);
  }
  return bytes;
}

/**
 * Check whether joining `fixed`, `text.trim()`, and non-empty `cards` with `"\n\n"` exceeds `limit` UTF-8 bytes.
 * Uses UTF-16 length bounds (`[len, len * 3]`) first to accept/reject without allocation, and only at the
 * boundary calls `utf8ByteLength` with per-instance caching for immutable cards and fixed segment arrays.
 */
export function exceedsPasteBodyLimit(
  fixed: readonly string[],
  text: string,
  cards: readonly PastedTextCard[],
  limit = MAX_SEND_TEXT,
  range = trimmedBounds(text),
): boolean {
  const textLen = Math.max(0, range.end - range.start);
  let count = textLen > 0 ? 1 : 0;
  let minLen = textLen;
  for (const part of fixed) {
    if (part.length > 0) {
      count += 1;
      minLen += part.length;
    }
  }
  for (const card of cards) {
    if (card.content.length > 0) {
      count += 1;
      minLen += card.content.length;
    }
  }
  const sep = count > 1 ? (count - 1) * 2 : 0;
  if (minLen + sep > limit) return true;
  if (minLen * 3 + sep <= limit) return false;
  let remaining = limit - sep;
  if (fixed.length > 0) {
    let bytes = segmentBytes.get(fixed);
    if (bytes === undefined) {
      bytes = 0;
      for (const part of fixed) {
        if (part.length > 0) bytes += utf8ByteLength(part);
      }
      segmentBytes.set(fixed, bytes);
    }
    remaining -= bytes;
    if (remaining < 0) return true;
  }
  for (const card of cards) {
    if (card.content.length > 0) {
      remaining -= cachedCardBytes(card);
      if (remaining < 0) return true;
    }
  }
  if (textLen > remaining) return true;
  if (textLen * 3 <= remaining) return false;
  const trimmed = range.start === 0 && range.end === text.length ? text : text.slice(range.start, range.end);
  return utf8ByteLength(trimmed) > remaining;
}

/** Combine composer text with pasted cards without trimming newlines or indentation inside cards. */
export function combineTextAndPasteCards(text: string, cards: readonly PastedTextCard[]): string {
  const parts: string[] = [];
  if (text.trim().length > 0) parts.push(text.trim());
  for (const card of cards) {
    if (card.content.length > 0) parts.push(card.content);
  }
  return parts.join("\n\n");
}

/** Insert a card's full original content back into the textarea at cursor (or append). */
export function insertPasteCardIntoText(
  current: string,
  content: string,
  selectionStart?: number | null,
  selectionEnd?: number | null,
): string {
  if (typeof selectionStart === "number" && typeof selectionEnd === "number") {
    return current.slice(0, selectionStart) + content + current.slice(selectionEnd);
  }
  if (!current.length) return content;
  return current.endsWith("\n") ? current + content : `${current}\n${content}`;
}
