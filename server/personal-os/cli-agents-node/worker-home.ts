// A worker owns its entire runtime home. In particular, never materialize an
// account's authOverlay here: that would link the user's sessions and SQLite.
import { createHash, randomUUID } from "node:crypto";
import { realpathSync } from "node:fs";
import { link, lstat, mkdir, readdir, readlink, realpath, stat, symlink, unlink } from "node:fs/promises";
import path from "node:path";
import { parse, stringify } from "smol-toml";
import { renameWithRetry, writeFileAtomicIfChanged } from "../../atomic.ts";
import type { ResolvedAccount } from "./accounts.ts";
import { normalizeFsKey, resolveCodexHomeLayout } from "./codex-shadow-home.ts";
import { isSafeExistingDir, MAX_CONFIG_FILE_BYTES, readSafeExistingFile } from "./native-nex-fs.ts";
import { inspectCodexToml, NATIVE_MCP_SERVER } from "./native-nex-toml.ts";

const CODEX_DIRS = ["agents", "prompts", "rules", "skills", "themes", "hooks"];
const CLAUDE_DIRS = ["agents", "commands", "hooks", "output-styles", "rules", "skills"];
const PLUGIN_DIRS = ["cache", "marketplaces"];
const workerSources = new WeakMap<ResolvedAccount, ResolvedAccount>();

/** Also used by discovery before either home exists. Labels, model changes
 * and token rotations should not strand a worker's previous conversations. */
export function workerHome(dataDir: string, account: ResolvedAccount, platform: NodeJS.Platform): ResolvedAccount {
  const { row, effectiveDir, codexLayout } = account;
  const { engine } = row;
  if (engine !== "codex" && engine !== "claude") throw new Error("不支持此工人账号");
  const api = platform === "win32" ? path.win32 : path.posix;
  const key = createHash("sha256").update(JSON.stringify([
    row.id, row.createdAt, row.api?.baseUrl, normalizeFsKey(effectiveDir, platform),
    normalizeFsKey(codexLayout?.sharedHomePath ?? effectiveDir, platform), account.continuationKey,
  ])).digest("hex").slice(0, 32);
  const home = api.resolve(dataDir, "workers", engine, key);
  const layout = engine === "codex" ? resolveCodexHomeLayout({ sharedHome: home, platform }) : undefined;
  return {
    row, effectiveDir: home, managed: true, dirLabel: "",
    continuationKey: layout?.continuationKey ?? `claude:home:${normalizeFsKey(home, platform)}`,
    ...(layout && { codexLayout: layout }),
  };
}

function missing(error: unknown): undefined {
  if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
}

async function privateDir(dir: string): Promise<void> {
  await mkdir(dir, { mode: 0o700 }).catch(error => {
    if (error.code !== "EEXIST") throw error;
  });
  if (!isSafeExistingDir(dir)) throw new Error("Unsafe directory");
}

// A link planted at a private runtime entry would defeat isolation just
// as surely as linking the entry ourselves. Do not descend into any links.
async function checkPrivateEntries(dir: string, allowedLinks: string[]): Promise<void> {
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    if (allowedLinks.includes(entry.name)) continue;
    if (entry.isSymbolicLink()) throw new Error("Shared worker state");
    if (!entry.isFile()) continue;
    const info = await lstat(path.join(dir, entry.name)).catch(missing);
    if (info && (!info.isFile() || info.nlink > 1)) throw new Error("Shared worker file");
  }
}

/** Allow external resource trees (including Windows junctions), but never
 * accept the worker itself or the original account's runtime as an asset. */
interface ResourceScope {
  workers: string;
  accounts: string[];
  platform: NodeJS.Platform;
}

async function resourceRoot(from: string, scope: ResourceScope): Promise<string | undefined> {
  const target = await realpath(from).catch(missing);
  if (!target) return;
  if (!(await stat(target)).isDirectory()) throw new Error("Invalid resource directory");
  checkSeparate(scope.workers, target, scope.platform);
  for (const account of scope.accounts) {
    const relative = path.relative(account, target);
    if (!relative || normalizeFsKey(account, scope.platform).startsWith(normalizeFsKey(target, scope.platform) + path.sep)
      || /^(?:sessions|projects|archived_sessions|sqlite|app-server-control|thread-writer-locks|mcp-oauth-locks)(?:[\\/]|$)/i.test(relative)) {
      throw new Error("Invalid resource target");
    }
  }
  return target;
}

/** Share only selected resource trees. Preserve CLI-created directories (e.g.
 * skills/.system), adding missing child directories without overwriting them. */
