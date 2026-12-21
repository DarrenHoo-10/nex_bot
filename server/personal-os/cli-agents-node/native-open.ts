import { randomUUID } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import path from "node:path";
import { posixWrapper, windowsCmdWrapper } from "./team-cli.ts";

const MARKER = "NexBot managed nex-open launcher";

function skill(windows: boolean): string {
  const command = windows ? '& "$HOME\\.nexbot\\bin\\nex.cmd"' : '"$HOME/.nexbot/bin/nex"';
  return `---
name: nex-open
description: 仅在原生终端/IDE 会话中，或用户明确要求在本机/其他电脑另开不关联的独立 Claude Code、Codex、Antigravity 或 ZCode 会话时使用（NexBot 托管会话内的协作与评审请用 nex start，不要用本技能）。
---
<!-- ${MARKER} -->

Important: If this session is running inside NexBot (the environment variable \`NEX_SESSION\` is set) and the user wants multi-agent collaboration, code review, discussion, or delegated work that reports back, do NOT use \`nex open\` — run \`nex guide\` and use \`nex start\` (or MCP tool \`nex_start\`) instead.

Only on an explicit user request to open a separate unlinked session (or a session on another computer), from this session's project directory, run${windows ? " in PowerShell" : ""}:

    ${command} devices
    ${command} open --list [--device <ID or unique name>]
    ${command} open <claude|codex|agy|zcode> [--device <ID or unique name> --cwd "target directory"] [--text "first message" | --file <UTF-8 file>] [--model <id>] [--effort <level>]

New sessions have full access even if the caller is read-only or in plan mode. Default: current computer and project. For another computer, first list devices, then choose an online target by ID or unique name. Use an absolute path or a quoted "~/Projects/app" on that target. Never guess a remote directory or silently switch devices. --file sends the contents of a local file. Omit the message for an empty session. Return the target, session key and queue status. Do not wait for a report or repeat an uncertain launch; check the NexAgent session list instead.
`;
}

function atomicWrite(file: string, text: string, mode: number): void {
  const tmp = `${file}.${randomUUID()}.tmp`;
  writeFileSync(tmp, text, { flag: "wx", mode });
  try {
    renameSync(tmp, file);
  } catch (error) {
    try { unlinkSync(tmp); } catch { /* best effort */ }
    throw error;
  }
}

/** Never follow a skill-folder link into a project, or replace a user-owned command. */
function install(home: string, parts: string[], text: string, executable = false): (() => void) | undefined {
  let dir = home;
  for (const part of parts.slice(0, -1)) {
    dir = path.join(dir, part);
    if (!existsSync(dir)) mkdirSync(dir, { mode: 0o700 });
    const stat = lstatSync(dir);
    if (!stat.isDirectory() || (process.getuid && (stat.uid !== process.getuid() || (stat.mode & 0o022)))) return;
  }
  const file = path.join(dir, parts.at(-1)!);
  if (existsSync(file)) {
    const stat = lstatSync(file);
    if (!stat.isFile() || stat.size > 16_384) return;
    const previous = readFileSync(file, "utf8");
    if (previous !== text) {
      const owned = executable
        ? previous.split(/\r?\n/, 2)[1]?.endsWith(MARKER)
        : previous.includes(`<!-- ${MARKER} -->`);
      if (!owned) return;
      atomicWrite(file, text, executable ? 0o700 : 0o600);
    }
  } else {
    writeFileSync(file, text, { flag: "wx", mode: executable ? 0o700 : 0o600 });
  }
  const installed = lstatSync(file);
  return () => {
    try {
      const current = lstatSync(file);
      if (current.dev === installed.dev && current.ino === installed.ino && current.size === installed.size && readFileSync(file, "utf8") === text) unlinkSync(file);
    } catch { /* already removed or no longer accessible */ }
  };
}

export function publishNativeOpen(options: {
  home: string;
  binDir: string;
  node: string;
  platform: NodeJS.Platform;
  pipe: string;
  httpUrl: string | null;
  token: string;
}): () => void {
  const { home, binDir, node, platform, pipe, httpUrl, token } = options;
  const script = path.join(binDir, "nex.mjs");
  const windows = platform === "win32";
  const wrapper = windows
    ? windowsCmdWrapper(node, script).replace("@echo off", `@echo off\r\nrem ${MARKER}`)
    : posixWrapper(node, script).replace("#!/usr/bin/env sh", `#!/usr/bin/env sh\n# ${MARKER}`);
  const removeWrapper = install(home, [".nexbot", "bin", windows ? "nex.cmd" : "nex"], wrapper, true);
  if (!removeWrapper) throw new Error("NexAgent launcher path unavailable");
  const endpoint = path.join(binDir, "open.json");
  const credentials = JSON.stringify({ pipe, httpUrl, token });
  try {
    atomicWrite(endpoint, credentials, 0o600);
  } catch (error) {
    removeWrapper();
    throw error;
  }
  const cleanup = [removeWrapper];
  const roots = [[".agents"], [".claude"], [".gemini", "config"], [".zcode", "cli"]];
  const content = skill(windows);
  for (const root of roots) {
    if (root[0] !== ".agents" && !existsSync(path.join(home, root[0]))) continue;
    try {
      const remove = install(home, [...root, "skills", "nex-open", "SKILL.md"], content);
      if (remove) cleanup.push(remove);
    } catch { /* The absolute CLI path still works when a harness profile is read-only. */ }
  }
  return () => {
    try {
      if (readFileSync(endpoint, "utf8") !== credentials) return;
      unlinkSync(endpoint);
    } catch { /* The hook server revokes the capability independently of disk cleanup. */ }
    for (const remove of cleanup) remove();
  };
}
