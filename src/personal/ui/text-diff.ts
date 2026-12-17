// Line and word diffs for code views (docs/plans/2026-12-16-tone-ui-redesign.md §11): an edit an agent
// proposes or made, shown as a unified diff with word-level marks. Pure functions, no React.

export type DiffKind = "ctx" | "add" | "del";
export interface DiffPiece { text: string; change?: "add" | "del" }
export interface DiffRow { kind: DiffKind; old?: number; cur?: number; pieces: DiffPiece[] }
/** Unchanged lines folded away; `rows` are shown when it is opened. */
export interface DiffFold { kind: "fold"; rows: DiffRow[] }
/** A hunk header of a patch (`@@ … @@`), shown as a quiet separator. */
export interface DiffHunk { kind: "hunk"; text: string }
export type DiffLine = DiffRow | DiffFold | DiffHunk;
export interface DiffFile { path: string; lines: DiffLine[]; added: number; removed: number }

type Op = "=" | "-" | "+";
/** Beyond this many lines a diff is shown as a plain replacement rather than computed. */
const MAX_LINES = 6000;
/** Beyond this many differing lines the edit script stops and falls back to a replacement. */
const MAX_EDITS = 2000;

/** Myers' shortest edit script. Snapshots only the reachable diagonals, so memory grows with the
 * number of differences, not with the length of the texts. */
export function editScript<T>(a: readonly T[], b: readonly T[]): Op[] | undefined {
  const n = a.length, m = b.length;
  if (!n) return Array<Op>(m).fill("+");
  if (!m) return Array<Op>(n).fill("-");
  const limit = Math.min(n + m, MAX_EDITS), offset = limit + 1;
  const v = new Int32Array(2 * limit + 3);
  const trace: Int32Array[] = [];
  let reached = -1;
  for (let d = 0; d <= limit && reached < 0; d++) {
    trace.push(v.slice(offset - d - 1, offset + d + 2));
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && v[offset + k - 1] < v[offset + k + 1]) ? v[offset + k + 1] : v[offset + k - 1] + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) { x++; y++; }
      v[offset + k] = x;
      if (x >= n && y >= m) { reached = d; break; }
    }
  }
  if (reached < 0) return undefined;
  const ops: Op[] = [];
  let x = n, y = m;
  for (let d = reached; d > 0; d--) {
    const snap = trace[d], at = (k: number) => snap[k + d + 1];
    const k = x - y;
    const prevK = k === -d || (k !== d && at(k - 1) < at(k + 1)) ? k + 1 : k - 1;
    const prevX = at(prevK), prevY = prevX - prevK;
    while (x > prevX && y > prevY) { ops.push("="); x--; y--; }
    ops.push(prevK === k + 1 ? "+" : "-");
    x = prevX;
    y = prevY;
  }
  while (x > 0 && y > 0) { ops.push("="); x--; y--; }
  return ops.reverse();
}

/** Words, runs of spaces and single other characters (so Chinese compares character by character). */
const TOKEN = /[A-Za-z0-9_]+|\s+|[^\sA-Za-z0-9_]/gu;

function merge(pieces: DiffPiece[]): DiffPiece[] {
  const out: DiffPiece[] = [];
  for (const piece of pieces) {
    const last = out.at(-1);
    if (last && last.change === piece.change) last.text += piece.text;
    else out.push({ ...piece });
  }
  return out;
}

/** Word-level marks for a removed line and the line that replaced it; undefined when the two have
 * too little in common for marks to help. */
export function wordPieces(before: string, after: string): [DiffPiece[], DiffPiece[]] | undefined {
  const a = before.match(TOKEN) ?? [], b = after.match(TOKEN) ?? [];
  if (!a.length || !b.length || a.length * b.length > 60_000) return undefined;
  const ops = editScript(a, b);
  if (!ops) return undefined;
  const del: DiffPiece[] = [], add: DiffPiece[] = [];
  let i = 0, j = 0, same = 0;
  for (const op of ops) {
    if (op === "=") { if (a[i].trim()) same += a[i].length; del.push({ text: a[i++] }); add.push({ text: b[j++] }); }
    else if (op === "-") del.push({ text: a[i++], change: "del" });
    else add.push({ text: b[j++], change: "add" });
  }
  const longest = Math.max(before.replace(/\s/g, "").length, after.replace(/\s/g, "").length);
  if (!longest || same / longest < 0.35) return undefined;
  return [merge(del), merge(add)];
}

/** Pairs each run of removed lines with the added run right after it, line by line, for word marks. */
function markWords(rows: DiffRow[]): DiffRow[] {
  for (let i = 0; i < rows.length;) {
    if (rows[i].kind !== "del") { i++; continue; }
    let j = i;
    while (j < rows.length && rows[j].kind === "del") j++;
    let k = j;
    while (k < rows.length && rows[k].kind === "add") k++;
    for (let p = 0; p < Math.min(j - i, k - j); p++) {
      const del = rows[i + p], add = rows[j + p];
      const marks = wordPieces(del.pieces.map(piece => piece.text).join(""), add.pieces.map(piece => piece.text).join(""));
      if (marks) { del.pieces = marks[0]; add.pieces = marks[1]; }
    }
    i = k;
  }
  return rows;
}

const splitLines = (text: string) => {
  const lines = text.replace(/\r\n?/g, "\n").split("\n");
  if (lines.length > 1 && lines.at(-1) === "") lines.pop();
  return text ? lines : [];
};

