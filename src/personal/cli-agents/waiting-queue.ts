// Pure queue, sorting, snooze-filtering, and one-line copy helpers for the mobile
// "等你处理" floating tray, action sheet, TaskBoard rows, and list subtitles.
// Zero React or DOM dependencies so every rule is unit-testable.
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import {
  CLI_LIMITS,
  type CliDeviceView,
  type CliRequestView,
  type CliSessionKey,
  type CliSessionView,
} from "../../../shared/cli-agents";
import { BOARD_MAX_WAITING, type CliBoardWaitingItem } from "../../../shared/cli-board";
import { toolEdits } from "../../../shared/cli-tool-edits";
import { publicTaskFailure } from "../../../shared/public-errors";
import type { Job, RecordRow } from "../api";
import type { CliAttentionView } from "./attention";
import {
  BOARD_SNOOZE_MS,
  isWaitingSnoozed,
  pruneWaitingSnoozes,
  snoozeWaitingItem,
  type WaitingSnoozeMap,
} from "./board";
import { listTitle, projectOf } from "./session-model";

/** Matches server/personal-os/cli-agents/hub.ts CORE_REQUEST_PREFIX. */
export const CORE_REQUEST_PREFIX = "nexbot:";
const BOT_APPROVAL_TTL_MS = 24 * 60 * 60 * 1000;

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
const FILE_EDIT_TOOL_RE = /^(?:edit|write|multiedit|patch|replace|create|edit_file|write_file|notebookedit)\b/i;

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

function commandValueToString(val: unknown): string {
  if (typeof val === "string") return val.trim();
  if (Array.isArray(val)) {
    return val.filter((part): part is string => typeof part === "string" && part.length > 0).join(" ").trim();
  }
  return "";
}

export function extractPermissionCommand(
  tool: string | undefined,
  summary: string | undefined,
  detail: string | undefined,
  fallbackText?: string,
): string {
  const obj = parseJsonRecord(detail);
  if (obj) {
    for (const field of ["command", "cmd", "script", "input"] as const) {
      const text = commandValueToString(obj[field]);
      if (text) return collapseSpaces(text);
    }
  }
  const cleanSummary = collapseSpaces(summary);
  if (cleanSummary) return cleanSummary;
  if (fallbackText) return collapseSpaces(stripToolPrefix(fallbackText, tool));
  return "";
}

// ---------------------------------------------------------------------------
// Structured permission detail parsing (never dump raw JSON for commands or tools)

export interface PermissionFieldRow {
  label: string;
  value: string;
}

export interface ParsedPermissionDetail {
  /** True when detail reached CLI_LIMITS.requestDetail (4000) and was clipped. */
  isTruncated: boolean;
  /** "command": code block + muted meta + amber extra permissions + collapsible unknown fields.
   *  "fields": "字段：值" rows for non-command tools.
   *  "raw": plain text fallback. */
  mode: "command" | "fields" | "raw";
  commandText?: string;
  metaLines: string[];
  extraPermissions: string[];
  unknownFieldsRaw?: string;
  fieldRows: PermissionFieldRow[];
  rawText?: string;
}

const COMMAND_KEYS = ["command", "cmd", "script", "input"] as const;
const CWD_KEYS = ["cwd", "workdir", "working_directory", "workingDirectory"] as const;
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

