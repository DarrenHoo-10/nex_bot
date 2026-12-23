// The PATH a process started now would get on Windows. An installer writes its folder into the user's (or the
// machine's) PATH in the registry; a process that was already running keeps the PATH it started with, so a CLI
// installed while NexBot runs would stay unseen until a restart. Looking for the CLIs again reads both values and
// adds the folders this process lacks, after the ones it has.
import { execFile } from "node:child_process";
import { stat } from "node:fs/promises";
import path from "node:path";
const USER_KEY = "HKCU\\Environment";
const MACHINE_KEY = "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment";
/** `%NAME%` references replaced by the environment's values (case-insensitive); unknown names stay as they are. */
export function expandWindowsVars(value, env) {
    return value.replace(/%([^%;]+)%/g, (whole, name) => {
        const key = Object.keys(env).find((entry) => entry.toLowerCase() === name.toLowerCase());
        const found = key ? env[key] : undefined;
        return found ?? whole;
    });
}
const folderKey = (entry) => entry.trim().replace(/^"(.*)"$/, "$1").replace(/[\\/]+$/, "").toLowerCase();
/**
 * Codex prefers pwsh.exe for Windows hooks. With Windows PowerShell 5.1 a
 * detached hook worker can keep the hook's output pipe open until timeout.
 * Return only a child PATH override: never forward the host environment to
 * the terminal service, or change how other engines resolve commands.
 */
export async function windowsCodexShellPath(base, launch = base, isFile = async (file) => (await stat(file)).isFile()) {
    const key = (env, name) => Object.keys(env).find(item => item.toUpperCase() === name);
    const root = (name) => base[key(base, name) ?? name];
    const pathKey = key(launch, "PATH") ?? key(base, "PATH") ?? "PATH";
    const current = launch[pathKey] ?? base[pathKey] ?? "";
    const folders = new Set();
    const add = (baseDir, ...parts) => {
        // Only known local install locations, never relative to the project or CODEX_HOME.
        if (baseDir && /^[a-z]:[\\/]/i.test(baseDir) && !/[;"\r\n]/.test(baseDir)) {
            folders.add(path.win32.join(baseDir, ...parts));
        }
    };
    add(root("PROGRAMW6432"), "PowerShell", "7");
    add(root("PROGRAMFILES"), "PowerShell", "7");
    add(root("LOCALAPPDATA"), "Programs", "PowerShell", "7");
    add(root("USERPROFILE"), ".cache", "codex-runtimes", "codex-primary-runtime", "dependencies", "native", "powershell");
    for (const folder of folders) {
        try {
            if (!await isFile(path.win32.join(folder, "pwsh.exe")))
                continue;
            if (current.split(";").some(entry => folderKey(entry) === folderKey(folder)))
                return {};
            // The session's nex shim and any user-installed pwsh keep precedence.
            return { [pathKey]: current ? current + ";" + folder : folder };
        }
        catch { /* Missing or inaccessible installation. Try the next location. */ }
    }
    return {};
}
/** `current` followed by each folder of `additions` it does not have yet (compared case-insensitively, ignoring a trailing slash). */
export function mergeWindowsPath(current, additions, env) {
    const entries = current.split(";").filter((entry) => entry.trim());
    const seen = new Set(entries.map(folderKey));
    for (const raw of additions) {
        for (const part of expandWindowsVars(raw, env).split(";")) {
            const entry = part.trim();
            if (!entry || !path.win32.isAbsolute(entry.replace(/^"(.*)"$/, "$1")) || seen.has(folderKey(entry)))
                continue;
            seen.add(folderKey(entry));
            entries.push(entry);
        }
    }
    return entries.join(";");
}
/** The `Path` value of `reg query` output, or null. */
export function registryPathValue(output) {
    const match = /^\s*Path\s+REG_(?:EXPAND_)?SZ\s+(.*)$/im.exec(output);
    return match ? match[1].trim() : null;
}
function queryPath(key, env) {
    const root = env.SystemRoot || env.SYSTEMROOT || "C:\\Windows";
    return new Promise((resolve) => {
        execFile(path.win32.join(root, "System32", "reg.exe"), ["query", key, "/v", "Path"], { windowsHide: true, timeout: 3000 }, (error, stdout) => {
            resolve(error ? null : registryPathValue(String(stdout)));
        });
    });
}
/** Adds the folders of the user's and the machine's registry PATH that `process.env.PATH` lacks. Never throws. */
export async function refreshWindowsPath(read = (key) => queryPath(key, process.env)) {
    const values = await Promise.all([USER_KEY, MACHINE_KEY].map(async (key) => read(key))).catch(() => []);
    const additions = values.filter((value) => typeof value === "string" && value.length > 0);
    if (!additions.length)
        return;
    process.env.PATH = mergeWindowsPath(process.env.PATH ?? "", additions, process.env);
}