async function resources(source: string, home: string, names: string[], scope: ResourceScope): Promise<void> {
  const { platform } = scope;
  for (const name of names) {
    const from = path.join(source, name);
    const to = path.join(home, name);
    const target = await resourceRoot(from, scope);
    const current = await lstat(to).catch(missing);
    if (current?.isSymbolicLink()) {
      const linked = path.resolve(home, await readlink(to));
      if (normalizeFsKey(linked, platform) !== normalizeFsKey(from, platform)) {
        const actual = await realpath(to).catch(missing);
        if (!actual || !target || normalizeFsKey(actual, platform) !== normalizeFsKey(target, platform)) throw new Error("Unexpected resource link");
      }
      if (!target) await unlink(to).catch(missing);
    } else if (target && current?.isDirectory()) {
      for (const child of await readdir(target, { withFileTypes: true })) {
        const asset = path.join(from, child.name);
        if (!child.isDirectory() && !(child.isSymbolicLink() && (await stat(asset).catch(missing))?.isDirectory())) continue;
        const entry = path.join(to, child.name);
        if (await lstat(entry).catch(missing)) continue;
        if (child.isSymbolicLink() && !await resourceRoot(asset, scope)) continue;
        await symlink(asset, entry, platform === "win32" ? "junction" : "dir");
      }
    } else if (target) {
      if (current) throw new Error("Resource conflict");
      await symlink(from, to, platform === "win32" ? "junction" : "dir");
    }
  }
}

/** A file symlink follows sign-out and atomic credential rotation immediately.
 * With no Windows symlink privilege, recheck the hard link's identity on every
 * launch. Never fall back to copying or writing through a credential file. */
async function credential(source: string | undefined, dest: string, platform: NodeJS.Platform): Promise<void> {
  const info = source ? await lstat(source, { bigint: true }).catch(missing) : undefined;
  const current = await lstat(dest, { bigint: true }).catch(missing);
  if (current && !current.isSymbolicLink() && !current.isFile()) throw new Error("Invalid worker credential");
  if (!source || !info) {
    if (current) await unlink(dest).catch(missing);
    return;
  }
  if (!info.isFile()) throw new Error("Invalid credential");
  if (current?.isSymbolicLink()) {
    const target = path.resolve(path.dirname(dest), await readlink(dest));
    if (normalizeFsKey(target, platform) === normalizeFsKey(source, platform)) return;
  } else if (current && info.ino && info.ino === current.ino && info.dev === current.dev) return;

  const tmp = `${dest}.${randomUUID()}.tmp`;
  try {
    await symlink(source, tmp, "file");
  } catch (error) {
    if (platform !== "win32" || !["EPERM", "EACCES", "ENOTSUP", "ENOSYS"].includes((error as NodeJS.ErrnoException).code ?? "")) throw error;
    await link(source, tmp);
  }
  try {
    renameWithRetry(tmp, dest);
  } catch (error) {
    await unlink(tmp).catch(missing);
    throw error;
  }
}

function read(file: string): string | undefined {
  const limit = path.basename(file) === ".claude.json" ? 8 * MAX_CONFIG_FILE_BYTES : MAX_CONFIG_FILE_BYTES;
  const result = readSafeExistingFile(file, limit);
  if (result.status === "unsafe") throw new Error("Unsafe settings");
  return result.status === "ok" ? result.content : undefined;
}

async function snapshot(dest: string, content: string | undefined): Promise<void> {
  if (content === undefined) await unlink(dest).catch(missing);
  else writeFileAtomicIfChanged(dest, content, { mode: 0o600, durable: false });
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value) && !(value instanceof Date);
}

function json(text: string): Record<string, unknown> {
  const doc: unknown = JSON.parse(text.replace(/^\uFEFF/, ""));
  if (!record(doc)) throw new Error("Invalid configuration");
  return doc;
}

// Configs are writable by the CLI. Project them into private files instead
// of giving the worker a writable alias to the original. Preserve environment
// references (env_key, bearer_token_env_var), not literal credentials.
const LOCAL_PATH = /^(?:sqlite_home|log_dir|CLAUDE_CONFIG_DIR|CODEX_HOME|CODEX_SQLITE_HOME|CLAUDE_CODE_PROJECT_DIR_NAME|CLAUDE_CODE_PLUGIN_CACHE_DIR|autoMemoryDirectory|plansDirectory)$/i;
const CREDENTIAL = /(?:api[_-]?key|token|password|secret|authorization|NEX_SESSION|private[_-]?key|access[_-]?key|_PAT)$/i;

