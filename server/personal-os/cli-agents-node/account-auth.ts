// Remote & local sign-in flows for Codex, Claude Code, and Antigravity CLI.
// Each account has at most one active flow (5-minute hard timeout).
// Credentials, API keys, and pasted authorization codes are never logged.
import type { ChildProcessByStdio } from "node:child_process";
import type { Readable, Writable } from "node:stream";
import type {
  CliAccountEngine,
  CliAuthErrorCode,
  CliAuthFlowView,
  CliAuthMethod,
  CliAuthStartInput,
  CliAuthSubmitInput,
  CliEngine,
} from "../../../shared/cli-agents.ts";
import { killCliTree, spawnCli } from "../../procs.ts";
import { type CliAccountManager, type ResolvedAccount } from "./accounts.ts";
import { systemProxyEnvironment } from "./system-proxy.ts";

const FLOW_TIMEOUT_MS = 5 * 60_000;
const URL_READY_TIMEOUT_MS = 25_000;

const CODEX_URL_RE = /^https:\/\/(?:auth\.openai\.com|chatgpt\.com)\/[^\s]+$/i;
const CLAUDE_URL_RE = /https:\/\/(?:[a-z0-9-]+\.)?(?:claude\.ai|claude\.com|anthropic\.com)\/[^\s"'<>)]+/i;
const GOOGLE_URL_RE = /https:\/\/(?:accounts\.google\.com|antigravity\.google)\/[^\s"'<>)]+/i;
const NETWORK_ERROR_RE = /network error|i\/o timeout|dial tcp|econnrefused|econnreset|etimedout|enotfound|proxyconnect|tls handshake|failed to fetch|could not resolve|connectex/i;
// oxlint-disable-next-line eslint/no-control-regex
const ANSI_RE = /\u001b\[[0-9;]*[A-Za-z]/g;

const TERMINAL_PHASES = new Set<CliAuthFlowView["phase"]>(["succeeded", "failed", "cancelled"]);

interface ActiveFlow {
  view: CliAuthFlowView;
  resolved: ResolvedAccount;
  child?: ChildProcessByStdio<Writable, Readable, Readable>;
  timer?: NodeJS.Timeout;
  urlTimer?: NodeJS.Timeout;
  settled: boolean;
  lastEmittedPhase?: CliAuthFlowView["phase"];
  cancelRpc?: () => void;
  urlDebounce?: NodeJS.Timeout;
  gen: number;
  accountVersion: number;
}

export interface AccountAuthOptions {
  accounts: CliAccountManager;
  findCli: (engine: CliEngine) => Promise<string | null>;
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  systemProxy?: (platform: NodeJS.Platform, env: NodeJS.ProcessEnv) => Promise<Record<string, string>>;
  onUpdate: (flow: CliAuthFlowView) => void;
}

function isSafeHttpsUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "https:" && !parsed.username && !parsed.password;
  } catch {
    return false;
  }
}

function extractAuthCode(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed || /[\r\n\0]/.test(trimmed)) return null;
  if (/^https?:\/\//i.test(trimmed)) {
    try {
      const parsed = new URL(trimmed);
      const code = parsed.searchParams.get("code")?.trim();
      return code && !/[\r\n\0]/.test(code) ? code : null;
    } catch {
      return null;
    }
  }
  return trimmed;
}

export class CliAccountAuth {
  private readonly flows = new Map<string, ActiveFlow>();
  private readonly byAccount = new Map<string, string>();
  private readonly flowGen = new Map<string, number>();
  private readonly env: NodeJS.ProcessEnv;
  private nextGen = 1;
  private disposed = false;

  constructor(private readonly options: AccountAuthOptions) {
    this.env = options.env ?? process.env;
  }

  async dispose(): Promise<void> {
    this.disposed = true;
    const ids = [...this.flows.keys()];
    await Promise.all(ids.map((id) => this.cancel(id, "cancelled")));
  }

  async cancelForAccount(accountId: string): Promise<void> {
    const flowId = this.byAccount.get(accountId);
    if (flowId) await this.cancel(flowId, "cancelled");
  }

