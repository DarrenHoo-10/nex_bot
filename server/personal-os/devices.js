import { randomBytes, timingSafeEqual } from "node:crypto";
import { WebSocket, WebSocketServer } from "ws";
import { hash, id, now, text } from "./store.ts";
import { leaseResources, resourceNames, waitingKey } from "./device-leases.ts";
import { parseCliAgentsCapability } from "../../shared/cli-agents.ts";
import { isCollectorErrorCode } from "../../shared/cli-stats.ts";
import { inferClientPlatform, isNexBotUpgradeActive, parseDeviceNexBotReportedInfo, parseDeviceNexBotUpgradeStatus, parseDeviceTelemetry, } from "../../shared/device-telemetry.ts";
import { newerVersion } from "./client-updates.ts";
import { resolveOwnerNexIdentity } from "./cli-agents/tokendance-client.ts";
import { maskDeep, parseExactSecretTemplate, parseSecretRef, secretRefsIn } from "../../shared/secrets.ts";
import { Vault } from "./vault.ts";
import { isDeviceRead } from "./computer.ts";
import { retentionKey } from "./call-retention.ts";
import { COMPUTER_PREVIEW_PROTOCOL_VERSION, PREVIEW_MAX_JPEG_BYTES, PREVIEW_MAX_SEQ, isValidPreviewDimensions, parseComputerPointer, parseJpegDimensions, } from "../../shared/computer-preview.ts";
const PREVIEW_PAUSE_REASONS = new Set([
    "no_window",
    "desktop_scope",
    "window_gone",
    "window_hidden",
    "screen_locked",
    "permission",
    "capture_failed",
]);
const PREVIEW_MAX_JPEG_BASE64_LEN = Math.ceil(PREVIEW_MAX_JPEG_BYTES / 3) * 4;
const BASE64_PATTERN = /^[A-Za-z0-9+/]+={0,2}$/;
function parseArgsObject(raw) {
    if (typeof raw !== "string" || !raw)
        return {};
    try {
        const parsed = JSON.parse(raw);
        return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
    }
    catch {
        return {};
    }
}
function parseComputerFrame(event) {
    if (typeof event.streamId !== "string" || event.streamId.length === 0 || event.streamId.length > 128)
        return null;
    if (typeof event.seq !== "number" || !Number.isSafeInteger(event.seq) || event.seq < 0 || event.seq > PREVIEW_MAX_SEQ)
        return null;
    if (typeof event.callId !== "string" || event.callId.length === 0 || event.callId.length > 128)
        return null;
    if (event.generation !== undefined && (typeof event.generation !== "number" || !Number.isSafeInteger(event.generation) || event.generation < 1))
        return null;
    if (typeof event.capturedAt !== "number" || !Number.isFinite(event.capturedAt) || event.capturedAt < 0)
        return null;
    if (!isValidPreviewDimensions(event.width, event.height))
        return null;
    const rawWin = event.window;
    if (!rawWin || typeof rawWin !== "object" || Array.isArray(rawWin))
        return null;
    const win = rawWin;
    if (typeof win.pid !== "number" || !Number.isSafeInteger(win.pid) || win.pid <= 0)
        return null;
    if (typeof win.windowId !== "number" || !Number.isSafeInteger(win.windowId) || win.windowId <= 0)
        return null;
    if (win.app !== undefined && typeof win.app !== "string")
        return null;
    if (win.title !== undefined && typeof win.title !== "string")
        return null;
    let jpegBytes;
    let jpeg;
    if (event.jpeg !== undefined) {
        if (typeof event.jpeg !== "string" || event.jpeg.length === 0 || event.jpeg.length > PREVIEW_MAX_JPEG_BASE64_LEN)
            return null;
        if (event.jpeg.length % 4 === 1 || (event.jpeg.includes("=") && event.jpeg.length % 4 !== 0))
            return null;
        if (!BASE64_PATTERN.test(event.jpeg))
            return null;
        const decoded = Buffer.from(event.jpeg, "base64");
        if (decoded.byteLength === 0 || decoded.byteLength > PREVIEW_MAX_JPEG_BYTES)
            return null;
        const bytes = new Uint8Array(decoded.buffer, decoded.byteOffset, decoded.byteLength);
        const dims = parseJpegDimensions(bytes);
        if (!dims || dims.width !== event.width || dims.height !== event.height)
            return null;
        jpegBytes = bytes;
        jpeg = event.jpeg;
    }
    return {
        frame: {
            type: "computer.frame",
            streamId: event.streamId,
            seq: event.seq,
            callId: event.callId,
            ...(typeof event.generation === "number" ? { generation: event.generation } : {}),
            capturedAt: event.capturedAt,
            window: {
                pid: win.pid,
                windowId: win.windowId,
                ...(typeof win.app === "string" ? { app: win.app.slice(0, 200) } : {}),
                ...(typeof win.title === "string" ? { title: win.title.slice(0, 500) } : {}),
            },
            width: event.width,
            height: event.height,
            ...(jpeg !== undefined ? { jpeg } : {}),
        },
        ...(jpegBytes ? { jpegBytes } : {}),
    };
}
function parseComputerPaused(event) {
    if (typeof event.streamId !== "string" || event.streamId.length === 0 || event.streamId.length > 128)
        return null;
    if (event.callId !== undefined && (typeof event.callId !== "string" || event.callId.length === 0 || event.callId.length > 128))
        return null;
    if (event.generation !== undefined && (typeof event.generation !== "number" || !Number.isSafeInteger(event.generation) || event.generation < 1))
        return null;
    if (typeof event.reason !== "string" || !PREVIEW_PAUSE_REASONS.has(event.reason))
        return null;
    return {
        type: "computer.preview.paused",
        streamId: event.streamId,
        ...(typeof event.callId === "string" ? { callId: event.callId } : {}),
        ...(typeof event.generation === "number" ? { generation: event.generation } : {}),
        reason: event.reason,
    };
}
/** How long a device has to take a delivered call. Sent as a duration (`leaseMs`) so the device never has to compare its clock with Core's. */
export const DEVICE_LEASE_MS = 30_000;
/** Overall device call execution deadline (allows long-running commands up to 110 s without violating the 30 s take-lease CHECK constraint). */
export const DEVICE_DEADLINE_MS = 120_000;
/** Hard upper bound for transient per-call mask entries retained in memory. */
const CALL_MASK_TTL_MS = DEVICE_DEADLINE_MS + 60_000;
/** A Linux pairing code works once, within ten minutes. */
export const PAIRING_CODE_TTL_MS = 10 * 60_000;
/** 32 symbols without 0/O/1/I, so a code read off a screen is typed correctly; 12 of them carry 60 random bits. */
const PAIRING_CODE_ALPHABET = "23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const MAX_PAIRING_CODES = 20;
/** Letters and digits only, upper case: a code pasted with dashes, spaces or in lower case still matches. */
export function normalizePairingCode(code) {
    return typeof code === "string" ? code.toUpperCase().replace(/[^0-9A-Z]/g, "").slice(0, 32) : "";
}
/** Normalizes a client-supplied machine identifier into the same SHA-256 hex digest
 * format used by `client_sessions.client_instance_hash`, so old and new clients match. */
