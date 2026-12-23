// Lossless Windows credential & vault-key migration from Electron `safeStorage` (OSCrypt)
// to standalone DPAPI CurrentUser envelopes readable by `desktop-daemon` without Electron
// (v4 plan §4.1, closing P1-02 / R02).
//
// Migrates:
// - `connection.bin` (if present & valid; NEVER revives expired logins),
// - `devices/consent-*.bin` (NEVER resets existing consent grants),
// - `devices/<workspaceHash>/binding.bin` (preserving `cliAgents`, `computerEnabled`, `credentialId`, etc.),
// - `devices/<workspaceHash>/key.bin` (verifying raw 32-byte AES-GCM key!).
// Preserves untouched:
// - `devices/<workspaceHash>/device-secrets.db` (spot-checked read-only with the migrated 32-byte key!),
// - `client-instance-id`, legacy folder mappings, switches, and `node.db` / `cli-agents.db`.
//
// Invariants:
// - Acquires profile `runtime.lock` + `control.lock` before modifying any credential file.
// - Re-packs into a temporary staging directory, verifies decrypt round-trip of EVERY migrated file
//   AND read-only SQLite `device-secrets.db` decryption spot-check BEFORE atomic rename swap.
// - Re-entrant across accounts/workspaces: a partial or multi-account profile can run migration
//   repeatedly without corrupting already-migrated DPAPI files or losing legacy ones.
import { execFileSync } from "node:child_process";
import { createDecipheriv, randomBytes } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync, } from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { assertProfileRootSafe, ProfileLockManager } from "./daemon-locks.ts";
/** Explicit magic prefix distinguishing Daemon DPAPI CurrentUser envelopes from legacy Electron OSCrypt blobs. */
export const DPAPI_ENVELOPE_PREFIX = Buffer.from("NBDPAPI1:", "ascii");
export function isDpapiEnvelope(bytes) {
    return bytes.length > DPAPI_ENVELOPE_PREFIX.length && bytes.subarray(0, DPAPI_ENVELOPE_PREFIX.length).equals(DPAPI_ENVELOPE_PREFIX);
}
export function wrapDpapiEnvelope(plaintextUtf8, dpapi) {
    const protectedBytes = dpapi.protect(Buffer.from(plaintextUtf8, "utf8"));
    return Buffer.concat([DPAPI_ENVELOPE_PREFIX, protectedBytes]);
}
export function unwrapDpapiEnvelope(blob, dpapi) {
    if (!isDpapiEnvelope(blob)) {
        throw new Error("Buffer is not a NexBot DPAPI envelope");
    }
    const cipher = blob.subarray(DPAPI_ENVELOPE_PREFIX.length);
    return dpapi.unprotect(cipher).toString("utf8");
}
/** Creates a `safeStorage`-compatible codec backed by Windows DPAPI `CurrentUser` via compiled `nexbot-win-ipc.exe`. */
export function createWindowsDpapiCodec(winIpcHelperPath) {
    const run = (flag, input) => {
        const out = execFileSync(winIpcHelperPath, [flag], {
            input: input.toString("base64"),
            encoding: "utf8",
            windowsHide: true,
            timeout: 15_000,
        });
        return Buffer.from(out.trim(), "base64");
    };
    return {
        protect: (plaintext) => run("--dpapi-protect", plaintext),
        unprotect: (ciphertext) => run("--dpapi-unprotect", ciphertext),
    };
}
export function createDpapiSafeStorage(dpapi) {
    return {
        isEncryptionAvailable: () => true,
        encryptString: (text) => wrapDpapiEnvelope(String(text), dpapi),
        decryptString: (bytes) => unwrapDpapiEnvelope(Buffer.from(bytes), dpapi),
    };
}
function decryptVaultSecret(key, ciphertextBase64) {
    const bytes = Buffer.from(ciphertextBase64, "base64");
    const decipher = createDecipheriv("aes-256-gcm", key, bytes.subarray(0, 12));
    decipher.setAuthTag(bytes.subarray(-16));
    return Buffer.concat([decipher.update(bytes.subarray(12, -16)), decipher.final()]).toString("utf8");
}
/**
 * Read-only SQLite spot-check of `<workspace>/device-secrets.db` using the migrated 32-byte key.
 * Verifies every existing `secrets` row decrypts cleanly without mutating the database.
 */
