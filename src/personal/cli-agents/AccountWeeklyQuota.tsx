import {
  defaultCliAccountId,
  isCliAccountEngine,
  type CliAccountEngine,
  type CliAccountView,
  type CliAccountWeeklyWindow,
  type CliEngine,
} from "../../../shared/cli-agents";
import { isFreshQuotaSample } from "../../../shared/cli-stats";
import "./cli-accounts.css";

export function formatQuotaProvider(raw?: string): string | undefined {
  if (!raw) return undefined;
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  const lower = trimmed.toLowerCase();
  if (lower === "claude and gpt" || lower === "claude and gpt models") {
    return "Claude / GPT";
  }
  if (lower === "gemini models") {
    return "Gemini";
  }
  if (lower.endsWith(" models")) {
    const stripped = trimmed.slice(0, -" models".length).trim();
    if (stripped) return stripped;
  }
  return trimmed;
}

export function accountDefaultLabel(acc: CliAccountView): string | null {
  if (!acc.isDefault) return null;
  return acc.name.trim() === "默认" ? "当前默认" : "默认";
}

export function accountStatusMeta({ status, statusDetail, api, agyPool }: CliAccountView): { label: string; tone?: "warn" | "danger" } | null {
  // An API account has nothing to sign in to: its check only says what went wrong.
  if (api && status !== "ok" && statusDetail) return { label: statusDetail, tone: status === "conflict" ? "danger" : "warn" };
  if (agyPool) {
    if (status === "ok" && !statusDetail) return null;
    const detail = statusDetail ?? "";
    if (/令牌已失效|身份不匹配/.test(detail)) return { label: "令牌失效", tone: "danger" };
    if (/额度已用尽/.test(detail)) return { label: "额度用尽", tone: "warn" };
    if (/本机 Antigravity/.test(detail)) return { label: "需登录本机", tone: "warn" };
    if (/未安装/.test(detail)) return { label: "未安装 AGY", tone: "warn" };
    if (/未接入/.test(detail)) return { label: "未接入", tone: "danger" };
    if (/无法连接|心跳/.test(detail)) return { label: "不可达", tone: "warn" };
    if (status === "unauth") return { label: "令牌失效", tone: "danger" };
    if (status === "conflict") return { label: "未接入", tone: "danger" };
    if (status === "missing") return { label: "未安装 AGY", tone: "warn" };
    return { label: detail || "不可达", tone: "warn" };
  }
  switch (status) {
    case "ok":
      return null;
    case "unauth":
      return { label: "未登录", tone: "warn" };
    case "missing":
      return { label: "目录缺失", tone: "warn" };
    case "conflict":
      return { label: "配置冲突", tone: "danger" };
    case "unknown":
      return { label: "待检测" };
  }
}

export type AgyPoolAction = "reconnect" | "loginLocal" | null;

/** Shared next-action rule for AGY account-pool entries (used by list rows, new-session prompts, and initial routing). */
export function agyPoolAccountAction(acc: Pick<CliAccountView, "agyPool" | "status" | "statusDetail">): AgyPoolAction {
  if (!acc.agyPool) return null;
  const detail = acc.statusDetail ?? "";
  if (acc.status === "unauth") {
    return /本机 Antigravity/.test(detail) ? "loginLocal" : "reconnect";
  }
  if (acc.status === "conflict" || acc.status === "missing") {
    return "reconnect";
  }
  return null;
}

export function defaultAgyAccountFallback(): CliAccountView {
  return {
    id: defaultCliAccountId("agy"),
    engine: "agy",
    name: "默认",
    builtIn: true,
    isDefault: true,
    sharedHome: false,
    continuationKey: "",
    dirLabel: "",
    status: "unauth",
  };
}

export function newSessionAccountIssue(
  engineLabel: string,
  acc: CliAccountView | undefined,
): { message: string; actionLabel: string } | null {
  if (!acc || (acc.status !== "unauth" && acc.status !== "missing" && acc.status !== "conflict")) return null;
  if (acc.api) {
    return {
      message: `${engineLabel}「${acc.name}」${acc.statusDetail ?? "配置不可用"}`,
      actionLabel: "编辑配置",
    };
  }
  if (acc.agyPool) {
    const st = accountStatusMeta(acc);
    const action = agyPoolAccountAction(acc);
    return {
      message: `${engineLabel}「${acc.name}」${st?.label ?? "不可用"}`,
      actionLabel: action === "loginLocal" ? "登录本机" : "重新接入",
    };
  }
  const suffix = acc.status === "unauth" ? "未登录" : acc.status === "missing" ? "目录缺失" : "配置冲突";
  return {
    message: `${engineLabel}「${acc.name}」${suffix}`,
    actionLabel: "前往登录",
  };
}

