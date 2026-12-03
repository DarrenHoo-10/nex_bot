// Pure in-session fuzzy search and shortcut helpers for PC session views
// (NexAgent transcripts and NexBot assistant conversations). No React, no DOM.

export interface SearchableEntry {
  /** Stable identifier of the message/block to scroll to and highlight. */
  id: string;
  /** Enclosing collapsed progress group id (e.g. MoreContent), if any. */
  progressId?: string;
  /** Enclosing collapsed activity block id, if any. */
  activityId?: string;
  /** Primary searchable text (raw message / tool text). */
  text: string;
  /** Secondary searchable text (e.g. rendered translation currently shown on screen). */
  altText?: string;
}

export interface TextSpan {
  start: number;
  end: number;
}

export interface FuzzyTermHit extends TextSpan {
  /** 0 = exact substring, 1 = separator-insensitive substring, 2 = tight fuzzy subsequence */
  tier: 0 | 1 | 2;
}

export interface TranscriptSearchMatch {
  id: string;
  progressId?: string;
  activityId?: string;
  start: number;
  end: number;
  snippet: string;
  tier: 0 | 1 | 2;
  fromAlt?: boolean;
}

const SEPARATOR_RE = /[\s_\-./:\\]+/;
const PARAGRAPH_BREAK = /\r?\n[^\S\r\n]*\r?\n/;
const MAX_FUZZY_GAP = 6;
const MAX_SPANS_PER_TERM = 40;
const SNIPPET_MAX = 88;
const SNIPPET_LEAD = 26;

/** Whitespace-separated unique lower-cased search terms. */
export function splitSearchTerms(query: string): string[] {
  const terms: string[] = [];
  for (const raw of query.trim().toLowerCase().split(/\s+/)) {
    if (raw && !terms.includes(raw)) terms.push(raw);
  }
  return terms;
}

interface NormalizedText {
  chars: string;
  /** Original index in source string for each char in `chars`. */
  map: number[];
}

function normalizeSeparators(source: string): NormalizedText {
  const lower = source.toLowerCase();
  let chars = "";
  const map: number[] = [];
  for (let i = 0; i < lower.length; i += 1) {
    const ch = lower[i]!;
    if (SEPARATOR_RE.test(ch)) continue;
    chars += ch;
    map.push(i);
  }
  return { chars, map };
}

function isWordBoundary(source: string, index: number): boolean {
  if (index <= 0) return true;
  const prev = source[index - 1]!;
  const cur = source[index]!;
  if (SEPARATOR_RE.test(prev)) return true;
  // camelCase boundary: lowercase followed by uppercase
  if (prev >= "a" && prev <= "z" && cur >= "A" && cur <= "Z") return true;
  return false;
}

/**
 * Matches a single lower-cased term against `text` using 3 progressive tiers:
 * - Tier 0: case-insensitive exact substring
 * - Tier 1: separator-insensitive substring (`claudecode` -> `Claude Code`, `quotacache` -> `quota_cache`)
 * - Tier 2: tight bounded fuzzy subsequence (`配额刷新` -> `配额数据手动刷新`, `strob` -> `StreamObserver`)
 */
