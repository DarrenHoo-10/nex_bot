// Pure queue, sorting, snooze-filtering, and one-line copy helpers for the mobile
// "等你处理" floating tray, action sheet, TaskBoard rows, and list subtitles.
// Zero React or DOM dependencies so every rule is unit-testable.
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import {
  CLI_LIMITS,
  SUMMARY_MAX,
  parseCliKey,
  type CliDeviceView,
  type CliRequestView,
  type CliSessionKey,
  type CliSessionView,
} from "../../../shared/cli-agents";
import type { BotCollaboration } from "../../../shared/bot-collaboration";
import { BOARD_MAX_WAITING, type CliBoardWaitingItem } from "../../../shared/cli-board";
import { toolEdits } from "../../../shared/cli-tool-edits";
import { publicTaskFailure } from "../../../shared/public-errors";
import type { Job, RecordRow } from "../api";
import {
  diffFile,
  looksLikePatch,
  wordPieces,
  type DiffFile,
  type DiffHunk,
  type DiffRow,
} from "../ui/text-diff";
import type { CliAttentionView } from "./attention";
import {
  BOARD_SNOOZE_MS,
  isWaitingSnoozed,
  pruneWaitingSnoozes,
  snoozeWaitingItem,
  type WaitingSnoozeMap,
} from "./board";
import { listTitle, projectOf } from "./session-model";
import { MESSAGE_CONFIRM_TITLE, MESSAGE_CONFIRM_TOOL } from "./requests";

/** Matches server/personal-os/cli-agents/hub.ts CORE_REQUEST_PREFIX. */
export const CORE_REQUEST_PREFIX = "nexbot:";
export const GUIDANCE_UNCERTAIN_TEXT = "请求已关闭，但不确定你的说明有没有送到";
const BOT_APPROVAL_TTL_MS = 24 * 60 * 60 * 1000;

/** True when a guidance (discuss/skip) failure might have happened after Core already closed the request (timeout/network drop/unknown/5xx). */
export function isGuidanceUncertainError(cause: unknown): boolean {
  if (!cause) return false;
  if (typeof cause === "object") {
    const rec = cause as { code?: unknown; status?: unknown; name?: unknown };
    if (rec.code === "not_found") return false;
    if (rec.code === "unknown") return true;
    if (typeof rec.status === "number") {
      return rec.status === 0 || rec.status === 408 || rec.status >= 500;
    }
    if (rec.name === "AbortError" || rec.name === "TimeoutError" || rec.name === "TypeError") return true;
  }
  return false;
}

export const BOT_APPROVAL_TOOL_LABELS: Readonly<Record<string, string>> = {
  "agent.delegate": "联系其他助手",
  "agent.create": "创建新的助手",
  "agent.update": "修改助手的名字和身份说明",
  "memory.write": "写入长期记忆",
  "memory.forget": "彻底遗忘原文与相关副本（相关工作会停止）",
  "secret.delete": "删除密钥",
  "device.read": "读取设备文件",
  "device.list": "查看设备目录",
  "device.exec": "执行终端命令",
  "device.computer": "操作电脑窗口",
  "connector.call": "调用连接器工具",
};

const COMMAND_TOOL_RE = /^(?:bash|shell|exec|terminal|command|run_command|device\.exec)\b/i;
const FILE_EDIT_TOOL_RE = /^(?:edit|write|multiedit|multi_edit|patch|apply_patch|applypatch|filechange|file_change|replace|create|edit_file|write_file|notebookedit)\b/i;
const CORE_BOT_TOOL_RE = /^[a-z][a-z0-9_-]*\.[a-z][a-zA-Z0-9_-]*$/;

/** True for Core assistant (Bot) approval tools whose arguments come complete from Core (never subject to 2000/3999 CLI truncation). */
export function isBotApprovalTool(tool: string | undefined, engine?: string): boolean {
  const normEngine = (engine ?? "").trim().toLowerCase();
  if (normEngine === "bot") return true;
  if (normEngine) return false;
  const clean = (tool ?? "").trim();
  if (!clean) return false;
  return Object.prototype.hasOwnProperty.call(BOT_APPROVAL_TOOL_LABELS, clean) || CORE_BOT_TOOL_RE.test(clean);
}

function str(value: unknown): string {
  return value === undefined || value === null ? "" : String(value);
}

function collapseSpaces(value: string | undefined): string {
  return (value ?? "").replace(/\s+/g, " ").trim();
}

function firstLine(value: string | undefined): string {
  const raw = (value ?? "").trim();
  if (!raw) return "";
  return collapseSpaces(raw.split(/\r?\n/, 1)[0]);
}

