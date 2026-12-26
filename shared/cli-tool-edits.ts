// What an agent's file edit changed (docs/plans/2026-12-16-tone-ui-redesign.md §11), kept on transcript
// tool items so execution details can show the diff. Built on the device from the harness's own tool
// input; clipped so items stay small. A clipped side carries `clipped`, and the view says so.

export interface CliToolEdit {
  path: string;
  /** the text replaced; absent when the tool wrote a whole file */
  before?: string;
  after?: string;
  /** a unified diff or a Codex `apply_patch`, when that is what the tool took */
  patch?: string;
  clipped?: true;
}

export const CLI_EDIT_LIMITS = { files: 3, text: 2000, patch: 6000, path: 400 } as const;

type Rec = Record<string, unknown>;
const isRec = (value: unknown): value is Rec => !!value && typeof value === "object" && !Array.isArray(value);

/** Tools that change files, by name across harnesses (Claude, Codex, Gemini/AGY, ZCode). */
const EDIT_TOOL = /^(edit|multiedit|multi_edit|write|write_file|writefile|create_file|str_replace|str_replace_editor|replace|replace_file_content|multi_replace_file_content|write_to_file|edit_file|apply_patch|applypatch|patch)$/i;
const PATH_KEYS = ["file_path", "filepath", "targetfile", "target_file", "path", "filename", "file"];
const BEFORE_KEYS = ["oldtext", "old_string", "oldstring", "old_str", "targetcontent", "target_content"];
const AFTER_KEYS = ["newtext", "new_string", "newstring", "new_str", "replacementcontent", "replacement_content"];
const WHOLE_KEYS = ["content", "file_text", "codecontent", "code_content", "text"];

function field(input: Rec, keys: readonly string[]): string | undefined {
  const lower = new Map(Object.entries(input).map(([key, value]) => [key.toLowerCase(), value]));
  for (const key of keys) {
    const value = lower.get(key);
    if (typeof value === "string") return value;
  }
  return undefined;
}

const PATCH = /^\*\*\* (Begin Patch|Update File:|Add File:)|^diff --git |^@@ -\d/m;

function clip(text: string, max: number): { text: string; clipped: boolean } {
  return text.length > max ? { text: text.slice(0, max), clipped: true } : { text, clipped: false };
}

function edit(path: string, before: string | undefined, after: string): CliToolEdit {
  const b = before === undefined ? undefined : clip(before, CLI_EDIT_LIMITS.text), a = clip(after, CLI_EDIT_LIMITS.text);
  return {
    path: path.slice(0, CLI_EDIT_LIMITS.path),
    ...(b ? { before: b.text } : {}),
    after: a.text,
    ...(b?.clipped || a.clipped ? { clipped: true as const } : {}),
  };
}

/** The edits a tool call makes, read from its input; undefined for tools that do not edit files. */
export function toolEdits(name: string, input: unknown): CliToolEdit[] | undefined {
  let value = input;
  if (typeof value === "string" && value.trimStart().startsWith("{")) {
    try { value = JSON.parse(value); } catch { /* a raw patch or command */ }
  }
  const patchText = typeof value === "string" ? value : isRec(value) ? field(value, ["patch", "input", "diff"]) : undefined;
  if (patchText && PATCH.test(patchText) && (EDIT_TOOL.test(name) || typeof value === "string")) {
    const patch = clip(patchText, CLI_EDIT_LIMITS.patch);
    return [{ path: "", patch: patch.text, ...(patch.clipped ? { clipped: true as const } : {}) }];
  }
  if (!isRec(value) || !EDIT_TOOL.test(name)) return undefined;
  const path = field(value, PATH_KEYS) ?? "";
  if (Array.isArray(value.edits)) {
    const edits = value.edits.filter(isRec).flatMap(entry => {
      const before = field(entry, BEFORE_KEYS), after = field(entry, AFTER_KEYS);
      return before !== undefined && after !== undefined ? [edit(path, before, after)] : [];
    });
    return edits.length ? edits.slice(0, CLI_EDIT_LIMITS.files) : undefined;
  }
  const before = field(value, BEFORE_KEYS), after = field(value, AFTER_KEYS);
  if (before !== undefined && after !== undefined) return [edit(path, before, after)];
  const whole = field(value, WHOLE_KEYS);
  return whole !== undefined && path ? [edit(path, undefined, whole)] : undefined;
}

/** Edits as they arrive over the wire: shapes checked and limits re-applied. */
export function parseToolEdits(value: unknown): CliToolEdit[] | undefined {
  if (!Array.isArray(value)) return undefined;
  const edits = value.filter(isRec).slice(0, CLI_EDIT_LIMITS.files).flatMap((entry): CliToolEdit[] => {
    const path = typeof entry.path === "string" ? entry.path.slice(0, CLI_EDIT_LIMITS.path) : "";
    const text = (key: string, max: number) => typeof entry[key] === "string" ? (entry[key] as string).slice(0, max) : undefined;
    const patch = text("patch", CLI_EDIT_LIMITS.patch), before = text("before", CLI_EDIT_LIMITS.text), after = text("after", CLI_EDIT_LIMITS.text);
    if (patch === undefined && after === undefined) return [];
    return [{
      path,
      ...(before !== undefined ? { before } : {}),
      ...(after !== undefined ? { after } : {}),
      ...(patch !== undefined ? { patch } : {}),
      ...(entry.clipped === true ? { clipped: true as const } : {}),
    }];
  });
  return edits.length ? edits : undefined;
}
