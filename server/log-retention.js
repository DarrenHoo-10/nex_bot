import { readdirSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
/** `server-<ms>-<pid>.log`, one per guided `serve` start. */
const GUIDED_LOG = /^server-(\d+)-\d+\.log$/;
/**
 * Keeps the newest `keep` guided server logs in `dir` and deletes the rest.
 * Files that do not match the guided log name are never touched.
 * Returns the names it removed; never throws.
 */
export function pruneGuidedLogs(dir, keep = 20) {
    let names;
    try {
        names = readdirSync(dir);
    }
    catch {
        return [];
    }
    const logs = names
        .map((name) => ({ name, started: Number(GUIDED_LOG.exec(name)?.[1] ?? NaN) }))
        .filter((entry) => Number.isFinite(entry.started))
        .filter((entry) => {
        try {
            return statSync(join(dir, entry.name)).isFile();
        }
        catch {
            return false;
        }
    })
        .sort((a, b) => b.started - a.started);
    const removed = [];
    for (const entry of logs.slice(Math.max(0, keep))) {
        try {
            rmSync(join(dir, entry.name), { force: true });
            removed.push(entry.name);
        }
        catch {
            // still open elsewhere; the next start tries again
        }
    }
    return removed;
}
