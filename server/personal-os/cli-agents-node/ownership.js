// Scope derivation, launch provenance verification and verified process-tree termination
// for Agent mode terminals (v4 plan §3.1, closing P0-01 / R04).
//
// Every NexBot-managed terminal belongs to a concrete authenticated scope:
//   (osUser, normalizedProfileDir, origin, workspaceCoreId, deviceId)
// Ownership is proven only by an OPEN persisted `launched` provenance record created BEFORE
// `herdr-core` starts the terminal, backfilled with address, PID and process creation time,
// and matched against the live terminal's labels, address, PID and live OS process creation
// identity. Scanned, legacy, ended, or incomplete records are never killed.
import { createHash } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { defaultRunner, processStartTimes } from "./liveness.ts";
export function currentOsUser(env = process.env) {
    try {
        const info = os.userInfo();
        if (info.username)
            return info.username;
    }
    catch {
        // containers or restricted accounts without passwd entry
    }
    return env.USERNAME || env.USER || env.LOGNAME || "unknown-user";
}
export function normalizeProfileDir(dir, platform = process.platform) {
    const api = platform === "win32" ? path.win32 : path.posix;
    const normalized = api.resolve(dir || ".").replace(/[\\/]+$/, "");
    return platform === "win32" ? normalized.toLowerCase() : normalized;
}
export function deriveScopeKey(scope, platform = process.platform) {
    const canonical = JSON.stringify([
        "nexbot-scope-v2",
        scope.osUser.trim(),
        normalizeProfileDir(scope.profileDir, platform),
        scope.origin.trim(),
        scope.workspaceCoreId.trim(),
        scope.deviceId.trim(),
    ]);
    const scopeKey = createHash("sha256").update(canonical).digest("hex");
    return { scopeKey, endpointHash: scopeKey.slice(0, 16) };
}
/**
 * Strict process creation-time comparison for ownership authorization and pre-kill verification (R5.01).
 * Unlike `sameProcessStart` in `liveness.ts` (which allows a 2 s slack for external Claude session files),
 * both launch backfill and OS snapshots read the exact same OS source (`ToFileTimeUtc()` on Windows,
 * `ps -o lstart=` UTC on POSIX), so Windows FILETIME MUST match with zero tolerance.
 */
export function strictSameProcessStart(recorded, actual) {
    if (typeof recorded === "number" && Number.isFinite(recorded))
        recorded = String(recorded);
    if (typeof recorded !== "string" || recorded.trim() === "" || !actual)
        return "unverified";
    const a = recorded.trim().replace(/\s+/g, " ");
    const b = actual.trim().replace(/\s+/g, " ");
    if (a === b)
        return "match";
    if (/^\d+$/.test(a) && /^\d+$/.test(b)) {
        const x = BigInt(a);
        const y = BigInt(b);
        const FLAVOR = 300000000000000000n;
        if (x > FLAVOR !== y > FLAVOR)
            return "unverified";
        return x === y ? "match" : "mismatch";
    }
    return "mismatch";
}
/** Default reader for a single process's OS creation timestamp, reusing `liveness.ts`. */
export async function readProcessCreateTime(pid, options = {}) {
    if (!Number.isInteger(pid) || pid <= 1)
        return null;
    const times = await processStartTimes([pid], { platform: options.platform, run: options.run, ttlMs: 0 });
    return times.get(pid) ?? null;
}
/**
 * Verifies whether a live `herdr-core` terminal is demonstrably owned by `expectedScopeKey`
 * according to an OPEN local `launch_provenance` row, expected launchId, terminal labels,
 * address, PID and live OS process creation time (fail-closed on missing/unreadable identity).
 */
