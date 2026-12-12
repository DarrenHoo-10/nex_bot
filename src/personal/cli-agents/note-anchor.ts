import { CLI_NOTE_CONTEXT, type CliNoteContext } from "../../../shared/cli-agents";
import type { Note } from "./WorkbenchReview";

// DOM Range offsets count UTF-16 code units. Don't cut a surrogate pair at the far edge.
export function noteContext(text: string, start: number, end: number): CliNoteContext {
  return {
    prefix: text.slice(Math.max(0, start - CLI_NOTE_CONTEXT), start).replace(/^[\uDC00-\uDFFF]/, ""),
    suffix: text.slice(end, end + CLI_NOTE_CONTEXT).replace(/[\uD800-\uDBFF]$/, ""),
  };
}

function contextScore(text: string, start: number, end: number, { prefix, suffix }: CliNoteContext): number {
  let left = 0, right = 0;
  while (left < prefix.length && prefix[prefix.length - 1 - left] === text[start - 1 - left]) left++;
  while (right < suffix.length && suffix[right] === text[end + right]) right++;
  const matched = text.slice(start - left, start) + text.slice(end, end + right);
  return /[\p{L}\p{N}]/u.test(matched) ? left + right : 0;
}

export function noteOffset(text: string, { quote, start, end, context }: Pick<Note, "quote" | "start" | "end" | "context">): number | undefined {
  if (!quote) return;
  if (start >= 0 && end === start + quote.length && text.startsWith(quote, start) &&
      (!context || (text.endsWith(context.prefix, start) && text.startsWith(context.suffix, end)))) return start;

  const first = text.indexOf(quote);
  if (first < 0) return;
  if (text.indexOf(quote, first + 1) < 0) return first;
  if (!context) return;

  // An ambiguous quote stays in the composer's notes list, never on a guessed occurrence.
  let best: number | undefined;
  let bestScore = 0;
  for (let at = first; at >= 0; at = text.indexOf(quote, at + 1)) {
    const score = contextScore(text, at, at + quote.length, context);
    if (score > bestScore) { best = at; bestScore = score; }
    else if (score === bestScore) best = undefined;
  }
  return best;
}