const CLAUDE_LOGIN = [
  "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN",
];
const CLAUDE_PROVIDER_ENV = new Set([
  ...CLAUDE_LOGIN, "ANTHROPIC_BASE_URL", "ANTHROPIC_CUSTOM_HEADERS", "ANTHROPIC_MODEL",
  "ANTHROPIC_SMALL_FAST_MODEL", "CLAUDE_CODE_SUBAGENT_MODEL", "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
  "CLAUDE_CODE_OAUTH_SCOPES", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY",
  "ANTHROPIC_FOUNDRY_API_KEY", "ANTHROPIC_FOUNDRY_RESOURCE", "ANTHROPIC_FOUNDRY_BASE_URL",
  "AWS_BEARER_TOKEN_BEDROCK", "ANTHROPIC_BEDROCK_BASE_URL", "ANTHROPIC_VERTEX_BASE_URL",
]);

function claudeProviderEnv(settings: Record<string, unknown>): Record<string, string> {
  const env: Record<string, string> = {};
  if (settings.env === undefined) return env;
  if (!record(settings.env)) throw new Error("Invalid settings environment");
  for (const [name, value] of Object.entries(settings.env)) {
    const key = name.toUpperCase();
    if (!CLAUDE_PROVIDER_ENV.has(key) && !/^ANTHROPIC_DEFAULT_(?:FABLE|OPUS|SONNET|HAIKU)_MODEL$/.test(key)) continue;
    if (typeof value !== "string" || value.includes("\0")) throw new Error("Invalid provider setting");
    env[key] = value;
    // Move login and endpoint together. A changed endpoint in settings.json
    // otherwise overrides the process environment and can receive a new key.
    if (!key.endsWith("_MODEL")) delete settings.env[name];
  }
  // A long-running terminal host may have inherited another login.
  if (CLAUDE_LOGIN.some(key => env[key])) {
    for (const key of CLAUDE_LOGIN) env[key] ??= "";
  }
  return env;
}

/** Convert provider literals to Codex's documented environment references.
 * Only the selected provider's values should enter the worker process. */
function codexProviderEnv(doc: Record<string, unknown>): Record<string, string> {
  const env: Record<string, string> = {};
  if (!record(doc.model_providers)) return env;
  const profile = typeof doc.profile === "string" && record(doc.profiles) ? doc.profiles[doc.profile] : undefined;
  const selected = (record(profile) ? profile.model_provider : undefined) ?? doc.model_provider ?? "openai";
  for (const [name, provider] of Object.entries(doc.model_providers)) {
    if (!record(provider)) continue;
    const reference = (field: string, value: unknown): string => {
      if (typeof value !== "string" || value.includes("\0")) throw new Error("Invalid provider setting");
      const id = createHash("sha256").update(JSON.stringify([name, provider.base_url, field])).digest("hex").slice(0, 24);
      const key = `NEXBOT_WORKER_${id}`;
      if (name === selected) env[key] = value;
      return key;
    };
    if (provider.experimental_bearer_token !== undefined) {
      if (provider.env_key !== undefined) throw new Error("Conflicting provider keys");
      provider.env_key = reference("token", provider.experimental_bearer_token);
      delete provider.experimental_bearer_token;
    }
    if (record(provider.http_headers)) {
      const headers = provider.env_http_headers ?? Object.create(null);
      if (!record(headers)) throw new Error("Invalid provider headers");
      for (const [header, value] of Object.entries(provider.http_headers)) {
        if (Object.hasOwn(headers, header)) throw new Error("Conflicting provider headers");
        headers[header] = reference(`header:${header}`, value);
      }
      provider.env_http_headers = headers;
      delete provider.http_headers;
    }
  }
  return env;
}

/** Pass the original account or prepareWorkerHome's result. Only merge this
 * delta into the worker process environment (including Codex thread creation).
 * Never serialize it to launch settings, argv, terminal labels or diagnostics. */
export function workerLaunchEnv(account: ResolvedAccount): Record<string, string> {
  const source = workerSources.get(account) ?? account;
  const { engine, api } = source.row;
  if (api || (engine !== "claude" && engine !== "codex")) return {};
  try {
    const dir = source.codexLayout?.sharedHomePath ?? source.effectiveDir;
    let real: string;
    try { real = realpathSync.native(dir); }
    catch (error) { missing(error); return {}; }
    const text = read(path.join(real, engine === "claude" ? "settings.json" : "config.toml"));
    if (text === undefined) return {};
    return engine === "claude" ? claudeProviderEnv(json(text)) : codexProviderEnv(parse(text, { integersAsBigInt: "asNeeded" }));
  } catch {
    throw new Error("无法安全读取工人账号的模型配置");
  }
}

