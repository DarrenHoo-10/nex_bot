import { describe, expect, it } from "vitest";
import { deriveScopeKey, endVerifiedProcessTree, endVerifiedProcessTreeWithOutcome, listPosixDescendants, snapshotPosixProcesses, strictSameProcessStart, verifyProcessTreeExited, verifyTerminalOwnership, } from "./ownership.ts";
describe("scope derivation and ownership verification (Stage 0 / R04 / P0.01 / P1.01)", () => {
    it("produces distinct 64-hex scopeKey and 16-hex endpointHash across accounts, devices, profiles and OS users", () => {
        const base = {
            osUser: "alice",
            profileDir: "/home/alice/.nexbot/default",
            origin: "https://core.example.test",
            workspaceCoreId: "ws-core-a",
            deviceId: "dev-a",
        };
        const a = deriveScopeKey(base, "linux");
        expect(a.scopeKey).toMatch(/^[0-9a-f]{64}$/);
        expect(a.endpointHash).toBe(a.scopeKey.slice(0, 16));
        expect(deriveScopeKey({ ...base, workspaceCoreId: "ws-core-b" }, "linux").scopeKey).not.toBe(a.scopeKey);
        expect(deriveScopeKey({ ...base, profileDir: "/home/alice/.nexbot/profile-2" }, "linux").scopeKey).not.toBe(a.scopeKey);
        expect(deriveScopeKey({ ...base, deviceId: "dev-b" }, "linux").scopeKey).not.toBe(a.scopeKey);
        expect(deriveScopeKey({ ...base, osUser: "bob" }, "linux").scopeKey).not.toBe(a.scopeKey);
    });
    it("approves only open launched provenance with complete address, pid and verified live creation time (P0.01)", async () => {
        const { scopeKey } = deriveScopeKey({
            osUser: "alice",
            profileDir: "/data/a",
            origin: "https://core.test",
            workspaceCoreId: "ws-1",
            deviceId: "dev-1",
        }, "linux");
        const provenance = {
            launchId: "launch-uuid-1",
            scopeKey,
            engine: "claude",
            nativeId: "00000000-0000-4000-8000-000000000001",
            provisionalRef: null,
            configDir: "/home/alice/.claude",
            originSource: "launched",
            address: "t-1",
            pid: 4242,
            processCreateTime: "Sun Nov 15 09:00:00 2026",
            createdAt: 1000,
            endedAt: null,
        };
        const terminal = {
            address: "t-1",
            state: "live",
            pid: 4242,
            labels: {
                nexbot: "1",
                "nexbot.engine": "claude",
                "nexbot.native": provenance.nativeId,
                "nexbot.scope": scopeKey,
                "nexbot.launchId": "launch-uuid-1",
            },
        };
        const ok = await verifyTerminalOwnership({
            expectedScopeKey: scopeKey,
            expectedLaunchId: "launch-uuid-1",
            address: "t-1",
            terminal,
            provenance,
            readProcessCreateTime: async () => "Sun Nov 15 09:00:00 2026",
        });
        expect(ok).toEqual({ owned: true, provenance, pid: 4242 });
        // Closed/ended launch record MUST be rejected
        expect(await verifyTerminalOwnership({
            expectedScopeKey: scopeKey,
            address: "t-1",
            terminal,
            provenance: { ...provenance, endedAt: 2000 },
            readProcessCreateTime: async () => "Sun Nov 15 09:00:00 2026",
        })).toMatchObject({ owned: false, reason: "launch_ended" });
        // Incomplete intent (missing address, pid, or processCreateTime) MUST be rejected
        expect(await verifyTerminalOwnership({
            expectedScopeKey: scopeKey,
            address: "t-1",
            terminal,
            provenance: { ...provenance, address: null },
            readProcessCreateTime: async () => "Sun Nov 15 09:00:00 2026",
        })).toMatchObject({ owned: false, reason: "incomplete_provenance" });
        expect(await verifyTerminalOwnership({
            expectedScopeKey: scopeKey,
            address: "t-1",
            terminal,
            provenance: { ...provenance, pid: null },
            readProcessCreateTime: async () => "Sun Nov 15 09:00:00 2026",
        })).toMatchObject({ owned: false, reason: "incomplete_provenance" });
        expect(await verifyTerminalOwnership({
            expectedScopeKey: scopeKey,
            address: "t-1",
            terminal,
            provenance: { ...provenance, processCreateTime: null },
            readProcessCreateTime: async () => "Sun Nov 15 09:00:00 2026",
        })).toMatchObject({ owned: false, reason: "incomplete_provenance" });
        // Failed or null live createTime read MUST fail closed (process_unverified), NEVER owned: true
        expect(await verifyTerminalOwnership({
            expectedScopeKey: scopeKey,
            address: "t-1",
            terminal,
            provenance,
            readProcessCreateTime: async () => null,
        })).toMatchObject({ owned: false, reason: "process_unverified" });
        expect(await verifyTerminalOwnership({
            expectedScopeKey: scopeKey,
            address: "t-1",
            terminal,
            provenance,
            readProcessCreateTime: async () => { throw new Error("ps failed"); },
        })).toMatchObject({ owned: false, reason: "process_unverified" });
        // Expected launchId mismatch is rejected
        expect(await verifyTerminalOwnership({
            expectedScopeKey: scopeKey,
            expectedLaunchId: "other-launch-id",
            address: "t-1",
            terminal,
            provenance,
            readProcessCreateTime: async () => "Sun Nov 15 09:00:00 2026",
        })).toMatchObject({ owned: false, reason: "label_mismatch" });
        // Scanned / missing provenance / missing scope label / PID reuse / PID mismatch are all rejected
        expect(await verifyTerminalOwnership({ expectedScopeKey: scopeKey, address: "t-1", terminal, provenance: null })).toMatchObject({ owned: false, reason: "unproven_origin" });
        expect(await verifyTerminalOwnership({ expectedScopeKey: scopeKey, address: "t-1", terminal, provenance: { ...provenance, originSource: "scanned" } })).toMatchObject({ owned: false, reason: "unproven_origin" });
        expect(await verifyTerminalOwnership({ expectedScopeKey: scopeKey, address: "t-1", terminal: { ...terminal, labels: { nexbot: "1", "nexbot.engine": "claude" } }, provenance })).toMatchObject({ owned: false, reason: "scope_mismatch" });
        expect(await verifyTerminalOwnership({ expectedScopeKey: scopeKey, address: "t-1", terminal, provenance, readProcessCreateTime: async () => "Mon Nov 16 12:34:56 2026" })).toMatchObject({ owned: false, reason: "pid_reused" });
        expect(await verifyTerminalOwnership({ expectedScopeKey: scopeKey, address: "t-1", terminal: { ...terminal, pid: 9999 }, provenance })).toMatchObject({ owned: false, reason: "pid_mismatch" });
    });
    it("discovers transitive POSIX descendants and process-group members with creation times, and fails closed when ps fails (P1.01)", async () => {
        const fakePs = async () => ({
            code: 0,
            stdout: [
                "  100    1  100 Sun Nov 15 09:00:00 2026",
                "  200  100  100 Sun Nov 15 09:00:01 2026",
                "  201  200  100 Sun Nov 15 09:00:02 2026",
                "  202    1  100 Sun Nov 15 09:00:03 2026",
                "  300    1  300 Sun Nov 15 09:00:04 2026",
            ].join("\n"),
        });
        const descendants = await listPosixDescendants(100, fakePs);
        expect(descendants?.map((d) => d.pid).sort((a, b) => a - b)).toEqual([200, 201, 202]);
        const failedPs = async () => ({ code: 1, stdout: "" });
        expect(await listPosixDescendants(100, failedPs)).toBeNull();
        // Partial output with non-zero exit code MUST be rejected (P1.01)
        const partialPs = async () => ({ code: 1, stdout: "  100    1  100 Sun Nov 15 09:00:00 2026\n" });
        expect(await snapshotPosixProcesses(partialPs)).toBeNull();
        // Missing root while an orphaned/group member still exists refuses to signal unverified PIDs and returns false (P1.01)
        const sentSignals = [];
        const orphanPs = async () => ({
            code: 0,
            stdout: "  202    1  100 Sun Nov 15 09:00:03 2026\n",
        });
        expect(await endVerifiedProcessTree(100, {
            platform: "linux",
            timeoutMs: 120,
            expectedCreateTime: "Sun Nov 15 09:00:00 2026",
            run: orphanPs,
            signal: (target, sig) => { sentSignals.push([target, sig]); },
        })).toBe(false);
        expect(sentSignals).toEqual([]);
        // Root disappearing after initial verified snapshot while descendant stays alive MUST keep waiting/checking and return false (P1.01)
        let callCount = 0;
        const childSurvivesPs = async () => {
            callCount += 1;
            if (callCount === 1) {
                return {
                    code: 0,
                    stdout: [
                        "  100    1  100 Sun Nov 15 09:00:00 2026",
                        "  200  100  100 Sun Nov 15 09:00:01 2026",
                    ].join("\n"),
                };
            }
            return { code: 0, stdout: "  200    1  100 Sun Nov 15 09:00:01 2026\n" };
        };
        const treeSignals = [];
        expect(await endVerifiedProcessTree(100, {
            platform: "linux",
            timeoutMs: 100,
            expectedCreateTime: "Sun Nov 15 09:00:00 2026",
            run: childSurvivesPs,
            signal: (target, sig) => { treeSignals.push([target, sig]); },
        })).toBe(false);
        expect(treeSignals.some(([target, sig]) => target === 200 && sig === "SIGKILL")).toBe(true);
        // Windows: root disappearing while verified descendant still lives MUST return false (P1.01)
        let winCalls = 0;
        const winChildSurvives = async (file) => {
            if (file === "taskkill")
                return { code: 0, stdout: "" };
            winCalls += 1;
            if (winCalls === 1) {
                return { code: 0, stdout: "500 1 133800000000000000\n501 500 133800000000000100\n" };
            }
            return { code: 0, stdout: "501 500 133800000000000100\n" };
        };
        expect(await endVerifiedProcessTree(500, {
            platform: "win32",
            timeoutMs: 100,
            expectedCreateTime: "133800000000000000",
            run: winChildSurvives,
        })).toBe(false);
        // Read-only verifyProcessTreeExited reports alive_or_unverified when root vanished but group/descendant remains (P1.01)
        expect(await verifyProcessTreeExited(100, {
            platform: "linux",
            expectedCreateTime: "Sun Nov 15 09:00:00 2026",
            run: orphanPs,
        })).toBe("alive_or_unverified");
        expect(await verifyProcessTreeExited(100, {
            platform: "linux",
            expectedCreateTime: "Sun Nov 15 09:00:00 2026",
            run: async () => ({ code: 0, stdout: "  300    1  300 Sun Nov 15 09:00:04 2026\n" }),
        })).toBe("exited");
    });
    it("rejects Windows reused PID even when FILETIME differs by less than 2 seconds, issuing zero kill calls (R5.01)", async () => {
        const originalFileTime = "133800000000000000";
        // Differs by 500ms (5,000,000 ticks — well inside liveness.ts's 2s tolerance, MUST fail strict ownership check!)
        const reusedFileTime = "133800000005000000";
        expect(strictSameProcessStart(originalFileTime, originalFileTime)).toBe("match");
        expect(strictSameProcessStart(originalFileTime, reusedFileTime)).toBe("mismatch");
        const { scopeKey } = deriveScopeKey({
            osUser: "alice",
            profileDir: "C:\\data\\a",
            origin: "https://core.test",
            workspaceCoreId: "ws-1",
            deviceId: "dev-1",
        }, "win32");
        const provenance = {
            launchId: "launch-win-1",
            scopeKey,
            engine: "claude",
            nativeId: "00000000-0000-4000-8000-000000000002",
            provisionalRef: null,
            configDir: "C:\\Users\\alice\\.claude",
            originSource: "launched",
            address: "t-win",
            pid: 7777,
            processCreateTime: originalFileTime,
            createdAt: 1000,
            endedAt: null,
        };
        const terminal = {
            address: "t-win",
            state: "live",
            pid: 7777,
            labels: {
                nexbot: "1",
                "nexbot.engine": "claude",
                "nexbot.native": provenance.nativeId,
                "nexbot.scope": scopeKey,
                "nexbot.launchId": "launch-win-1",
            },
        };
        expect(await verifyTerminalOwnership({
            expectedScopeKey: scopeKey,
            expectedLaunchId: "launch-win-1",
            address: "t-win",
            terminal,
            provenance,
            readProcessCreateTime: async () => reusedFileTime,
        })).toMatchObject({ owned: false, reason: "pid_reused" });
        // Pre-kill snapshot on Windows also rejects <2s FILETIME mismatch with ZERO taskkill invocations
        const invoked = [];
        const res = await endVerifiedProcessTreeWithOutcome(7777, {
            platform: "win32",
            expectedCreateTime: originalFileTime,
            run: async (file) => {
                invoked.push(file);
                if (file === "taskkill")
                    return { code: 0, stdout: "" };
                return { code: 0, stdout: `7777 1 ${reusedFileTime}\n` };
            },
        });
        expect(res).toBe("failed");
        expect(invoked).not.toContain("taskkill");
    });
    it("aborts endVerifiedProcessTreeWithOutcome before initial signal and before SIGKILL escalation when shouldAbort flips (P1.03)", async () => {
        // 1. Abort during initial snapshot before ANY signal is delivered
        let abortedBeforeTerm = false;
        const signalsBeforeTerm = [];
        const outcome1 = await endVerifiedProcessTreeWithOutcome(100, {
            platform: "linux",
            timeoutMs: 100,
            expectedCreateTime: "Sun Nov 15 09:00:00 2026",
            shouldAbort: () => abortedBeforeTerm,
            run: async () => {
                abortedBeforeTerm = true;
                return { code: 0, stdout: "  100    1  100 Sun Nov 15 09:00:00 2026\n" };
            },
            signal: (target, sig) => { signalsBeforeTerm.push([target, sig]); },
        });
        expect(outcome1).toBe("aborted");
        expect(signalsBeforeTerm).toEqual([]);
        // 2. Abort after SIGTERM during wait loop -> MUST abort before SIGKILL escalation
        let abortedBeforeKill = false;
        let psCalls = 0;
        const signalsBeforeKill = [];
        const outcome2 = await endVerifiedProcessTreeWithOutcome(100, {
            platform: "linux",
            timeoutMs: 50,
            expectedCreateTime: "Sun Nov 15 09:00:00 2026",
            shouldAbort: () => abortedBeforeKill,
            run: async () => {
                psCalls += 1;
                if (psCalls >= 2)
                    abortedBeforeKill = true;
                return { code: 0, stdout: "  100    1  100 Sun Nov 15 09:00:00 2026\n" };
            },
            signal: (target, sig) => { signalsBeforeKill.push([target, sig]); },
        });
        expect(outcome2).toBe("aborted");
        expect(signalsBeforeKill.some(([, sig]) => sig === "SIGTERM")).toBe(true);
        expect(signalsBeforeKill.some(([, sig]) => sig === "SIGKILL")).toBe(false);
    });
});
