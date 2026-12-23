import { mkdtempSync, rmSync } from "node:fs";
import { randomBytes } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { CoreStore, hash, now } from "./store.ts";
import { DeviceGateway, normalizeMachineId } from "./devices.ts";
import { CliWorktreeAliasStore } from "./cli-agents/worktree-aliases.ts";
describe("stable per-machine device_id", () => {
    const dirs = [];
    afterEach(() => {
        for (const dir of dirs.splice(0))
            rmSync(dir, { recursive: true, force: true });
    });
    function setup() {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-device-id-"));
        dirs.push(dir);
        const store = new CoreStore(dir, randomBytes(32), "test-token");
        const gateway = new DeviceGateway(store, () => { });
        const aliases = new CliWorktreeAliasStore(store);
        return { store, gateway, aliases };
    }
    it("reuses the same device_id across revoke and re-pair, rotates credentials, and keeps worktree aliases", () => {
        const { store, gateway, aliases } = setup();
        const machineId = "A1234567-1234-4234-8234-123456789012";
        const first = gateway.pair("darren-win-1", "session-1", "windows", machineId);
        aliases.upsert({
            deviceId: first.deviceId,
            repoRoot: "D:\\ProgrammingProjects\\nex_bot",
            path: "D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\wt-1",
            name: "长期优化",
        });
        gateway.revoke(first.deviceId);
        expect(store.get("SELECT status FROM devices WHERE id=?", first.deviceId)?.status).toBe("revoked");
        const second = gateway.pair("darren-win-1", "session-2", "windows", machineId.toLowerCase());
        expect(second.deviceId).toBe(first.deviceId);
        expect(second.token).not.toBe(first.token);
        expect(store.get("SELECT COUNT(*) n FROM devices WHERE machine_id=?", normalizeMachineId(machineId))?.n).toBe(1);
        expect(store.get("SELECT status, session_id, revoked_at FROM devices WHERE id=?", first.deviceId)).toMatchObject({
            status: "bound",
            session_id: "session-2",
            revoked_at: null,
        });
        expect(store.get("SELECT status FROM device_credentials WHERE access_hash=?", hash(first.token))?.status).toBe("revoked");
        expect(store.get("SELECT status FROM device_credentials WHERE access_hash=?", hash(second.token))?.status).toBe("active");
        expect(aliases.listAll(second.deviceId).map((entry) => entry.name)).toEqual(["长期优化"]);
        gateway.close();
        store.close();
    });
    it("adopts a pre-migration device via client_sessions.client_instance_hash on re-pair", () => {
        const { store, gateway } = setup();
        const instanceId = "b1234567-1234-4234-8234-123456789012";
        const instanceHash = hash(instanceId.toLowerCase());
        const ts = now();
        store.insert("user_sessions", {
            id: "legacy-session",
            workspace_id: store.workspace,
            user_id: store.owner,
            token_hash: hash("legacy-session-token"),
            protocol: "local",
            external_identity_id: null,
            upstream_session_ref: null,
            revocation_mode: "local",
            status_checked_at: ts,
            created_at: ts,
            expires_at: ts + 60_000,
        });
        store.insert("client_sessions", { session_id: "legacy-session", name: "darren-win-1", last_seen_at: ts, client_instance_hash: instanceHash });
        const legacy = gateway.pair("darren-win-1", "legacy-session", "windows");
        expect(store.get("SELECT machine_id FROM devices WHERE id=?", legacy.deviceId)?.machine_id).toBeNull();
        gateway.revoke(legacy.deviceId);
        const next = gateway.pair("darren-win-1", "new-session", "windows", instanceHash);
        expect(next.deviceId).toBe(legacy.deviceId);
        expect(store.get("SELECT machine_id, status FROM devices WHERE id=?", legacy.deviceId)).toEqual({
            machine_id: instanceHash,
            status: "bound",
        });
        gateway.close();
        store.close();
    });
    it("reuses Linux device_id when claimPairingCode passes the same machineId", () => {
        const { store, gateway } = setup();
        const machineId = "c1234567-1234-4234-8234-123456789012";
        const code1 = gateway.createPairingCode("ubuntu-box").code;
        const first = gateway.claimPairingCode(code1, "ubuntu-box", machineId);
        expect(first).toBeTruthy();
        gateway.revoke(first.deviceId);
        const code2 = gateway.createPairingCode("ubuntu-box").code;
        const second = gateway.claimPairingCode(code2, "ubuntu-box", machineId);
        expect(second?.deviceId).toBe(first.deviceId);
        expect(second?.token).not.toBe(first.token);
        gateway.close();
        store.close();
    });
    it("retires an offline record of the same computer once the new one reports the same native sessions", () => {
        const { store, gateway, aliases } = setup();
        const session = (deviceId, nativeId) => store.insert("cli_agent_sessions", {
            key: `${deviceId}:codex:${nativeId}`, device_id: deviceId, engine: "codex", native_id: nativeId,
            config_dir: "/Users/me/.codex", cwd: "/Users/me/repo", state: "idle",
            last_activity_at: now(), first_seen_at: now(), updated_at: now(),
        });
        const shared = "019b0000-0000-7000-8000-000000000001";
        const old = gateway.pair("我的 MacBook Pro", undefined, "macos", "11111111-1111-4111-8111-111111111111");
        const other = gateway.pair("我的 MacBook Pro", undefined, "macos", "33333333-3333-4333-8333-333333333333");
        const renamed = gateway.pair("别的 Mac", undefined, "macos", "44444444-4444-4444-8444-444444444444");
        session(old.deviceId, shared);
        session(other.deviceId, "019b0000-0000-7000-8000-000000000002");
        session(renamed.deviceId, shared);
        aliases.upsert({ deviceId: old.deviceId, repoRoot: "/Users/me/repo", path: "/Users/me/wt-1", name: "长期优化" });
        const fresh = gateway.pair("我的 MacBook Pro", undefined, "macos", "22222222-2222-4222-8222-222222222222");
        expect(fresh.deviceId).not.toBe(old.deviceId);
        session(fresh.deviceId, shared);
        expect(gateway.retireSupersededBy(fresh.deviceId)).toEqual([old.deviceId]);
        expect(store.get("SELECT status FROM devices WHERE id=?", old.deviceId)?.status).toBe("revoked");
        // No shared session, or a different name: not provably the same computer.
        expect(store.get("SELECT status FROM devices WHERE id=?", other.deviceId)?.status).toBe("bound");
        expect(store.get("SELECT status FROM devices WHERE id=?", renamed.deviceId)?.status).toBe("bound");
        expect(aliases.listAll(fresh.deviceId).map((entry) => entry.name)).toEqual(["长期优化"]);
        expect(gateway.retireSupersededBy(fresh.deviceId)).toEqual([]);
        gateway.close();
        store.close();
    });
});
