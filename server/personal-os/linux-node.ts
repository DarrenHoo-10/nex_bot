// `nexbot-node`: the headless Linux node. The install script Core serves
// (linux-install.ts) unpacks this bundle with Node, herdr-core and the
// TokenDance collector under ~/.local/share/nexbot-node and runs
// `nexbot-node run` as a systemd service. `run` is the same DeviceNode the
// desktop clients run: NexBot's device tools, NexAgent's terminals and the
// usage collector. Screen control, the PDF reader and every window are left out.
//
// Only `run` ever creates the DeviceNode: its constructor marks unfinished
// journal calls unknown, so `status`, `pair` and `logout` read and write the
// encrypted pairing records directly.
import { randomBytes, randomUUID } from "node:crypto";
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, realpathSync, renameSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { WebSocket } from "ws";
import { createClientNode, deleteClientSecrets, readClientSecret, writeClientSecret } from "./client-node.ts";
import { LINUX_INSTALL_PATH } from "./linux-install.ts";

/** Exit status for "not paired": the systemd unit does not restart on it. */
export const EXIT_NOT_PAIRED = 3;
const PAIRING_RECORD = "linux-pairing";
const CONFIG_RECORD = "node-config";
const LOGIN_ENV_TIMEOUT_MS = 10_000;
const LOGIN_ENV_MAX_BYTES = 1024 * 1024;
const ENV_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;
/** Set by the shell for its own bookkeeping, not by the user's configuration. */
const LOGIN_ENV_SKIP = new Set(["_", "SHLVL", "PWD", "OLDPWD"]);

const here = path.dirname(fileURLToPath(import.meta.url));

export function nodeVersion(directory = here) {
  try { return readFileSync(path.join(directory, "..", "VERSION"), "utf8").trim() || "dev"; } catch { return "dev"; }
}

export interface NodePaths { base: string; data: string; keyFile: string; machineIdFile: string; stateFile: string; serviceFile: string }
export function nodePaths(env: NodeJS.ProcessEnv = process.env, home = os.homedir()): NodePaths {
  const base = env.NEXBOT_NODE_HOME?.trim() || path.join(home, ".local", "share", "nexbot-node");
  const data = path.join(base, "data");
  return { base, data, keyFile: path.join(data, "key"), machineIdFile: path.join(data, "machine-id"), stateFile: path.join(base, "state.json"), serviceFile: path.join(base, "service.json") };
}

/** Stable per-installation UUID kept across logout/re-pair so Core reuses the same device_id. */
export function loadMachineId(paths: NodePaths): string {
  if (existsSync(paths.machineIdFile)) {
    const saved = readFileSync(paths.machineIdFile, "utf8").trim();
    if (saved.length >= 8 && saved.length <= 256) return saved;
  }
  mkdirSync(paths.data, { recursive: true, mode: 0o700 });
  const next = randomUUID();
  writeFileSync(paths.machineIdFile, next + "\n", { mode: 0o600 });
  return next;
}

/** The 32-byte key the pairing records are sealed with, readable by this user only. */
export function loadKey(paths: NodePaths, create: boolean): Buffer | undefined {
  if (existsSync(paths.keyFile)) {
    const key = Buffer.from(readFileSync(paths.keyFile, "utf8").trim(), "base64");
    if (key.length !== 32) throw new Error(`密钥文件已损坏：${paths.keyFile}`);
    return key;
  }
  if (!create) return undefined;
  mkdirSync(paths.data, { recursive: true, mode: 0o700 });
  const key = randomBytes(32);
  writeFileSync(paths.keyFile, key.toString("base64") + "\n", { mode: 0o600, flag: "wx" });
  return key;
}

interface Pairing { origin: string; token: string }
function pairingOf(paths: NodePaths): { kind: "config" | "pending"; pairing: Pairing } | undefined {
  const key = loadKey(paths, false);
  if (!key) return undefined;
  for (const [id, kind] of [[CONFIG_RECORD, "config"], [PAIRING_RECORD, "pending"]] as const) {
    const value = readClientSecret(paths.data, key, id) as Partial<Pairing> | undefined;
    if (value && typeof value.origin === "string" && typeof value.token === "string") return { kind, pairing: { origin: value.origin, token: value.token } };
  }
  return undefined;
}

