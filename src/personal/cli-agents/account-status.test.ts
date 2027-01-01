import { describe, expect, it } from "vitest";
import type { CliAccountView } from "../../../shared/cli-agents";
import {
  accountStatusMeta,
  agyPoolAccountAction,
  newSessionAccountIssue,
  resolveInitialAccountRoute,
} from "./AccountWeeklyQuota";

function makeAccount(overrides: Partial<CliAccountView> = {}): CliAccountView {
  return {
    id: "acc_1",
    engine: "agy",
    name: "团队账号池",
    builtIn: false,
    isDefault: false,
    sharedHome: false,
    continuationKey: "agy:pool",
    dirLabel: "",
    status: "ok",
    ...overrides,
  };
}

describe("AGY pool account status, actions, and new-session prompts", () => {
  const pool = { gatewayUrl: "https://pool.example.test" };

  it("maps pool status and next action consistently", () => {
    expect(accountStatusMeta(makeAccount({ agyPool: pool, status: "ok" }))).toBeNull();
    expect(agyPoolAccountAction(makeAccount({ agyPool: pool, status: "ok" }))).toBeNull();

    const exhausted = makeAccount({ agyPool: pool, status: "ok", statusDetail: "账号池额度已用尽，请稍后重试" });
    expect(accountStatusMeta(exhausted)).toEqual({ label: "额度用尽", tone: "warn" });
    expect(agyPoolAccountAction(exhausted)).toBeNull();

    const revoked = makeAccount({ agyPool: pool, status: "unauth", statusDetail: "账号池令牌已失效，请重新接入" });
    expect(accountStatusMeta(revoked)).toEqual({ label: "令牌失效", tone: "danger" });
    expect(agyPoolAccountAction(revoked)).toBe("reconnect");

    const mismatch = makeAccount({ agyPool: pool, status: "unauth", statusDetail: "身份不匹配" });
    expect(accountStatusMeta(mismatch)).toEqual({ label: "令牌失效", tone: "danger" });
    expect(agyPoolAccountAction(mismatch)).toBe("reconnect");

    const localLogin = makeAccount({ agyPool: pool, status: "unauth", statusDetail: "需要先登录本机 Antigravity" });
    expect(accountStatusMeta(localLogin)).toEqual({ label: "需登录本机", tone: "warn" });
    expect(agyPoolAccountAction(localLogin)).toBe("loginLocal");

    const missing = makeAccount({ agyPool: pool, status: "missing", statusDetail: "未安装 Antigravity CLI" });
    expect(accountStatusMeta(missing)).toEqual({ label: "未安装 AGY", tone: "warn" });
    expect(agyPoolAccountAction(missing)).toBe("reconnect");

    const conflict = makeAccount({ agyPool: pool, status: "conflict", statusDetail: "账号池未接入，请重新接入" });
    expect(accountStatusMeta(conflict)).toEqual({ label: "未接入", tone: "danger" });
    expect(agyPoolAccountAction(conflict)).toBe("reconnect");

    const unreachable = makeAccount({ agyPool: pool, status: "unknown", statusDetail: "账号池无法连接" });
    expect(accountStatusMeta(unreachable)).toEqual({ label: "不可达", tone: "warn" });
    expect(agyPoolAccountAction(unreachable)).toBeNull();

    // Regular and API accounts never return pool actions.
    expect(agyPoolAccountAction(makeAccount({ status: "unauth" }))).toBeNull();
    expect(agyPoolAccountAction(makeAccount({ engine: "claude", api: { baseUrl: "https://api.example.test", keyHint: "1234" }, status: "conflict" }))).toBeNull();
  });

  it("produces accurate new-session issue text and action button for pool, api, and native accounts", () => {
    const revoked = makeAccount({ agyPool: pool, status: "unauth", statusDetail: "账号池令牌已失效，请重新接入" });
    expect(newSessionAccountIssue("Antigravity CLI", revoked)).toEqual({
      message: "Antigravity CLI「团队账号池」令牌失效",
      actionLabel: "重新接入",
    });

    const localLogin = makeAccount({ agyPool: pool, status: "unauth", statusDetail: "需要先登录本机 Antigravity" });
    expect(newSessionAccountIssue("Antigravity CLI", localLogin)).toEqual({
      message: "Antigravity CLI「团队账号池」需登录本机",
      actionLabel: "登录本机",
    });

    const missing = makeAccount({ agyPool: pool, status: "missing", statusDetail: "未安装 Antigravity CLI" });
    expect(newSessionAccountIssue("Antigravity CLI", missing)).toEqual({
      message: "Antigravity CLI「团队账号池」未安装 AGY",
      actionLabel: "重新接入",
    });

    const conflict = makeAccount({ agyPool: pool, status: "conflict", statusDetail: "账号池未接入，请重新接入" });
    expect(newSessionAccountIssue("Antigravity CLI", conflict)).toEqual({
      message: "Antigravity CLI「团队账号池」未接入",
      actionLabel: "重新接入",
    });

    // Healthy or unknown pool account does not block new session.
    expect(newSessionAccountIssue("Antigravity CLI", makeAccount({ agyPool: pool, status: "ok" }))).toBeNull();
    expect(newSessionAccountIssue("Antigravity CLI", makeAccount({ agyPool: pool, status: "unknown", statusDetail: "账号池无法连接" }))).toBeNull();

    // Native Antigravity & API accounts keep existing behavior unchanged.
    const nativeUnauth = makeAccount({ id: "default:agy", name: "默认", builtIn: true, isDefault: true, status: "unauth" });
    expect(newSessionAccountIssue("Antigravity CLI", nativeUnauth)).toEqual({
      message: "Antigravity CLI「默认」未登录",
      actionLabel: "前往登录",
    });

    const apiConflict = makeAccount({
      id: "acc_api",
      engine: "claude",
      name: "中转",
      api: { baseUrl: "https://api.example.test", keyHint: "abcd" },
      status: "conflict",
      statusDetail: "密钥不在这台电脑上，请重新填写",
    });
    expect(newSessionAccountIssue("Claude Code", apiConflict)).toEqual({
      message: "Claude Code「中转」密钥不在这台电脑上，请重新填写",
      actionLabel: "编辑配置",
    });
  });

  it("routes initialAuthAccountId to pool view, default:agy login, api form, or native auth", () => {
    const defaultAgy = makeAccount({ id: "default:agy", name: "默认", builtIn: true, isDefault: true, status: "unauth" });
    const poolRevoked = makeAccount({ id: "pool_revoked", agyPool: pool, status: "unauth", statusDetail: "账号池令牌已失效" });
    const poolMissing = makeAccount({ id: "pool_missing", agyPool: pool, status: "missing", statusDetail: "未安装 Antigravity CLI" });
    const poolLocal = makeAccount({ id: "pool_local", agyPool: pool, status: "unauth", statusDetail: "需要先登录本机 Antigravity" });
    const apiAcc = makeAccount({
      id: "acc_api",
      engine: "claude",
      name: "中转",
      api: { baseUrl: "https://api.example.test", keyHint: "abcd" },
      status: "conflict",
    });

    const accounts = [defaultAgy, poolRevoked, poolMissing, poolLocal, apiAcc];

    expect(resolveInitialAccountRoute("pool_revoked", accounts)).toEqual({ kind: "pool", editing: poolRevoked });
    expect(resolveInitialAccountRoute("pool_missing", accounts)).toEqual({ kind: "pool", editing: poolMissing });
    expect(resolveInitialAccountRoute("pool_local", accounts)).toEqual({ kind: "auth", account: defaultAgy });
    // Even if default:agy is missing from the initial list, loginLocal falls back to default:agy (never the pool account itself).
    const fallbackRoute = resolveInitialAccountRoute("pool_local", [poolLocal]);
    expect(fallbackRoute.kind).toBe("auth");
    if (fallbackRoute.kind === "auth") {
      expect(fallbackRoute.account.id).toBe("default:agy");
    }
    expect(resolveInitialAccountRoute("acc_api", accounts)).toEqual({ kind: "form", engine: "claude", editing: apiAcc });
    expect(resolveInitialAccountRoute("default:agy", accounts)).toEqual({ kind: "auth", account: defaultAgy });
    expect(resolveInitialAccountRoute("missing_id", accounts)).toEqual({ kind: "list" });
  });
});
