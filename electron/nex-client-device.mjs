import { createHash, randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import path from "node:path";
import os from "node:os";
import { assertFixtureChildPathSafe } from "./fixture-isolation.mjs";

/** Refresh the login when it has this long left, as the Apple and Android clients do. */
export const REFRESH_LEAD_MS = 30 * 60_000;

// Only a rejected login stops this computer's executor; a network or server
// hiccup keeps it running and the next check retries.
const loginRejected = (error) => error?.status === 401 || error?.status === 403;
const rejected = (message) => Object.assign(new Error(message), { status: 401 });

export function consentScope(session) {
  return createHash("sha256").update(JSON.stringify([session.origin, session.coreId, session.workspaceId || session.sessionId])).digest("hex");
}

// The controller holds credentials in the main process. Renderers receive only
// public state and cannot select a Core, token, device identity or command.
export class ClientDevice {
  // `sessionRefreshed` opts in to refreshing the login here; it must save the
  // rotated token, because the old one stops working. Hosts that refresh the
  // login themselves leave it out so two refreshers never rotate each other out.
  constructor({ directory, safeStorage, request, createNode, changed = () => {}, interval = 15_000, sessionRefreshed, machineId, getProtectedIdentities, computerOptions, fixtureMode, profileName, powerHelper, connectionOptions }) {
    Object.assign(this, { directory, safeStorage, request, createNode, changed, interval, sessionRefreshed, machineId, getProtectedIdentities, computerOptions, fixtureMode, profileName, powerHelper, connectionOptions });
    this.generation = 0; this.queue = Promise.resolve(); this.status = "未连接"; this.refreshAfter = 0; this.refreshCeiling = 0;
  }
  enqueue(work) {
    const result = this.queue.then(work);
    this.queue = result.catch(() => {});
    return result;
  }
  state() {
    const local = this.runtime?.node.publicState();
    return { available: true, name: this.session?.name ?? "此电脑", status: this.error || local?.status || this.status,
      connected: !!local?.connected, deviceId: local?.deviceId || this.record?.deviceId || "",
      credentialId: this.record?.credentialId || "",
      authorized: !!this.consent?.allowed,
      root: this.record?.root || "", exec: !!this.record?.exec, computer: !!this.record?.computer,
      computerSupported: this.runtime?.node.computer.available() ?? ["win32", "darwin", "linux"].includes(process.platform),
      cliAgents: { available: local ? !!local.cliAgents : true, enabled: this.record?.cliAgents !== false,
        hc: local?.cliAgents?.hc ?? "starting", engines: local?.cliAgents?.engines ?? [] },
      unknownCalls: local?.unknownCalls ?? [] };
  }
  assertSafeFile(file) {
    if (this.fixtureMode) assertFixtureChildPathSafe(this.directory, file, { allowEqual: true });
  }
  read(file) { this.assertSafeFile(file); return JSON.parse(this.safeStorage.decryptString(readFileSync(file))); }
  write(file, value) { this.assertSafeFile(file); writeFileSync(file, this.safeStorage.encryptString(JSON.stringify(value)), { mode: 0o600 }); }
  valid(epoch) { return epoch === this.generation && !!this.session; }
  async closeRuntime() { const runtime = this.runtime; this.runtime = undefined; if (runtime) await runtime.close(); }
  async verify(session) {
    if (session.expiresAt <= Date.now()) throw rejected("登录已过期");
    const result = await this.request(session.origin, "/api/session", { token: session.token });
    if (!result.authenticated || result.sessionId !== session.sessionId || result.coreId !== session.coreId) throw rejected("登录已失效");
  }
  async refreshSession(epoch) {
    const session = this.session, at = Date.now();
    if (!this.sessionRefreshed || !this.valid(epoch) || session.expiresAt - at > REFRESH_LEAD_MS || session.expiresAt <= this.refreshCeiling || at < this.refreshAfter) return;
    // A failed refresh keeps the current token; retry at most once a minute until it expires.
    this.refreshAfter = at + 60_000;
    let next;
    try { next = await this.request(session.origin, "/api/auth/refresh", {}, session.token); } catch { return; }
    if (typeof next?.token !== "string" || !next.token || next.sessionId !== session.sessionId || next.coreId !== session.coreId || !(next.expiresAt > Date.now())) return;
    // If Core cannot extend past the refresh window (e.g. hard upstream expiry ceiling),
    // stop polling refresh every minute so we do not hammer the endpoint or race with cookies.
    if (next.expiresAt - Date.now() <= REFRESH_LEAD_MS) this.refreshCeiling = next.expiresAt;
    if (next.token === session.token && next.expiresAt === session.expiresAt) return;
    if (this.session === session) this.session = { ...session, token: next.token, expiresAt: next.expiresAt };
    // Save the rotated token even if this login stopped meanwhile: the old one is already dead.
    try { await this.sessionRefreshed(next); } catch {}
  }
  start(session) {
    const epoch = ++this.generation;
    clearTimeout(this.timer);
    this.session = { ...session }; this.error = ""; this.status = "正在连接此电脑"; this.refreshAfter = 0; this.refreshCeiling = 0;
    return this.enqueue(async () => {
      await this.closeRuntime();
      if (!this.valid(epoch)) return;
      this.consent = undefined; this.record = undefined;
      try { await this.connect(epoch); } catch { this.error = "此电脑连接失败，正在重试"; await this.closeRuntime(); }
      if (this.valid(epoch)) { this.changed(); this.schedule(epoch); }
    });
  }
  async connect(epoch) {
    const session = this.session;
    await this.verify(session);
    if (!this.valid(epoch)) return;
    const state = await this.request(session.origin, "/api/state", undefined, session.token);
    if (!this.valid(epoch)) return;
    // The authenticated snapshot has a persistent per-workspace Core ID.
    // Public service IDs and display names are shared and cannot scope consent.
    this.consentFile = path.join(this.directory, `consent-${consentScope({ ...session, workspaceId: state.sync?.coreId })}.bin`);
    this.assertSafeFile(this.consentFile);
    this.consent = existsSync(this.consentFile) ? this.read(this.consentFile) : undefined;
    this.useFolder(session, state.sync?.coreId);
    if (this.corruptBinding) {
      this.error = "本机设备绑定文件已损坏，请重新授权";
      return;
    }
    if (this.record) {
      const remote = state.devices.find((d) => d.id === this.record.deviceId);
      const remoteBound = Boolean(remote && remote.status === "bound");
      const remoteCredId = remote && typeof remote.credential_id === "string" && remote.credential_id ? remote.credential_id : null;
      const credentialMismatch = Boolean(this.record.credentialId && remoteCredId && this.record.credentialId !== remoteCredId);
      if (!remoteBound || credentialMismatch) {
        // Within one login, revocation or credential supersession must not be undone by silently
        // registering a replacement. A new login may register this computer again (R06 / F02).
        if (!this.record.sessionId || this.record.sessionId === session.sessionId) {
          this.error = credentialMismatch ? "此电脑已在其他登录重新配对，当前连接已停止" : "此电脑已被撤销，请重新登录后连接";
          return;
        }
        this.record = undefined;
      } else if (!this.record.credentialId) {
        // Legacy binding without `credentialId`: prove correspondence via `POST /api/devices/binding` (`deviceToken`)
        // before backfilling `credentialId` or connecting (S2.15)!
        let proof = null;
        try {
          proof = await this.request(
            session.origin,
            "/api/devices/binding",
            { id: this.record.deviceId, deviceToken: this.record.token },
            session.token,
          );
        } catch {
          proof = null;
        }
        if (!this.valid(epoch)) return;
        if (proof?.status && proof.status !== "bound") {
          this.error = "此电脑已被撤销，请重新登录后连接";
          return;
        }
        if (proof?.tokenMatchesActive === false) {
          this.error = "此电脑已在其他登录重新配对，当前连接已停止";
          return;
        }
        if (proof?.tokenMatchesActive === true && typeof proof.credentialId === "string" && proof.credentialId) {
          this.record = { ...this.record, credentialId: proof.credentialId };
          this.write(this.recordFile, this.record);
        } else {
          this.error = "无法核实旧版设备绑定凭据，请重新授权此电脑";
          return;
        }
      }
    }
    if (!this.record) {
      const platform = process.platform === "darwin" ? "macos" : process.platform === "linux" ? "linux" : "windows";
      const pair = await this.request(session.origin, "/api/devices", { name: session.name, platform, ...(this.machineId ? { machineId: this.machineId } : {}) }, session.token);
      if (!this.valid(epoch)) {
        if (pair?.deviceId && (pair?.credentialId || pair?.token)) {
          await this.request(
            session.origin,
            "/api/devices/revoke",
            {
              id: pair.deviceId,
              selfRevoke: true,
              ...(pair.credentialId ? { expectedCredentialId: pair.credentialId } : { deviceToken: pair.token }),
            },
            session.token,
          ).catch(() => {});
        }
        return;
      }
      this.record = {
        deviceId: pair.deviceId,
        token: pair.token,
        ...(typeof pair.credentialId === "string" && pair.credentialId ? { credentialId: pair.credentialId } : {}),
        sessionId: session.sessionId,
        root: "",
        exec: false,
        computer: false,
      };
      this.write(this.recordFile, this.record);
    }
    // Login enables this device for as long as it stays signed in; there is no pause. Old declined
    // grants and a pause stored by an earlier client are dropped, so that computer reconnects.
    if (!this.consent?.allowed || this.consent.paused !== undefined) {
      this.consent = { allowed: true };
      this.write(this.consentFile, this.consent);
    }
    const keyFile = path.join(this.folder, "key.bin");
    this.assertSafeFile(keyFile);
    const key = existsSync(keyFile) ? Buffer.from(this.read(keyFile), "base64") : randomBytes(32);
    if (!existsSync(keyFile)) this.write(keyFile, key.toString("base64"));
    const computer = this.computerOptions || this.getProtectedIdentities
      ? { ...this.computerOptions, ...(this.getProtectedIdentities ? { getProtectedIdentities: this.getProtectedIdentities } : {}) }
      : undefined;
    this.runtime = this.createNode(this.folder, key, this.changed, session.origin, {
      autoConnect: false,
      cliAgents: this.fixtureMode ? true : { nativeNex: true },
      ...(computer ? { computer } : {}),
      ...(this.fixtureMode ? { fixtureMode: true } : {}),
      ...(this.profileName ? { profileName: this.profileName } : {}),
      ...(this.machineId ? { machineId: this.machineId } : {}),
      ...(this.powerHelper !== undefined ? { powerHelper: this.powerHelper } : {}),
      ...(this.connectionOptions ? { connection: this.connectionOptions } : {}),
    });
    const computerReady = this.runtime.node.computer.available();
    const computerAllowed = this.consent.allowed && computerReady && this.record.computerEnabled !== false;
    this.record = { ...this.record, sessionId: session.sessionId, root: this.consent.allowed ? os.homedir() : "", exec: this.consent.allowed, computer: computerAllowed };
    this.write(this.recordFile, this.record);
    this.runtime.node.configure({ ...this.record, origin: session.origin, computer: computerAllowed, cliAgents: this.record.cliAgents !== false });
    this.error = "";
  }
  /**
   * One device identity per computer and account workspace, so signing in
   * again keeps the same device instead of leaving the old one offline.
   * Older Cores without a workspace ID keep the per-login scope.
   */
  useFolder(session, workspaceId) {
    const scope = (parts) => createHash("sha256").update(JSON.stringify(parts)).digest("hex");
    const legacy = path.join(this.directory, scope([session.origin, session.coreId, session.sessionId]));
    this.folder = workspaceId ? path.join(this.directory, scope([session.origin, session.coreId, "workspace", workspaceId])) : legacy;
    this.assertSafeFile(legacy);
    this.assertSafeFile(this.folder);
    const legacyBinding = path.join(legacy, "binding.bin");
    this.assertSafeFile(legacyBinding);
    // Carry this login's existing device over once instead of registering a new one.
    if (this.folder !== legacy && !existsSync(this.folder) && existsSync(legacyBinding)) renameSync(legacy, this.folder);
    mkdirSync(this.folder, { recursive: true });
    this.recordFile = path.join(this.folder, "binding.bin");
    this.assertSafeFile(this.recordFile);
    this.corruptBinding = false;
    if (existsSync(this.recordFile)) {
      try {
        this.record = this.read(this.recordFile);
      } catch {
        this.record = undefined;
        this.corruptBinding = true;
      }
    } else {
      this.record = undefined;
    }
  }
  schedule(epoch) {
    this.timer = setTimeout(() => {
      void this.enqueue(async () => {
        if (!this.valid(epoch)) return;
        try {
          await this.refreshSession(epoch);
          if (!this.valid(epoch)) return;
          await this.verify(this.session);
          if (!this.valid(epoch)) return;
          if (!this.runtime) await this.connect(epoch);
          this.error = this.runtime ? "" : this.error;
        } catch (error) {
          if (loginRejected(error)) { await this.closeRuntime(); this.error = "登录已失效，已暂停本机操作"; }
          else if (!this.runtime) this.error = "网络暂不可用，正在重试";
        }
        if (this.valid(epoch)) { this.changed(); this.schedule(epoch); }
      });
    }, this.interval);
    this.timer.unref?.();
  }
  configure(update) {
    const epoch = this.generation;
    return this.enqueue(() => this.applyConfigure(epoch, update));
  }
  /** The Agent session switch, kept for this device across logins. */
  setCliAgentsEnabled(enabled) {
    const epoch = this.generation;
    return this.enqueue(async () => {
      if (this.runtime) return this.applyConfigure(epoch, { cliAgents: enabled === true });
      if (!this.valid(epoch) || !this.record) throw new Error("请等待此电脑完成登录");
      this.record = { ...this.record, cliAgents: enabled === true }; this.write(this.recordFile, this.record); this.changed(); return this.state();
    });
  }
  /** The Computer Use switch for this device; on by default when runtime is available. */
  setComputerEnabled(enabled) {
    const epoch = this.generation;
    return this.enqueue(async () => {
      const want = enabled === true;
      if (this.runtime) {
        if (want && !this.runtime.node.computer.available()) throw new Error("本机 computer use 运行时不可用");
        return this.applyConfigure(epoch, { computerEnabled: want, computer: want && this.runtime.node.computer.available() });
      }
      if (!this.valid(epoch) || !this.record) throw new Error("请等待此电脑完成登录");
      this.record = { ...this.record, computerEnabled: want, computer: want }; this.write(this.recordFile, this.record); this.changed(); return this.state();
    });
  }
  async applyConfigure(epoch, update) {
    if (!this.valid(epoch) || !this.runtime) throw new Error("请等待此电脑连接后重试");
    try { await this.verify(this.session); }
    catch (error) {
      if (!loginRejected(error)) throw new Error("网络暂不可用，请稍后重试");
      await this.closeRuntime(); this.error = "登录已失效，已暂停本机操作"; this.changed(); throw new Error(this.error);
    }
    if (!this.valid(epoch) || !this.runtime) throw new Error("登录已变化");
    const next = { ...this.record, ...update };
    this.runtime.node.configure({ ...next, origin: this.session.origin });
    this.record = next; this.write(this.recordFile, next); this.changed(); return this.state();
  }
  notifySystemWake(reason = "host_resume") {
    this.runtime?.node?.notifySystemWake?.(reason);
  }
  notifyNetworkChange(online = true) {
    this.runtime?.node?.notifyNetworkChange?.(online);
  }
  reconcile(callId, version) {
    return this.enqueue(async () => {
      if (!this.runtime) throw new Error("此电脑未连接");
      this.runtime.node.reconcile(callId, version); return this.state();
    });
  }
  stop({ revoke = false } = {}) {
    ++this.generation; clearTimeout(this.timer);
    const session = this.session;
    this.session = undefined;
    // Cut off new input immediately, even while an earlier network check waits.
    const closing = this.closeRuntime();
    return this.enqueue(async () => {
      await closing;
      if (revoke && session && this.record?.deviceId && (this.record.credentialId || this.record.token)) {
        await this.request(
          session.origin,
          "/api/devices/revoke",
          {
            id: this.record.deviceId,
            selfRevoke: true,
            ...(this.record.credentialId ? { expectedCredentialId: this.record.credentialId } : { deviceToken: this.record.token }),
          },
          session.token,
        ).catch(() => {});
      }
      this.record = undefined; this.consent = undefined; this.status = "未连接"; this.error = ""; this.changed();
    });
  }
}
