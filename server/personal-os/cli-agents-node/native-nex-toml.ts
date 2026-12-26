// Safe, fail-closed Codex `<CODEX_HOME>/config.toml` updater for `[mcp_servers.nexbot_native]`.
// Uses `smol-toml` for full TOML v1.0.0 grammar/conflict validation and verifies managed
// ownership with a SHA-256 content digest in the begin marker so user TOML is never
// re-serialized and any user edit (including command/args changes) is preserved.
import { createHash } from "node:crypto";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";
import { parse, type TomlTable } from "smol-toml";
import {
  MAX_CONFIG_FILE_BYTES,
  adoptRestorationSnapshot,
  atomicModifyConfigFile,
  claimInstallationLease,
  clearRestorationSnapshot,
  getRestorationSnapshot,
  hasForbiddenPathChars,
  isActiveLease,
  isSafeExistingDir,
  isStrictAbsolutePath,
  isTrustedUserConfigDir,
  readSafeExistingFile,
  recordRestorationSnapshot,
  releaseInstallationLease,
} from "./native-nex-fs.ts";

export const NATIVE_MCP_SERVER = "nexbot_native";
export const NATIVE_MCP_BEGIN_PREFIX = `# BEGIN NexBot managed native-nex mcp_servers.${NATIVE_MCP_SERVER} sha256:`;
export const NATIVE_MCP_END = `# END NexBot managed native-nex mcp_servers.${NATIVE_MCP_SERVER}`;

const MARKER_BEGIN_LOOSE_PREFIX = "# BEGIN NexBot managed native-nex";
const MARKER_END_LOOSE_PREFIX = "# END NexBot managed native-nex";
const BEGIN_MARKER_RE = /^# BEGIN NexBot managed native-nex mcp_servers\.nexbot_native sha256:([0-9a-f]{64})$/;

function hasLoneSurrogate(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = value.charCodeAt(i + 1);
      if (!(next >= 0xdc00 && next <= 0xdfff)) return true;
      i += 1;
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      return true;
    }
  }
  return false;
}

/** Encodes a TOML v1.0.0 basic string literal, rejecting NUL and lone surrogates. */
export function tomlBasicString(value: string): string {
  if (value.includes("\0") || hasLoneSurrogate(value)) {
    throw new Error("Invalid TOML string value");
  }
  return JSON.stringify(value).replace(/\u007f/g, "\\u007f");
}

function canonicalBodyText(node: string, mcpScript: string): string {
  return [
    `[mcp_servers.${NATIVE_MCP_SERVER}]`,
    `command = ${tomlBasicString(node)}`,
    `args = [${tomlBasicString(mcpScript)}, "--native-codex"]`,
    `env = { ELECTRON_RUN_AS_NODE = "1" }`,
  ].join("\n");
}

function sha256Hex(text: string): string {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

export function renderCodexNativeMcpBlock(options: {
  node: string;
  mcpScript: string;
  eol?: "\n" | "\r\n";
}): string {
  const eol = options.eol ?? "\n";
  const body = canonicalBodyText(options.node, options.mcpScript);
  const digest = sha256Hex(body);
  return [`${NATIVE_MCP_BEGIN_PREFIX}${digest}`, body.replace(/\n/g, eol), NATIVE_MCP_END].join(eol);
}

function parseTomlStrict(source: string): TomlTable | null {
  if (source.includes("\0")) return null;
  try {
    return parse(source, { integersAsBigInt: "asNeeded" });
  } catch {
    return null;
  }
}

function isTomlRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value) && !(value instanceof Date);
}