export function normalizeMachineId(value) {
    if (typeof value !== "string")
        return undefined;
    const trimmed = value.trim();
    if (trimmed.length < 8 || trimmed.length > 256)
        return undefined;
    for (let index = 0; index < trimmed.length; index++) {
        const code = trimmed.charCodeAt(index);
        if (code < 0x20 || code === 0x7f)
            return undefined;
    }
    return hash(trimmed.toLowerCase());
}
/** Maximum wait for a restarting device to reconnect after a remote NexBot upgrade. */
const NEXBOT_UPGRADE_RESTART_TIMEOUT_MS = 5 * 60_000;
/** Maximum idle duration without progress during checking/downloading/installing. */
const NEXBOT_UPGRADE_STEP_TIMEOUT_MS = 15 * 60_000;
/** Keep terminal upgrade outcomes visible briefly so polls/UI can observe them. */
const NEXBOT_UPGRADE_TERMINAL_TTL_MS = 10 * 60_000;
/** Maximum number of unknown device calls sent in one paginated `reconcile` frame (syncProtocol=2). */
export const RECONCILE_PAGE_SIZE = 100;
export class DeviceGateway {
    store;
    changed;
    sockets = new Map();
    pending = new Map();
    wss = new WebSocketServer({ noServer: true, maxPayload: 36 * 1024 * 1024 });
    hostDeviceId;
    leases;
    /** Recheck the sending conversation when a phone call leaves the per-device queue. */
    phoneAllowed;
    /** Agent mode: gets the `cli.*` traffic of devices that declared `cliAgents` in their hello. */
    cli;
    /** Live computer preview hub: receives frames, pause notices, step transitions and link state. */
    computerPreview;
    /** Dropped `computer.frame` / `computer.preview.paused` messages (undeclared device or invalid payload). */
    droppedPreviewMessages = 0;
    /** Personal secret vault for transient secretMaterial delivery and double-masking. */
    vault;
    /** Optional release manifest source used to enrich devices with latest NexBot versions & upgrades. */
    updates;
    /** Identifies whether a task originated from an external channel (e.g. Feishu) for vault audit channel tagging. */
    externalChannel;
    /** Transient in-memory mask entries keyed by in-flight callId (never persisted, bounded by TTL). */
    callMasks = new Map();
    /** devices whose current connection declared a valid `cliAgents` capability */
    cliCaps = new Map();
    /** Devices whose current live connection declared `computerPreview: true` in its `hello`. */
    computerPreviewCaps = new Set();
    /** Live NexBot installation info reported by connected computer devices. */
    nexbotInfos = new Map();
    /** Active or recent remote NexBot background upgrade states per device. */
    nexbotUpgrades = new Map();
    /** Active credential ID bound to each live WebSocket connection (F02). */
    socketCredentials = new Map();
    /** Supported capabilities declared by the CURRENT live WebSocket connection's `hello` handshake. */
    connectionSupported = new Map();
    /** HTTP Host header observed on each device's active DCP WebSocket upgrade. */
    connectionHosts = new Map();
    /** Active syncProtocol=2 coordination state per WebSocket until both DCP and CLI reconcile finish. */
    syncStates = new Map();
    /** Unknown device call IDs explicitly reconciled by the current connection (fenced for writes, non-blocking for conflict-free reads, S1.07). */
    reconciledUnknownCalls = new Map();
    /** In-memory host load metrics reported periodically by connected dev machines. */
    telemetry = new Map();
    cpuHistories = new Map();
    /** Unspent Linux pairing codes by digest. Memory only: a Core restart just invalidates them. */
    pairingCodes = new Map();
    /** A device reported the outcome of a call (including a reconciled unknown one). */
    onCallSettled;
    /** A device was revoked; listeners clean up links and open dispatches for it. */
    onDeviceRevoked;
    /** Optional handler to mint TokenDance collector bootstrap credentials for a standalone device. */
    onCollectorBootstrap;
    /** Optional provider returning external-bot wake metadata for a linked device. */
    wakeInfo;
    /** Optional handler to wake a sleeping external-bot cloud computer before failing offline calls. */
    onWakeDevice;
    onlineWaiters = new Map();
    alive = new Set();
    /** Calls to one device run one at a time; parallel tool calls wait their turn instead of failing. */
    queues = new Map();
    heartbeatTimer;
    pruneExpiredCallMasks(currentTime = now()) {
        for (const [callId, record] of this.callMasks) {
            if (record.expiresAt <= currentTime)
                this.callMasks.delete(callId);
        }
    }
    heartbeat() {
        this.pruneExpiredCallMasks();
        this.reapStaleNexBotUpgrades();
        for (const [deviceId, ws] of this.sockets) {
            if (this.connectionSupported.get(ws)?.has("device.phone") && !this.phoneSessionActive(deviceId)) {
                this.revoke(deviceId);
                continue;
            }
            if (!this.alive.delete(ws)) {
                ws.terminate();
                continue;
            }
            if (ws.readyState === WebSocket.OPEN)
                ws.ping();
        }
    }
    recordTelemetry(deviceId, sample) {
        const history = this.cpuHistories.get(deviceId) ?? [];
        history.push(sample.cpuPercent);
        if (history.length > 12)
            history.splice(0, history.length - 12);
        this.cpuHistories.set(deviceId, history);
        this.telemetry.set(deviceId, { ...sample, cpuHistory: [...history] });
    }
    isDeviceOnline(deviceId) {
        return this.isDeviceSynced(deviceId);
    }
    activeCallsOnDevice(deviceId) {
        let count = 0;
        for (const pending of this.pending.values()) {
            if (pending.deviceId === deviceId)
                count++;
        }
        return count || Number(this.queues.has(deviceId));
    }
    authenticateDeviceToken(token) {
        if (!token || token.length > 200)
            return undefined;
        const credential = this.store.get("SELECT device_id FROM device_credentials WHERE access_hash=? AND status='active' AND access_expires_at>?", hash(token), now());
        if (!credential)
            return undefined;
        const device = this.store.get("SELECT id FROM devices WHERE id=? AND status='bound'", credential.device_id);
        return device ? String(device.id) : undefined;
    }
    waitForDeviceOnline(deviceId, timeoutMs = 25_000) {
        if (this.isDeviceOnline(deviceId))
            return Promise.resolve(true);
        return new Promise((resolve) => {
            const done = (online) => {
                clearTimeout(timer);
                const set = this.onlineWaiters.get(deviceId);
                if (set) {
                    set.delete(onOnline);
                    if (!set.size)
                        this.onlineWaiters.delete(deviceId);
                }
                resolve(online);
            };
            const onOnline = () => done(true);
            const timer = setTimeout(() => done(this.isDeviceOnline(deviceId)), Math.max(100, timeoutMs));
            timer.unref?.();
            let set = this.onlineWaiters.get(deviceId);
            if (!set) {
                set = new Set();
                this.onlineWaiters.set(deviceId, set);
            }
            set.add(onOnline);
        });
    }
    notifyDeviceOnline(deviceId) {
        const waiters = this.onlineWaiters.get(deviceId);
        if (!waiters)
            return;
        this.onlineWaiters.delete(deviceId);
        for (const fn of waiters)
            fn();
    }
    telemetryOf(deviceId) {
        return this.telemetry.get(deviceId);
    }
    reapStaleNexBotUpgrades(currentTime = now()) {
        let mutated = false;
        for (const [deviceId, state] of this.nexbotUpgrades) {
            const lastUpdate = state.updatedAt ?? state.startedAt ?? currentTime;
            const elapsed = Math.max(0, currentTime - lastUpdate);
            if (state.phase === "restarting" && elapsed > NEXBOT_UPGRADE_RESTART_TIMEOUT_MS) {
                this.nexbotUpgrades.set(deviceId, {
                    ...state,
                    phase: "failed",
                    updatedAt: currentTime,
                    error: "等待设备重启重连超时，请检查设备运行状态",
                });
                mutated = true;
            }
            else if ((state.phase === "checking" || state.phase === "downloading" || state.phase === "installing") &&
                elapsed > NEXBOT_UPGRADE_STEP_TIMEOUT_MS) {
                this.nexbotUpgrades.set(deviceId, {
                    ...state,
                    phase: "failed",
                    updatedAt: currentTime,
                    error: "后台升级超时，请重试",
                });
                mutated = true;
            }
            else if ((state.phase === "succeeded" || state.phase === "failed") && elapsed > NEXBOT_UPGRADE_TERMINAL_TTL_MS) {
                this.nexbotUpgrades.delete(deviceId);
                mutated = true;
            }
        }
        if (mutated)
            this.changed();
    }
    defaultNexBotPlatform(platform, architecture) {
        if (platform === "windows")
            return "windows";
        if (platform === "macos")
            return "mac";
        if (platform === "linux") {
            if (architecture === "arm64" || architecture === "aarch64")
                return "linux-arm64";
            if (architecture === "x64" || architecture === "x86_64" || architecture === "amd64")
                return "linux-x64";
        }
        return undefined;
    }
    defaultNexBotInstallKind(deviceId, platform) {
        if (deviceId === this.hostDeviceId)
            return "core-host";
        if (platform === "windows")
            return "windows-client";
        if (platform === "macos")
            return "mac-app";
        if (platform === "linux")
            return "linux-node";
        return "unknown";
    }
    buildNexBotInfo(deviceId, platform, online, persistedIdentity, manifest) {
        const persisted = parseDeviceNexBotReportedInfo(persistedIdentity?.nexbot);
        const live = online ? this.nexbotInfos.get(deviceId) : undefined;
        const base = { ...persisted, ...live };
        const arch = typeof persistedIdentity?.architecture === "string" ? persistedIdentity.architecture : undefined;
        const installKind = base.installKind ?? this.defaultNexBotInstallKind(deviceId, platform);
        const updatePlatform = base.updatePlatform ?? (installKind === "core-host" ? undefined : this.defaultNexBotPlatform(platform, arch));
        const release = this.updates?.releaseForPlatform(manifest, updatePlatform);
        const version = base.version;
        const latestVersion = release?.version;
        const updateAvailable = latestVersion
            ? (version ? newerVersion(latestVersion, version) : undefined)
            : undefined;
        let canRemoteUpgrade = false;
        let cannotUpgradeReason = base.cannotUpgradeReason;
        if (deviceId === this.hostDeviceId || installKind === "core-host") {
            canRemoteUpgrade = false;
            cannotUpgradeReason = "Core 主机请通过服务端部署升级";
        }
        else if (!online) {
            canRemoteUpgrade = false;
            cannotUpgradeReason = "设备当前离线";
        }
        else if (!live) {
            canRemoteUpgrade = false;
            cannotUpgradeReason = "设备端版本过旧，请先在本机手动更新一次";
        }
        else if (live.canRemoteUpgrade === true) {
            canRemoteUpgrade = true;
            cannotUpgradeReason = undefined;
        }
        else {
            canRemoteUpgrade = false;
            cannotUpgradeReason = live.cannotUpgradeReason ?? "当前安装方式不支持后台升级";
        }
        const upgrade = this.nexbotUpgrades.get(deviceId);
        return {
            ...(version ? { version } : {}),
            installKind,
            ...(updatePlatform ? { updatePlatform } : {}),
            ...(latestVersion ? { latestVersion } : {}),
            ...(updateAvailable !== undefined ? { updateAvailable } : {}),
            ...(release?.notes ? { releaseNotes: release.notes } : {}),
            ...(release?.publishedAt ? { publishedAt: release.publishedAt } : {}),
            canRemoteUpgrade,
            ...(cannotUpgradeReason ? { cannotUpgradeReason } : {}),
            ...(base.serviceUnit ? { serviceUnit: base.serviceUnit } : {}),
            ...(base.serviceScope ? { serviceScope: base.serviceScope } : {}),
            ...(base.runtimeMode ? { runtimeMode: base.runtimeMode } : {}),
            ...(online && live?.guiAttached !== undefined ? { guiAttached: live.guiAttached } : {}),
            ...(upgrade ? { upgrade } : {}),
        };
    }
    deviceNexBotInfo(deviceId, manifest, clearTerminal = false) {
        this.reapStaleNexBotUpgrades();
        const row = this.store.get("SELECT d.id,d.platform,g.scope_json FROM devices d LEFT JOIN device_local_grants g ON g.device_id=d.id AND g.local_grant_id='shared' WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status!='revoked'", deviceId, this.store.workspace, this.store.owner);
        if (!row)
            throw new Error("设备不存在");
        const platformRaw = String(row.platform);
        const platform = platformRaw === "android"
            ? "mobile"
            : platformRaw === "macos" || platformRaw === "linux"
                ? platformRaw
                : "windows";
        let scope = {};
        if (typeof row.scope_json === "string" && row.scope_json) {
            try {
                scope = JSON.parse(row.scope_json);
            }
            catch { /* ignore */ }
        }
        if (clearTerminal) {
            const existing = this.nexbotUpgrades.get(deviceId);
            if (existing && !isNexBotUpgradeActive(existing.phase)) {
                this.nexbotUpgrades.delete(deviceId);
            }
        }
        const ws = this.sockets.get(deviceId);
        const online = ws?.readyState === WebSocket.OPEN;
        const resolvedManifest = manifest ?? this.updates?.cachedManifest();
        return this.buildNexBotInfo(deviceId, platform, online, scope.identity, resolvedManifest);
    }
    async requestNexBotUpgrade(deviceId, options) {
        this.reapStaleNexBotUpgrades();
        const row = this.store.get("SELECT d.id,d.platform,g.scope_json FROM devices d LEFT JOIN device_local_grants g ON g.device_id=d.id AND g.local_grant_id='shared' WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status!='revoked'", deviceId, this.store.workspace, this.store.owner);
        if (!row)
            throw new Error("设备不存在");
        if (deviceId === this.hostDeviceId)
            throw new Error("Core 主机不支持通过设备页后台升级");
        const platformRaw = String(row.platform);
        if (platformRaw === "android")
            throw new Error("手机客户端不支持远程后台升级");
        const platform = platformRaw === "macos" || platformRaw === "linux" ? platformRaw : "windows";
        let scope = {};
        if (typeof row.scope_json === "string" && row.scope_json) {
            try {
                scope = JSON.parse(row.scope_json);
            }
            catch { /* ignore */ }
        }
        const existing = this.nexbotUpgrades.get(deviceId);
        if (existing && isNexBotUpgradeActive(existing.phase)) {
            return { ok: true, nexbot: this.buildNexBotInfo(deviceId, platform, this.sockets.get(deviceId)?.readyState === WebSocket.OPEN, scope.identity, options.updates.cachedManifest()) };
        }
        const ws = this.sockets.get(deviceId);
        if (!ws || ws.readyState !== WebSocket.OPEN) {
            throw new Error("设备离线，无法发起后台升级");
        }
        if (!this.isDeviceSynced(deviceId)) {
            throw new Error("设备正在同步状态，请稍后重试");
        }
        const live = this.nexbotInfos.get(deviceId);
        if (!live) {
            throw new Error("设备端版本过旧，请先在本机手动更新一次");
        }
        if (!live.canRemoteUpgrade) {
            throw new Error(live.cannotUpgradeReason ?? "当前安装方式不支持后台升级");
        }
        const arch = typeof scope.identity?.architecture === "string" ? scope.identity.architecture : undefined;
        const updatePlatform = live.updatePlatform ?? this.defaultNexBotPlatform(platform, arch);
        if (!updatePlatform) {
            throw new Error("无法识别该设备的更新平台");
        }
        const currentVersion = live.version ?? "";
        const manifest = await options.updates.manifest({ force: true });
        if (!manifest) {
            throw new Error("发布清单暂不可用，请稍后重试");
        }
        const format = updatePlatform === "windows" ? "nsis" : null;
        const offer = await options.updates.check(updatePlatform, currentVersion || "0.0.0", options.origin, format);
        if (!offer.available || !offer.version) {
            this.nexbotUpgrades.delete(deviceId);
            return {
                ok: true,
                alreadyCurrent: true,
                nexbot: this.buildNexBotInfo(deviceId, platform, true, scope.identity, manifest),
            };
        }
        // Re-check socket after async manifest fetch.
        if (this.sockets.get(deviceId) !== ws || ws.readyState !== WebSocket.OPEN) {
            throw new Error("设备连接已断开，请稍后重试");
        }
        const requestId = id();
        const startedAt = now();
        const state = {
            phase: "checking",
            requestId,
            previousVersion: currentVersion || undefined,
            targetVersion: offer.version,
            startedAt,
            updatedAt: startedAt,
        };
        this.nexbotUpgrades.set(deviceId, state);
        this.store.audit("device.nexbot_upgrade", "device", deviceId, {
            platform: updatePlatform,
            from: currentVersion || null,
            to: offer.version,
            requestId,
        });
        ws.send(JSON.stringify({
            type: "nexbot.upgrade",
            requestId,
            targetVersion: offer.version,
        }));
        this.changed();
        return {
            ok: true,
            nexbot: this.buildNexBotInfo(deviceId, platform, true, scope.identity, manifest),
        };
    }
    rename(deviceId, rawName) {
        const row = this.store.get("SELECT d.id,d.session_id,d.machine_id,g.scope_json FROM devices d LEFT JOIN device_local_grants g ON g.device_id=d.id AND g.local_grant_id='shared' WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=? AND d.status!='revoked'", deviceId, this.store.workspace, this.store.owner);
        if (!row)
            throw new Error("设备不存在");
        const cleaned = typeof rawName === "string" ? rawName.replace(/[\r\n\t\p{Cc}]/gu, " ").trim().slice(0, 80) : "";
        let next = cleaned;
        if (!next) {
            let hostname = "";
            if (typeof row.scope_json === "string" && row.scope_json) {
                try {
                    const parsed = JSON.parse(row.scope_json);
                    if (typeof parsed.identity?.hostname === "string")
                        hostname = parsed.identity.hostname.trim().slice(0, 80);
                }
                catch { /* ignore */ }
            }
            if (!hostname)
                throw new Error("请输入设备名称");
            next = hostname;
        }
        this.store.transaction(() => {
            this.store.run("UPDATE devices SET name=?,version=version+1 WHERE id=?", next, deviceId);
            if (typeof row.session_id === "string" && row.session_id) {
                this.store.run("UPDATE client_sessions SET name=? WHERE session_id=?", next, row.session_id);
            }
            if (typeof row.machine_id === "string" && row.machine_id) {
                this.store.run(`UPDATE client_sessions SET name=?
           WHERE client_instance_hash=?
             AND session_id IN (SELECT id FROM user_sessions WHERE workspace_id=? AND user_id=? AND revoked_at IS NULL AND expires_at>?)`, next, row.machine_id, this.store.workspace, this.store.owner, now());
            }
        });
        return next;
    }
    /** Returns client session IDs currently attached to a live online device socket. */
    onlineDeviceSessionIds() {
        const out = new Set();
        const rows = this.store.all("SELECT id,session_id,machine_id,platform FROM devices WHERE workspace_id=? AND owner_user_id=? AND status!='revoked'", this.store.workspace, this.store.owner);
        const activeMachineIds = [];
        for (const row of rows) {
            const socket = this.sockets.get(String(row.id));
            if (socket?.readyState !== WebSocket.OPEN)
                continue;
            if (typeof row.session_id === "string" && row.session_id)
                out.add(row.session_id);
            if (String(row.platform) !== "android" && typeof row.machine_id === "string" && row.machine_id) {
                activeMachineIds.push(row.machine_id);
            }
        }
        if (activeMachineIds.length) {
            const placeholders = activeMachineIds.map(() => "?").join(",");
            const matched = this.store.all(`SELECT c.session_id FROM client_sessions c JOIN user_sessions s ON s.id=c.session_id
         WHERE s.workspace_id=? AND s.user_id=? AND s.revoked_at IS NULL AND s.expires_at>?
           AND c.client_instance_hash IN (${placeholders})`, this.store.workspace, this.store.owner, now(), ...activeMachineIds);
            for (const row of matched)
                out.add(String(row.session_id));
        }
        return out;
    }
    managedDevices(sessions, currentSessionId, workloads = new Map()) {
        const currentNow = now();
        const sessionById = new Map();
        const sessionsByInstanceHash = new Map();
        for (const row of sessions) {
            sessionById.set(String(row.session_id), row);
            const instHash = typeof row.client_instance_hash === "string" && row.client_instance_hash ? row.client_instance_hash : undefined;
            if (instHash) {
                const bucket = sessionsByInstanceHash.get(instHash);
                if (bucket)
                    bucket.push(row);
                else
                    sessionsByInstanceHash.set(instHash, [row]);
            }
        }
        const claimedSessions = new Set();
        const entries = [];
        const rows = this.store.all("SELECT d.id,d.name,d.platform,d.session_id,d.machine_id,d.last_seen_at,d.created_at,g.scope_json FROM devices d LEFT JOIN device_local_grants g ON g.device_id=d.id AND g.local_grant_id='shared' WHERE d.workspace_id=? AND d.owner_user_id=? AND d.status!='revoked' ORDER BY d.created_at ASC,d.id ASC", this.store.workspace, this.store.owner);
        const formatOsLabel = (platform, ident) => {
            const base = platform === "macos" ? "macOS" : platform === "linux" ? "Linux" : "Windows";
            const arch = typeof ident?.architecture === "string" && ident.architecture ? ident.architecture : "";
            const release = typeof ident?.release === "string" && ident.release ? ident.release.split("-")[0] : "";
            if (platform === "macos")
                return [base, arch].filter(Boolean).join(" · ");
            return [base, release ? release.slice(0, 20) : "", arch].filter(Boolean).join(" · ");
        };
        for (const row of rows) {
            const deviceId = String(row.id);
            const linkedSessionId = typeof row.session_id === "string" && row.session_id ? row.session_id : undefined;
            let linkedSession = linkedSessionId ? sessionById.get(linkedSessionId) : undefined;
            let effectiveSessionId = linkedSession ? linkedSessionId : undefined;
            let scope = {};
            if (typeof row.scope_json === "string" && row.scope_json) {
                try {
                    scope = JSON.parse(row.scope_json);
                }
                catch { /* ignore */ }
            }
            const platformRaw = String(row.platform);
            const phone = platformRaw === "android";
            const platform = phone ? "mobile" : platformRaw === "macos" || platformRaw === "linux" ? platformRaw : "windows";
            const socket = this.sockets.get(deviceId);
            const online = socket?.readyState === WebSocket.OPEN && (!phone || this.connectionSupported.get(socket)?.has("device.phone") === true);
            // A signed-in phone still counts as a client when access has been withdrawn locally.
            if (phone && (!online || !linkedSession))
                continue;
            const machineId = !phone && typeof row.machine_id === "string" && row.machine_id ? row.machine_id : undefined;
            if (!phone && !linkedSession && machineId) {
                const candidates = (sessionsByInstanceHash.get(machineId) ?? []).filter((candidate) => !claimedSessions.has(String(candidate.session_id)));
                const preferred = candidates.find((candidate) => String(candidate.session_id) === currentSessionId) ?? candidates[0];
                if (preferred) {
                    const candLastSeen = typeof preferred.last_seen_at === "number" ? preferred.last_seen_at : undefined;
                    const candOnline = candLastSeen !== undefined && currentNow - candLastSeen < 90_000;
                    // Only merge via machine_id when the computer is online or the session is also offline,
                    // so an offline computer daemon never hides a still-online GUI client.
                    if (online || !candOnline) {
                        linkedSession = preferred;
                        effectiveSessionId = String(preferred.session_id);
                    }
                }
            }
            if (effectiveSessionId && linkedSession) {
                claimedSessions.add(effectiveSessionId);
                if (!phone && online && machineId) {
                    for (const candidate of sessionsByInstanceHash.get(machineId) ?? []) {
                        claimedSessions.add(String(candidate.session_id));
                    }
                }
            }
            const metrics = online ? this.telemetry.get(deviceId) : undefined;
            const workload = workloads.get(deviceId);
            const createdAt = typeof row.created_at === "number" ? row.created_at : 0;
            const lastSeenCandidates = [
                typeof metrics?.sampledAt === "number" ? metrics.sampledAt : 0,
                typeof row.last_seen_at === "number" ? row.last_seen_at : 0,
                typeof linkedSession?.last_seen_at === "number" ? linkedSession.last_seen_at : 0,
                createdAt,
            ].filter((v) => v > 0);
            const hostname = typeof scope.identity?.hostname === "string" && scope.identity.hostname ? scope.identity.hostname : undefined;
            const displayName = String(row.name || linkedSession?.name || hostname || "未命名设备");
            const outputSessionId = effectiveSessionId ?? linkedSessionId;
            const wake = this.wakeInfo?.(deviceId);
            const releaseManifest = !phone ? this.updates?.cachedManifest() : undefined;
            const nexbot = !phone
                ? this.buildNexBotInfo(deviceId, platform, online, scope.identity, releaseManifest)
                : undefined;
            entries.push({
                createdAt,
                item: {
                    id: deviceId,
                    kind: phone ? "client" : "computer",
                    deviceId,
                    ...(outputSessionId ? { sessionId: outputSessionId } : {}),
                    name: displayName,
                    platform,
                    osLabel: phone ? "Android" : formatOsLabel(platform, scope.identity),
                    ...(hostname ? { hostname } : {}),
                    online,
                    isCurrent: Boolean(outputSessionId && outputSessionId === currentSessionId),
                    ...(deviceId === this.hostDeviceId ? { isHost: true } : {}),
                    ...(lastSeenCandidates.length ? { lastSeenAt: Math.max(...lastSeenCandidates) } : {}),
                    activeSessions: online ? (workload?.activeSessions ?? 0) : 0,
                    engines: online ? (workload?.engines ?? []) : wake?.wakeable ? this.cli?.lastEngines(deviceId) ?? [] : [],
                    ...(metrics ? { telemetry: metrics } : {}),
                    ...(nexbot ? { nexbot } : {}),
                    ...(wake ? {
                        wakeable: wake.wakeable,
                        wakeState: wake.wakeState,
                        ...(wake.wakeError ? { wakeError: wake.wakeError } : {}),
                        externalBotId: wake.externalBotId,
                        externalBotPlatform: wake.externalBotPlatform,
                        externalBotName: wake.externalBotName,
                    } : {}),
                },
            });
        }
        for (const row of sessions) {
            const sessionId = String(row.session_id);
            if (claimedSessions.has(sessionId))
                continue;
            const name = String(row.name || "未命名设备");
            const createdAt = typeof row.created_at === "number" ? row.created_at : 0;
            const lastSeenAt = typeof row.last_seen_at === "number" ? row.last_seen_at : undefined;
            const online = lastSeenAt !== undefined && currentNow - lastSeenAt < 90_000;
            const platform = inferClientPlatform(name);
            entries.push({
                createdAt,
                item: {
                    id: `session:${sessionId}`,
                    kind: "client",
                    sessionId,
                    name,
                    platform,
                    online,
                    isCurrent: sessionId === currentSessionId,
                    ...(lastSeenAt !== undefined ? { lastSeenAt } : {}),
                    activeSessions: 0,
                    engines: [],
                },
            });
        }
        // Keep ordering deterministic and independent of volatile heartbeat/telemetry timestamps
        // so online device cards never jump positions across polling ticks.
        entries.sort((a, b) => {
            if (a.item.kind !== b.item.kind)
                return a.item.kind === "computer" ? -1 : 1;
            if (a.item.online !== b.item.online)
                return a.item.online ? -1 : 1;
            if (a.item.isCurrent !== b.item.isCurrent)
                return a.item.isCurrent ? -1 : 1;
            if (a.createdAt !== b.createdAt)
                return a.createdAt - b.createdAt;
            return a.item.id.localeCompare(b.item.id);
        });
        return entries.map((entry) => entry.item);
    }
    inventory() {
        return this.store.all(`SELECT d.id,d.name,d.platform,d.status,g.scope_json FROM devices d
      LEFT JOIN device_local_grants g ON g.device_id=d.id AND g.local_grant_id='shared'
      WHERE d.workspace_id=? AND d.owner_user_id=? AND d.status!='revoked'
      AND (d.platform!='android' OR EXISTS (SELECT 1 FROM user_sessions s WHERE s.id=d.session_id AND s.revoked_at IS NULL AND s.expires_at>?))
      ORDER BY d.created_at,d.id`, this.store.workspace, this.store.owner, now()).map((device) => {
            const scope = device.scope_json ? JSON.parse(String(device.scope_json)) : {};
            const ws = this.sockets.get(String(device.id));
            const phone = device.platform === "android";
            const online = ws?.readyState === WebSocket.OPEN && (!phone || this.connectionSupported.get(ws)?.has("device.phone") === true);
            return { id: device.id, name: device.name, platform: device.platform, role: device.id === this.hostDeviceId ? "core" : "node", online, identity: scope.identity ?? null, supported: scope.identity?.supported ?? [], granted: { info: scope.info === true, read: scope.read === true, exec: scope.exec === true, computer: scope.computer === true, ...(phone ? { phone: online && scope.phone === true } : {}) } };
        });
    }
    /** The owner registers `handleUpgrade` on the HTTP server (upgrade.ts), because /dcp/v1/connect and the Agent mode stream share the event. */
    constructor(store, changed) {
        this.store = store;
        this.changed = changed;
        store.run("UPDATE device_calls SET status='unknown' WHERE status IN ('delivered','running')");
        this.heartbeatTimer = setInterval(() => this.heartbeat(), 15_000);
        this.heartbeatTimer.unref();
    }
    handleUpgrade = (request, socket, head) => {
        if (request.url !== "/dcp/v1/connect") {
            socket.destroy();
            return;
        }
        const token = request.headers.authorization?.replace(/^Bearer /, "") ?? "";
        const credential = this.store.get("SELECT * FROM device_credentials WHERE access_hash=? AND status='active' AND access_expires_at>?", hash(token), now());
        const device = credential && this.store.get("SELECT id,platform FROM devices WHERE id=? AND status='bound'", credential.device_id);
        if (!device || !credential) {
            socket.destroy();
            return;
        }
        if (device.platform === "android") {
            if (!this.phoneSessionActive(String(device.id))) {
                socket.destroy();
                return;
            }
            // A phone exchanges its login for a single-use socket ticket, never a persistent node token.
            this.store.run("UPDATE device_credentials SET status='rotated' WHERE id=?", credential.id);
        }
        const host = typeof request.headers.host === "string" && request.headers.host.trim() ? request.headers.host.trim() : undefined;
        this.wss.handleUpgrade(request, socket, head, (ws) => {
            this.socketCredentials.set(ws, String(credential.id));
            this.connect(String(credential.device_id), ws, host);
        });
    };
    /** The HTTP Host header used by the device's active DCP connection, if known. */
    deviceHost(deviceId) {
        return this.connectionHosts.get(deviceId);
    }
    /** A one-time code a Linux machine exchanges for its own device credential (`claimPairingCode`). */
    createPairingCode(name = "") {
        const at = now();
        for (const [key, entry] of this.pairingCodes)
            if (entry.expiresAt <= at)
                this.pairingCodes.delete(key);
        if (this.pairingCodes.size >= MAX_PAIRING_CODES)
            throw new Error("未使用的配对码过多，请 10 分钟后再试");
        let code = "";
        // 256 is a multiple of 32, so every symbol is equally likely.
        for (const byte of randomBytes(12))
            code += PAIRING_CODE_ALPHABET[byte % PAIRING_CODE_ALPHABET.length];
        const expiresAt = at + PAIRING_CODE_TTL_MS;
        this.pairingCodes.set(hash(code), { name: name.trim().slice(0, 80), expiresAt });
        return { code: `${code.slice(0, 4)}-${code.slice(4, 8)}-${code.slice(8)}`, expiresAt };
    }
    ownsPairingCode(code) {
        const normalized = normalizePairingCode(code);
        const entry = normalized ? this.pairingCodes.get(hash(normalized)) : undefined;
        return !!entry && entry.expiresAt > now();
    }
    /** Spends the code (even an expired one) and pairs a new Linux device. Undefined when the code is unknown or expired. */
    claimPairingCode(code, name, machineId) {
        const normalized = normalizePairingCode(code);
        if (!normalized)
            return undefined;
        const key = hash(normalized), entry = this.pairingCodes.get(key);
        this.pairingCodes.delete(key);
        if (!entry || entry.expiresAt <= now())
            return undefined;
        return this.pair(entry.name || name || "Linux", undefined, "linux", machineId);
    }
    pair(name, sessionId, platform = "windows", machineId) {
        const token = randomBytes(32).toString("base64url");
        const machineKey = typeof machineId === "string" && machineId.length === 64 && /^[a-f0-9]+$/.test(machineId)
            ? machineId
            : normalizeMachineId(machineId);
        let deviceId = id();
        const credentialId = id();
        let reused = false;
        this.store.transaction(() => {
            const existing = machineKey
                ? (this.store.get("SELECT id FROM devices WHERE workspace_id=? AND owner_user_id=? AND machine_id=?", this.store.workspace, this.store.owner, machineKey) ?? this.store.get(`SELECT d.id FROM devices d
             JOIN client_sessions c ON c.session_id = d.session_id
             WHERE d.workspace_id=? AND d.owner_user_id=? AND d.platform!='android' AND d.machine_id IS NULL AND c.client_instance_hash=?
             ORDER BY (d.status='bound') DESC, COALESCE(d.last_seen_at, d.created_at) DESC, d.created_at DESC
             LIMIT 1`, this.store.workspace, this.store.owner, machineKey))
                : undefined;
            if (existing && String(existing.id) !== this.hostDeviceId) {
                deviceId = String(existing.id);
                reused = true;
                this.store.run("UPDATE device_credentials SET status='revoked' WHERE device_id=? AND status='active'", deviceId);
                this.store.run("UPDATE devices SET name=COALESCE(NULLIF(name,''),?),platform=?,status='bound',session_id=?,machine_id=?,revoked_at=NULL,version=version+1 WHERE id=?", text(name, 80), platform, sessionId ?? null, machineKey ?? null, deviceId);
            }
            else {
                this.store.insert("devices", {
                    id: deviceId,
                    ...this.store.scope(),
                    name: text(name, 80),
                    platform,
                    protocol_version: "dcp/1",
                    status: "bound",
                    capabilities_json: "[]",
                    session_id: sessionId ?? null,
                    machine_id: machineKey ?? null,
                    created_at: now(),
                });
            }
            this.store.insert("device_credentials", { id: credentialId, device_id: deviceId, family_id: id(), generation: 1, access_hash: hash(token), refresh_hash: hash(randomBytes(32).toString("hex")), status: "active", issued_at: now(), access_expires_at: now() + 365 * 86_400_000, refresh_idle_expires_at: now() + 365 * 86_400_000, family_expires_at: now() + 365 * 86_400_000 });
            this.store.audit("device.pair", "device", deviceId, reused ? { name, reused: true } : { name });
        });
        if (reused) {
            // Detach & isolate the superseded socket FIRST so no late `cli.*` frame from the old socket can
            // create a new approval after `deviceCredentialSuperseded` clears old cards (S2.35).
            const oldWs = this.sockets.get(deviceId);
            if (oldWs) {
                const oldCred = this.socketCredentials.get(oldWs);
                if (!oldCred || oldCred !== credentialId) {
                    this.sockets.delete(deviceId);
                    this.socketCredentials.delete(oldWs);
                    this.cliCaps.delete(deviceId);
                    this.reconciledUnknownCalls.delete(deviceId);
                    this.alive.delete(oldWs);
                    this.connectionSupported.delete(oldWs);
                    this.syncStates.delete(oldWs);
                    for (const [callId, pending] of this.pending)
                        if (pending.deviceId === deviceId) {
                            clearTimeout(pending.timer);
                            this.pending.delete(callId);
                            this.callMasks.delete(callId);
                            this.store.run("UPDATE device_calls SET status='unknown' WHERE id=? AND result_json IS NULL", callId);
                            this.store.run("UPDATE tool_calls SET status='unknown' WHERE id=? AND result_json IS NULL", callId);
                            pending.reject(new Error("设备已重新配对，旧连接已断开"));
                        }
                    try {
                        oldWs.close();
                    }
                    catch { /* ignore */ }
                }
            }
            this.cli?.deviceOffline(deviceId);
            // Close pending approval cards belonging to the superseded credential (S2.35).
            this.cli?.deviceCredentialSuperseded(deviceId);
        }
        this.changed();
        return { deviceId, token, credentialId };
    }
    /**
     * Authenticated binding lookup returning current status and active non-secret credentialId (F02 / R06 / S2.15).
     * When `deviceToken` is provided (for legacy bindings lacking `credentialId`), verifies the token against the
     * active credential hash with constant-time equality and only exposes `credentialId` when it matches.
     */
    tryRelinkDeviceSession(row, callerSessionId, verifiedOwnership) {
        const existingSessionId = typeof row.session_id === "string" && row.session_id ? row.session_id : null;
        const deviceId = String(row.id);
        if (!callerSessionId ||
            String(row.status) !== "bound" ||
            String(row.platform) === "android" ||
            deviceId === this.hostDeviceId) {
            return existingSessionId;
        }
        const caller = this.store.get(`SELECT c.session_id, c.name, c.client_instance_hash
       FROM client_sessions c
       JOIN user_sessions s ON s.id = c.session_id
       WHERE c.session_id=? AND s.workspace_id=? AND s.user_id=? AND s.revoked_at IS NULL AND s.expires_at>?`, callerSessionId, this.store.workspace, this.store.owner, now());
        if (!caller)
            return existingSessionId;
        const deviceMachineId = typeof row.machine_id === "string" && row.machine_id ? row.machine_id : null;
        const callerHash = typeof caller.client_instance_hash === "string" && caller.client_instance_hash ? caller.client_instance_hash : null;
        const alreadyLinked = existingSessionId === callerSessionId;
        if (alreadyLinked && (deviceMachineId || !callerHash))
            return existingSessionId;
        let canRelink = verifiedOwnership || Boolean(deviceMachineId && callerHash && deviceMachineId === callerHash);
        if (!canRelink && !deviceMachineId && callerHash) {
            const existingActive = existingSessionId
                ? Boolean(this.store.get(`SELECT 1 FROM client_sessions c JOIN user_sessions s ON s.id=c.session_id
               WHERE c.session_id=? AND s.workspace_id=? AND s.user_id=? AND s.revoked_at IS NULL AND s.expires_at>?`, existingSessionId, this.store.workspace, this.store.owner, now()))
                : false;
            const hashOwner = this.store.get("SELECT id FROM devices WHERE workspace_id=? AND owner_user_id=? AND status!='revoked' AND machine_id=? LIMIT 1", this.store.workspace, this.store.owner, callerHash);
            const callerPlatform = inferClientPlatform(String(caller.name || ""));
            if (!existingActive && !hashOwner && callerPlatform === String(row.platform)) {
                canRelink = true;
            }
        }
        if (!canRelink)
            return existingSessionId;
        const deviceName = typeof row.name === "string" && row.name.trim() ? row.name.trim().slice(0, 80) : "";
        this.store.transaction(() => {
            if (!alreadyLinked) {
                this.store.run("UPDATE devices SET session_id=? WHERE id=?", callerSessionId, deviceId);
            }
            if (!deviceMachineId && callerHash) {
                try {
                    this.store.run(`UPDATE devices SET machine_id=?
             WHERE id=? AND machine_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM devices WHERE workspace_id=? AND owner_user_id=? AND machine_id=?)`, callerHash, deviceId, this.store.workspace, this.store.owner, callerHash);
                }
                catch { /* another row claimed this machine_id concurrently */ }
            }
            if (deviceName) {
                this.store.run("UPDATE client_sessions SET name=? WHERE session_id=?", deviceName, callerSessionId);
            }
        });
        return callerSessionId;
    }
    bindingStatus(deviceId, options) {
        const row = this.store.get(`SELECT d.id, d.name, d.platform, d.status, d.session_id, d.machine_id,
              (SELECT dc.id FROM device_credentials dc WHERE dc.device_id=d.id AND dc.status='active' LIMIT 1) AS credential_id,
              (SELECT dc.access_hash FROM device_credentials dc WHERE dc.device_id=d.id AND dc.status='active' LIMIT 1) AS access_hash
       FROM devices d
       WHERE d.id=? AND d.workspace_id=? AND d.owner_user_id=?`, deviceId, this.store.workspace, this.store.owner);
        if (!row)
            return null;
        const activeCredId = typeof row.credential_id === "string" && row.credential_id ? row.credential_id : null;
        const activeHash = typeof row.access_hash === "string" && row.access_hash ? row.access_hash : null;
        if (options?.deviceToken !== undefined) {
            const candidate = options.deviceToken.trim();
            let matched = false;
            if (candidate && activeHash) {
                const givenBuf = Buffer.from(hash(candidate), "utf8");
                const activeBuf = Buffer.from(activeHash, "utf8");
                matched = givenBuf.length === activeBuf.length && timingSafeEqual(givenBuf, activeBuf);
            }
            const sessionId = matched
                ? this.tryRelinkDeviceSession(row, options.callerSessionId, true)
                : (typeof row.session_id === "string" && row.session_id ? row.session_id : null);
            return {
                deviceId: String(row.id),
                status: String(row.status),
                // Never leak or hand out a newer pairing's credentialId to a caller whose deviceToken was superseded (S2.15).
                credentialId: matched ? activeCredId : null,
                sessionId,
                tokenMatchesActive: matched,
            };
        }
        const sessionId = this.tryRelinkDeviceSession(row, options?.callerSessionId, false);
        return {
            deviceId: String(row.id),
            status: String(row.status),
            credentialId: activeCredId,
            sessionId,
        };
    }
    phoneSessionActive(deviceId) {
        return !!this.store.get(`SELECT 1 FROM devices d JOIN user_sessions s ON s.id=d.session_id
      JOIN client_sessions c ON c.session_id=s.id JOIN memberships m ON m.workspace_id=s.workspace_id AND m.user_id=s.user_id
      JOIN users u ON u.id=s.user_id JOIN workspaces w ON w.id=s.workspace_id
      WHERE d.id=? AND d.platform='android' AND d.status='bound' AND s.user_id=d.owner_user_id
      AND s.workspace_id=d.workspace_id AND s.revoked_at IS NULL AND s.expires_at>?
      AND m.status='active' AND u.status='active' AND w.status='active'`, deviceId, now());
    }
    closePhoneSession(sessionId) {
        const phone = this.store.get("SELECT id FROM devices WHERE platform='android' AND session_id=? AND status='bound'", sessionId);
        if (phone)
            this.revoke(String(phone.id));
    }
    phoneTicket(sessionId) {
        const session = this.store.get(`SELECT c.name FROM client_sessions c JOIN user_sessions s ON c.session_id=s.id
      WHERE s.id=? AND s.user_id=? AND s.workspace_id=? AND s.revoked_at IS NULL AND s.expires_at>?`, sessionId, this.store.owner, this.store.workspace, now());
        if (!session)
            throw new Error("手机登录已失效");
        const existing = this.store.get("SELECT id,status FROM devices WHERE session_id=? AND platform='android'", sessionId);
        if (existing && existing.status !== "bound")
            throw new Error("手机授权已撤销，请重新登录");
        const deviceId = existing ? String(existing.id) : id(), token = randomBytes(32).toString("base64url");
        const issued = now(), expires = issued + 60_000;
        this.store.transaction(() => {
            if (!existing) {
                this.store.insert("devices", { id: deviceId, ...this.store.scope(), name: session.name, platform: "android", protocol_version: "dcp/1", status: "bound", capabilities_json: "[]", session_id: sessionId, created_at: issued });
                this.store.audit("device.pair", "device", deviceId, { platform: "android" });
            }
            // Rotate the same ticket row on network changes. There is no refresh credential on the phone.
            const refreshHash = hash(randomBytes(32).toString("hex"));
            const rotated = this.store.run(`UPDATE device_credentials SET generation=generation+1, access_hash=?, refresh_hash=?,
        status='active', issued_at=?, access_expires_at=?, refresh_idle_expires_at=?, family_expires_at=? WHERE device_id=?`, hash(token), refreshHash, issued, expires, expires, expires, deviceId);
            if (!rotated.changes)
                this.store.insert("device_credentials", { id: id(), device_id: deviceId, family_id: id(), generation: 1, access_hash: hash(token), refresh_hash: refreshHash, status: "active", issued_at: issued, access_expires_at: expires, refresh_idle_expires_at: expires, family_expires_at: expires });
        });
        return { deviceId, token, coreId: this.store.get("SELECT core_id FROM workspaces").core_id };
    }
    /** True when the device has an open socket and has completed syncProtocol=2 reconciliation (or is a legacy v1 client). */
    isDeviceSynced(deviceId) {
        const ws = this.sockets.get(deviceId);
        if (!ws || ws.readyState !== WebSocket.OPEN || !this.connectionSupported.has(ws))
            return false;
        const state = this.syncStates.get(ws);
        return state ? state.synced : true;
    }
    /** Read-only inspection of a held DCP batch completion signal waiting for in-flight receipts (R3.01). */
    getPendingDcpBatchSignal(deviceId) {
        const ws = this.sockets.get(deviceId);
        if (!ws || ws.readyState !== WebSocket.OPEN)
            return null;
        const state = this.syncStates.get(ws);
        if (!state || !state.dcpPendingBatchSignal)
            return null;
        return {
            syncRoundId: state.syncRoundId,
            batchId: state.dcpPendingBatchSignal.batchId,
            type: state.dcpPendingBatchSignal.type,
        };
    }
    sendNextReconcilePage(deviceId, ws, state) {
        if (this.sockets.get(deviceId) !== ws || ws.readyState !== WebSocket.OPEN || this.syncStates.get(ws) !== state || state.dcpDone)
            return;
        const rows = state.dcpCursor
            ? this.store.all(`SELECT d.id,d.created_at,t.argument_hash,k.status task_status
           FROM device_calls d JOIN tool_calls t ON t.id=d.id JOIN tasks k ON k.id=t.task_id
           WHERE d.device_id=? AND d.status='unknown'
             AND (d.created_at>? OR (d.created_at=? AND d.id>?))
           ORDER BY d.created_at ASC, d.id ASC
           LIMIT ?`, deviceId, state.dcpCursor.createdAt, state.dcpCursor.createdAt, state.dcpCursor.id, RECONCILE_PAGE_SIZE + 1)
            : this.store.all(`SELECT d.id,d.created_at,t.argument_hash,k.status task_status
           FROM device_calls d JOIN tool_calls t ON t.id=d.id JOIN tasks k ON k.id=t.task_id
           WHERE d.device_id=? AND d.status='unknown'
           ORDER BY d.created_at ASC, d.id ASC
           LIMIT ?`, deviceId, RECONCILE_PAGE_SIZE + 1);
        const hasMore = rows.length > RECONCILE_PAGE_SIZE;
        const page = rows.slice(0, RECONCILE_PAGE_SIZE);
        const last = page.at(-1);
        if (last) {
            state.dcpCursor = { createdAt: Number(last.created_at), id: String(last.id) };
        }
        for (const call of page) {
            if (["cancelling", "cancelled"].includes(String(call.task_status))) {
                ws.send(JSON.stringify({ type: "cancel", callId: call.id, argumentHash: call.argument_hash }));
            }
        }
        const batchId = id();
        state.dcpBatchId = batchId;
        state.dcpBatchCallIds = new Set(page.map((call) => String(call.id)));
        state.dcpBatchAccountedIds = new Set();
        state.dcpPendingBatchSignal = null;
        state.dcpHasMore = hasMore;
        ws.send(JSON.stringify({
            type: "reconcile",
            syncRoundId: state.syncRoundId,
            batchId,
            hasMore,
            calls: page.map((call) => ({ id: call.id, argument_hash: call.argument_hash })),
        }));
    }
    isDcpBatchComplete(state) {
        for (const callId of state.dcpBatchCallIds) {
            if (!state.dcpBatchAccountedIds.has(callId))
                return false;
        }
        return true;
    }
    tryAdvanceDcpBatch(deviceId, ws, state) {
        if (this.sockets.get(deviceId) !== ws || ws.readyState !== WebSocket.OPEN || this.syncStates.get(ws) !== state || state.dcpDone)
            return;
        const signal = state.dcpPendingBatchSignal;
        if (!signal || signal.batchId !== state.dcpBatchId)
            return;
        if (!this.isDcpBatchComplete(state))
            return;
        state.dcpPendingBatchSignal = null;
        if (signal.type === "page_done") {
            if (!state.dcpHasMore)
                return;
            this.sendNextReconcilePage(deviceId, ws, state);
            return;
        }
        if (state.dcpHasMore)
            return;
        state.dcpBatchId = null;
        state.dcpBatchCallIds.clear();
        state.dcpBatchAccountedIds.clear();
        state.dcpDone = true;
        this.maybeFinishSync(deviceId, ws, state);
    }
    markDcpCallAccounted(deviceId, ws, callId) {
        const state = this.syncStates.get(ws);
        if (!state || !state.dcpBatchCallIds.has(callId))
            return;
        state.dcpBatchAccountedIds.add(callId);
        // Re-evaluate a pending page/sync completion signal once the last late receipt for this batch arrives (R2.01).
        this.tryAdvanceDcpBatch(deviceId, ws, state);
    }
    maybeFinishSync(deviceId, ws, state) {
        if (this.sockets.get(deviceId) !== ws || ws.readyState !== WebSocket.OPEN || this.syncStates.get(ws) !== state || state.synced)
            return;
        if (!state.dcpDone || (state.expectCli && !state.cliDone))
            return;
        state.synced = true;
        ws.send(JSON.stringify({ type: "synced", syncRoundId: state.syncRoundId }));
        if (state.expectCli) {
            this.cli?.notifyDeviceSynced(deviceId, state.syncRoundId);
        }
        this.notifyDeviceOnline(deviceId);
        this.changed();
    }
    connect(deviceId, ws, host) {
        const phone = this.store.get("SELECT platform FROM devices WHERE id=?", deviceId)?.platform === "android";
        const old = this.sockets.get(deviceId);
        if (old) {
            this.connectionSupported.delete(old);
            this.syncStates.delete(old);
            old.close();
            for (const [callId, pending] of this.pending)
                if (pending.deviceId === deviceId) {
                    clearTimeout(pending.timer);
                    this.pending.delete(callId);
                    this.callMasks.delete(callId);
                    this.store.run("UPDATE device_calls SET status='unknown' WHERE id=? AND result_json IS NULL", callId);
                    this.store.run("UPDATE tool_calls SET status='unknown' WHERE id=? AND result_json IS NULL", callId);
                    pending.reject(new Error("设备连接中断，正在等待重新连接后核对执行结果"));
                    if (pending.toolName === "device.computer" && pending.taskId) {
                        this.computerPreview?.onStep({ taskId: pending.taskId, deviceId, callId, args: pending.args ?? {}, status: "unknown", at: now() });
                    }
                }
        }
        // The old connection's close handler skips cleanup once it is replaced, so connection-bound state is reset here.
        this.cliCaps.delete(deviceId);
        this.computerPreviewCaps.delete(deviceId);
        this.reconciledUnknownCalls.delete(deviceId);
        this.cli?.deviceOffline(deviceId);
        this.computerPreview?.deviceOffline(deviceId);
        this.sockets.set(deviceId, ws);
        if (host)
            this.connectionHosts.set(deviceId, host);
        else
            this.connectionHosts.delete(deviceId);
        this.alive.add(ws);
        ws.on("ping", () => this.alive.add(ws));
        ws.on("pong", () => this.alive.add(ws));
        ws.on("error", () => ws.terminate());
        ws.on("message", (raw, isBinary) => {
            if (this.sockets.get(deviceId) !== ws)
                return;
            this.alive.add(ws);
            try {
                if (isBinary) {
                    // Terminal bytes are only legal from a device that declared Agent mode.
                    if (!this.cliCaps.has(deviceId) || !this.cli)
                        throw new Error("Unexpected binary frame");
                    this.cli.fromDeviceBinary(deviceId, new Uint8Array(raw));
                    return;
                }
                const event = JSON.parse(raw.toString());
                if (phone) {
                    const bound = this.connectionSupported.has(ws);
                    if (!this.phoneSessionActive(deviceId) || (bound ? event.type !== "result" && event.type !== "unknown" : event.type !== "hello"))
                        throw new Error("Invalid phone message");
                }
                if (typeof event.type === "string" && event.type.startsWith("cli.")) {
                    if (!this.cliCaps.has(deviceId) || !this.cli)
                        throw new Error("Agent mode was not declared");
                    this.cli.fromDevice(deviceId, event);
                    return;
                }
                if (event.type === "telemetry") {
                    const parsed = parseDeviceTelemetry(event.metrics, now());
                    if (parsed)
                        this.recordTelemetry(deviceId, parsed);
                    return;
                }
                if (event.type === "nexbot.info") {
                    if (phone || !this.connectionSupported.has(ws))
                        return;
                    const parsed = parseDeviceNexBotReportedInfo(event.info);
                    if (!parsed)
                        return;
                    const merged = { ...this.nexbotInfos.get(deviceId), ...parsed };
                    this.nexbotInfos.set(deviceId, merged);
                    this.changed();
                    return;
                }
                if (event.type === "nexbot.upgrade.status") {
                    if (phone || !this.connectionSupported.has(ws))
                        return;
                    const parsed = parseDeviceNexBotUpgradeStatus(event, now());
                    if (!parsed)
                        return;
                    const current = this.nexbotUpgrades.get(deviceId);
                    if (current?.requestId && parsed.requestId && parsed.requestId !== current.requestId)
                        return;
                    this.nexbotUpgrades.set(deviceId, {
                        ...current,
                        ...parsed,
                        requestId: parsed.requestId ?? current?.requestId,
                        previousVersion: parsed.previousVersion ?? current?.previousVersion,
                        targetVersion: parsed.targetVersion ?? current?.targetVersion,
                        startedAt: current?.startedAt ?? parsed.startedAt ?? now(),
                        updatedAt: now(),
                    });
                    this.changed();
                    return;
                }
                if (event.type === "computer.frame") {
                    if (!this.computerPreviewCaps.has(deviceId)) {
                        this.droppedPreviewMessages++;
                        return;
                    }
                    const parsed = parseComputerFrame(event);
                    if (!parsed) {
                        this.droppedPreviewMessages++;
                        return;
                    }
                    this.computerPreview?.onFrame(deviceId, parsed.frame, parsed.jpegBytes);
                    return;
                }
                if (event.type === "computer.preview.paused") {
                    if (!this.computerPreviewCaps.has(deviceId)) {
                        this.droppedPreviewMessages++;
                        return;
                    }
                    const parsed = parseComputerPaused(event);
                    if (!parsed) {
                        this.droppedPreviewMessages++;
                        return;
                    }
                    this.computerPreview?.onPaused(deviceId, parsed);
                    return;
                }
                if (event.type === "revoke") {
                    // A node signing out (`nexbot-node logout`) can only revoke its OWN active credential (S2.05 / F02);
                    // missing credential proof MUST NOT fall back to unconditional delete, and a stale socket cannot revoke a re-pair.
                    if (deviceId !== this.hostDeviceId) {
                        const wsCredId = this.socketCredentials.get(ws);
                        if (!wsCredId)
                            return;
                        this.revoke(deviceId, { selfRevoke: true, expectedCredentialId: wsCredId });
                    }
                    return;
                }
                if (event.type === "collector.identity") {
                    if (phone || !this.connectionSupported.has(ws))
                        return;
                    const rawInstId = typeof event.tokendanceInstallationId === "string" ? event.tokendanceInstallationId.trim() : "";
                    const tokendanceInstallationId = /^ins_[A-Za-z0-9_-]{8,128}$/.test(rawInstId) ? rawInstId : undefined;
                    const rawOwner = event.collectorOwner;
                    const collectorOwner = rawOwner === "tokendance" || rawOwner === "nexbot" || rawOwner === "none" ? rawOwner : undefined;
                    const collectorError = isCollectorErrorCode(event.collectorError) ? event.collectorError : undefined;
                    const grant = this.store.get("SELECT scope_json FROM device_local_grants WHERE device_id=? AND local_grant_id='shared'", deviceId);
                    if (grant && typeof grant.scope_json === "string") {
                        try {
                            const scope = JSON.parse(grant.scope_json);
                            const nextIdentity = { ...scope.identity };
                            if (tokendanceInstallationId)
                                nextIdentity.tokendanceInstallationId = tokendanceInstallationId;
                            else
                                delete nextIdentity.tokendanceInstallationId;
                            if (collectorOwner)
                                nextIdentity.collectorOwner = collectorOwner;
                            else
                                delete nextIdentity.collectorOwner;
                            if (collectorError)
                                nextIdentity.collectorError = collectorError;
                            else
                                delete nextIdentity.collectorError;
                            scope.identity = nextIdentity;
                            this.store.run("UPDATE device_local_grants SET scope_json=?,reported_at=? WHERE device_id=? AND local_grant_id='shared'", JSON.stringify(scope), now(), deviceId);
                            this.changed();
                        }
                        catch { /* ignore malformed existing scope */ }
                    }
                    return;
                }
                if (event.type === "reconcile.page.done") {
                    if (phone)
                        return;
                    const state = this.syncStates.get(ws);
                    if (!state || state.dcpDone || !state.dcpHasMore || !state.dcpBatchId)
                        return;
                    if (event.syncRoundId !== state.syncRoundId || event.batchId !== state.dcpBatchId)
                        return;
                    state.dcpPendingBatchSignal = { type: "page_done", batchId: state.dcpBatchId };
                    this.tryAdvanceDcpBatch(deviceId, ws, state);
                    return;
                }
                if (event.type === "dcp.sync.done") {
                    if (phone)
                        return;
                    const state = this.syncStates.get(ws);
                    if (!state || state.dcpDone || state.dcpHasMore || !state.dcpBatchId)
                        return;
                    if (event.syncRoundId !== state.syncRoundId || event.batchId !== state.dcpBatchId)
                        return;
                    state.dcpPendingBatchSignal = { type: "sync_done", batchId: state.dcpBatchId };
                    this.tryAdvanceDcpBatch(deviceId, ws, state);
                    return;
                }
                if (event.type === "collector.bootstrap") {
                    const handler = this.onCollectorBootstrap;
                    const deviceRow = this.store.get("SELECT name FROM devices WHERE id=?", deviceId);
                    const deviceName = typeof deviceRow?.name === "string" ? deviceRow.name : deviceId;
                    if (!handler) {
                        if (ws.readyState === WebSocket.OPEN)
                            ws.send(JSON.stringify({ type: "collector.bootstrap.result", ok: false, error: "not_configured" }));
                        return;
                    }
                    void handler(deviceId, deviceName).then((payload) => {
                        if (this.sockets.get(deviceId) !== ws || ws.readyState !== WebSocket.OPEN)
                            return;
                        if (payload)
                            ws.send(JSON.stringify({ type: "collector.bootstrap.result", ok: true, payload }));
                        else
                            ws.send(JSON.stringify({ type: "collector.bootstrap.result", ok: false, error: "not_configured" }));
                    }, (err) => {
                        if (this.sockets.get(deviceId) !== ws || ws.readyState !== WebSocket.OPEN)
                            return;
                        ws.send(JSON.stringify({ type: "collector.bootstrap.result", ok: false, error: err instanceof Error ? err.message : "bootstrap_failed" }));
                    });
                    return;
                }
                if (event.type === "hello") {
                    const version = Number(event.policyVersion);
                    if (!Number.isSafeInteger(version) || version < 1)
                        throw new Error("Invalid local policy");
                    if (phone !== (event.platform === "android") || (phone && (event.phone !== true || !this.phoneSessionActive(deviceId))))
                        throw new Error("Invalid device platform");
                    const supplied = event.identity && typeof event.identity === "object" ? event.identity : {};
                    const rawInstId = typeof supplied.tokendanceInstallationId === "string" ? supplied.tokendanceInstallationId.trim() : "";
                    const tokendanceInstallationId = !phone && /^ins_[A-Za-z0-9_-]{8,128}$/.test(rawInstId) ? rawInstId : undefined;
                    const rawOwner = phone ? undefined : supplied.collectorOwner;
                    const collectorOwner = rawOwner === "tokendance" || rawOwner === "nexbot" || rawOwner === "none" ? rawOwner : undefined;
                    const collectorError = !phone && isCollectorErrorCode(supplied.collectorError) ? supplied.collectorError : undefined;
                    const nexbotReported = !phone ? parseDeviceNexBotReportedInfo(event.nexbot ?? supplied.nexbot) : null;
                    const persistedNexBot = nexbotReported
                        ? {
                            ...(nexbotReported.version ? { version: nexbotReported.version } : {}),
                            ...(nexbotReported.installKind ? { installKind: nexbotReported.installKind } : {}),
                            ...(nexbotReported.updatePlatform ? { updatePlatform: nexbotReported.updatePlatform } : {}),
                            ...(nexbotReported.serviceUnit ? { serviceUnit: nexbotReported.serviceUnit } : {}),
                            ...(nexbotReported.serviceScope ? { serviceScope: nexbotReported.serviceScope } : {}),
                            ...(nexbotReported.runtimeMode ? { runtimeMode: nexbotReported.runtimeMode } : {}),
                        }
                        : undefined;
                    if (!phone && nexbotReported) {
                        this.nexbotInfos.set(deviceId, nexbotReported);
                        const activeUpgrade = this.nexbotUpgrades.get(deviceId);
                        if (activeUpgrade && isNexBotUpgradeActive(activeUpgrade.phase)) {
                            const newVersion = nexbotReported.version;
                            const upgraded = Boolean(newVersion &&
                                ((activeUpgrade.targetVersion && newVersion === activeUpgrade.targetVersion) ||
                                    (activeUpgrade.previousVersion && newerVersion(newVersion, activeUpgrade.previousVersion))));
                            if (upgraded) {
                                this.nexbotUpgrades.set(deviceId, {
                                    ...activeUpgrade,
                                    phase: "succeeded",
                                    targetVersion: newVersion,
                                    progress: 1,
                                    error: undefined,
                                    updatedAt: now(),
                                });
                            }
                            else if (activeUpgrade.phase === "restarting") {
                                this.nexbotUpgrades.set(deviceId, {
                                    ...activeUpgrade,
                                    phase: "failed",
                                    error: "设备重连后版本未变化，升级可能已取消或回滚",
                                    updatedAt: now(),
                                });
                            }
                        }
                    }
                    else if (!phone) {
                        this.nexbotInfos.delete(deviceId);
                    }
                    const identity = { hostname: typeof supplied.hostname === "string" ? supplied.hostname.slice(0, 255) : "", os: typeof supplied.os === "string" ? supplied.os.slice(0, 80) : "", release: typeof supplied.release === "string" ? supplied.release.slice(0, 100) : "", architecture: typeof supplied.architecture === "string" ? supplied.architecture.slice(0, 30) : "", supported: Array.isArray(supplied.supported) ? supplied.supported.filter((action) => ["device.info", "device.read", "device.list", "device.exec", "device.computer", "cli.agents", "secret-material"].includes(String(action))) : ["device.read", "device.list", "device.exec"], ...(tokendanceInstallationId ? { tokendanceInstallationId } : {}), ...(collectorOwner ? { collectorOwner } : {}), ...(collectorError ? { collectorError } : {}), ...(persistedNexBot && Object.keys(persistedNexBot).length ? { nexbot: persistedNexBot } : {}) };
                    const cliAgents = phone || event.cliAgents === undefined ? null : parseCliAgentsCapability(event.cliAgents);
                    // The pairing fixes the device class. An Android hello can never opt in
                    // to filesystem, shell, CLI agents, collectors or vault material.
                    if (phone)
                        identity.supported = ["device.info", "device.phone"];
                    const scope = { root: "shared", info: identity.supported.includes("device.info"), read: !phone, exec: !phone && event.exec !== false, computer: !phone && event.computer === true && identity.supported.includes("device.computer"), cliAgents: cliAgents !== null, identity, ...(phone ? { phone: true } : {}) };
                    const capabilities = phone ? identity.supported : [...(scope.info ? ["device.info"] : []), ...(scope.read ? ["device.read", "device.list"] : []), ...(scope.exec ? ["device.exec"] : []), ...(scope.computer ? ["device.computer"] : []), ...(cliAgents ? ["cli.agents"] : [])];
                    this.store.run("UPDATE devices SET capabilities_json=?,last_seen_at=?,platform=? WHERE id=?", JSON.stringify(capabilities), now(), phone ? "android" : ["windows", "macos", "linux"].includes(String(event.platform)) ? String(event.platform) : "windows", deviceId);
                    // Backfill machine_id onto pre-migration bound computers from hello.machineId or active client_instance_hash,
                    // and heal stale session_id links when a newer session exists for the same machine_id.
                    // Phone grants expire with the login and must never be reused across sessions.
                    if (!phone && deviceId !== this.hostDeviceId) {
                        const explicitHelloMachine = typeof event.machineId === "string" && event.machineId.length === 64 && /^[a-f0-9]+$/.test(event.machineId)
                            ? event.machineId
                            : normalizeMachineId(event.machineId);
                        const linked = !explicitHelloMachine
                            ? this.store.get(`SELECT c.client_instance_hash FROM devices d
                   JOIN client_sessions c ON c.session_id = d.session_id
                   WHERE d.id=? AND d.machine_id IS NULL AND c.client_instance_hash IS NOT NULL`, deviceId)
                            : undefined;
                        const instanceHash = explicitHelloMachine ??
                            (typeof linked?.client_instance_hash === "string" && linked.client_instance_hash ? linked.client_instance_hash : undefined);
                        if (instanceHash) {
                            try {
                                this.store.run(`UPDATE devices SET machine_id=?
                   WHERE id=? AND machine_id IS NULL
                     AND NOT EXISTS (SELECT 1 FROM devices WHERE workspace_id=? AND owner_user_id=? AND machine_id=?)`, instanceHash, deviceId, this.store.workspace, this.store.owner, instanceHash);
                            }
                            catch { /* another row claimed this machine_id concurrently */ }
                        }
                        const devRow = this.store.get("SELECT name,session_id,machine_id FROM devices WHERE id=?", deviceId);
                        const resolvedMachineId = typeof devRow?.machine_id === "string" && devRow.machine_id ? devRow.machine_id : undefined;
                        if (resolvedMachineId) {
                            const currentSid = typeof devRow?.session_id === "string" && devRow.session_id ? devRow.session_id : undefined;
                            const currentActive = currentSid
                                ? Boolean(this.store.get(`SELECT 1 FROM client_sessions c JOIN user_sessions s ON s.id=c.session_id
                       WHERE c.session_id=? AND s.workspace_id=? AND s.user_id=? AND s.revoked_at IS NULL AND s.expires_at>?`, currentSid, this.store.workspace, this.store.owner, now()))
                                : false;
                            if (!currentActive) {
                                const activeMatch = this.store.get(`SELECT c.session_id FROM client_sessions c JOIN user_sessions s ON s.id=c.session_id
                   WHERE s.workspace_id=? AND s.user_id=? AND s.revoked_at IS NULL AND s.expires_at>?
                     AND c.client_instance_hash=?
                   ORDER BY s.created_at DESC LIMIT 1`, this.store.workspace, this.store.owner, now(), resolvedMachineId);
                                if (activeMatch && typeof activeMatch.session_id === "string") {
                                    const newSid = activeMatch.session_id;
                                    const devName = typeof devRow?.name === "string" && devRow.name.trim() ? devRow.name.trim().slice(0, 80) : "";
                                    this.store.transaction(() => {
                                        this.store.run("UPDATE devices SET session_id=? WHERE id=?", newSid, deviceId);
                                        if (devName) {
                                            this.store.run("UPDATE client_sessions SET name=? WHERE session_id=?", devName, newSid);
                                        }
                                    });
                                }
                            }
                        }
                    }
                    this.store.run("INSERT INTO device_local_grants(device_id,local_grant_id,workspace_id,owner_user_id,policy_version,scope_json,status,reported_at) VALUES(?,'shared',?,?,?,?, 'active',?) ON CONFLICT(device_id,local_grant_id) DO UPDATE SET policy_version=excluded.policy_version,scope_json=excluded.scope_json,status='active',reported_at=excluded.reported_at", deviceId, this.store.workspace, this.store.owner, version, JSON.stringify(scope), now());
                    this.store.run("UPDATE device_grants SET status='stale' WHERE device_id=? AND local_policy_version!=?", deviceId, version);
                    this.connectionSupported.set(ws, new Set(identity.supported.map(String)));
                    this.syncStates.delete(ws);
                    this.reconciledUnknownCalls.delete(deviceId);
                    let nexUserId;
                    if (!phone) {
                        try {
                            nexUserId = resolveOwnerNexIdentity(this.store)?.nexUserId;
                        }
                        catch { /* ignore on minimal store */ }
                    }
                    // Negotiate syncProtocol=2 only for CLI-capable nodes; old clients, Android, and non-CLI nodes keep legacy v1 handshake (S1.18).
                    const wantsSyncV2 = !phone && cliAgents !== null && Boolean(this.cli) && Number(event.syncProtocol) >= 2;
                    if (wantsSyncV2) {
                        const syncRoundId = id();
                        const syncState = {
                            syncRoundId,
                            dcpCursor: null,
                            dcpBatchId: null,
                            dcpBatchCallIds: new Set(),
                            dcpBatchAccountedIds: new Set(),
                            dcpPendingBatchSignal: null,
                            dcpHasMore: false,
                            dcpDone: false,
                            expectCli: true,
                            cliDone: false,
                            synced: false,
                        };
                        this.syncStates.set(ws, syncState);
                        ws.send(JSON.stringify({
                            type: "bound",
                            coreId: this.store.get("SELECT core_id FROM workspaces").core_id,
                            deviceId,
                            ownerId: this.store.owner,
                            ...(nexUserId ? { nexUserId } : {}),
                            syncProtocol: 2,
                            syncRoundId,
                        }));
                        this.sendNextReconcilePage(deviceId, ws, syncState);
                        this.cliCaps.set(deviceId, cliAgents);
                        this.cli?.deviceOnline(deviceId, cliAgents, {
                            syncRoundId,
                            onCliDone: () => {
                                if (this.sockets.get(deviceId) !== ws || this.syncStates.get(ws) !== syncState)
                                    return;
                                syncState.cliDone = true;
                                this.maybeFinishSync(deviceId, ws, syncState);
                            },
                        });
                    }
                    else {
                        ws.send(JSON.stringify({ type: "bound", coreId: this.store.get("SELECT core_id FROM workspaces").core_id, deviceId, ownerId: this.store.owner, ...(nexUserId ? { nexUserId } : {}), ...(phone ? { serverTime: now() } : {}) }));
                        const unresolved = this.store.all(`SELECT d.id,t.argument_hash,k.status task_status${phone ? ", CASE WHEN t.tool_name='device.info' THEN 'info' ELSE json_extract(t.arguments_json,'$.operation') END operation" : ""}
              FROM device_calls d JOIN tool_calls t ON t.id=d.id JOIN tasks k ON k.id=t.task_id WHERE d.device_id=? AND d.status='unknown'`, deviceId);
                        if (!phone)
                            for (const call of unresolved)
                                if (["cancelling", "cancelled"].includes(String(call.task_status)))
                                    ws.send(JSON.stringify({ type: "cancel", callId: call.id, argumentHash: call.argument_hash }));
                        if (unresolved.length)
                            ws.send(JSON.stringify({ type: "reconcile", calls: unresolved }));
                        if (cliAgents)
                            this.cliCaps.set(deviceId, cliAgents);
                        else
                            this.cliCaps.delete(deviceId);
                        this.cli?.deviceOnline(deviceId, cliAgents);
                    }
                    // Require explicit computerPreviewVersion === COMPUTER_PREVIEW_PROTOCOL_VERSION so legacy
                    // nodes that only report a boolean (and ignore versioned allowedCallIds) stay disabled.
                    const computerPreview = !phone &&
                        scope.computer &&
                        event.computerPreview === true &&
                        event.computerPreviewVersion === COMPUTER_PREVIEW_PROTOCOL_VERSION;
                    if (computerPreview)
                        this.computerPreviewCaps.add(deviceId);
                    else
                        this.computerPreviewCaps.delete(deviceId);
                    this.computerPreview?.deviceOnline(deviceId, computerPreview);
                    if (!wantsSyncV2)
                        this.notifyDeviceOnline(deviceId);
                    this.changed();
                }
                if (event.type === "result") {
                    const callId = text(event.callId, 100), call = this.store.get("SELECT d.*,t.task_id,t.tool_name,t.argument_hash,t.arguments_json FROM device_calls d JOIN tool_calls t ON t.id=d.id WHERE d.id=? AND d.device_id=?", callId, deviceId);
                    const wireJson = JSON.stringify(event.result), wireResultHash = hash(wireJson);
                    if (event.resultHash !== wireResultHash)
                        throw new Error("Result digest mismatch");
                    if (!call) {
                        const key = retentionKey("receipt", deviceId, callId, String(event.argumentHash), wireResultHash);
                        if (!this.store.get("SELECT 1 FROM retired_call_keys WHERE digest=?", key))
                            throw new Error("Result source mismatch");
                        ws.send(JSON.stringify({ type: "ack", callId, resultHash: wireResultHash }));
                        this.markDcpCallAccounted(deviceId, ws, callId);
                        return;
                    }
                    if (event.argumentHash !== call.argument_hash)
                        throw new Error("Result source mismatch");
                    if (call.received_at && (call.wire_hash ?? call.result_hash) === wireResultHash) {
                        ws.send(JSON.stringify({ type: "ack", callId, resultHash: wireResultHash }));
                        this.markDcpCallAccounted(deviceId, ws, callId);
                        return;
                    }
                    let maskEntries = this.callMasks.get(callId)?.entries;
                    this.callMasks.delete(callId);
                    if (!maskEntries && typeof call.arguments_json === "string") {
                        try {
                            const refs = secretRefsIn(JSON.parse(call.arguments_json));
                            if (refs.length > 0) {
                                maskEntries = (this.vault ?? new Vault(this.store, this.changed)).maskEntriesForRefs(refs);
                            }
                        }
                        catch { /* ignore */ }
                    }
                    let storedResult = event.result;
                    if (maskEntries && maskEntries.length > 0) {
                        const coreMasked = maskDeep(storedResult, maskEntries);
                        storedResult = coreMasked.value;
                        if (coreMasked.count > 0 && storedResult && typeof storedResult === "object" && !Array.isArray(storedResult)) {
                            const recordResult = storedResult;
                            const prior = typeof recordResult.masked === "number" ? recordResult.masked : 0;
                            recordResult.masked = prior + coreMasked.count;
                        }
                    }
                    const json = JSON.stringify(storedResult), resultHash = hash(json);
                    if (call.result_hash && call.result_hash !== resultHash && call.result_hash !== wireResultHash)
                        throw new Error("Immutable result conflict");
                    if (call.received_at) {
                        // Older gateways persisted only the masked hash. A verified resend
                        // can establish the wire proof, but must never restore expired data.
                        if (call.wire_hash)
                            throw new Error("Immutable wire result conflict");
                        this.store.run("UPDATE device_calls SET wire_hash=? WHERE id=?", wireResultHash, callId);
                        ws.send(JSON.stringify({ type: "ack", callId, resultHash: wireResultHash }));
                        this.markDcpCallAccounted(deviceId, ws, callId);
                        return;
                    }
                    this.store.transaction(() => {
                        if (call.status === "unknown" && storedResult && typeof storedResult === "object" && storedResult.reconciled)
                            this.store.insert("call_reconciliations", { id: id(), tool_call_id: callId, ...this.store.scope(), argument_hash: call.argument_hash, decision_key: resultHash, expected_call_version: call.version, source: "device_result", outcome: storedResult.outcome === "confirmed_not_executed" ? "confirmed_not_executed" : "confirmed_stopped", evidence_json: json, created_at: now() });
                        const status = event.failed === true ? "failed" : "succeeded";
                        const updated = this.store.run("UPDATE tool_calls SET status=?,result_json=?,result_hash=?,version=version+1 WHERE id=? AND status IN ('executing','unknown','ready')", status, json, resultHash, callId);
                        // If cancellation won the race its tool record may have a different
                        // result. Keep that device's late receipt separately in that case.
                        const shared = Number(updated.changes) > 0;
                        this.store.run("UPDATE device_calls SET status=?,result_json=?,result_in_tool=?,result_hash=?,wire_hash=?,received_at=?,version=version+1 WHERE id=?", status, shared ? "null" : json, Number(shared), resultHash, wireResultHash, now(), callId);
                        this.store.run("UPDATE tasks SET status='queued' WHERE id=(SELECT task_id FROM tool_calls WHERE id=?) AND status='needs_reconciliation' AND NOT EXISTS (SELECT 1 FROM tool_calls WHERE task_id=tasks.id AND status='unknown')", callId);
                    });
                    ws.send(JSON.stringify({ type: "ack", callId, resultHash: wireResultHash }));
                    this.markDcpCallAccounted(deviceId, ws, callId);
                    this.reconciledUnknownCalls.get(deviceId)?.delete(callId);
                    const pending = this.pending.get(callId);
                    if (pending) {
                        clearTimeout(pending.timer);
                        this.pending.delete(callId);
                        pending.resolve(storedResult);
                    }
                    // A lease kept for a stopped round's in-flight call can go now that the device has reported.
                    if (call.tool_name === "device.computer") {
                        const failedResult = event.failed === true || (!!storedResult && typeof storedResult === "object" && (storedResult.isError === true || Boolean(storedResult.error)));
                        const pointer = failedResult ? undefined : parseComputerPointer(storedResult?.structured?.pointer);
                        this.computerPreview?.onStep({
                            taskId: String(call.task_id),
                            deviceId,
                            callId,
                            args: parseArgsObject(call.arguments_json),
                            status: failedResult ? "failed" : "done",
                            at: now(),
                            ...(pointer ? { pointer } : {}),
                        });
                    }
                    this.onCallSettled?.(callId);
                    this.changed();
                }
                if (event.type === "unknown") {
                    const callId = text(event.callId, 100);
                    this.callMasks.delete(callId);
                    const outstanding = this.store.run("UPDATE device_calls SET status='unknown' WHERE id=? AND device_id=? AND received_at IS NULL", callId, deviceId);
                    this.markDcpCallAccounted(deviceId, ws, callId);
                    if (!outstanding.changes)
                        return;
                    const toolCall = this.store.get("SELECT task_id,tool_name,arguments_json FROM tool_calls WHERE id=? AND target_id=?", callId, deviceId);
                    let reconciledSet = this.reconciledUnknownCalls.get(deviceId);
                    if (!reconciledSet) {
                        reconciledSet = new Set();
                        this.reconciledUnknownCalls.set(deviceId, reconciledSet);
                    }
                    reconciledSet.add(callId);
                    this.store.run("UPDATE tool_calls SET status='unknown' WHERE id=? AND target_id=? AND result_json IS NULL", callId, deviceId);
                    const pending = this.pending.get(callId);
                    if (pending) {
                        clearTimeout(pending.timer);
                        this.pending.delete(callId);
                        pending.reject(new Error("设备运行中断，执行结果未知；请在设备上核实"));
                    }
                    if (toolCall?.tool_name === "device.computer") {
                        this.computerPreview?.onStep({
                            taskId: String(toolCall.task_id),
                            deviceId,
                            callId,
                            args: parseArgsObject(toolCall.arguments_json),
                            status: "unknown",
                            at: now(),
                        });
                    }
                    this.changed();
                }
            }
            catch {
                ws.close(1008, "Invalid DCP message");
            }
        });
        ws.on("close", () => {
            this.alive.delete(ws);
            this.socketCredentials.delete(ws);
            this.connectionSupported.delete(ws);
            this.syncStates.delete(ws);
            if (this.sockets.get(deviceId) === ws) {
                this.sockets.delete(deviceId);
                this.telemetry.delete(deviceId);
                this.cpuHistories.delete(deviceId);
                this.connectionHosts.delete(deviceId);
                this.cliCaps.delete(deviceId);
                this.computerPreviewCaps.delete(deviceId);
                this.nexbotInfos.delete(deviceId);
                const activeUpgrade = this.nexbotUpgrades.get(deviceId);
                if (activeUpgrade && isNexBotUpgradeActive(activeUpgrade.phase)) {
                    if (activeUpgrade.phase === "installing") {
                        this.nexbotUpgrades.set(deviceId, { ...activeUpgrade, phase: "restarting", updatedAt: now() });
                    }
                    else if (activeUpgrade.phase === "checking" || activeUpgrade.phase === "downloading") {
                        this.nexbotUpgrades.set(deviceId, {
                            ...activeUpgrade,
                            phase: "failed",
                            error: "升级过程中设备断开连接",
                            updatedAt: now(),
                        });
                    }
                }
                this.reconciledUnknownCalls.delete(deviceId);
                this.cli?.deviceOffline(deviceId);
                for (const [callId, pending] of this.pending)
                    if (pending.deviceId === deviceId) {
                        clearTimeout(pending.timer);
                        this.pending.delete(callId);
                        this.callMasks.delete(callId);
                        this.store.run("UPDATE device_calls SET status='unknown' WHERE id=? AND result_json IS NULL", callId);
                        this.store.run("UPDATE tool_calls SET status='unknown' WHERE id=? AND result_json IS NULL", callId);
                        pending.reject(new Error("设备连接中断，正在等待重新连接后核对执行结果"));
                        if (pending.toolName === "device.computer" && pending.taskId) {
                            this.computerPreview?.onStep({ taskId: pending.taskId, deviceId, callId, args: pending.args ?? {}, status: "unknown", at: now() });
                        }
                    }
                this.computerPreview?.deviceOffline(deviceId);
            }
            this.changed();
        });
    }
    execute(call, args) {
        const deviceId = String(call.target_id);
        // An exclusive resource held by another unfinished task is not queued for: the caller learns who holds it and
        // what to wait for, and nothing reaches the device.
        const resources = leaseResources(String(call.tool_name), args);
        if (resources.length && this.leases) {
            const lease = this.leases.acquire(String(call.task_id), deviceId, resources);
            if (!lease.ok) {
                if (call.tool_name === "device.computer") {
                    this.computerPreview?.onStep({ taskId: String(call.task_id), deviceId, callId: String(call.id), args, status: "failed", at: now() });
                }
                return Promise.resolve({ error: `${resourceNames[lease.resource] ?? lease.resource}正被「${lease.holder.label}」使用${lease.reason}`, waitingFor: waitingKey(deviceId, lease.resource) });
            }
        }
        const previous = this.queues.get(deviceId) ?? Promise.resolve();
        const run = previous.catch(() => { }).then(() => this.executeNow(call, args));
        const settled = run.catch(() => { });
        this.queues.set(deviceId, settled);
        void settled.then(() => { if (this.queues.get(deviceId) === settled)
            this.queues.delete(deviceId); });
        return run;
    }
    async executeNow(call, args) {
        const deviceId = String(call.target_id);
        let ws = this.sockets.get(deviceId);
        if ((!ws || ws.readyState !== WebSocket.OPEN) && this.onWakeDevice && this.wakeInfo?.(deviceId)?.wakeable) {
            await this.onWakeDevice(deviceId, 60_000).catch(() => undefined);
            ws = this.sockets.get(deviceId);
        }
        const local = this.store.get("SELECT * FROM device_local_grants WHERE device_id=? AND local_grant_id='shared' AND status='active'", deviceId);
        if (!ws || ws.readyState !== WebSocket.OPEN || !local)
            throw new Error(!ws || ws.readyState !== WebSocket.OPEN ? "设备离线，请确认设备上的 NexBot 已登录并在线" : "设备没有本地授权，请在设备上开启本机控制");
        // Closes BOTH the pre-hello window (not yet in connectionSupported) and the syncProtocol=2 bound-pre-synced window (S1.03).
        if (!this.isDeviceSynced(deviceId))
            throw new Error("设备正在同步状态，请稍后重试");
        if (local.policy_version !== JSON.parse(String(call.authorization_snapshot_json)).localPolicyVersion)
            throw new Error("设备本地权限版本已变化，旧批准无效");
        const scope = JSON.parse(String(local.scope_json));
        if (scope.phone || call.tool_name === "device.phone") {
            if (!scope.phone || !this.connectionSupported.get(ws)?.has("device.phone") || !this.phoneSessionActive(deviceId))
                throw new Error("手机未授权或登录已失效");
            if (call.tool_name !== "device.phone" && call.tool_name !== "device.info")
                throw new Error("手机不支持电脑操作");
            if (call.tool_name === "device.phone" && !this.phoneAllowed?.(String(call.task_id)))
                throw new Error("仅允许从本人登录的 NexBot 私聊操作手机");
            if (!this.store.get("SELECT 1 FROM tool_calls t JOIN tasks k ON k.id=t.task_id WHERE t.id=? AND t.status='executing' AND k.ended_at IS NULL AND k.status='running'", call.id))
                throw new Error("手机任务已停止");
        }
        if (call.tool_name === "device.computer") {
            if (!scope.computer)
                throw new Error("设备未启用屏幕控制");
            if (!this.store.get("SELECT 1 FROM tool_calls t JOIN tasks k ON k.id=t.task_id WHERE t.id=? AND t.status='executing' AND k.ended_at IS NULL AND k.status='running'", call.id)) {
                throw new Error("电脑任务已停止");
            }
        }
        const old = this.store.get("SELECT * FROM device_call_receipts WHERE id=?", call.id);
        if (old?.result_json)
            return JSON.parse(String(old.result_json));
        if (old?.status === "unknown") {
            this.store.run("UPDATE tool_calls SET status='unknown' WHERE id=?", call.id);
            throw new Error("设备执行结果未知，禁止重放");
        }
        const otherUnknowns = this.store.all("SELECT id FROM device_calls WHERE device_id=? AND status='unknown' AND id!=?", deviceId, call.id);
        if (otherUnknowns.length > 0) {
            const readOnly = isDeviceRead(String(call.tool_name), args);
            const reconciledSet = this.reconciledUnknownCalls.get(deviceId);
            const hasUnreconciled = otherUnknowns.some((row) => !reconciledSet?.has(String(row.id)));
            // Keep the write fence for all writes AND keep blocking reads while any unknown call has not been reconciled;
            // allow conflict-free reads once every unknown call on this device has been reconciled (S1.07).
            if (!readOnly || hasUnreconciled) {
                throw new Error("设备上有一次结果未知的调用，需在设备上核实后才能继续执行");
            }
        }
        // The original device journal fences retries on that computer. Changing the
        // target must not let an automatic continuation repeat an uncertain write.
        if (!isDeviceRead(String(call.tool_name), args)) {
            const outstanding = this.store.all(`SELECT t.tool_name,t.arguments_json FROM tool_calls t
        JOIN device_calls d ON d.id=t.id WHERE t.conversation_id=? AND d.device_id!=? AND d.status='unknown'`, call.conversation_id, deviceId);
            if (outstanding.some(row => !isDeviceRead(String(row.tool_name), JSON.parse(String(row.arguments_json))))) {
                throw new Error("原设备上的操作可能已经生效。请先核实其结果，再在另一台设备上执行更改。");
            }
        }
        if (this.store.get("SELECT id FROM device_calls WHERE device_id=? AND status IN ('delivered','running') AND id!=?", deviceId, call.id))
            throw new Error("设备仍在执行上一项调用，请稍后重试");
        const refs = secretRefsIn(args);
        let secretMaterial;
        let maskEntries;
        if (refs.length > 0) {
            const liveSupported = this.connectionSupported.get(ws);
            const dbSupported = Array.isArray(scope.identity?.supported) ? scope.identity.supported.map(String) : [];
            if (!liveSupported || !liveSupported.has("secret-material") || !dbSupported.includes("secret-material")) {
                throw new Error("请更新客户端后再使用密钥");
            }
            const vault = this.vault ?? new Vault(this.store, this.changed);
            const sink = call.tool_name === "device.computer" ? "type" : "exec";
            const channel = this.externalChannel?.(String(call.task_id)) ?? "app";
            const resolved = vault.resolve(refs, `bot:${String(call.bot_id)}`, sink, channel, String(call.id));
            maskEntries = resolved.mask;
            if (call.tool_name === "device.exec" && args.secretEnv && typeof args.secretEnv === "object" && !Array.isArray(args.secretEnv)) {
                const env = {};
                const labels = {};
                for (const [envName, rawRef] of Object.entries(args.secretEnv)) {
                    const parsed = parseSecretRef(String(rawRef));
                    const key = `${parsed.itemId}.${parsed.field}`;
                    const value = resolved.material.get(key);
                    if (value === undefined)
                        throw new Error("密钥字段不存在");
                    env[envName] = value;
                    const desc = vault.describeRef(parsed.itemId, parsed.field);
                    if (desc)
                        labels[envName] = `${desc.scene}·${desc.fieldLabel}`;
                }
                secretMaterial = { env, labels };
            }
            else if (call.tool_name === "device.computer") {
                const params = args.parameters && typeof args.parameters === "object" && !Array.isArray(args.parameters)
                    ? args.parameters
                    : {};
                const rawTpl = typeof params.text === "string" && secretRefsIn(params.text).length > 0
                    ? params.text
                    : typeof params.value === "string" && secretRefsIn(params.value).length > 0
                        ? params.value
                        : "";
                const parsed = parseExactSecretTemplate(rawTpl);
                if (!parsed)
                    throw new Error("device.computer 密钥模板无效");
                const value = resolved.material.get(`${parsed.itemId}.${parsed.field}`);
                if (value === undefined)
                    throw new Error("密钥字段不存在");
                const desc = vault.describeRef(parsed.itemId, parsed.field);
                secretMaterial = { text: value, labels: { text: desc ? `${desc.scene}·${desc.fieldLabel}` : "密钥" } };
            }
        }
        const issued = now(), leaseExpires = issued + DEVICE_LEASE_MS, deadline = issued + DEVICE_DEADLINE_MS, grantId = id();
        if (!old)
            this.store.transaction(() => {
                this.store.insert("device_grants", { id: grantId, ...this.store.scope(), bot_id: call.bot_id, device_id: deviceId, local_grant_id: "shared", local_policy_version: local.policy_version, scope_json: local.scope_json, status: "active", created_at: issued, expires_at: deadline });
                this.store.insert("device_calls", { id: call.id, ...this.store.scope(), bot_id: call.bot_id, device_id: deviceId, grant_id: grantId, local_grant_id: "shared", grant_version: 1, local_policy_version: local.policy_version, status: "delivered", delivery_count: 1, lease_seq: 1, lease_issued_at: issued, lease_expires_at: leaseExpires, deadline_at: deadline, created_at: issued - 1 });
            });
        if (maskEntries && maskEntries.length > 0) {
            this.pruneExpiredCallMasks(issued);
            this.callMasks.set(String(call.id), { entries: maskEntries, expiresAt: issued + CALL_MASK_TTL_MS });
        }
        return new Promise((resolve, reject) => {
            const timer = setTimeout(() => {
                this.pending.delete(String(call.id));
                this.callMasks.delete(String(call.id));
                this.store.run("UPDATE device_calls SET status='unknown' WHERE id=? AND result_json IS NULL", call.id);
                this.store.run("UPDATE tool_calls SET status='unknown' WHERE id=? AND result_json IS NULL", call.id);
                if (call.tool_name === "device.computer") {
                    this.computerPreview?.onStep({ taskId: String(call.task_id), deviceId, callId: String(call.id), args, status: "unknown", at: now() });
                }
                reject(new Error("设备未返回确认，结果未知；不会自动再次执行"));
                if (ws.readyState === WebSocket.OPEN)
                    ws.send(JSON.stringify({ type: "reconcile", calls: [{ id: call.id, argument_hash: call.argument_hash, ...(scope.phone ? { operation: call.tool_name === "device.info" ? "info" : args.operation } : {}) }] }));
            }, DEVICE_DEADLINE_MS + 5_000);
            this.pending.set(String(call.id), { resolve, reject, timer, deviceId, taskId: String(call.task_id), toolName: String(call.tool_name), args });
            ws.send(JSON.stringify({ type: "call", callId: call.id, canonicalEnvelope: call.canonical_envelope, argumentHash: call.argument_hash, localPolicyVersion: local.policy_version, leaseSeq: 1, leaseMs: DEVICE_LEASE_MS, leaseExpiresAt: leaseExpires, deadlineAt: deadline, args, ...(secretMaterial ? { secretMaterial } : {}) }));
            if (call.tool_name === "device.computer") {
                this.computerPreview?.onStep({ taskId: String(call.task_id), deviceId, callId: String(call.id), args, status: "running", at: issued });
            }
        });
    }
    cancelTask(taskId) {
        for (const call of this.store.all("SELECT d.id,d.device_id,t.argument_hash,t.tool_name,t.arguments_json FROM device_calls d JOIN tool_calls t ON t.id=d.id WHERE t.task_id=? AND d.result_json IS NULL AND d.status IN ('delivered','running','unknown')", taskId)) {
            this.store.run("UPDATE device_calls SET status='unknown' WHERE id=? AND result_json IS NULL", call.id);
            const ws = this.sockets.get(String(call.device_id));
            if (ws?.readyState === WebSocket.OPEN)
                ws.send(JSON.stringify({ type: "cancel", callId: call.id, argumentHash: call.argument_hash }));
            const pending = this.pending.get(String(call.id));
            this.callMasks.delete(String(call.id));
            if (pending) {
                clearTimeout(pending.timer);
                this.pending.delete(String(call.id));
                pending.reject(new Error("用户停止了设备执行，等待设备确认结果"));
            }
            if (call.tool_name === "device.computer") {
                this.computerPreview?.onStep({
                    taskId,
                    deviceId: String(call.device_id),
                    callId: String(call.id),
                    args: parseArgsObject(call.arguments_json),
                    status: "unknown",
                    at: now(),
                });
            }
        }
    }
    /** A computer that lost its installation id pairs again as a new device and leaves its old,
     * now unreachable record behind. Once `deviceId` has sent a full session list, an offline
     * record with the same name and platform that holds any of the same native sessions (UUIDs
     * generated on that machine) is the same computer: move its worktree names over and revoke it. */
    retireSupersededBy(deviceId) {
        const self = this.store.get("SELECT name,platform FROM devices WHERE id=? AND status='bound' AND platform IN ('windows','macos','linux')", deviceId);
        if (!self)
            return [];
        const stale = this.store.all(`SELECT d.id FROM devices d
       WHERE d.workspace_id=? AND d.owner_user_id=? AND d.id!=? AND d.status!='revoked' AND d.platform=? AND d.name=?
         AND EXISTS (SELECT 1 FROM cli_agent_sessions old JOIN cli_agent_sessions mine
           ON mine.device_id=? AND mine.engine=old.engine AND mine.native_id=old.native_id
           WHERE old.device_id=d.id)`, this.store.workspace, this.store.owner, deviceId, self.platform, self.name, deviceId).map((row) => String(row.id)).filter((id) => id !== this.hostDeviceId && !this.sockets.has(id));
        for (const staleId of stale) {
            this.store.transaction(() => {
                this.store.run(`UPDATE cli_worktree_aliases SET device_id=? WHERE device_id=?
             AND NOT EXISTS (SELECT 1 FROM cli_worktree_aliases mine WHERE mine.device_id=? AND mine.path_key=cli_worktree_aliases.path_key)`, deviceId, staleId, deviceId);
                this.store.audit("device.supersede", "device", staleId, { by: deviceId });
            });
            this.revoke(staleId);
        }
        return stale;
    }
    revoke(deviceId, options) {
        if (deviceId === this.hostDeviceId)
            throw new Error("主设备无需撤销配对；可在 Agent 工具权限中限制能力");
        const conditional = Boolean(options &&
            (options.selfRevoke === true ||
                options.expectedCredentialId !== undefined ||
                options.expectedDeviceToken !== undefined));
        let outcome = { revoked: true };
        let matchedCredentialId = null;
        this.store.transaction(() => {
            const device = this.store.get("SELECT id,status FROM devices WHERE id=? AND workspace_id=? AND owner_user_id=?", deviceId, this.store.workspace, this.store.owner);
            if (conditional) {
                if (!device) {
                    outcome = { revoked: false, reason: "not_found" };
                    return;
                }
                if (device.status === "revoked") {
                    outcome = { revoked: false, reason: "already_revoked" };
                    return;
                }
                const active = this.store.get("SELECT id,access_hash FROM device_credentials WHERE device_id=? AND status='active' LIMIT 1", deviceId);
                const expectedCred = options?.expectedCredentialId !== undefined ? options.expectedCredentialId.trim() : undefined;
                const expectedTok = options?.expectedDeviceToken !== undefined ? options.expectedDeviceToken.trim() : undefined;
                if (expectedCred === undefined && expectedTok === undefined) {
                    // Self-revoke without cryptographic or credentialId proof MUST NOT fall back to unconditional delete (F02).
                    outcome = { revoked: false, reason: "proof_required" };
                    return;
                }
                if (!active) {
                    outcome = { revoked: false, reason: "credential_mismatch" };
                    return;
                }
                if (expectedCred !== undefined) {
                    if (!expectedCred || String(active.id) !== expectedCred) {
                        outcome = { revoked: false, reason: "credential_mismatch" };
                        return;
                    }
                }
                if (expectedTok !== undefined) {
                    if (!expectedTok) {
                        outcome = { revoked: false, reason: "credential_mismatch" };
                        return;
                    }
                    const givenHash = Buffer.from(hash(expectedTok), "utf8");
                    const storedHash = Buffer.from(String(active.access_hash), "utf8");
                    if (givenHash.length !== storedHash.length || !timingSafeEqual(givenHash, storedHash)) {
                        outcome = { revoked: false, reason: "credential_mismatch" };
                        return;
                    }
                }
                matchedCredentialId = String(active.id);
            }
            else if (!device) {
                outcome = { revoked: false, reason: "not_found" };
                return;
            }
            this.store.run("UPDATE devices SET status='revoked',revoked_at=? WHERE id=?", now(), deviceId);
            this.store.run("UPDATE device_credentials SET status='revoked' WHERE device_id=?", deviceId);
            this.store.run("UPDATE device_grants SET status='revoked' WHERE device_id=?", deviceId);
            this.store.run("UPDATE device_local_grants SET status='revoked' WHERE device_id=?", deviceId);
            outcome = { revoked: true };
        });
        if (!outcome.revoked)
            return outcome;
        this.computerPreviewCaps.delete(deviceId);
        this.connectionHosts.delete(deviceId);
        const liveSocket = this.sockets.get(deviceId);
        if (liveSocket) {
            const liveCred = this.socketCredentials.get(liveSocket);
            if (!matchedCredentialId || !liveCred || liveCred === matchedCredentialId) {
                liveSocket.close();
            }
        }
        this.reconciledUnknownCalls.delete(deviceId);
        this.telemetry.delete(deviceId);
        this.cpuHistories.delete(deviceId);
        this.nexbotInfos.delete(deviceId);
        this.nexbotUpgrades.delete(deviceId);
        this.cli?.deviceRevoked(deviceId);
        this.onDeviceRevoked?.(deviceId);
        this.computerPreview?.deviceOffline(deviceId);
        this.changed();
        return outcome;
    }
    isOnline(deviceId) {
        return this.sockets.get(deviceId)?.readyState === WebSocket.OPEN;
    }
    supportsComputerPreview(deviceId) {
        return this.isOnline(deviceId) && this.computerPreviewCaps.has(deviceId);
    }
    sendComputerPreview(deviceId, streamId, active, options) {
        const ws = this.sockets.get(deviceId);
        if (!ws || ws.readyState !== WebSocket.OPEN)
            return false;
        if (active && !this.computerPreviewCaps.has(deviceId))
            return false;
        const control = {
            type: "computer.preview",
            streamId,
            active,
            ...(options?.version !== undefined ? { version: options.version } : {}),
            ...(options?.allowedCallIds !== undefined ? { allowedCallIds: options.allowedCallIds } : {}),
            ...(options?.resync ? { resync: true } : {}),
        };
        ws.send(JSON.stringify(control));
        return true;
    }
    /** Sends one Agent mode message to a device. Throws an error with `code = "device_offline"` when there is no open link or the device never declared `cliAgents`. */
    sendCli(deviceId, message) {
        const ws = this.cliSocket(deviceId);
        ws.send(JSON.stringify(message));
    }
    sendCliBinary(deviceId, frame) {
        const ws = this.cliSocket(deviceId);
        ws.send(frame, { binary: true });
    }
    cliSocket(deviceId) {
        const ws = this.sockets.get(deviceId);
        if (!ws || ws.readyState !== WebSocket.OPEN || !this.cliCaps.has(deviceId))
            throw Object.assign(new Error("设备离线"), { code: "device_offline" });
        return ws;
    }
    close() { clearInterval(this.heartbeatTimer); this.socketCredentials.clear(); this.connectionSupported.clear(); this.computerPreviewCaps.clear(); this.connectionHosts.clear(); this.syncStates.clear(); this.reconciledUnknownCalls.clear(); this.nexbotInfos.clear(); this.nexbotUpgrades.clear(); this.callMasks.clear(); for (const p of this.pending.values()) {
        clearTimeout(p.timer);
        p.reject(new Error("Core shutting down"));
    } this.pending.clear(); for (const ws of this.sockets.values())
        ws.terminate(); this.wss.close(); }
}