export async function verifyTerminalOwnership(input) {
    const { expectedScopeKey, expectedLaunchId, address, terminal, provenance } = input;
    if (!terminal || terminal.state !== "live") {
        return { owned: false, reason: "not_live", detail: "terminal is not live" };
    }
    if (!provenance || provenance.originSource !== "launched" || !provenance.launchId) {
        return { owned: false, reason: "unproven_origin", detail: "no launched provenance record for terminal" };
    }
    if (provenance.endedAt !== null) {
        return { owned: false, reason: "launch_ended", detail: "provenance launch record is already closed" };
    }
    if (expectedLaunchId && provenance.launchId !== expectedLaunchId) {
        return { owned: false, reason: "label_mismatch", detail: "provenance launchId does not match expected launchId" };
    }
    if (provenance.scopeKey !== expectedScopeKey) {
        return { owned: false, reason: "scope_mismatch", detail: "provenance scope does not match active scope" };
    }
    if (!provenance.address) {
        return { owned: false, reason: "incomplete_provenance", detail: "launch intent has no confirmed terminal address" };
    }
    if (provenance.address !== address) {
        return { owned: false, reason: "address_mismatch", detail: "provenance address mismatch" };
    }
    if (terminal.address !== address) {
        return { owned: false, reason: "address_mismatch", detail: "live terminal address mismatch" };
    }
    const labels = terminal.labels ?? {};
    if (labels.nexbot !== "1") {
        return { owned: false, reason: "label_mismatch", detail: "terminal missing nexbot label" };
    }
    if (labels["nexbot.scope"] !== expectedScopeKey) {
        return { owned: false, reason: "scope_mismatch", detail: "terminal scope label missing or belongs to another scope" };
    }
    if (labels["nexbot.launchId"] !== provenance.launchId) {
        return { owned: false, reason: "label_mismatch", detail: "terminal launchId label missing or mismatch" };
    }
    if (!Number.isInteger(terminal.pid) || terminal.pid <= 1) {
        return { owned: false, reason: "pid_missing", detail: "live terminal has no valid pid" };
    }
    if (provenance.pid === null || !Number.isInteger(provenance.pid) || provenance.pid <= 1) {
        return { owned: false, reason: "incomplete_provenance", detail: "launch record missing verified pid" };
    }
    const pid = terminal.pid;
    if (provenance.pid !== pid) {
        return { owned: false, reason: "pid_mismatch", detail: `recorded pid ${provenance.pid} differs from live pid ${pid}` };
    }
    if (!input.skipProcessCreateTimeCheck) {
        if (!provenance.processCreateTime) {
            return { owned: false, reason: "incomplete_provenance", detail: "launch record missing OS process creation time" };
        }
        const reader = input.readProcessCreateTime ?? ((targetPid) => readProcessCreateTime(targetPid));
        let currentCreateTime;
        try {
            currentCreateTime = await reader(pid);
        }
        catch {
            return { owned: false, reason: "process_unverified", detail: `failed to read process creation time for pid ${pid}` };
        }
        if (!currentCreateTime) {
            return { owned: false, reason: "process_unverified", detail: `live process creation time unavailable for pid ${pid}` };
        }
        const match = strictSameProcessStart(provenance.processCreateTime, currentCreateTime);
        if (match === "mismatch") {
            return { owned: false, reason: "pid_reused", detail: `pid ${pid} creation time mismatch (process reused)` };
        }
        if (match !== "match") {
            return { owned: false, reason: "process_unverified", detail: `pid ${pid} creation time could not be matched` };
        }
    }
    return { owned: true, provenance, pid };
}
/**
 * Reads the POSIX process table (`pid`, `ppid`, `pgid`, `lstart`) under `LC_ALL=C TZ=UTC`.
 * Strictly requires exit code 0: partial output from a failed `ps` is NEVER treated as valid (P1.01).
 */
export async function snapshotPosixProcesses(run = defaultRunner) {
    const env = { ...process.env, LC_ALL: "C", TZ: "UTC" };
    const out = await run("ps", ["-eo", "pid=,ppid=,pgid=,lstart="], { timeoutMs: 3000, env });
    if (out.code !== 0)
        return null;
    const table = new Map();
    for (const line of out.stdout.split(/\r?\n/)) {
        const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\S.*?)\s*$/.exec(line);
        if (!match)
            continue;
        const pid = Number(match[1]);
        const ppid = Number(match[2]);
        const pgid = Number(match[3]);
        const createTime = match[4].replace(/\s+/g, " ");
        if (!Number.isInteger(pid) || pid <= 1)
            continue;
        table.set(pid, { pid, ppid, pgid, createTime });
    }
    return table;
}
/**
 * Reads the Windows process table (`ProcessId`, `ParentProcessId`, `CreationDate` FILETIME UTC).
 * Strictly requires exit code 0 so partial/failed enumeration never masquerades as "all exited" (P1.01).
 */
