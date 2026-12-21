import { useCallback, useEffect, useMemo, useState } from "react";
import { ArrowUpCircle, Check, ChevronDown, ChevronUp, Download, Globe, Laptop, LoaderCircle, Monitor, RefreshCw, Smartphone, Terminal, X } from "lucide-react";
import type { CliAccountView, CliEngine, CliHarnessStatus } from "../../../shared/cli-agents";
import type { ManagedDevicePlatform } from "../../../shared/device-telemetry";
import { desktop } from "../api";
import { ConfirmDialog } from "../ui/Dialog";
import { cliErrorText, fetchHarnessStatus, installHarness, upgradeHarness } from "./api";
import { AccountManagerDialog } from "./AccountManagerDialog";
import { HarnessMark } from "./tokendance/HarnessMark";
import "./cli-accounts.css";

export type DeviceManageTab = "harnesses" | "accounts";

export interface DeviceManageDialogProps {
  deviceId: string;
  deviceName: string;
  platform: ManagedDevicePlatform;
  isCurrentDevice?: boolean;
  initialTab: DeviceManageTab;
  initialAccounts?: readonly CliAccountView[];
  onAccountsChange?(accounts: CliAccountView[]): void;
  onClose(): void;
}

const HARNESS_ORDER: readonly CliEngine[] = ["codex", "claude", "agy", "zcode"];

const HARNESS_META: Record<CliEngine, { label: string }> = {
  codex: { label: "Codex" },
  claude: { label: "Claude Code" },
  agy: { label: "Antigravity CLI" },
  zcode: { label: "ZCode" },
};

type HarnessNotice =
  | { kind: "installed" }
  | { kind: "upgraded"; previousVersion?: string; version?: string; output?: string }
  | { kind: "unchanged" }
  | { kind: "error"; error: string; output?: string };

function devicePlatformIcon(platform: ManagedDevicePlatform) {
  switch (platform) {
    case "linux":
      return Terminal;
    case "windows":
      return Monitor;
    case "macos":
      return Laptop;
    case "mobile":
      return Smartphone;
    case "web":
      return Globe;
    default:
      return Laptop;
  }
}