function hasExactManagedMcpEntry(
  doc: TomlTable,
  expected: { node: string; mcpScript: string },
): boolean {
  const servers = doc.mcp_servers;
  if (!isTomlRecord(servers) || !Object.hasOwn(servers, NATIVE_MCP_SERVER)) return false;
  const entry = servers[NATIVE_MCP_SERVER];
  if (!isTomlRecord(entry)) return false;
  const keys = Object.keys(entry);
  if (keys.length !== 3) return false;
  if (entry.command !== expected.node) return false;
  if (
    !Array.isArray(entry.args) ||
    entry.args.length !== 2 ||
    entry.args[0] !== expected.mcpScript ||
    entry.args[1] !== "--native-codex"
  ) {
    return false;
  }
  if (!isTomlRecord(entry.env)) return false;
  const envKeys = Object.keys(entry.env);
  return envKeys.length === 1 && envKeys[0] === "ELECTRON_RUN_AS_NODE" && entry.env.ELECTRON_RUN_AS_NODE === "1";
}

/** Verifies that `withDoc` differs from `withoutDoc` ONLY by having `mcp_servers.nexbot_native`
 * (preserving `smol-toml`'s null-prototype table shape for `isDeepStrictEqual`). */
function equalIgnoringNativeMcp(withoutDoc: TomlTable, withDoc: TomlTable): boolean {
  const withServers = withDoc.mcp_servers;
  if (!isTomlRecord(withServers) || !Object.hasOwn(withServers, NATIVE_MCP_SERVER)) return false;

  const remainingServers: Record<string, unknown> = Object.create(null);
  for (const key of Object.keys(withServers)) {
    if (key !== NATIVE_MCP_SERVER) remainingServers[key] = withServers[key];
  }
  const cloned: Record<string, unknown> = Object.create(null);
  for (const key of Object.keys(withDoc)) {
    if (key !== "mcp_servers") cloned[key] = withDoc[key];
  }
  if (Object.keys(remainingServers).length > 0 || Object.hasOwn(withoutDoc, "mcp_servers")) {
    cloned.mcp_servers = remainingServers;
  }
  return isDeepStrictEqual(withoutDoc, cloned);
}

interface LineSpan {
  start: number;
  end: number;
  lineEnd: number;
  text: string;
}

function scanLines(source: string): LineSpan[] {
  const lines: LineSpan[] = [];
  const startOffset = source.startsWith("\uFEFF") ? 1 : 0;
  let pos = startOffset;
  while (pos < source.length) {
    const nl = source.indexOf("\n", pos);
    if (nl < 0) {
      const end = source.endsWith("\r") ? source.length - 1 : source.length;
      lines.push({ start: pos, end, lineEnd: source.length, text: source.slice(pos, end) });
      break;
    }
    const end = nl > pos && source[nl - 1] === "\r" ? nl - 1 : nl;
    lines.push({ start: pos, end, lineEnd: nl + 1, text: source.slice(pos, end) });
    pos = nl + 1;
  }
  return lines;
}

/** Checks whether a line is a real top-level TOML comment (removing it leaves the parsed document unchanged)
 * rather than text inside a multi-line string literal. */
function isTopLevelCommentLine(source: string, parsed: TomlTable, line: LineSpan): boolean {
  const withoutLine = `${source.slice(0, line.start)}${source.slice(line.lineEnd)}`;
  const reparsed = parseTomlStrict(withoutLine);
  return reparsed !== null && isDeepStrictEqual(parsed, reparsed);
}

/** Surgically removes `[blockStart, blockEnd]` while preserving surrounding user content
 * and trailing newline style without swallowing unrelated lines. */
function spliceOutBlock(source: string, blockStart: number, blockEnd: number): string {
  const bom = source.startsWith("\uFEFF") ? "\uFEFF" : "";
  const contentStart = bom ? 1 : 0;
  let before = source.slice(contentStart, blockStart);
  let after = source.slice(blockEnd);

  // Consume the single line break that belonged to `# END`.
  if (after.startsWith("\r\n")) after = after.slice(2);
  else if (after.startsWith("\n")) after = after.slice(1);

  // Remove ONLY the blank separator line we inserted before `# BEGIN` (at most one blank line),
  // leaving the preceding content's own trailing newline intact.
  if (before.endsWith("\r\n\r\n")) before = before.slice(0, -2);
  else if (before.endsWith("\n\n")) before = before.slice(0, -1);

  if (!before && !after) return "";
  if (!before) return `${bom}${after.replace(/^(?:\r?\n)/, "")}`;
  return `${bom}${before}${after}`;
}