  private viewOrThrowSuperseded(active: ActiveFlow): CliAuthFlowView {
    if (this.flowGen.get(active.view.flowId) !== active.gen) {
      throw new Error("登录流程已被新的请求替换");
    }
    return { ...active.view };
  }

  private isCurrent(active: ActiveFlow): boolean {
    return !this.disposed && !active.settled && this.flows.get(active.view.flowId) === active && this.byAccount.get(active.view.accountId) === active.view.flowId;
  }

  async start(input: CliAuthStartInput): Promise<CliAuthFlowView> {
    this.disposed = false;
    const row = this.options.accounts.allResolved().find((a) => a.row.id === input.accountId);
    if (!row) throw new Error("账号不存在");
    const engine = row.row.engine as CliAccountEngine;

    // Register the new flow BEFORE any await so concurrent starts cannot race on the same account.
    const prevId = this.byAccount.get(input.accountId);
    const prevByAccount = prevId ? this.flows.get(prevId) : undefined;
    const prevById = this.flows.get(input.flowId);
    const gen = this.nextGen++;
    const view: CliAuthFlowView = {
      flowId: input.flowId,
      accountId: input.accountId,
      engine,
      method: input.method,
      phase: "starting",
      expiresAt: Date.now() + FLOW_TIMEOUT_MS,
      updatedAt: Date.now(),
    };
    const accountVersion = this.options.accounts.accountVersion(input.accountId);
    const active: ActiveFlow = { view, resolved: row, settled: false, gen, accountVersion };
    this.flowGen.set(input.flowId, gen);
    if (this.flowGen.size > 500) {
      const oldest = this.flowGen.keys().next().value;
      if (oldest !== undefined && !this.flows.has(oldest)) this.flowGen.delete(oldest);
    }
    this.flows.set(input.flowId, active);
    this.byAccount.set(input.accountId, input.flowId);
    this.emit(active);

    active.timer = setTimeout(() => {
      void this.fail(active, "expired", "登录已超时，请重试");
    }, FLOW_TIMEOUT_MS);
    active.timer.unref?.();

    const toCancel = new Set<ActiveFlow>();
    if (prevByAccount && prevByAccount !== active) toCancel.add(prevByAccount);
    if (prevById && prevById !== active) toCancel.add(prevById);
    for (const old of toCancel) {
      if (old.settled) continue;
      old.settled = true;
      this.cleanupTimers(old);
      if (this.flows.get(old.view.flowId) === old) this.flows.delete(old.view.flowId);
      try { old.cancelRpc?.(); } catch { /* ignore */ }
      if (old.child) await killCliTree(old.child, 2000).catch(() => {});
      old.view = { ...old.view, phase: "cancelled", updatedAt: Date.now() };
      // Never emit a cancellation for the same flowId after the new flow has already published `starting`.
      if (old.view.flowId !== active.view.flowId) this.emit(old);
    }
    if (!this.isCurrent(active)) {
      if (this.flowGen.get(active.view.flowId) !== active.gen) throw new Error("登录流程已被新的请求替换");
      return this.viewOrThrowSuperseded(active);
    }

    // Resolve CLI executable BEFORE final directory identity check to narrow the TOCTOU window.
    const executable = await this.options.findCli(engine);
    if (!this.isCurrent(active)) {
      if (this.flowGen.get(active.view.flowId) !== active.gen) throw new Error("登录流程已被新的请求替换");
      return this.viewOrThrowSuperseded(active);
    }
    if (!executable) {
      await this.fail(active, "failed", "找不到所选运行工具");
      return this.viewOrThrowSuperseded(active);
    }

    try {
      await this.options.accounts.prepareForUse(row);
    } catch {
      await this.fail(active, "failed", "无法准备账号目录");
      return this.viewOrThrowSuperseded(active);
    }
    if (!this.isCurrent(active)) {
      if (this.flowGen.get(active.view.flowId) !== active.gen) throw new Error("登录流程已被新的请求替换");
      return this.viewOrThrowSuperseded(active);
    }

    if (engine === "codex" && input.method === "apikey") {
      active.view = { ...active.view, phase: "code_input", updatedAt: Date.now() };
      this.emit(active);
      return this.viewOrThrowSuperseded(active);
    }

    const authEnv = await this.buildAuthEnv(row);
    if (!this.isCurrent(active)) {
      if (this.flowGen.get(active.view.flowId) !== active.gen) throw new Error("登录流程已被新的请求替换");
      return this.viewOrThrowSuperseded(active);
    }

    if (engine === "codex") {
      this.startCodexRpc(active, executable, input.method === "browser" ? "browser" : "device", authEnv);
    } else if (engine === "claude") {
      this.startClaudeCli(active, executable, input.claudeType === "console" ? "console" : "sub", authEnv);
    } else {
      this.startAgyCli(active, executable, authEnv);
    }

    return this.viewOrThrowSuperseded(active);
  }