class UnsafeSetting extends Error {}

// MCP commands are independent. Drop an unsafe entry as a unit: removing
// one argument could turn its value into an unrelated positional argument.
function cleanMcpServers(servers: Record<string, unknown>): void {
  for (const [name, server] of Object.entries(servers)) {
    try {
      cleanSettings(server);
    } catch (error) {
      if (!(error instanceof UnsafeSetting)) throw error;
      delete servers[name];
    }
  }
}

function cleanSettings(value: unknown): void {
  // Reject unstructured credentials in a URL or command rather than
  // silently changing the arguments of an MCP server or hook.
  if (typeof value === "string") {
    if (/:\/\/[^/\s]+@|[?&](?:key|api[_-]?key|(?:access[_-]?|auth[_-]?)?token|secret|password)=/i.test(value)
      || /(?:^|\s)--(?:api[_-]?key|(?:access[_-]?|auth[_-]?)?token|password|secret)(?:[=\s]|$)|\bBearer\s+\S+|(?:authorization|x-api-key)\s*:\s*\S/i.test(value)) {
      throw new UnsafeSetting("Inline credential");
    }
    return;
  }
  if (Array.isArray(value)) return value.forEach(cleanSettings);
  if (!record(value)) return;
  for (const [key, child] of Object.entries(value)) {
    if ((key === "mcp_servers" || key === "mcpServers") && record(child)) {
      cleanMcpServers(child);
      continue;
    }
    if (key === "env_http_headers" && record(child)) {
      if (!Object.values(child).every(v => typeof v === "string" && /^[a-z_]\w*$/i.test(v))) throw new UnsafeSetting("Invalid header reference");
      continue;
    }
    if (LOCAL_PATH.test(key) || (typeof child === "string" && CREDENTIAL.test(key)) || /^(?:headers|http_headers|ANTHROPIC_CUSTOM_HEADERS)$/i.test(key)) {
      delete value[key];
    } else cleanSettings(child);
  }
}

function codexSettings(text: string, home: string, api: boolean): string {
  const doc = parse(text, { integersAsBigInt: "asNeeded" });
  // Reserializing drops the ownership markers used by hasManagedNativeMcp.
  // Omit only our verified block; the bridge injects its per-launch MCP.
  if (record(doc.mcp_servers) && inspectCodexToml(text).status === "managed") delete doc.mcp_servers[NATIVE_MCP_SERVER];
  if (!api) codexProviderEnv(doc);
  cleanSettings(doc);
  // Also pin the stdio app-server's storage before the terminal is started.
  // An inherited CODEX_SQLITE_HOME would otherwise win over the default.
  doc.sqlite_home = home;
  doc.log_dir = path.join(home, "log");
  return stringify(doc);
}

async function settingsSnapshot(source: string | undefined, home: string, name: string, api = false): Promise<void> {
  let text = source ? read(path.join(source, name)) : undefined;
  if (name === "config.toml") text = codexSettings(text ?? "", home, api);
  else if (text !== undefined && name.endsWith(".json")) {
    const settings = json(text);
    if (name === "settings.json") claudeProviderEnv(settings);
    cleanSettings(settings);
    text = JSON.stringify(settings);
  }
  await snapshot(path.join(home, name), text);
}

/** Claude mixes global settings, credentials and per-project history in the
 * same file. Keep worker-owned project state and refresh only global MCP. */
async function claudeGlobals(source: string | undefined, home: string, builtIn: boolean): Promise<void> {
  const dest = path.join(home, ".claude.json");
  let text = source ? read(path.join(source, ".claude.json")) : undefined;
  if (text === undefined && builtIn && source && path.basename(source) === ".claude") {
    text = read(path.join(path.dirname(source), ".claude.json"));
  }
  const local = read(dest);
  if (text === undefined && local === undefined) return;
  const settings = text === undefined ? {} : json(text);
  const worker = local === undefined ? {} : json(local);
  if (worker.hasCompletedOnboarding === undefined && typeof settings.hasCompletedOnboarding === "boolean") {
    worker.hasCompletedOnboarding = settings.hasCompletedOnboarding;
  }
  for (const key of ["lastOnboardingVersion", "theme"]) {
    if (!(key in worker) && typeof settings[key] === "string") worker[key] = settings[key];
  }
  if (record(settings.mcpServers)) {
    cleanMcpServers(settings.mcpServers);
    worker.mcpServers = settings.mcpServers;
  } else delete worker.mcpServers;
  await snapshot(dest, JSON.stringify(worker));
}