export async function snapshotWindowsProcesses(run = defaultRunner) {
    const script = "Get-CimInstance Win32_Process | ForEach-Object { " +
        "if ($_.CreationDate) { '{0} {1} {2}' -f $_.ProcessId, $_.ParentProcessId, $_.CreationDate.ToFileTimeUtc() } }";
    const out = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], { timeoutMs: 5000 });
    if (out.code !== 0)
        return null;
    const table = new Map();
    for (const line of out.stdout.split(/\r?\n/)) {
        const match = /^\s*(\d+)\s+(\d+)\s+(\d{10,})\s*$/.exec(line);
        if (!match)
            continue;
        const pid = Number(match[1]);
        const ppid = Number(match[2]);
        const createTime = match[3];
        if (!Number.isInteger(pid) || pid <= 1)
            continue;
        table.set(pid, { pid, ppid, createTime });
    }
    return table;
}
function collectWindowsDescendants(rootPid, table) {
    const childrenByParent = new Map();
    for (const entry of table.values()) {
        if (entry.pid === process.pid)
            continue;
        let bucket = childrenByParent.get(entry.ppid);
        if (!bucket) {
            bucket = [];
            childrenByParent.set(entry.ppid, bucket);
        }
        bucket.push(entry);
    }
    const descendants = [];
    const visited = new Set([rootPid, process.pid]);
    const queue = [rootPid];
    while (queue.length > 0) {
        const current = queue.shift();
        for (const child of childrenByParent.get(current) ?? []) {
            if (visited.has(child.pid))
                continue;
            visited.add(child.pid);
            descendants.push(child);
            queue.push(child.pid);
        }
    }
    return descendants;
}
/**
 * Lists verified POSIX descendant entries (by ancestor chain OR matching process group `rootPid`)
 * from a live `ps` snapshot. Returns `null` when process enumeration failed.
 */
export async function listPosixDescendants(rootPid, run = defaultRunner) {
    if (!Number.isInteger(rootPid) || rootPid <= 1)
        return [];
    const table = await snapshotPosixProcesses(run);
    if (!table)
        return null;
    return collectDescendantsFromTable(rootPid, table);
}
function collectDescendantsFromTable(rootPid, table) {
    const childrenByParent = new Map();
    for (const entry of table.values()) {
        if (entry.pid === process.pid)
            continue;
        let bucket = childrenByParent.get(entry.ppid);
        if (!bucket) {
            bucket = [];
            childrenByParent.set(entry.ppid, bucket);
        }
        bucket.push(entry);
    }
    const descendants = [];
    const visited = new Set([rootPid, process.pid]);
    const queue = [rootPid];
    while (queue.length > 0) {
        const current = queue.shift();
        for (const child of childrenByParent.get(current) ?? []) {
            if (visited.has(child.pid))
                continue;
            visited.add(child.pid);
            descendants.push(child);
            queue.push(child.pid);
        }
    }
    // Include any remaining members of the root process group (e.g. grandchildren reparented to init after parent exited).
    for (const entry of table.values()) {
        if (entry.pgid === rootPid && !visited.has(entry.pid)) {
            visited.add(entry.pid);
            descendants.push(entry);
        }
    }
    return descendants;
}
function isGroupAlive(pgid, sendSignal) {
    if (!Number.isInteger(pgid) || pgid <= 1)
        return false;
    try {
        sendSignal(-pgid, 0);
        return true;
    }
    catch (error) {
        return error.code === "EPERM";
    }
}
function signalBestEffort(target, sig, sendSignal) {
    try {
        sendSignal(target, sig);
    }
    catch {
        // ESRCH / EPERM: process or group already exited
    }
}
function waitMs(ms) {
    return new Promise((resolve) => {
        const timer = setTimeout(resolve, ms);
        timer.unref?.();
    });
}
function verifyCreateTimeMatch(expected, actual) {
    if (!expected)
        return true;
    if (!actual)
        return false;
    return strictSameProcessStart(expected, actual) === "match";
}
/**
 * Read-only check verifying that a previously launched process, its descendants, and (on POSIX)
 * its process group have completely exited — NEVER sends any signal (P1.01).
 * Returns `"exited"` only when a full OS process snapshot succeeds and confirms zero live root
 * (matching `expectedCreateTime`), zero descendants, and zero process-group members remain.
 */
