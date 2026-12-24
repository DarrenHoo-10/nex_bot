// Finds the shell aliases and functions that start Claude Code or Codex with their own endpoint and key, such as
//   alias cc="ANTHROPIC_BASE_URL=https://api.example.com ANTHROPIC_AUTH_TOKEN=sk-… claude"
// The user's shell prints its definitions and this module reads them. None of them is run.
import { spawn } from "node:child_process";
import { createHmac, randomBytes } from "node:crypto";
import { closeSync, constants as fsConstants, fstatSync, openSync, readSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { CLI_ACCOUNT_LIMITS, cliApiBaseUrl } from "../../../shared/cli-accounts.ts";
import { isCliModel } from "../../../shared/cli-agents.ts";
import { CLAUDE_STRIP_ENV_VARS } from "./account-env.ts";

export interface ShellLaunch {
  id: string;
  name: string;
  engine: "claude" | "codex";
  baseUrl: string;
  key: string;
  /** The key was given as `ANTHROPIC_API_KEY`, which Claude Code sends as `x-api-key`. */
  header: boolean;
  model?: string;
  /** `CLAUDE_CONFIG_DIR` or `CODEX_HOME` */
  configDir?: string;
  /** Other Claude Code settings beside the key. */
  env: Record<string, string>;
}

export interface ShellDump {
  aliases: string;
  functions: string;
  env: Record<string, string>;
}

const DUMP_TIMEOUT_MS = 12_000;
const DUMP_LIMIT = 16 * 1024 * 1024;
const SETTINGS_MAX_BYTES = 1024 * 1024;
const MAX_DEPTH = 6;
const PROCESS_KEY = randomBytes(32);
const OFFICIAL = { claude: "https://api.anthropic.com", codex: "https://api.openai.com/v1" } as const;

/** Settings worth keeping from an alias. The endpoint, key and model have their own fields. */
const KEPT_ENV = /^(?:ANTHROPIC_|CLAUDE_|MCP_|BASH_|ENABLE_|DISABLE_|MAX_)[A-Z0-9_]+$|^API_TIMEOUT_MS$/;
const DROPPED_ENV = new Set<string>([
  ...CLAUDE_STRIP_ENV_VARS,
  "ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY", "ANTHROPIC_MODEL",
  "CLAUDE_CONFIG_DIR", "CLAUDE_CODE_OAUTH_TOKEN",
  // `BASH_ENV` runs an arbitrary script in every non-interactive bash subshell.
  "BASH_ENV",
  // NexBot reads the terminal's normal screen to know when Claude Code is waiting.
  "CLAUDE_CODE_NO_FLICKER",
]);

// ---------------------------------------------------------------------------
// Shell text

/** `null` stands for something only the shell can work out, such as `$(…)`. */
type Part = string | { name: string } | null;
interface Word { parts: Part[]; quoted: boolean }

/** Splits shell text into commands. Quotes, escapes, comments and `$NAME` are understood; nothing is run. */
export function shellCommands(text: string): Word[][] {
  const commands: Word[][] = [];
  let words: Word[] = [];
  let word: Word | null = null;
  const add = (part: Part) => {
    word ??= { parts: [], quoted: false };
    const last = word.parts.length - 1;
    if (typeof part === "string" && typeof word.parts[last] === "string") word.parts[last] += part;
    else word.parts.push(part);
  };
  const quote = () => { word ??= { parts: [], quoted: false }; word.quoted = true; };
  const endWord = () => { if (word) words.push(word); word = null; };
  const endCommand = () => { endWord(); if (words.length) commands.push(words); words = []; };
  /** The index after the bracket that closes the one at `at`. */
  const closing = (at: number, open: string, close: string) => {
    let depth = 0;
    for (let i = at; i < text.length; i++) {
      if (text[i] === "\\") i++;
      else if (text[i] === open) depth++;
      else if (text[i] === close && --depth === 0) return i + 1;
    }
    return text.length;
  };
  /** Reads what follows a `$` at `at` and returns the index after it. */
  const dollar = (at: number): number => {
    const plain = /^[A-Za-z_]\w*/.exec(text.slice(at + 1, at + 129));
    if (plain) { add({ name: plain[0] }); return at + 1 + plain[0].length; }
    if (text[at + 1] === "{") {
      const end = closing(at + 1, "{", "}");
      const name = /^[A-Za-z_]\w*$/.exec(text.slice(at + 2, end - 1));
      add(name ? { name: name[0] } : null);
      return end;
    }
    if (text[at + 1] === "(") { add(null); return closing(at + 1, "(", ")"); }
    if (/[@*#?$!0-9-]/.test(text[at + 1] ?? "")) { add(null); return at + 2; }
    add("$");
    return at + 1;
  };

  for (let i = 0; i < text.length;) {
    const c = text[i];
    if (c === "\\") {
      if (text[i + 1] !== "\n") add(text[i + 1] ?? "");
      i += 2;
    } else if (c === "'" || (c === "$" && text[i + 1] === "'")) {
      quote();
      const ansi = c === "$";
      i += ansi ? 2 : 1;
      while (i < text.length && text[i] !== "'") {
        if (ansi && text[i] === "\\") { add(({ n: "\n", t: "\t" } as Record<string, string>)[text[i + 1]] ?? text[i + 1] ?? ""); i += 2; }
        else add(text[i++]);
      }
      i++;
    } else if (c === '"') {
      quote();
      i++;
      while (i < text.length && text[i] !== '"') {
        if (text[i] === "\\" && /["\\$`\n]/.test(text[i + 1] ?? "")) { if (text[i + 1] !== "\n") add(text[i + 1]); i += 2; }
        else if (text[i] === "$") i = dollar(i);
        else if (text[i] === "`") { add(null); i = text.indexOf("`", i + 1) + 1 || text.length; }
        else add(text[i++]);
      }
      i++;
    } else if (c === "$") i = dollar(i);
    else if (c === "`") { add(null); i = text.indexOf("`", i + 1) + 1 || text.length; }
    else if (c === "#" && !word) { while (i < text.length && text[i] !== "\n") i++; }
    else if (c === "\n" || c === ";" || c === "|" || c === "&" || c === "(" || c === ")") { endCommand(); i++; }
    else if (/\s/.test(c)) { endWord(); i++; }
    else { add(c); i++; }
  }
  endCommand();
  return commands;
}

// ---------------------------------------------------------------------------
// Definitions

type Vars = Map<string, string | null>;

const expand = (word: Word, vars: Vars): string | null => {
  let out = "";
  for (const part of word.parts) {
    const value = typeof part === "string" ? part : part === null ? null : vars.get(part.name) ?? null;
    if (value === null) return null;
    out += value;
  }
  return out;
};

/** `NAME=value`, or null when the word is not an assignment. */
const assignment = (word: Word, vars: Vars): [string, string | null] | null => {
  const head = word.parts[0];
  const match = typeof head === "string" ? /^([A-Za-z_]\w*)=/.exec(head) : null;
  if (!match) return null;
  return [match[1], expand({ ...word, parts: [head!.toString().slice(match[0].length), ...word.parts.slice(1)] }, vars)];
};

interface Start { engine: "claude" | "codex"; env: Vars; args: (string | null)[] }

/** Follows one alias or function body to the first CLI it starts. */
function findStart(commands: Word[][], aliases: Map<string, string>, vars: Vars, exported: Vars, depth = 0): Start | null {
  if (depth > MAX_DEPTH) return null;
  for (const command of commands) {
    const env: Vars = new Map(exported);
    let i = 0;
    let own = false;
    for (; i < command.length; i++) {
      const pair = assignment(command[i], vars);
      if (pair) { env.set(...pair); own = true; continue; }
      const text = expand(command[i], vars);
      if (text === "env") {
        while (expand(command[i + 1] ?? { parts: [null], quoted: false }, vars) === "-u") {
          const target = command[i + 2];
          if (!target) break;
          env.delete(expand(target, vars) ?? "");
          i += 2;
        }
      } else if (!["command", "exec", "nohup", "noglob", "builtin", "time", "{", "then", "do", "else"].includes(text ?? "")) break;
    }
    if (i >= command.length) {
      // A line of assignments sets variables that later words can use.
      if (own) for (const word of command) {
        const pair = assignment(word, vars);
        if (!pair) continue;
        vars.set(...pair);
        if (exported.has(pair[0])) exported.set(...pair);
      }
      continue;
    }
    const head = expand(command[i], vars);
    const rest = command.slice(i + 1);
    if (head === null) continue;
    if (["export", "typeset", "declare", "local", "readonly"].includes(head)) {
      const exports = head === "export" || rest.some((word) => /^-\w*x/.test(expand(word, vars) ?? ""));
      for (const word of rest) {
        const pair = assignment(word, vars);
        const name = pair?.[0] ?? expand(word, vars) ?? "";
        if (pair) vars.set(...pair);
        if (exports && vars.has(name)) exported.set(name, vars.get(name) ?? null);
      }
      continue;
    }
    if (head === "unset") {
      for (const word of rest) { const name = expand(word, vars) ?? ""; vars.delete(name); exported.delete(name); }
      continue;
    }
    const base = path.posix.basename(head);
    const alias = command[i].quoted ? undefined : aliases.get(head);
    // An alias may wrap the command it is named after: `alias claude="… claude"`.
    if (alias !== undefined && !(depth > 0 && base === head && (head === "claude" || head === "codex"))) {
      const inner = shellCommands(alias);
      if (inner.length) inner[inner.length - 1].push(...rest);
      const found = findStart(inner, aliases, new Map([...vars, ...env]), env, depth + 1);
      if (found) return found;
      continue;
    }
    if (base === "claude" || base === "codex") return { engine: base, env, args: rest.map((word) => expand(word, vars)) };
  }
  return null;
}

/** The value of `--name value`, `--name=value` or `-n value`; the last one counts. */
function option(args: readonly (string | null)[], names: readonly string[]): string[] {
  const out: string[] = [];
  args.forEach((arg, i) => {
    if (arg === null) return;
    if (names.includes(arg)) { const value = args[i + 1]; if (value) out.push(value); }
    else {
      const long = names.find((name) => name.startsWith("--") && arg.startsWith(`${name}=`));
      if (long) out.push(arg.slice(long.length + 1));
    }
  });
  return out;
}

function readBoundedRegularFile(file: string, maxBytes: number): string | null {
  const flags = fsConstants.O_RDONLY | (fsConstants.O_NONBLOCK ?? 0);
  const fd = openSync(file, flags);
  try {
    const st = fstatSync(fd);
    if (!st.isFile() || st.size > maxBytes) return null;
    const chunks: Buffer[] = [];
    let total = 0;
    const buf = Buffer.allocUnsafe(Math.min(Math.max(st.size, 4096), 64 * 1024));
    while (true) {
      const n = readSync(fd, buf, 0, buf.length, null);
      if (n === 0) break;
      total += n;
      if (total > maxBytes) return null;
      chunks.push(Buffer.from(buf.subarray(0, n)));
    }
    return Buffer.concat(chunks, total).toString("utf8");
  } finally {
    closeSync(fd);
  }
}

function settingsEnv(value: string | undefined, homedir: string): Record<string, string> {
  if (!value) return {};
  try {
    let text: string;
    if (value.trimStart().startsWith("{")) {
      if (Buffer.byteLength(value, "utf8") > SETTINGS_MAX_BYTES) return {};
      text = value;
    } else {
      const file = value.replace(/^~(?=\/)/, homedir);
      if (!path.isAbsolute(file)) return {};
      const loaded = readBoundedRegularFile(file, SETTINGS_MAX_BYTES);
      if (loaded === null) return {};
      text = loaded;
    }
    const parsed = JSON.parse(text) as { env?: unknown };
    const env = parsed && typeof parsed === "object" ? parsed.env : undefined;
    if (!env || typeof env !== "object" || Array.isArray(env)) return {};
    return Object.fromEntries(Object.entries(env).filter((entry): entry is [string, string] => typeof entry[1] === "string"));
  } catch {
    return {};
  }
}

function safeConfigDir(raw: string | undefined, homedir: string): string | undefined {
  const trimmed = raw?.trim();
  // oxlint-disable-next-line eslint/no-control-regex
  if (!trimmed || /[\0-\x1f\x7f]/.test(trimmed) || /^[\\/]{2}/.test(trimmed)) return undefined;
  const expanded = trimmed === "~" ? homedir : trimmed.replace(/^~(?=\/)/, homedir);
  if (!path.isAbsolute(expanded) || /^[\\/]{2}/.test(expanded) || expanded.length > CLI_ACCOUNT_LIMITS.dir) return undefined;
  return expanded;
}

function launchOf(name: string, start: Start, homedir: string): ShellLaunch | null {
  const env: Record<string, string> = {};
  for (const [key, value] of start.env) if (value) env[key] = value;
  let baseUrl: string | undefined;
  let key: string | undefined;
  let header = false;
  let model = option(start.args, start.engine === "claude" ? ["--model"] : ["--model", "-m"]).at(-1);
  if (start.engine === "claude") {
    Object.assign(env, settingsEnv(option(start.args, ["--settings"]).at(-1), homedir));
    baseUrl = env.ANTHROPIC_BASE_URL;
    key = env.ANTHROPIC_AUTH_TOKEN || env.ANTHROPIC_API_KEY;
    header = !env.ANTHROPIC_AUTH_TOKEN;
    model ??= env.ANTHROPIC_MODEL;
  } else {
    const config = new Map(option(start.args, ["-c", "--config"]).map((entry): [string, string] => {
      const at = entry.indexOf("=");
      return [entry.slice(0, at).trim(), entry.slice(at + 1).trim().replace(/^(["'])(.*)\1$/, "$2")];
    }));
    const provider = config.get("model_provider");
    const providerUrl = provider ? config.get(`model_providers.${provider}.base_url`) : undefined;
    const keyName = provider ? config.get(`model_providers.${provider}.env_key`) : undefined;
    baseUrl = providerUrl ?? config.get("openai_base_url") ?? env.OPENAI_BASE_URL;
    key = keyName ? env[keyName] : env.OPENAI_API_KEY || env.CODEX_API_KEY;
    model ??= config.get("model");
  }
  if (!key || key.length > CLI_ACCOUNT_LIMITS.apiKey || !/^[\x21-\x7e]+$/.test(key)) return null;
  const address = cliApiBaseUrl(baseUrl ?? OFFICIAL[start.engine]);
  if (!address) return null;
  const configDir = safeConfigDir(start.engine === "claude" ? env.CLAUDE_CONFIG_DIR : env.CODEX_HOME, homedir);
  return {
    id: createHmac("sha256", PROCESS_KEY).update(JSON.stringify([name, start.engine, address, key])).digest("hex").slice(0, 24),
    name: name.slice(0, CLI_ACCOUNT_LIMITS.name),
    engine: start.engine,
    baseUrl: address,
    key,
    header,
    ...(isCliModel(model) ? { model } : {}),
    ...(configDir ? { configDir } : {}),
    env: start.engine === "claude"
      ? Object.fromEntries(Object.entries(env).filter(([entry]) => KEPT_ENV.test(entry) && !DROPPED_ENV.has(entry)))
      : {},
  };
}

export function parseShellLaunches(dump: ShellDump, homedir: string): ShellLaunch[] {
  const none: Vars = new Map();
  const aliases = new Map<string, string>();
  for (const command of shellCommands(dump.aliases)) {
    try {
      const [head, ...rest] = command.map((word) => expand(word, none));
      if (head !== "alias") continue;
      // `alias -g X=…` and `alias -s X=…` are not commands.
      const definition = rest.find((word) => word !== "--") ?? "";
      const at = definition?.indexOf("=") ?? -1;
      if (at > 0 && !definition!.startsWith("-")) aliases.set(definition!.slice(0, at), definition!.slice(at + 1));
    } catch {
      // Skip malformed alias line so one bad entry never aborts scanning.
    }
  }
  const bodies: [string, string][] = [...aliases];
  for (const match of dump.functions.matchAll(/^([^\s()]+) \(\)\s*\{\s*\n([\s\S]*?)^\}/gm)) {
    if (/\b(?:claude|codex)\b/.test(match[2])) bodies.push([match[1], match[2]]);
  }
  const out: ShellLaunch[] = [];
  for (const [name, body] of bodies) {
    try {
      const env: Vars = new Map(Object.entries(dump.env));
      // Only what the definition itself sets describes it; the shell's exported variables just fill in `$NAME`.
      const start = findStart(shellCommands(body), aliases, env, new Map());
      const launch = start && launchOf(name, start, homedir);
      if (launch && !out.some((entry) => entry.id === launch.id)) out.push(launch);
      if (out.length === CLI_ACCOUNT_LIMITS.shellImports) break;
    } catch {
      // Skip malformed alias or function body so one bad entry never aborts scanning.
    }
  }
  return out;
}

// ---------------------------------------------------------------------------
// Reading the shell

function loginShell(env: NodeJS.ProcessEnv): string {
  let shell = env.SHELL;
  try { shell = os.userInfo().shell || shell; } catch { /* no passwd entry */ }
  return shell && /^(?:zsh|bash)$/.test(path.basename(shell)) ? shell : process.platform === "darwin" ? "/bin/zsh" : "/bin/bash";
}

/** Starts the user's shell the way a terminal does, so its startup files define what they define there. */
export function readShellDump(env: NodeJS.ProcessEnv = process.env): Promise<ShellDump> {
  const shell = loginShell(env);
  const mark = `nexbot-${randomBytes(12).toString("hex")}`;
  const list = path.basename(shell) === "zsh" ? "\\builtin \\alias -L" : "\\builtin \\alias -p";
  const script = `\\builtin \\printf '\\n%s\\n' ${mark}; ${list}; \\builtin \\printf '\\n%s\\n' ${mark}; \\builtin \\typeset -f; \\builtin \\printf '\\n%s\\n' ${mark}; \\command \\env -0; \\builtin \\printf '\\n%s\\n' ${mark}`;
  return new Promise((resolve, reject) => {
    // Its own session: an interactive shell would otherwise take over this process's terminal.
    const child = spawn(shell, ["-ilc", script], { env: { ...env, TERM: "dumb" }, stdio: ["ignore", "pipe", "ignore"], detached: true });
    const chunks: Buffer[] = [];
    let size = 0;
    const stop = () => { try { process.kill(-child.pid!, "SIGKILL"); } catch { /* already gone */ } };
    const timer = setTimeout(() => { stop(); reject(new Error("读取终端配置超时")); }, DUMP_TIMEOUT_MS);
    child.stdout.on("data", (chunk: Buffer) => {
      size += chunk.length;
      if (size > DUMP_LIMIT) { stop(); return; }
      chunks.push(chunk);
    });
    child.on("error", (error) => { clearTimeout(timer); reject(error); });
    child.on("close", () => {
      clearTimeout(timer);
      const sections = Buffer.concat(chunks).toString("utf8").split(`\n${mark}\n`);
      if (sections.length < 5) { reject(new Error("读取终端配置失败")); return; }
      const variables = sections[3].split("\0").map((entry): [string, string] => {
        const at = entry.indexOf("=");
        return [entry.slice(0, at), entry.slice(at + 1)];
      }).filter(([name]) => name);
      resolve({ aliases: sections[1], functions: sections[2], env: Object.fromEntries(variables) });
    });
  });
}