export function spotCheckDeviceSecretsDbReadOnly(dbPath, key) {
    if (key.length !== 32)
        return { ok: false, error: "Invalid 32-byte vault key length" };
    // Reject symlinked DB or WAL/SHM sidecars before opening SQLite (S2.32).
    for (const candidate of [dbPath, `${dbPath}-wal`, `${dbPath}-shm`]) {
        try {
            if (lstatSync(candidate).isSymbolicLink()) {
                return { ok: false, error: `Refusing symlinked device-secrets path: ${path.basename(candidate)}` };
            }
        }
        catch (error) {
            if (error?.code !== "ENOENT") {
                return { ok: false, error: error instanceof Error ? error.message : String(error) };
            }
        }
    }
    if (!existsSync(dbPath))
        return { ok: true };
    let db = null;
    try {
        db = new DatabaseSync(dbPath, { readOnly: true });
        const rows = db.prepare("SELECT id, ciphertext FROM secrets").all();
        for (const row of rows) {
            const plaintext = decryptVaultSecret(key, String(row.ciphertext));
            JSON.parse(plaintext);
        }
        return { ok: true };
    }
    catch (error) {
        return { ok: false, error: error instanceof Error ? error.message : String(error) };
    }
    finally {
        try {
            db?.close();
        }
        catch { /* ignore */ }
    }
}
function discoverMigrationCandidates(profileDir) {
    const out = [];
    const missingKeyWorkspaces = [];
    const symlinkErrors = [];
    const inspectPath = (absPath, rel) => {
        try {
            const st = lstatSync(absPath);
            if (st.isSymbolicLink()) {
                symlinkErrors.push(rel);
                return "symlink";
            }
            return "ok";
        }
        catch (error) {
            if (error?.code === "ENOENT")
                return "missing";
            symlinkErrors.push(rel);
            return "symlink";
        }
    };
    const connPath = path.join(profileDir, "connection.bin");
    if (inspectPath(connPath, "connection.bin") === "ok") {
        out.push({ relativePath: "connection.bin", absPath: connPath, kind: "connection" });
    }
    const devicesDir = path.join(profileDir, "devices");
    if (inspectPath(devicesDir, "devices") === "ok") {
        for (const entry of readdirSync(devicesDir)) {
            const full = path.join(devicesDir, entry);
            let st;
            try {
                st = lstatSync(full);
            }
            catch {
                continue;
            }
            if (st.isSymbolicLink()) {
                symlinkErrors.push(path.posix.join("devices", entry));
                continue;
            }
            if (st.isFile() && /^consent-[a-f0-9]+\.bin$/i.test(entry)) {
                out.push({ relativePath: path.posix.join("devices", entry), absPath: full, kind: "consent" });
            }
            else if (st.isDirectory()) {
                const binding = path.join(full, "binding.bin");
                const keyFile = path.join(full, "key.bin");
                const secretsDb = path.join(full, "device-secrets.db");
                if (inspectPath(binding, path.posix.join("devices", entry, "binding.bin")) === "ok") {
                    out.push({
                        relativePath: path.posix.join("devices", entry, "binding.bin"),
                        absPath: binding,
                        kind: "binding",
                        workspaceDir: full,
                    });
                }
                const keyState = inspectPath(keyFile, path.posix.join("devices", entry, "key.bin"));
                const dbState = inspectPath(secretsDb, path.posix.join("devices", entry, "device-secrets.db"));
                inspectPath(`${secretsDb}-wal`, path.posix.join("devices", entry, "device-secrets.db-wal"));
                inspectPath(`${secretsDb}-shm`, path.posix.join("devices", entry, "device-secrets.db-shm"));
                if (keyState === "ok") {
                    out.push({
                        relativePath: path.posix.join("devices", entry, "key.bin"),
                        absPath: keyFile,
                        kind: "key",
                        workspaceDir: full,
                    });
                }
                else if (dbState === "ok") {
                    // Existing device-secrets.db WITHOUT a readable key.bin MUST fail migration (S2.31).
                    missingKeyWorkspaces.push(path.posix.join("devices", entry, "device-secrets.db"));
                }
            }
        }
    }
    return { candidates: out, missingKeyWorkspaces, symlinkErrors };
}
function writeJournalAtomic(journalPath, journal) {
    const tmp = `${journalPath}.${process.pid}.${randomBytes(4).toString("hex")}.tmp`;
    try {
        writeFileSync(tmp, JSON.stringify(journal), { mode: 0o600, flush: true });
        renameSync(tmp, journalPath);
    }
    catch (error) {
        try {
            rmSync(tmp, { force: true });
        }
        catch { /* ignore */ }
        throw error;
    }
}
function assertStrictlyInsideNoSymlink(rootDir, candidatePath, label) {
    const rootResolved = path.resolve(rootDir);
    const abs = path.resolve(candidatePath);
    const rel = path.relative(rootResolved, abs);
    if (!rel || rel.startsWith("..") || path.isAbsolute(rel)) {
        throw new Error(`${label} escapes allowed directory: ${candidatePath}`);
    }
    let cur = rootResolved;
    for (const part of rel.split(path.sep)) {
        cur = path.join(cur, part);
        try {
            if (lstatSync(cur).isSymbolicLink()) {
                throw new Error(`${label} traverses symlink: ${cur}`);
            }
        }
        catch (error) {
            if (error?.code !== "ENOENT")
                throw error;
        }
    }
    return abs;
}
/**
 * Recovers any interrupted prior migration commit by restoring ALL originals from its backup journal (S2.31).
 * Fails closed (keeping journal & backups intact and aborting new migration) on corrupt journal, out-of-profile
 * path, symlink, missing backup file, or any read/write/rename failure.
 */