export function matchFuzzyTerm(text: string, rawTerm: string): FuzzyTermHit | null {
  const term = rawTerm.trim().toLowerCase();
  if (!term || !text) return null;

  const lower = text.toLowerCase();
  const exact = lower.indexOf(term);
  if (exact >= 0) {
    return { start: exact, end: exact + term.length, tier: 0 };
  }

  const normTerm = normalizeSeparators(term).chars;
  if (normTerm.length < 2) return null;

  const norm = normalizeSeparators(text);
  for (let normIdx = norm.chars.indexOf(normTerm); normIdx >= 0; normIdx = norm.chars.indexOf(normTerm, normIdx + 1)) {
    const start = norm.map[normIdx]!;
    const end = norm.map[normIdx + normTerm.length - 1]! + 1;
    if (!PARAGRAPH_BREAK.test(text.slice(start, end))) return { start, end, tier: 1 };
  }

  // Tier 2: bounded tight subsequence inside a compact span (no cross-paragraph matches).
  const firstChar = normTerm[0]!;
  const maxSpan = Math.max(normTerm.length * 4, normTerm.length + 12);
  let best: { start: number; end: number; score: number } | null = null;

  for (let startPos = norm.chars.indexOf(firstChar); startPos >= 0; startPos = norm.chars.indexOf(firstChar, startPos + 1)) {
    const origStart = norm.map[startPos]!;
    let prevOrig = origStart;
    let cursor = startPos + 1;
    let ok = true;

    for (let ti = 1; ti < normTerm.length; ti += 1) {
      const target = normTerm[ti]!;
      let found = -1;
      while (cursor < norm.chars.length) {
        const orig = norm.map[cursor]!;
        const gap = orig - prevOrig - 1;
        if (gap > MAX_FUZZY_GAP || orig - origStart + 1 > maxSpan) break;
        if (norm.chars[cursor] === target) {
          // Never bridge across a blank line / paragraph break.
          if (!PARAGRAPH_BREAK.test(text.slice(prevOrig, orig))) {
            found = cursor;
            break;
          }
        }
        cursor += 1;
      }
      if (found < 0) {
        ok = false;
        break;
      }
      prevOrig = norm.map[found]!;
      cursor = found + 1;
    }

    if (!ok) continue;
    const origEnd = prevOrig + 1;
    const span = origEnd - origStart;
    const boundaryBonus = isWordBoundary(text, origStart) ? 0 : 2;
    const score = span + boundaryBonus;
    if (!best || score < best.score) {
      best = { start: origStart, end: origEnd, score };
      if (span === normTerm.length) break;
    }
  }

  return best ? { start: best.start, end: best.end, tier: 2 } : null;
}

/** Builds a compact single-line preview snippet centered around `[start, end)`. */
export function buildMatchSnippet(text: string, start: number, end: number, max = SNIPPET_MAX): string {
  const flat = text.replace(/\s+/g, " ").trim();
  if (flat.length <= max) return flat;
  const clamped = Math.max(0, Math.min(start, text.length));
  const flatIndex = text.slice(0, clamped).replace(/\s+/g, " ").trimStart().length;
  const spanLen = Math.max(1, end - start);
  const lead = Math.min(SNIPPET_LEAD, Math.max(8, Math.floor((max - spanLen) / 2)));
  let from = Math.max(0, Math.min(flatIndex - lead, flat.length - max));
  const to = Math.min(flat.length, from + max);
  const head = from > 0;
  const tail = to < flat.length;
  if (head) from += 1;
  const body = flat.slice(from, tail ? to - 1 : to).trim();
  return `${head ? "…" : ""}${body}${tail ? "…" : ""}`;
}

function matchEntryText(text: string, terms: readonly string[]): FuzzyTermHit | null {
  if (!text || !terms.length) return null;
  let primary: FuzzyTermHit | null = null;
  let worstTier: 0 | 1 | 2 = 0;
  for (let i = 0; i < terms.length; i += 1) {
    const hit = matchFuzzyTerm(text, terms[i]!);
    if (!hit) return null;
    if (hit.tier > worstTier) worstTier = hit.tier;
    if (i === 0) primary = hit;
  }
  return primary ? { ...primary, tier: worstTier } : null;
}

/**
 * Searches session entries in chronological order (oldest -> newest).
 * Every whitespace-separated term in `query` must match within an entry (either
 * in `text` or in `altText`, or across both when a query mixes original & translated words).
 */
