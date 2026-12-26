import { useCallback, useEffect, useMemo, useState } from "react";
import { ArrowUpCircle, Check, ChevronDown, ChevronUp, Download, Globe, Laptop, LoaderCircle, Monitor, Package, RefreshCw, Smartphone, Terminal, X } from "lucide-react";
import type { CliAccountView, CliEngine, CliHarnessStatus } from "../../../shared/cli-agents";
import {
  isNexBotUpgradeActive,
  type DeviceNexBotInfo,
  type ManagedDevicePlatform,
  type NexBotInstallKind,
} from "../../../shared/device-telemetry";
import { userErrorText } from "../../lib/http-errors";
import { api, desktop } from "../api";
import { ConfirmDialog } from "../ui/Dialog";
import { cliErrorText, fetchHarnessStatus, installHarness, upgradeHarness } from "./api";
import { AccountManagerDialog } from "./AccountManagerDialog";
import { HarnessMark } from "./tokendance/HarnessMark";
import "./cli-accounts.css";

export type DeviceManageTab = "nexbot" | "harnesses" | "accounts";

export interface DeviceManageDialogProps {
  deviceId: string;
  deviceName: string;
  platform: ManagedDevicePlatform;
  osLabel?: string;
  online?: boolean;
  isCurrentDevice?: boolean;
  initialTab: DeviceManageTab;
  initialAccounts?: readonly CliAccountView[];
  nexbot?: DeviceNexBotInfo;
  onAccountsChange?(accounts: CliAccountView[]): void;
  onClose(): void;
}

const HARNESS_ORDER: readonly CliEngine[] = ["codex", "claude", "agy", "zcode", "pi"];

