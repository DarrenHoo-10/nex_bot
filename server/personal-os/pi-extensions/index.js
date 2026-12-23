import { existsSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import { createComputerUseExtension } from "./computer-use.ts";
export { COMPUTER_USE_TOOL_NAME, extensionToolStepName, isBridgedExtensionTool, resolveBridgedExtensionTool, } from "./core-bridge.ts";
export { computerUseDescription, computerUseParameters, computerUsePromptGuidelines, computerUsePromptSnippet, createComputerUseExtension, } from "./computer-use.ts";
const EXTENSION_FILE_RE = /\.(?:ts|tsx|js|mjs|cjs)$/i;
function discoverDirectoryExtensions(dir) {
    if (!existsSync(dir))
        return [];
    let entries;
    try {
        entries = readdirSync(dir, { withFileTypes: true });
    }
    catch {
        return [];
    }
    const found = [];
    for (const entry of entries) {
        if (entry.name.startsWith(".") || entry.name === "node_modules")
            continue;
        const full = path.join(dir, entry.name);
        if (entry.isFile() && EXTENSION_FILE_RE.test(entry.name) && !entry.name.endsWith(".d.ts")) {
            found.push(full);
            continue;
        }
        if (entry.isDirectory()) {
            const hasManifest = existsSync(path.join(full, "package.json"));
            const hasIndex = existsSync(path.join(full, "index.ts")) ||
                existsSync(path.join(full, "index.js")) ||
                existsSync(path.join(full, "index.mjs"));
            const hasExtensionsSubdir = existsSync(path.join(full, "extensions"));
            if (hasManifest || hasIndex || hasExtensionsSubdir)
                found.push(full);
        }
    }
    return found;
}
/**
 * Discovers explicitly managed NexBot Pi extensions without ever scanning
 * ambient host directories (`~/.pi` or `cwd/.pi`).
 *
 * Sources (in priority order, deduplicated and sorted):
 * 1. Managed workspace directory `<storeDir>/pi-extensions`
 * 2. Environment variable `NEXBOT_PI_EXTENSIONS` (delimited by `path.delimiter`)
 * 3. Programmatically configured `extraPaths` (e.g. `AppOptions.piExtensions`)
 */
export function discoverPiExtensionPaths(storeDir, extraPaths) {
    const candidates = [];
    const managedDir = path.join(storeDir, "pi-extensions");
    candidates.push(...discoverDirectoryExtensions(managedDir));
    const envValue = process.env.NEXBOT_PI_EXTENSIONS;
    if (envValue) {
        for (const raw of envValue.split(path.delimiter)) {
            const trimmed = raw.trim();
            if (trimmed)
                candidates.push(trimmed);
        }
    }
    if (extraPaths?.length) {
        for (const raw of extraPaths) {
            const trimmed = raw.trim();
            if (trimmed)
                candidates.push(trimmed);
        }
    }
    const seen = new Set();
    const resolved = [];
    for (const candidate of candidates) {
        const abs = path.resolve(candidate);
        if (seen.has(abs) || !existsSync(abs))
            continue;
        try {
            const stat = statSync(abs);
            if (!stat.isFile() && !stat.isDirectory())
                continue;
            seen.add(abs);
            resolved.push(abs);
        }
        catch {
            /* ignore inaccessible extension path */
        }
    }
    return resolved.sort((a, b) => a.localeCompare(b));
}
/** Built-in first-party Pi extensions loaded into every NexBot worker session. */
export function createBuiltinPiExtensions(bridge) {
    return [createComputerUseExtension(bridge)];
}
