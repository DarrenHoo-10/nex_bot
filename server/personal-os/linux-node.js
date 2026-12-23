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
import { createServer } from "node:net";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { execFile, spawn, spawnSync } from "node:child_process";
import { chmodSync, createWriteStream, existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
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
    try {
        return readFileSync(path.join(directory, "..", "VERSION"), "utf8").trim() || "dev";
    }
    catch {
        return "dev";
    }
}
export function nodePaths(env = process.env, home = os.homedir()) {
    const base = env.NEXBOT_NODE_HOME?.trim() || path.join(home, ".local", "share", "nexbot-node");
    const data = path.join(base, "data");
    return { base, data, keyFile: path.join(data, "key"), machineIdFile: path.join(data, "machine-id"), stateFile: path.join(base, "state.json"), serviceFile: path.join(base, "service.json") };
}
/** Stable per-installation UUID kept across logout/re-pair so Core reuses the same device_id. */
export function loadMachineId(paths) {
    if (existsSync(paths.machineIdFile)) {
        const saved = readFileSync(paths.machineIdFile, "utf8").trim();
        if (saved.length >= 8 && saved.length <= 256)
            return saved;
    }
    mkdirSync(paths.data, { recursive: true, mode: 0o700 });
    const next = randomUUID();
    writeFileSync(paths.machineIdFile, next + "\n", { mode: 0o600 });
    return next;
}
/** The 32-byte key the pairing records are sealed with, readable by this user only. */
export function loadKey(paths, create) {
    if (existsSync(paths.keyFile)) {
        const key = Buffer.from(readFileSync(paths.keyFile, "utf8").trim(), "base64");
        if (key.length !== 32)
            throw new Error(`密钥文件已损坏：${paths.keyFile}`);
        return key;
    }
    if (!create)
        return undefined;
    mkdirSync(paths.data, { recursive: true, mode: 0o700 });
    const key = randomBytes(32);
    writeFileSync(paths.keyFile, key.toString("base64") + "\n", { mode: 0o600, flag: "wx" });
    return key;
}
function pairingOf(paths) {
    const key = loadKey(paths, false);
    if (!key)
        return undefined;
    for (const [id, kind] of [[CONFIG_RECORD, "config"], [PAIRING_RECORD, "pending"]]) {
        const value = readClientSecret(paths.data, key, id);
        if (value && typeof value.origin === "string" && typeof value.token === "string")
            return { kind, pairing: { origin: value.origin, token: value.token } };
    }
    return undefined;
}
/** A Core address the node accepts: HTTPS, or HTTP on a private network (as DeviceNode.configure requires). */
export function coreOrigin(value) {
    let url;
    try {
        url = new URL(value);
    }
    catch {
        throw new Error(`Core 地址无效：${value}`);
    }
    const privateHost = url.hostname === "localhost" || /^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(url.hostname);
    if (url.username || url.password || (url.protocol !== "https:" && !(url.protocol === "http:" && privateHost)))
        throw new Error("Core 地址须为 HTTPS 或内网 HTTP");
    return url.origin;
}
// ---------------------------------------------------------------------------
// The login shell's environment (PATH, proxies, nvm …), as on the Mac executor.
const shQuote = (value) => `'${value.replace(/'/g, `'\\''`)}'`;
/** The NAME=value pairs between the markers, or undefined when the markers are missing or nothing parsed. */
export function parseLoginEnv(output, start, end) {
    const from = output.lastIndexOf(start);
    if (from < 0)
        return undefined;
    const to = output.indexOf(end, from + start.length);
    if (to < 0)
        return undefined;
    const env = {};
    for (const entry of output.slice(from + start.length, to).split("\0")) {
        const at = entry.indexOf("=");
        if (at <= 0)
            continue;
        const name = entry.slice(0, at);
        if (ENV_NAME.test(name) && !LOGIN_ENV_SKIP.has(name))
            env[name] = entry.slice(at + 1);
    }
    return Object.keys(env).length ? env : undefined;
}
/**
 * `$SHELL -l -i -c` prints its environment with NUL separators between two random markers, so output from rc files
 * cannot corrupt it. Falls back to `fallback` when the shell fails, prints too much or takes over 10 s. A systemd
 * service starts with a bare environment, and the agents and commands it runs need the user's PATH.
 */
export function captureLoginEnv(options) {
    const { fallback, log = () => { } } = options;
    const fail = (reason) => { log(`login shell environment unavailable (${reason}); using the service environment`); return { env: { ...fallback }, source: "fallback" }; };
    let userShell;
    try {
        userShell = os.userInfo().shell ?? undefined;
    }
    catch { /* no passwd entry */ }
    const shell = options.shell || fallback.SHELL || userShell || "/bin/sh";
    if (!path.posix.isAbsolute(shell) || shell.includes("\0"))
        return Promise.resolve(fail("no usable shell"));
    const nonce = options.nonce ?? randomBytes(8).toString("hex");
    const start = `NEXBOT_ENV_START_${nonce}`, end = `NEXBOT_ENV_END_${nonce}`;
    const printer = "process.stdout.write(Object.entries(process.env).map(([k,v])=>k+'='+v).join(String.fromCharCode(0)))";
    const script = `printf %s ${start}; ${shQuote(options.nodePath ?? process.execPath)} -e ${shQuote(printer)}; printf %s ${end}`;
    const spawnImpl = options.spawnImpl ?? ((command, args, spawnOptions) => spawn(command, args, spawnOptions));
    return new Promise((resolve) => {
        let settled = false, size = 0, child;
        const chunks = [];
        const done = (value) => { if (settled)
            return; settled = true; clearTimeout(timer); resolve(value); };
        const kill = () => { try {
            if (child.pid)
                process.kill(-child.pid, "SIGKILL");
        }
        catch {
            try {
                child.kill("SIGKILL");
            }
            catch { /* gone */ }
        } };
        try {
            child = spawnImpl(shell, ["-l", "-i", "-c", script], { stdio: ["ignore", "pipe", "ignore"], detached: true, env: { ...fallback } });
        }
        catch {
            resolve(fail("could not start the shell"));
            return;
        }
        const timer = setTimeout(() => { kill(); done(fail("timed out")); }, options.timeoutMs ?? LOGIN_ENV_TIMEOUT_MS);
        timer.unref?.();
        child.once("error", () => done(fail("could not start the shell")));
        child.stdout?.on("data", (chunk) => {
            size += chunk.length;
            if (size > LOGIN_ENV_MAX_BYTES) {
                kill();
                done(fail("too much output"));
                return;
            }
            chunks.push(chunk);
        });
        child.once("close", () => {
            const parsed = parseLoginEnv(Buffer.concat(chunks).toString("utf8"), start, end);
            if (!parsed) {
                done(fail("unexpected output"));
                return;
            }
            log(`login shell environment captured (${Object.keys(parsed).length} variables)`);
            done({ env: { ...fallback, ...parsed }, source: "login-shell" });
        });
    });
}
export function parseArgs(argv) {
    const [command = "help", ...rest] = argv;
    const flags = {};
    for (let index = 0; index < rest.length; index++) {
        const argument = rest[index];
        if (!argument.startsWith("--"))
            throw new Error(`未知参数：${argument}`);
        const [name, inline] = argument.slice(2).split(/=(.*)/s, 2);
        if (inline !== undefined)
            flags[name] = inline;
        else if (["core", "code", "name", "lease", "seq", "max", "idle"].includes(name)) {
            const value = rest[index + 1];
            if (value === undefined || value.startsWith("--"))
                throw new Error(`--${name} 缺少取值`);
            flags[name] = value;
            index++;
        }
        else
            flags[name] = true;
    }
    return { command, flags };
}
function readService(paths) {
    try {
        const value = JSON.parse(readFileSync(paths.serviceFile, "utf8"));
        if ((value.scope === "system" || value.scope === "user") && typeof value.unit === "string" && /^[A-Za-z0-9@._-]+\.service$/.test(value.unit))
            return { scope: value.scope, unit: value.unit };
    }
    catch { /* not installed as a service */ }
    return { scope: "none" };
}
const systemctlArgs = (service, ...args) => service.scope === "user" ? ["--user", ...args] : args;
function serviceActive(service) {
    if (service.scope === "none" || !service.unit)
        return undefined;
    const result = spawnSync("systemctl", systemctlArgs(service, "is-active", service.unit), { encoding: "utf8" });
    return result.stdout?.trim() === "active";
}
function controlService(service, actions, print) {
    if (service.scope === "none" || !service.unit) {
        print("节点没有作为服务安装，直接停止或启动 `nexbot-node run` 即可");
        return false;
    }
    for (const action of actions) {
        const result = spawnSync("systemctl", systemctlArgs(service, action, service.unit), { stdio: "inherit" });
        if (result.status !== 0) {
            print(service.scope === "system" ? `需要管理员权限，请执行：sudo systemctl ${action} ${service.unit}` : `systemctl --user ${action} ${service.unit} 失败`);
            return false;
        }
    }
    return true;
}
async function pair(flags, io) {
    if (typeof flags.core !== "string" || typeof flags.code !== "string")
        throw new Error("用法：nexbot-node pair --core <Core 地址> --code <配对码> [--name <设备名>]");
    const origin = coreOrigin(flags.core);
    const paths = nodePaths(io.env);
    if (pairingOf(paths) && flags.force !== true)
        throw new Error("这台机器已经配对；要换账号先执行 nexbot-node logout");
    const name = typeof flags.name === "string" && flags.name.trim() ? flags.name.trim().slice(0, 80) : os.hostname();
    const machineId = loadMachineId(paths);
    const response = await io.fetch(`${origin}/api/devices/claim`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ code: flags.code, name, machineId }), redirect: "error", signal: AbortSignal.timeout(20_000) });
    const result = await response.json().catch(() => ({}));
    if (!response.ok || typeof result.token !== "string")
        throw new Error(typeof result.error === "string" ? result.error : `配对失败（HTTP ${response.status}）`);
    const key = loadKey(paths, true);
    deleteClientSecrets(paths.data, [CONFIG_RECORD]);
    writeClientSecret(paths.data, key, PAIRING_RECORD, { origin, token: result.token });
    io.out(`已配对：${name}`);
}
function status(flags, io) {
    const paths = nodePaths(io.env);
    const paired = pairingOf(paths);
    if (flags.quiet === true)
        return paired ? 0 : EXIT_NOT_PAIRED;
    const service = readService(paths);
    let state = {};
    try {
        state = JSON.parse(readFileSync(paths.stateFile, "utf8"));
    }
    catch { /* never ran */ }
    const active = serviceActive(service);
    io.out(`版本　　${nodeVersion()}`);
    io.out(`配对　　${paired ? paired.pairing.origin : "未配对"}`);
    io.out(`服务　　${service.unit ? `${service.unit}（${active ? "运行中" : "已停止"}）` : "未安装服务"}`);
    if (active !== false && state.status)
        io.out(`连接　　${state.status}`);
    if (active !== false && state.agent) {
        const engines = (state.agent.engines ?? []).map((entry) => entry.version ? `${entry.engine} ${entry.version}` : entry.engine).filter(Boolean);
        io.out(`NexAgent ${state.agent.hc === "ready" ? "就绪" : state.agent.hc === "error" ? `不可用：${state.agent.hcError ?? ""}` : "启动中"}${engines.length ? ` · ${engines.join("、")}` : ""}`);
    }
    return paired ? 0 : EXIT_NOT_PAIRED;
}
/** Asks Core to remove this device, over the device's own connection. Resolves true once Core closed it. */
function revokeRemotely(pairing) {
    const endpoint = new URL(pairing.origin);
    endpoint.protocol = endpoint.protocol === "https:" ? "wss:" : "ws:";
    endpoint.pathname = "/dcp/v1/connect";
    return new Promise((resolve) => {
        let sent = false;
        const socket = new WebSocket(endpoint, { headers: { Authorization: `Bearer ${pairing.token}` }, handshakeTimeout: 10_000 });
        const timer = setTimeout(() => { socket.terminate(); resolve(false); }, 15_000);
        socket.on("open", () => { socket.send(JSON.stringify({ type: "revoke" })); sent = true; });
        socket.on("error", () => { });
        socket.on("close", () => { clearTimeout(timer); resolve(sent); });
    });
}
async function logout(io) {
    const paths = nodePaths(io.env);
    const service = readService(paths);
    if (serviceActive(service))
        controlService(service, ["stop"], io.err);
    if (service.unit)
        spawnSync("systemctl", systemctlArgs(service, "disable", service.unit), { stdio: "ignore" });
    const paired = pairingOf(paths);
    if (!paired) {
        io.out("这台机器没有配对");
        return;
    }
    const removed = await revokeRemotely(paired.pairing).catch(() => false);
    deleteClientSecrets(paths.data, [CONFIG_RECORD, PAIRING_RECORD]);
    io.out(removed ? "已退出，设备已从 NexBot 移除" : "已删除本机凭据；Core 暂时连不上，请在 NexBot「设备」里删除这台机器");
}
/** Node and the hooks plugin through the `current` link, so terminals started now keep working after an update. */
function stableRuntime(paths) {
    const current = path.join(paths.base, "current");
    const node = path.join(current, "node", "bin", "node"), plugin = path.join(current, "cli-agents-plugin");
    return { ...(existsSync(node) ? { hookNode: node } : {}), ...(existsSync(path.join(plugin, ".claude-plugin", "plugin.json")) ? { pluginDir: plugin } : {}) };
}
const SEMVER_RE = /^\d+\.\d+\.\d+$/;
const SHA256_RE = /^[0-9a-f]{64}$/;
const FILE_NAME_RE = /^[A-Za-z0-9._-]+$/;
function linuxUpdatePlatform(arch = process.arch) {
    if (arch === "x64")
        return "linux-x64";
    if (arch === "arm64")
        return "linux-arm64";
    return undefined;
}
function execFileAsync(command, args, timeoutMs = 120_000) {
    return new Promise((resolve, reject) => {
        execFile(command, args, { encoding: "utf8", timeout: timeoutMs, maxBuffer: 4 * 1024 * 1024 }, (err, stdout, stderr) => {
            if (err) {
                const msg = (stderr || stdout || err.message || "命令执行失败").trim();
                reject(Object.assign(new Error(msg.slice(0, 512)), { output: `${stdout || ""}\n${stderr || ""}`.trim().slice(-8192) }));
                return;
            }
            resolve({ stdout: stdout ?? "", stderr: stderr ?? "" });
        });
    });
}
function atomicSwitchSymlink(linkPath, target) {
    const tmpLink = `${linkPath}.tmp-${process.pid}-${randomBytes(4).toString("hex")}`;
    try {
        symlinkSync(target, tmpLink);
        renameSync(tmpLink, linkPath);
    }
    catch (error) {
        try {
            rmSync(tmpLink, { force: true });
        }
        catch { /* ignore */ }
        throw error;
    }
}
export async function performLinuxNodeSelfUpgrade(options) {
    const { origin, paths, currentVersion, report = () => { } } = options;
    const fetchImpl = options.fetchImpl ?? fetch;
    const platform = linuxUpdatePlatform(options.arch);
    if (!platform)
        throw new Error(`不支持的 CPU 架构：${options.arch ?? process.arch}`);
    report({ phase: "checking", previousVersion: currentVersion });
    const checkUrl = `${origin}/api/client/update?platform=${encodeURIComponent(platform)}&version=${encodeURIComponent(currentVersion)}`;
    const checkRes = await fetchImpl(checkUrl, { redirect: "error", signal: AbortSignal.timeout(20_000) });
    if (!checkRes.ok) {
        await checkRes.body?.cancel?.().catch(() => { });
        throw new Error(`检查更新失败（HTTP ${checkRes.status}）`);
    }
    const offer = (await checkRes.json());
    if (offer.available !== true) {
        report({ phase: "succeeded", previousVersion: currentVersion, targetVersion: currentVersion, progress: 1 });
        return { upgraded: false, version: currentVersion };
    }
    const version = typeof offer.version === "string" ? offer.version.trim() : "";
    const file = typeof offer.file === "string" ? offer.file.trim() : "";
    const sha256 = typeof offer.sha256 === "string" ? offer.sha256.trim().toLowerCase() : "";
    const size = typeof offer.size === "number" ? offer.size : 0;
    const url = typeof offer.url === "string" ? offer.url.trim() : "";
    if (!SEMVER_RE.test(version) ||
        !FILE_NAME_RE.test(file) ||
        !SHA256_RE.test(sha256) ||
        !Number.isSafeInteger(size) ||
        size < 1 ||
        !(url.startsWith(`${origin}/api/client/installer/linux-`) || url.startsWith("https://"))) {
        throw new Error("Core 返回的更新信息无效");
    }
    const versionsDir = path.join(paths.base, "versions");
    mkdirSync(versionsDir, { recursive: true, mode: 0o700 });
    const nonce = `${process.pid}-${randomBytes(4).toString("hex")}`;
    const workDir = path.join(versionsDir, `.upgrade-${nonce}`);
    const archivePath = path.join(workDir, file);
    const stageDir = path.join(versionsDir, `.incoming-${nonce}`);
    mkdirSync(workDir, { recursive: true, mode: 0o700 });
    try {
        report({ phase: "downloading", previousVersion: currentVersion, targetVersion: version, progress: 0 });
        const dlRes = await fetchImpl(url, { redirect: "error", signal: AbortSignal.timeout(10 * 60_000) });
        if (!dlRes.ok || !dlRes.body) {
            await dlRes.body?.cancel?.().catch(() => { });
            throw new Error(`下载安装包失败（HTTP ${dlRes.status}）`);
        }
        const digest = createHash("sha256");
        const out = createWriteStream(archivePath, { mode: 0o600 });
        let writeErr = null;
        out.on("error", (err) => { writeErr = err; });
        const reader = dlRes.body.getReader();
        let received = 0;
        let lastReported = 0;
        try {
            while (true) {
                const next = await reader.read();
                if (next.done)
                    break;
                const chunk = next.value;
                if (!chunk || !chunk.byteLength)
                    continue;
                received += chunk.byteLength;
                if (received > size)
                    throw new Error("安装包大小与校验信息不符");
                digest.update(chunk);
                if (writeErr)
                    throw writeErr;
                if (!out.write(chunk)) {
                    await new Promise((resolve, reject) => {
                        const onDrain = () => { out.off("error", onErr); resolve(); };
                        const onErr = (e) => { out.off("drain", onDrain); reject(e); };
                        out.once("drain", onDrain);
                        out.once("error", onErr);
                    });
                }
                if (received - lastReported >= Math.max(64 * 1024, Math.floor(size / 25)) || received === size) {
                    lastReported = received;
                    report({ phase: "downloading", previousVersion: currentVersion, targetVersion: version, progress: Math.min(1, received / size) });
                }
            }
            await new Promise((resolve, reject) => {
                if (writeErr) {
                    reject(writeErr);
                    return;
                }
                out.once("error", reject);
                out.once("finish", () => resolve());
                out.end();
            });
        }
        catch (error) {
            try {
                await reader.cancel();
            }
            catch { /* ignore */ }
            try {
                out.destroy();
            }
            catch { /* ignore */ }
            throw error;
        }
        finally {
            try {
                reader.releaseLock();
            }
            catch { /* ignore */ }
        }
        if (received !== size || digest.digest("hex") !== sha256) {
            throw new Error("安装包 SHA-256 校验失败");
        }
        report({ phase: "installing", previousVersion: currentVersion, targetVersion: version, progress: 1 });
        mkdirSync(stageDir, { recursive: true, mode: 0o755 });
        await execFileAsync("tar", ["-xzf", archivePath, "-C", stageDir, "--no-same-owner"], 120_000);
        for (const rel of ["node/bin/node", "herdr-core/herdr-core", "tokendance-collector/tokendance-collector"]) {
            const full = path.join(stageDir, rel);
            if (existsSync(full))
                chmodSync(full, 0o755);
        }
        if (!existsSync(path.join(stageDir, "node", "bin", "node")) || !existsSync(path.join(stageDir, "client-node", "nexbot-node.js"))) {
            throw new Error("安装包内容不完整");
        }
        const targetDir = path.join(versionsDir, version);
        if (existsSync(targetDir))
            rmSync(targetDir, { recursive: true, force: true });
        renameSync(stageDir, targetDir);
        atomicSwitchSymlink(path.join(paths.base, "current"), path.join("versions", version));
        // Keep the two most recent older versions alive for any running herdr-core terminals (matching linux-install.ts).
        try {
            const oldVersions = readdirSync(versionsDir, { withFileTypes: true })
                .filter((entry) => entry.isDirectory() && entry.name !== version && SEMVER_RE.test(entry.name))
                .map((entry) => ({
                name: entry.name,
                mtimeMs: (() => { try {
                    return statSync(path.join(versionsDir, entry.name)).mtimeMs;
                }
                catch {
                    return 0;
                } })(),
            }))
                .sort((a, b) => b.mtimeMs - a.mtimeMs);
            for (const stale of oldVersions.slice(2)) {
                rmSync(path.join(versionsDir, stale.name), { recursive: true, force: true });
            }
        }
        catch { /* best-effort cleanup */ }
        report({ phase: "restarting", previousVersion: currentVersion, targetVersion: version, progress: 1 });
        return { upgraded: true, version };
    }
    finally {
        try {
            rmSync(workDir, { recursive: true, force: true });
        }
        catch { /* ignore */ }
        try {
            rmSync(stageDir, { recursive: true, force: true });
        }
        catch { /* ignore */ }
    }
}
async function run(io) {
    // A Linux abstract-domain socket is an exclusive per-install lock. The kernel releases it
    // even on SIGKILL; there is no stale pidfile to unlink while another hold starts a node.
    const paths = nodePaths(io.env);
    mkdirSync(paths.base, { recursive: true, mode: 0o700 });
    const key = createHash("sha256").update(realpathSync(paths.base)).digest("hex");
    const lock = createServer(socket => socket.destroy());
    try {
        await new Promise((resolve, reject) => {
            lock.once("error", reject);
            lock.listen(`\0nexbot-node-${key}`, () => { lock.off("error", reject); resolve(); });
        });
    }
    catch (err) {
        if (err.code === "EADDRINUSE") {
            io.err("节点已在运行");
            return 0;
        }
        throw err;
    }
    let respawnAfterUnlock = false;
    try {
        return await runLocked(io, { requestRespawn: () => { respawnAfterUnlock = true; } });
    }
    finally {
        lock.close();
        if (respawnAfterUnlock) {
            const nextNode = path.join(paths.base, "current", "node", "bin", "node");
            const nextEntry = path.join(paths.base, "current", "client-node", "nexbot-node.js");
            if (existsSync(nextNode) && existsSync(nextEntry)) {
                const child = spawn(nextNode, [nextEntry, "run"], { detached: true, stdio: "ignore", env: io.env });
                child.on("error", () => { });
                child.unref();
            }
        }
    }
}
async function runLocked(io, hooks = {}) {
    if (process.getuid?.() === 0 && io.env.NEXBOT_NODE_ALLOW_ROOT !== "1")
        throw new Error("节点不能以 root 运行；安装脚本会为它准备一个普通用户");
    const paths = nodePaths(io.env);
    const paired = pairingOf(paths);
    if (!paired) {
        io.err("这台机器还没有配对：请在 NexBot 或 NexAgent 里让 AI 把它接入");
        return EXIT_NOT_PAIRED;
    }
    const key = loadKey(paths, false);
    const login = await captureLoginEnv({ fallback: io.env, log: (line) => io.err(`[nexbot-node] ${line}`) });
    // Commands NexBot runs here (device.exec) and the agents NexAgent starts both get the login shell's PATH and proxies.
    for (const [name, value] of Object.entries(login.env))
        if (value !== undefined)
            process.env[name] = value;
    const currentVersion = nodeVersion();
    const service = readService(paths);
    const updatePlatform = linuxUpdatePlatform();
    const standardInstall = SEMVER_RE.test(currentVersion) && existsSync(path.join(paths.base, "current"));
    const nexbotInfo = () => ({
        version: currentVersion,
        installKind: "linux-node",
        ...(updatePlatform ? { updatePlatform } : {}),
        canRemoteUpgrade: Boolean(updatePlatform && standardInstall),
        ...(!(updatePlatform && standardInstall)
            ? { cannotUpgradeReason: !updatePlatform ? `不支持的架构 (${process.arch})` : "非标准安装目录，请手动运行更新命令" }
            : {}),
        ...(service.unit ? { serviceUnit: service.unit } : {}),
        serviceScope: service.scope,
        runtimeMode: service.scope === "none" ? "daemon" : "service",
    });
    let stopResolve;
    const stopPromise = new Promise((resolve) => {
        stopResolve = resolve;
        process.once("SIGTERM", resolve);
        process.once("SIGINT", resolve);
    });
    let upgrading = false;
    let lastState = "", lastStatus = "";
    let runtime;
    const writeState = () => {
        const state = runtime?.node.publicState();
        if (!state)
            return;
        const snapshot = { version: currentVersion, pid: process.pid, status: state.status, connected: state.connected, deviceId: state.deviceId, origin: state.origin, agent: state.cliAgents ? { hc: state.cliAgents.hc, hcError: state.cliAgents.hcError, engines: state.cliAgents.engines } : undefined };
        const json = JSON.stringify(snapshot);
        if (json === lastState)
            return;
        lastState = json;
        if (state.status !== lastStatus) {
            lastStatus = state.status;
            io.err(`[nexbot-node] ${state.status}`);
        }
        try {
            const temporary = `${paths.stateFile}.${process.pid}.tmp`;
            writeFileSync(temporary, JSON.stringify({ ...snapshot, updatedAt: Date.now() }) + "\n", { mode: 0o600 });
            renameSync(temporary, paths.stateFile);
        }
        catch { /* status only */ }
    };
    runtime = createClientNode(paths.data, key, writeState, undefined, {
        autoConnect: false,
        machineId: loadMachineId(paths),
        nexbot: nexbotInfo,
        onNexBotUpgrade: async (_req, report) => {
            if (upgrading)
                return;
            if (!updatePlatform || !standardInstall) {
                report({ phase: "failed", previousVersion: currentVersion, error: "非标准安装目录，请手动运行更新命令" });
                return;
            }
            upgrading = true;
            try {
                const result = await performLinuxNodeSelfUpgrade({
                    origin: paired.pairing.origin,
                    paths,
                    currentVersion,
                    fetchImpl: io.fetch,
                    report,
                });
                if (!result.upgraded)
                    return;
                io.err(`[nexbot-node] 已安装 ${result.version}，准备后台重启`);
                // Flush the `restarting` DCP status frame before closing the socket.
                await new Promise((resolve) => setTimeout(resolve, 300));
                if (service.scope === "none")
                    hooks.requestRespawn?.();
                stopResolve?.();
            }
            catch (error) {
                const output = error && typeof error === "object" && "output" in error && typeof error.output === "string"
                    ? error.output
                    : undefined;
                report({
                    phase: "failed",
                    previousVersion: currentVersion,
                    error: error instanceof Error && error.message ? error.message : "后台升级失败",
                    ...(output ? { output } : {}),
                });
            }
            finally {
                upgrading = false;
            }
        },
        cliAgents: { nativeNex: true, env: { ...process.env }, ...stableRuntime(paths) },
    });
    const { node } = runtime;
    const onWakeSignal = () => {
        io.err("[nexbot-node] 收到唤醒信号，检查并重连 Core");
        node.reconnectNow();
    };
    if (process.platform !== "win32")
        process.on("SIGUSR1", onWakeSignal);
    if (paired.kind === "pending") {
        node.configure({ origin: paired.pairing.origin, token: paired.pairing.token, root: os.homedir(), exec: true, computer: false, cliAgents: true });
        deleteClientSecrets(paths.data, [PAIRING_RECORD]);
    }
    else
        node.connect();
    writeState();
    io.err(`[nexbot-node] ${currentVersion} 已启动，Core ${paired.pairing.origin}`);
    const keepAlive = setInterval(writeState, 30_000);
    await stopPromise;
    if (process.platform !== "win32")
        process.off("SIGUSR1", onWakeSignal);
    clearInterval(keepAlive);
    await runtime.close();
    io.err("[nexbot-node] 已停止");
    return 0;
}
function isPidAlive(pid) {
    if (!Number.isInteger(pid) || pid <= 0)
        return false;
    try {
        process.kill(pid, 0);
        return true;
    }
    catch {
        return false;
    }
}
function readNodeState(paths) {
    try {
        return JSON.parse(readFileSync(paths.stateFile, "utf8"));
    }
    catch {
        return {};
    }
}
async function hold(flags, io) {
    const paths = nodePaths(io.env);
    const paired = pairingOf(paths);
    if (!paired) {
        io.err("这台机器还没有配对");
        return EXIT_NOT_PAIRED;
    }
    const leaseId = typeof flags.lease === "string" && flags.lease.trim() ? flags.lease.trim() : randomUUID();
    const maxSec = Math.min(750, Math.max(30, Number(flags.max ?? 660) || 660));
    const idleSec = Math.min(600, Math.max(30, Number(flags.idle ?? 180) || 180));
    const leaseSeq = Number(flags.seq ?? 0);
    if (!/^[0-9a-f-]{36}$/.test(leaseId) || !Number.isSafeInteger(leaseSeq) || leaseSeq < 0 ||
        !Number.isInteger(maxSec) || !Number.isInteger(idleSec))
        throw new Error("保活租约参数无效");
    // Only Core may decide handover. Starting a late hold must never evict a newer one.
    const wakeNode = () => {
        const { pid } = readNodeState(paths);
        if (pid && isPidAlive(pid)) {
            try {
                const argv = readFileSync(`/proc/${pid}/cmdline`, "utf8").split("\0");
                if (argv[2] === "run" && argv[1] && path.basename(argv[1]) === path.basename(process.argv[1])) {
                    process.kill(pid, "SIGUSR1");
                    return;
                }
            }
            catch { /* A stale PID is not a reason to signal an unrelated process. */ }
        }
        const entry = process.argv[1];
        if (!entry)
            return;
        const child = spawn(process.execPath, [entry, "run"], { detached: true, stdio: "ignore", env: io.env });
        child.on("error", () => io.err("[hold] 无法拉起节点"));
        child.unref();
    };
    wakeNode();
    let offlinePolls = 0;
    const startedAt = Date.now();
    let lastActiveAt = startedAt;
    let lastHeartbeatAt = 0;
    let stopped = false;
    const stop = () => { stopped = true; };
    process.once("SIGTERM", stop);
    process.once("SIGINT", stop);
    io.out(`[hold] start lease=${leaseId} max=${maxSec}s idle=${idleSec}s`);
    try {
        while (!stopped) {
            const elapsedSec = Math.floor((Date.now() - startedAt) / 1000);
            if (elapsedSec >= maxSec) {
                io.out(`[hold] reached max=${maxSec}s, exiting cleanly`);
                break;
            }
            let online = readNodeState(paths).connected === true;
            let active = false;
            let shouldRelease = false;
            try {
                const res = await io.fetch(`${paired.pairing.origin}/api/devices/hold-status?lease=${encodeURIComponent(leaseId)}&startedAt=${startedAt}&seq=${leaseSeq}`, {
                    headers: { Authorization: `Bearer ${paired.pairing.token}` },
                    redirect: "error", signal: AbortSignal.timeout(8_000),
                });
                if (res.status === 401) {
                    io.err("[hold] 设备凭据已失效 (401)，停止保活");
                    return EXIT_NOT_PAIRED;
                }
                if (res.ok) {
                    const data = await res.json();
                    online = data.online === true;
                    active = data.active === true;
                    shouldRelease = data.release === true;
                    offlinePolls = data.online === false ? offlinePolls + 1 : 0;
                    if (!shouldRelease && offlinePolls >= 2) {
                        wakeNode();
                        offlinePolls = 0;
                    }
                }
            }
            catch { /* transient network error; fall back to local state */ }
            if (shouldRelease) {
                io.out("[hold] release requested by Core, exiting cleanly");
                break;
            }
            if (active)
                lastActiveAt = Date.now();
            const idleElapsedSec = Math.floor((Date.now() - lastActiveAt) / 1000);
            if (idleElapsedSec >= idleSec) {
                io.out(`[hold] idle ${idleElapsedSec}s >= ${idleSec}s, exiting to sleep`);
                break;
            }
            if (Date.now() - lastHeartbeatAt >= 30_000) {
                lastHeartbeatAt = Date.now();
                io.out(`[hold] alive elapsed=${elapsedSec}s online=${online} active=${active} idle=${idleElapsedSec}s`);
            }
            await new Promise((resolve) => setTimeout(resolve, 10_000));
        }
    }
    finally {
        process.off("SIGTERM", stop);
        process.off("SIGINT", stop);
    }
    return 0;
}
const HELP = `nexbot-node <命令>
  status           查看配对、服务和连接状态
  logout            退出并把这台机器从 NexBot 移除
  update            显示更新命令
  device-id         输出本机 machine-id（用于关联外部 Bot）
  hold [--lease ID] [--seq 序号] [--max 秒] [--idle 秒]  前台托举保活，防止云电脑休眠
  pair --core <地址> --code <配对码> [--name <设备名>]
  run               前台运行（systemd 服务调用）`;
export async function main(argv, io = { out: (line) => console.log(line), err: (line) => console.error(line), env: process.env, fetch }) {
    const { command, flags } = parseArgs(argv);
    const paths = nodePaths(io.env);
    switch (command) {
        case "run": return run(io);
        case "hold": return hold(flags, io);
        case "device-id":
            io.out(loadMachineId(paths));
            return 0;
        case "pair":
            await pair(flags, io);
            return 0;
        case "status": return status(flags, io);
        case "logout":
            await logout(io);
            return 0;
        case "update": {
            const paired = pairingOf(paths);
            if (!paired)
                throw new Error("这台机器还没有配对");
            const sudo = readService(paths).scope === "system" ? "sudo " : "";
            io.out(`curl -fsSL ${shQuote(paired.pairing.origin + LINUX_INSTALL_PATH)} | ${sudo}sh`);
            return 0;
        }
        case "version":
        case "--version":
            io.out(nodeVersion());
            return 0;
        case "help":
        case "--help":
            io.out(HELP);
            return 0;
        default:
            io.err(HELP);
            return 2;
    }
}
if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
    main(process.argv.slice(2)).then((code) => process.exit(code), (error) => { console.error(`nexbot-node: ${error instanceof Error ? error.message : String(error)}`); process.exit(1); });
}
