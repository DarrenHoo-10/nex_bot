// Safe `hooks.UserPromptSubmit` merger and cleaner for Claude Code (`settings.json`)
// and Codex (`hooks.json`).
// - Writes ONLY standard schema fields (no invented markers).
// - Windows Codex command is compatible with `[Console]::In.ReadLine() | {cmd}`,
//   `cmd.exe /C {cmd}`, and regular PowerShell without ExecutionPolicy bypass.
// - Skips non-lossless JSON (duplicate keys, unsafe large integers, precision loss).
// - Restores exact original bytes in memory when no concurrent edits occurred.
import path from "node:path";
import { MAX_CONFIG_FILE_BYTES, adoptRestorationSnapshot, atomicModifyConfigFile, claimInstallationLease, clearRestorationSnapshot, getRestorationSnapshot, hasForbiddenPathChars, isActiveLease, isTrustedUserConfigDir, recordRestorationSnapshot, releaseInstallationLease, } from "./native-nex-fs.ts";
export const PROMPT_HOOK_TIMEOUT_SECONDS = 3;
function isPlainRecord(value) {
    return typeof value === "object" && value !== null && !Array.isArray(value);
}
/** Single-quotes a string safely for POSIX sh (no variable/command/glob expansion). */
export function posixShellQuote(value) {
    return `'${value.replace(/'/g, "'\\''")}'`;
}
/** Single-quotes a string safely for direct PowerShell execution (`shell: "powershell"`). */
export function powershellSingleQuote(value) {
    return `'${value.replace(/'/g, "''")}'`;
}
/** Encodes an arbitrary Unicode path into a pure-ASCII PowerShell expression containing
 * ZERO `"`, `$`, `` ` ``, `%`, or non-ASCII bytes so it passes verbatim through BOTH
 * `cmd.exe /C` AND outer PowerShell double-quoted `-Command "..."` pipelines. */
export function powershellDualSafePathExpr(value) {
    const parts = [];
    let run = "";
    const flush = () => {
        if (run) {
            parts.push(`'${run}'`);
            run = "";
        }
    };
    for (let i = 0; i < value.length; i += 1) {
        const ch = value[i];
        const code = ch.charCodeAt(0);
        const safeAscii = code >= 0x20 && code <= 0x7e && ch !== "'" && ch !== '"' && ch !== "$" && ch !== "`" && ch !== "%" && ch !== "+";
        if (safeAscii) {
            run += ch;
        }
        else {
            flush();
            parts.push(`[char]0x${code.toString(16).padStart(4, "0")}`);
        }
    }
    flush();
    if (parts.length === 0)
        return "''";
    if (parts.length === 1 && parts[0].startsWith("'"))
        return parts[0];
    return `(${parts.join("+")})`;
}
/** Decodes an expression produced by `powershellDualSafePathExpr` back to the raw path. */
function decodePowershellDualSafePathExpr(expr) {
    const inner = expr.startsWith("(") && expr.endsWith(")") ? expr.slice(1, -1) : expr;
    const tokens = inner.split("+");
    if (tokens.length === 0)
        return null;
    let out = "";
    for (const token of tokens) {
        if (token.startsWith("'") && token.endsWith("'") && token.length >= 2) {
            const body = token.slice(1, -1);
            if (body.includes("'"))
                return null;
            out += body;
            continue;
        }
        const charMatch = /^\[char\]0x([0-9a-f]{4})$/i.exec(token);
        if (!charMatch)
            return null;
        out += String.fromCharCode(parseInt(charMatch[1], 16));
    }
    return out;
}
/** Builds a safe, silent, managed-session-aware `UserPromptSubmit` hook command
 * calling our native launcher with `hook prompt --engine <engine>`. */