/** Rows of a unified diff between two texts, numbered from `firstLine` (1 when unknown). */
export function diffTexts(before: string, after: string, firstLine = 1): DiffRow[] {
  const a = splitLines(before), b = splitLines(after);
  const ops = a.length + b.length <= MAX_LINES ? editScript(a, b) : undefined;
  const script = ops ?? [...Array<Op>(a.length).fill("-"), ...Array<Op>(b.length).fill("+")];
  const rows: DiffRow[] = [];
  let i = 0, j = 0;
  for (const op of script) {
    if (op === "=") {
      rows.push({ kind: "ctx", old: firstLine + i, cur: firstLine + j, pieces: [{ text: a[i] }] });
      i++;
      j++;
    } else if (op === "-") rows.push({ kind: "del", old: firstLine + i, pieces: [{ text: a[i++] }] });
    else rows.push({ kind: "add", cur: firstLine + j, pieces: [{ text: b[j++] }] });
  }
  return markWords(rows);
}

/** Keeps `context` unchanged lines around each change and folds the longer unchanged runs. */
export function foldContext(rows: readonly DiffRow[], context = 3): DiffLine[] {
  const out: DiffLine[] = [];
  for (let i = 0; i < rows.length;) {
    if (rows[i].kind !== "ctx") { out.push(rows[i++]); continue; }
    let j = i;
    while (j < rows.length && rows[j].kind === "ctx") j++;
    const head = i === 0 ? 0 : context, tail = j === rows.length ? 0 : context;
    if (j - i > head + tail + 1) {
      out.push(...rows.slice(i, i + head), { kind: "fold", rows: rows.slice(i + head, j - tail) }, ...rows.slice(j - tail, j));
    } else out.push(...rows.slice(i, j));
    i = j;
  }
  return out;
}

const count = (lines: readonly DiffLine[], kind: "add" | "del") =>
  lines.reduce((sum, line) => sum + (line.kind === kind ? 1 : 0), 0);

/** One file's diff between two texts, folded for reading. */
export function diffFile(path: string, before: string, after: string): DiffFile {
  const lines = foldContext(diffTexts(before, after));
  return { path, lines, added: count(lines, "add"), removed: count(lines, "del") };
}

/** Whether a text reads as a patch: unified diff (`diff --git`, `---`/`+++`, `@@`) or Codex `apply_patch`. */
export function looksLikePatch(text: string): boolean {
  return /^\*\*\* (Begin Patch|Update File:|Add File:|Delete File:)/m.test(text)
    || (/^@@ .*@@/m.test(text) && /^[+-]/m.test(text))
    || /^diff --git /m.test(text);
}

/** Files of a unified diff or a Codex `apply_patch`, with word marks between paired lines. */
export function parsePatch(text: string): DiffFile[] {
  const files: { path: string; rows: (DiffRow | DiffHunk)[] }[] = [];
  let file: { path: string; rows: (DiffRow | DiffHunk)[] } | undefined;
  let old: number | undefined, cur: number | undefined;
  // `diff --git` names the file; the `---`/`+++` pair right after it belongs to the same file
  let gitHeader = false;
  const open = (path: string) => { file = { path, rows: [] }; files.push(file); old = cur = undefined; };
  const lines = splitLines(text);
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const command = /^\*\*\* (Update File|Add File|Delete File|Move to): (.+)$/.exec(line);
    if (command) {
      if (command[1] === "Move to" && file) file.path = command[2].trim();
      else open(command[2].trim());
      continue;
    }
    if (/^\*\*\* (Begin|End) Patch/.test(line) || line === "*** End of File" || line.startsWith("\\ No newline")) continue;
    const git = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
    if (git) { open(git[2]); gitHeader = true; continue; }
    if (/^(index |new file mode|deleted file mode|similarity index|rename (from|to) )/.test(line)) continue;
    // a file header is a `---` line followed by `+++`; a lone `--- x` inside a hunk is a removed line
    if (line.startsWith("--- ") && lines[i + 1]?.startsWith("+++ ")) {
      const minus = line.slice(4).replace(/^a\//, "").trim(), plus = lines[i + 1].slice(4).replace(/^b\//, "").trim();
      const path = plus !== "/dev/null" ? plus : minus !== "/dev/null" ? minus : "";
      if (gitHeader && file) { if (!file.path) file.path = path; }
      else open(path);
      gitHeader = false;
      i++;
      continue;
    }
    if (line.startsWith("@@")) {
      gitHeader = false;
      if (!file) open("");
      const numbers = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(line);
      old = numbers ? Number(numbers[1]) : undefined;
      cur = numbers ? Number(numbers[2]) : undefined;
      file!.rows.push({ kind: "hunk", text: numbers ? line.replace(/^@@.*?@@ ?/, "").trim() : line.replace(/^@@ ?/, "").trim() });
      continue;
    }
    if (!file) continue;
    const mark = line[0], body = line.slice(1);
    if (mark === "+") file.rows.push({ kind: "add", cur: cur === undefined ? undefined : cur++, pieces: [{ text: body }] });
    else if (mark === "-") file.rows.push({ kind: "del", old: old === undefined ? undefined : old++, pieces: [{ text: body }] });
    else if (mark === " " || line === "") {
      file.rows.push({ kind: "ctx", old: old === undefined ? undefined : old++, cur: cur === undefined ? undefined : cur++, pieces: [{ text: body }] });
    }
  }
  return files.filter(entry => entry.rows.some(row => row.kind === "add" || row.kind === "del")).map(entry => {
    // word marks pair lines within one hunk, never across hunks
    let run: DiffRow[] = [];
    for (const row of entry.rows) {
      if (row.kind === "hunk") { markWords(run); run = []; } else run.push(row);
    }
    markWords(run);
    const lines = entry.rows.filter(row => row.kind !== "hunk" || row.text);
    return { path: entry.path, lines, added: count(lines, "add"), removed: count(lines, "del") };
  });
}