/** Extracts a string field from a clipped JSON object (even if truncated mid-string). */
function extractPartialJsonStringField(raw: string, keys: readonly string[]): string | undefined {
  for (const key of keys) {
    const marker = new RegExp(`"${key}"\\s*:\\s*"`);
    const match = marker.exec(raw);
    if (!match) continue;
    let i = match.index + match[0].length;
    let out = "";
    while (i < raw.length) {
      const ch = raw[i]!;
      if (ch === "\"") return out.trim();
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
    if (out.trim()) return out.trim();
  }
  return undefined;
}

/** True when a permission detail reached the 4000-unit wire limit (including surrogate-pair 3999 boundary). */
export function isDetailTruncated(detail: string | undefined): boolean {
  if (!detail) return false;
  if (detail.length >= CLI_LIMITS.requestDetail) return true;
  if (detail.length >= CLI_LIMITS.requestDetail - 1 && detail.trimStart().startsWith("{") && !parseJsonRecord(detail)) {
    return true;
  }
  return false;
}

/** Parses a permission request's detail into clean structured sections without dumping raw JSON. */
export function parsePermissionDetail(
  tool: string | undefined,
  summary: string | undefined,
  detail: string | undefined,
): ParsedPermissionDetail {
  const isTruncated = isDetailTruncated(detail);
  const cleanSummary = (summary ?? "").trim();
  const cleanDetail = (detail ?? "").trim();
  const rec = parseJsonRecord(cleanDetail);
  const isCmd = isCommandTool(tool);

  if (isCmd) {
    if (rec) {
      let commandText = "";
      for (const key of COMMAND_KEYS) {
        const text = commandValueToString(rec[key]);
        if (text) {
          commandText = text;
          break;
        }
      }
      if (!commandText) commandText = cleanSummary;

      const metaLines: string[] = [];
      for (const key of CWD_KEYS) {
        const val = rec[key];
        if (typeof val === "string" && val.trim()) {
          metaLines.push(`目录 ${shortenHomeDir(val)}`);
          break;
        }
      }
      const seenDesc = new Set<string>();
      for (const key of DESC_KEYS) {
        const val = rec[key];
        if (typeof val === "string" && val.trim()) {
          const text = val.trim();
          if (!seenDesc.has(text)) {
            seenDesc.add(text);
            metaLines.push(text);
          }
        }
      }

      const extraPermissions = formatExtraPermissions(rec, false);

      const unknown: Record<string, unknown> = {};
      for (const [k, v] of Object.entries(rec)) {
        if (KNOWN_COMMAND_KEYS.has(k) || isEmptyValue(v)) continue;
        unknown[k] = v;
      }
      const unknownFieldsRaw = Object.keys(unknown).length > 0 ? JSON.stringify(unknown, null, 2) : undefined;

      return {
        isTruncated,
        mode: "command",
        commandText,
        metaLines,
        extraPermissions,
        ...(unknownFieldsRaw ? { unknownFieldsRaw } : {}),
        fieldRows: [],
      };
    }

    if (cleanDetail.startsWith("{")) {
      const partialCmd = extractPartialJsonStringField(cleanDetail, COMMAND_KEYS);
      const metaLines: string[] = [];
      const partialCwd = extractPartialJsonStringField(cleanDetail, CWD_KEYS);
      if (partialCwd) metaLines.push(`目录 ${shortenHomeDir(partialCwd)}`);
      const partialDesc = extractPartialJsonStringField(cleanDetail, DESC_KEYS);
      if (partialDesc) metaLines.push(partialDesc);
      const extraPermissions: string[] = [];
      if (/"(?:additionalPermissions|networkApprovalContext|dangerouslyDisableSandbox)"\s*:/.test(cleanDetail)) {
        extraPermissions.push("包含额外授权参数（内容已截断）");
      }
      if (partialCmd) {
        return {
          isTruncated,
          mode: "command",
          commandText: partialCmd,
          metaLines,
          extraPermissions,
          fieldRows: [],
        };
      }
      return {
        isTruncated,
        mode: "raw",
        metaLines,
        extraPermissions,
        fieldRows: [],
        rawText: cleanDetail || cleanSummary,
      };
    }

    return {
      isTruncated,
      mode: "command",
      commandText: cleanDetail || cleanSummary,
      metaLines: [],
      extraPermissions: [],
      fieldRows: [],
    };
  }

  if (rec) {
    const includePerms = tool?.trim().toLowerCase() === "permissions";
    const extraPermissions = formatExtraPermissions(rec, includePerms);
    const skipKeys = new Set<string>(EXTRA_PERM_KEYS);
    if (includePerms) skipKeys.add("permissions");

    const fieldRows: PermissionFieldRow[] = [];
    const editExtra: Record<string, unknown> = {};
    const isEdit = isFileEditTool(tool);
    for (const [k, v] of Object.entries(rec)) {
      if (skipKeys.has(k) || isEmptyValue(v)) continue;
      if (isEdit && !DIFF_CONSUMED_KEYS.has(k.toLowerCase())) {
        editExtra[k] = v;
      }
      const rawVal = typeof v === "string" && (CWD_KEYS as readonly string[]).includes(k)
        ? shortenHomeDir(v)
        : formatCompactValue(v);
      if (!rawVal) continue;
      fieldRows.push({ label: FIELD_LABELS[k] ?? k, value: rawVal });
    }
    const unknownFieldsRaw = Object.keys(editExtra).length > 0 ? JSON.stringify(editExtra, null, 2) : undefined;

    return {
      isTruncated,
      mode: "fields",
      metaLines: [],
      extraPermissions,
      ...(unknownFieldsRaw ? { unknownFieldsRaw } : {}),
      fieldRows,
    };
  }

  return {
    isTruncated,
    mode: "raw",
    metaLines: [],
    extraPermissions: [],
    fieldRows: [],
    rawText: cleanDetail || cleanSummary,
  };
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

/** One-line waiting copy for a live CliRequestView (shared by tray, sheet, and SessionList). */
export function formatRequestWaitingLine(request: CliRequestView): string {
  const tool = request.tool.trim();
  if (request.kind === "question") {
    const question = collapseSpaces(request.questions?.[0]?.question || request.summary);
    return question || "等你回复";
  }
  if (request.kind === "secret-fill" || request.kind === "secret-reveal") {
    const purpose = request.secret?.scene || request.summary;
    return formatSecretPurpose(purpose);
  }
  if (isCommandTool(tool)) {
    const cmd = extractPermissionCommand(tool, request.summary, request.detail);
    return cmd ? `要运行 ${cmd}` : "要运行命令";
  }
  if (isFileEditTool(tool)) {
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
    return collapseSpaces(item.question || item.text) || "等你回复";
  }
  if (item.requestKind === "secret-fill" || item.requestKind === "secret-reveal") {
    return formatSecretPurpose(item.text);
  }
  if (item.requestKind === "permission") {
    const tool = item.tool?.trim() ?? "";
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
    if (isCommandTool(tool)) return "要运行这条命令";
    if (isFileEditTool(tool)) {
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

/** True when an Agent waiting item can be handled directly inside the action sheet. */
function canHandleAgentItemInSheet(
  item: CliBoardWaitingItem,
  request: CliRequestView | undefined,
): boolean {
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

  const items: WaitingQueueItem[] = [];
  let snoozedCount = 0;

  for (const boardItem of boardWaiting) {
    if (isWaitingSnoozed(boardItem, snoozes, now)) {
      snoozedCount += 1;
      continue;
    }
    const request = boardItem.requestId ? requestById.get(boardItem.requestId) : undefined;
    const session = sessionByKey.get(boardItem.sessionKey);
    const device = session ? deviceById.get(session.deviceId) : undefined;
    const wbTitle = workbenchTitles?.get(boardItem.sessionKey);
    const title = boardItem.sessionTitle.trim()
      || (session ? listTitle(session, wbTitle) : "")
      || wbTitle?.trim()
      || "Agent 会话";
    const meta = formatAgentSessionMeta(session, device);
    const summaryLine = formatAgentWaitingLine(boardItem, request);
    const sheetTitle = formatAgentSheetTitle(boardItem, request);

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
      canHandleInSheet: canHandleAgentItemInSheet(boardItem, request),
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

/** Derives CliBoardWaitingItem entries directly from live WebSocket state (Agent tab, zero HTTP fetches). */
export function buildLiveBoardWaiting(input: {
  requests: readonly CliRequestView[];
  sessions: readonly CliSessionView[];
  attention?: ReadonlyMap<CliSessionKey, CliAttentionView>;
  workbenchTitles?: ReadonlyMap<CliSessionKey, string>;
  now: number;
}): CliBoardWaitingItem[] {
  const { requests, sessions, attention, workbenchTitles, now } = input;
  const sessionByKey = new Map<CliSessionKey, CliSessionView>();
  for (const s of sessions) sessionByKey.set(s.key, s);

  const titleOf = (key: CliSessionKey): string => {
    const s = sessionByKey.get(key);
    const wb = workbenchTitles?.get(key);
    return (s ? listTitle(s, wb) : wb?.trim()) || "Agent 会话";
  };

  const items: CliBoardWaitingItem[] = [];
  const sessionsWithCard = new Set<CliSessionKey>();

  for (const req of requests) {
    if (req.expiresAt <= now) continue;
    sessionsWithCard.add(req.key);
    const tool = req.tool.trim();
    const sessionTitle = titleOf(req.key);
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
      const session = sessionByKey.get(view.key);
      if (!session || session.hidden) continue;
      const sessionTitle = titleOf(view.key);
      if (view.phase === "needs_you") {
        if (sessionsWithCard.has(view.key) || session.state !== "waiting") continue;
        items.push({
          id: `waiting:${view.key}`,
          sessionKey: view.key,
          sessionTitle,
          kind: "request",
          text: session.waitingFor?.trim() || "等待你的回复",
          since: view.since,
        });
      } else if (view.phase === "decide" && view.dispatch) {
        items.push({
          id: `decide:${view.dispatch.id}`,
          sessionKey: view.key,
          sessionTitle,
          kind: "decide",
          text: view.dispatch.question?.trim() || view.dispatch.title.trim() || "待你决定",
          since: view.since,
          dispatchId: view.dispatch.id,
        });
      } else if (view.phase === "error") {
        items.push({
          id: `error:${view.key}`,
          sessionKey: view.key,
          sessionTitle,
          kind: "error",
          text: (view.error && publicTaskFailure(view.error)) || "上一轮执行出错",
          since: view.since,
        });
      }
    }
  }

  items.sort((a, b) => b.since - a.since || a.id.localeCompare(b.id));
  return items.slice(0, BOARD_MAX_WAITING);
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

/** Finds the oldest actionable waiting item for a tapped notification target (Bot or Agent session). */
export function findWaitingItemForTarget(
  items: readonly WaitingQueueItem[],
  target: { kind: "bot"; botId: string } | { kind: "cli"; sessionKey: CliSessionKey },
): WaitingQueueItem | undefined {
  if (target.kind === "bot") {
    return items.find((item) => item.side === "bot" && item.botId === target.botId && item.canHandleInSheet);
  }
  return items.find((item) => item.side === "agent" && item.sessionKey === target.sessionKey && item.canHandleInSheet);
}