export function DeviceManageDialog({
  deviceId,
  deviceName,
  platform,
  isCurrentDevice = false,
  initialTab,
  initialAccounts,
  onAccountsChange,
  onClose,
}: DeviceManageDialogProps) {
  const [tab, setTab] = useState<DeviceManageTab>(initialTab);
  const [harnesses, setHarnesses] = useState<CliHarnessStatus[]>([]);
  const [harnessLoaded, setHarnessLoaded] = useState(false);
  const [harnessLoading, setHarnessLoading] = useState(false);
  const [harnessError, setHarnessError] = useState("");
  const [confirmInstall, setConfirmInstall] = useState<CliEngine | null>(null);
  const [installing, setInstalling] = useState<CliEngine | null>(null);
  const [upgrading, setUpgrading] = useState<Partial<Record<CliEngine, boolean>>>({});
  const [notices, setNotices] = useState<Partial<Record<CliEngine, HarnessNotice>>>({});
  const [expandedLogs, setExpandedLogs] = useState<Partial<Record<CliEngine, boolean>>>({});
  const [accountInSub, setAccountInSub] = useState(false);
  const [accountRefreshKey, setAccountRefreshKey] = useState(0);
  const [accounts, setAccounts] = useState<readonly CliAccountView[]>(initialAccounts ?? []);

  const anyBusy = installing !== null || Object.values(upgrading).some(Boolean);
  const PlatformIcon = devicePlatformIcon(platform);

  const loadHarnesses = useCallback(async (refresh: boolean) => {
    setHarnessLoading(true);
    setHarnessError("");
    try {
      const list = await fetchHarnessStatus(deviceId, refresh);
      const byEngine = new Map(list.map((item) => [item.engine, item]));
      const ordered = HARNESS_ORDER.map((engine) => byEngine.get(engine)).filter((item): item is CliHarnessStatus => Boolean(item));
      setHarnesses(ordered);
      setHarnessLoaded(true);
      if (refresh) setNotices({});
    } catch (err) {
      setHarnessError(cliErrorText(err, "读取 Harness 状态失败"));
    } finally {
      setHarnessLoading(false);
    }
  }, [deviceId]);

  useEffect(() => {
    if (tab === "harnesses" && !harnessLoaded && !harnessLoading) {
      void loadHarnesses(false);
    }
  }, [tab, harnessLoaded, harnessLoading, loadHarnesses]);

  useEffect(() => {
    if (tab !== "accounts") setAccountInSub(false);
  }, [tab]);

  const handleRefresh = () => {
    if (tab === "harnesses") {
      if (!harnessLoading && !anyBusy) void loadHarnesses(true);
    } else {
      setAccountRefreshKey((k) => k + 1);
    }
  };

  const handleInstall = async (engine: CliEngine) => {
    setConfirmInstall(null);
    if (anyBusy || harnessLoading) return;
    setInstalling(engine);
    setNotices((prev) => ({ ...prev, [engine]: undefined }));
    try {
      const installed = await installHarness(deviceId, engine);
      setHarnesses((prev) => prev.map((item) => item.engine === engine ? installed : item));
      setNotices((prev) => ({ ...prev, [engine]: { kind: "installed" } }));
    } catch (err) {
      setNotices((prev) => ({ ...prev, [engine]: { kind: "error", error: cliErrorText(err, "安装失败") } }));
    } finally {
      setInstalling(null);
    }
  };

  const handleUpgrade = async (engine: CliEngine) => {
    if (installing || upgrading[engine]) return;
    setUpgrading((prev) => ({ ...prev, [engine]: true }));
    setNotices((prev) => {
      const next = { ...prev };
      delete next[engine];
      return next;
    });
    try {
      const res = await upgradeHarness(deviceId, engine);
      if (res.version) {
        setHarnesses((prev) => prev.map((item) => item.engine === engine
          ? { ...item, version: res.version, updateAvailable: res.current ? false : undefined }
          : item));
      }
      const notice: HarnessNotice | undefined = !res.ok
        ? { kind: "error", error: res.error || "升级失败", output: res.output }
        : res.upgraded && res.version && res.previousVersion && res.version !== res.previousVersion
          ? { kind: "upgraded", previousVersion: res.previousVersion, version: res.version, output: res.output }
          : res.current ? undefined : { kind: "unchanged" };
      setNotices((prev) => ({ ...prev, [engine]: notice }));
    } catch (err) {
      setNotices((prev) => ({
        ...prev,
        [engine]: { kind: "error", error: cliErrorText(err, "升级失败") },
      }));
    } finally {
      setUpgrading((prev) => ({ ...prev, [engine]: false }));
    }
  };

  const unauthCount = useMemo(
    () => accounts.filter((a) => a.status === "unauth" || a.status === "conflict" || a.status === "missing").length,
    [accounts],
  );

  const upgradingWithRunning = useMemo(
    () => harnesses.some((h) => upgrading[h.engine] && h.running > 0),
    [harnesses, upgrading],
  );

  const handleAccountsChange = useCallback((next: CliAccountView[]) => {
    setAccounts(next);
    onAccountsChange?.(next);
  }, [onAccountsChange]);

  return (
    <div
      className="na-acc-backdrop"
      onClick={(e) => { if (e.target === e.currentTarget && !anyBusy) onClose(); }}
      onKeyDown={(e) => { if (e.key === "Escape" && !anyBusy && !confirmInstall) { e.stopPropagation(); onClose(); } }}
    >
      {confirmInstall && (
        <ConfirmDialog open tone="primary" title={`安装 ${HARNESS_META[confirmInstall].label}`}
          description={`在「${deviceName}」上安装 ${HARNESS_META[confirmInstall].label}？`}
          confirmLabel="确认安装" onClose={() => setConfirmInstall(null)} onConfirm={() => handleInstall(confirmInstall)} />
      )}
      <div className="na-acc-dialog na-dm-dialog" role="dialog" aria-modal="true" aria-label={`${deviceName} 管理`}>
        <header className="na-acc-head">
          <div className="na-acc-head-title">
            <span className="na-dm-icon" aria-hidden="true">
              <PlatformIcon size={16} />
            </span>
            <h2>{deviceName}</h2>
            {isCurrentDevice && <span className="na-acc-tag">本机</span>}
          </div>
          <div className="na-acc-head-actions">
            <button type="button" className="na-acc-btn is-icon" aria-label="关闭" disabled={anyBusy} onClick={onClose}>
              <X size={16} />
            </button>
          </div>
        </header>

        {!accountInSub && (
          <div className="na-dm-bar">
            <div className="na-dm-tabs" role="tablist">
              <button
                type="button"
                role="tab"
                aria-selected={tab === "harnesses"}
                className={`na-dm-tab${tab === "harnesses" ? " is-active" : ""}`}
                onClick={() => setTab("harnesses")}
              >
                Harness 管理
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={tab === "accounts"}
                className={`na-dm-tab${tab === "accounts" ? " is-active" : ""}`}
                onClick={() => setTab("accounts")}
              >
                <span>账号管理</span>
                {unauthCount > 0 && <span className="na-dm-badge">{unauthCount}</span>}
              </button>
            </div>
            <button
              type="button"
              className="na-acc-btn"
              disabled={tab === "harnesses" && (harnessLoading || anyBusy)}
              onClick={handleRefresh}
            >
              <RefreshCw size={13} className={tab === "harnesses" && harnessLoading ? "na-busy-icon" : undefined} />
              <span>刷新</span>
            </button>
          </div>
        )}

        <div className="na-acc-body">
          {tab === "harnesses" ? (
            <>
              {harnessError && <div className="na-acc-error" role="alert">{harnessError}</div>}
              {upgradingWithRunning && (
                <div className="na-dm-notice" role="status">
                  升级过程中不会中断正在运行的会话，新版本将在下次启动会话时生效。
                </div>
              )}
              {!harnessLoaded && harnessLoading && !harnessError && (
                <div className="na-acc-card-sub">
                  <LoaderCircle size={14} className="na-busy-icon" /> 正在检测版本…
                </div>
              )}
              {harnessLoaded && (
                <div className="na-dm-list">
                  {harnesses.map((item) => {
                    const meta = HARNESS_META[item.engine];
                    const isUpgrading = Boolean(upgrading[item.engine]);
                    const notice = notices[item.engine];
                    const logOpen = Boolean(expandedLogs[item.engine]);
                    return (
                      <div key={item.engine} className={`na-dm-row${!item.installed && !item.canInstall && item.engine !== "zcode" ? " is-muted" : ""}`}>
                        <div className="na-dm-row-top">
                          <div className="na-dm-row-info">
                            <HarnessMark agentId={item.engine} size="sm" />
                            <div className="na-dm-row-text">
                              <div className="na-dm-row-head">
                                <span className="na-dm-row-name">{meta.label}</span>
                                {item.running > 0 && (
                                  <span className="na-acc-tag" data-tone="ok">{item.running} 运行中</span>
                                )}
                              </div>
                              <div className="na-dm-row-ver">
                                {item.installed ? (item.version ? `v${item.version.replace(/^v/i, "")}` : "已安装") : "未安装"}
                              </div>
                            </div>
                          </div>
                          <div className="na-dm-row-action">
                            {installing === item.engine ? (
                              <button type="button" className="na-acc-btn" disabled>
                                <LoaderCircle size={13} className="na-busy-icon" />安装中…
                              </button>
                            ) : !item.installed && item.canInstall ? (
                              <button type="button" className="na-acc-btn" disabled={anyBusy || harnessLoading}
                                onClick={() => setConfirmInstall(item.engine)}>
                                <Download size={13} />{notice?.kind === "error" ? "重试" : "安装"}
                              </button>
                            ) : !item.installed && item.engine === "zcode" ? (
                              <a className="na-acc-btn" href="https://zcode.z.ai/cn/docs/install" target="_blank" rel="noopener noreferrer"
                                onClick={(e) => {
                                  if (!desktop?.openExternal) return;
                                  e.preventDefault();
                                  void desktop.openExternal(e.currentTarget.href);
                                }}>手动安装</a>
                            ) : !item.installed ? (
                              <span className="na-dm-state-text">{item.canInstall === undefined ? "请更新设备端" : "手动安装"}</span>
                            ) : notice?.kind === "installed" ? (
                              <span className="na-dm-state-ok"><Check size={13} />已安装</span>
                            ) : !item.canUpgrade ? (
                              <span className="na-dm-state-text">手动更新</span>
                            ) : isUpgrading ? (
                              <button type="button" className="na-acc-btn" disabled>
                                <LoaderCircle size={13} className="na-busy-icon" />
                                <span>升级中…</span>
                              </button>
                            ) : notice?.kind === "unchanged" ? (
                              <span className="na-dm-state-text">版本未变</span>
                            ) : notice?.kind === "upgraded" ? (
                              <span className="na-dm-state-ok">
                                <Check size={13} />
                                {notice.version ? `已升级至 v${notice.version.replace(/^v/i, "")}` : "已升级"}
                              </span>
                            ) : item.updateAvailable === false ? (
                              <span className="na-dm-state-ok"><Check size={13} />已是最新</span>
                            ) : (
                              <button
                                type="button"
                                className="na-acc-btn"
                                disabled={!!installing || harnessLoading}
                                onClick={() => void handleUpgrade(item.engine)}
                              >
                                <ArrowUpCircle size={13} />
                                <span>{notice?.kind === "error" ? "重试" : item.updateAvailable ? "升级" : "检查并升级"}</span>
                              </button>
                            )}
                          </div>
                        </div>

                        {notice?.kind === "error" && (
                          <div className="na-dm-row-err">
                            <div className="na-dm-row-err-head">
                              <span>{notice.error}</span>
                              {notice.output && (
                                <button
                                  type="button"
                                  className="na-dm-log-toggle"
                                  onClick={() => setExpandedLogs((prev) => ({ ...prev, [item.engine]: !prev[item.engine] }))}
                                >
                                  <span>{logOpen ? "收起日志" : "查看日志"}</span>
                                  {logOpen ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
                                </button>
                              )}
                            </div>
                            {logOpen && notice.output && <pre className="na-dm-log">{notice.output}</pre>}
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </>
          ) : (
            <AccountManagerDialog
              embedded
              deviceId={deviceId}
              deviceName={deviceName}
              isCurrentDevice={isCurrentDevice}
              initialAccounts={accounts}
              refreshKey={accountRefreshKey}
              onSubViewChange={setAccountInSub}
              onAccountsChange={handleAccountsChange}
              onClose={onClose}
            />
          )}
        </div>
      </div>
    </div>
  );
}