/** A Core address the node accepts: HTTPS, or HTTP on a private network (as DeviceNode.configure requires). */
export function coreOrigin(value: string) {
  let url: URL;
  try { url = new URL(value); } catch { throw new Error(`Core 地址无效：${value}`); }
  const privateHost = url.hostname === "localhost" || /^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(url.hostname);
  if (url.username || url.password || (url.protocol !== "https:" && !(url.protocol === "http:" && privateHost))) throw new Error("Core 地址须为 HTTPS 或内网 HTTP");
  return url.origin;
}

// ---------------------------------------------------------------------------
// The login shell's environment (PATH, proxies, nvm …), as on the Mac executor.

const shQuote = (value: string) => `'${value.replace(/'/g, `'\\''`)}'`;

/** The NAME=value pairs between the markers, or undefined when the markers are missing or nothing parsed. */
export function parseLoginEnv(output: string, start: string, end: string): Record<string, string> | undefined {
  const from = output.lastIndexOf(start);
  if (from < 0) return undefined;
  const to = output.indexOf(end, from + start.length);
  if (to < 0) return undefined;
  const env: Record<string, string> = {};
  for (const entry of output.slice(from + start.length, to).split("\0")) {
    const at = entry.indexOf("=");
    if (at <= 0) continue;
    const name = entry.slice(0, at);
    if (ENV_NAME.test(name) && !LOGIN_ENV_SKIP.has(name)) env[name] = entry.slice(at + 1);
  }
  return Object.keys(env).length ? env : undefined;
}

export interface LoginEnvOptions {
  fallback: NodeJS.ProcessEnv;
  shell?: string;
  timeoutMs?: number;
  nodePath?: string;
  nonce?: string;
  log?: (message: string) => void;
  spawnImpl?: (command: string, args: string[], options: { stdio: ["ignore", "pipe", "ignore"]; detached: true; env: NodeJS.ProcessEnv }) => ChildProcess;
}
/**
 * `$SHELL -l -i -c` prints its environment with NUL separators between two random markers, so output from rc files
 * cannot corrupt it. Falls back to `fallback` when the shell fails, prints too much or takes over 10 s. A systemd
 * service starts with a bare environment, and the agents and commands it runs need the user's PATH.
 */
export function captureLoginEnv(options: LoginEnvOptions): Promise<{ env: NodeJS.ProcessEnv; source: "login-shell" | "fallback" }> {
  const { fallback, log = () => {} } = options;
  const fail = (reason: string) => { log(`login shell environment unavailable (${reason}); using the service environment`); return { env: { ...fallback }, source: "fallback" as const }; };
  let userShell: string | undefined;
  try { userShell = os.userInfo().shell ?? undefined; } catch { /* no passwd entry */ }
  const shell = options.shell || fallback.SHELL || userShell || "/bin/sh";
  if (!path.posix.isAbsolute(shell) || shell.includes("\0")) return Promise.resolve(fail("no usable shell"));
  const nonce = options.nonce ?? randomBytes(8).toString("hex");
  const start = `NEXBOT_ENV_START_${nonce}`, end = `NEXBOT_ENV_END_${nonce}`;
  const printer = "process.stdout.write(Object.entries(process.env).map(([k,v])=>k+'='+v).join(String.fromCharCode(0)))";
  const script = `printf %s ${start}; ${shQuote(options.nodePath ?? process.execPath)} -e ${shQuote(printer)}; printf %s ${end}`;
  const spawnImpl = options.spawnImpl ?? ((command, args, spawnOptions) => spawn(command, args, spawnOptions));
  return new Promise((resolve) => {
    let settled = false, size = 0, child: ChildProcess;
    const chunks: Buffer[] = [];
    const done = (value: { env: NodeJS.ProcessEnv; source: "login-shell" | "fallback" }) => { if (settled) return; settled = true; clearTimeout(timer); resolve(value); };
    const kill = () => { try { if (child.pid) process.kill(-child.pid, "SIGKILL"); } catch { try { child.kill("SIGKILL"); } catch { /* gone */ } } };
    try {
      child = spawnImpl(shell, ["-l", "-i", "-c", script], { stdio: ["ignore", "pipe", "ignore"], detached: true, env: { ...fallback } });
    } catch { resolve(fail("could not start the shell")); return; }
    const timer = setTimeout(() => { kill(); done(fail("timed out")); }, options.timeoutMs ?? LOGIN_ENV_TIMEOUT_MS);
    timer.unref?.();
    child.once("error", () => done(fail("could not start the shell")));
    child.stdout?.on("data", (chunk: Buffer) => {
      size += chunk.length;
      if (size > LOGIN_ENV_MAX_BYTES) { kill(); done(fail("too much output")); return; }
      chunks.push(chunk);
    });
    child.once("close", () => {
      const parsed = parseLoginEnv(Buffer.concat(chunks).toString("utf8"), start, end);
      if (!parsed) { done(fail("unexpected output")); return; }
      log(`login shell environment captured (${Object.keys(parsed).length} variables)`);
      done({ env: { ...fallback, ...parsed }, source: "login-shell" });
    });
  });
}

// ---------------------------------------------------------------------------
// Arguments and the systemd unit the install script wrote.

export interface ParsedArgs { command: string; flags: Record<string, string | true> }
export function parseArgs(argv: readonly string[]): ParsedArgs {
  const [command = "help", ...rest] = argv;
  const flags: Record<string, string | true> = {};
  for (let index = 0; index < rest.length; index++) {
    const argument = rest[index]!;
    if (!argument.startsWith("--")) throw new Error(`未知参数：${argument}`);
    const [name, inline] = argument.slice(2).split(/=(.*)/s, 2) as [string, string | undefined];
    if (inline !== undefined) flags[name] = inline;
    else if (["core", "code", "name"].includes(name)) {
      const value = rest[index + 1];
      if (value === undefined || value.startsWith("--")) throw new Error(`--${name} 缺少取值`);
      flags[name] = value; index++;
    } else flags[name] = true;
  }
  return { command, flags };
}

interface ServiceInfo { scope: "system" | "user" | "none"; unit?: string }
function readService(paths: NodePaths): ServiceInfo {
  try {
    const value = JSON.parse(readFileSync(paths.serviceFile, "utf8")) as Partial<ServiceInfo>;
    if ((value.scope === "system" || value.scope === "user") && typeof value.unit === "string" && /^[A-Za-z0-9@._-]+\.service$/.test(value.unit)) return { scope: value.scope, unit: value.unit };
  } catch { /* not installed as a service */ }
  return { scope: "none" };
}
const systemctlArgs = (service: ServiceInfo, ...args: string[]) => service.scope === "user" ? ["--user", ...args] : args;
function serviceActive(service: ServiceInfo) {
  if (service.scope === "none" || !service.unit) return undefined;
  const result = spawnSync("systemctl", systemctlArgs(service, "is-active", service.unit), { encoding: "utf8" });
  return result.stdout?.trim() === "active";
}
function controlService(service: ServiceInfo, actions: readonly string[], print: (line: string) => void) {
  if (service.scope === "none" || !service.unit) { print("节点没有作为服务安装，直接停止或启动 `nexbot-node run` 即可"); return false; }
  for (const action of actions) {
    const result = spawnSync("systemctl", systemctlArgs(service, action, service.unit), { stdio: "inherit" });
    if (result.status !== 0) {
      print(service.scope === "system" ? `需要管理员权限，请执行：sudo systemctl ${action} ${service.unit}` : `systemctl --user ${action} ${service.unit} 失败`);
      return false;
    }
  }
  return true;
}

// ---------------------------------------------------------------------------
// Commands

export interface CommandIo { out: (line: string) => void; err: (line: string) => void; env: NodeJS.ProcessEnv; fetch: typeof fetch }

async function pair(flags: ParsedArgs["flags"], io: CommandIo) {
  if (typeof flags.core !== "string" || typeof flags.code !== "string") throw new Error("用法：nexbot-node pair --core <Core 地址> --code <配对码> [--name <设备名>]");
  const origin = coreOrigin(flags.core);
  const paths = nodePaths(io.env);
  if (pairingOf(paths) && flags.force !== true) throw new Error("这台机器已经配对；要换账号先执行 nexbot-node logout");
  const name = typeof flags.name === "string" && flags.name.trim() ? flags.name.trim().slice(0, 80) : os.hostname();
  const machineId = loadMachineId(paths);
  const response = await io.fetch(`${origin}/api/devices/claim`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ code: flags.code, name, machineId }), redirect: "error", signal: AbortSignal.timeout(20_000) });
  const result = await response.json().catch(() => ({})) as { token?: unknown; deviceId?: unknown; error?: unknown };
  if (!response.ok || typeof result.token !== "string") throw new Error(typeof result.error === "string" ? result.error : `配对失败（HTTP ${response.status}）`);
  const key = loadKey(paths, true)!;
  deleteClientSecrets(paths.data, [CONFIG_RECORD]);
  writeClientSecret(paths.data, key, PAIRING_RECORD, { origin, token: result.token });
  io.out(`已配对：${name}`);
}

function status(flags: ParsedArgs["flags"], io: CommandIo) {
  const paths = nodePaths(io.env);
  const paired = pairingOf(paths);
  if (flags.quiet === true) return paired ? 0 : EXIT_NOT_PAIRED;
  const service = readService(paths);
  let state: { status?: string; connected?: boolean; origin?: string; agent?: { hc?: string; hcError?: string; engines?: Array<{ engine?: string; version?: string | null }> } } = {};
  try { state = JSON.parse(readFileSync(paths.stateFile, "utf8")); } catch { /* never ran */ }
  const active = serviceActive(service);
  io.out(`版本　　${nodeVersion()}`);
  io.out(`配对　　${paired ? paired.pairing.origin : "未配对"}`);
  io.out(`服务　　${service.unit ? `${service.unit}（${active ? "运行中" : "已停止"}）` : "未安装服务"}`);
  if (active !== false && state.status) io.out(`连接　　${state.status}`);
  if (active !== false && state.agent) {
    const engines = (state.agent.engines ?? []).map((entry) => entry.version ? `${entry.engine} ${entry.version}` : entry.engine).filter(Boolean);
    io.out(`NexAgent ${state.agent.hc === "ready" ? "就绪" : state.agent.hc === "error" ? `不可用：${state.agent.hcError ?? ""}` : "启动中"}${engines.length ? ` · ${engines.join("、")}` : ""}`);
  }
  return paired ? 0 : EXIT_NOT_PAIRED;
}

/** Asks Core to remove this device, over the device's own connection. Resolves true once Core closed it. */
function revokeRemotely(pairing: Pairing): Promise<boolean> {
  const endpoint = new URL(pairing.origin);
  endpoint.protocol = endpoint.protocol === "https:" ? "wss:" : "ws:"; endpoint.pathname = "/dcp/v1/connect";
  return new Promise((resolve) => {
    let sent = false;
    const socket = new WebSocket(endpoint, { headers: { Authorization: `Bearer ${pairing.token}` }, handshakeTimeout: 10_000 });
    const timer = setTimeout(() => { socket.terminate(); resolve(false); }, 15_000);
    socket.on("open", () => { socket.send(JSON.stringify({ type: "revoke" })); sent = true; });
    socket.on("error", () => { /* "close" follows */ });
    socket.on("close", () => { clearTimeout(timer); resolve(sent); });
  });
}

async function logout(io: CommandIo) {
  const paths = nodePaths(io.env);
  const service = readService(paths);
  if (serviceActive(service)) controlService(service, ["stop"], io.err);
  if (service.unit) spawnSync("systemctl", systemctlArgs(service, "disable", service.unit), { stdio: "ignore" });
  const paired = pairingOf(paths);
  if (!paired) { io.out("这台机器没有配对"); return; }
  const removed = await revokeRemotely(paired.pairing).catch(() => false);
  deleteClientSecrets(paths.data, [CONFIG_RECORD, PAIRING_RECORD]);
  io.out(removed ? "已退出，设备已从 NexBot 移除" : "已删除本机凭据；Core 暂时连不上，请在 NexBot「设备」里删除这台机器");
}

/** Node and the hooks plugin through the `current` link, so terminals started now keep working after an update. */
function stableRuntime(paths: NodePaths) {
  const current = path.join(paths.base, "current");
  const node = path.join(current, "node", "bin", "node"), plugin = path.join(current, "cli-agents-plugin");
  return { ...(existsSync(node) ? { hookNode: node } : {}), ...(existsSync(path.join(plugin, ".claude-plugin", "plugin.json")) ? { pluginDir: plugin } : {}) };
}

async function run(io: CommandIo) {
  if (process.getuid?.() === 0 && io.env.NEXBOT_NODE_ALLOW_ROOT !== "1") throw new Error("节点不能以 root 运行；安装脚本会为它准备一个普通用户");
  const paths = nodePaths(io.env);
  const paired = pairingOf(paths);
  if (!paired) { io.err("这台机器还没有配对：请在 NexBot 或 NexAgent 里让 AI 把它接入"); return EXIT_NOT_PAIRED; }
  const key = loadKey(paths, false)!;
  const login = await captureLoginEnv({ fallback: io.env, log: (line) => io.err(`[nexbot-node] ${line}`) });
  // Commands NexBot runs here (device.exec) and the agents NexAgent starts both get the login shell's PATH and proxies.
  for (const [name, value] of Object.entries(login.env)) if (value !== undefined) process.env[name] = value;

  let lastState = "", lastStatus = "";
  let runtime: ReturnType<typeof createClientNode> | undefined;
  const writeState = () => {
    const state = runtime?.node.publicState();
    if (!state) return;
    const snapshot = { version: nodeVersion(), pid: process.pid, status: state.status, connected: state.connected, deviceId: state.deviceId, origin: state.origin, agent: state.cliAgents ? { hc: state.cliAgents.hc, hcError: state.cliAgents.hcError, engines: state.cliAgents.engines } : undefined };
    const json = JSON.stringify(snapshot);
    if (json === lastState) return;
    lastState = json;
    if (state.status !== lastStatus) { lastStatus = state.status; io.err(`[nexbot-node] ${state.status}`); }
    try { const temporary = `${paths.stateFile}.${process.pid}.tmp`; writeFileSync(temporary, JSON.stringify({ ...snapshot, updatedAt: Date.now() }) + "\n", { mode: 0o600 }); renameSync(temporary, paths.stateFile); } catch { /* status only */ }
  };
  runtime = createClientNode(paths.data, key, writeState, undefined, { autoConnect: false, cliAgents: { nativeOpen: true, env: { ...process.env }, ...stableRuntime(paths) } });
  const { node } = runtime;
  if (paired.kind === "pending") {
    node.configure({ origin: paired.pairing.origin, token: paired.pairing.token, root: os.homedir(), exec: true, computer: false, cliAgents: true });
    deleteClientSecrets(paths.data, [PAIRING_RECORD]);
  } else node.connect();
  writeState();
  io.err(`[nexbot-node] ${nodeVersion()} 已启动，Core ${paired.pairing.origin}`);
  const keepAlive = setInterval(writeState, 30_000);
  await new Promise<void>((resolve) => { process.once("SIGTERM", resolve); process.once("SIGINT", resolve); });
  clearInterval(keepAlive);
  await runtime.close();
  io.err("[nexbot-node] 已停止");
  return 0;
}

const HELP = `nexbot-node <命令>
  status           查看配对、服务和连接状态
  logout            退出并把这台机器从 NexBot 移除
  update            显示更新命令
  pair --core <地址> --code <配对码> [--name <设备名>]
  run               前台运行（systemd 服务调用）`;

export async function main(argv: readonly string[], io: CommandIo = { out: (line) => console.log(line), err: (line) => console.error(line), env: process.env, fetch }): Promise<number> {
  const { command, flags } = parseArgs(argv);
  const paths = nodePaths(io.env);
  switch (command) {
    case "run": return run(io);
    case "pair": await pair(flags, io); return 0;
    case "status": return status(flags, io);
    case "logout": await logout(io); return 0;
    case "update": {
      const paired = pairingOf(paths);
      if (!paired) throw new Error("这台机器还没有配对");
      const sudo = readService(paths).scope === "system" ? "sudo " : "";
      io.out(`curl -fsSL ${shQuote(paired.pairing.origin + LINUX_INSTALL_PATH)} | ${sudo}sh`);
      return 0;
    }
    case "version": case "--version": io.out(nodeVersion()); return 0;
    case "help": case "--help": io.out(HELP); return 0;
    default: io.err(HELP); return 2;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  main(process.argv.slice(2)).then(
    (code) => process.exit(code),
    (error: unknown) => { console.error(`nexbot-node: ${error instanceof Error ? error.message : String(error)}`); process.exit(1); },
  );
}