export type InitialAccountRoute =
  | { kind: "list" }
  | { kind: "form"; engine: CliAccountEngine; editing: CliAccountView }
  | { kind: "pool"; editing: CliAccountView }
  | { kind: "auth"; account: CliAccountView };

export function resolveInitialAccountRoute(
  initialAuthAccountId: string | undefined,
  accounts: readonly CliAccountView[] | undefined,
): InitialAccountRoute {
  if (!initialAuthAccountId || !accounts?.length) return { kind: "list" };
  const found = accounts.find((a) => a.id === initialAuthAccountId);
  if (!found) return { kind: "list" };
  if (found.api) return { kind: "form", engine: found.engine, editing: found };
  if (found.agyPool) {
    if (agyPoolAccountAction(found) === "loginLocal") {
      const builtIn = accounts.find((a) => a.id === defaultCliAccountId("agy")) ?? defaultAgyAccountFallback();
      return { kind: "auth", account: builtIn };
    }
    return { kind: "pool", editing: found };
  }
  return { kind: "auth", account: found };
}

export function engineAccounts(accounts: readonly CliAccountView[] | undefined, engine: CliEngine): CliAccountView[] {
  if (!accounts?.length || !isCliAccountEngine(engine)) return [];
  return accounts.filter((a) => a.engine === engine);
}

export function resolveAccount(
  accounts: readonly CliAccountView[] | undefined,
  engine: CliEngine,
  preferredId?: string | null,
): CliAccountView | undefined {
  const list = engineAccounts(accounts, engine);
  if (!list.length) return undefined;
  if (preferredId) {
    const found = list.find((a) => a.id === preferredId);
    if (found) return found;
  }
  return list.find((a) => a.isDefault) ?? list.find((a) => a.builtIn) ?? list[0];
}

export function accountHost(baseUrl: string): string {
  try { return new URL(baseUrl).host; } catch { return baseUrl; }
}

/** The line under an account's name: the endpoint and model it uses, or what is left of its weekly quota. */
export function AccountUsage({ account, compact = false }: { account: CliAccountView; compact?: boolean }) {
  if (account.agyPool) {
    const host = accountHost(account.agyPool.gatewayUrl);
    const detail = !compact && account.statusDetail ? account.statusDetail : undefined;
    return (
      <span className="na-acc-card-sub" title={detail ? `${account.agyPool.gatewayUrl} · ${detail}` : account.agyPool.gatewayUrl}>
        {[host, detail].filter(Boolean).join(" · ")}
      </span>
    );
  }
  if (!account.api) return <AccountWeeklyQuota weekly={account.weekly} compact={compact}/>;
  const { baseUrl, model, keyHint } = account.api;
  return <span className="na-acc-card-sub" title={baseUrl}>
    {[accountHost(baseUrl), model, compact || !keyHint ? undefined : `Key …${keyHint}`].filter(Boolean).join(" · ")}
  </span>;
}

export function AccountWeeklyQuota({
  weekly,
  compact = false,
}: {
  weekly?: readonly CliAccountWeeklyWindow[];
  compact?: boolean;
}) {
  if (!weekly?.length) {
    return compact ? null : <div className="na-acc-quota-empty">周额度 —</div>;
  }
  const now = Date.now();
  const multi = weekly.length > 1;
  return (
    <div className="na-acc-quota">
      {weekly.map((win, idx) => {
        const used = Math.max(0, Math.min(100, win.usedPercent));
        const remaining = Math.round(100 - used);
        const fresh = isFreshQuotaSample(win.observedAt, now);
        const pace = !fresh ? "idle" : used === 100 ? "exhaust" : used >= 80 ? "tight" : "ok";
        const name = (multi ? formatQuotaProvider(win.provider) : undefined) ?? "周剩余";
        const valueText = used === 100 ? "已用尽" : `${remaining}%`;
        const ariaText = used === 100 ? `${name} 已用尽` : `${name} 剩余 ${remaining}%`;
        return (
          <div key={`${win.provider ?? "w"}:${idx}`} className="na-acc-quota-row" data-pace={pace}>
            <span className="na-acc-quota-name">{name}</span>
            <div className="na-acc-quota-track" role="meter" aria-label={ariaText} aria-valuemin={0} aria-valuemax={100} aria-valuenow={remaining}>
              <span style={{ width: `${remaining}%` }} />
            </div>
            <span className="na-acc-quota-label">{valueText}</span>
          </div>
        );
      })}
    </div>
  );
}