const HARNESS_META: Record<CliEngine, { label: string }> = {
  codex: { label: "Codex" },
  claude: { label: "Claude Code" },
  agy: { label: "Antigravity CLI" },
  pi: { label: "Pi" },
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

function installKindLabel(kind: NexBotInstallKind | undefined, platform: ManagedDevicePlatform): string {
  switch (kind) {
    case "windows-client":
      return "Windows 客户端";
    case "mac-app":
      return "macOS 客户端";
    case "linux-node":
      return "Linux 节点";
    case "core-host":
      return "Core 主机";
    default:
      if (platform === "windows") return "Windows 客户端";
      if (platform === "macos") return "macOS 客户端";
      if (platform === "linux") return "Linux 节点";
      return "NexBot";
  }
}

function runtimeModeLabel(info: DeviceNexBotInfo): string | null {
  if (info.installKind === "core-host" || info.runtimeMode === "core") return "Core 服务";
  if (info.serviceScope === "system") return "systemd (系统服务)";
  if (info.serviceScope === "user") return "systemd (用户服务)";
  if (info.runtimeMode === "daemon") {
    if (info.guiAttached === true) return "后台服务 · 界面已连接";
    if (info.guiAttached === false) return "仅后台服务运行";
    return "后台服务";
  }
  if (info.runtimeMode === "service") return "后台服务";
  if (info.runtimeMode === "app") return "客户端应用";
  return null;
}

function formatVersion(version: string | undefined): string {
  if (!version) return "未上报";
  return /^v/i.test(version) ? version : `v${version}`;
}

export function formatNexBotUpgradePhase(info: DeviceNexBotInfo | undefined): string | null {
  const up = info?.upgrade;
  if (!up) return null;
  switch (up.phase) {
    case "checking":
      return "检查中…";
    case "downloading":
      return typeof up.progress === "number" ? `下载中 ${Math.round(up.progress * 100)}%` : "下载中…";
    case "installing":
      return "安装中…";
    case "restarting":
      return "重启中…";
    default:
      return null;
  }
}

export function DeviceManageDialog({
  deviceId,
  deviceName,
  platform,
  osLabel,
  online = true,
  isCurrentDevice = false,
  initialTab,
  initialAccounts,
  nexbot: liveNexBot,
  onAccountsChange,
  onClose,
}: DeviceManageDialogProps) {
  const [tab, setTab] = useState<DeviceManageTab>(initialTab);
  const [nexbot, setNexBot] = useState<DeviceNexBotInfo | undefined>(liveNexBot);
  const [nexbotLoading, setNexBotLoading] = useState(false);
  const [nexbotError, setNexBotError] = useState("");
  const [confirmNexBotUpgrade, setConfirmNexBotUpgrade] = useState<{ deviceId: string; repairFor?: string }>();
  const repairFor = nexbot?.installKind === "windows-client" && nexbot.upgrade?.phase === "failed"
    && nexbot.upgrade.canRepairDefaultProfile ? nexbot.upgrade.requestId : undefined;
  const [nexbotStarting, setNexBotStarting] = useState(false);
  const [nexbotLogOpen, setNexBotLogOpen] = useState(false);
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

  useEffect(() => {
    if (liveNexBot) setNexBot(liveNexBot);
  }, [liveNexBot]);

  const nexbotUpgrading = nexbotStarting || isNexBotUpgradeActive(nexbot?.upgrade?.phase);
  const anyBusy = installing !== null || Object.values(upgrading).some(Boolean);
  const PlatformIcon = devicePlatformIcon(platform);

  const loadNexBot = useCallback(async (refresh: boolean) => {
    setNexBotLoading(true);
    setNexBotError("");
    try {
      const res = await api<{ nexbot: DeviceNexBotInfo }>("devices/nexbot/status", { deviceId, refresh });
      if (res?.nexbot) setNexBot(res.nexbot);
    } catch (err) {
      setNexBotError(userErrorText(err, "读取 NexBot 状态失败"));
    } finally {
      setNexBotLoading(false);
    }
  }, [deviceId]);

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
    if (tab === "nexbot" && !nexbot && !nexbotLoading) {
      void loadNexBot(false);
    }
  }, [tab, nexbot, nexbotLoading, loadNexBot]);

  useEffect(() => {
    if (tab !== "nexbot" || !isNexBotUpgradeActive(nexbot?.upgrade?.phase)) return;
    const timer = setInterval(() => {
      void api<{ nexbot: DeviceNexBotInfo }>("devices/nexbot/status", { deviceId, refresh: false })
        .then((res) => { if (res?.nexbot) setNexBot(res.nexbot); })
        .catch(() => {});
    }, 1500);
    return () => clearInterval(timer);
  }, [tab, deviceId, nexbot?.upgrade?.phase]);

  useEffect(() => {
    if (tab !== "accounts") setAccountInSub(false);
  }, [tab]);

  const handleRefresh = () => {
    if (tab === "nexbot") {
      if (!nexbotLoading && !nexbotStarting) void loadNexBot(true);
    } else if (tab === "harnesses") {
      if (!harnessLoading && !anyBusy) void loadHarnesses(true);
    } else {
      setAccountRefreshKey((k) => k + 1);
    }
  };

  const handleNexBotUpgrade = async () => {
    setConfirmNexBotUpgrade(undefined);
    if (nexbotUpgrading || nexbotLoading || confirmNexBotUpgrade?.deviceId !== deviceId) return;
    if (confirmNexBotUpgrade.repairFor !== repairFor) {
      setNexBotError("升级状态已变化，请刷新后重试");
      return;
    }
    setNexBotStarting(true);
    setNexBotError("");
    setNexBotLogOpen(false);
    try {
      const res = await api<{ ok: boolean; alreadyCurrent?: boolean; nexbot?: DeviceNexBotInfo }>(
        "devices/nexbot/upgrade",
        { deviceId, ...(repairFor ? { confirmDefaultProfileFor: repairFor } : {}) },
      );
      if (res?.nexbot) setNexBot(res.nexbot);
    } catch (err) {
      setNexBotError(userErrorText(err, "发起后台升级失败"));
    } finally {
      setNexBotStarting(false);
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
      onKeyDown={(e) => { if (e.key === "Escape" && !anyBusy && !confirmInstall && !confirmNexBotUpgrade) { e.stopPropagation(); onClose(); } }}
    >
      {confirmInstall && (
        <ConfirmDialog open tone="primary" title={`安装 ${HARNESS_META[confirmInstall].label}`}
          description={`在「${deviceName}」上安装 ${HARNESS_META[confirmInstall].label}？`}
          confirmLabel="确认安装" onClose={() => setConfirmInstall(null)} onConfirm={() => handleInstall(confirmInstall)} />
      )}
      {confirmNexBotUpgrade && (
        <ConfirmDialog
          open
          tone="primary"
          title={confirmNexBotUpgrade.repairFor ? "修复安装登记并升级" : "后台升级 NexBot"}
          description={
            confirmNexBotUpgrade.repairFor
              ? `「${deviceName}」上的 NexBot 是否一直只用默认数据目录？如用过 --profile 指定其他目录或不确定，请取消。`
              : nexbot?.version && nexbot?.latestVersion
              ? `在「${deviceName}」后台将 NexBot 从 ${formatVersion(nexbot.version)} 升级至 ${formatVersion(nexbot.latestVersion)}？升级后服务将自动重启，运行中的 Agent 终端不受影响。`
              : `在「${deviceName}」后台升级 NexBot？升级后服务将自动重启，运行中的 Agent 终端不受影响。`
          }
          confirmLabel={confirmNexBotUpgrade.repairFor ? "仅用默认目录，修复并升级" : "确认升级"}
          onClose={() => setConfirmNexBotUpgrade(undefined)}
          onConfirm={handleNexBotUpgrade}
        />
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
                aria-selected={tab === "nexbot"}
                className={`na-dm-tab${tab === "nexbot" ? " is-active" : ""}`}
                onClick={() => setTab("nexbot")}
              >
                <span>NexBot</span>
                {nexbot?.updateAvailable && !nexbotUpgrading && <i className="na-dm-dot" aria-hidden="true" />}
              </button>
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
              disabled={(tab === "harnesses" && (harnessLoading || anyBusy)) || (tab === "nexbot" && (nexbotLoading || nexbotStarting))}
              onClick={handleRefresh}
            >
              <RefreshCw
                size={13}
                className={(tab === "harnesses" && harnessLoading) || (tab === "nexbot" && nexbotLoading) ? "na-busy-icon" : undefined}
              />
              <span>刷新</span>
            </button>
          </div>
        )}

        <div className="na-acc-body">
          {tab === "nexbot" ? (
            <>
              {nexbotError && <div className="na-acc-error" role="alert">{nexbotError}</div>}
              {!nexbot && nexbotLoading && !nexbotError ? (
                <div className="na-acc-card-sub">
                  <LoaderCircle size={14} className="na-busy-icon" /> 正在读取 NexBot 信息…
                </div>
              ) : nexbot ? (() => {
                const up = nexbot.upgrade;
                const phaseText = formatNexBotUpgradePhase(nexbot);
                const modeLabel = runtimeModeLabel(nexbot);
                const pct = up?.phase === "downloading" && typeof up.progress === "number"
                  ? Math.round(Math.max(0, Math.min(1, up.progress)) * 100)
                  : undefined;
                return (
                  <div className="na-dm-list">
                    <div className="na-dm-row">
                      <div className="na-dm-row-top">
                        <div className="na-dm-row-info">
                          <span className="na-dm-icon" aria-hidden="true">
                            <Package size={15} />
                          </span>
                          <div className="na-dm-row-text">
                            <div className="na-dm-row-head">
                              <span className="na-dm-row-name">NexBot</span>
                              <span className="na-acc-tag">{installKindLabel(nexbot.installKind, platform)}</span>
                            </div>
                            <div className="na-dm-row-ver">
                              {formatVersion(nexbot.version)}
                              {nexbot.updateAvailable && nexbot.latestVersion ? ` → ${formatVersion(nexbot.latestVersion)}` : ""}
                            </div>
                          </div>
                        </div>
                        <div className="na-dm-row-action">
                          {nexbotUpgrading ? (
                            <button type="button" className="na-acc-btn" disabled>
                              <LoaderCircle size={13} className="na-busy-icon" />
                              <span>{phaseText ?? "升级中…"}</span>
                            </button>
                          ) : up?.phase === "succeeded" ? (
                            <span className="na-dm-state-ok">
                              <Check size={13} />
                              {up.targetVersion ? `已升级至 ${formatVersion(up.targetVersion)}` : "已升级"}
                            </span>
                          ) : nexbot.updateAvailable === false && nexbot.version ? (
                            <span className="na-dm-state-ok"><Check size={13} />已是最新</span>
                          ) : !nexbot.canRemoteUpgrade ? (
                            <span className="na-dm-state-text">{nexbot.cannotUpgradeReason ?? (online ? "手动更新" : "设备离线")}</span>
                          ) : (
                            <button
                              type="button"
                              className="na-acc-btn is-primary"
                              disabled={nexbotLoading}
                              onClick={() => setConfirmNexBotUpgrade({ deviceId, repairFor })}
                            >
                              <ArrowUpCircle size={13} />
                              <span>{repairFor ? "修复并升级" : up?.phase === "failed" ? "重试升级" : nexbot.updateAvailable ? "后台升级" : "检查并升级"}</span>
                            </button>
                          )}
                        </div>
                      </div>

                      {pct !== undefined && (
                        <div className="na-dm-progress">
                          <div className="na-dm-progress-fill" style={{ width: `${pct}%` }} />
                        </div>
                      )}

                      {up?.phase === "failed" && up.error && (
                        <div className="na-dm-row-err">
                          <div className="na-dm-row-err-head">
                            <span>{up.error}</span>
                            {up.output && (
                              <button
                                type="button"
                                className="na-dm-log-toggle"
                                onClick={() => setNexBotLogOpen((v) => !v)}
                              >
                                <span>{nexbotLogOpen ? "收起日志" : "查看日志"}</span>
                                {nexbotLogOpen ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
                              </button>
                            )}
                          </div>
                          {nexbotLogOpen && up.output && <pre className="na-dm-log">{up.output}</pre>}
                        </div>
                      )}
                    </div>

                    <dl className="na-dm-facts">
                      <div>
                        <dt>当前版本</dt>
                        <dd className="is-mono">{formatVersion(nexbot.version)}</dd>
                      </div>
                      <div>
                        <dt>最新版本</dt>
                        <dd className="is-mono">
                          {nexbot.latestVersion
                            ? (nexbot.updateAvailable === false ? `${formatVersion(nexbot.latestVersion)}（已是最新）` : formatVersion(nexbot.latestVersion))
                            : "—"}
                        </dd>
                      </div>
                      <div>
                        <dt>安装类型</dt>
                        <dd>{installKindLabel(nexbot.installKind, platform)}</dd>
                      </div>
                      {modeLabel && (
                        <div>
                          <dt>运行方式</dt>
                          <dd>{modeLabel}</dd>
                        </div>
                      )}
                      {osLabel && (
                        <div>
                          <dt>系统环境</dt>
                          <dd>{osLabel}</dd>
                        </div>
                      )}
                      {nexbot.serviceUnit && (
                        <div>
                          <dt>服务单元</dt>
                          <dd className="is-mono">{nexbot.serviceUnit}</dd>
                        </div>
                      )}
                    </dl>

                    {nexbot.updateAvailable && nexbot.releaseNotes && (
                      <div className="na-dm-notes">
                        <div className="na-dm-notes-head">更新内容</div>
                        <p>{nexbot.releaseNotes}</p>
                      </div>
                    )}
                  </div>
                );
              })() : null}
            </>
          ) : tab === "harnesses" ? (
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