export async function verifyProcessTreeExited(pid, options = {}) {
    if (!Number.isInteger(pid) || pid <= 1 || pid === process.pid)
        return "alive_or_unverified";
    const platform = options.platform ?? process.platform;
    const run = options.run ?? defaultRunner;
    const sendSignal = options.signal ?? ((target, sig) => { process.kill(target, sig); });
    if (platform === "win32") {
        const snap = await snapshotWindowsProcesses(run);
        if (!snap)
            return "alive_or_unverified";
        const rootEntry = snap.get(pid);
        if (rootEntry && (!options.expectedCreateTime || verifyCreateTimeMatch(options.expectedCreateTime, rootEntry.createTime))) {
            return "alive_or_unverified";
        }
        const descendants = collectWindowsDescendants(pid, snap);
        // If root is gone and descendants still reference ppid=pid, tree exit is NOT proven.
        if (!rootEntry && descendants.length > 0)
            return "alive_or_unverified";
        // Even if root PID was reused by a newer process, any descendant whose creation time is not strictly
        // newer than the reused root's creation time may still belong to the original launch (P1.01).
        if (rootEntry && descendants.length > 0) {
            const reusedStart = /^\d+$/.test(rootEntry.createTime) ? BigInt(rootEntry.createTime) : null;
            for (const desc of descendants) {
                const descStart = /^\d+$/.test(desc.createTime) ? BigInt(desc.createTime) : null;
                if (reusedStart === null || descStart === null || descStart <= reusedStart) {
                    return "alive_or_unverified";
                }
            }
        }
        return "exited";
    }
    const snap = await snapshotPosixProcesses(run);
    if (!snap)
        return "alive_or_unverified";
    const rootEntry = snap.get(pid);
    if (rootEntry && (!options.expectedCreateTime || verifyCreateTimeMatch(options.expectedCreateTime, rootEntry.createTime))) {
        return "alive_or_unverified";
    }
    const descendants = collectDescendantsFromTable(pid, snap);
    const groupMembers = [...snap.values()].filter((e) => e.pgid === pid && e.pid !== process.pid);
    if (!rootEntry) {
        if (descendants.length > 0 || groupMembers.length > 0)
            return "alive_or_unverified";
        if ((!options.run || Boolean(options.signal)) && isGroupAlive(pid, sendSignal))
            return "alive_or_unverified";
        return "exited";
    }
    // Root PID was reused by a different process (createTime mismatched): still check no orphaned pgid=pid group remains if not owned by the new process.
    if (groupMembers.some((m) => m.pid !== pid))
        return "alive_or_unverified";
    return "exited";
}
/**
 * Ends an ownership-verified terminal process and its descendants and confirms full exit
 * without ever signalling an unverified or reused PID (P1.01):
 * - Root disappearance NEVER bypasses descendant or process-group checks.
 * - Partial or failed OS process enumeration is strictly rejected (`false`).
 * - Windows: snapshots root + descendants with creation times, verifies root identity,
 *   runs `taskkill /PID <pid> /T /F`, and confirms BOTH root AND all verified descendants exited.
 * - POSIX: snapshots processes with creation times, refuses to signal unverified PIDs if root is
 *   absent while descendants/group members remain, signals verified root + owned group + descendants
 *   with SIGTERM, re-verifies each surviving PID's creation time before SIGKILL, and requires a clean
 *   full-table verification that all tracked members and the process group exited.
 */