function parseJsonRecord(raw: string | undefined): Record<string, unknown> | null {
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

export function isCommandTool(tool: string | undefined): boolean {
  return Boolean(tool && COMMAND_TOOL_RE.test(tool.trim()));
}

export function isFileEditTool(tool: string | undefined): boolean {
  return Boolean(tool && FILE_EDIT_TOOL_RE.test(tool.trim()));
}

function stripToolPrefix(text: string, tool: string | undefined): string {
  const clean = text.trim();
  const name = tool?.trim();
  if (!name) return clean;
  for (const sep of ["：", ":"]) {
    const prefix = `${name}${sep}`;
    if (clean.startsWith(prefix)) return clean.slice(prefix.length).trim();
  }
  return clean;
}

function fileBaseName(rawPath: string): string {
  const trimmed = rawPath.trim().replace(/^["'`]|["'`]$/g, "").replace(/[\\/]+$/, "");
  if (!trimmed) return "";
  const parts = trimmed.split(/[\\/]+/).filter(Boolean);
  return parts[parts.length - 1] || trimmed;
}

const SAFE_SHELL_ARG_RE = /^[A-Za-z0-9_@%+=:,./-]+$/;

function quoteShellArg(arg: string): string {
  if (arg.length === 0) return "''";
  if (SAFE_SHELL_ARG_RE.test(arg)) return arg;
  return `'${arg.replace(/'/g, "'\\''")}'`;
}

function commandValueToString(val: unknown): string {
  if (typeof val === "string") return val.trim();
  if (Array.isArray(val)) {
    const parts = val.filter((part): part is string => typeof part === "string");
    if (!parts.length) return "";
    return parts.map(quoteShellArg).join(" ");
  }
  return "";
}

function rawArrayCommandJoined(val: unknown): string | undefined {
  if (!Array.isArray(val)) return undefined;
  const parts = val.filter((part): part is string => typeof part === "string");
  return parts.length ? parts.join(" ") : undefined;
}

export function extractPermissionCommand(
  tool: string | undefined,
  summary: string | undefined,
  detail: string | undefined,
  fallbackText?: string,
  engine?: string,
): string {
  const parsed = parsePermissionDetail(tool, summary, detail, engine);
  if (parsed.commandText) return collapseSpaces(parsed.commandText);
  if (parsed.result === "none") return "";
  const cleanSummary = collapseSpaces(summary);
  if (cleanSummary) return cleanSummary;
  if (fallbackText) return collapseSpaces(stripToolPrefix(fallbackText, tool));
  return "";
}

// ---------------------------------------------------------------------------
// Structured permission detail parsing (unified approval-rules.md contract)

export type PermissionParseResult = "full" | "partial" | "none";

export interface PermissionFieldRow {
  label: string;
  value: string;
}

export interface PermissionFileOpNotice {
  kind: "delete" | "move" | "add" | "note";
  label: string;
}

export interface PermissionEditAnalysis {
  diffs: DiffFile[];
  fileOps: PermissionFileOpNotice[];
  sourceOpCount: number;
  displayedOpCount: number;
  /** Number of distinct files touched by this edit/patch (1 for single-file MultiEdit, >1 for multi-file patch). */
  fileCount: number;
  /** Number of files explicitly deleted by this patch/change. */
  deleteCount: number;
  incomplete: boolean;
  /** True when patch/edit had unparseable or mismatched operations (triggers showing rawFallback). */
  unparseable?: boolean;
  rawFallback?: string;
}

export interface ParsedPermissionDetail {
  /** Unified approval verdict: "full" | "partial" | "none". UI buttons read ONLY this field. */
  result: PermissionParseResult;
  /** True when detail (3999/4000) or summary-as-body reached the wire truncation limit. */
  isTruncated: boolean;
  /** True when parsed JSON hit hook.mjs slim limits (string >= 1999 or collection >= 50). */
  isSlimmed?: boolean;
  /** True when result is "partial" (kept for backward compatibility; UI reads `result`). */
  isIncomplete: boolean;
  /** True when result is not "none" (kept for backward compatibility; UI reads `result`). */
  hasActionBody: boolean;
  /** "command": code block + optional cwd/meta + amber extra permissions + collapsible unknown fields.
   *  "fields": "字段：值" rows for non-command tools.
   *  "raw": plain text fallback.
   *  "message": Core's target summary and verbatim message confirmation. */
  mode: "command" | "fields" | "raw" | "message";
  commandText?: string;
  /** Structured working directory so mobile sheet can tap to expand full raw path. */
  cwd?: { short: string; full: string };
  metaLines: string[];
  extraPermissions: string[];
  unknownFieldsRaw?: string;
  fieldRows: PermissionFieldRow[];
  rawText?: string;
  /** Detailed file-edit analysis (only populated for permission file edits / patches; leaves chat transcripts unchanged). */
  editAnalysis?: PermissionEditAnalysis;
}

const COMMAND_KEYS = ["command", "cmd", "CommandLine"] as const;
const CWD_KEYS = ["cwd", "Cwd", "workdir", "working_directory", "workingDirectory"] as const;
const DESC_KEYS = ["description", "reason", "explanation", "justification"] as const;
const EXTRA_PERM_KEYS = new Set([
  "additionalPermissions",
  "networkApprovalContext",
  "dangerouslyDisableSandbox",
  "sandbox_permissions",
  "sandboxPermissions",
]);
const KNOWN_COMMAND_KEYS = new Set<string>([
  ...COMMAND_KEYS,
  ...CWD_KEYS,
  ...DESC_KEYS,
  ...EXTRA_PERM_KEYS,
]);

const DIFF_CONSUMED_KEYS = new Set<string>([
  "file_path",
  "filepath",
  "filePath",
  "targetfile",
  "target_file",
  "path",
  "filename",
  "file",
  "old_string",
  "oldstring",
  "old_str",
  "targetcontent",
  "target_content",
  "new_string",
  "newstring",
  "new_str",
  "replacementcontent",
  "replacement_content",
  "content",
  "file_text",
  "codecontent",
  "code_content",
  "text",
  "patch",
  "input",
  "diff",
  "edits",
]);

/** Replaces macOS (/Users/<name>), Linux (/home/<name>), or Windows (C:\Users\<name>) home prefixes with `~`. */
export function shortenHomeDir(rawPath: string): string {
  const trimmed = rawPath.trim();
  if (!trimmed) return "";
  // macOS: /Users/<name> or /Users/<name>/...
  const macMatch = /^\/Users\/[^/]+(\/.*)?$/.exec(trimmed);
  if (macMatch) return macMatch[1] ? `~${macMatch[1]}` : "~";
  // Linux: /home/<name> or /home/<name>/...
  const linuxMatch = /^\/home\/[^/]+(\/.*)?$/.exec(trimmed);
  if (linuxMatch) return linuxMatch[1] ? `~${linuxMatch[1]}` : "~";
  // Windows: C:\Users\<name>... or C:/Users/<name>...
  const winMatch = /^[A-Za-z]:([\\/])Users\1[^\\/]+([\\/].*)?$/i.exec(trimmed);
  if (winMatch) return winMatch[2] ? `~${winMatch[2]}` : "~";
  return trimmed;
}

const FIELD_LABELS: Readonly<Record<string, string>> = {
  cwd: "目录",
  workdir: "目录",
  working_directory: "目录",
  workingDirectory: "目录",
  path: "路径",
  file_path: "文件",
  filePath: "文件",
  target_file: "文件",
  filename: "文件",
  url: "网址",
  uri: "地址",
  method: "方法",
  reason: "原因",
  description: "说明",
  explanation: "说明",
  prompt: "提示",
  query: "查询",
  pattern: "匹配",
  scope: "范围",
  grantRoot: "授权目录",
  title: "标题",
  content: "内容",
  action: "操作",
  target: "目标",
  channel: "频道",
  recipient: "接收人",
  message: "内容",
  text: "内容",
  name: "名称",
};

function isEmptyValue(val: unknown): boolean {
  if (val === undefined || val === null) return true;
  if (typeof val === "string") return val.trim().length === 0;
  if (Array.isArray(val)) return val.length === 0;
  if (typeof val === "object") return Object.keys(val as Record<string, unknown>).length === 0;
  return false;
}

function formatCompactValue(val: unknown): string {
  if (val === undefined || val === null) return "";
  if (typeof val === "string") return val.trim();
  if (typeof val === "boolean") return val ? "是" : "否";
  if (typeof val === "number") return String(val);
  if (Array.isArray(val)) {
    if (val.every((entry) => typeof entry === "string" || typeof entry === "number" || typeof entry === "boolean")) {
      return val.map((entry) => formatCompactValue(entry)).filter(Boolean).join("、");
    }
    try {
      return JSON.stringify(val);
    } catch {
      return String(val);
    }
  }
  if (typeof val === "object") {
    const entries = Object.entries(val as Record<string, unknown>).filter(([, v]) => !isEmptyValue(v));
    if (!entries.length) return "";
    if (entries.every(([, v]) => typeof v !== "object" || v === null || (Array.isArray(v) && v.every((x) => typeof x !== "object")))) {
      return entries.map(([k, v]) => `${FIELD_LABELS[k] ?? k}: ${formatCompactValue(v)}`).join("，");
    }
    try {
      return JSON.stringify(val);
    } catch {
      return String(val);
    }
  }
  return String(val);
}

function collectPermissionGrantParts(obj: Record<string, unknown>, parts: string[]): void {
  const handled = new Set<string>();
  const fs = obj.fileSystem;
  if (!isEmptyValue(fs)) {
    handled.add("fileSystem");
    if (typeof fs === "object" && !Array.isArray(fs)) {
      const fsRec = fs as Record<string, unknown>;
      if (!isEmptyValue(fsRec.write)) parts.push(`写入 ${formatCompactValue(fsRec.write)}`);
      if (!isEmptyValue(fsRec.read)) parts.push(`读取 ${formatCompactValue(fsRec.read)}`);
      for (const [k, v] of Object.entries(fsRec)) {
        if (k === "read" || k === "write" || isEmptyValue(v)) continue;
        parts.push(`${k} ${formatCompactValue(v)}`);
      }
    } else {
      parts.push(formatCompactValue(fs));
    }
  }

  const net = obj.network;
  if (!isEmptyValue(net)) {
    handled.add("network");
    if (net === true) {
      parts.push("允许联网");
    } else if (typeof net === "object" && !Array.isArray(net)) {
      const netRec = net as Record<string, unknown>;
      const hosts = netRec.hosts ?? netRec.domains ?? netRec.allowedHosts;
      if (!isEmptyValue(hosts)) {
        parts.push(`访问 ${formatCompactValue(hosts)}`);
      } else if (netRec.enabled === true) {
        parts.push("允许联网");
      } else {
        const text = formatCompactValue(netRec);
        if (text) parts.push(text);
      }
    } else {
      parts.push(formatCompactValue(net));
    }
  }

  for (const [k, v] of Object.entries(obj)) {
    if (handled.has(k) || isEmptyValue(v)) continue;
    parts.push(`${k} ${formatCompactValue(v)}`);
  }
}

function formatExtraPermissions(rec: Record<string, unknown>, includePermissionsKey: boolean): string[] {
  const lines: string[] = [];
  const grantParts: string[] = [];

  const additional = rec.additionalPermissions;
  if (!isEmptyValue(additional)) {
    if (typeof additional === "object" && !Array.isArray(additional)) {
      collectPermissionGrantParts(additional as Record<string, unknown>, grantParts);
    } else {
      grantParts.push(formatCompactValue(additional));
    }
  }

  if (includePermissionsKey && !isEmptyValue(rec.permissions)) {
    const perms = rec.permissions;
    if (typeof perms === "object" && !Array.isArray(perms)) {
      collectPermissionGrantParts(perms as Record<string, unknown>, grantParts);
    } else {
      grantParts.push(formatCompactValue(perms));
    }
  }

  if (rec.dangerouslyDisableSandbox === true) {
    grantParts.push("关闭沙箱限制");
  }

  const sandboxPerm = rec.sandbox_permissions ?? rec.sandboxPermissions;
  if (typeof sandboxPerm === "string" && sandboxPerm.trim()) {
    const norm = sandboxPerm.trim();
    if (norm !== "use_default" && norm !== "read-only") {
      grantParts.push(norm === "require_escalated" ? "申请沙箱外提权执行" : norm);
    }
  }

  if (grantParts.length > 0) {
    lines.push(`额外权限：${grantParts.join("、")}`);
  }

  const netCtx = rec.networkApprovalContext;
  if (!isEmptyValue(netCtx)) {
    if (typeof netCtx === "object" && !Array.isArray(netCtx)) {
      const ctx = netCtx as Record<string, unknown>;
      const url = typeof ctx.url === "string" ? ctx.url.trim() : "";
      const host = typeof ctx.host === "string" ? ctx.host.trim() : "";
      const protocol = typeof ctx.protocol === "string" ? ctx.protocol.trim() : "";
      const port = ctx.port !== undefined && ctx.port !== null && String(ctx.port).trim() ? `:${String(ctx.port).trim()}` : "";
      const target = url || (host ? `${protocol ? `${protocol}://` : ""}${host}${port}` : "");
      const reason = typeof ctx.reason === "string" ? ctx.reason.trim() : "";
      if (target) {
        lines.push(`网络访问：${target}${reason ? `（${reason}）` : ""}`);
      } else {
        const text = formatCompactValue(ctx);
        if (text) lines.push(`网络访问：${text}`);
      }
    } else {
      lines.push(`网络访问：${formatCompactValue(netCtx)}`);
    }
  }

  return lines;
}

const SLIM_STRING_LIMIT = 1999;
const SLIM_COLLECTION_LIMIT = 50;

/** True when a parsed JSON value hit hook.mjs slim limits (any string >= 1999 or any array/object >= 50 entries). */
function isJsonSlimmed(value: unknown): boolean {
  if (typeof value === "string") return value.length >= SLIM_STRING_LIMIT;
  if (Array.isArray(value)) {
    if (value.length >= SLIM_COLLECTION_LIMIT) return true;
    for (const item of value) {
      if (isJsonSlimmed(item)) return true;
    }
    return false;
  }
  if (value && typeof value === "object") {
    const entries = Object.entries(value as Record<string, unknown>);
    if (entries.length >= SLIM_COLLECTION_LIMIT) return true;
    for (const [, v] of entries) {
      if (isJsonSlimmed(v)) return true;
    }
    return false;
  }
  return false;
}

function utf8ByteLength(text: string): number {
  let bytes = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code < 0x80) bytes += 1;
    else if (code < 0x800) bytes += 2;
    else if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
      bytes += 4;
      i += 1;
    } else {
      bytes += 3;
    }
  }
  return bytes;
}

function decodeJsonStringAt(raw: string, startQuoteIdx: number): { value: string; nextIdx: number; closed: boolean } {
  let i = startQuoteIdx + 1;
  let out = "";
  while (i < raw.length) {
    const ch = raw[i]!;
    if (ch === "\"") return { value: out, nextIdx: i + 1, closed: true };
    if (ch === "\\") {
      if (i + 1 >= raw.length) break;
      const next = raw[i + 1]!;
      if (next === "n") { out += "\n"; i += 2; continue; }
      if (next === "r") { out += "\r"; i += 2; continue; }
      if (next === "t") { out += "\t"; i += 2; continue; }
      if (next === "\"" || next === "\\" || next === "/") { out += next; i += 2; continue; }
      if (next === "u" && i + 5 < raw.length) {
        const hex = raw.slice(i + 2, i + 6);
        const code = Number.parseInt(hex, 16);
        if (!Number.isNaN(code)) {
          out += String.fromCharCode(code);
          i += 6;
          continue;
        }
      }
      out += next;
      i += 2;
      continue;
    }
    out += ch;
    i += 1;
  }
  return { value: out, nextIdx: i, closed: false };
}

/** Extracts a string or argv-array field from a clipped JSON object (even if truncated mid-string or starting with spaces). */
function extractPartialJsonCommandField(raw: string, keys: readonly string[]): string | undefined {
  for (const key of keys) {
    const strMatch = new RegExp(`(?<!\\\\)"${key}"\\s*:\\s*"`).exec(raw);
    if (strMatch) {
      const decoded = decodeJsonStringAt(raw, strMatch.index + strMatch[0].length - 1);
      // Rule: leading spaces still count as received command prefix!
      if (decoded.value.length > 0) return decoded.value;
      continue;
    }
    const arrMatch = new RegExp(`(?<!\\\\)"${key}"\\s*:\\s*\\[`).exec(raw);
    if (arrMatch) {
      let i = arrMatch.index + arrMatch[0].length;
      const parts: string[] = [];
      while (i < raw.length) {
        while (i < raw.length && /[\s,]/.test(raw[i]!)) i += 1;
        if (i >= raw.length || raw[i] === "]") break;
        if (raw[i] !== "\"") break;
        const decoded = decodeJsonStringAt(raw, i);
        if (decoded.closed || decoded.value.length > 0) parts.push(decoded.value);
        i = decoded.nextIdx;
        if (!decoded.closed) break;
      }
      if (parts.length > 0) return parts.map(quoteShellArg).join(" ");
    }
  }
  return undefined;
}

/** Extracts a trimmed string field from a clipped JSON object (for metadata like cwd/description). */
function extractPartialJsonStringField(raw: string, keys: readonly string[]): string | undefined {
  for (const key of keys) {
    const marker = new RegExp(`(?<!\\\\)"${key}"\\s*:\\s*"`);
    const match = marker.exec(raw);
    if (!match) continue;
    const decoded = decodeJsonStringAt(raw, match.index + match[0].length - 1);
    if (decoded.value.trim()) return decoded.value.trim();
  }
  return undefined;
}

/** True when a permission detail reached the 4000-unit wire limit (including 3999 surrogate-pair boundary). */
export function isDetailTruncated(detail: string | undefined): boolean {
  if (!detail) return false;
  return detail.length >= CLI_LIMITS.requestDetail - 1;
}

/** True when a permission summary used as the action body reached its own wire/slim limit. */
export function isSummaryTruncated(summary: string | undefined, _detail?: string | undefined, _engine?: string): boolean {
  if (!summary) return false;
  if (utf8ByteLength(summary) >= SUMMARY_MAX - 3) return true;
  if (summary.length >= SLIM_STRING_LIMIT) return true;
  return false;
}

const PATCH_PATH_KEYS = ["file_path", "filepath", "targetfile", "target_file", "path", "filename", "file"] as const;
const PATCH_BEFORE_KEYS = ["old_string", "oldstring", "old_str", "targetcontent", "target_content"] as const;
const PATCH_AFTER_KEYS = ["new_string", "newstring", "new_str", "replacementcontent", "replacement_content"] as const;
const PATCH_WHOLE_KEYS = ["content", "file_text", "codecontent", "code_content", "text"] as const;
const FILE_EDIT_BODY_KEY_RE = /(?<!\\)"(?:content|new_string|newString|new_str|replacementContent|replacement_content|patch|diff|file_text|codeContent|code_content)"\s*:\s*"(?:\\.|[^"])|(?<!\\)"edits"\s*:\s*\[\s*\{|(?<!\\)"changes"\s*:\s*\{\s*"/i;

function lowerField(obj: Record<string, unknown>, keys: readonly string[]): string | undefined {
  const map = new Map(Object.entries(obj).map(([k, v]) => [k.toLowerCase(), v]));
  for (const key of keys) {
    const val = map.get(key);
    if (typeof val === "string") return val;
  }
  return undefined;
}

function isPlainRecord(val: unknown): val is Record<string, unknown> {
  return Boolean(val && typeof val === "object" && !Array.isArray(val));
}

function markDiffWords(rows: DiffRow[]): void {
  for (let i = 0; i < rows.length;) {
    if (rows[i]!.kind !== "del") { i++; continue; }
    let j = i;
    while (j < rows.length && rows[j]!.kind === "del") j++;
    let k = j;
    while (k < rows.length && rows[k]!.kind === "add") k++;
    for (let p = 0; p < Math.min(j - i, k - j); p++) {
      const del = rows[i + p]!;
      const add = rows[j + p]!;
      const marks = wordPieces(
        del.pieces.map((piece) => piece.text).join(""),
        add.pieces.map((piece) => piece.text).join(""),
      );
      if (marks) {
        del.pieces = marks[0];
        add.pieces = marks[1];
      }
    }
    i = k;
  }
}

/** Hunk-line-count-aware unified/Codex patch parser for permission review (never breaks on `---`/`+++` inside hunk bodies). */
function parsePermissionPatch(text: string): { diffs: DiffFile[]; mismatch: boolean } {
  const rawLines = text.replace(/\r\n?/g, "\n").split("\n");
  if (rawLines.length > 1 && rawLines.at(-1) === "") rawLines.pop();
  const files: { path: string; rows: (DiffRow | DiffHunk)[] }[] = [];
  let file: { path: string; rows: (DiffRow | DiffHunk)[] } | undefined;
  let oldNum: number | undefined;
  let curNum: number | undefined;
  let oldRemain: number | undefined;
  let newRemain: number | undefined;
  let inCountedHunk = false;
  let gitHeader = false;
  let mismatch = false;
  let isCodexSection = false;

  const closeHunk = () => {
    if (inCountedHunk && ((oldRemain ?? 0) !== 0 || (newRemain ?? 0) !== 0)) {
      mismatch = true;
    }
    inCountedHunk = false;
    oldRemain = undefined;
    newRemain = undefined;
  };
  const open = (path: string) => {
    closeHunk();
    file = { path, rows: [] };
    files.push(file);
    oldNum = curNum = undefined;
  };

  for (let i = 0; i < rawLines.length; i++) {
    const line = rawLines[i]!;

    // While inside a counted @@ hunk, treat lines starting with --- / +++ as hunk body, NOT file headers!
    if (inCountedHunk && ((oldRemain ?? 0) > 0 || (newRemain ?? 0) > 0)) {
      if (line.startsWith("\\ No newline")) continue;
      if (line.startsWith("-")) {
        if ((oldRemain ?? 0) <= 0) {
          mismatch = true;
          inCountedHunk = false;
        } else {
          oldRemain = (oldRemain ?? 0) - 1;
          file!.rows.push({ kind: "del", old: oldNum === undefined ? undefined : oldNum++, pieces: [{ text: line.slice(1) }] });
          if (oldRemain === 0 && newRemain === 0) inCountedHunk = false;
          continue;
        }
      } else if (line.startsWith("+")) {
        if ((newRemain ?? 0) <= 0) {
          mismatch = true;
          inCountedHunk = false;
        } else {
          newRemain = (newRemain ?? 0) - 1;
          file!.rows.push({ kind: "add", cur: curNum === undefined ? undefined : curNum++, pieces: [{ text: line.slice(1) }] });
          if (oldRemain === 0 && newRemain === 0) inCountedHunk = false;
          continue;
        }
      } else if (line.startsWith(" ") || line === "") {
        if ((oldRemain ?? 0) <= 0 || (newRemain ?? 0) <= 0) {
          mismatch = true;
          inCountedHunk = false;
        } else {
          oldRemain = (oldRemain ?? 0) - 1;
          newRemain = (newRemain ?? 0) - 1;
          file!.rows.push({
            kind: "ctx",
            old: oldNum === undefined ? undefined : oldNum++,
            cur: curNum === undefined ? undefined : curNum++,
            pieces: [{ text: line.slice(1) }],
          });
          if (oldRemain === 0 && newRemain === 0) inCountedHunk = false;
          continue;
        }
      } else {
        mismatch = true;
        inCountedHunk = false;
      }
    }

    const command = /^\*\*\* (Update File|Add File|Delete File|Move to): (.+)$/.exec(line);
    if (command) {
      isCodexSection = true;
      if (command[1] === "Move to" && file) file.path = command[2]!.trim();
      else open(command[2]!.trim());
      continue;
    }
    if (/^\*\*\* (?:Begin|End) Patch/.test(line) || line === "*** End of File" || line.startsWith("\\ No newline")) continue;

    const git = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
    if (git) {
      isCodexSection = false;
      open(git[2]!);
      gitHeader = true;
      continue;
    }
    if (/^(?:index |old mode |new mode |new file mode|deleted file mode|similarity index|dissimilarity index|rename (?:from|to) |copy (?:from|to) )/.test(line)) {
      continue;
    }
    if (!isCodexSection && line.startsWith("--- ") && rawLines[i + 1]?.startsWith("+++ ")) {
      const minus = line.slice(4).replace(/^a\//, "").trim();
      const plus = rawLines[i + 1]!.slice(4).replace(/^b\//, "").trim();
      const path = plus !== "/dev/null" ? plus : minus !== "/dev/null" ? minus : "";
      if (gitHeader && file) { if (!file.path) file.path = path; }
      else open(path);
      gitHeader = false;
      i++;
      continue;
    }
    if (line.startsWith("@@")) {
      closeHunk();
      gitHeader = false;
      if (!file) open("");
      const numbers = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(line);
      if (numbers) {
        oldNum = Number(numbers[1]);
        oldRemain = numbers[2] !== undefined ? Number(numbers[2]) : 1;
        curNum = Number(numbers[3]);
        newRemain = numbers[4] !== undefined ? Number(numbers[4]) : 1;
        inCountedHunk = oldRemain > 0 || newRemain > 0;
      } else {
        oldNum = curNum = undefined;
        inCountedHunk = false;
      }
      file!.rows.push({ kind: "hunk", text: numbers ? line.replace(/^@@.*?@@ ?/, "").trim() : line.replace(/^@@ ?/, "").trim() });
      continue;
    }
    if (!file) continue;
    const mark = line[0];
    const body = line.slice(1);
    if (mark === "+") {
      if (!isCodexSection && oldNum !== undefined) mismatch = true;
      file.rows.push({ kind: "add", cur: curNum === undefined ? undefined : curNum++, pieces: [{ text: body }] });
    } else if (mark === "-") {
      if (!isCodexSection && oldNum !== undefined) mismatch = true;
      file.rows.push({ kind: "del", old: oldNum === undefined ? undefined : oldNum++, pieces: [{ text: body }] });
    } else if (mark === " " || line === "") {
      file.rows.push({ kind: "ctx", old: oldNum === undefined ? undefined : oldNum++, cur: curNum === undefined ? undefined : curNum++, pieces: [{ text: body }] });
    }
  }
  closeHunk();

  const diffs: DiffFile[] = files
    .filter((entry) => entry.rows.some((row) => row.kind === "add" || row.kind === "del"))
    .map((entry) => {
      let run: DiffRow[] = [];
      for (const row of entry.rows) {
        if (row.kind === "hunk") { markDiffWords(run); run = []; }
        else run.push(row);
      }
      markDiffWords(run);
      const outLines = entry.rows.filter((row) => row.kind !== "hunk" || row.text);
      const added = outLines.reduce((sum, l) => sum + (l.kind === "add" ? 1 : 0), 0);
      const removed = outLines.reduce((sum, l) => sum + (l.kind === "del" ? 1 : 0), 0);
      return { path: entry.path, lines: outLines, added, removed };
    });

  return { diffs, mismatch };
}

function parentDirOf(rawPath: string): string {
  const norm = rawPath.replace(/\\/g, "/");
  const idx = norm.lastIndexOf("/");
  return idx >= 0 ? norm.slice(0, idx) : "";
}

function isExecutableOctalMode(mode: string): boolean {
  const parsed = Number.parseInt(mode.trim(), 8);
  return !Number.isNaN(parsed) && (parsed & 0o111) !== 0;
}

function recordBeforeAfterEdit(
  path: string,
  before: string,
  after: string,
  diffs: DiffFile[],
  fileOps: PermissionFileOpNotice[],
): void {
  const diff = diffFile(path, before, after);
  if (diff.added === 0 && diff.removed === 0 && before !== after) {
    const labelPath = path ? shortenHomeDir(path) : "";
    fileOps.push({
      kind: "note",
      label: labelPath ? `${labelPath}：只改了换行格式` : "只改了换行格式",
    });
  } else {
    diffs.push(diff);
  }
}

function analyzePatchString(patchText: string, rawFallback: string, detailClipped: boolean): PermissionEditAnalysis {
  const lines = patchText.replace(/\r\n?/g, "\n").split("\n");
  const diffs: DiffFile[] = [];
  const fileOps: PermissionFileOpNotice[] = [];
  let sourceOpCount = 0;
  let displayedOpCount = 0;
  let incomplete = detailClipped;
  let unparseable = false;

  const isCodexPatch = /^\*\*\* (?:Begin Patch|Update File:|Add File:|Delete File:)/m.test(patchText);
  if (isCodexPatch) {
    if (/^\*\*\* Begin Patch\b/m.test(patchText) && !/^\*\*\* End Patch\b/m.test(patchText)) {
      incomplete = true;
      unparseable = true;
    }
    interface CodexSection {
      kind: "Update File" | "Add File" | "Delete File";
      path: string;
      moveTo?: string;
      bodyLines: string[];
    }
    const sections: CodexSection[] = [];
    let current: CodexSection | null = null;
    for (const line of lines) {
      const m = /^\*\*\* (Update File|Add File|Delete File|Move to): (.+)$/.exec(line);
      if (m) {
        const op = m[1]!;
        const target = m[2]!.trim();
        if (op === "Move to") {
          if (current) {
            current.moveTo = target;
            current.bodyLines.push(line);
          } else {
            sourceOpCount += 1;
            incomplete = true;
            unparseable = true;
          }
        } else {
          current = { kind: op as CodexSection["kind"], path: target, bodyLines: [line] };
          sections.push(current);
        }
        continue;
      }
      if (/^\*\*\* (?:Begin|End) Patch/.test(line) || line === "*** End of File") continue;
      if (/^\*\*\* [A-Za-z].*:/.test(line)) {
        // Unrecognized Codex patch directive.
        sourceOpCount += 1;
        incomplete = true;
        unparseable = true;
        continue;
      }
      if (current) current.bodyLines.push(line);
    }

    for (const sec of sections) {
      sourceOpCount += 1;
      const parsed = parsePermissionPatch(sec.bodyLines.join("\n"));
      if (parsed.mismatch) {
        incomplete = true;
        unparseable = true;
      }
      if (sec.kind === "Delete File") {
        fileOps.push({ kind: "delete", label: `删除 ${sec.path}` });
        if (parsed.diffs.length) diffs.push(...parsed.diffs);
        displayedOpCount += 1;
        continue;
      }
      if (sec.moveTo) {
        fileOps.push({ kind: "move", label: `移动 ${sec.path} → ${sec.moveTo}` });
        if (parsed.diffs.length) diffs.push(...parsed.diffs);
        displayedOpCount += 1;
        continue;
      }
      if (sec.kind === "Add File") {
        fileOps.push({ kind: "add", label: `新增 ${sec.path}` });
        if (parsed.diffs.length) diffs.push(...parsed.diffs);
        displayedOpCount += 1;
        continue;
      }
      if (parsed.diffs.length > 0) {
        diffs.push(...parsed.diffs);
        displayedOpCount += 1;
      } else {
        incomplete = true;
        unparseable = true;
      }
    }
  } else if (/^diff --git /m.test(patchText)) {
    const blocks: string[][] = [];
    let current: string[] | null = null;
    for (const line of lines) {
      if (line.startsWith("diff --git ")) {
        current = [line];
        blocks.push(current);
      } else if (current) {
        current.push(line);
      }
    }
    for (const block of blocks) {
      sourceOpCount += 1;
      const text = block.join("\n");
      const firstHunkIdx = block.findIndex((l) => l.startsWith("@@"));
      const headerLines = firstHunkIdx >= 0 ? block.slice(0, firstHunkIdx) : block;
      const header = /^diff --git a\/(.+?) b\/(.+)$/.exec(block[0] ?? "");
      const renameFrom = headerLines.map((l) => /^rename from (.+)$/.exec(l)?.[1]?.trim()).find(Boolean);
      const renameTo = headerLines.map((l) => /^rename to (.+)$/.exec(l)?.[1]?.trim()).find(Boolean);
      const newFileMode = headerLines.map((l) => /^new file mode (\d+)/.exec(l)?.[1]).find(Boolean);
      const oldMode = headerLines.map((l) => /^old mode (\d+)/.exec(l)?.[1]).find(Boolean);
      const newMode = headerLines.map((l) => /^new mode (\d+)/.exec(l)?.[1]).find(Boolean);
      const isDelete = headerLines.some((l) => l.startsWith("deleted file mode ") || l === "+++ /dev/null");
      const isNewFile = Boolean(newFileMode) || headerLines.some((l) => l === "--- /dev/null");
      const isBinary = headerLines.some((l) => l.startsWith("Binary files ") || l === "GIT binary patch");

      const parsed = parsePermissionPatch(text);
      if (parsed.mismatch) {
        incomplete = true;
        unparseable = true;
      }
      if (parsed.diffs.length) diffs.push(...parsed.diffs);
      let accounted = parsed.diffs.length > 0;
      const targetPath = header?.[2]?.trim() || parsed.diffs[0]?.path || header?.[1]?.trim() || "";

      if (renameFrom && renameTo) {
        const verb = parentDirOf(renameFrom) === parentDirOf(renameTo) ? "改名" : "移动";
        fileOps.push({ kind: "move", label: `${verb} ${renameFrom} → ${renameTo}` });
        accounted = true;
      } else if (isDelete) {
        const deletedPath = header?.[1]?.trim() || parsed.diffs[0]?.path || "";
        if (deletedPath) {
          fileOps.push({ kind: "delete", label: `删除 ${deletedPath}` });
          accounted = true;
        }
      } else if (isNewFile && targetPath) {
        const execSuffix = newFileMode && isExecutableOctalMode(newFileMode) ? "（可执行）" : "";
        fileOps.push({ kind: "add", label: `新增 ${targetPath}${execSuffix}` });
        accounted = true;
      } else if (oldMode && newMode && oldMode !== newMode && targetPath) {
        const becameExec = !isExecutableOctalMode(oldMode) && isExecutableOctalMode(newMode);
        fileOps.push({
          kind: "note",
          label: becameExec ? `设为可执行 ${targetPath}` : `修改权限 ${targetPath}（${oldMode} → ${newMode}）`,
        });
        accounted = true;
      }

      if (isBinary) {
        incomplete = true;
        unparseable = true;
      }
      if (accounted) displayedOpCount += 1;
      else {
        incomplete = true;
        unparseable = true;
      }
    }
  } else {
    const parsed = parsePermissionPatch(patchText);
    if (parsed.mismatch) {
      incomplete = true;
      unparseable = true;
    }
    sourceOpCount = Math.max(1, parsed.diffs.length);
    displayedOpCount = parsed.diffs.length;
    diffs.push(...parsed.diffs);
    if (displayedOpCount < sourceOpCount) {
      incomplete = true;
      unparseable = true;
    }
  }

  if (sourceOpCount !== displayedOpCount) {
    incomplete = true;
    unparseable = true;
  }
  const deleteCount = fileOps.filter((op) => op.kind === "delete").length;
  return {
    diffs,
    fileOps,
    sourceOpCount,
    displayedOpCount,
    fileCount: sourceOpCount,
    deleteCount,
    incomplete,
    ...(unparseable ? { unparseable: true, rawFallback } : {}),
  };
}

/** Analyzes file-edit / patch permission payloads without silently dropping Delete File, Move to, renames, executable mode, newline-only edits, or MultiEdit entries. */
export function analyzePermissionEdits(
  tool: string | undefined,
  detail: string | undefined,
): PermissionEditAnalysis | undefined {
  const trimmed = detail?.trim();
  const cleanDetail = trimmed === "null" ? "" : (trimmed ?? "");
  if (!cleanDetail) return undefined;
  const detailClipped = isDetailTruncated(detail);
  const rec = parseJsonRecord(cleanDetail);
  const jsonSlimmed = rec ? isJsonSlimmed(rec) : false;
  const isEdit = isFileEditTool(tool);

  const patchCandidate = rec
    ? lowerField(rec, ["patch", "input", "diff"])
    : cleanDetail;
  if (patchCandidate && looksLikePatch(patchCandidate) && (isEdit || !rec)) {
    const analyzed = analyzePatchString(patchCandidate, cleanDetail, detailClipped || jsonSlimmed);
    if (jsonSlimmed && !analyzed.incomplete) {
      return { ...analyzed, incomplete: true };
    }
    return analyzed;
  }

  if (!rec || !isEdit) return undefined;

  const path = lowerField(rec, PATCH_PATH_KEYS) ?? "";
  if (Array.isArray(rec.edits)) {
    const sourceOpCount = rec.edits.length;
    const diffs: DiffFile[] = [];
    const fileOps: PermissionFileOpNotice[] = [];
    let displayedOpCount = 0;
    let incomplete = detailClipped || jsonSlimmed || sourceOpCount === 0;
    let unparseable = sourceOpCount === 0;
    for (const entry of rec.edits) {
      if (!isPlainRecord(entry)) {
        incomplete = true;
        unparseable = true;
        continue;
      }
      const before = lowerField(entry, PATCH_BEFORE_KEYS);
      const after = lowerField(entry, PATCH_AFTER_KEYS);
      if (before !== undefined && after !== undefined) {
        recordBeforeAfterEdit(path, before, after, diffs, fileOps);
        displayedOpCount += 1;
      } else {
        incomplete = true;
        unparseable = true;
      }
    }
    if (displayedOpCount !== sourceOpCount) {
      incomplete = true;
      unparseable = true;
    }
    return {
      diffs,
      fileOps,
      sourceOpCount,
      displayedOpCount,
      fileCount: 1,
      deleteCount: 0,
      incomplete,
      ...(unparseable ? { unparseable: true, rawFallback: cleanDetail } : {}),
    };
  }

  // Codex fileChange approval shape: { grantRoot, changes: { [path]: ... } }
  if (isPlainRecord(rec.changes)) {
    const entries = Object.entries(rec.changes);
    const diffs: DiffFile[] = [];
    const fileOps: PermissionFileOpNotice[] = [];
    let displayedOpCount = 0;
    let incomplete = detailClipped || jsonSlimmed || entries.length === 0;
    let unparseable = entries.length === 0;
    const knownTypes = new Set(["", "add", "added", "create", "created", "update", "updated", "modify", "modified", "delete", "deleted", "remove", "removed", "move", "moved", "rename", "renamed"]);
    for (const [filePath, spec] of entries) {
      if (!isPlainRecord(spec)) {
        incomplete = true;
        unparseable = true;
        continue;
      }
      const changeType = typeof spec.type === "string" ? spec.type.trim().toLowerCase() : "";
      if (!knownTypes.has(changeType)) {
        incomplete = true;
        unparseable = true;
      }
      const movePath = typeof spec.move_path === "string" ? spec.move_path.trim()
        : typeof spec.movePath === "string" ? spec.movePath.trim()
          : "";
      const patch = lowerField(spec, ["unified_diff", "unifieddiff", "diff", "patch"]);
      let accounted = false;
      if (changeType === "delete" || changeType === "deleted" || changeType === "remove" || changeType === "removed") {
        fileOps.push({ kind: "delete", label: `删除 ${filePath}` });
        accounted = true;
      } else if (changeType === "add" || changeType === "added" || changeType === "create" || changeType === "created") {
        fileOps.push({ kind: "add", label: `新增 ${filePath}` });
        accounted = true;
      }
      if (movePath) {
        const verb = parentDirOf(filePath) === parentDirOf(movePath) ? "改名" : "移动";
        fileOps.push({ kind: "move", label: `${verb} ${filePath} → ${movePath}` });
        accounted = true;
      }
      if (patch) {
        const parsed = parsePermissionPatch(patch);
        if (parsed.mismatch) {
          incomplete = true;
          unparseable = true;
        }
        if (parsed.diffs.length) {
          diffs.push(...parsed.diffs.map((f) => (f.path ? f : { ...f, path: movePath || filePath })));
          accounted = true;
        }
      }
      const before = lowerField(spec, PATCH_BEFORE_KEYS);
      const after = lowerField(spec, PATCH_AFTER_KEYS);
      const whole = lowerField(spec, PATCH_WHOLE_KEYS);
      if (!patch && before !== undefined && after !== undefined) {
        recordBeforeAfterEdit(movePath || filePath, before, after, diffs, fileOps);
        accounted = true;
      } else if (!patch && whole !== undefined) {
        diffs.push(diffFile(movePath || filePath, "", whole));
        accounted = true;
      }
      if (accounted) displayedOpCount += 1;
      else {
        incomplete = true;
        unparseable = true;
      }
    }
    if (displayedOpCount !== entries.length) {
      incomplete = true;
      unparseable = true;
    }
    const deleteCount = fileOps.filter((op) => op.kind === "delete").length;
    return {
      diffs,
      fileOps,
      sourceOpCount: entries.length,
      displayedOpCount,
      fileCount: entries.length,
      deleteCount,
      incomplete,
      ...(unparseable ? { unparseable: true, rawFallback: cleanDetail } : {}),
    };
  }

  const before = lowerField(rec, PATCH_BEFORE_KEYS);
  const after = lowerField(rec, PATCH_AFTER_KEYS);
  if (before !== undefined && after !== undefined) {
    const diffs: DiffFile[] = [];
    const fileOps: PermissionFileOpNotice[] = [];
    recordBeforeAfterEdit(path, before, after, diffs, fileOps);
    return {
      diffs,
      fileOps,
      sourceOpCount: 1,
      displayedOpCount: 1,
      fileCount: 1,
      deleteCount: 0,
      incomplete: detailClipped || jsonSlimmed,
    };
  }

  const whole = lowerField(rec, PATCH_WHOLE_KEYS);
  if (whole !== undefined && path) {
    return {
      diffs: [diffFile(path, "", whole)],
      fileOps: [],
      sourceOpCount: 1,
      displayedOpCount: 1,
      fileCount: 1,
      deleteCount: 0,
      incomplete: detailClipped || jsonSlimmed,
    };
  }

  return undefined;
}

function summaryAlreadyDisplayed(
  summary: string,
  shownParts: readonly (string | undefined)[],
): boolean {
  const normSummary = collapseSpaces(summary);
  if (!normSummary) return true;
  const shortSummary = collapseSpaces(shortenHomeDir(summary));
  for (const part of shownParts) {
    if (!part) continue;
    const normPart = collapseSpaces(part);
    if (!normPart) continue;
    if (normPart.includes(normSummary) || (shortSummary && normPart.includes(shortSummary))) {
      return true;
    }
  }
  return false;
}

/** Parses a permission request's detail + summary + engine under the unified approval-rules.md contract. */
export function parsePermissionDetail(
  tool: string | undefined,
  summary: string | undefined,
  detail: string | undefined,
  engine?: string,
): ParsedPermissionDetail {
  const rawDetail = detail ?? "";
  if (tool === MESSAGE_CONFIRM_TOOL) {
    // Core validates the complete text before creating the card. At the wire limit
    // it is still complete, even if the message looks like a command or patch.
    const complete = Boolean(rawDetail.trim() && summary?.trim()) && rawDetail.length <= CLI_LIMITS.requestDetail;
    return {
      mode: "message",
      result: complete ? "full" : "none",
      hasActionBody: complete,
      isIncomplete: false,
      isTruncated: false,
      rawText: rawDetail,
      metaLines: summary ? [summary] : [],
      extraPermissions: [],
      fieldRows: [],
    };
  }
  const isCoreBot = isBotApprovalTool(tool, engine);
  const detailClipped = isCoreBot ? false : isDetailTruncated(rawDetail);
  const cleanSummary = (summary ?? "").trim();
  const trimmedDetail = rawDetail.trim();
  // Rule 6: literal "null" detail is treated as absent.
  const cleanDetail = trimmedDetail === "null" ? "" : trimmedDetail;
  const normEngine = (engine ?? "").trim().toLowerCase();
  const normTool = (tool ?? "").trim().toLowerCase();
  const rec = parseJsonRecord(cleanDetail);
  const jsonSlimmed = isCoreBot ? false : (rec ? isJsonSlimmed(rec) : false);
  const isCmd = isCommandTool(tool);
  const isEdit = isFileEditTool(tool);
  const editAnalysis = isCoreBot ? undefined : analyzePermissionEdits(tool, detail);

  // Detect Rule 1 (JSON object carrying command/cmd/CommandLine) regardless of tool name (e.g. Antigravity).
  let jsonCommandText = "";
  let jsonRawArrayJoined: string | undefined;
  if (rec) {
    for (const key of COMMAND_KEYS) {
      if (!(key in rec)) continue;
      const text = commandValueToString(rec[key]);
      if (text) {
        jsonCommandText = text;
        jsonRawArrayJoined = rawArrayCommandJoined(rec[key]);
        break;
      }
    }
  }

  const isClaudeScreenBash = normEngine === "claude" && normTool === "bash command";
  const isCodexScreenShell = normEngine === "codex" && normTool === "shell";
  const isClaudeBashNoDetail = normEngine === "claude" && normTool === "bash" && !cleanDetail;
  // Clipped JSON detection: only when NOT valid JSON, starts like a JSON object `{"...`, and NOT Claude "Bash command" (Rule 4 allows commands starting with "{").
  const isClippedJson = !rec && !isClaudeScreenBash && /^\{\s*(?:"|$)/.test(cleanDetail);
  const clippedCommand = isClippedJson ? extractPartialJsonCommandField(cleanDetail, COMMAND_KEYS) : undefined;

  let parsed: ParsedPermissionDetail;
  let suppressSummarySafeguard = false;

  if (jsonCommandText) {
    // Command Rule 1: JSON object with command / cmd / CommandLine.
    let cwd: { short: string; full: string } | undefined;
    for (const key of CWD_KEYS) {
      const val = rec![key];
      if (typeof val === "string" && val.trim()) {
        const full = val.trim();
        cwd = { short: shortenHomeDir(full), full };
        break;
      }
    }
    const metaLines: string[] = [];
    const seenDesc = new Set<string>();
    for (const key of DESC_KEYS) {
      const val = rec![key];
      if (typeof val === "string" && val.trim()) {
        const text = val.trim();
        if (!seenDesc.has(text)) {
          seenDesc.add(text);
          metaLines.push(text);
        }
      }
    }
    const extraPermissions = formatExtraPermissions(rec!, false);
    const unknown: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(rec!)) {
      if (KNOWN_COMMAND_KEYS.has(k) || isEmptyValue(v)) continue;
      unknown[k] = v;
    }
    const unknownFieldsRaw = Object.keys(unknown).length > 0 ? JSON.stringify(unknown, null, 2) : undefined;
    if (jsonRawArrayJoined && collapseSpaces(cleanSummary) === collapseSpaces(jsonRawArrayJoined)) {
      suppressSummarySafeguard = true;
    }
    const partial = detailClipped || jsonSlimmed;
    parsed = {
      result: partial ? "partial" : "full",
      isTruncated: detailClipped,
      ...(jsonSlimmed ? { isSlimmed: true } : {}),
      isIncomplete: partial,
      hasActionBody: true,
      mode: "command",
      commandText: jsonCommandText,
      ...(cwd ? { cwd } : {}),
      metaLines,
      extraPermissions,
      ...(unknownFieldsRaw ? { unknownFieldsRaw } : {}),
      fieldRows: [],
    };
  } else if (isClippedJson && (clippedCommand !== undefined || isCmd)) {
    // Command Rule 2: clipped JSON -> extract received command prefix (leading spaces count) -> partial; else none.
    const partialCwd = extractPartialJsonStringField(cleanDetail, CWD_KEYS);
    const cwd = partialCwd ? { short: shortenHomeDir(partialCwd), full: partialCwd } : undefined;
    const metaLines: string[] = [];
    const partialDesc = extractPartialJsonStringField(cleanDetail, DESC_KEYS);
    if (partialDesc) metaLines.push(partialDesc);
    const extraPermissions: string[] = [];
    if (/"(?:additionalPermissions|networkApprovalContext|dangerouslyDisableSandbox)"\s*:/.test(cleanDetail)) {
      extraPermissions.push("包含额外授权参数（内容已截断）");
    }
    if (clippedCommand !== undefined) {
      parsed = {
        result: "partial",
        isTruncated: true,
        isIncomplete: true,
        hasActionBody: true,
        mode: "command",
        commandText: clippedCommand,
        ...(cwd ? { cwd } : {}),
        metaLines,
        extraPermissions,
        fieldRows: [],
      };
    } else {
      parsed = {
        result: "none",
        isTruncated: detailClipped,
        isIncomplete: false,
        hasActionBody: false,
        mode: "raw",
        ...(cwd ? { cwd } : {}),
        metaLines,
        extraPermissions,
        fieldRows: [],
      };
    }
  } else if (isCodexScreenShell && !rec) {
    // Command Rule 3: Codex + tool "shell" + non-JSON or absent detail -> terminal popup: summary is command, detail is explanation.
    const metaLines = cleanDetail ? cleanDetail.split(/\r?\n/).map((l) => l.trim()).filter(Boolean) : [];
    const hasCmd = Boolean(cleanSummary);
    const summaryClipped = hasCmd && isSummaryTruncated(summary, undefined, normEngine);
    const res: PermissionParseResult = !hasCmd ? "none" : (detailClipped || summaryClipped) ? "partial" : "full";
    parsed = {
      result: res,
      isTruncated: detailClipped || summaryClipped,
      isIncomplete: res === "partial",
      hasActionBody: res !== "none",
      mode: "command",
      ...(hasCmd ? { commandText: cleanSummary } : {}),
      metaLines,
      extraPermissions: [],
      fieldRows: [],
    };
  } else if (isClaudeScreenBash && !rec) {
    // Command Rule 4: Claude + tool "Bash command" -> detail is full command (even if starting with { / [ / [[ or containing Reason:/?), summary is explanation.
    const hasCmd = Boolean(cleanDetail);
    const metaLines: string[] = [];
    if (cleanSummary && (!hasCmd || !summaryAlreadyDisplayed(cleanSummary, [cleanDetail]))) {
      metaLines.push(cleanSummary);
    }
    const res: PermissionParseResult = !hasCmd ? "none" : detailClipped ? "partial" : "full";
    parsed = {
      result: res,
      isTruncated: detailClipped,
      isIncomplete: res === "partial",
      hasActionBody: res !== "none",
      mode: "command",
      ...(hasCmd ? { commandText: cleanDetail } : {}),
      metaLines,
      extraPermissions: [],
      fieldRows: [],
    };
  } else if (isClaudeBashNoDetail) {
    // Command Rule 5: Claude + tool "Bash" + no detail -> omitted because identical to summary.
    const hasCmd = Boolean(cleanSummary);
    const summaryClipped = hasCmd && isSummaryTruncated(summary, undefined, normEngine);
    const res: PermissionParseResult = !hasCmd ? "none" : summaryClipped ? "partial" : "full";
    parsed = {
      result: res,
      isTruncated: summaryClipped,
      isIncomplete: res === "partial",
      hasActionBody: res !== "none",
      mode: "command",
      ...(hasCmd ? { commandText: cleanSummary } : {}),
      metaLines: [],
      extraPermissions: [],
      fieldRows: [],
    };
  } else if (isCmd) {
    // Command Rule 6: any other command case (e.g. ZCode without JSON detail, JSON without command key) -> none.
    const metaLines: string[] = [];
    if (rec) {
      for (const key of DESC_KEYS) {
        const val = rec[key];
        if (typeof val === "string" && val.trim() && !metaLines.includes(val.trim())) {
          metaLines.push(val.trim());
        }
      }
    }
    if (cleanSummary && !summaryAlreadyDisplayed(cleanSummary, metaLines)) {
      metaLines.push(cleanSummary);
    }
    const extraPermissions = rec ? formatExtraPermissions(rec, false) : [];
    parsed = {
      result: "none",
      isTruncated: detailClipped,
      ...(jsonSlimmed ? { isSlimmed: true } : {}),
      isIncomplete: false,
      hasActionBody: false,
      mode: "command",
      metaLines,
      extraPermissions,
      fieldRows: [],
    };
  } else if (rec) {
    // Structured JSON for file-edit or non-command tools.
    const includePerms = normTool === "permissions";
    const extraPermissions = formatExtraPermissions(rec, includePerms);
    const skipKeys = new Set<string>(EXTRA_PERM_KEYS);
    if (includePerms) skipKeys.add("permissions");

    let cwd: { short: string; full: string } | undefined;
    for (const key of CWD_KEYS) {
      const val = rec[key];
      if (typeof val === "string" && val.trim()) {
        const full = val.trim();
        cwd = { short: shortenHomeDir(full), full };
        break;
      }
    }

    const fieldRows: PermissionFieldRow[] = [];
    const editExtra: Record<string, unknown> = {};
    let hasNonMetaField = false;
    const metaOnlyKeys = new Set<string>([...CWD_KEYS, ...DESC_KEYS]);
    for (const [k, v] of Object.entries(rec)) {
      if (skipKeys.has(k) || isEmptyValue(v)) continue;
      if (isEdit && !DIFF_CONSUMED_KEYS.has(k.toLowerCase())) {
        editExtra[k] = v;
      }
      if (!metaOnlyKeys.has(k)) hasNonMetaField = true;
      const rawVal = typeof v === "string" && (CWD_KEYS as readonly string[]).includes(k)
        ? shortenHomeDir(v)
        : formatCompactValue(v);
      if (!rawVal) continue;
      fieldRows.push({ label: FIELD_LABELS[k] ?? k, value: rawVal });
    }
    const unknownFieldsRaw = Object.keys(editExtra).length > 0 ? JSON.stringify(editExtra, null, 2) : undefined;
    const hasEditBody = Boolean(editAnalysis && (editAnalysis.diffs.length > 0 || editAnalysis.fileOps.length > 0));
    const hasBody = isEdit ? hasEditBody : (hasNonMetaField || extraPermissions.length > 0);
    const isPartial = detailClipped || jsonSlimmed || Boolean(editAnalysis?.incomplete);
    const res: PermissionParseResult = !hasBody ? "none" : isPartial ? "partial" : "full";

    parsed = {
      result: res,
      isTruncated: detailClipped,
      ...(jsonSlimmed ? { isSlimmed: true } : {}),
      isIncomplete: res === "partial",
      hasActionBody: res !== "none",
      mode: "fields",
      ...(cwd ? { cwd } : {}),
      metaLines: [],
      extraPermissions,
      ...(unknownFieldsRaw ? { unknownFieldsRaw } : {}),
      fieldRows,
      ...(editAnalysis ? { editAnalysis } : {}),
    };
  } else {
    // Non-command, non-JSON detail: raw patch, clipped Edit/Write JSON, Claude terminal Read, or ZCode/absent detail.
    const hasEditBody = Boolean(editAnalysis && (editAnalysis.diffs.length > 0 || editAnalysis.fileOps.length > 0));
    if (hasEditBody) {
      const isPartial = detailClipped || Boolean(editAnalysis?.incomplete);
      const res: PermissionParseResult = isPartial ? "partial" : "full";
      parsed = {
        result: res,
        isTruncated: detailClipped,
        isIncomplete: res === "partial",
        hasActionBody: true,
        mode: "raw",
        metaLines: [],
        extraPermissions: [],
        fieldRows: [],
        ...(editAnalysis ? { editAnalysis } : {}),
      };
    } else if (isClippedJson) {
      // Clipped JSON for a file-edit or other tool (already checked command keys above).
      const hasPartialEditBody = isEdit && FILE_EDIT_BODY_KEY_RE.test(cleanDetail);
      const res: PermissionParseResult = hasPartialEditBody ? "partial" : "none";
      parsed = {
        result: res,
        isTruncated: detailClipped || hasPartialEditBody,
        isIncomplete: res === "partial",
        hasActionBody: res !== "none",
        mode: "raw",
        metaLines: [],
        extraPermissions: [],
        fieldRows: [],
        ...(hasPartialEditBody ? { rawText: cleanDetail } : {}),
      };
    } else if (normEngine === "zcode" && !cleanDetail) {
      // ZCode summary is always a reason/tool label, never an executable action body.
      parsed = {
        result: "none",
        isTruncated: false,
        isIncomplete: false,
        hasActionBody: false,
        mode: "raw",
        metaLines: cleanSummary ? [cleanSummary] : [],
        extraPermissions: [],
        fieldRows: [],
      };
    } else if (cleanSummary && cleanDetail && !summaryAlreadyDisplayed(cleanSummary, [cleanDetail])) {
      // Terminal prompt like Read(path) with detail="Read file": summary holds the target path, detail is the label.
      const metaLines = cleanDetail.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
      const summaryClipped = isSummaryTruncated(summary, undefined, normEngine);
      const res: PermissionParseResult = (detailClipped || summaryClipped) ? "partial" : "full";
      parsed = {
        result: res,
        isTruncated: detailClipped || summaryClipped,
        isIncomplete: res === "partial",
        hasActionBody: true,
        mode: "raw",
        metaLines,
        extraPermissions: [],
        fieldRows: [],
        rawText: cleanSummary,
      };
    } else {
      const text = cleanDetail || cleanSummary;
      const summaryUsedAsBody = !cleanDetail && Boolean(cleanSummary);
      const summaryClipped = summaryUsedAsBody && isSummaryTruncated(summary, undefined, normEngine);
      const hasBody = !isEdit && Boolean(text);
      const res: PermissionParseResult = !hasBody ? "none" : (detailClipped || summaryClipped) ? "partial" : "full";
      parsed = {
        result: res,
        isTruncated: detailClipped || summaryClipped,
        isIncomplete: res === "partial",
        hasActionBody: res !== "none",
        mode: "raw",
        metaLines: [],
        extraPermissions: [],
        fieldRows: [],
        ...(text && res !== "none" ? { rawText: text } : {}),
      };
    }
  }

  // Universal safeguard: if summary still did not appear anywhere in the rendered fields, include it in metaLines.
  if (cleanSummary && !suppressSummarySafeguard) {
    const shown: (string | undefined)[] = [
      parsed.commandText,
      parsed.rawText,
      parsed.cwd?.full,
      parsed.cwd?.short,
      ...parsed.metaLines,
      ...parsed.fieldRows.map((r) => r.value),
      ...(parsed.editAnalysis?.diffs.map((d) => d.path) ?? []),
      ...(parsed.editAnalysis?.fileOps.map((op) => op.label) ?? []),
    ];
    if (!summaryAlreadyDisplayed(cleanSummary, shown)) {
      parsed = {
        ...parsed,
        metaLines: [...parsed.metaLines, cleanSummary],
      };
    }
  }

  // Core assistant (Bot) approvals always carry complete arguments from Core and are never subject to CLI 2000/3999 truncation.
  if (isCoreBot) {
    return {
      ...parsed,
      result: "full",
      isTruncated: false,
      isSlimmed: undefined,
      isIncomplete: false,
      hasActionBody: true,
    };
  }

  return parsed;
}

/** Unified verdict ("full" | "partial" | "none") for a permission request (automatically extracts engine from session key). */
export function permissionRequestResult(
  request: Pick<CliRequestView, "tool" | "summary" | "detail"> & { key?: CliSessionKey; engine?: string },
): PermissionParseResult {
  const engine = request.engine ?? (request.key ? parseCliKey(request.key)?.engine : undefined);
  return parsePermissionDetail(request.tool, request.summary, request.detail, engine).result;
}

/** True when a permission request is not "full" (must not offer one-tap approve outside the session). */
export function isPermissionRequestIncomplete(
  request: Pick<CliRequestView, "tool" | "summary" | "detail"> & { key?: CliSessionKey; engine?: string },
): boolean {
  return permissionRequestResult(request) !== "full";
}

export function extractPermissionFileName(
  tool: string | undefined,
  summary: string | undefined,
  detail: string | undefined,
  fallbackText?: string,
): string {
  if (tool && detail) {
    const edits = toolEdits(tool, detail);
    if (edits?.length && edits[0]!.path.trim()) {
      return fileBaseName(edits[0]!.path);
    }
  }
  const obj = parseJsonRecord(detail);
  if (obj) {
    for (const field of ["file_path", "filePath", "path", "target_file", "filename"] as const) {
      const val = obj[field];
      if (typeof val === "string" && val.trim()) return fileBaseName(val);
    }
  }
  const cleanSummary = collapseSpaces(summary);
  if (cleanSummary) return fileBaseName(cleanSummary);
  if (fallbackText) {
    const stripped = stripToolPrefix(fallbackText, tool);
    if (stripped) return fileBaseName(stripped);
  }
  return "";
}

function formatSecretPurpose(purpose: string | undefined): string {
  const clean = collapseSpaces(purpose)
    .replace(/^(?:要用到密钥|密钥填写请求|密钥查看请求)[：:]\s*/, "")
    .trim();
  if (!clean || clean === "密钥填写请求" || clean === "密钥查看请求") {
    return "要用到密钥";
  }
  return `要用到密钥：${clean}`;
}

const PATH_LINE_RE = /^(?:~(?:[\\/]|$)|\/[^\s]|[A-Za-z]:[\\/])/;

/** Splits a multi-line question into a single-line heading plus secondary lines (highlighting path lines). */
export function splitQuestionHeading(raw: string): {
  title: string;
  subtitles: Array<{ text: string; isPath: boolean }>;
} {
  const lines = raw.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  if (!lines.length) return { title: "", subtitles: [] };
  return {
    title: lines[0]!,
    subtitles: lines.slice(1).map((text) => ({ text, isPath: PATH_LINE_RE.test(text) })),
  };
}

/** One-line waiting copy for a live CliRequestView (shared by tray, sheet, and SessionList). */
export function formatRequestWaitingLine(request: CliRequestView): string {
  const tool = request.tool.trim();
  if (tool === MESSAGE_CONFIRM_TOOL) return `${MESSAGE_CONFIRM_TITLE} · ${collapseSpaces(request.summary)}`;
  if (request.kind === "question") {
    const question = splitQuestionHeading(request.questions?.[0]?.question || request.summary).title;
    return question || "等你回复";
  }
  if (request.kind === "secret-fill" || request.kind === "secret-reveal") {
    const purpose = request.secret?.scene || request.summary;
    return formatSecretPurpose(purpose);
  }
  if (isCommandTool(tool)) {
    const engine = parseCliKey(request.key)?.engine;
    const cmd = extractPermissionCommand(tool, request.summary, request.detail, undefined, engine);
    return cmd ? `要运行 ${cmd}` : "要运行命令";
  }
  if (isFileEditTool(tool)) {
    const editInfo = analyzePermissionEdits(tool, request.detail);
    if (editInfo && editInfo.fileCount > 1) {
      return editInfo.deleteCount > 0
        ? `要改动 ${editInfo.fileCount} 个文件，删除 ${editInfo.deleteCount} 个`
        : `要改动 ${editInfo.fileCount} 个文件`;
    }
    const file = extractPermissionFileName(tool, request.summary, request.detail);
    return file ? `要修改 ${file}` : "要修改文件";
  }
  if (tool && !tool.startsWith(CORE_REQUEST_PREFIX)) {
    return `要使用 ${tool}`;
  }
  return collapseSpaces(request.summary) || "需要你的批准";
}

/** One-line waiting copy for a CliBoardWaitingItem (optionally enriched with full CliRequestView). */
export function formatAgentWaitingLine(
  item: CliBoardWaitingItem,
  request?: CliRequestView,
): string {
  if (item.kind === "error") {
    const reason = firstLine(publicTaskFailure(item.text));
    if (!reason) return "出错了：上一轮执行出错";
    return reason.startsWith("出错了：") ? reason : `出错了：${reason}`;
  }
  if (item.kind === "decide") {
    return collapseSpaces(item.text) || "待你决定";
  }
  if (request) {
    return formatRequestWaitingLine(request);
  }
  if (item.requestKind === "question") {
    return splitQuestionHeading(item.question || item.text).title || "等你回复";
  }
  if (item.requestKind === "secret-fill" || item.requestKind === "secret-reveal") {
    return formatSecretPurpose(item.text);
  }
  if (item.requestKind === "permission") {
    const tool = item.tool?.trim() ?? "";
    if (tool === MESSAGE_CONFIRM_TOOL) return `${MESSAGE_CONFIRM_TITLE} · ${collapseSpaces(item.text)}`;
    if (isCommandTool(tool)) {
      const cmd = extractPermissionCommand(tool, undefined, undefined, item.text);
      return cmd ? `要运行 ${cmd}` : "要运行命令";
    }
    if (isFileEditTool(tool)) {
      const file = extractPermissionFileName(tool, undefined, undefined, item.text);
      return file ? `要修改 ${file}` : "要修改文件";
    }
    if (tool && !tool.startsWith(CORE_REQUEST_PREFIX)) {
      return `要使用 ${tool}`;
    }
  }
  return collapseSpaces(item.text) || "等你处理";
}

/** Sheet heading for an Agent permission / question request. */
export function formatAgentSheetTitle(
  item: Pick<CliBoardWaitingItem, "kind" | "requestKind" | "tool" | "question" | "text">,
  request?: CliRequestView,
): string {
  const kind = request?.kind ?? item.requestKind;
  const tool = (request?.tool ?? item.tool ?? "").trim();
  if (kind === "question") {
    return collapseSpaces(request?.questions?.[0]?.question || item.question || request?.summary || item.text) || "Agent 提问";
  }
  if (kind === "secret-fill" || kind === "secret-reveal") {
    return "要用到密钥";
  }
  if (kind === "permission") {
    if (tool === MESSAGE_CONFIRM_TOOL) return MESSAGE_CONFIRM_TITLE;
    if (isCommandTool(tool)) return "要运行这条命令";
    if (isFileEditTool(tool)) {
      const editInfo = analyzePermissionEdits(tool, request?.detail);
      if (editInfo && editInfo.fileCount > 1) {
        return `要改动 ${editInfo.fileCount} 个文件`;
      }
      const file = extractPermissionFileName(tool, request?.summary, request?.detail, item.text);
      return file ? `要修改 ${file}` : "要修改文件";
    }
    if (tool && !tool.startsWith(CORE_REQUEST_PREFIX)) return `要使用 ${tool}`;
    return "需要你的批准";
  }
  return collapseSpaces(item.text) || "等你处理";
}

/** Raw action label for a Bot approval (matches existing AgentDesktop wording). */
export function formatBotApprovalAction(approval: RecordRow): string {
  const remember = str(approval.remember_label).trim();
  if (remember) return remember;
  const toolName = str(approval.tool_name).trim();
  return BOT_APPROVAL_TOOL_LABELS[toolName] ?? toolName;
}

/** One-line waiting copy for a Bot approval (tray, sheet heading, and ContactSidebar subtitle). */
export function formatBotApprovalLine(approval: RecordRow): string {
  const toolName = str(approval.tool_name).trim();
  if (toolName === "plan.propose") {
    const args = parseJsonRecord(str(approval.display_arguments_json) || str(approval.arguments_json));
    const title = typeof args?.title === "string" ? collapseSpaces(args.title) : "";
    return title ? `要确认计划：${title}` : "要确认执行计划";
  }
  const action = collapseSpaces(formatBotApprovalAction(approval));
  if (!action) return "需要你的批准";
  if (/^(?:要|允许|需|待)/.test(action)) return action;
  return `要${action}`;
}

/** Formats the project · device meta line for an Agent session without stray separators. */
export function formatAgentSessionMeta(
  session: CliSessionView | undefined,
  device: CliDeviceView | undefined,
): string {
  const parts: string[] = [];
  if (session) {
    const project = projectOf(session);
    if (!project.scratch && project.label.trim()) {
      parts.push(project.label.trim());
    }
  }
  const deviceName = device?.name?.trim();
  if (deviceName) parts.push(deviceName);
  return parts.join(" · ");
}

/** Whether the Bot tab should trigger an on-demand fetch for Agent waiting items. */
export function shouldFetchAgentWaiting(
  cliAgents: { waiting?: number; needsYou?: number } | undefined,
): boolean {
  if (!cliAgents) return false;
  return (cliAgents.needsYou ?? 0) > 0 || (cliAgents.waiting ?? 0) > 0;
}

// ---------------------------------------------------------------------------
// Snooze helpers for Bot approvals (stored alongside Agent items in BOARD_WAITING_SNOOZE_KEY)

export function botApprovalWaitingId(approvalId: string): string {
  return `approval:${approvalId}`;
}

/** Derives an approval's waiting start timestamp: prefers created_at, falls back to expires_at - 24h. */
export function botApprovalSince(approval: RecordRow): number {
  const created = Number(approval.created_at);
  if (Number.isFinite(created) && created > 0) return created;
  const expires = Number(approval.expires_at);
  if (Number.isFinite(expires) && expires > 0) return Math.max(0, expires - BOT_APPROVAL_TTL_MS);
  return 0;
}

export function botApprovalSignature(approval: RecordRow): string {
  const content = JSON.stringify([
    botApprovalWaitingId(str(approval.id)),
    str(approval.bot_id),
    str(approval.tool_name),
    str(approval.argument_hash),
    str(approval.remember_label),
    botApprovalSince(approval),
  ]);
  return bytesToHex(sha256(new TextEncoder().encode(content)));
}

export function isBotApprovalSnoozed(
  approval: RecordRow,
  snoozes: WaitingSnoozeMap,
  now: number,
): boolean {
  const id = botApprovalWaitingId(str(approval.id));
  const entry = snoozes[id];
  if (!entry || entry.until <= now) return false;
  return entry.sig === botApprovalSignature(approval);
}

export function snoozeBotApproval(
  map: WaitingSnoozeMap,
  approval: RecordRow,
  now: number,
  durationMs = BOARD_SNOOZE_MS,
): Record<string, { until: number; sig: string }> {
  const cleaned = pruneWaitingSnoozes(map, now);
  cleaned[botApprovalWaitingId(str(approval.id))] = {
    until: now + durationMs,
    sig: botApprovalSignature(approval),
  };
  return pruneWaitingSnoozes(cleaned, now);
}

// ---------------------------------------------------------------------------
// Unified waiting item model

export interface AgentWaitingEntry {
  id: string;
  side: "agent";
  since: number;
  title: string;
  meta: string;
  summaryLine: string;
  sheetTitle: string;
  sessionKey: CliSessionKey;
  boardItem: CliBoardWaitingItem;
  request?: CliRequestView;
  collaboration?: BotCollaboration;
  bot?: RecordRow;
  canHandleInSheet: boolean;
}

export interface BotWaitingEntry {
  id: string;
  side: "bot";
  since: number;
  title: string;
  meta: string;
  summaryLine: string;
  sheetTitle: string;
  botId: string;
  bot?: RecordRow;
  approval: RecordRow;
  jobTitle?: string;
  rememberDisabled: boolean;
  isPlanProposal: boolean;
  canHandleInSheet: boolean;
}

export type WaitingQueueItem = AgentWaitingEntry | BotWaitingEntry;

export interface BuildWaitingQueueInput {
  boardWaiting?: readonly CliBoardWaitingItem[];
  requests?: readonly CliRequestView[];
  sessions?: readonly CliSessionView[];
  devices?: readonly CliDeviceView[];
  workbenchTitles?: ReadonlyMap<CliSessionKey, string>;
  approvals?: readonly RecordRow[];
  bots?: readonly RecordRow[];
  jobs?: readonly Job[];
  collaborations?: readonly BotCollaboration[];
  snoozes: WaitingSnoozeMap;
  now: number;
}

export interface WaitingQueueResult {
  items: WaitingQueueItem[];
  /** Number of snoozed items currently hidden (same data source as TaskBoard). */
  snoozedCount: number;
  /** True when Core returned the 30-item cap for board.waiting (count displays "30+ 件"). */
  truncated: boolean;
}

/** True when a dispatch decision has options and a questionId so it can be answered directly in WaitingSheet. */
export function canHandleDecideCollaboration(collaboration: BotCollaboration | undefined): boolean {
  return Boolean(
    collaboration
    && collaboration.status === "needs_user"
    && collaboration.questionId
    && collaboration.options
    && collaboration.options.length > 0
    && !collaboration.answer?.pending,
  );
}

/** True when an Agent waiting item can be handled directly inside the action sheet. */
function canHandleAgentItemInSheet(
  item: CliBoardWaitingItem,
  request: CliRequestView | undefined,
  collaboration: BotCollaboration | undefined,
): boolean {
  if (item.kind === "decide") {
    return canHandleDecideCollaboration(collaboration);
  }
  if (item.kind !== "request" || !item.requestId) return false;
  if (item.requestKind === "permission" || item.requestKind === "question") return true;
  if (item.requestKind === "secret-fill" || item.requestKind === "secret-reveal") {
    return Boolean(request?.secret);
  }
  return false;
}

/** Builds the unified waiting queue: Agent waiting items + Bot approvals, minus snoozes, oldest first. */
export function buildWaitingQueue(input: BuildWaitingQueueInput): WaitingQueueResult {
  const {
    boardWaiting = [],
    requests = [],
    sessions = [],
    devices = [],
    workbenchTitles,
    approvals = [],
    bots = [],
    jobs = [],
    collaborations = [],
    snoozes,
    now,
  } = input;

  const requestById = new Map<string, CliRequestView>();
  for (const req of requests) {
    if (req.expiresAt > now) requestById.set(req.id, req);
  }

  const sessionByKey = new Map<CliSessionKey, CliSessionView>();
  for (const session of sessions) sessionByKey.set(session.key, session);

  const deviceById = new Map<string, CliDeviceView>();
  for (const device of devices) deviceById.set(device.id, device);

  const botById = new Map<string, RecordRow>();
  for (const bot of bots) botById.set(str(bot.id), bot);

  const jobByTaskId = new Map<string, Job>();
  for (const job of jobs) {
    if (job.taskId) jobByTaskId.set(job.taskId, job);
  }

  const collaborationById = new Map<string, BotCollaboration>();
  for (const collab of collaborations) collaborationById.set(collab.id, collab);

  const items: WaitingQueueItem[] = [];
  let snoozedCount = 0;

  for (const boardItem of boardWaiting) {
    if (isWaitingSnoozed(boardItem, snoozes, now)) {
      snoozedCount += 1;
      continue;
    }
    const collaboration = boardItem.kind === "decide" && boardItem.dispatchId
      ? collaborationById.get(boardItem.dispatchId)
      : undefined;
    // Once the user answered a dispatch question through the card/sheet, stop showing it as waiting.
    if (boardItem.kind === "decide" && collaboration?.answer?.pending) {
      continue;
    }
    const request = boardItem.requestId ? requestById.get(boardItem.requestId) : undefined;
    const session = sessionByKey.get(boardItem.sessionKey);
    const device = session ? deviceById.get(session.deviceId) : undefined;
    const wbTitle = workbenchTitles?.get(boardItem.sessionKey);
    const decideBot = boardItem.kind === "decide" && collaboration ? botById.get(collaboration.botId) : undefined;
    const title = (decideBot ? str(decideBot.name).trim() : "")
      || boardItem.sessionTitle.trim()
      || (session ? listTitle(session, wbTitle) : "")
      || wbTitle?.trim()
      || "Agent 会话";
    const meta = (boardItem.kind === "decide" && collaboration?.title.trim())
      || formatAgentSessionMeta(session, device);
    const summaryLine = (boardItem.kind === "decide" && collaboration?.question?.trim())
      || formatAgentWaitingLine(boardItem, request);
    const sheetTitle = (boardItem.kind === "decide" && collaboration?.question?.trim())
      || formatAgentSheetTitle(boardItem, request);

    items.push({
      id: boardItem.id,
      side: "agent",
      since: boardItem.since,
      title,
      meta,
      summaryLine,
      sheetTitle,
      sessionKey: boardItem.sessionKey,
      boardItem,
      ...(request ? { request } : {}),
      ...(collaboration ? { collaboration } : {}),
      ...(decideBot ? { bot: decideBot } : {}),
      canHandleInSheet: canHandleAgentItemInSheet(boardItem, request, collaboration),
    });
  }

  for (const approval of approvals) {
    const approvalId = str(approval.id).trim();
    if (!approvalId) continue;
    // Preserve existing rule: external group approvals stay out of personal waiting surfaces.
    if (Number(approval.external_group) === 1) continue;
    if (isBotApprovalSnoozed(approval, snoozes, now)) {
      snoozedCount += 1;
      continue;
    }
    const botId = str(approval.bot_id);
    const bot = botById.get(botId);
    const title = str(bot?.name).trim() || "助手";
    const job = jobByTaskId.get(str(approval.task_id));
    const isPlanProposal = str(approval.tool_name).trim() === "plan.propose";
    const summaryLine = formatBotApprovalLine(approval);

    items.push({
      id: botApprovalWaitingId(approvalId),
      side: "bot",
      since: botApprovalSince(approval),
      title,
      meta: job ? `助手 · ${job.title}` : "助手",
      summaryLine,
      sheetTitle: summaryLine,
      botId,
      ...(bot ? { bot } : {}),
      approval,
      ...(job ? { jobTitle: job.title } : {}),
      rememberDisabled: Boolean(approval.remember_disabled),
      isPlanProposal,
      canHandleInSheet: !isPlanProposal,
    });
  }

  // Oldest waiting item first; stable tie-breaker by id.
  items.sort((a, b) => a.since - b.since || a.id.localeCompare(b.id));

  return {
    items,
    snoozedCount,
    truncated: boardWaiting.length >= BOARD_MAX_WAITING,
  };
}

/** Keeps the currently displayed item pinned until it is resolved/snoozed; otherwise picks the oldest. */
export function resolvePinnedWaitingId(
  items: readonly Pick<WaitingQueueItem, "id">[],
  pinnedId: string | null | undefined,
): string | null {
  if (!items.length) return null;
  if (pinnedId && items.some((entry) => entry.id === pinnedId)) {
    return pinnedId;
  }
  return items[0]!.id;
}

/** Snoozes either an Agent or Bot waiting entry into the shared BOARD_WAITING_SNOOZE_KEY map. */
export function snoozeQueueItem(
  map: WaitingSnoozeMap,
  item: WaitingQueueItem,
  now: number,
  durationMs = BOARD_SNOOZE_MS,
): Record<string, { until: number; sig: string }> {
  if (item.side === "agent") {
    return snoozeWaitingItem(map, item.boardItem, now, durationMs);
  }
  return snoozeBotApproval(map, item.approval, now, durationMs);
}

/** Count badge label on the floating tray: blank for 0–1 items, "N 件" for 2+, "30+ 件" when truncated. */
export function formatWaitingCountBadge(count: number, truncated: boolean): string {
  if (truncated) return "30+ 件";
  if (count < 2) return "";
  return `${count} 件`;
}

/** Remaining count label on the action sheet header: blank when <= 1 item, else "还有 N 件" / "还有 30+ 件". */
export function formatWaitingRemainingLabel(count: number, truncated: boolean): string {
  if (truncated) return "还有 30+ 件";
  if (count <= 1) return "";
  return `还有 ${count - 1} 件`;
}

export interface LiveWorkbenchEntry {
  title: string;
  archived?: boolean;
  deleted?: boolean;
}

/** Derives CliBoardWaitingItem entries directly from live WebSocket state (Agent tab, zero HTTP fetches).
 * Matches Core's boardUserActions eligibility: session online, not hidden, not archived,
 * and workbench record not archived and not deleted. */
export function buildLiveBoardWaiting(input: {
  requests: readonly CliRequestView[];
  sessions: readonly CliSessionView[];
  attention?: ReadonlyMap<CliSessionKey, CliAttentionView>;
  workbench?: ReadonlyMap<CliSessionKey, LiveWorkbenchEntry>;
  workbenchTitles?: ReadonlyMap<CliSessionKey, string>;
  now: number;
}): CliBoardWaitingItem[] {
  const { requests, sessions, attention, workbench, workbenchTitles, now } = input;
  const eligible = new Map<CliSessionKey, { session: CliSessionView; title: string }>();
  for (const session of sessions) {
    if (!session.online || session.hidden || session.archived) continue;
    const wb = workbench?.get(session.key);
    if (wb?.archived || wb?.deleted) continue;
    const wbTitle = wb?.title.trim() || workbenchTitles?.get(session.key)?.trim();
    const title = listTitle(session, wbTitle) || wbTitle || "Agent 会话";
    eligible.set(session.key, { session, title });
  }
  if (!eligible.size) return [];

  const items: CliBoardWaitingItem[] = [];
  const sessionsWithCard = new Set<CliSessionKey>();

  for (const req of requests) {
    const entry = eligible.get(req.key);
    if (!entry) continue;
    if (Number.isFinite(req.expiresAt) && req.expiresAt <= now) continue;
    sessionsWithCard.add(req.key);
    const tool = req.tool.trim();
    const sessionTitle = entry.title;
    if (req.kind === "question") {
      const questions = req.questions ?? [];
      const first = questions[0];
      const rawQuestion = first?.question ?? "";
      const options = first?.options?.map((o) => o.label).filter((l) => l.length > 0) ?? [];
      const singleChoice = questions.length === 1 && first !== undefined && first.multiSelect !== true && options.length > 0;
      items.push({
        id: `request:${req.id}`,
        sessionKey: req.key,
        sessionTitle,
        kind: "request",
        text: rawQuestion || req.summary || "等待你的回复",
        since: req.createdAt,
        requestId: req.id,
        requestKind: req.kind,
        ...(tool ? { tool } : {}),
        ...(rawQuestion ? { question: rawQuestion } : {}),
        ...(options.length > 0 ? { options } : {}),
        ...(singleChoice ? { singleChoice: true } : {}),
      });
    } else if (req.kind === "permission") {
      const summary = req.summary.trim();
      const rawText = tool && !tool.startsWith(CORE_REQUEST_PREFIX)
        ? (summary ? `${tool}：${summary}` : tool)
        : (summary || tool || "等待审批");
      items.push({
        id: `request:${req.id}`,
        sessionKey: req.key,
        sessionTitle,
        kind: "request",
        text: rawText,
        since: req.createdAt,
        requestId: req.id,
        requestKind: req.kind,
        ...(tool ? { tool } : {}),
      });
    } else {
      const fallback = req.kind === "secret-reveal" ? "密钥查看请求" : "密钥填写请求";
      items.push({
        id: `request:${req.id}`,
        sessionKey: req.key,
        sessionTitle,
        kind: "request",
        text: req.summary.trim() || fallback,
        since: req.createdAt,
        requestId: req.id,
        requestKind: req.kind,
        ...(tool ? { tool } : {}),
      });
    }
  }

  if (attention) {
    for (const view of attention.values()) {
      const entry = eligible.get(view.key);
      if (!entry) continue;
      if (view.phase === "needs_you") {
        if (sessionsWithCard.has(view.key) || entry.session.state !== "waiting") continue;
        items.push({
          id: `waiting:${view.key}`,
          sessionKey: view.key,
          sessionTitle: entry.title,
          kind: "request",
          text: entry.session.waitingFor?.trim() || "等待你的回复",
          since: view.since,
        });
      } else if (view.phase === "decide" && view.dispatch && view.dispatch.status === "needs_user") {
        items.push({
          id: `decide:${view.dispatch.id}`,
          sessionKey: view.key,
          sessionTitle: entry.title,
          kind: "decide",
          text: view.dispatch.question?.trim() || view.dispatch.title.trim() || "待你决定",
          since: view.since,
          dispatchId: view.dispatch.id,
        });
      } else if (view.phase === "error") {
        items.push({
          id: `error:${view.key}`,
          sessionKey: view.key,
          sessionTitle: entry.title,
          kind: "error",
          text: (view.error && publicTaskFailure(view.error)) || "上一轮执行出错",
          since: view.since,
        });
      }
    }
  }

  items.sort((a, b) => b.since - a.since || a.id.localeCompare(b.id));
  // The tray applies the board limit. A hidden row still counts as pending.
  return items;
}

/** Deterministic signature of pre-computed live Agent waiting items so CliAgentsWorkspace only notifies AgentDesktop when waiting content truly changes. */
export function liveWaitingFeedSignature(input: {
  scope: string;
  boardWaiting: readonly CliBoardWaitingItem[];
  requests: readonly CliRequestView[];
  sessions: readonly CliSessionView[];
  devices: readonly CliDeviceView[];
  workbenchTitles?: ReadonlyMap<CliSessionKey, string>;
}): string {
  if (input.boardWaiting.length === 0) return "";
  const devMap = new Map(input.devices.map((d) => [d.id, d.name]));
  return JSON.stringify([
    input.scope,
    input.boardWaiting,
    input.requests.map((r) => [r.id, r.key, r.kind, r.tool, r.summary, r.detail, r.always, r.expiresAt, r.questions, r.secret]),
    input.sessions.map((s) => [s.key, s.title, s.cwd, s.repoRoot, s.deviceId, devMap.get(s.deviceId) ?? "", input.workbenchTitles?.get(s.key) ?? ""]),
  ]);
}

/** Finds the earliest future expiration timestamp among snoozes, live requests, and Bot approvals. */
export function nextWaitingExpiryAt(input: {
  snoozes: WaitingSnoozeMap;
  requests?: readonly CliRequestView[];
  approvals?: readonly RecordRow[];
  now: number;
}): number | null {
  let earliest = Number.POSITIVE_INFINITY;
  for (const entry of Object.values(input.snoozes)) {
    if (entry.until > input.now && entry.until < earliest) earliest = entry.until;
  }
  for (const req of input.requests ?? []) {
    if (req.expiresAt > input.now && req.expiresAt < earliest) earliest = req.expiresAt;
  }
  for (const ap of input.approvals ?? []) {
    const exp = Number(ap.expires_at);
    if (Number.isFinite(exp) && exp > input.now && exp < earliest) earliest = exp;
  }
  return Number.isFinite(earliest) ? earliest : null;
}

/** Picks the next item to show automatically inside an already-open action sheet.
 * Skips non-sheet items (secret, dispatch decision, error, plan proposal) and advances to the
 * next item that can be handled in-sheet; returns null only when no actionable items remain. */
export function nextAutoAdvanceSheetItem(
  items: readonly WaitingQueueItem[],
): WaitingQueueItem | null {
  return items.find((entry) => {
    if (!entry.canHandleInSheet) return false;
    if (
      entry.side === "agent"
      && (entry.boardItem.requestKind === "secret-fill" || entry.boardItem.requestKind === "secret-reveal")
    ) {
      return false;
    }
    return true;
  }) ?? null;
}

/** Finds a unique waiting item for a tapped notification target (Bot or Agent session).
 * Because notifications carry only sessionKey/botId (not a specific request/approval ID),
 * returns an item ONLY when there is a single waiting item for that target and it can be handled in-sheet;
 * when 0 or 2+ items match, returns undefined so the caller opens the session/chat directly. */
export function findWaitingItemForTarget(
  items: readonly WaitingQueueItem[],
  target: { kind: "bot"; botId: string } | { kind: "cli"; sessionKey: CliSessionKey },
): WaitingQueueItem | undefined {
  const matches = target.kind === "bot"
    ? items.filter((item) => item.side === "bot" && item.botId === target.botId)
    : items.filter((item) => item.side === "agent" && item.sessionKey === target.sessionKey);
  if (matches.length !== 1) return undefined;
  return matches[0]!.canHandleInSheet ? matches[0] : undefined;
}