function recoverInterruptedMigrationJournal(profileDir, daemonDir) {
    const journalPath = path.join(daemonDir, "dpapi-migration-journal.json");
    try {
        const st = lstatSync(journalPath);
        if (st.isSymbolicLink()) {
            return { ok: false, error: "Interrupted DPAPI migration journal is a symlink" };
        }
    }
    catch (error) {
        if (error?.code === "ENOENT")
            return { ok: true };
        return { ok: false, error: `Cannot inspect interrupted DPAPI migration journal: ${error instanceof Error ? error.message : String(error)}` };
    }
    try {
        const parsed = JSON.parse(readFileSync(journalPath, "utf8"));
        if (!parsed ||
            parsed.version !== 1 ||
            typeof parsed.backupDir !== "string" ||
            !parsed.backupDir.trim() ||
            !Array.isArray(parsed.entries) ||
            parsed.entries.length === 0) {
            return { ok: false, error: "Interrupted DPAPI migration journal is corrupt or incomplete" };
        }
        const backupDir = assertStrictlyInsideNoSymlink(daemonDir, parsed.backupDir, "backupDir");
        // If a prior run already committed or restored all files and crashed during cleanup, finish cleanup cleanly (S2.31)!
        if (parsed.status === "committed" || parsed.status === "recovered") {
            rmSync(backupDir, { recursive: true, force: true });
            rmSync(journalPath, { force: true });
            return { ok: true };
        }
        if (parsed.status !== undefined && parsed.status !== "pending") {
            return { ok: false, error: `Unknown DPAPI migration journal status: ${String(parsed.status)}` };
        }
        // Pre-validate every entry & verify every backup file exists before mutating any file (S2.31).
        const validated = [];
        for (const entry of parsed.entries) {
            if (typeof entry?.targetPath !== "string" || typeof entry?.backupPath !== "string") {
                return { ok: false, error: "Interrupted DPAPI migration journal contains invalid entry" };
            }
            const targetPath = assertStrictlyInsideNoSymlink(profileDir, entry.targetPath, "targetPath");
            const backupPath = assertStrictlyInsideNoSymlink(backupDir, entry.backupPath, "backupPath");
            const backupStat = lstatSync(backupPath);
            if (!backupStat.isFile()) {
                return { ok: false, error: `Interrupted DPAPI migration backup is not a regular file: ${path.basename(backupPath)}` };
            }
            validated.push({ targetPath, backupPath });
        }
        for (const entry of validated) {
            const data = readFileSync(entry.backupPath);
            const restoreTmp = `${entry.targetPath}.dpapi-restore-${process.pid}-${randomBytes(4).toString("hex")}.tmp`;
            try {
                writeFileSync(restoreTmp, data, { mode: 0o600, flush: true });
                renameSync(restoreTmp, entry.targetPath);
            }
            catch (error) {
                try {
                    rmSync(restoreTmp, { force: true });
                }
                catch { /* ignore */ }
                throw error;
            }
        }
        // Persist settled `"recovered"` marker FIRST so a crash between deleting backupDir and journalPath converges cleanly (S2.31)!
        writeJournalAtomic(journalPath, {
            version: 1,
            status: "recovered",
            backupDir,
            entries: validated,
        });
        rmSync(backupDir, { recursive: true, force: true });
        rmSync(journalPath, { force: true });
        return { ok: true };
    }
    catch (error) {
        // Keep journal and backup directory intact so recovery can be retried without data loss (S2.31).
        return {
            ok: false,
            error: `Failed to recover interrupted DPAPI migration journal: ${error instanceof Error ? error.message : String(error)}`,
        };
    }
}
/**
 * Runs lossless, profile-locked, re-entrant DPAPI CurrentUser migration for a Windows profile (P1-02).
 * Stages re-wrapped files in a temp directory, verifies decrypt round-trips + read-only DB spot-checks,
 * and atomically swaps files ONLY if every staged item passes verification.
 */