function appendBlock(source: string, block: string, eol: "\n" | "\r\n"): string {
  const bom = source.startsWith("\uFEFF") ? "\uFEFF" : "";
  const body = bom ? source.slice(1) : source;
  if (!body) return `${bom}${block}${eol}`;
  if (body.endsWith("\r\n\r\n") || body.endsWith("\n\n")) return `${bom}${body}${block}${eol}`;
  if (body.endsWith("\r\n") || body.endsWith("\n")) return `${bom}${body}${eol}${block}${eol}`;
  return `${bom}${body}${eol}${eol}${block}${eol}`;
}

export type CodexTomlInspection =
  | { status: "unparseable"; reason: string }
  | { status: "conflict"; reason: string }
  | { status: "user_modified_managed"; reason: string }
  | { status: "absent"; eol: "\n" | "\r\n"; parsed: TomlTable }
  | {
      status: "managed";
      eol: "\n" | "\r\n";
      parsed: TomlTable;
      blockStart: number;
      blockEnd: number;
      blockText: string;
      command: string;
      mcpScript: string;
    };

/** Structurally inspects a Codex `config.toml` using `smol-toml` plus our SHA-256 managed block digest. */
export function inspectCodexToml(source: string): CodexTomlInspection {
  const parsed = parseTomlStrict(source);
  if (!parsed) return { status: "unparseable", reason: "invalid_toml" };

  const eol: "\n" | "\r\n" = /\r\n/.test(source) ? "\r\n" : "\n";
  const lines = scanLines(source);

  const begins: LineSpan[] = [];
  const ends: LineSpan[] = [];
  for (const line of lines) {
    const trimmed = line.text.trimStart();
    if (trimmed.startsWith(MARKER_BEGIN_LOOSE_PREFIX) && isTopLevelCommentLine(source, parsed, line)) {
      begins.push(line);
    } else if (trimmed.startsWith(MARKER_END_LOOSE_PREFIX) && isTopLevelCommentLine(source, parsed, line)) {
      ends.push(line);
    }
  }

  if (begins.length === 0 && ends.length === 0) {
    if (Object.hasOwn(parsed, "mcp_servers")) {
      const servers = parsed.mcp_servers;
      if (!isTomlRecord(servers)) return { status: "conflict", reason: "mcp_servers_not_table" };
      if (Object.hasOwn(servers, NATIVE_MCP_SERVER)) {
        return { status: "conflict", reason: `existing_mcp_servers.${NATIVE_MCP_SERVER}` };
      }
    }
    return { status: "absent", eol, parsed };
  }

  if (begins.length !== 1 || ends.length !== 1 || begins[0]!.end > ends[0]!.start) {
    return { status: "unparseable", reason: "malformed_markers" };
  }

  const begin = begins[0]!;
  const end = ends[0]!;
  const beginMatch = BEGIN_MARKER_RE.exec(begin.text);
  if (!beginMatch || end.text !== NATIVE_MCP_END) {
    return { status: "user_modified_managed", reason: "modified_marker_line" };
  }

  const expectedDigest = beginMatch[1]!;
  const blockText = source.slice(begin.start, end.end);
  const bodyRaw = source.slice(begin.lineEnd, end.start).replace(/\r?\n$/, "");
  const normalizedBody = bodyRaw.replace(/\r\n/g, "\n");
  if (sha256Hex(normalizedBody) !== expectedDigest) {
    return { status: "user_modified_managed", reason: "digest_mismatch" };
  }

  const bodyParsed = parseTomlStrict(normalizedBody);
  if (!bodyParsed || !isTomlRecord(bodyParsed.mcp_servers)) {
    return { status: "user_modified_managed", reason: "invalid_managed_body" };
  }
  const entry = bodyParsed.mcp_servers[NATIVE_MCP_SERVER];
  if (
    !isTomlRecord(entry) ||
    typeof entry.command !== "string" ||
    !entry.command ||
    !Array.isArray(entry.args) ||
    entry.args.length !== 2 ||
    typeof entry.args[0] !== "string" ||
    entry.args[1] !== "--native-codex"
  ) {
    return { status: "user_modified_managed", reason: "unexpected_managed_fields" };
  }
  const command = entry.command;
  const mcpScript = entry.args[0];
  const isAbsScript = path.win32.isAbsolute(mcpScript) || path.posix.isAbsolute(mcpScript);
  const scriptBase = path.win32.basename(mcpScript);
  if (!isAbsScript || (scriptBase !== "nex-mcp.mjs" && path.posix.basename(mcpScript) !== "nex-mcp.mjs")) {
    return { status: "user_modified_managed", reason: "unexpected_mcp_script" };
  }
  if (normalizedBody !== canonicalBodyText(command, mcpScript)) {
    return { status: "user_modified_managed", reason: "non_canonical_body" };
  }

  // Confirm full document still has the exact unmodified table (catches keys appended right after `# END`)
  // and removing our block cleanly removes ONLY `mcp_servers.nexbot_native`.
  if (!hasExactManagedMcpEntry(parsed, { node: command, mcpScript })) {
    return { status: "user_modified_managed", reason: "extended_or_overridden_table" };
  }
  const withoutBlock = spliceOutBlock(source, begin.start, end.end);
  const reparsedWithout = parseTomlStrict(withoutBlock);
  if (!reparsedWithout || !equalIgnoringNativeMcp(reparsedWithout, parsed)) {
    return { status: "user_modified_managed", reason: "non_isolated_managed_block" };
  }

  return {
    status: "managed",
    eol,
    parsed,
    blockStart: begin.start,
    blockEnd: end.end,
    blockText,
    command,
    mcpScript,
  };
}