function checkSeparate(root: string, source: string, platform: NodeJS.Platform): void {
  const a = normalizeFsKey(root, platform);
  const b = normalizeFsKey(source, platform);
  if (a === b || a.startsWith(b + path.sep) || b.startsWith(a + path.sep)) throw new Error("Overlapping homes");
}

async function refresh(account: ResolvedAccount, worker: ResolvedAccount, platform: NodeJS.Platform): Promise<void> {
  const codex = account.row.engine === "codex";
  const home = worker.effectiveDir;
  const parent = path.dirname(home);
  const root = path.dirname(parent);
  checkSeparate(root, account.effectiveDir, platform);
  if (account.codexLayout) checkSeparate(root, account.codexLayout.sharedHomePath, platform);
  const login = await realpath(account.effectiveDir).catch(missing);
  const shared = account.codexLayout?.mode === "authOverlay" ? await realpath(account.codexLayout.sharedHomePath) : login;
  await mkdir(path.dirname(root), { recursive: true, mode: 0o700 });
  const realRoot = path.join(await realpath(path.dirname(root)), path.basename(root));
  const accounts = [...new Set([login, shared])].filter((dir): dir is string => !!dir);
  for (const dir of accounts) checkSeparate(realRoot, dir, platform);
  const scope = { workers: realRoot, accounts, platform };
  for (const dir of [root, parent, home]) await privateDir(dir);
  const dirs = codex ? CODEX_DIRS : CLAUDE_DIRS;
  await checkPrivateEntries(home, [...dirs, ".credentials.json", ...(codex ? ["auth.json"] : [])]);
  if (codex) await credential(login && path.join(login, "auth.json"), path.join(home, "auth.json"), platform);
  const oauth = codex ? shared : account.row.api ? undefined : login;
  await credential(oauth && path.join(oauth, ".credentials.json"), path.join(home, ".credentials.json"), platform);

  // A built-in account may be entirely environment-backed on first launch.
  const source = shared ?? account.effectiveDir;
  await resources(source, home, dirs, scope);
  const files = codex ? ["config.toml", "AGENTS.md", "AGENTS.override.md", "hooks.json"] : ["settings.json", "CLAUDE.md", ".mcp.json"];
  for (const name of files) await settingsSnapshot(shared, home, name, !!account.row.api);
  if (!codex) await claudeGlobals(shared, home, account.row.builtIn);

  // Share installed assets, never the entire plugin or temporary root (locks,
  // logs, mutable plugin data, and daemon sockets must remain private).
  for (const name of codex ? ["plugins", ".tmp"] : ["plugins"]) {
    const from = path.join(source, name);
    const to = path.join(home, name);
    const target = await resourceRoot(from, scope);
    if (!target && !await lstat(to).catch(missing)) continue;
    await privateDir(to);
    const children = name === "plugins" ? PLUGIN_DIRS : ["bundled-marketplaces"];
    await checkPrivateEntries(to, children);
    await resources(from, to, children, scope);
    if (name === "plugins" && target) {
      for (const file of ["installed_plugins.json", "known_marketplaces.json"]) {
        // Keep local install records if only the worker has this manifest.
        if (await lstat(path.join(target, file)).catch(missing)) await settingsSnapshot(target, to, file);
      }
    }
  }
}

const preparing = new Map<string, Promise<void>>();

/** The caller prepares the original account first. Serialize refreshes per
 * home so a later launch also observes credentials rotated during an earlier one. */
export async function prepareWorkerHome(dataDir: string, account: ResolvedAccount, platform: NodeJS.Platform): Promise<ResolvedAccount> {
  const worker = workerHome(dataDir, account, platform);
  const key = worker.continuationKey;
  const previous = preparing.get(key) ?? Promise.resolve();
  const next = previous.catch(() => {}).then(() => refresh(account, worker, platform));
  preparing.set(key, next);
  try {
    await next;
    workerSources.set(worker, account);
    return worker;
  } catch {
    // Filesystem and parser errors may contain private paths or config text.
    throw new Error("无法安全准备工人目录，请检查账号配置、目录权限和凭据链接");
  } finally {
    if (preparing.get(key) === next) preparing.delete(key);
  }
}
