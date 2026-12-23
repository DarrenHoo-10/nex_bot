// How Agent mode starts Claude Code and Codex inside herdr-core (plan 3.5).
//
// Pure planning plus a little disk access: find the CLI like a shell would,
// ask it for its version, and build the argv/env/labels handed to
// `terminal.run`. Only bounded version and help probes run the CLI here.
import { execFile } from "node:child_process";
import { constants as fsConstants } from "node:fs";
import { access, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { CLI_ENGINES, cliPermissionModes, isCliEffort, isCliModel } from "../../../shared/cli-agents.ts";
export { CLI_ENGINES };
export class LaunchError extends Error {
    kind;
    constructor(kind, message) {
        super(message);
        this.name = "LaunchError";
        this.kind = kind;
    }
}
/** Every argument we pass must match this: no spaces, quotes or shell
 * metacharacters, so the same argv is safe whether or not `cmd.exe` is in the way. */
export const SAFE_ARG = /^[A-Za-z0-9._:/=-]+$/;
/** Characters that would be live inside `cmd.exe /s /c` even with quoting. */
const CMD_UNSAFE_PATH = /[&|<>^%!"\r\n]/;
const VERSION_TIMEOUT_MS = 5000;
/** Label value until the CLI's own session id is known. */
export const PENDING_NATIVE_ID = "pending";
function isWindows(platform) {
    return platform === "win32";
}
function envValue(env, key, platform) {
    if (!isWindows(platform))
        return env[key];
    const match = Object.keys(env).find((name) => name.toLowerCase() === key.toLowerCase());
    return match ? env[match] : undefined;
}
export function isCmdScript(file) {
    return /\.(cmd|bat)$/i.test(file);
}
// ---------------------------------------------------------------------------
// Finding the CLI
const resolveCache = new Map();
/** Where macOS users commonly install `claude` and `codex` (Homebrew, npm, bun, volta, the native installer). */
export function macFallbackDirectories(home) {
    return [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        ...(home && path.posix.isAbsolute(home) ? [".local/bin", ".bun/bin", ".npm-global/bin", ".volta/bin"].map((rest) => path.posix.join(home, rest)) : []),
    ];
}
export function clearCliCache() {
    resolveCache.clear();
}
async function isExecutable(file, platform) {
    try {
        const info = await stat(file);
        if (!info.isFile())
            return false;
        if (!isWindows(platform))
            await access(file, fsConstants.X_OK);
        return true;
    }
    catch {
        return false;
    }
}
async function unwrapNpmCodexExe(cmdFile, platform) {
    const dir = path.dirname(cmdFile);
    const archPkg = process.arch === "arm64"
        ? { pkg: "codex-win32-arm64", triple: "aarch64-pc-windows-msvc" }
        : { pkg: "codex-win32-x64", triple: "x86_64-pc-windows-msvc" };
    const candidates = [
        path.join(dir, "node_modules", "@openai", archPkg.pkg, "vendor", archPkg.triple, "bin", "codex.exe"),
        path.join(dir, "node_modules", "@openai", "codex", "node_modules", "@openai", archPkg.pkg, "vendor", archPkg.triple, "bin", "codex.exe"),
        path.join(dir, "node_modules", "@openai", "codex", "vendor", archPkg.triple, "bin", "codex.exe"),
    ];
    for (const candidate of candidates) {
        if (await isExecutable(candidate, platform))
            return candidate;
    }
    return null;
}
/** Looks `engine` up on PATH the way `where.exe` (Windows, honouring PATHEXT)
 * or `which` (elsewhere) would. Returns the absolute path, or null. The result
 * is cached per PATH/PATHEXT so a re-scan after the user installs the CLI is
 * one `clearCliCache()` away. */
export async function resolveCli(engine, options = {}) {
    const platform = options.platform ?? process.platform;
    const env = options.env ?? process.env;
    const pathValue = envValue(env, "PATH", platform) ?? "";
    const pathExt = isWindows(platform) ? (envValue(env, "PATHEXT", platform) ?? ".COM;.EXE;.BAT;.CMD") : "";
    const home = platform === "darwin" || platform === "linux" ? (envValue(env, "HOME", platform) || os.homedir()) : "";
    const key = `${platform}\n${engine}\n${pathValue}\n${pathExt}\n${home}`;
    const useCache = options.cache !== false;
    if (useCache && resolveCache.has(key))
        return resolveCache.get(key) ?? null;
    const extensions = pathExt
        .split(";")
        .map((extension) => extension.trim().toLowerCase())
        .filter(Boolean);
    const directories = pathValue
        .split(isWindows(platform) ? ";" : ":")
        .map((directory) => directory.trim().replace(/^"(.*)"$/, "$1"))
        .filter((directory) => directory && path.isAbsolute(directory));
    // A Mac app does not start from a login shell, so PATH can lack the folders
    // the CLIs install into. They are tried after the PATH entries, never before.
    if (platform === "darwin") {
        for (const directory of macFallbackDirectories(home))
            if (!directories.includes(directory))
                directories.push(directory);
    }
    else if (platform === "linux" && path.posix.isAbsolute(home)) {
        // A running headless service won't inherit the installer's shell profile changes.
        directories.push(path.posix.join(home, ".local", "bin"));
    }
    const strategy = launchStrategyFor(engine);
    if (isWindows(platform) && strategy) {
        for (const extra of strategy.windowsExtraDirs?.(env) ?? []) {
            if (extra && !directories.includes(extra))
                directories.push(extra);
        }
        if (strategy.preferWindowsExe) {
            // The official Windows installer can also put a .cmd in ~/.local/bin.
            // Prefer the real CLI so long-running processes need no shell.
            for (const directory of directories) {
                const executable = path.join(directory, `${engine}.exe`);
                if (await isExecutable(executable, platform)) {
                    if (useCache)
                        resolveCache.set(key, executable);
                    return executable;
                }
            }
        }
    }
    let found = null;
    search: for (const directory of directories) {
        const candidates = isWindows(platform) ? extensions.map((extension) => path.join(directory, `${engine}${extension}`)) : [path.join(directory, engine)];
        for (const candidate of candidates) {
            if (await isExecutable(candidate, platform)) {
                found = candidate;
                break search;
            }
        }
    }
    if (found && isWindows(platform) && engine === "codex" && isCmdScript(found)) {
        found = (await unwrapNpmCodexExe(found, platform)) ?? found;
    }
    if (useCache)
        resolveCache.set(key, found);
    return found;
}
/** The CLI's own `--version`, first line, or null when it cannot answer in 5 s.
 * `.cmd`/`.bat` shims go through `cmd.exe /d /s /c`, as Node refuses to spawn them directly. */
export async function cliVersion(file, options = {}) {
    const output = await cliOutput(file, ["--version"], options);
    return output?.split(/\r?\n/).find((text) => text.trim())?.trim().slice(0, 200) ?? null;
}
/** The terminal uses a private backend when the CLI supports the switch. Older builds use private backends by default. */
export async function codexHasNoDaemonFlag(file, options = {}) {
    const help = await cliOutput(file, ["resume", "--help"], options);
    return /(?:^|\s)--no-daemon(?:\s|$)/.test(help ?? "");
}
export function codexQueueHelp(file, options) {
    return cliOutput(file, ["queue", "--help"], { ...options, timeoutMs: 3_000 });
}
function cliOutput(file, cliArgs, options) {
    const platform = options.platform ?? process.platform;
    const env = options.env ?? process.env;
    const timeout = options.timeoutMs ?? VERSION_TIMEOUT_MS;
    let command = file;
    let args = cliArgs;
    let verbatim = false;
    if (isWindows(platform) && isCmdScript(file)) {
        if (CMD_UNSAFE_PATH.test(file))
            return Promise.resolve(null);
        command = envValue(env, "ComSpec", platform) ?? "cmd.exe";
        // /s strips the outer pair of quotes, leaving the quoted path intact.
        args = ["/d", "/s", "/c", `""${file}" ${cliArgs.join(" ")}"`];
        verbatim = true;
    }
    // WindowsApps may allow access() but throw EPERM before execFile can invoke its callback.
    return new Promise((resolve) => {
        execFile(command, args, { timeout, windowsHide: true, windowsVerbatimArguments: verbatim, shell: false, env, maxBuffer: 64 * 1024, encoding: "utf8" }, (error, stdout) => resolve(error ? null : String(stdout)));
    }).catch(() => null);
}
// ---------------------------------------------------------------------------
// Argv, cwd, labels, env
function assertSafeId(id, what) {
    if (!SAFE_ARG.test(id) || id.startsWith("-")) {
        throw new LaunchError("invalid_argument", `${what} is not a valid session id`);
    }
}
/** The one argument that is not a plain token: the plugin directory is a path we
 * generate (often with spaces and backslashes), passed as a single argv element and
 * never through a shell. It must be absolute and free of control characters, and on
 * Windows of the characters `cmd.exe` would still interpret when the CLI is a `.cmd` shim. */
export function validatePluginDir(dir, platform = process.platform) {
    const absolute = typeof dir === "string" && (isWindows(platform) ? path.win32.isAbsolute(dir) : path.posix.isAbsolute(dir));
    // eslint-disable-next-line no-control-regex
    if (!absolute || dir.length > 1024 || /[\u0000-\u001f\u007f]/.test(dir) || (isWindows(platform) && CMD_UNSAFE_PATH.test(dir))) {
        throw new LaunchError("unsafe_path", "the plugin directory is not a safe absolute path");
    }
    return dir;
}
/** Codex's TUI checks for a newer release on startup and, when it finds one, opens an
 * "Update available" menu before the chat with "Update now" preselected. A session
 * started from another device sits on that menu, and any Enter there runs the
 * installer and quits the TUI ("Please restart Codex"). Terminals started here skip
 * the check; the user's own `codex` keeps their config (checked on Codex 0.172). */
export const CODEX_STARTUP_FLAGS = ["-c", "check_for_update_on_startup=false"];
const LAUNCH_STRATEGIES = new Map([
    [
        "claude",
        {
            acceptsPluginDir: true,
            // the official native installer puts claude.exe here, and may not add it to PATH
            windowsExtraDirs(env) {
                const home = envValue(env, "USERPROFILE", "win32");
                return home && path.win32.isAbsolute(home) ? [path.win32.join(home, ".local", "bin")] : [];
            },
            modeArgs(mode, ids) {
                if (!ids.nativeId)
                    throw new LaunchError("invalid_argument", "a Claude session needs a session id");
                assertSafeId(ids.nativeId, "the Claude session");
                // a real context fork: the CLI copies the parent's history into the new id we choose
                return mode === "new"
                    ? ["--session-id", ids.nativeId]
                    : mode === "fork"
                        ? ["--resume", ids.forkFrom, "--fork-session", "--session-id", ids.nativeId]
                        : ["--resume", ids.nativeId];
            },
            optionFlags({ model, effort }) {
                const flags = [];
                if (model !== undefined)
                    flags.push("--model", model);
                if (effort !== undefined)
                    flags.push("--effort", effort);
                return flags;
            },
            permissionFlags(mode) {
                if (mode === "full")
                    return ["--dangerously-skip-permissions"];
                return ["--permission-mode", mode === "ask" ? "default" : mode === "edits" ? "acceptEdits" : mode];
            },
        },
    ],
    [
        "codex",
        {
            preferWindowsExe: true,
            windowsExtraDirs(env) {
                const local = envValue(env, "LOCALAPPDATA", "win32");
                return local && path.isAbsolute(local) ? [path.join(local, "Programs", "OpenAI", "Codex", "bin")] : [];
            },
            startupFlags: CODEX_STARTUP_FLAGS,
            modeArgs(mode, ids) {
                if (mode === "new")
                    return [];
                if (mode === "fork")
                    return ["fork", ids.forkFrom];
                if (!ids.nativeId)
                    throw new LaunchError("invalid_argument", "resuming Codex needs a session id");
                assertSafeId(ids.nativeId, "the Codex session");
                return ["resume", ids.nativeId];
            },
            optionFlags({ model, effort }) {
                const flags = [];
                if (model !== undefined)
                    flags.push("-m", model);
                if (effort !== undefined)
                    flags.push("-c", `model_reasoning_effort=${effort}`);
                return flags;
            },
            permissionFlags(mode) {
                if (mode === "full")
                    return ["--dangerously-bypass-approvals-and-sandbox"];
                return ["-c", `sandbox_mode=${mode === "readonly" ? "read-only" : "workspace-write"}`, "-c", "approval_policy=on-request"];
            },
        },
    ],
    [
        "agy",
        {
            preferWindowsExe: true,
            windowsExtraDirs(env) {
                const local = envValue(env, "LOCALAPPDATA", "win32");
                return local && path.isAbsolute(local) ? [path.join(local, "Microsoft", "WinGet", "Links"), path.join(local, "agy", "bin")] : [];
            },
            modeArgs(mode, ids) {
                if (mode !== "resume" || !ids.nativeId)
                    throw new LaunchError("invalid_argument", "Antigravity terminal requires an existing session");
                assertSafeId(ids.nativeId, "the Antigravity session");
                return ["--conversation", ids.nativeId];
            },
            optionFlags({ model, effort }) {
                const flags = [];
                if (model !== undefined)
                    flags.push("-m", model);
                if (effort !== undefined)
                    flags.push("-c", `model_reasoning_effort=${effort}`);
                return flags;
            },
        },
    ],
    [
        "zcode",
        {
            modeArgs(mode, ids) {
                if (mode === "fork")
                    throw new LaunchError("invalid_argument", "ZCode cannot fork a session");
                if (mode === "new")
                    return [];
                if (!ids.nativeId)
                    throw new LaunchError("invalid_argument", "resuming ZCode needs a session id");
                assertSafeId(ids.nativeId, "the ZCode session");
                return ["--resume", ids.nativeId];
            },
            optionFlags() {
                throw new LaunchError("invalid_argument", "ZCode cannot choose a model or effort");
            },
        },
    ],
]);
export function launchStrategyFor(engine) {
    return LAUNCH_STRATEGIES.get(engine) ?? null;
}
/** Registers a launch strategy for a harness; returns a disposer. */
export function registerLaunchStrategy(engine, strategy) {
    const previous = LAUNCH_STRATEGIES.get(engine);
    LAUNCH_STRATEGIES.set(engine, strategy);
    return () => {
        if (LAUNCH_STRATEGIES.get(engine) !== strategy)
            return;
        if (previous)
            LAUNCH_STRATEGIES.set(engine, previous);
        else
            LAUNCH_STRATEGIES.delete(engine);
    };
}
function launchFlags(engine, options) {
    const strategy = launchStrategyFor(engine);
    const { model, effort } = options;
    const access = permissionFlags(engine, options.permissions);
    if (model === undefined && effort === undefined)
        return access;
    if (!strategy?.optionFlags)
        throw new LaunchError("invalid_argument", `${engine} cannot choose a model or effort`);
    if (model !== undefined && !isCliModel(model))
        throw new LaunchError("invalid_argument", "the model name is not allowed");
    if (effort !== undefined && !isCliEffort(engine, effort))
        throw new LaunchError("invalid_argument", `${engine} has no effort ${JSON.stringify(effort)}`);
    const flags = strategy.optionFlags(options);
    for (const flag of flags) {
        if (flag !== model && !SAFE_ARG.test(flag))
            throw new LaunchError("invalid_argument", `argument ${JSON.stringify(flag)} is not allowed`);
    }
    return [...flags, ...access];
}
/** Each CLI's own permission mode, dispatched through its launch strategy. */
export function permissionFlags(engine, mode) {
    const strategy = launchStrategyFor(engine);
    if (mode === undefined || !strategy?.permissionFlags)
        return [];
    if (engine === "claude" && mode === "auto")
        mode = "ask";
    if (!cliPermissionModes(engine).includes(mode))
        throw new LaunchError("invalid_argument", `${engine} has no permission mode ${JSON.stringify(mode)}`);
    return strategy.permissionFlags(mode);
}
/** The permission mode a terminal was launched with, read back from its argv (a client restart forgets it);
 * undefined when it was launched without one. */
export function launchedPermissions(engine, argv) {
    return cliPermissionModes(engine).find((mode) => {
        const flags = permissionFlags(engine, mode);
        return flags.length > 0 && argv.some((_, at) => flags.every((flag, index) => argv[at + index] === flag));
    });
}
/** The CLI arguments (without the executable). Dispatched through the harness launch strategy. */
export function cliArgs(engine, mode, ids = {}, options = {}) {
    const strategy = launchStrategyFor(engine);
    if (!strategy)
        throw new LaunchError("invalid_argument", `unknown engine ${String(engine)}`);
    if (mode === "fork") {
        if (!ids.forkFrom)
            throw new LaunchError("invalid_argument", "a fork needs the session to fork");
        assertSafeId(ids.forkFrom, "the session to fork");
    }
    const args = [...strategy.modeArgs(mode, ids)];
    for (const arg of args) {
        if (!SAFE_ARG.test(arg))
            throw new LaunchError("invalid_argument", `argument ${JSON.stringify(arg)} is not allowed`);
    }
    args.push(...launchFlags(engine, ids));
    if (strategy.startupFlags?.length)
        args.push(...strategy.startupFlags);
    if (ids.pluginDir !== undefined) {
        if (!strategy.acceptsPluginDir)
            throw new LaunchError("invalid_argument", "only Claude takes a plugin directory");
        args.push("--plugin-dir", validatePluginDir(ids.pluginDir, options.platform ?? process.platform));
    }
    return args;
}
/** Full argv for `terminal.run`. `executable` is what resolveCli returned.
 *
 * herdr-core 0.1.21 starts a `.cmd`/`.bat` shim directly, even from a path with
 * spaces (phase 0 spike, docs/verification/agent-mode-spike-20261115.md), so the
 * default is to pass the shim as argv[0]. Wrapping it in `cmd.exe /d /s /c`
 * (`wrapCmd: true`) is kept as a fallback: it works for paths without spaces and
 * breaks for paths with them, because cmd then splits the unquoted path. */
export function buildArgv(engine, mode, ids, executable, options = {}) {
    const platform = options.platform ?? process.platform;
    const env = options.env ?? process.env;
    if (!executable)
        throw new LaunchError("cli_not_found", `${engine} was not found`);
    const args = cliArgs(engine, mode, ids, { platform });
    if (isWindows(platform) && isCmdScript(executable)) {
        if (CMD_UNSAFE_PATH.test(executable)) {
            throw new LaunchError("unsafe_path", `${executable} contains characters cmd.exe would interpret`);
        }
        if (options.wrapCmd)
            return [envValue(env, "ComSpec", platform) ?? "cmd.exe", "/d", "/s", "/c", executable, ...args];
    }
    return [executable, ...args];
}
async function pluginComplete(dir) {
    for (const file of [path.join(".claude-plugin", "plugin.json"), path.join("hooks", "hooks.json"), path.join("hooks", "hook.mjs")]) {
        try {
            if (!(await stat(path.join(dir, file))).isFile())
                return false;
        }
        catch {
            return false;
        }
    }
    return true;
}
/** The working directory must be an absolute path to an existing directory. */
export async function validateCwd(cwd, options = {}) {
    const platform = options.platform ?? process.platform;
    const absolute = isWindows(platform) ? path.win32.isAbsolute(cwd) : path.posix.isAbsolute(cwd);
    if (typeof cwd !== "string" || !cwd || !absolute) {
        throw new LaunchError("invalid_cwd", "the working directory must be an absolute path");
    }
    if (cwd.includes("\0"))
        throw new LaunchError("invalid_cwd", "the working directory is not valid");
    let info;
    try {
        info = await stat(cwd);
    }
    catch {
        throw new LaunchError("invalid_cwd", `the working directory ${cwd} does not exist`);
    }
    if (!info.isDirectory())
        throw new LaunchError("invalid_cwd", `${cwd} is not a directory`);
    return path.resolve(cwd);
}
/** Labels stored on the herdr-core terminal so Agent mode can recognise its own
 * terminals after a restart (events.subscribe filters on `nexbot`).
 * When `ownership` is supplied, embeds full scope & launch provenance labels (P0-01 / R04). */
export function terminalLabels(engine, nativeId, ownership) {
    return {
        nexbot: "1",
        "nexbot.engine": engine,
        "nexbot.native": nativeId,
        ...(ownership?.scopeKey ? { "nexbot.scope": ownership.scopeKey } : {}),
        ...(ownership?.launchId ? { "nexbot.launchId": ownership.launchId } : {}),
    };
}
/** A readable, unique-enough terminal name. */
export function terminalName(engine, nativeId) {
    const slug = nativeId.toLowerCase().replace(/[^a-z0-9]/g, "").slice(0, 8) || "session";
    return `nexbot-${engine}-${slug}`;
}
const CONFIG_HOME_VARIABLES = {
    claude: { variable: "CLAUDE_CONFIG_DIR", fallback: ".claude" },
    codex: { variable: "CODEX_HOME", fallback: ".codex" },
    zcode: { variable: "ZCODE_CONFIG_DIR", fallback: ".zcode" },
    agy: { variable: "ANTIGRAVITY_CLI_CONFIG_DIR", fallback: ".gemini/antigravity-cli" },
};
/** The CLI keeps its sessions in a config home; when the user relocated it
 * (CLAUDE_CONFIG_DIR / CODEX_HOME), the terminal must see the same value even
 * though herdr-core may have been started from a different environment. The
 * default location is never forced, so the CLI keeps behaving as for the user. */
export function launchEnv(engine, options = {}) {
    const platform = options.platform ?? process.platform;
    const env = options.env ?? process.env;
    const { variable, fallback } = CONFIG_HOME_VARIABLES[engine];
    const configured = envValue(env, variable, platform)?.trim();
    if (!configured)
        return {};
    const pathApi = isWindows(platform) ? path.win32 : path.posix;
    const home = options.homedir ?? os.homedir();
    const normalize = (value) => {
        const resolved = pathApi.resolve(value);
        return isWindows(platform) ? resolved.toLowerCase() : resolved;
    };
    if (normalize(configured) === normalize(pathApi.join(home, fallback)))
        return {};
    return { [variable]: configured };
}
/** Everything `terminal.run` needs for one Agent mode terminal. */
export async function planLaunch(input, options = {}) {
    const cwd = await validateCwd(input.cwd, options);
    const executable = input.executable ?? (await resolveCli(input.engine, options));
    if (!executable)
        throw new LaunchError("cli_not_found", `${input.engine} was not found on PATH`);
    // Hooks are an extra: a plugin directory that is missing or incomplete just means no cards.
    const hooks = launchStrategyFor(input.engine)?.acceptsPluginDir && input.hooks && (await pluginComplete(input.hooks.pluginDir)) ? input.hooks : undefined;
    if (hooks) {
        for (const [name, value] of Object.entries({ node: hooks.node, pipe: hooks.pipe, token: hooks.token })) {
            // eslint-disable-next-line no-control-regex
            if (!value || /[\u0000-\u001f\u007f]/.test(value))
                throw new LaunchError("invalid_argument", `the hook ${name} is not valid`);
        }
    }
    const argv = buildArgv(input.engine, input.mode, {
        nativeId: input.nativeId,
        ...(input.forkFrom ? { forkFrom: input.forkFrom } : {}),
        ...(hooks ? { pluginDir: hooks.pluginDir } : {}),
        ...(input.model !== undefined ? { model: input.model } : {}),
        ...(input.effort !== undefined ? { effort: input.effort } : {}),
        ...(input.permissions !== undefined ? { permissions: input.permissions } : {}),
    }, executable, options);
    // A brand-new Codex session has no id until the CLI writes its transcript;
    // `key` (the Agent mode session id) keeps its terminal name unique meanwhile.
    const nativeId = input.nativeId ?? PENDING_NATIVE_ID;
    const platform = options.platform ?? process.platform;
    const sourceEnv = options.env ?? process.env;
    // Disable Claude Code's built-in prompt suggestion cache unless explicitly configured,
    // and always forward an explicit value so reused herdr-core daemons see it too.
    const claudePromptSuggestion = input.engine === "claude"
        ? (envValue(sourceEnv, "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", platform) ?? "false")
        : undefined;
    return {
        hooked: hooks !== undefined,
        argv,
        cwd,
        env: {
            ...launchEnv(input.engine, options),
            ...(claudePromptSuggestion !== undefined ? { CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION: claudePromptSuggestion } : {}),
            ...(hooks ? { NEXBOT_HOOK_NODE: hooks.node, NEXBOT_HOOK_PIPE: hooks.pipe, NEXBOT_HOOK_TOKEN: hooks.token } : {}),
        },
        name: terminalName(input.engine, input.key ?? input.nativeId ?? ""),
        labels: terminalLabels(input.engine, nativeId, input.scopeKey || input.launchId ? { scopeKey: input.scopeKey, launchId: input.launchId } : undefined),
    };
}
