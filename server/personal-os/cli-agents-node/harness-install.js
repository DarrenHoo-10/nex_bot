import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { killCliTree, spawnCli } from "../../procs.ts";
// Only the device chooses the installer. Never take URLs, versions or argv from Core.
const installers = {
    codex: "https://chatgpt.com/codex/install",
    claude: "https://claude.ai/install",
    agy: "https://antigravity.google/cli/install",
};
export function canInstallHarness(engine, platform) {
    return Object.hasOwn(installers, engine) && (platform === "linux" || platform === "darwin" || platform === "win32")
        && (process.arch === "x64" || process.arch === "arm64");
}
export class HarnessInstallError extends Error {
}
const MAX_SCRIPT_BYTES = 1024 * 1024;
// Keep OS and network settings, not daemon credentials, shell startup overrides or installer flags.
const INSTALL_ENV = new Set([
    "HOME", "USER", "LOGNAME", "PATH", "SHELL", "LANG", "LC_ALL", "TMPDIR", "TMP", "TEMP", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
    "USERPROFILE", "USERNAME", "SYSTEMROOT", "WINDIR", "APPDATA", "LOCALAPPDATA", "COMSPEC", "PATHEXT", "PSMODULEPATH",
    "PROGRAMDATA", "PROGRAMFILES", "PROGRAMFILES(X86)", "PROCESSOR_ARCHITECTURE", "PROCESSOR_ARCHITEW6432",
    "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "ALL_PROXY", "SSL_CERT_FILE", "SSL_CERT_DIR", "CURL_CA_BUNDLE",
    "CODEX_HOME", "CLAUDE_CONFIG_DIR", "ANTIGRAVITY_CLI_CONFIG_DIR",
]);
async function run(file, args, env, signal) {
    signal.throwIfAborted();
    const child = spawnCli(file, args, { cwd: os.homedir(), env, stdio: "ignore" });
    return new Promise((resolve, reject) => {
        const stop = () => {
            void killCliTree(child, 1000).then(() => reject(signal.reason), reject);
        };
        signal.addEventListener("abort", stop, { once: true });
        child.once("error", (error) => {
            signal.removeEventListener("abort", stop);
            if (!signal.aborted)
                reject(error);
        });
        child.once("close", (code) => {
            signal.removeEventListener("abort", stop);
            if (!signal.aborted)
                resolve(code);
        });
    });
}
export async function installHarness(engine, sourceEnv, signal) {
    if (!canInstallHarness(engine, process.platform))
        throw new HarnessInstallError("该设备不支持自动安装此工具");
    const env = Object.fromEntries(Object.entries(sourceEnv).filter(([key]) => INSTALL_ENV.has(key.toUpperCase())));
    const windows = process.platform === "win32";
    const system = path.join(env.SystemRoot || env.SYSTEMROOT || "C:\\Windows", "System32");
    const curl = windows ? path.join(system, "curl.exe") : "/usr/bin/curl";
    const extension = windows ? ".ps1" : ".sh";
    const url = installers[engine] + extension;
    const dir = await mkdtemp(path.join(os.tmpdir(), "nexbot-harness-"));
    const script = path.join(dir, `install${extension}`);
    try {
        const code = await run(curl, [
            "-q", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--tlsv1.2", "--connect-timeout", "20",
            "--max-time", "60", "--max-filesize", String(MAX_SCRIPT_BYTES), "-o", script, url,
        ], env, signal).catch((error) => {
            if (signal.aborted)
                throw error;
            throw new HarnessInstallError("无法启动 curl，请检查设备环境");
        });
        if (code !== 0)
            throw new HarnessInstallError("安装脚本下载失败，请检查网络或代理");
        const { size } = await stat(script);
        if (!size || size > MAX_SCRIPT_BYTES)
            throw new HarnessInstallError("安装脚本大小异常");
        const body = (await readFile(script, "utf8")).trimStart();
        // Do not execute HTML/JSON error pages returned with a successful HTTP status.
        if (!(windows ? /^(?:\[CmdletBinding\(\)\]|param\s*\(|\$ErrorActionPreference\s*=)/i : /^#!\/bin\/(?:ba)?sh\s/).test(body)) {
            throw new HarnessInstallError("下载的安装脚本格式异常");
        }
        const shell = windows ? path.join(system, "WindowsPowerShell", "v1.0", "powershell.exe") : engine === "codex" ? "/bin/sh" : "/bin/bash";
        const args = windows ? ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", script] : [script];
        const exit = await run(shell, args, engine === "codex" ? { ...env, CODEX_NON_INTERACTIVE: "1" } : env, signal);
        if (exit !== 0)
            throw new HarnessInstallError(`安装失败（退出码 ${exit ?? "未知"}）`);
    }
    finally {
        await rm(dir, { recursive: true, force: true }).catch(() => { });
    }
}