  async submit(input: CliAuthSubmitInput): Promise<CliAuthFlowView> {
    const active = this.flows.get(input.flowId);
    if (!active || !this.isCurrent(active)) throw new Error("登录会话已结束");
    if (active.view.phase !== "code_input") throw new Error("当前阶段无法提交");
    const rawValue = input.value.trim();
    if (!rawValue || /[\r\n\0]/.test(rawValue)) {
      throw new Error("输入内容无效");
    }

    if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
      await this.fail(active, "failed", "账号配置已变更，请重新登录");
      return this.viewOrThrowSuperseded(active);
    }

    if (active.resolved.row.engine === "codex" && active.view.method === "apikey") {
      // Transition to `submitting` synchronously BEFORE any await to block concurrent duplicate submits.
      active.view = { ...active.view, phase: "submitting", error: undefined, errorCode: undefined, updatedAt: Date.now() };
      this.emit(active);
      const executable = await this.options.findCli("codex");
      if (!this.isCurrent(active)) {
      if (this.flowGen.get(active.view.flowId) !== active.gen) throw new Error("登录流程已被新的请求替换");
      return this.viewOrThrowSuperseded(active);
    }
      if (!executable) {
        await this.fail(active, "failed", "找不到 Codex");
        return this.viewOrThrowSuperseded(active);
      }
      if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
        await this.fail(active, "failed", "账号配置已变更，请重新登录");
        return this.viewOrThrowSuperseded(active);
      }
      try {
        await this.options.accounts.prepareForUse(active.resolved);
      } catch {
        await this.fail(active, "failed", "账号目录不可用或发生冲突，请重新登录");
        return this.viewOrThrowSuperseded(active);
      }
      if (!this.isCurrent(active) || this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
        await this.fail(active, "failed", "账号配置已变更，请重新登录");
        return this.viewOrThrowSuperseded(active);
      }
      const authEnv = await this.buildAuthEnv(active.resolved);
      if (!this.isCurrent(active)) {
        if (this.flowGen.get(active.view.flowId) !== active.gen) throw new Error("登录流程已被新的请求替换");
        return this.viewOrThrowSuperseded(active);
      }
      if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
        await this.fail(active, "failed", "账号配置已变更，请重新登录");
        return this.viewOrThrowSuperseded(active);
      }
      await this.submitCodexApiKey(active, executable, rawValue, authEnv);
      if (this.flowGen.get(active.view.flowId) !== active.gen) {
        throw new Error("登录流程已被新的请求替换");
      }
      return this.viewOrThrowSuperseded(active);
    }

    const code = extractAuthCode(rawValue);
    if (!code) throw new Error("无效的授权码或回调链接");

    if (!active.child || active.child.stdin.destroyed) {
      await this.fail(active, "expired", "登录会话已结束，请重试");
      return this.viewOrThrowSuperseded(active);
    }

    active.view = { ...active.view, phase: "submitting", error: undefined, errorCode: undefined, updatedAt: Date.now() };
    this.emit(active);
    active.child.stdin.write(`${code}\n`);
    return this.viewOrThrowSuperseded(active);
  }

  async cancel(flowId: string, reason: "cancelled" | "failed" = "cancelled"): Promise<boolean> {
    const active = this.flows.get(flowId);
    if (!active || active.settled) return true;
    active.settled = true;
    this.cleanupTimers(active);
    this.flows.delete(flowId);
    if (this.byAccount.get(active.view.accountId) === flowId) {
      this.byAccount.delete(active.view.accountId);
    }
    try {
      active.cancelRpc?.();
    } catch {
      // ignore
    }
    if (active.child) {
      await killCliTree(active.child, 2000).catch(() => {});
    }
    active.view = { ...active.view, phase: reason, updatedAt: Date.now() };
    this.emit(active);
    return true;
  }

  private cleanupTimers(active: ActiveFlow): void {
    if (active.timer) clearTimeout(active.timer);
    if (active.urlTimer) clearTimeout(active.urlTimer);
    if (active.urlDebounce) clearTimeout(active.urlDebounce);
    active.timer = active.urlTimer = active.urlDebounce = undefined;
  }

  private emit(active: ActiveFlow): void {
    const latestGen = this.flowGen.get(active.view.flowId);
    if (latestGen !== undefined && latestGen !== active.gen) return;
    if (active.lastEmittedPhase && TERMINAL_PHASES.has(active.lastEmittedPhase)) return;
    if (active.settled && !TERMINAL_PHASES.has(active.view.phase)) return;
    active.lastEmittedPhase = active.view.phase;
    this.options.onUpdate({ ...active.view });
  }

  private async succeed(active: ActiveFlow): Promise<void> {
    if (active.settled) return;
    active.settled = true;
    this.cleanupTimers(active);
    this.flows.delete(active.view.flowId);
    if (this.byAccount.get(active.view.accountId) === active.view.flowId) {
      this.byAccount.delete(active.view.accountId);
    }
    if (active.child) {
      await killCliTree(active.child, 1500).catch(() => {});
    }
    const ownsGen = this.flowGen.get(active.view.flowId) === active.gen;
    if (!ownsGen) return;
    if (this.options.accounts.accountVersion(active.view.accountId) === active.accountVersion) {
      this.options.accounts.markStatus(active.view.accountId, "ok");
      void this.options.accounts.probeAll({ id: active.view.accountId, includeQuota: true, emit: true, force: true });
    }
    active.view = { ...active.view, phase: "succeeded", error: undefined, errorCode: undefined, updatedAt: Date.now() };
    this.emit(active);
  }

  private async fail(active: ActiveFlow, code: CliAuthErrorCode, message: string): Promise<void> {
    if (active.settled) return;
    active.settled = true;
    this.cleanupTimers(active);
    this.flows.delete(active.view.flowId);
    if (this.byAccount.get(active.view.accountId) === active.view.flowId) {
      this.byAccount.delete(active.view.accountId);
    }
    if (active.child) {
      await killCliTree(active.child, 1500).catch(() => {});
    }
    if (this.flowGen.get(active.view.flowId) !== active.gen) return;
    active.view = { ...active.view, phase: "failed", errorCode: code, error: message, updatedAt: Date.now() };
    this.emit(active);
  }

  private async buildAuthEnv(resolved: ResolvedAccount): Promise<NodeJS.ProcessEnv> {
    const env = this.options.accounts.buildIsolatedEnv(resolved, this.env);
    const platform = this.options.platform ?? process.platform;
    const proxyEnv = await (this.options.systemProxy ?? systemProxyEnvironment)(platform, env).catch(() => ({}));
    return { ...env, ...proxyEnv };
  }

  private startCodexRpc(active: ActiveFlow, executable: string, mode: Extract<CliAuthMethod, "device" | "browser">, env: NodeJS.ProcessEnv): void {
    const child = spawnCli(executable, ["app-server"], { env, stdio: ["pipe", "pipe", "pipe"] });
    active.child = child;
    let buf = "";
    let loginId: string | undefined;

    const send = (payload: Record<string, unknown>) => {
      if (!child.stdin.destroyed) child.stdin.write(`${JSON.stringify(payload)}\n`);
    };

    active.cancelRpc = () => {
      if (loginId) send({ jsonrpc: "2.0", id: 99, method: "account/login/cancel", params: { loginId } });
    };

    active.urlTimer = setTimeout(() => {
      if (!active.settled && active.view.phase === "starting") {
        void this.fail(active, "timeout", "获取登录信息超时");
      }
    }, URL_READY_TIMEOUT_MS);
    active.urlTimer.unref?.();

    const handleLine = (line: string) => {
      if (active.settled || !line.trim()) return;
      let msg: Record<string, unknown>;
      try {
        msg = JSON.parse(line) as Record<string, unknown>;
      } catch {
        return;
      }
      if (msg.id === 1) {
        if (msg.error || msg.result === undefined) {
          void this.fail(active, "failed", "Codex 初始化失败");
          return;
        }
        send({ jsonrpc: "2.0", method: "initialized" });
        send({
          jsonrpc: "2.0",
          id: 2,
          method: "account/login/start",
          params: { type: mode === "browser" ? "chatgpt" : "chatgptDeviceCode" },
        });
        return;
      }
      if (msg.id === 2) {
        if (active.urlTimer) { clearTimeout(active.urlTimer); active.urlTimer = undefined; }
        const err = msg.error as { message?: string } | undefined;
        if (err) {
          const text = String(err.message ?? "");
          if (/device code login is not enabled|device code request failed with status 40[34]/i.test(text)) {
            void this.fail(active, "device_code_disabled", "登录失败：请在 ChatGPT 安全设置开启设备码登录");
          } else {
            void this.fail(active, "failed", "Codex 登录启动失败");
          }
          return;
        }
        const res = msg.result as Record<string, unknown> | undefined;
        loginId = typeof res?.loginId === "string" ? res.loginId : undefined;
        const type = res?.type;
        if (type === "chatgptDeviceCode") {
          const url = String(res?.verificationUrl ?? "");
          const userCode = String(res?.userCode ?? "").trim();
          if (!CODEX_URL_RE.test(url) || !userCode) {
            void this.fail(active, "failed", "Codex 返回了无效的设备码");
            return;
          }
          active.view = { ...active.view, phase: "device_code", url, userCode, updatedAt: Date.now() };
          this.emit(active);
        } else if (type === "chatgpt") {
          const url = String(res?.authUrl ?? "");
          if (!CODEX_URL_RE.test(url)) {
            void this.fail(active, "failed", "Codex 返回了无效的登录链接");
            return;
          }
          active.view = { ...active.view, phase: "browser", url, updatedAt: Date.now() };
          this.emit(active);
        } else {
          void this.fail(active, "failed", "Codex 返回了不支持的登录方式");
        }
        return;
      }
      if (msg.method === "account/login/completed") {
        const params = msg.params as { loginId?: string; success?: boolean } | undefined;
        if (loginId && params?.loginId && params.loginId !== loginId) return;
        if (params?.success) void this.succeed(active);
        else void this.fail(active, "failed", "Codex 登录失败");
      }
    };

    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => {
      buf += chunk;
      let idx: number;
      while ((idx = buf.indexOf("\n")) >= 0) {
        handleLine(buf.slice(0, idx));
        buf = buf.slice(idx + 1);
      }
    });
    child.on("error", () => void this.fail(active, "failed", "无法启动 Codex"));
    child.on("close", (code) => {
      if (!active.settled) {
        void this.fail(active, "failed", code === 0 ? "登录已结束" : "Codex 登录中断");
      }
    });

    send({
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: { clientInfo: { name: "nexbot", version: "1.0.0" }, capabilities: {} },
    });
  }

  private async submitCodexApiKey(active: ActiveFlow, executable: string, apiKey: string, env: NodeJS.ProcessEnv): Promise<void> {
    const child = spawnCli(executable, ["login", "--with-api-key"], { env, stdio: ["pipe", "pipe", "pipe"] });
    active.child = child;
    // Drain stderr without ever forwarding raw output (it could echo the API key).
    child.stderr.resume();
    await new Promise<void>((resolve) => {
      let done = false;
      const finish = (settle: () => Promise<void>) => {
        if (done) return;
        done = true;
        void settle()
          .catch((err) => this.fail(active, "failed", err instanceof Error ? err.message : "API Key 验证失败"))
          .then(resolve, resolve);
      };
      child.on("error", () => {
        finish(() => this.fail(active, "failed", "无法启动 Codex"));
      });
      child.on("close", (code) => {
        finish(() => (code === 0
          ? this.succeed(active)
          : this.fail(active, "invalid_key", "API Key 无效或验证失败")));
      });
      child.stdin.write(`${apiKey}\n`);
      child.stdin.end();
    });
  }

  private startClaudeCli(active: ActiveFlow, executable: string, claudeType: "sub" | "console", baseEnv: NodeJS.ProcessEnv): void {
    const env = { ...baseEnv };
    if ((this.options.platform ?? process.platform) !== "win32") env.BROWSER = "true";
    const args = ["auth", "login", claudeType === "console" ? "--console" : "--claudeai"];
    const child = spawnCli(executable, args, { env, stdio: ["pipe", "pipe", "pipe"] });
    active.child = child;
    this.wireCodeUrlCli(active, child, CLAUDE_URL_RE, "Claude Code");
  }

  private startAgyCli(active: ActiveFlow, executable: string, baseEnv: NodeJS.ProcessEnv): void {
    const env = { ...baseEnv };
    env.AGY_CLI_DISABLE_AUTO_UPDATE = "true";
    env.PYTHONUNBUFFERED = "1";
    const args = ["acp", "--login", ...this.options.accounts.extraLaunchArgs(active.resolved)];
    const child = spawnCli(executable, args, { env, stdio: ["pipe", "pipe", "pipe"] });
    active.child = child;
    this.wireCodeUrlCli(active, child, GOOGLE_URL_RE, "Antigravity CLI");
  }

  private wireCodeUrlCli(
    active: ActiveFlow,
    child: ChildProcessByStdio<Writable, Readable, Readable>,
    urlPattern: RegExp,
    label: string,
  ): void {
    let combined = "";
    let submitTail = "";
    let sawNetworkError = false;
    active.urlTimer = setTimeout(() => {
      if (!active.settled && active.view.phase === "starting") {
        void this.fail(active, "timeout", `获取 ${label} 登录链接超时`);
      }
    }, URL_READY_TIMEOUT_MS);
    active.urlTimer.unref?.();

    const emitUrl = (candidate: string) => {
      if (active.settled || active.view.url || !isSafeHttpsUrl(candidate)) return;
      if (active.urlTimer) { clearTimeout(active.urlTimer); active.urlTimer = undefined; }
      if (active.urlDebounce) { clearTimeout(active.urlDebounce); active.urlDebounce = undefined; }
      active.view = { ...active.view, phase: "code_input", url: candidate, updatedAt: Date.now() };
      this.emit(active);
    };

    const scan = (chunk: string) => {
      if (active.settled) return;
      const clean = chunk.replace(ANSI_RE, "");
      if (active.view.phase === "submitting" && !sawNetworkError) {
        submitTail = (submitTail + clean).slice(-512);
        if (NETWORK_ERROR_RE.test(submitTail)) sawNetworkError = true;
      }
      if (active.view.url) return;
      combined += clean;
      if (combined.length > 64_000) combined = combined.slice(-32_000);
      const match = urlPattern.exec(combined);
      if (!match) return;
      const endIdx = match.index + match[0].length;
      const terminated = endIdx < combined.length && /[\s"'<>)\r\n]/.test(combined[endIdx]);
      if (terminated) {
        emitUrl(match[0]);
      } else {
        // Wait briefly in case the URL is split across adjacent stdout/stderr chunks.
        if (active.urlDebounce) clearTimeout(active.urlDebounce);
        active.urlDebounce = setTimeout(() => {
          const latest = urlPattern.exec(combined);
          if (latest) emitUrl(latest[0]);
        }, 250);
        active.urlDebounce.unref?.();
      }
    };

    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", scan);
    child.stderr.on("data", scan);
    child.on("error", () => void this.fail(active, "failed", `无法启动 ${label}`));
    child.on("close", (code) => {
      if (active.settled) return;
      if (code === 0) void this.succeed(active);
      else if (active.view.phase === "submitting") {
        if (sawNetworkError) void this.fail(active, "timeout", `连接 ${label} 登录服务失败，请检查网络或代理`);
        else void this.fail(active, "invalid_code", "授权码无效或已过期");
      } else void this.fail(active, "failed", `${label} 登录失败`);
    });
  }
}