export async function endVerifiedProcessTreeWithOutcome(pid, options = {}) {
    if (!Number.isInteger(pid) || pid <= 1 || pid === process.pid)
        return "failed";
    if (options.shouldAbort?.())
        return "aborted";
    const platform = options.platform ?? process.platform;
    const timeoutMs = options.timeoutMs ?? 3000;
    const run = options.run ?? defaultRunner;
    const sendSignal = options.signal ?? ((target, sig) => { process.kill(target, sig); });
    if (platform === "win32") {
        const initialWinTable = await snapshotWindowsProcesses(run);
        if (options.shouldAbort?.())
            return "aborted";
        if (!initialWinTable)
            return "failed";
        const rootEntry = initialWinTable.get(pid);
        const initialDescendants = collectWindowsDescendants(pid, initialWinTable);
        if (!rootEntry) {
            // Root already exited: only report success if zero orphaned descendants still reference it;
            // otherwise we cannot prove ownership of remaining children without root's creation identity.
            return initialDescendants.length === 0 ? "stopped" : "failed";
        }
        if (options.expectedCreateTime && !verifyCreateTimeMatch(options.expectedCreateTime, rootEntry.createTime)) {
            return "failed";
        }
        if (options.readProcessCreateTime && options.expectedCreateTime) {
            const readerCheck = await options.readProcessCreateTime(pid).catch(() => null);
            if (options.shouldAbort?.())
                return "aborted";
            if (!readerCheck || !verifyCreateTimeMatch(options.expectedCreateTime, readerCheck)) {
                return "failed";
            }
        }
        if (options.shouldAbort?.())
            return "aborted";
        const expectedByPid = new Map();
        expectedByPid.set(pid, rootEntry.createTime);
        for (const desc of initialDescendants)
            expectedByPid.set(desc.pid, desc.createTime);
        const taskkillResult = await run("taskkill", ["/PID", String(pid), "/T", "/F"], { timeoutMs: Math.max(timeoutMs, 3000) });
        const checkWinAlive = async () => {
            const snap = await snapshotWindowsProcesses(run);
            if (!snap)
                return { aliveVerified: [], enumerationOk: false };
            for (const [trackedPid, expectedStart] of Array.from(expectedByPid.entries())) {
                const entry = snap.get(trackedPid);
                if (entry && verifyCreateTimeMatch(expectedStart, entry.createTime)) {
                    for (const extra of collectWindowsDescendants(trackedPid, snap)) {
                        if (!expectedByPid.has(extra.pid))
                            expectedByPid.set(extra.pid, extra.createTime);
                    }
                }
            }
            const aliveVerified = [];
            for (const [trackedPid, expectedStart] of expectedByPid.entries()) {
                const entry = snap.get(trackedPid);
                if (entry && verifyCreateTimeMatch(expectedStart, entry.createTime)) {
                    aliveVerified.push(trackedPid);
                }
            }
            return { aliveVerified, enumerationOk: true };
        };
        const until = Date.now() + timeoutMs;
        let winState = await checkWinAlive();
        while (winState.enumerationOk && winState.aliveVerified.length > 0 && Date.now() < until) {
            if (options.shouldAbort?.())
                return "aborted";
            await waitMs(80);
            if (options.shouldAbort?.())
                return "aborted";
            winState = await checkWinAlive();
        }
        if (!winState.enumerationOk || winState.aliveVerified.length > 0)
            return "failed";
        return taskkillResult.code === 0 || taskkillResult.code === 128 ? "stopped" : "failed";
    }
    const initialTable = await snapshotPosixProcesses(run);
    if (options.shouldAbort?.())
        return "aborted";
    if (!initialTable) {
        // Cannot enumerate descendants or verify identities safely: do not claim success.
        return "failed";
    }
    const rootEntry = initialTable.get(pid);
    const initialDescendants = collectDescendantsFromTable(pid, initialTable);
    const initialGroupMembers = [...initialTable.values()].filter((e) => e.pgid === pid && e.pid !== process.pid);
    if (!rootEntry) {
        // Root is absent from the verified process table: NEVER signal unverified root or group PIDs.
        // Only report success when zero descendants and zero group members remain.
        if (initialDescendants.length > 0 || initialGroupMembers.length > 0)
            return "failed";
        // In real POSIX execution without a synthetic runner seam, also verify kernel pgid is gone.
        if (!options.run && isGroupAlive(pid, sendSignal))
            return "failed";
        return "stopped";
    }
    if (options.expectedCreateTime && !verifyCreateTimeMatch(options.expectedCreateTime, rootEntry.createTime)) {
        return "failed";
    }
    if (options.readProcessCreateTime && options.expectedCreateTime) {
        const readerCheck = await options.readProcessCreateTime(pid).catch(() => null);
        if (options.shouldAbort?.())
            return "aborted";
        if (!readerCheck || !verifyCreateTimeMatch(options.expectedCreateTime, readerCheck)) {
            return "failed";
        }
    }
    if (options.shouldAbort?.())
        return "aborted";
    const expectedByPid = new Map();
    expectedByPid.set(pid, rootEntry.createTime);
    for (const desc of initialDescendants)
        expectedByPid.set(desc.pid, desc.createTime);
    const groupOwned = rootEntry.pgid === pid;
    if (groupOwned)
        signalBestEffort(-pid, "SIGTERM", sendSignal);
    for (const targetPid of expectedByPid.keys())
        signalBestEffort(targetPid, "SIGTERM", sendSignal);
    const checkStillAlive = async () => {
        const snap = await snapshotPosixProcesses(run);
        if (!snap)
            return { aliveVerified: [], groupAlive: groupOwned && isGroupAlive(pid, sendSignal), enumerationOk: false };
        // Discover any newly spawned descendants of still-verified members
        for (const [trackedPid, expectedStart] of Array.from(expectedByPid.entries())) {
            const entry = snap.get(trackedPid);
            if (entry && verifyCreateTimeMatch(expectedStart, entry.createTime)) {
                for (const extra of collectDescendantsFromTable(trackedPid, snap)) {
                    if (!expectedByPid.has(extra.pid))
                        expectedByPid.set(extra.pid, extra.createTime);
                }
            }
        }
        const aliveVerified = [];
        for (const [trackedPid, expectedStart] of expectedByPid.entries()) {
            const entry = snap.get(trackedPid);
            if (entry && verifyCreateTimeMatch(expectedStart, entry.createTime)) {
                aliveVerified.push(trackedPid);
            }
        }
        // Only trust remaining pgid members when we verified root was the session/group leader.
        const groupMembers = groupOwned ? [...snap.values()].filter((e) => e.pgid === pid && e.pid !== process.pid) : [];
        for (const member of groupMembers) {
            if (!expectedByPid.has(member.pid)) {
                expectedByPid.set(member.pid, member.createTime);
                aliveVerified.push(member.pid);
            }
        }
        const kernelGroupAlive = groupOwned && (!options.run || Boolean(options.signal)) && isGroupAlive(pid, sendSignal);
        return { aliveVerified, groupAlive: groupMembers.length > 0 || kernelGroupAlive, enumerationOk: true };
    };
    const until = Date.now() + timeoutMs;
    let state = await checkStillAlive();
    while (state.enumerationOk && (state.aliveVerified.length > 0 || state.groupAlive) && Date.now() < until) {
        if (options.shouldAbort?.())
            return "aborted";
        await waitMs(80);
        if (options.shouldAbort?.())
            return "aborted";
        state = await checkStillAlive();
    }
    if (!state.enumerationOk)
        return "failed";
    if (state.aliveVerified.length > 0 || state.groupAlive) {
        // Re-check abort right before escalating to SIGKILL (P1.03).
        if (options.shouldAbort?.())
            return "aborted";
        // Re-verified SIGKILL: ONLY signal PIDs whose live createTime STILL matches!
        if (groupOwned && state.groupAlive)
            signalBestEffort(-pid, "SIGKILL", sendSignal);
        for (const survivingPid of state.aliveVerified)
            signalBestEffort(survivingPid, "SIGKILL", sendSignal);
        const killUntil = Date.now() + 1000;
        state = await checkStillAlive();
        while (state.enumerationOk && (state.aliveVerified.length > 0 || state.groupAlive) && Date.now() < killUntil) {
            if (options.shouldAbort?.())
                return "aborted";
            await waitMs(80);
            if (options.shouldAbort?.())
                return "aborted";
            state = await checkStillAlive();
        }
    }
    return state.enumerationOk && state.aliveVerified.length === 0 && !state.groupAlive ? "stopped" : "failed";
}
export async function endVerifiedProcessTree(pid, options = {}) {
    return (await endVerifiedProcessTreeWithOutcome(pid, options)) === "stopped";
}
