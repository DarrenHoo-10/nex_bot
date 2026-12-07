// Materializes the per-data-dir `bin/` directory (`nex`, `nex.cmd`, `nex.mjs`,
// `nex-mcp.mjs`) and constructs lead instructions and single-launch Codex MCP
// override flags for multi-agent collaboration ("协作", code name `team`).
//
// Zero global CLI config mutations: everything lives inside the executor's own
// data directory and is injected per launched session via PATH/env/argv.
import { chmodSync, existsSync, mkdirSync, readFileSync, realpathSync, renameSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { parsePureNexCommand, type CliTeamDispatchMode } from "../../../shared/cli-team.ts";
import { parseNexSecretArgs } from "../../../shared/cli-secret-args.mjs";
import { parseNexTodoArgs } from "../../../shared/cli-todo-args.mjs";

export const LEAD_EDIT_GUARD_MESSAGE =
  "当前会话处于协作模式（主控角色）：主 Agent 只做规划、派发与决策，不能直接编写或修改项目文件。请将实现或修复任务派发给协作者（使用 `nex send <工人> --file .nex-team/fixes.md` 或 `nex start <agent> ...`），等其汇报后再请审查员复审；若需为 `nex --file` 准备临时说明文件，请写入工作区 `.nex-team/` 目录或系统临时目录。";

/** Returns true when `target` is equal to or lexically inside `root`. */
export function isInsideDir(root: string, target: string, platform: NodeJS.Platform = process.platform): boolean {
  const pathApi = platform === "win32" ? path.win32 : path.posix;
  const fold = (value: string) => (platform === "win32" ? value.toLowerCase() : value);
  const rel = pathApi.relative(fold(pathApi.resolve(root)), fold(pathApi.resolve(target)));
  return rel === "" || (!rel.startsWith("..") && !pathApi.isAbsolute(rel));
}

/** Validates a pure standalone `nex` command for ask-mode auto-approval, and
 * ensures any `--file`/`--findings` paths resolve strictly inside `sessionCwd`
 * (including after symlink resolution) so ask mode cannot silently exfiltrate
 * out-of-workspace files without prompting the user. */
export function isSafeAutoApproveNexCommand(
  command: unknown,
  sessionCwd: string | undefined,
  platform: NodeJS.Platform = process.platform,
): boolean {
  const parsed = parsePureNexCommand(command);
  if (!parsed) return false;
  if (parsed.fileArgs.length === 0) return true;
  if (!sessionCwd) return false;
  const pathApi = platform === "win32" ? path.win32 : path.posix;
  if (!pathApi.isAbsolute(sessionCwd)) return false;
  let rootReal: string;
  try {
    rootReal = realpathSync(sessionCwd);
  } catch {
    return false;
  }
  for (const rawPath of parsed.fileArgs) {
    if (!rawPath || rawPath.startsWith("~") || /^[\\/]{2}/.test(rawPath) || rawPath.includes("\0")) return false;
    const candidate = pathApi.resolve(sessionCwd, rawPath);
    if (!isInsideDir(sessionCwd, candidate, platform)) return false;
    try {
      const targetReal = realpathSync(candidate);
      if (!isInsideDir(rootReal, targetReal, platform)) return false;
    } catch {
      return false;
    }
  }
  return true;
}

/** Returns true ONLY when `filePath` targets a temporary collaboration spec file inside
 * `<sessionCwd>/.nex-team/` or the OS temp directory (never a project source/deliverable file). */
export function isLeadAllowedTempFilePath(
  filePath: unknown,
  sessionCwd: string | undefined,
  platform: NodeJS.Platform = process.platform,
  tmpDir: string = os.tmpdir(),
): boolean {
  if (typeof filePath !== "string") return false;
  const raw = filePath.trim();
  if (!raw || raw.includes("\0") || raw.startsWith("~") || /^[\\/]{2}/.test(raw)) return false;

  const pathApi = platform === "win32" ? path.win32 : path.posix;
  // Allow Git Bash POSIX `/tmp/...` paths on Windows when lexically clean without `..`.
  if (platform === "win32" && (raw.startsWith("/tmp/") || raw.startsWith("/var/tmp/"))) {
    const normalizedPosix = path.posix.normalize(raw);
    return (
      (normalizedPosix.startsWith("/tmp/") && normalizedPosix.length > 5) ||
      (normalizedPosix.startsWith("/var/tmp/") && normalizedPosix.length > 9)
    );
  }

  let candidate: string;
  if (pathApi.isAbsolute(raw)) {
    candidate = pathApi.resolve(raw);
  } else {
    if (!sessionCwd || !pathApi.isAbsolute(sessionCwd)) return false;
    candidate = pathApi.resolve(sessionCwd, raw);
  }

  const isSameDir = (a: string, b: string) =>
    pathApi.relative(platform === "win32" ? a.toLowerCase() : a, platform === "win32" ? b.toLowerCase() : b) === "";

  // If the candidate lies inside the active workspace, ONLY allow files strictly inside
  // `<sessionCwd>/.nex-team/` — never fall through to OS temp roots even when the workspace
  // itself resides under `/tmp` or `%TEMP%`.
  if (sessionCwd && pathApi.isAbsolute(sessionCwd)) {
    const resolvedCwd = pathApi.resolve(sessionCwd);
    if (isInsideDir(resolvedCwd, candidate, platform)) {
      const teamDir = pathApi.join(resolvedCwd, ".nex-team");
      if (!isInsideDir(teamDir, candidate, platform) || isSameDir(teamDir, candidate)) {
        return false;
      }
      return ancestorInsideRoot(candidate, teamDir, pathApi, platform, resolvedCwd);
    }
  }

  const tmpRoots: string[] = [];
  if (tmpDir && pathApi.isAbsolute(tmpDir)) tmpRoots.push(pathApi.resolve(tmpDir));
  if (platform !== "win32") {
    for (const posixTmp of ["/tmp", "/var/tmp"]) {
      if (!tmpRoots.includes(posixTmp)) tmpRoots.push(posixTmp);
    }
  }

  for (const root of tmpRoots) {
    if (!isInsideDir(root, candidate, platform) || isSameDir(root, candidate)) continue;
    if (ancestorInsideRoot(candidate, root, pathApi, platform)) return true;
  }
  return false;
}

function ancestorInsideRoot(
  candidate: string,
  root: string,
  pathApi: typeof path.posix | typeof path.win32,
  platform: NodeJS.Platform,
  parentRoot?: string,
): boolean {
  let cursor = candidate;
  for (let depth = 0; depth < 32; depth++) {
    if (existsSync(cursor)) {
      try {
        const realCursor = realpathSync(cursor);
        if (existsSync(root)) {
          return isInsideDir(realpathSync(root), realCursor, platform);
        }
        // `.nex-team/` does not exist yet: ensure the existing ancestor doesn't escape `sessionCwd` via symlink.
        if (parentRoot && existsSync(parentRoot)) {
          return isInsideDir(realpathSync(parentRoot), realCursor, platform);
        }
        return true;
      } catch {
        return false;
      }
    }
    const parent = pathApi.dirname(cursor);
    if (parent === cursor) break;
    cursor = parent;
  }
  return false;
}

const LEAD_MUTATING_INPLACE_RE = /(?:^|[\s;&|()])(?:sed\s+-[A-Za-z]*i|perl\s+-[A-Za-z]*i|git\s+apply\b|apply_patch\b|patch\b)/i;
const LEAD_PWSH_WRITE_RE = /\b(?:Set-Content|Add-Content|Out-File|WriteAllText|WriteAllLines|WriteAllBytes)\b/i;
const LEAD_INLINE_SCRIPT_WRITE_RE = /\b(?:python3?|py|node)\b[\s\S]*?(?:\s-(?:c|e)\b|--eval\b)[\s\S]*?(?:writeFile|appendFile|createWriteStream|write_text|write_bytes|open\s*\([^)]*['"][wa+])/i;

function isNullDevice(token: string): boolean {
  const clean = token.trim().replace(/^['"]|['"]$/g, "").toLowerCase();
  return clean === "/dev/null" || clean === "nul" || clean === "$null";
}

function isAllowedShellWriteTarget(
  token: string,
  sessionCwd: string | undefined,
  platform: NodeJS.Platform,
  tmpDir: string,
): boolean {
  const clean = token.trim().replace(/^['"]|['"]$/g, "");
  if (!clean) return false;
  if (isNullDevice(clean)) return true;
  if (/^(?:\$TMPDIR|\$\{TMPDIR\}|\$TEMP|\$TMP|\$env:TEMP|\$env:TMP|%TEMP%|%TMP%)[\\/]/i.test(clean) && !clean.includes("..")) {
    return true;
  }
  return isLeadAllowedTempFilePath(clean, sessionCwd, platform, tmpDir);
}

/** Extracts unquoted `>` / `>>` redirection targets from a shell command string. */
function extractShellRedirectTargets(command: string): string[] {
  const targets: string[] = [];
  let quote: "'" | '"' | null = null;
  for (let i = 0; i < command.length; i++) {
    const ch = command[i]!;
    if (quote) {
      if (ch === "\\" && quote === '"' && i + 1 < command.length) {
        i++;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      continue;
    }
    if (ch !== ">") continue;
    // Skip `>&` (fd duplication like `2>&1`)
    if (command[i + 1] === "&") {
      i++;
      continue;
    }
    let j = i + 1;
    if (command[j] === ">") j++;
    if (command[j] === "|") j++; // noclobber `>|`
    if (command[j] === "&") continue;
    while (j < command.length && /\s/.test(command[j]!)) j++;
    let target = "";
    let tq: "'" | '"' | null = null;
    while (j < command.length) {
      const c = command[j]!;
      if (tq) {
        if (c === tq) tq = null;
        else target += c;
        j++;
        continue;
      }
      if (c === "'" || c === '"') {
        tq = c;
        j++;
        continue;
      }
      if (/[\s;&|<>()]/.test(c)) break;
      target += c;
      j++;
    }
    if (target) targets.push(target);
    i = j - 1;
  }
  return targets;
}

/** Removes heredoc body lines so content written into an allowed temp spec never false-triggers,
 * while preserving all command lines before and after the heredoc for inspection. */
function stripHeredocBodies(command: string): string {
  const lines = command.split(/\r?\n/);
  const out: string[] = [];
  let delimiter: string | null = null;
  for (const line of lines) {
    if (delimiter !== null) {
      if (line.trim() === delimiter) delimiter = null;
      continue;
    }
    out.push(line);
    const match = /<<-?\s*['"]?([A-Za-z0-9_]+)['"]?/.exec(line);
    if (match?.[1]) delimiter = match[1];
  }
  return out.join("\n");
}

/** Returns true when a shell command executed by an active collaboration lead attempts to
 * mutate project files directly instead of delegating to a worker. Standalone `nex`
 * commands, read-only inspections, and writing temp files into `.nex-team/` or temp dir pass. */
export function isLeadBlockedShellCommand(
  command: unknown,
  sessionCwd: string | undefined,
  platform: NodeJS.Platform = process.platform,
  tmpDir: string = os.tmpdir(),
): boolean {
  if (typeof command !== "string") return false;
  const trimmed = command.trim();
  if (!trimmed) return false;
  if (parsePureNexCommand(trimmed) !== null) return false;

  const shellOnly = stripHeredocBodies(trimmed);
  const targets = extractShellRedirectTargets(shellOnly);
  if (targets.some((t) => !isAllowedShellWriteTarget(t, sessionCwd, platform, tmpDir))) {
    return true;
  }

  if (LEAD_MUTATING_INPLACE_RE.test(shellOnly)) return true;

  for (const segment of shellOnly.split(/[;\r\n]+|&&|\|\|/)) {
    if (LEAD_PWSH_WRITE_RE.test(segment)) {
      const allowedHint = /(?:^|[\s"'(=])(?:\.nex-team[\\/]|(?:\$env:TEMP|\$env:TMP|%TEMP%|%TMP%)[\\/])/i.test(segment);
      if (!allowedHint) return true;
    }
    const teeMatch = /(?:^|[\s|()])tee\s+(?:-[a-z]+\s+)*([^\s|()]+)/i.exec(segment);
    if (teeMatch && (!teeMatch[1] || !isAllowedShellWriteTarget(teeMatch[1], sessionCwd, platform, tmpDir))) {
      return true;
    }
  }

  if (LEAD_INLINE_SCRIPT_WRITE_RE.test(shellOnly)) {
    const touchesOnlyTemp = /\.nex-team[\\/]|\/tmp\/|os\.tmpdir|tempfile/i.test(shellOnly);
    if (!touchesOnlyTemp) return true;
  }

  return false;
}

export interface TeamBinPaths {
  binDir: string;
  mcpScript: string;
}

export const NEX_MCP_TOOL_NAMES = [
  "nex_agents",
  "nex_models",
  "nex_start",
  "nex_status",
  "nex_inbox",
  "nex_send",
  "nex_reply",
  "nex_read",
  "nex_stop",
  "nex_done",
  "nex_guide",
  "nex_task",
  "nex_ask",
  "nex_report",
  "nex_escalate",
  "nex_note",
  "nex_secret_list",
  "nex_secret_show",
  "nex_secret_request",
  "nex_secret_reveal",
  "nex_secret_rename",
  "nex_secret_delete",
  "nex_todo_list",
  "nex_todo_show",
] as const;

/** Restrained, static lead-session trigger injected ONLY on new sessions
 * (AGY `systemPrompt.append` and Codex `-c developer_instructions=...`; never
 * mutated on resume to preserve KV prefix cache). Detailed rules live in
 * `nex guide` on demand. Empty when dispatch is off. */
export function leadInstruction(mode: CliTeamDispatchMode): string {
  if (mode === "off") return "";
  if (mode === "auto") {
    return "支持 NexAgent 协作模式（`nex` / `nex_*`）：用户要求协作或适合并行/独立审查时，先执行 `nex guide`；开启协作后主会话只做规划、派发与决策，不直接修改项目代码。";
  }
  return "支持 NexAgent 协作模式（`nex` / `nex_*`）：仅在用户要求多 Agent 协作或独立审查时，先执行 `nex guide`；开启协作后主会话只做规划、派发与决策，不直接修改项目代码。";
}

const NEX_TODO_INSTRUCTION =
  "读取用户 NexBot 待办可运行 `nex todo list` / `nex todo show <id>`（或调用 `nex_todo_list` / `nex_todo_show`）。";

/** Static session prompt injected ONLY on new AGY / Codex sessions (never
 * mutated on resume to preserve KV prefix cache): combines collaboration lead
 * instructions (when dispatch is enabled) with always-on read-only `nex` tools. */
export function sessionInstruction(mode: CliTeamDispatchMode): string {
  const lead = leadInstruction(mode);
  return lead ? `${lead}\n${NEX_TODO_INSTRUCTION}` : NEX_TODO_INSTRUCTION;
}

/** Single-launch Codex `-c` overrides to mount the out-of-sandbox MCP bridge
 * without modifying `~/.codex/config.toml` (Phase 0 verified). */
export function codexMcpArgs(input: {
  node: string;
  mcpScript: string;
  pipe: string;
  httpUrl?: string | null;
  sessionToken: string;
  allowInAsk: boolean;
}): string[] {
  const envEntries = [
    `ELECTRON_RUN_AS_NODE="1"`,
    `NEX_PIPE=${JSON.stringify(input.pipe)}`,
    `NEX_SESSION=${JSON.stringify(input.sessionToken)}`,
    ...(input.httpUrl ? [`NEX_HTTP=${JSON.stringify(input.httpUrl)}`] : []),
  ];
  const args = [
    "-c", `mcp_servers.nex.command=${JSON.stringify(input.node)}`,
    "-c", `mcp_servers.nex.args=[${JSON.stringify(input.mcpScript)}]`,
    "-c", `mcp_servers.nex.env={${envEntries.join(",")}}`,
  ];
  if (input.allowInAsk) {
    for (const tool of NEX_MCP_TOOL_NAMES) {
      args.push("-c", `mcp_servers.nex.tools.${tool}.approval_mode="approve"`);
    }
  }
  return args;
}

/** Prepends `binDir` onto a PATH string cleanly for the target platform. */
export function prependPath(binDir: string, currentPath: string | undefined, platform: NodeJS.Platform = process.platform): string {
  const sep = platform === "win32" ? ";" : ":";
  const parts = (currentPath ?? "").split(sep).filter(Boolean);
  const norm = (value: string) => (platform === "win32" ? value.toLowerCase() : value);
  if (parts.length > 0 && norm(parts[0]!) === norm(binDir)) return parts.join(sep);
  return [binDir, ...parts.filter((part) => norm(part) !== norm(binDir))].join(sep);
}

/** Writes `nex.mjs`, `nex-mcp.mjs`, `nex`, and (on Windows) `nex.cmd` into
 * `<dataDir>/cli-agents-bin/` whenever content changed. Safe across restarts. */
export function ensureTeamBin(dataDir: string, nodePath: string, platform: NodeJS.Platform = process.platform): TeamBinPaths {
  const binDir = path.join(dataDir, "cli-agents-bin");
  mkdirSync(binDir, { recursive: true });
  const mcpScript = path.join(binDir, "nex-mcp.mjs");

  writeIfChanged(path.join(binDir, "nex.mjs"), NEX_CLI_SOURCE);
  writeIfChanged(mcpScript, NEX_MCP_SOURCE);
  writeIfChanged(path.join(binDir, "nex"), posixWrapper(nodePath), 0o755, platform);
  if (platform === "win32") {
    writeIfChanged(path.join(binDir, "nex.cmd"), windowsCmdWrapper(nodePath));
  }
  return { binDir, mcpScript };
}

function writeIfChanged(file: string, content: string, mode?: number, platform: NodeJS.Platform = process.platform): void {
  let existing: string | null = null;
  try {
    existing = readFileSync(file, "utf8");
  } catch {
    // not created yet
  }
  if (existing !== content) {
    const tmp = `${file}.${process.pid}.tmp`;
    writeFileSync(tmp, content, "utf8");
    renameSync(tmp, file);
  }
  if (mode !== undefined && platform !== "win32") {
    try {
      chmodSync(file, mode);
    } catch {
      // ignore on filesystems without POSIX modes
    }
  }
}

function windowsCmdWrapper(nodePath: string): string {
  const safeNode = nodePath.replace(/%/g, "%%");
  return [
    "@echo off",
    "setlocal",
    'set "NEX_NODE=%NEXBOT_HOOK_NODE%"',
    `if "%NEX_NODE%"=="" set "NEX_NODE=${safeNode}"`,
    'set "ELECTRON_RUN_AS_NODE=1"',
    '"%NEX_NODE%" "%~dp0nex.mjs" %*',
    "exit /b %ERRORLEVEL%",
    "",
  ].join("\r\n");
}

function posixWrapper(nodePath: string): string {
  const escaped = nodePath.replace(/'/g, "'\\''");
  return [
    "#!/usr/bin/env sh",
    'DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"',
    'SCRIPT="$DIR/nex.mjs"',
    "if command -v cygpath >/dev/null 2>&1; then",
    '  SCRIPT="$(cygpath -w "$SCRIPT")"',
    "fi",
    `NODE_BIN="\${NEXBOT_HOOK_NODE:-'${escaped}'}"`,
    'ELECTRON_RUN_AS_NODE=1 exec "$NODE_BIN" "$SCRIPT" "$@"',
    "",
  ].join("\n");
}

// ---------------------------------------------------------------------------
// Zero-dependency `nex.mjs` CLI source (executed via ELECTRON_RUN_AS_NODE=1)

export const NEX_CLI_SOURCE = `// NexAgent collaboration & secrets CLI (zero dependencies, runs inside NexBot sessions).
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import { StringDecoder } from "node:string_decoder";

const MUTATING = new Set(["start", "send", "reply", "stop", "done", "ask", "report", "escalate"]);
const MAX_FILE_BYTES = 64 * 1024;
const TIMEOUT_MS = 65_000;
const SECRET_WAIT_TIMEOUT_MS = 560_000;
const SECRET_ACK_TIMEOUT_MS = 10_000;
const REPLY_LIMIT = 2 * 1024 * 1024;

// --- Inline secret masking (must stay behaviour-identical to shared/secrets.ts) ---
function escapeRegExp(literal) {
  return literal.replace(/[.*+?^\${}()|[\\]\\\\]/g, "\\\\$&");
}

function maskVariants(value) {
  if (typeof value !== "string" || value.length < 4) return [];
  const b64 = Buffer.from(value, "utf8").toString("base64");
  const b64url = b64.replace(/\\+/g, "-").replace(/\\//g, "_").replace(/=+$/g, "");
  let uri = value;
  try {
    uri = encodeURIComponent(value);
  } catch {
    uri = value;
  }
  const jsonEscaped = JSON.stringify(value).slice(1, -1);
  const unique = new Set();
  for (const candidate of [value, b64, b64url, uri, jsonEscaped]) {
    if (candidate.length >= 4) unique.add(candidate);
  }
  return [...unique].sort((a, b) => b.length - a.length);
}

function compileMasker(entries, options) {
  const replacements = new Map();
  const needles = [];
  for (const entry of entries || []) {
    if (!entry || typeof entry.value !== "string" || entry.value.length < 4) continue;
    const rep = options && options.external ? "[已隐藏]" : (entry.replacement ?? \`[密钥:\${entry.label}]\`);
    for (const variant of maskVariants(entry.value)) {
      if (!replacements.has(variant)) {
        replacements.set(variant, rep);
        needles.push(variant);
      }
    }
  }
  if (needles.length === 0) return { regex: null, replacements, maxLen: 0 };
  needles.sort((a, b) => b.length - a.length);
  const maxLen = needles[0].length;
  const regex = new RegExp(needles.map(escapeRegExp).join("|"), "g");
  return { regex, replacements, maxLen };
}

function applyCompiled(text, compiled) {
  if (!compiled.regex || !text) return { text, count: 0 };
  let count = 0;
  compiled.regex.lastIndex = 0;
  const out = text.replace(compiled.regex, (matched) => {
    count += 1;
    return compiled.replacements.get(matched) ?? "[已隐藏]";
  });
  return { text: out, count };
}

class StreamMasker {
  constructor(entries, options) {
    this.compiled = compileMasker(entries, options);
    this.buffer = "";
    this.count = 0;
  }
  push(chunk) {
    if (!chunk) return "";
    if (!this.compiled.regex) return chunk;
    this.buffer += chunk;
    const { regex, replacements, maxLen } = this.compiled;
    const keep = maxLen - 1;
    if (this.buffer.length < maxLen) return "";
    let out = "";
    let pos = 0;
    while (pos <= this.buffer.length - maxLen) {
      regex.lastIndex = pos;
      const match = regex.exec(this.buffer);
      if (!match) {
        const safeEnd = this.buffer.length - keep;
        out += this.buffer.slice(pos, safeEnd);
        pos = safeEnd;
        break;
      }
      if (match.index + maxLen <= this.buffer.length) {
        out += this.buffer.slice(pos, match.index);
        out += replacements.get(match[0]) ?? "[已隐藏]";
        this.count += 1;
        pos = match.index + match[0].length;
      } else {
        const safeEnd = Math.min(match.index, this.buffer.length - keep);
        if (safeEnd > pos) {
          out += this.buffer.slice(pos, safeEnd);
          pos = safeEnd;
        }
        break;
      }
    }
    this.buffer = this.buffer.slice(pos);
    return out;
  }
  flush() {
    if (!this.buffer) return "";
    const remaining = this.buffer;
    this.buffer = "";
    const masked = applyCompiled(remaining, this.compiled);
    this.count += masked.count;
    return masked.text;
  }
}

function usage() {
  return [
    "用法: nex <命令> [选项] [--json]",
    "主会话命令: agents | models | start | status | inbox | send | reply | read | stop | done | guide",
    "工人命令:   task | ask | report | escalate | inbox | note",
    "密钥命令:   secret list | show | request | reveal | run | put | rename | delete",
    "待办命令:   todo list | show",
    "运行 \`nex guide\` 查看完整协作、密钥与待办说明。",
  ].join("\\n");
}

function todoUsage() {
  return [
    "用法: nex todo <子命令> [选项]",
    "  list [关键词] [--status <open|all|todo|running|review|done>] [--owner <me|botId|名称>] [--date <YYYY-MM-DD|today|overdue|undated>] [--limit <n>] [--json]",
    "  show <id> [--json]",
  ].join("\\n");
}

function secretUsage() {
  return [
    "用法: nex secret <子命令> [选项]",
    "  list [关键词] [--json]",
    "  show <id> [--json]",
    "  request --scene <场景> --form <JSON或文件> [--wait] [--update <id> --version <v>] [--json]",
    "  reveal <id> [--json]",
    "  run <id> [--env VAR=field]... -- <命令...>",
    "  put --scene <场景> --form <JSON或文件> [--update <id> --version <v>] [--json]  (值仅从 stdin JSON 读取)",
    "  rename <id> --scene <新场景> --version <v> [--json]",
    "  delete <id> --version <v> [--json]",
  ].join("\\n");
}

function readUtf8File(filePath, label) {
  try {
    const buf = readFileSync(filePath);
    if (buf.length > MAX_FILE_BYTES) {
      throw new Error(\`\${label} 文件超过 64 KB 上限: \${filePath}\`);
    }
    return buf.toString("utf8");
  } catch (error) {
    throw new Error(\`无法读取 \${label} 文件 (\${filePath}): \${error instanceof Error ? error.message : String(error)}\`);
  }
}

function parseCliArgs(argv) {
  let json = false;
  const positional = [];
  const flags = Object.create(null);
  const valueFlags = new Set(["file", "findings", "title", "role", "in", "after", "model", "effort", "permissions", "outcome", "files", "text", "brief", "options", "reason", "limit"]);

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--json") {
      json = true;
      continue;
    }
    if (arg === "--help" || arg === "-h") {
      flags.help = true;
      continue;
    }
    if (arg.startsWith("--")) {
      const eq = arg.indexOf("=");
      const name = eq > 2 ? arg.slice(2, eq) : arg.slice(2);
      if (valueFlags.has(name)) {
        const value = eq > 2 ? arg.slice(eq + 1) : argv[++i];
        if (value === undefined) throw new Error(\`选项 --\${name} 缺少参数值\`);
        flags[name] = value;
        continue;
      }
      throw new Error(\`未知选项: --\${name}\`);
    }
    positional.push(arg);
  }
  return { json, positional, flags };
}

function buildPayload(command, positional, flags) {
  const args = {};
  if (command === "start" || command === "models") {
    if (positional[0]) args.agent = positional[0];
  } else if (command === "send" || command === "read" || command === "stop") {
    if (positional[0]) args.worker = positional[0];
  } else if (command === "reply") {
    if (positional[0]) args.mailId = positional[0];
  }

  for (const key of ["title", "role", "in", "after", "model", "effort", "permissions", "outcome", "files", "text", "brief", "options", "reason"]) {
    if (flags[key] !== undefined) args[key] = flags[key];
  }
  if (flags.limit !== undefined) {
    const n = Number(flags.limit);
    if (!Number.isFinite(n) || n < 1) throw new Error("--limit 须为正整数");
    args.limit = Math.round(n);
  }
  if (flags.file !== undefined) {
    args.body = readUtf8File(flags.file, "--file");
  }
  if (flags.findings !== undefined) {
    const raw = readUtf8File(flags.findings, "--findings");
    let parsed;
    try {
      parsed = JSON.parse(raw);
    } catch {
      throw new Error("--findings 文件不是有效的 JSON 数组");
    }
    if (!Array.isArray(parsed)) throw new Error("--findings 须为 JSON 数组");
    args.findings = parsed;
  }
  return args;
}

function callPipe(pipe, payload, timeoutMs = TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    let settled = false;
    let sent = false;
    let buffer = "";
    const socket = net.connect(pipe);
    const timer = setTimeout(() => {
      finish(new Error(sent ? "UNCERTAIN_TIMEOUT" : "CONNECT_TIMEOUT"));
    }, timeoutMs);
    const finish = (err, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      socket.destroy();
      if (err) reject(err);
      else resolve(value);
    };
    socket.setEncoding("utf8");
    socket.on("error", (err) => finish(err));
    socket.on("close", () => finish(new Error(sent ? "UNCERTAIN_CLOSED" : "CONNECT_CLOSED")));
    socket.on("connect", () => {
      sent = true;
      socket.write(JSON.stringify(payload) + "\\n");
    });
    socket.on("data", (chunk) => {
      buffer += chunk;
      if (buffer.length > REPLY_LIMIT) return finish(new Error("REPLY_TOO_LARGE"));
      const end = buffer.indexOf("\\n");
      if (end < 0) return;
      try {
        finish(null, JSON.parse(buffer.slice(0, end)));
      } catch {
        finish(new Error("INVALID_REPLY"));
      }
    });
  });
}

function callHttp(httpUrl, token, payload, route = "/team", timeoutMs = TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    let sent = false;
    const url = new URL(route, httpUrl);
    const body = JSON.stringify(payload);
    const req = http.request(
      {
        hostname: url.hostname,
        port: url.port,
        path: url.pathname,
        method: "POST",
        headers: {
          "Content-Type": "application/json; charset=utf-8",
          "Content-Length": Buffer.byteLength(body),
          Authorization: \`Bearer \${token}\`,
        },
        timeout: timeoutMs,
      },
      (res) => {
        const chunks = [];
        let size = 0;
        res.on("data", (chunk) => {
          size += chunk.length;
          if (size <= REPLY_LIMIT) chunks.push(chunk);
        });
        res.on("end", () => {
          try {
            resolve(JSON.parse(Buffer.concat(chunks).toString("utf8")));
          } catch {
            reject(new Error("INVALID_REPLY"));
          }
        });
      },
    );
    req.on("timeout", () => {
      req.destroy(new Error(sent ? "UNCERTAIN_TIMEOUT" : "CONNECT_TIMEOUT"));
    });
    req.on("error", (err) => reject(err));
    sent = true;
    req.end(body);
  });
}

async function sendRequest(command, args, kind = "team", timeoutMs = TIMEOUT_MS) {
  const pipe = process.env.NEX_PIPE;
  const httpUrl = process.env.NEX_HTTP;
  const token = process.env.NEX_SESSION;
  if (!token || (!pipe && !httpUrl)) {
    throw new Error("只能在 NexBot 启动的会话里使用 nex 命令。");
  }
  const payload = { v: 1, kind, token, command, args };
  const route = kind === "secret" ? "/secret" : kind === "todo" ? "/todo" : "/team";
  if (pipe) {
    try {
      return await callPipe(pipe, payload, timeoutMs);
    } catch (error) {
      const code = error && typeof error === "object" ? error.code : undefined;
      if (httpUrl && (code === "EPERM" || code === "EACCES" || code === "ENOENT")) {
        return await callHttp(httpUrl, token, payload, route, timeoutMs);
      }
      throw error;
    }
  }
  return await callHttp(httpUrl, token, payload, route, timeoutMs);
}

function readStdinUtf8() {
  return new Promise((resolve, reject) => {
    if (process.stdin.isTTY) {
      reject(new Error("nex secret put 只能从标准输入读取 JSON 值，不能用交互终端或命令行参数。"));
      return;
    }
    const chunks = [];
    let size = 0;
    process.stdin.on("data", (chunk) => {
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      size += buf.length;
      if (size > MAX_FILE_BYTES) {
        reject(new Error("标准输入超过 64 KB 上限"));
        process.stdin.destroy();
        return;
      }
      chunks.push(buf);
    });
    process.stdin.on("error", reject);
    process.stdin.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
  });
}

function parseFormInput(raw) {
  const value = String(raw ?? "");
  const trimmed = value.trim();
  const inline = trimmed.startsWith("{") || trimmed.startsWith("[");
  // A path is opened exactly as given, so it is the file ask-mode approval checked (the shared parser refuses padded paths).
  if (!inline && trimmed !== value) throw new Error("--form 的文件路径不能以空白开头或结尾");
  const text = inline ? trimmed : readUtf8File(value, "--form");
  let parsed;
  try {
    parsed = JSON.parse(text);
  } catch {
    throw new Error("--form 须为有效的 JSON 对象或数组");
  }
  if (Array.isArray(parsed)) return { fields: parsed };
  if (parsed && typeof parsed === "object") return parsed;
  throw new Error("--form 须为有效的 JSON 对象或数组");
}

// --- Shared secret arg parser (embedded verbatim from shared/cli-secret-args.mjs) ---
${parseNexSecretArgs.toString()}

// --- Shared todo arg parser (embedded verbatim from shared/cli-todo-args.mjs) ---
${parseNexTodoArgs.toString()}

// Core answers "retryable" only before it ran anything (the computer just reconnected), so sending again is safe.
async function sendSecretRequest(command, args, timeoutMs = TIMEOUT_MS) {
  for (let attempt = 0; ; attempt++) {
    const reply = await sendRequest(command, args, "secret", timeoutMs);
    if (attempt >= 2 || !(reply && reply.ok === false && reply.data && reply.data.retryable === true)) return reply;
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
}

// After a --wait answer is printed: Core keeps the session wakeup for that card until told the answer arrived.
async function ackSecretWait(reply) {
  const data = reply && reply.data;
  if (!data || typeof data.requestId !== "string" || (data.status !== "provided" && data.status !== "dismissed")) return;
  try {
    await sendRequest("ack", { requestId: data.requestId }, "secret", SECRET_ACK_TIMEOUT_MS);
  } catch {
    /* Core falls back to the session wakeup */
  }
}

async function runSecretCli(rawArgv) {
  const sub = rawArgv[0];
  if (!sub || sub === "--help" || sub === "-h") {
    process.stdout.write(secretUsage() + "\\n");
    process.exit(0);
  }

  if (sub === "run") {
    const rest = rawArgv.slice(1);
    const sep = rest.indexOf("--");
    if (sep < 0) throw new Error("用法: nex secret run <id> [--env VAR=field]... -- <命令...>");
    const head = rest.slice(0, sep);
    const cmd = rest.slice(sep + 1);
    if (!cmd.length) throw new Error("请在 -- 后指定要执行的命令");
    let itemId = "";
    const envMappings = [];
    for (let i = 0; i < head.length; i++) {
      const tok = head[i];
      if (tok === "--env" || tok === "-e") {
        const val = head[++i];
        if (!val) throw new Error("选项 --env 缺少参数值（格式 VAR=field）");
        envMappings.push(val);
      } else if (tok.startsWith("--env=")) {
        envMappings.push(tok.slice("--env=".length));
      } else if (tok.startsWith("-")) {
        throw new Error(\`未知选项: \${tok}\`);
      } else if (!itemId) {
        itemId = tok;
      } else {
        throw new Error(\`多余参数: \${tok}\`);
      }
    }
    if (!itemId) throw new Error("缺少密钥 ID");
    const parsedMappings = envMappings.map((pair) => {
      const eq = pair.indexOf("=");
      if (eq <= 0 || eq === pair.length - 1) throw new Error(\`--env 格式无效（应为 VAR=field）: \${pair}\`);
      const envName = pair.slice(0, eq).trim();
      const field = pair.slice(eq + 1).trim();
      if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(envName)) throw new Error(\`环境变量名无效: \${envName}\`);
      return { envName, field };
    });
    const reqFields = parsedMappings.length ? [...new Set(parsedMappings.map((m) => m.field))] : [];
    const reply = await sendSecretRequest("material", { itemId, ...(reqFields.length ? { fields: reqFields } : {}) });
    if (!reply || !reply.ok || !reply.data || !reply.data.values) {
      process.stderr.write((reply && reply.error ? reply.error : "获取密钥失败") + "\\n");
      process.exit(1);
    }
    const secretValues = reply.data.values;
    const maskEntries = Array.isArray(reply.data.mask) ? reply.data.mask : [];
    const childEnv = { ...process.env };
    if (parsedMappings.length) {
      for (const { envName, field } of parsedMappings) {
        if (!(field in secretValues)) {
          process.stderr.write(\`密钥不存在字段: \${field}\\n\`);
          process.exit(1);
        }
        childEnv[envName] = String(secretValues[field]);
      }
    } else {
      for (const [k, v] of Object.entries(secretValues)) {
        if (v === undefined || v === null || v === "") continue;
        const envName = k.toUpperCase().replace(/[^A-Z0-9_]/g, "_");
        if (/^[A-Z_][A-Z0-9_]*$/.test(envName)) childEnv[envName] = String(v);
      }
    }
    const outMasker = new StreamMasker(maskEntries);
    const errMasker = new StreamMasker(maskEntries);
    const outDecoder = new StringDecoder("utf8");
    const errDecoder = new StringDecoder("utf8");
    const writeAndFlush = (stream, chunk) => new Promise((resolve) => {
      if (!chunk) {
        if (stream.writableLength === 0) { resolve(); return; }
        stream.write("", () => resolve());
        return;
      }
      stream.write(chunk, () => resolve());
    });
    const outcome = await new Promise((resolve) => {
      const child = spawn(cmd[0], cmd.slice(1), {
        stdio: ["inherit", "pipe", "pipe"],
        env: childEnv,
        shell: false,
      });
      let childEnded = false;
      const forwardSignals = process.platform === "win32" ? ["SIGINT", "SIGTERM"] : ["SIGINT", "SIGTERM", "SIGHUP"];
      const signalHandlers = [];
      for (const sig of forwardSignals) {
        const handler = () => {
          if (!childEnded && child.pid) {
            try { child.kill(sig); } catch { /* child may already be gone */ }
          }
        };
        signalHandlers.push([sig, handler]);
        process.on(sig, handler);
      }
      const onProcessExit = () => {
        if (!childEnded && child.pid) {
          try { child.kill("SIGTERM"); } catch { /* ignore */ }
        }
      };
      process.once("exit", onProcessExit);
      const cleanupSignals = () => {
        process.off("exit", onProcessExit);
        for (const [sig, handler] of signalHandlers) {
          process.off(sig, handler);
        }
      };
      child.stdout.on("data", (chunk) => {
        const masked = outMasker.push(outDecoder.write(chunk));
        if (masked) process.stdout.write(masked);
      });
      child.stderr.on("data", (chunk) => {
        const masked = errMasker.push(errDecoder.write(chunk));
        if (masked) process.stderr.write(masked);
      });
      child.on("exit", () => {
        childEnded = true;
      });
      child.on("error", async (err) => {
        childEnded = true;
        cleanupSignals();
        const tailErr = errMasker.push(errDecoder.end()) + errMasker.flush();
        const msg = applyCompiled(err instanceof Error ? err.message : String(err), compileMasker(maskEntries)).text;
        await writeAndFlush(process.stderr, \`\${tailErr}执行命令失败: \${msg}\\n\`);
        resolve({ code: 127, signal: null });
      });
      child.on("close", async (code, signal) => {
        childEnded = true;
        cleanupSignals();
        const tailOut = outMasker.push(outDecoder.end()) + outMasker.flush();
        const tailErr = errMasker.push(errDecoder.end()) + errMasker.flush();
        await Promise.all([
          writeAndFlush(process.stdout, tailOut),
          writeAndFlush(process.stderr, tailErr),
        ]);
        resolve({ code: typeof code === "number" ? code : null, signal: signal || null });
      });
    });
    for (const k of Object.keys(secretValues)) delete secretValues[k];
    if (outcome.signal) {
      if (process.platform !== "win32") {
        try {
          process.kill(process.pid, outcome.signal);
          await new Promise((r) => setTimeout(r, 50));
        } catch {
          /* fall through to numeric exit code */
        }
      }
      const sigNum = (os.constants && os.constants.signals && os.constants.signals[outcome.signal]) || 0;
      process.exit(sigNum > 0 ? 128 + sigNum : 1);
    }
    process.exit(typeof outcome.code === "number" ? outcome.code : 0);
  }

  const parsedSecret = parseNexSecretArgs(rawArgv);
  if (!parsedSecret.ok) {
    throw new Error(parsedSecret.error + (parsedSecret.error.startsWith("未知或不支持") ? "\\n" + secretUsage() : ""));
  }
  if (parsedSecret.help) {
    process.stdout.write(secretUsage() + "\\n");
    process.exit(0);
  }
  const { json, wait, positional, flags } = parsedSecret;

  const args = {};
  if (sub === "list") {
    if (flags.query !== undefined) args.query = flags.query;
    else if (positional[0]) args.query = positional[0];
  } else if (sub === "show" || sub === "reveal") {
    if (!positional[0]) throw new Error(\`用法: nex secret \${sub} <id>\`);
    args.itemId = positional[0];
  } else if (sub === "rename") {
    if (!positional[0]) throw new Error("用法: nex secret rename <id> --scene <新场景> --version <v>");
    args.itemId = positional[0];
    if (flags.scene !== undefined) args.scene = flags.scene;
    if (flags.version !== undefined) args.expectedVersion = Number(flags.version);
  } else if (sub === "delete") {
    if (!positional[0]) throw new Error("用法: nex secret delete <id> --version <v>");
    args.itemId = positional[0];
    if (flags.version !== undefined) args.expectedVersion = Number(flags.version);
  } else if (sub === "request") {
    if (flags.scene !== undefined) args.scene = flags.scene;
    if (flags.form !== undefined) args.form = parseFormInput(flags.form);
    else if (flags.fields !== undefined) args.form = parseFormInput(flags.fields);
    if (flags.update !== undefined) args.itemId = flags.update;
    if (flags.version !== undefined) args.expectedVersion = Number(flags.version);
    if (wait) args.wait = true;
    if (flags.timeout !== undefined) args.timeoutMs = Number(flags.timeout) * 1000;
  } else if (sub === "put") {
    if (flags.scene !== undefined) args.scene = flags.scene;
    if (flags.form !== undefined) args.form = parseFormInput(flags.form);
    else if (flags.fields !== undefined) args.form = parseFormInput(flags.fields);
    if (flags.update !== undefined) args.itemId = flags.update;
    if (flags.version !== undefined) args.expectedVersion = Number(flags.version);
    const stdinRaw = (await readStdinUtf8()).trim();
    if (!stdinRaw) throw new Error("标准输入为空，请通过 stdin 传入 JSON 值对象");
    let parsedValues;
    try {
      parsedValues = JSON.parse(stdinRaw);
    } catch {
      throw new Error("标准输入不是有效的 JSON 对象");
    }
    if (!parsedValues || typeof parsedValues !== "object" || Array.isArray(parsedValues)) {
      throw new Error("标准输入须为 JSON 对象（字段 key 到值的映射）");
    }
    args.values = parsedValues;
  } else {
    throw new Error(\`未知密钥子命令: \${sub}\\n\` + secretUsage());
  }

  const waitLong = (sub === "request" && wait) || sub === "delete" || (sub === "put" && Boolean(args.itemId));
  const reply = await sendSecretRequest(sub, args, waitLong ? SECRET_WAIT_TIMEOUT_MS : TIMEOUT_MS);
  const ok = Boolean(reply && reply.ok);
  if (json) process.stdout.write(JSON.stringify(reply, null, 2) + "\\n");
  else if (ok) {
    if (typeof reply.text === "string" && reply.text) process.stdout.write(reply.text + "\\n");
  } else process.stderr.write((reply && typeof reply.error === "string" ? reply.error : "密钥命令失败") + "\\n");
  if (sub === "request" && wait) await ackSecretWait(reply);
  process.exit(ok ? 0 : 1);
}

async function sendTodoRequest(command, args, timeoutMs = TIMEOUT_MS) {
  for (let attempt = 0; ; attempt++) {
    const reply = await sendRequest(command, args, "todo", timeoutMs);
    if (attempt >= 2 || !(reply && reply.ok === false && reply.data && reply.data.retryable === true)) return reply;
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
}

async function runTodoCli(rawArgv) {
  const sub = rawArgv[0];
  if (!sub || sub === "--help" || sub === "-h") {
    process.stdout.write(todoUsage() + "\\n");
    process.exit(0);
  }
  const parsedTodo = parseNexTodoArgs(rawArgv);
  if (!parsedTodo.ok) {
    throw new Error(parsedTodo.error + (parsedTodo.error.startsWith("未知的待办子命令") ? "\\n" + todoUsage() : ""));
  }
  if (parsedTodo.help) {
    process.stdout.write(todoUsage() + "\\n");
    process.exit(0);
  }
  const { json, positional, flags } = parsedTodo;
  const args = {};
  if (parsedTodo.sub === "list") {
    if (flags.query !== undefined) args.query = flags.query;
    else if (positional.length) args.query = positional.join(" ");
    if (flags.status !== undefined) args.status = flags.status;
    if (flags.owner !== undefined) args.owner = flags.owner;
    if (flags.date !== undefined) args.date = flags.date;
    if (flags.limit !== undefined) {
      const n = Number(flags.limit);
      if (!Number.isFinite(n) || !Number.isInteger(n) || n < 1) throw new Error("--limit 须为正整数");
      args.limit = n;
    }
  } else if (parsedTodo.sub === "show") {
    if (!positional[0]) throw new Error("用法: nex todo show <id>");
    args.todoId = positional[0];
  } else {
    throw new Error(\`未知的待办子命令: \${String(parsedTodo.sub)}\\n\` + todoUsage());
  }

  const reply = await sendTodoRequest(parsedTodo.sub, args);
  const ok = Boolean(reply && reply.ok);
  if (json) process.stdout.write(JSON.stringify(reply, null, 2) + "\\n");
  else if (ok) {
    if (typeof reply.text === "string" && reply.text) process.stdout.write(reply.text + "\\n");
  } else process.stderr.write((reply && typeof reply.error === "string" ? reply.error : "待办命令失败") + "\\n");
  process.exit(ok ? 0 : 1);
}

async function main() {
  const rawArgv = process.argv.slice(2);
  if (rawArgv[0] === "secret") {
    await runSecretCli(rawArgv.slice(1));
    return;
  }
  if (rawArgv[0] === "todo") {
    await runTodoCli(rawArgv.slice(1));
    return;
  }
  const { json, positional, flags } = parseCliArgs(rawArgv);
  const command = positional[0];
  if (!command || flags.help) {
    process.stdout.write(usage() + "\\n");
    process.exit(0);
  }
  const args = buildPayload(command, positional.slice(1), flags);
  let reply;
  try {
    reply = await sendRequest(command, args);
  } catch (error) {
    const msg = error instanceof Error ? error.message : String(error);
    if (MUTATING.has(command) && msg.startsWith("UNCERTAIN_")) {
      const uncertain = { ok: false, uncertain: true, error: "结果待确认，请运行 \`nex status\` 或 \`nex inbox\` 确认，不要盲目重试。" };
      if (json) process.stdout.write(JSON.stringify(uncertain, null, 2) + "\\n");
      else process.stderr.write(uncertain.error + "\\n");
      process.exit(2);
    }
    if (json) process.stdout.write(JSON.stringify({ ok: false, error: msg }, null, 2) + "\\n");
    else process.stderr.write(msg + "\\n");
    process.exit(1);
  }

  if (reply && reply.uncertain && MUTATING.has(command)) {
    const uncertain = { ok: false, uncertain: true, error: reply.error || "结果待确认，请运行 \`nex status\` 或 \`nex inbox\` 确认，不要盲目重试。" };
    if (json) process.stdout.write(JSON.stringify(uncertain, null, 2) + "\\n");
    else process.stderr.write(uncertain.error + "\\n");
    process.exit(2);
  }
  if (json) {
    process.stdout.write(JSON.stringify(reply, null, 2) + "\\n");
    process.exit(reply && reply.ok ? 0 : 1);
  }
  if (reply && reply.ok) {
    if (typeof reply.text === "string" && reply.text) process.stdout.write(reply.text + "\\n");
    process.exit(0);
  }
  process.stderr.write((reply && typeof reply.error === "string" ? reply.error : "协作命令失败") + "\\n");
  process.exit(1);
}

main().catch((error) => {
  process.stderr.write((error instanceof Error ? error.message : String(error)) + "\\n");
  process.exit(1);
});
`;

// ---------------------------------------------------------------------------
// Zero-dependency `nex-mcp.mjs` stdio MCP server (for Codex sandbox / ask / readonly)

export const NEX_MCP_SOURCE = `// Thin stdio MCP bridge for NexAgent collaboration & secrets (runs outside Codex sandbox).
// Security boundary: NEVER reads local file paths on behalf of a sandboxed model;
// callers pass UTF-8 strings inline via JSON tool arguments (body/text).
import http from "node:http";
import net from "node:net";

const TIMEOUT_MS = 65_000;
const REPLY_LIMIT = 2 * 1024 * 1024;

const TOOLS = [
  { name: "nex_guide", command: "guide", description: "打印当前版本的多 Agent 协作完整指南与规则。", inputSchema: { type: "object", properties: {} } },
  { name: "nex_agents", command: "agents", description: "查看本机可派活的 Agent 及各引擎当前可用模型 ID（所有工人固定以最高权限启动）。", inputSchema: { type: "object", properties: {} } },
  {
    name: "nex_models", command: "models", description: "查看指定（或全部）Agent 当前可用模型 ID、名称与推理强度，启动协作前用于选择准确 model。",
    inputSchema: {
      type: "object",
      properties: { agent: { type: "string", enum: ["claude", "codex", "agy"] } },
    },
  },
  {
    name: "nex_start", command: "start", description: "以最高权限模式派出一个协作工人（仅主会话可用）；指定 model 时请先从 nex_agents / nex_models 获取准确模型 ID。",
    inputSchema: {
      type: "object",
      properties: {
        agent: { type: "string", enum: ["claude", "codex", "agy"] },
        title: { type: "string" },
        body: { type: "string", description: "任务说明正文（直接传 UTF-8 字符串）" },
        role: { type: "string" },
        in: { type: "string", description: "here | worktree | <工人名>" },
        after: { type: "string", description: "逗号分隔的依赖工人名" },
        model: { type: "string", description: "来自 nex_agents / nex_models 的精确模型 ID" },
        effort: { type: "string" },
      },
      required: ["agent", "title", "body"],
    },
  },
  { name: "nex_status", command: "status", description: "查看当前协作及所有工人状态。", inputSchema: { type: "object", properties: {} } },
  { name: "nex_inbox", command: "inbox", description: "读取未读协作消息并标记已读。", inputSchema: { type: "object", properties: {} } },
  {
    name: "nex_send", command: "send", description: "向已有工人发送跟进或补充说明（仅主会话可用）。",
    inputSchema: {
      type: "object",
      properties: { worker: { type: "string" }, body: { type: "string", description: "消息正文（直接传 UTF-8 字符串）" } },
      required: ["worker", "body"],
    },
  },
  {
    name: "nex_reply", command: "reply", description: "回答工人的提问（仅主会话可用）。",
    inputSchema: {
      type: "object",
      properties: { mailId: { type: "string" }, text: { type: "string", description: "答复内容" } },
      required: ["mailId", "text"],
    },
  },
  {
    name: "nex_read", command: "read", description: "读取指定工人最近的对话记录（仅主会话可用）。",
    inputSchema: {
      type: "object",
      properties: { worker: { type: "string" }, limit: { type: "integer" } },
      required: ["worker"],
    },
  },
  {
    name: "nex_stop", command: "stop", description: "停止指定工人（仅主会话可用）。",
    inputSchema: {
      type: "object",
      properties: { worker: { type: "string" }, reason: { type: "string" } },
      required: ["worker"],
    },
  },
  {
    name: "nex_done", command: "done", description: "所有工人结算后结束协作并保存交付摘要（仅主会话可用）。",
    inputSchema: {
      type: "object",
      properties: { body: { type: "string", description: "交付摘要正文" } },
      required: ["body"],
    },
  },
  { name: "nex_task", command: "task", description: "读取分配给当前工人的规则、任务说明和补充消息。", inputSchema: { type: "object", properties: {} } },
  {
    name: "nex_ask", command: "ask", description: "向主会话提问并结束本轮等待答复（工人用）。",
    inputSchema: {
      type: "object",
      properties: { text: { type: "string" }, options: { type: "string" } },
      required: ["text"],
    },
  },
  {
    name: "nex_report", command: "report", description: "向主会话提交本次任务的最终汇报（工人用）。请提供精炼简报 brief。",
    inputSchema: {
      type: "object",
      properties: {
        outcome: { type: "string", enum: ["succeeded", "failed"] },
        brief: { type: "string", description: "面向用户展示的 1–3 句精炼简报（实现者说明实现了哪些功能/修复了哪些 bug；审查员说明发现了几个 P1/P2 问题）" },
        body: { type: "string", description: "汇报正文（直接传 UTF-8 字符串，供主会话决策使用）" },
        files: { type: "array", items: { type: "string" } },
        findings: {
          type: "array",
          items: {
            type: "object",
            properties: { severity: { type: "string", description: "推荐 P0/P1/P2/P3" }, file: { type: "string" }, line: { type: "integer" }, issue: { type: "string" } },
            required: ["file", "issue"],
          },
        },
      },
      required: ["outcome", "body"],
    },
  },
  {
    name: "nex_escalate", command: "escalate", description: "任务卡住时向主会话升级求助（工人用）。",
    inputSchema: {
      type: "object",
      properties: { body: { type: "string", description: "升级说明正文" } },
      required: ["body"],
    },
  },
  {
    name: "nex_note", command: "note", description: "记录进度备注，不叫醒主会话（工人用）。",
    inputSchema: {
      type: "object",
      properties: { text: { type: "string" } },
      required: ["text"],
    },
  },
  {
    name: "nex_secret_list", kind: "secret", command: "list", description: "列出已保存的密钥元数据（场景、字段、版本，不含明文）。",
    inputSchema: {
      type: "object",
      properties: { query: { type: "string" } },
    },
  },
  {
    name: "nex_secret_show", kind: "secret", command: "show", description: "查看指定密钥的字段定义与使用记录（不含明文）。",
    inputSchema: {
      type: "object",
      properties: { itemId: { type: "string" } },
      required: ["itemId"],
    },
  },
  {
    name: "nex_secret_request", kind: "secret", command: "request", description: "在 NexBot 中发起密钥填写卡（不通过对话要明文）。",
    inputSchema: {
      type: "object",
      properties: {
        scene: { type: "string" },
        fields: { type: "array", items: { type: "object" } },
        itemId: { type: "string" },
        expectedVersion: { type: "integer" },
        wait: { type: "boolean" },
      },
    },
  },
  {
    name: "nex_secret_reveal", kind: "secret", command: "reveal", description: "在 NexBot 中发起阅后即焚查看卡，由用户自行查看。",
    inputSchema: {
      type: "object",
      properties: { itemId: { type: "string" } },
      required: ["itemId"],
    },
  },
  {
    name: "nex_secret_rename", kind: "secret", command: "rename", description: "修改密钥条目的场景名。",
    inputSchema: {
      type: "object",
      properties: { itemId: { type: "string" }, scene: { type: "string" }, expectedVersion: { type: "integer" } },
      required: ["itemId", "scene", "expectedVersion"],
    },
  },
  {
    name: "nex_secret_delete", kind: "secret", command: "delete", description: "软删除密钥条目（需用户在 NexBot 中确认，30 天内可恢复）。",
    inputSchema: {
      type: "object",
      properties: { itemId: { type: "string" }, expectedVersion: { type: "integer" } },
      required: ["itemId", "expectedVersion"],
    },
  },
  {
    name: "nex_todo_list", kind: "todo", command: "list", description: "读取用户的 NexBot 待办列表（默认返回未完成待办，支持按状态、负责人、日期、关键词筛选）。",
    inputSchema: {
      type: "object",
      properties: {
        query: { type: "string", description: "按标题、详情、步骤或负责人关键词筛选" },
        status: { type: "string", enum: ["open", "all", "todo", "running", "review", "done"], description: "默认 open（未完成）" },
        owner: { type: "string", description: "me 或助手 ID/名称" },
        date: { type: "string", description: "YYYY-MM-DD、today、overdue 或 undated" },
        limit: { type: "integer", description: "最多返回条数，默认 50" },
      },
    },
  },
  {
    name: "nex_todo_show", kind: "todo", command: "show", description: "查看单条 NexBot 待办的完整详情、步骤、执行结果与操作记录。",
    inputSchema: {
      type: "object",
      properties: { todoId: { type: "string", description: "待办 ID" } },
      required: ["todoId"],
    },
  },
];

const TOOL_BY_NAME = new Map(TOOLS.map((t) => [t.name, t]));

function callPipe(pipe, payload, timeoutMs = TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    let settled = false;
    let sent = false;
    let buffer = "";
    const socket = net.connect(pipe);
    const timer = setTimeout(() => finish(new Error(sent ? "UNCERTAIN_TIMEOUT" : "CONNECT_TIMEOUT")), timeoutMs);
    const finish = (err, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      socket.destroy();
      if (err) reject(err);
      else resolve(value);
    };
    socket.setEncoding("utf8");
    socket.on("error", (err) => finish(err));
    socket.on("close", () => finish(new Error(sent ? "UNCERTAIN_CLOSED" : "CONNECT_CLOSED")));
    socket.on("connect", () => {
      sent = true;
      socket.write(JSON.stringify(payload) + "\\n");
    });
    socket.on("data", (chunk) => {
      buffer += chunk;
      if (buffer.length > REPLY_LIMIT) return finish(new Error("返回内容过大"));
      const end = buffer.indexOf("\\n");
      if (end < 0) return;
      try {
        finish(null, JSON.parse(buffer.slice(0, end)));
      } catch {
        finish(new Error("返回格式无效"));
      }
    });
  });
}

function callHttp(httpUrl, token, payload, route = "/team", timeoutMs = TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    let sent = false;
    const url = new URL(route, httpUrl);
    const body = JSON.stringify(payload);
    const req = http.request(
      {
        hostname: url.hostname,
        port: url.port,
        path: url.pathname,
        method: "POST",
        headers: {
          "Content-Type": "application/json; charset=utf-8",
          "Content-Length": Buffer.byteLength(body),
          Authorization: \`Bearer \${token}\`,
        },
        timeout: timeoutMs,
      },
      (res) => {
        const chunks = [];
        let size = 0;
        res.on("data", (chunk) => {
          size += chunk.length;
          if (size <= REPLY_LIMIT) chunks.push(chunk);
        });
        res.on("end", () => {
          try { resolve(JSON.parse(Buffer.concat(chunks).toString("utf8"))); }
          catch { reject(new Error("返回格式无效")); }
        });
      },
    );
    req.on("timeout", () => req.destroy(new Error(sent ? "UNCERTAIN_TIMEOUT" : "CONNECT_TIMEOUT")));
    req.on("error", reject);
    sent = true;
    req.end(body);
  });
}

async function invokeTool(tool, rawArgs) {
  const pipe = process.env.NEX_PIPE;
  const httpUrl = process.env.NEX_HTTP;
  const token = process.env.NEX_SESSION;
  if (!token || (!pipe && !httpUrl)) {
    return { ok: false, error: "只能在 NexBot 启动的会话里使用 nex 工具。" };
  }
  const args = { ...(rawArgs && typeof rawArgs === "object" ? rawArgs : {}) };
  if (args.file !== undefined) {
    return { ok: false, error: "MCP 工具不支持直接读取本地文件路径，请将正文内容通过 body 或 text 参数传入。" };
  }
  const kind = tool.kind === "secret" ? "secret" : tool.kind === "todo" ? "todo" : "team";
  const route = kind === "secret" ? "/secret" : kind === "todo" ? "/todo" : "/team";
  const timeoutMs = kind === "secret" && (tool.command === "delete" || (tool.command === "request" && args.wait === true)) ? 560_000 : TIMEOUT_MS;
  const payload = { v: 1, kind, token, command: tool.command, args };
  const sendOnce = async () => {
    if (pipe) {
      try {
        return await callPipe(pipe, payload, timeoutMs);
      } catch (error) {
        const code = error && typeof error === "object" ? error.code : undefined;
        const msg = error instanceof Error ? error.message : String(error);
        // Only fall back to loopback HTTP when connecting failed BEFORE sending, never after a mutating write.
        if (httpUrl && !msg.startsWith("UNCERTAIN_") && (code === "EPERM" || code === "EACCES" || code === "ENOENT")) {
          return await callHttp(httpUrl, token, payload, route, timeoutMs);
        }
        if (msg.startsWith("UNCERTAIN_")) {
          if (kind === "todo") return { ok: false, error: "读取待办超时或连接中断，请重试。" };
          return { ok: false, uncertain: true, error: "结果待确认，请调用 nex_status 或 nex_inbox 确认，不要盲目重试。" };
        }
        return { ok: false, error: msg };
      }
    }
    try {
      return await callHttp(httpUrl, token, payload, route, timeoutMs);
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error);
      if (msg.startsWith("UNCERTAIN_")) {
        if (kind === "todo") return { ok: false, error: "读取待办超时或连接中断，请重试。" };
        return { ok: false, uncertain: true, error: "结果待确认，请调用 nex_status 或 nex_inbox 确认，不要盲目重试。" };
      }
      return { ok: false, error: msg };
    }
  };
  for (let attempt = 0; ; attempt++) {
    const reply = await sendOnce();
    if (attempt >= 2 || (kind !== "secret" && kind !== "todo") || !(reply && reply.ok === false && reply.data && reply.data.retryable === true)) {
      return reply;
    }
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
}

let useContentLength = false;

function writeMessage(msg) {
  const json = JSON.stringify(msg);
  if (useContentLength) {
    const len = Buffer.byteLength(json, "utf8");
    process.stdout.write(\`Content-Length: \${len}\\r\\n\\r\\n\${json}\`);
  } else {
    process.stdout.write(json + "\\n");
  }
}

async function handleRequest(msg) {
  if (!msg || typeof msg !== "object") return;
  const { id, method, params } = msg;
  if (method === "notifications/initialized" || id === undefined) return;

  if (method === "initialize") {
    const protocolVersion = params && typeof params.protocolVersion === "string" ? params.protocolVersion : "2024-11-05";
    writeMessage({
      jsonrpc: "2.0",
      id,
      result: {
        protocolVersion,
        capabilities: { tools: {} },
        serverInfo: { name: "nex", version: "1.0.0" },
      },
    });
    return;
  }

  if (method === "tools/list") {
    writeMessage({
      jsonrpc: "2.0",
      id,
      result: {
        tools: TOOLS.map(({ name, description, inputSchema }) => ({ name, description, inputSchema })),
      },
    });
    return;
  }

  if (method === "tools/call") {
    const name = params && typeof params.name === "string" ? params.name : "";
    const tool = TOOL_BY_NAME.get(name);
    if (!tool) {
      writeMessage({ jsonrpc: "2.0", id, result: { isError: true, content: [{ type: "text", text: \`未知工具: \${name}\` }] } });
      return;
    }
    const reply = await invokeTool(tool, params?.arguments ?? {});
    const text = reply && reply.ok ? (reply.text || JSON.stringify(reply.data ?? {})) : (reply?.error || "命令失败");
    writeMessage({
      jsonrpc: "2.0",
      id,
      result: {
        ...(reply && reply.ok ? {} : { isError: true }),
        content: [{ type: "text", text }],
      },
    });
    // A wait=true answer reached Codex: Core can drop the session wakeup it kept for that card.
    const data = reply && reply.data;
    if (tool.kind === "secret" && tool.command === "request" && data && typeof data.requestId === "string" && (data.status === "provided" || data.status === "dismissed")) {
      void invokeTool({ kind: "secret", command: "ack" }, { requestId: data.requestId });
    }
    return;
  }

  writeMessage({ jsonrpc: "2.0", id, error: { code: -32601, message: \`Method not found: \${String(method)}\` } });
}

let rawBuf = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  rawBuf = Buffer.concat([rawBuf, Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)]);
  drain();
});

function drain() {
  for (;;) {
    // Strip leading CR/LF between frames
    while (rawBuf.length > 0 && (rawBuf[0] === 0x0a || rawBuf[0] === 0x0d)) {
      rawBuf = rawBuf.subarray(1);
    }
    if (rawBuf.length === 0) return;

    // Content-Length framed JSON-RPC
    if (rawBuf.subarray(0, 15).toString("ascii").toLowerCase().startsWith("content-length:")) {
      const sepIdx = rawBuf.indexOf("\\r\\n\\r\\n");
      if (sepIdx < 0) return;
      const header = rawBuf.subarray(0, sepIdx).toString("ascii");
      const match = /content-length:\\s*(\\d+)/i.exec(header);
      if (!match) {
        rawBuf = rawBuf.subarray(sepIdx + 4);
        continue;
      }
      const len = Number(match[1]);
      const start = sepIdx + 4;
      if (rawBuf.length < start + len) return;
      useContentLength = true;
      const payload = rawBuf.subarray(start, start + len).toString("utf8");
      rawBuf = rawBuf.subarray(start + len);
      try {
        void handleRequest(JSON.parse(payload));
      } catch {
        // ignore malformed frame
      }
      continue;
    }

    // Newline-delimited JSON-RPC (Codex stdio MCP default)
    const nl = rawBuf.indexOf(0x0a);
    if (nl < 0) return;
    const line = rawBuf.subarray(0, nl).toString("utf8").trim();
    rawBuf = rawBuf.subarray(nl + 1);
    if (!line) continue;
    try {
      void handleRequest(JSON.parse(line));
    } catch {
      // ignore malformed frame
    }
  }
}
`;