/** Returns true ONLY when `home` is an existing, real, non-symlink Codex config directory
 * whose `config.toml` is a safe regular file confirmed to hold our intact NexBot-managed
 * `[mcp_servers.nexbot_native]` table (digest-verified, no conflicts or user edits). */
export function hasManagedNativeMcp(home: string): boolean {
  if (!isStrictAbsolutePath(home)) return false;
  if (!isSafeExistingDir(home)) return false;
  const file = path.join(path.resolve(home), "config.toml");
  const read = readSafeExistingFile(file, MAX_CONFIG_FILE_BYTES);
  if (read.status !== "ok") return false;
  return inspectCodexToml(read.content).status === "managed";
}

/** Safely installs or updates `[mcp_servers.nexbot_native]` in `<codexHome>/config.toml`.
 * Validates every candidate document with `smol-toml` before writing and preserves exact
 * original bytes on cleanup when no concurrent edits occurred. */
export function installCodexNativeMcp(options: {
  codexHome: string;
  home: string;
  node: string;
  mcpScript: string;
  platform: NodeJS.Platform;
}): (() => void) | undefined {
  const { codexHome, home, node, mcpScript, platform } = options;
  if (hasForbiddenPathChars(node) || hasForbiddenPathChars(mcpScript)) return;
  if (!isTrustedUserConfigDir(codexHome, home)) return;

  const file = path.join(path.resolve(codexHome), "config.toml");

  const result = atomicModifyConfigFile<{
    installed: boolean;
    block: string;
    beforeWriteContent: string;
    cleanBaseline: string | null;
    writtenContent: string;
    wrote: boolean;
  }>(
    file,
    { maxBytes: MAX_CONFIG_FILE_BYTES, defaultMode: 0o600 },
    ({ exists, content }) => {
      const skip = {
        action: "noop" as const,
        meta: { installed: false, block: "", beforeWriteContent: "", cleanBaseline: null, writtenContent: "", wrote: false },
      };
      const inspection = inspectCodexToml(content);
      if (inspection.status === "absent") {
        const eol = exists ? inspection.eol : "\n";
        const block = renderCodexNativeMcpBlock({ node, mcpScript, eol });
        const candidate = appendBlock(content, block, eol);
        const candidateParsed = parseTomlStrict(candidate);
        if (
          !candidateParsed ||
          !hasExactManagedMcpEntry(candidateParsed, { node, mcpScript }) ||
          !equalIgnoringNativeMcp(inspection.parsed, candidateParsed)
        ) {
          return skip;
        }
        return {
          action: "write",
          content: candidate,
          meta: { installed: true, block, beforeWriteContent: content, cleanBaseline: content, writtenContent: candidate, wrote: true },
        };
      }
      if (inspection.status === "managed") {
        const block = renderCodexNativeMcpBlock({ node, mcpScript, eol: inspection.eol });
        if (inspection.blockText === block) {
          return {
            action: "noop",
            meta: { installed: true, block, beforeWriteContent: content, cleanBaseline: null, writtenContent: content, wrote: false },
          };
        }
        const withoutOldText = spliceOutBlock(content, inspection.blockStart, inspection.blockEnd);
        const withoutOld = parseTomlStrict(withoutOldText);
        const candidate = `${content.slice(0, inspection.blockStart)}${block}${content.slice(inspection.blockEnd)}`;
        const candidateParsed = parseTomlStrict(candidate);
        if (
          !candidateParsed ||
          !withoutOld ||
          !hasExactManagedMcpEntry(candidateParsed, { node, mcpScript }) ||
          !equalIgnoringNativeMcp(withoutOld, candidateParsed)
        ) {
          return skip;
        }
        // Baseline strips the previous stale managed block so logout never resurrects an old NexBot entry.
        return {
          action: "write",
          content: candidate,
          meta: { installed: true, block, beforeWriteContent: content, cleanBaseline: withoutOldText, writtenContent: candidate, wrote: true },
        };
      }
      return skip;
    },
  );

  if (!result.ok || !result.meta.installed) return;

  const installedBlock = result.meta.block;
  const leaseKey = `toml:${file}`;
  const lease = claimInstallationLease(leaseKey, platform);

  if (result.meta.wrote) {
    recordRestorationSnapshot(
      file,
      {
        owner: lease,
        existedBefore: result.existedBefore,
        beforeWriteContent: result.meta.beforeWriteContent,
        cleanBaseline: result.meta.cleanBaseline,
        writtenContent: result.meta.writtenContent,
      },
      platform,
    );
  } else {
    adoptRestorationSnapshot(file, lease, result.meta.writtenContent, platform);
  }

  let cleaned = false;

  return () => {
    if (cleaned) return;
    cleaned = true;
    if (!isActiveLease(leaseKey, lease, platform)) return;
    releaseInstallationLease(leaseKey, lease, platform);
    try {
      if (!isTrustedUserConfigDir(codexHome, home)) return;
      const snapshot = getRestorationSnapshot(file, platform);
      const ownedSnapshot = snapshot?.owner === lease ? snapshot : undefined;
      atomicModifyConfigFile<null>(
        file,
        { maxBytes: MAX_CONFIG_FILE_BYTES, defaultMode: 0o600 },
        ({ exists, content }) => {
          if (!exists) return { action: "noop", meta: null };
          if (ownedSnapshot && content === ownedSnapshot.writtenContent) {
            if (!ownedSnapshot.existedBefore) return { action: "unlink", meta: null };
            return { action: "write", content: ownedSnapshot.originalContent, meta: null };
          }
          const inspection = inspectCodexToml(content);
          if (inspection.status !== "managed" || inspection.blockText !== installedBlock) {
            return { action: "noop", meta: null };
          }
          const next = spliceOutBlock(content, inspection.blockStart, inspection.blockEnd);
          if (!next && ownedSnapshot && !ownedSnapshot.existedBefore) {
            return { action: "unlink", meta: null };
          }
          const reparsed = parseTomlStrict(next);
          if (!reparsed || !equalIgnoringNativeMcp(reparsed, inspection.parsed)) {
            return { action: "noop", meta: null };
          }
          return { action: "write", content: next, meta: null };
        },
      );
    } catch {
      // Best-effort cleanup; never throw on disconnect/logout.
    } finally {
      clearRestorationSnapshot(file, lease, platform);
    }
  };
}