export function buildPromptHookCommand(options) {
    const { engine, launcherPath, platform } = options;
    if (hasForbiddenPathChars(launcherPath)) {
        throw new Error("Invalid launcher path for prompt hook");
    }
    if (platform === "win32") {
        if (engine === "claude") {
            // Claude runs this directly in PowerShell via explicit `shell: "powershell"`.
            const quoted = powershellSingleQuote(launcherPath);
            return `try { if (-not $env:NEX_SESSION -and -not $env:NEXBOT_HOOK_TOKEN -and (Test-Path -LiteralPath ${quoted})) { try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding } catch {}; & ${quoted} hook prompt --engine claude 2>$null | Write-Output } } catch {}; exit 0`;
        }
        // Windows Codex executes hooks either as `[Console]::In.ReadLine() | {cmd}` in PowerShell
        // or via `COMSPEC` (`cmd.exe /C {cmd}`). Leading `powershell.exe` is pipeline-safe,
        // works under `cmd.exe /C` and PowerShell, uses no bypass, and contains zero `$`/`"`/`%`/non-ASCII
        // inside the outer quotes so neither shell mutates the payload.
        const pathExpr = powershellDualSafePathExpr(launcherPath);
        return `powershell.exe -NoProfile -NonInteractive -Command "try { if (-not [Environment]::GetEnvironmentVariable('NEX_SESSION') -and -not [Environment]::GetEnvironmentVariable('NEXBOT_HOOK_TOKEN') -and [IO.File]::Exists(${pathExpr})) { try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding } catch {}; & ${pathExpr} hook prompt --engine codex | Write-Output } } catch {}; exit 0"`;
    }
    const quoted = posixShellQuote(launcherPath);
    return `[ -n "$NEX_SESSION$NEXBOT_HOOK_TOKEN" ] || [ ! -x ${quoted} ] || ${quoted} hook prompt --engine ${engine} 2>/dev/null || true`;
}
/** Builds the exact schema-compliant `hooks.UserPromptSubmit` matcher group entry. */
export function buildPromptHookEntry(options) {
    const command = buildPromptHookCommand(options);
    const hook = {
        type: "command",
        ...(options.engine === "claude" && options.platform === "win32" ? { shell: "powershell" } : {}),
        command,
        timeout: PROMPT_HOOK_TIMEOUT_SECONDS,
    };
    return { hooks: [hook] };
}
function sameHookObject(candidate, expected) {
    if (!isPlainRecord(candidate))
        return false;
    const expectedKeys = Object.keys(expected);
    const candidateKeys = Object.keys(candidate);
    if (candidateKeys.length !== expectedKeys.length)
        return false;
    for (const key of expectedKeys) {
        if (candidate[key] !== expected[key])
            return false;
    }
    return true;
}
function isExactPromptHookGroup(candidate, expected) {
    if (!isPlainRecord(candidate))
        return false;
    const keys = Object.keys(candidate);
    if (keys.length !== 1 || keys[0] !== "hooks")
        return false;
    if (!Array.isArray(candidate.hooks) || candidate.hooks.length !== expected.hooks.length)
        return false;
    return sameHookObject(candidate.hooks[0], expected.hooks[0]);
}
function isCanonicalManagedCommand(command, engine, platform) {
    if (platform === "win32") {
        if (engine === "claude") {
            const m = /^try \{ if \(-not \$env:NEX_SESSION -and -not \$env:NEXBOT_HOOK_TOKEN -and \(Test-Path -LiteralPath '((?:[^']|'')+)'\)\) \{ try \{ \[Console\]::OutputEncoding = New-Object Text\.UTF8Encoding \} catch \{\}; & '((?:[^']|'')+)' hook prompt --engine claude 2>\$null \| Write-Output \} \} catch \{\}; exit 0$/.exec(command);
            if (!m || m[1] !== m[2])
                return false;
            const unescaped = m[1].replace(/''/g, "'").replace(/\//g, "\\").toLowerCase();
            return unescaped.endsWith("\\.nexbot\\bin\\nex.cmd");
        }
        const m = /^powershell\.exe -NoProfile -NonInteractive -Command "try \{ if \(-not \[Environment\]::GetEnvironmentVariable\('NEX_SESSION'\) -and -not \[Environment\]::GetEnvironmentVariable\('NEXBOT_HOOK_TOKEN'\) -and \[IO\.File\]::Exists\((.+)\)\) \{ try \{ \[Console\]::OutputEncoding = New-Object Text\.UTF8Encoding \} catch \{\}; & (.+) hook prompt --engine codex \| Write-Output \} \} catch \{\}; exit 0"$/.exec(command);
        if (!m || m[1] !== m[2])
            return false;
        const decoded = decodePowershellDualSafePathExpr(m[1]);
        if (!decoded)
            return false;
        return decoded.replace(/\//g, "\\").toLowerCase().endsWith("\\.nexbot\\bin\\nex.cmd");
    }
    const m = /^\[ -n "\$NEX_SESSION\$NEXBOT_HOOK_TOKEN" \] \|\| \[ ! -x '((?:[^']|'\\'')+)' \] \|\| '((?:[^']|'\\'')+)' hook prompt --engine (claude|codex) 2>\/dev\/null \|\| true$/.exec(command);
    if (!m || m[1] !== m[2] || m[3] !== engine)
        return false;
    return m[1].replace(/'\\''/g, "'").replace(/\\/g, "/").endsWith("/.nexbot/bin/nex");
}
function isCanonicalManagedGroup(candidate, engine, platform) {
    if (!isPlainRecord(candidate))
        return false;
    const keys = Object.keys(candidate);
    if (keys.length !== 1 || keys[0] !== "hooks")
        return false;
    if (!Array.isArray(candidate.hooks) || candidate.hooks.length !== 1)
        return false;
    const hook = candidate.hooks[0];
    if (!isPlainRecord(hook))
        return false;
    const expectShell = engine === "claude" && platform === "win32";
    if (Object.keys(hook).length !== (expectShell ? 4 : 3))
        return false;
    if (hook.type !== "command" || hook.timeout !== PROMPT_HOOK_TIMEOUT_SECONDS)
        return false;
    if (expectShell && hook.shell !== "powershell")
        return false;
    return typeof hook.command === "string" && isCanonicalManagedCommand(hook.command, engine, platform);
}
/** Detects a user-modified or pre-existing hook invoking NexBot's native prompt hook
 * (so we never overwrite user customizations or append duplicates). */
function mentionsNexbotPromptHook(candidate, engine) {
    if (!isPlainRecord(candidate) || !Array.isArray(candidate.hooks))
        return false;
    const targetArg = `hook prompt --engine ${engine}`;
    for (const item of candidate.hooks) {
        if (!isPlainRecord(item) || typeof item.command !== "string")
            continue;
        const cmd = item.command;
        if (cmd.includes(targetArg) && (/\.nexbot[\\/]bin[\\/]nex(?:\.cmd)?\b/i.test(cmd) || cmd.includes("NEXBOT_HOOK_TOKEN"))) {
            return true;
        }
    }
    return false;
}
function isLosslessJsonNumber(rawNum) {
    const num = Number(rawNum);
    if (!Number.isFinite(num) || Object.is(num, -0))
        return false;
    if (/^-?(?:0|[1-9]\d*)$/.test(rawNum)) {
        return Number.isSafeInteger(num) && BigInt(rawNum) === BigInt(num);
    }
    const mantissa = rawNum.replace(/^-/, "").split(/[eE]/)[0];
    const digits = mantissa.replace(".", "").replace(/^0+/, "").replace(/0+$/, "");
    if (digits.length > 15)
        return false;
    if (/[eE]/.test(rawNum))
        return Number(JSON.stringify(num)) === num;
    const normalizedRaw = rawNum.replace(/(\.\d*?[1-9])0+$/, "$1").replace(/\.0+$/, "");
    return String(num) === normalizedRaw;
}
/** Verifies RFC 8259 JSON has no duplicate object keys, no `__proto__` keys, and no
 * numbers that would lose precision across `JSON.parse` / `JSON.stringify`. */
export function isLosslessJson(raw) {
    const text = raw.startsWith("\uFEFF") ? raw.slice(1) : raw;
    const stack = [];
    let i = 0;
    while (i < text.length) {
        const ch = text[i];
        if (ch === " " || ch === "\t" || ch === "\r" || ch === "\n") {
            i += 1;
            continue;
        }
        if (ch === "{") {
            stack.push({ kind: "obj", keys: new Set(), expectKey: true });
            i += 1;
            continue;
        }
        if (ch === "}") {
            stack.pop();
            i += 1;
            continue;
        }
        if (ch === "[") {
            stack.push({ kind: "arr" });
            i += 1;
            continue;
        }
        if (ch === "]") {
            stack.pop();
            i += 1;
            continue;
        }
        if (ch === ":") {
            const top = stack[stack.length - 1];
            if (top?.kind === "obj")
                top.expectKey = false;
            i += 1;
            continue;
        }
        if (ch === ",") {
            const top = stack[stack.length - 1];
            if (top?.kind === "obj")
                top.expectKey = true;
            i += 1;
            continue;
        }
        if (ch === '"') {
            const start = i;
            i += 1;
            while (i < text.length) {
                const c = text[i];
                if (c === "\\") {
                    i += 2;
                    continue;
                }
                if (c === '"') {
                    i += 1;
                    break;
                }
                i += 1;
            }
            const top = stack[stack.length - 1];
            if (top?.kind === "obj" && top.expectKey) {
                const key = JSON.parse(text.slice(start, i));
                if (key === "__proto__" || top.keys.has(key))
                    return false;
                top.keys.add(key);
            }
            continue;
        }
        if (ch === "-" || (ch >= "0" && ch <= "9")) {
            const start = i;
            while (i < text.length && /[0-9eE.+-]/.test(text[i]))
                i += 1;
            if (!isLosslessJsonNumber(text.slice(start, i)))
                return false;
            continue;
        }
        if (text.startsWith("true", i)) {
            i += 4;
            continue;
        }
        if (text.startsWith("false", i)) {
            i += 5;
            continue;
        }
        if (text.startsWith("null", i)) {
            i += 4;
            continue;
        }
        return false;
    }
    return true;
}
function parseLosslessJsonObject(raw) {
    const text = raw.startsWith("\uFEFF") ? raw.slice(1) : raw;
    if (!text.trim())
        return null;
    let parsed;
    try {
        parsed = JSON.parse(text);
    }
    catch {
        return null;
    }
    if (!isPlainRecord(parsed))
        return null;
    return isLosslessJson(text) ? parsed : null;
}
function formatPreservingStyle(original, value) {
    const bom = original.startsWith("\uFEFF") ? "\uFEFF" : "";
    const eol = /\r\n/.test(original) ? "\r\n" : "\n";
    const indent = /\r?\n([ \t]+)"/.exec(original)?.[1] ?? "  ";
    const trailingNewline = !original || /\r?\n$/.test(original);
    const body = JSON.stringify(value, null, indent).replace(/\n/g, eol);
    return `${bom}${body}${trailingNewline ? eol : ""}`;
}
function hookConfigPath(configDir, engine) {
    return path.join(path.resolve(configDir), engine === "claude" ? "settings.json" : "hooks.json");
}
function removeHookAtIndex(root, hooksObj, list, idx, preserveEmptyUps, preserveEmptyHooks) {
    const nextList = [...list.slice(0, idx), ...list.slice(idx + 1)];
    const nextHooks = { ...hooksObj };
    if (nextList.length > 0 || preserveEmptyUps) {
        nextHooks.UserPromptSubmit = nextList;
    }
    else {
        delete nextHooks.UserPromptSubmit;
    }
    const nextRoot = { ...root };
    if (Object.keys(nextHooks).length > 0 || preserveEmptyHooks) {
        nextRoot.hooks = nextHooks;
    }
    else {
        delete nextRoot.hooks;
    }
    return nextRoot;
}
/** Safely merges a `UserPromptSubmit` command hook into Claude `settings.json` or Codex
 * `hooks.json`. Refuses non-lossless/unparseable JSON, preserves user formatting via exact
 * in-memory restoration on cleanup, and handles concurrent edits conservatively. */
export function installPromptHook(options) {
    const { configDir, home, engine, launcherPath, platform } = options;
    if (hasForbiddenPathChars(launcherPath))
        return;
    if (!isTrustedUserConfigDir(configDir, home))
        return;
    const file = hookConfigPath(configDir, engine);
    const entry = buildPromptHookEntry({ engine, launcherPath, platform });
    const result = atomicModifyConfigFile(file, { maxBytes: MAX_CONFIG_FILE_BYTES, defaultMode: 0o600 }, ({ exists, content }) => {
        const skip = {
            action: "noop",
            meta: {
                installed: false,
                wrote: false,
                beforeWriteContent: "",
                cleanBaseline: null,
                writtenContent: "",
                hadHooksObject: false,
                hadUpsArray: false,
            },
        };
        let root;
        if (!exists) {
            root = {};
        }
        else {
            const parsed = parseLosslessJsonObject(content);
            if (!parsed)
                return skip;
            root = parsed;
        }
        const hadHooksObject = Object.hasOwn(root, "hooks");
        if (root.hooks !== undefined && !isPlainRecord(root.hooks))
            return skip;
        const hooksObj = root.hooks ? { ...root.hooks } : {};
        const hadUpsArray = Object.hasOwn(hooksObj, "UserPromptSubmit");
        if (hooksObj.UserPromptSubmit !== undefined && !Array.isArray(hooksObj.UserPromptSubmit))
            return skip;
        const existingList = hooksObj.UserPromptSubmit ? [...hooksObj.UserPromptSubmit] : [];
        const exactIndex = existingList.findIndex((item) => isExactPromptHookGroup(item, entry));
        if (exactIndex >= 0) {
            return {
                action: "noop",
                meta: {
                    installed: true,
                    wrote: false,
                    beforeWriteContent: content,
                    cleanBaseline: null,
                    writtenContent: content,
                    hadHooksObject,
                    hadUpsArray,
                },
            };
        }
        const canonicalIndices = [];
        let hasUserCustomized = false;
        for (let i = 0; i < existingList.length; i += 1) {
            const item = existingList[i];
            if (isCanonicalManagedGroup(item, engine, platform)) {
                canonicalIndices.push(i);
            }
            else if (mentionsNexbotPromptHook(item, engine)) {
                hasUserCustomized = true;
            }
        }
        if (hasUserCustomized || canonicalIndices.length > 1)
            return skip;
        // When replacing a stale canonical entry (e.g. from a crashed earlier version), strip it from
        // the restoration baseline so logout never resurrects the old NexBot hook.
        let cleanBaseline = content;
        let cleanHadHooks = hadHooksObject;
        let cleanHadUps = hadUpsArray;
        if (canonicalIndices.length === 1) {
            const oldIdx = canonicalIndices[0];
            const withoutOldRoot = removeHookAtIndex(root, hooksObj, existingList, oldIdx, false, false);
            cleanBaseline = formatPreservingStyle(content, withoutOldRoot);
            cleanHadHooks = Object.hasOwn(withoutOldRoot, "hooks");
            cleanHadUps = cleanHadHooks && isPlainRecord(withoutOldRoot.hooks) && Object.hasOwn(withoutOldRoot.hooks, "UserPromptSubmit");
            existingList[oldIdx] = entry;
        }
        else {
            existingList.push(entry);
        }
        const nextRoot = {
            ...root,
            hooks: {
                ...hooksObj,
                UserPromptSubmit: existingList,
            },
        };
        const serialized = formatPreservingStyle(exists ? content : "", nextRoot);
        return {
            action: "write",
            content: serialized,
            meta: {
                installed: true,
                wrote: true,
                beforeWriteContent: content,
                cleanBaseline,
                writtenContent: serialized,
                hadHooksObject: cleanHadHooks,
                hadUpsArray: cleanHadUps,
            },
        };
    });
    if (!result.ok || !result.meta.installed)
        return;
    const leaseKey = `hook:${engine}:${file}`;
    const lease = claimInstallationLease(leaseKey, platform);
    if (result.meta.wrote) {
        recordRestorationSnapshot(file, {
            owner: lease,
            existedBefore: result.existedBefore,
            beforeWriteContent: result.meta.beforeWriteContent,
            cleanBaseline: result.meta.cleanBaseline,
            writtenContent: result.meta.writtenContent,
            hadHooksObject: result.meta.hadHooksObject,
            hadUpsArray: result.meta.hadUpsArray,
        }, platform);
    }
    else {
        adoptRestorationSnapshot(file, lease, result.meta.writtenContent, platform);
    }
    let cleaned = false;
    return () => {
        if (cleaned)
            return;
        cleaned = true;
        if (!isActiveLease(leaseKey, lease, platform))
            return;
        releaseInstallationLease(leaseKey, lease, platform);
        try {
            if (!isTrustedUserConfigDir(configDir, home))
                return;
            const snapshot = getRestorationSnapshot(file, platform);
            const ownedSnapshot = snapshot?.owner === lease ? snapshot : undefined;
            atomicModifyConfigFile(file, { maxBytes: MAX_CONFIG_FILE_BYTES, defaultMode: 0o600 }, ({ exists, content }) => {
                if (!exists)
                    return { action: "noop", meta: null };
                if (ownedSnapshot && content === ownedSnapshot.writtenContent) {
                    if (!ownedSnapshot.existedBefore)
                        return { action: "unlink", meta: null };
                    return { action: "write", content: ownedSnapshot.originalContent, meta: null };
                }
                const root = parseLosslessJsonObject(content);
                if (!root || !isPlainRecord(root.hooks) || !Array.isArray(root.hooks.UserPromptSubmit)) {
                    return { action: "noop", meta: null };
                }
                const list = root.hooks.UserPromptSubmit;
                const idx = list.findIndex((item) => isExactPromptHookGroup(item, entry));
                if (idx < 0)
                    return { action: "noop", meta: null };
                const nextRoot = removeHookAtIndex(root, root.hooks, list, idx, Boolean(ownedSnapshot?.hadUpsArray), Boolean(ownedSnapshot?.hadHooksObject));
                if (ownedSnapshot && !ownedSnapshot.existedBefore && Object.keys(nextRoot).length === 0) {
                    return { action: "unlink", meta: null };
                }
                return { action: "write", content: formatPreservingStyle(content, nextRoot), meta: null };
            });
        }
        catch {
            // Best-effort cleanup; never throw on disconnect/logout.
        }
        finally {
            clearRestorationSnapshot(file, lease, platform);
        }
    };
}