export async function migrateWindowsProfileToDpapi(options) {
    const renameFile = options.renameImpl ?? renameSync;
    const profileDir = path.resolve(options.profileDir);
    // Reject symlinked profile root / daemon / devices BEFORE acquiring locks or creating directories (S2.32).
    assertProfileRootSafe(profileDir);
    const nowFn = options.now ?? (() => Date.now());
    const locks = new ProfileLockManager(profileDir, options.lockEnv);
    const runtimeLock = await locks.acquireRuntimeLock();
    try {
        return await locks.withControlLock(() => {
            const recovery = recoverInterruptedMigrationJournal(profileDir, locks.daemonDir);
            if (!recovery.ok) {
                return buildOutcome(false, [{ relativePath: "daemon/dpapi-migration-journal.json", status: "failed", error: recovery.error }], []);
            }
            const discovered = discoverMigrationCandidates(profileDir);
            const candidates = discovered.candidates;
            const files = [];
            const dbSpotChecks = [];
            const nonce = `${process.pid}-${randomBytes(4).toString("hex")}`;
            const stageDir = path.join(locks.daemonDir, `.dpapi-migration-${nonce}`);
            const backupDir = path.join(locks.daemonDir, `.dpapi-backup-${nonce}`);
            const journalPath = path.join(locks.daemonDir, "dpapi-migration-journal.json");
            const stagedWrites = [];
            const verifiedKeysByWorkspace = new Map();
            let failed = false;
            for (const badLink of discovered.symlinkErrors) {
                failed = true;
                files.push({ relativePath: badLink, status: "failed", error: "Symlink rejected during DPAPI migration" });
            }
            for (const missingKeyDb of discovered.missingKeyWorkspaces) {
                failed = true;
                dbSpotChecks.push({ dbPath: path.join(profileDir, missingKeyDb), ok: false, error: "device-secrets.db exists without key.bin" });
                files.push({ relativePath: missingKeyDb, status: "failed", error: "Missing key.bin for existing device-secrets.db" });
            }
            try {
                mkdirSync(stageDir, { recursive: true, mode: 0o700 });
                for (const item of candidates) {
                    const raw = readFileSync(item.absPath);
                    if (isDpapiEnvelope(raw)) {
                        // Already migrated: verify round-trip decrypt still succeeds (re-entrant safety).
                        try {
                            const plaintext = unwrapDpapiEnvelope(raw, options.dpapi);
                            const parsed = JSON.parse(plaintext);
                            if (item.kind === "key" && item.workspaceDir) {
                                if (typeof parsed !== "string")
                                    throw new Error("Migrated key.bin is not a base64 string");
                                const keyBuf = Buffer.from(parsed, "base64");
                                if (keyBuf.length !== 32)
                                    throw new Error("Migrated key.bin is not 32 bytes");
                                verifiedKeysByWorkspace.set(item.workspaceDir, keyBuf);
                            }
                            files.push({ relativePath: item.relativePath, status: "already_migrated" });
                        }
                        catch (error) {
                            failed = true;
                            files.push({
                                relativePath: item.relativePath,
                                status: "failed",
                                error: `Existing DPAPI blob failed verification: ${error instanceof Error ? error.message : String(error)}`,
                            });
                        }
                        continue;
                    }
                    let plaintext;
                    let parsed;
                    try {
                        plaintext = options.legacySafeStorage.decryptString(raw);
                        parsed = JSON.parse(plaintext);
                    }
                    catch (error) {
                        failed = true;
                        files.push({
                            relativePath: item.relativePath,
                            status: "failed",
                            error: `Legacy safeStorage decrypt failed: ${error instanceof Error ? error.message : String(error)}`,
                        });
                        continue;
                    }
                    if (item.kind === "connection") {
                        const rec = parsed && typeof parsed === "object" ? parsed : null;
                        if (!rec || typeof rec.token !== "string" || typeof rec.expiresAt !== "number") {
                            failed = true;
                            files.push({ relativePath: item.relativePath, status: "failed", error: "Malformed legacy connection.bin" });
                            continue;
                        }
                        // NEVER revive an expired login during migration (§4.1 line 129).
                        if (rec.expiresAt <= nowFn()) {
                            files.push({ relativePath: item.relativePath, status: "skipped_expired" });
                            continue;
                        }
                    }
                    if (item.kind === "key") {
                        if (typeof parsed !== "string") {
                            failed = true;
                            files.push({ relativePath: item.relativePath, status: "failed", error: "Legacy key.bin is not a base64 string" });
                            continue;
                        }
                        const rawKey = Buffer.from(parsed, "base64");
                        if (rawKey.length !== 32) {
                            failed = true;
                            files.push({ relativePath: item.relativePath, status: "failed", error: `Expected 32-byte key.bin, got ${rawKey.length}` });
                            continue;
                        }
                        if (item.workspaceDir)
                            verifiedKeysByWorkspace.set(item.workspaceDir, rawKey);
                    }
                    const wrapped = wrapDpapiEnvelope(plaintext, options.dpapi);
                    const stagePath = path.join(stageDir, item.relativePath.replace(/[\\/]/g, "__") + ".bin");
                    writeFileSync(stagePath, wrapped, { mode: 0o600, flush: true });
                    // Immediate round-trip decryption verification of staged file before swap.
                    const roundTrip = unwrapDpapiEnvelope(readFileSync(stagePath), options.dpapi);
                    if (roundTrip !== plaintext) {
                        failed = true;
                        files.push({ relativePath: item.relativePath, status: "failed", error: "DPAPI round-trip verification mismatch" });
                        continue;
                    }
                    stagedWrites.push({
                        stagePath,
                        backupPath: path.join(backupDir, item.relativePath.replace(/[\\/]/g, "__") + ".orig"),
                        targetPath: item.absPath,
                        relativePath: item.relativePath,
                        expectedPlaintext: plaintext,
                    });
                }
                // Read-only DB spot-check for every workspace key before committing ANY atomic swap!
                for (const [workspaceDir, keyBuf] of verifiedKeysByWorkspace.entries()) {
                    const dbPath = path.join(workspaceDir, "device-secrets.db");
                    const check = spotCheckDeviceSecretsDbReadOnly(dbPath, keyBuf);
                    dbSpotChecks.push({ dbPath, ...check });
                    if (!check.ok)
                        failed = true;
                }
                if (failed) {
                    // Leave ALL original files untouched on any verification/DB spot-check failure!
                    for (const staged of stagedWrites) {
                        files.push({ relativePath: staged.relativePath, status: "failed", error: "Aborted swap due to migration verification failure" });
                    }
                    return buildOutcome(false, files, dbSpotChecks);
                }
                // Transactional commit with backup + rollback journal: if ANY swap fails, restore all prior files (S2.31).
                if (stagedWrites.length > 0) {
                    mkdirSync(backupDir, { recursive: true, mode: 0o700 });
                    const journal = {
                        version: 1,
                        status: "pending",
                        backupDir,
                        entries: stagedWrites.map((s) => ({ targetPath: s.targetPath, backupPath: s.backupPath })),
                    };
                    for (const staged of stagedWrites) {
                        writeFileSync(staged.backupPath, readFileSync(staged.targetPath), { mode: 0o600, flush: true });
                    }
                    writeJournalAtomic(journalPath, journal);
                    const swapped = [];
                    let rollbackOk = true;
                    for (const staged of stagedWrites) {
                        const siblingTmp = `${staged.targetPath}.dpapi-swap-${process.pid}-${randomBytes(4).toString("hex")}.tmp`;
                        try {
                            writeFileSync(siblingTmp, readFileSync(staged.stagePath), { mode: 0o600, flush: true });
                            renameFile(siblingTmp, staged.targetPath);
                            swapped.push(staged);
                        }
                        catch (error) {
                            try {
                                rmSync(siblingTmp, { force: true });
                            }
                            catch { /* ignore */ }
                            failed = true;
                            files.push({
                                relativePath: staged.relativePath,
                                status: "failed",
                                error: `Atomic swap failed: ${error instanceof Error ? error.message : String(error)}`,
                            });
                            // Roll back every already-swapped file from backup so zero mixed state remains!
                            for (const prior of swapped.reverse()) {
                                try {
                                    const restoreTmp = `${prior.targetPath}.dpapi-rollback-${process.pid}-${randomBytes(4).toString("hex")}.tmp`;
                                    writeFileSync(restoreTmp, readFileSync(prior.backupPath), { mode: 0o600, flush: true });
                                    renameSync(restoreTmp, prior.targetPath);
                                }
                                catch {
                                    rollbackOk = false;
                                }
                            }
                            break;
                        }
                    }
                    if (!failed) {
                        // Mark journal committed BEFORE deleting backupDir so any crash between deletions converges safely (S2.31).
                        try {
                            writeJournalAtomic(journalPath, { ...journal, status: "committed" });
                        }
                        catch (markErr) {
                            failed = true;
                            files.push({
                                relativePath: "daemon/dpapi-migration-journal.json",
                                status: "failed",
                                error: `Failed to settle committed migration journal: ${markErr instanceof Error ? markErr.message : String(markErr)}`,
                            });
                        }
                        if (!failed) {
                            for (const staged of swapped) {
                                files.push({ relativePath: staged.relativePath, status: "migrated" });
                            }
                            try {
                                rmSync(backupDir, { recursive: true, force: true });
                            }
                            catch { /* retried via committed journal */ }
                            if (!existsSync(backupDir)) {
                                try {
                                    rmSync(journalPath, { force: true });
                                }
                                catch { /* retried via committed journal */ }
                            }
                        }
                    }
                    else {
                        for (const prior of swapped) {
                            files.push({ relativePath: prior.relativePath, status: "failed", error: "Rolled back after partial commit failure" });
                        }
                        if (rollbackOk) {
                            let settledRecovered = false;
                            try {
                                writeJournalAtomic(journalPath, { ...journal, status: "recovered" });
                                settledRecovered = true;
                            }
                            catch {
                                // Keep journal + backupDir intact for next recovery attempt (S2.31).
                            }
                            if (settledRecovered) {
                                try {
                                    rmSync(backupDir, { recursive: true, force: true });
                                }
                                catch { /* retried via recovered journal */ }
                                if (!existsSync(backupDir)) {
                                    try {
                                        rmSync(journalPath, { force: true });
                                    }
                                    catch { /* retried via recovered journal */ }
                                }
                            }
                        }
                    }
                }
                return buildOutcome(!failed, files, dbSpotChecks);
            }
            finally {
                try {
                    rmSync(stageDir, { recursive: true, force: true });
                }
                catch { /* ignore */ }
            }
        });
    }
    finally {
        try {
            runtimeLock.release();
        }
        catch { /* ignore */ }
    }
}
function buildOutcome(ok, files, dbSpotChecks) {
    return {
        ok,
        migratedCount: files.filter((f) => f.status === "migrated").length,
        alreadyMigratedCount: files.filter((f) => f.status === "already_migrated").length,
        skippedExpiredCount: files.filter((f) => f.status === "skipped_expired").length,
        failedCount: files.filter((f) => f.status === "failed").length,
        files,
        dbSpotChecks,
    };
}