export function searchTranscriptEntries(entries: readonly SearchableEntry[], query: string): TranscriptSearchMatch[] {
  const terms = splitSearchTerms(query);
  if (!terms.length) return [];

  const matches: TranscriptSearchMatch[] = [];
  for (const entry of entries) {
    const primaryHit = matchEntryText(entry.text, terms);
    const altHit = entry.altText ? matchEntryText(entry.altText, terms) : null;

    if (primaryHit && (!altHit || primaryHit.tier <= altHit.tier)) {
      matches.push({
        id: entry.id,
        ...(entry.progressId ? { progressId: entry.progressId } : {}),
        ...(entry.activityId ? { activityId: entry.activityId } : {}),
        start: primaryHit.start,
        end: primaryHit.end,
        snippet: buildMatchSnippet(entry.text, primaryHit.start, primaryHit.end),
        tier: primaryHit.tier,
      });
      continue;
    }

    if (altHit && entry.altText) {
      matches.push({
        id: entry.id,
        ...(entry.progressId ? { progressId: entry.progressId } : {}),
        ...(entry.activityId ? { activityId: entry.activityId } : {}),
        start: altHit.start,
        end: altHit.end,
        snippet: buildMatchSnippet(entry.altText, altHit.start, altHit.end),
        tier: altHit.tier,
        fromAlt: true,
      });
      continue;
    }

    // Multi-term fallback: allow terms to match across raw text + rendered translation.
    if (terms.length > 1 && entry.altText) {
      const combined = `${entry.text}\n${entry.altText}`;
      const hit = matchEntryText(combined, terms);
      if (hit) {
        const inAlt = hit.start > entry.text.length;
        const source = inAlt ? entry.altText : entry.text;
        const offset = inAlt ? entry.text.length + 1 : 0;
        const start = Math.max(0, hit.start - offset);
        const end = Math.min(source.length, Math.max(start + 1, hit.end - offset));
        matches.push({
          id: entry.id,
          ...(entry.progressId ? { progressId: entry.progressId } : {}),
          ...(entry.activityId ? { activityId: entry.activityId } : {}),
          start,
          end,
          snippet: buildMatchSnippet(source, start, end),
          tier: hit.tier,
          ...(inAlt ? { fromAlt: true } : {}),
        });
      }
    }
  }
  return matches;
}

/**
 * Finds all non-overlapping highlight spans in `text` for every term in `query`
 * (used for inline text highlighting inside matched transcript elements).
 */
export function findHighlightSpans(text: string, query: string): TextSpan[] {
  const terms = splitSearchTerms(query);
  if (!terms.length || !text) return [];
  const lower = text.toLowerCase();
  const spans: TextSpan[] = [];

  for (const term of terms) {
    let foundExact = 0;
    for (let pos = lower.indexOf(term); pos >= 0 && foundExact < MAX_SPANS_PER_TERM; pos = lower.indexOf(term, pos + term.length)) {
      spans.push({ start: pos, end: pos + term.length });
      foundExact += 1;
    }
    if (foundExact > 0) continue;

    const normTerm = normalizeSeparators(term).chars;
    if (normTerm.length >= 2) {
      const norm = normalizeSeparators(text);
      let foundNorm = 0;
      for (let pos = norm.chars.indexOf(normTerm); pos >= 0 && foundNorm < MAX_SPANS_PER_TERM; pos = norm.chars.indexOf(normTerm, pos + normTerm.length)) {
        spans.push({ start: norm.map[pos]!, end: norm.map[pos + normTerm.length - 1]! + 1 });
        foundNorm += 1;
      }
      if (foundNorm > 0) continue;
    }

    const fuzzy = matchFuzzyTerm(text, term);
    if (fuzzy) spans.push({ start: fuzzy.start, end: fuzzy.end });
  }

  if (spans.length <= 1) return spans;
  spans.sort((a, b) => a.start - b.start || a.end - b.end);
  const merged: TextSpan[] = [spans[0]!];
  for (let i = 1; i < spans.length; i += 1) {
    const next = spans[i]!;
    const prev = merged[merged.length - 1]!;
    if (next.start <= prev.end) {
      prev.end = Math.max(prev.end, next.end);
    } else {
      merged.push(next);
    }
  }
  return merged;
}

export interface FindShortcutKeyEvent {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
}

/** True for Cmd+F on macOS and Ctrl+F on Windows/Linux. */
export function isSessionFindShortcut(event: FindShortcutKeyEvent, mac: boolean): boolean {
  if (event.altKey || event.shiftKey || event.key.toLowerCase() !== "f") return false;
  return mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
}

export function isMacDesktop(): boolean {
  if (typeof navigator === "undefined") return false;
  return /Mac/i.test(navigator.platform || navigator.userAgent) && !/iPhone|iPad|iPod/i.test(navigator.userAgent);
}

/** Formats the match counter pill ("3/12", "无结果", or "" for empty query). */
export function formatFindCount(query: string, index: number, total: number): string {
  if (!query.trim()) return "";
  if (total <= 0) return "无结果";
  const safeIndex = Math.max(0, Math.min(index, total - 1));
  return `${safeIndex + 1}/${total}`;
}
