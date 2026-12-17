import {
  isCliAccountEngine,
  type CliAccountStatus,
  type CliAccountView,
  type CliAccountWeeklyWindow,
  type CliEngine,
} from "../../../shared/cli-agents";
import { isFreshQuotaSample } from "../../../shared/cli-stats";
import "./cli-accounts.css";

export function accountStatusMeta(status: CliAccountStatus): { label: string; tone?: "warn" | "danger" } | null {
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
        const prefix = multi && win.provider ? `${win.provider} ` : "周剩余 ";
        const text = used === 100 ? (multi && win.provider ? `${win.provider} 已用尽` : "已用尽") : `${prefix}${remaining}%`;
        return (
          <div key={`${win.provider ?? "w"}:${idx}`} className="na-acc-quota-row" data-pace={pace}>
            <div className="na-acc-quota-track" role="meter" aria-label={text} aria-valuemin={0} aria-valuemax={100} aria-valuenow={remaining}>
              <span style={{ width: `${remaining}%` }} />
            </div>
            <span className="na-acc-quota-label">{text}</span>
          </div>
        );
      })}
    </div>
  );
}
