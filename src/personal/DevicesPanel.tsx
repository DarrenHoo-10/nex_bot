import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { ArrowUpCircle, Bell, Globe, KeyRound, Laptop, LoaderCircle, Monitor, Package, Pencil, SlidersHorizontal, Smartphone, Terminal, Trash2 } from "lucide-react";
import type { CliAccountView } from "../../shared/cli-agents";
import { inferClientPlatform, isNexBotUpgradeActive, type ManagedDevicePlatform, type ManagedDeviceView } from "../../shared/device-telemetry";
import { userErrorText } from "../lib/http-errors";
import { useAccount } from "./auth";
import { api, desktop, str, type LocalDeviceState, type State } from "./api";
import { isVisibleDevice, notifyDevicesChanged } from "./managed-devices";
import {
  anyAndroidRuleEnabled,
  formatMinutesHHMM,
  isAndroidCliNotifyEnabled,
  parseMinutesHHMM,
  setAndroidNotificationRules,
  setAndroidNotificationsEnabled,
  supportsUnifiedAndroidNotifications,
  type AndroidNotificationCompletion,
  type AndroidNotificationRules,
  type AndroidNotificationState,
} from "./cli-agents/notifications";
import { SegmentedControl } from "./ui/motion";
import { fetchAccounts } from "./cli-agents/api";
import { DeviceManageDialog, formatNexBotUpgradePhase, type DeviceManageTab } from "./cli-agents/DeviceManageDialog";

interface DeviceSession {
  session_id: string;
  name: string;
  created_at?: number;
  last_seen_at?: number;
  expires_at: number;
  revoked_at: number | null;
}

interface ClientsResponse {
  sessions: DeviceSession[];
  currentSessionId?: string;
  devices?: ManagedDeviceView[];
}

function platformIcon(platform: ManagedDevicePlatform) {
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

function platformTag(platform: ManagedDevicePlatform): string {
  switch (platform) {
    case "linux":
      return "Linux";
    case "windows":
      return "Windows";
    case "macos":
      return "macOS";
    case "mobile":
      return "移动端";
    case "web":
      return "网页";
    default:
      return "设备";
  }
}

function trimDecimal(value: number): string {
  const rounded = value >= 100 ? Math.round(value) : Math.round(value * 10) / 10;
  return Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(1);
}

export function formatBytesCompact(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0G";
  const gib = 1024 ** 3;
  const tib = 1024 ** 4;
  if (bytes >= tib) return `${trimDecimal(bytes / tib)}T`;
  if (bytes >= gib) return `${trimDecimal(bytes / gib)}G`;
  return `${Math.max(1, Math.round(bytes / (1024 ** 2)))}M`;
}

export function formatMemPair(usedBytes: number, totalBytes: number): string {
  const gib = 1024 ** 3;
  const tib = 1024 ** 4;
  if (totalBytes >= tib) {
    return `${trimDecimal(usedBytes / tib)}/${trimDecimal(totalBytes / tib)}T`;
  }
  if (totalBytes >= gib) {
    return `${trimDecimal(usedBytes / gib)}/${trimDecimal(totalBytes / gib)}G`;
  }
  return `${Math.round(usedBytes / (1024 ** 2))}/${Math.max(1, Math.round(totalBytes / (1024 ** 2)))}M`;
}

export function formatUptime(sec: number): string {
  const safe = Math.max(0, Math.floor(sec));
  const days = Math.floor(safe / 86_400);
  const hours = Math.floor((safe % 86_400) / 3600);
  const mins = Math.floor((safe % 3600) / 60);
  if (days > 0) return hours > 0 ? `已运行 ${days}天 ${hours}小时` : `已运行 ${days}天`;
  if (hours > 0) return `已运行 ${hours}小时 ${mins}分`;
  return `已运行 ${Math.max(1, mins)}分钟`;
}

function loadTone(pct: number): "ok" | "warn" | "danger" {
  if (pct >= 88) return "danger";
  if (pct >= 72) return "warn";
  return "ok";
}

function hardwareSubtitle(device: ManagedDeviceView): string {
  const parts: string[] = [];
  if (device.hostname && device.name !== device.hostname) parts.push(device.hostname);
  const os = device.osLabel || platformTag(device.platform);
  if (os) parts.push(os);
  if (device.telemetry?.cpuModel) parts.push(device.telemetry.cpuModel);
  if (device.telemetry?.cpuCores) parts.push(`${device.telemetry.cpuCores} 核`);
  if (device.telemetry) parts.push(formatUptime(device.telemetry.uptimeSec));
  return parts.join(" · ");
}

function synthesizeDevicesFromSessions(
  sessions: readonly DeviceSession[],
  currentSessionId: string | undefined,
  clock: number,
): ManagedDeviceView[] {
  return sessions
    .filter((s) => !s.revoked_at && s.expires_at > clock)
    .map((s) => {
      const platform = inferClientPlatform(s.name || "");
      const isComputer = platform === "linux" || platform === "windows" || platform === "macos";
      const online = typeof s.last_seen_at === "number" && clock - s.last_seen_at < 90_000;
      const item: ManagedDeviceView = {
        id: `session:${s.session_id}`,
        kind: isComputer ? "computer" : "client",
        sessionId: s.session_id,
        name: s.name || "未命名设备",
        platform,
        osLabel: isComputer ? platformTag(platform) : undefined,
        online,
        isCurrent: s.session_id === currentSessionId,
        lastSeenAt: s.last_seen_at,
        activeSessions: 0,
        engines: [],
      };
      return {
        item,
        createdAt: typeof s.created_at === "number" ? s.created_at : Number.MAX_SAFE_INTEGER,
      };
    })
    .sort((a, b) =>
      Number(b.item.kind === "computer") - Number(a.item.kind === "computer")
      || Number(b.item.online) - Number(a.item.online)
      || Number(b.item.isCurrent) - Number(a.item.isCurrent)
      || a.createdAt - b.createdAt
      || a.item.id.localeCompare(b.item.id),
    )
    .map((entry) => entry.item);
}

/**
 * Keeps only online devices and preserves the order of already-visible devices across polls,
 * so cards never jump positions while online (and disappear immediately when offline).
 */
export function stabilizeOnlineDevices(
  incoming: readonly ManagedDeviceView[],
  previousIds: readonly string[],
  localDeviceId?: string,
): ManagedDeviceView[] {
  const visible = incoming.filter(isVisibleDevice);
  const byId = new Map<string, ManagedDeviceView>();
  for (const device of visible) {
    if (!byId.has(device.id)) byId.set(device.id, device);
  }

  const ordered: ManagedDeviceView[] = [];
  const seen = new Set<string>();
  for (const deviceId of previousIds) {
    const existing = byId.get(deviceId);
    if (existing) {
      ordered.push(existing);
      seen.add(deviceId);
    }
  }

  const isEffectiveCurrent = (device: ManagedDeviceView) =>
    device.isCurrent || (Boolean(localDeviceId) && device.deviceId === localDeviceId);

  const newcomers = visible
    .filter((device) => !seen.has(device.id))
    .map((device, index) => ({ device, index }))
    .sort((a, b) =>
      Number(b.device.kind === "computer") - Number(a.device.kind === "computer")
      || Number(b.device.online) - Number(a.device.online)
      || Number(isEffectiveCurrent(b.device)) - Number(isEffectiveCurrent(a.device))
      || a.index - b.index,
    )
    .map((entry) => entry.device);

  ordered.push(...newcomers);
  return ordered.sort((a, b) => Number(b.online) - Number(a.online));
}

function CpuSparkline({ values, tone }: { values: readonly number[]; tone: "ok" | "warn" | "danger" }) {
  if (values.length < 2) return null;
  const width = 84;
  const height = 18;
  const pad = 2;
  const step = (width - pad * 2) / (values.length - 1);
  const pts = values.map((v, i) => {
    const x = pad + i * step;
    const clamped = Math.max(0, Math.min(100, v));
    const y = height - pad - (clamped / 100) * (height - pad * 2);
    return [x, y] as const;
  });
  const line = pts.map(([x, y], i) => `${i === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`).join(" ");
  const last = pts[pts.length - 1];
  const first = pts[0];
  const area = `${line} L${last[0].toFixed(1)},${height} L${first[0].toFixed(1)},${height} Z`;
  return (
    <svg
      className="nb-dev-sparkline"
      data-tone={tone}
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      aria-hidden="true"
    >
      <path className="nb-dev-spark-area" d={area} />
      <path className="nb-dev-spark-line" d={line} />
      <circle className="nb-dev-spark-dot" cx={last[0].toFixed(1)} cy={last[1].toFixed(1)} r="2.2" />
    </svg>
  );
}

function ConfirmBody({
  title,
  detail,
  confirmLabel = "确认删除",
  onClose,
  onConfirm,
}: {
  title: string;
  detail: string;
  confirmLabel?: string;
  onClose: () => void;
  onConfirm: () => Promise<unknown>;
}) {
  return (
    <>
      <h2>{title}</h2>
      <p>{detail}</p>
      <div className="actions">
        <button className="danger" onClick={() => void onConfirm()}>{confirmLabel}</button>
        <button autoFocus onClick={onClose}>取消</button>
      </div>
    </>
  );
}

const COMPLETION_OPTIONS: ReadonlyArray<{ value: AndroidNotificationCompletion; label: string }> = [
  { value: "always", label: "每次" },
  { value: "long", label: "超过 5 分钟" },
  { value: "off", label: "不提醒" },
];

export function Devices({
  state,
  run,
  setDialog,
  closeDialog,
  active = true,
}: {
  state: State;
  run: (fn: () => Promise<unknown>) => Promise<void>;
  setDialog: (node: ReactNode) => void;
  closeDialog: () => void;
  active?: boolean;
}) {
  const { status } = useAccount();
  const [local, setLocal] = useState<LocalDeviceState>();
  const [mainAlerts, setMainAlerts] = useState(isAndroidCliNotifyEnabled);
  const [permission, setPermission] = useState<boolean>();
  const [unifiedAlerts, setUnifiedAlerts] = useState(false);
  const [notifyRules, setNotifyRules] = useState<AndroidNotificationRules>();
  const [notifyBusy, setNotifyBusy] = useState(false);
  const [notifyError, setNotifyError] = useState("");
  const notifySeqRef = useRef(0);
  const [phone, setPhone] = useState<{ status: string; count: number; review: boolean }>();
  const [devices, setDevices] = useState<ManagedDeviceView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState("");
  const [pendingId, setPendingId] = useState<string>();
  const [reconciling, setReconciling] = useState(false);
  const [accountsByDevice, setAccountsByDevice] = useState<Record<string, CliAccountView[]>>({});
  const [managing, setManaging] = useState<{ deviceId: string; tab: DeviceManageTab } | null>(null);
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [renameSaving, setRenameSaving] = useState(false);

  const applyNotificationState = useCallback((latest: AndroidNotificationState, seq: number) => {
    if (seq < notifySeqRef.current) return;
    setUnifiedAlerts(supportsUnifiedAndroidNotifications(latest));
    setMainAlerts(latest.enabled);
    setPermission(latest.permission);
    if (latest.rules) setNotifyRules(latest.rules);
  }, []);

  const updateNotificationRules = useCallback(async (next: AndroidNotificationRules) => {
    if (notifyBusy) return;
    const seq = ++notifySeqRef.current;
    setNotifyBusy(true);
    setNotifyError("");
    setNotifyRules(next);
    try {
      const latest = await setAndroidNotificationRules(next);
      if (latest) {
        applyNotificationState(latest, seq);
      } else {
        const refreshed = await desktop?.notificationState?.().catch(() => undefined);
        if (refreshed) applyNotificationState(refreshed, seq);
      }
    } catch (e) {
      setNotifyError(userErrorText(e, "通知设置更新失败，请重试"));
      const refreshed = await desktop?.notificationState?.().catch(() => undefined);
      if (refreshed) applyNotificationState(refreshed, seq);
    } finally {
      setNotifyBusy(false);
    }
  }, [applyNotificationState, notifyBusy]);

  const refreshNotificationState = useCallback(async () => {
    if (desktop?.platform !== "android" || !desktop.notificationState) return;
    const seq = notifySeqRef.current;
    try {
      const latest = await desktop.notificationState();
      if (latest) applyNotificationState(latest, seq);
    } catch {
      if (seq >= notifySeqRef.current) setUnifiedAlerts(false);
    }
  }, [applyNotificationState]);

  const fetchDevices = useCallback(async () => {
    const notifySeq = notifySeqRef.current;
    const results = await Promise.allSettled([
      api<ClientsResponse>("clients"),
      desktop?.deviceState?.() ?? Promise.resolve(undefined),
      desktop?.phoneState?.() ?? Promise.resolve(undefined),
      desktop?.notificationState?.() ?? Promise.resolve(undefined),
    ]);
    const [clients, device, phoneState, notifications] = results;
    if (notifications.status === "fulfilled" && notifications.value) {
      applyNotificationState(notifications.value, notifySeq);
    } else if (notifications.status === "rejected" && notifySeq >= notifySeqRef.current) {
      setUnifiedAlerts(false);
    }
    if (phoneState.status === "fulfilled") setPhone(phoneState.value);
    const nowMs = Date.now();
    const localState = device.status === "fulfilled" ? device.value : undefined;
    setLoaded(true);
    if (device.status === "fulfilled") {
      setLocal(localState);
    }
    if (clients.status === "fulfilled") {
      const payload = clients.value;
      const currentSessionId = payload.currentSessionId ?? status?.sessionId;
      const list = Array.isArray(payload.devices)
        ? payload.devices
        : synthesizeDevicesFromSessions(payload.sessions ?? [], currentSessionId, nowMs);
      setDevices((prev) => stabilizeOnlineDevices(list, prev.map((d) => d.id), localState?.deviceId));
      setError("");
    } else {
      setError("设备列表加载失败");
    }
  }, [applyNotificationState, status?.sessionId]);

  useEffect(() => {
    if (!active) return;
    let alive = true;
    const load = () => {
      void fetchDevices().catch(() => {
        if (alive) setError("设备列表加载失败");
      });
    };
    void refreshNotificationState();
    load();
    const timer = setInterval(load, 2000);
    const onResume = () => {
      if (!alive) return;
      void refreshNotificationState();
    };
    const onVisibility = () => {
      if (document.visibilityState === "visible") onResume();
    };
    window.addEventListener("focus", onResume);
    window.addEventListener("pageshow", onResume);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      alive = false;
      clearInterval(timer);
      window.removeEventListener("focus", onResume);
      window.removeEventListener("pageshow", onResume);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [active, fetchDevices, refreshNotificationState]);

  const effectiveDevices = devices
    .filter(isVisibleDevice)
    .map((device) => {
      const isCurrent = device.isCurrent || (Boolean(local?.deviceId) && device.deviceId === local?.deviceId);
      const isHost = Boolean(device.isHost) || (Boolean(state.hostDeviceId) && device.deviceId === state.hostDeviceId);
      return { ...device, isCurrent, isHost };
    });

  const computers = effectiveDevices.filter((d) => d.kind === "computer");
  const clients = effectiveDevices.filter((d) => d.kind === "client");
  const onlineCount = effectiveDevices.filter((d) => d.online).length;
  const sleepingCount = effectiveDevices.filter((d) => !d.online && d.wakeable).length;
  const activeAgentCount = computers.reduce((sum, d) => sum + d.activeSessions, 0);
  const computerDeviceIds = computers.map((d) => d.deviceId).filter((id): id is string => Boolean(id)).join(",");

  useEffect(() => {
    if (!active || !computerDeviceIds) return;
    let alive = true;
    const ids = computerDeviceIds.split(",");
    void Promise.allSettled(ids.map(async (did) => [did, await fetchAccounts(did)] as const)).then((results) => {
      if (!alive) return;
      setAccountsByDevice((prev) => {
        const next = { ...prev };
        for (const res of results) {
          if (res.status === "fulfilled") next[res.value[0]] = res.value[1];
        }
        return next;
      });
    });
    return () => { alive = false; };
  }, [active, computerDeviceIds]);

  const startRename = (device: ManagedDeviceView) => {
    setError("");
    setRenamingId(device.id);
    setRenameDraft(device.name);
  };

  const cancelRename = () => {
    if (renameSaving) return;
    setRenamingId(null);
    setRenameDraft("");
  };

  const submitRename = async (device: ManagedDeviceView) => {
    if (renameSaving) return;
    const trimmed = renameDraft.trim();
    if (!device.deviceId && !trimmed) {
      cancelRename();
      return;
    }
    setRenameSaving(true);
    setError("");
    try {
      const res = await api<{ ok: true; name: string }>("devices/rename", {
        ...(device.deviceId ? { deviceId: device.deviceId } : {}),
        ...(device.sessionId ? { sessionId: device.sessionId } : {}),
        name: trimmed,
      });
      setDevices((prev) => prev.map((d) => (d.id === device.id ? { ...d, name: res.name } : d)));
      notifyDevicesChanged();
      setRenamingId(null);
      setRenameDraft("");
      await fetchDevices();
    } catch (e) {
      setError(userErrorText(e, "重命名失败"));
    } finally {
      setRenameSaving(false);
    }
  };

  const wakeDevice = async (device: ManagedDeviceView) => {
    if (!device.deviceId) return;
    setPendingId(device.id);
    setError("");
    try {
      const res = await api<{ ok?: boolean; detail?: string; online?: boolean }>("external-bots/wake", {
        deviceId: device.deviceId,
        waitOnlineMs: 60_000,
      });
      await fetchDevices();
      if (res && res.ok === false && !res.online) setError(res.detail || "唤醒失败");
      else notifyDevicesChanged();
    } catch (e) {
      await fetchDevices().catch(() => {});
      setError(userErrorText(e, "唤醒失败"));
    } finally {
      setPendingId(undefined);
    }
  };

  const sleepDevice = async (device: ManagedDeviceView) => {
    if (!device.deviceId) return;
    setPendingId(device.id);
    setError("");
    try {
      await api("external-bots/sleep", { deviceId: device.deviceId });
      notifyDevicesChanged();
      await fetchDevices();
    } catch (e) {
      setError(userErrorText(e, "休眠失败"));
    } finally {
      setPendingId(undefined);
    }
  };

  const deleteDevice = async (device: ManagedDeviceView) => {
    setPendingId(device.id);
    setError("");
    try {
      await api("devices/delete", {
        ...(device.deviceId ? { deviceId: device.deviceId } : {}),
        ...(device.sessionId ? { sessionId: device.sessionId } : {}),
      }).catch(async (err: unknown) => {
        const statusCode = (err as { status?: number })?.status;
        if (statusCode === 404 && device.sessionId) {
          await api("clients/revoke", { sessionId: device.sessionId });
          return;
        }
        throw err;
      });
      notifyDevicesChanged();
      await fetchDevices();
    } catch (e) {
      setError(userErrorText(e, "删除设备失败"));
    } finally {
      setPendingId(undefined);
    }
  };

  const promptDelete = (device: ManagedDeviceView) => {
    const title = device.kind === "computer" ? (device.online ? "断开并删除设备？" : "删除设备？") : "删除设备？";
    const detail = device.kind === "computer"
      ? (device.online
        ? `「${device.name}」当前在线，删除后将断开连接并撤销其登录与设备凭据。`
        : `「${device.name}」正在休眠，删除后将撤销其设备凭据，需要重新配对。`)
      : `删除后「${device.name}」需要重新登录。`;
    setDialog(
      <ConfirmBody
        title={title}
        detail={detail}
        onClose={closeDialog}
        onConfirm={async () => {
          closeDialog();
          await deleteDevice(device);
        }}
      />,
    );
  };

  const reconcileLocal = async (callId: string, version: number) => {
    if (!desktop?.reconcileDevice) return;
    setReconciling(true);
    setError("");
    try {
      setLocal(await desktop.reconcileDevice(callId, version));
    } catch (e) {
      setError(userErrorText(e, "核实失败").replace(/^Error invoking remote method '[^']+': Error: /, ""));
    } finally {
      setReconciling(false);
    }
  };

  return (
    <div className="content-page ds-settings-page nb-devices-page">
      <div className="preferences-panel-heading nb-devices-header">
        <div className="nb-devices-heading-text">
          <h2>设备</h2>
        </div>
      </div>

      {desktop?.platform === "android" && notifyRules && desktop.setNotificationRules ? (
        <div className="nb-dev-notify-card">
          <div className="nb-dev-notify-header">
            <Bell size={18} aria-hidden="true" />
            <strong>通知</strong>
          </div>
          {anyAndroidRuleEnabled(notifyRules) && permission === false && (
            <div className="nb-dev-notify-banner" role="status">
              <span>系统通知已关闭，请在系统设置中开启</span>
              {desktop.openNotificationSettings && (
                <button
                  type="button"
                  disabled={notifyBusy}
                  onClick={async () => {
                    setNotifyError("");
                    try {
                      await desktop!.openNotificationSettings!();
                    } catch (e) {
                      setNotifyError(userErrorText(e, "无法打开系统通知设置"));
                    }
                  }}
                >
                  前往设置
                </button>
              )}
            </div>
          )}
          {notifyError && <small role="alert" className="nb-dev-notify-error">{notifyError}</small>}
          <div className="nb-dev-notify-row">
            <div>
              <strong>等你处理</strong>
              <small>批准、提问、出错</small>
            </div>
            <button
              type="button"
              role="switch"
              aria-label="等你处理"
              aria-checked={notifyRules.attention}
              disabled={notifyBusy}
              onClick={() => void updateNotificationRules({ ...notifyRules, attention: !notifyRules.attention })}
            >
              {notifyRules.attention ? "关闭" : "开启"}
            </button>
          </div>
          <div className="nb-dev-notify-row nb-dev-notify-row-stack">
            <strong>任务完成</strong>
            <SegmentedControl<AndroidNotificationCompletion>
              className="field-seg"
              label="任务完成"
              options={COMPLETION_OPTIONS}
              value={notifyRules.completion}
              disabled={notifyBusy}
              onChange={(completion) => void updateNotificationRules({ ...notifyRules, completion })}
            />
          </div>
          <div className="nb-dev-notify-row">
            <div>
              <strong>Bot 回复</strong>
            </div>
            <button
              type="button"
              role="switch"
              aria-label="Bot 回复"
              aria-checked={notifyRules.replies}
              disabled={notifyBusy}
              onClick={() => void updateNotificationRules({ ...notifyRules, replies: !notifyRules.replies })}
            >
              {notifyRules.replies ? "关闭" : "开启"}
            </button>
          </div>
          <div className="nb-dev-notify-row">
            <div>
              <strong>安静时段</strong>
              <small>完成不提醒，等你处理不响铃</small>
            </div>
            <button
              type="button"
              role="switch"
              aria-label="安静时段"
              aria-checked={notifyRules.quiet}
              disabled={notifyBusy}
              onClick={() => void updateNotificationRules({ ...notifyRules, quiet: !notifyRules.quiet })}
            >
              {notifyRules.quiet ? "关闭" : "开启"}
            </button>
          </div>
          {notifyRules.quiet && (
            <div className="nb-dev-notify-quiet-range">
              <input
                type="time"
                aria-label="开始"
                disabled={notifyBusy}
                value={formatMinutesHHMM(notifyRules.quietStart)}
                onChange={(event) => void updateNotificationRules({
                  ...notifyRules,
                  quietStart: parseMinutesHHMM(event.target.value, notifyRules.quietStart),
                })}
              />
              <span>到</span>
              <input
                type="time"
                aria-label="结束"
                disabled={notifyBusy}
                value={formatMinutesHHMM(notifyRules.quietEnd)}
                onChange={(event) => void updateNotificationRules({
                  ...notifyRules,
                  quietEnd: parseMinutesHHMM(event.target.value, notifyRules.quietEnd),
                })}
              />
            </div>
          )}
        </div>
      ) : desktop?.platform === "android" && desktop.setCliNotifyPreference && (
        <div className="nb-dev-phone-access">
          <Bell size={18} aria-hidden="true" />
          <div>
            <strong>{unifiedAlerts ? "消息通知" : "主会话通知"}</strong>
            {unifiedAlerts && <small>Bot 与 Agent 主会话，结束后通知</small>}
            <small role="status">
              {!mainAlerts
                ? "已关闭"
                : permission === false
                  ? (unifiedAlerts ? "系统通知已关闭，请在系统设置中开启" : "系统通知已关闭")
                  : "已开启"}
            </small>
            {notifyError && <small role="alert" className="nb-dev-notify-error">{notifyError}</small>}
          </div>
          <div className="nb-dev-phone-actions">
            {unifiedAlerts && mainAlerts && permission === false && desktop.openNotificationSettings && (
              <button
                type="button"
                disabled={notifyBusy}
                onClick={async () => {
                  setNotifyError("");
                  try {
                    await desktop!.openNotificationSettings!();
                  } catch (e) {
                    setNotifyError(userErrorText(e, "无法打开系统通知设置"));
                  }
                }}
              >
                前往设置
              </button>
            )}
            <button
              type="button"
              role="switch"
              aria-label={unifiedAlerts ? "消息通知" : "主会话通知"}
              aria-checked={mainAlerts}
              disabled={notifyBusy}
              onClick={async () => {
                if (notifyBusy) return;
                const next = !mainAlerts;
                const seq = ++notifySeqRef.current;
                setNotifyBusy(true);
                setNotifyError("");
                try {
                  await setAndroidNotificationsEnabled(next);
                  const latest = await desktop?.notificationState?.().catch(() => undefined);
                  if (latest) {
                    applyNotificationState(latest, seq);
                  } else if (seq >= notifySeqRef.current) {
                    setMainAlerts(next);
                  }
                } catch (e) {
                  setNotifyError(userErrorText(e, "通知设置更新失败，请重试"));
                  const latest = await desktop?.notificationState?.().catch(() => undefined);
                  if (latest) applyNotificationState(latest, seq);
                } finally {
                  setNotifyBusy(false);
                }
              }}
            >
              {mainAlerts ? "关闭" : "开启"}
            </button>
          </div>
        </div>
      )}
      {desktop?.platform === "android" && desktop.phoneSettings && (
        <div className="nb-dev-phone-access">
          <Smartphone size={18} aria-hidden="true" />
          <div>
            <strong>手机控制</strong>
            <small role="status">{phone?.status ?? "读取中…"}</small>
          </div>
          <button type="button" onClick={() => void run(() => desktop!.phoneSettings!())}>
            {phone?.review ? "核对结果" : phone?.count ? "管理授权" : "选择应用"}
          </button>
        </div>
      )}

      {loaded && !error && (onlineCount > 0 || sleepingCount > 0) && (
        <div className="nb-devices-summary">
          {onlineCount > 0 && (
            <span className="nb-devices-summary-online">
              <i className="nb-dev-dot" data-state="online" aria-hidden="true" />
              {onlineCount} 台在线
            </span>
          )}
          {sleepingCount > 0 && (
            <>
              {onlineCount > 0 && <span aria-hidden="true">·</span>}
              <span>{sleepingCount} 台休眠</span>
            </>
          )}
          {activeAgentCount > 0 && (
            <>
              <span aria-hidden="true">·</span>
              <span>运行中 Agent {activeAgentCount}</span>
            </>
          )}
        </div>
      )}

      {!loaded && <p className="preferences-description" role="status">正在加载…</p>}
      {loaded && !error && onlineCount === 0 && sleepingCount === 0 && <p className="preferences-description">暂无在线设备</p>}
      {error && <p role="alert" className="model-error nb-devices-error">{error}</p>}

      {computers.length > 0 && (
        <div className="nb-dev-grid">
          {computers.map((device) => {
            const Icon = platformIcon(device.platform);
            const canDelete = !device.isCurrent && !device.isHost;
            const busy = pendingId === device.id;
            const subtitle = hardwareSubtitle(device);

            const t = device.online ? device.telemetry : undefined;
            const cpuPct = t ? t.cpuPercent : 0;
            const memPct = t ? Math.round((t.memUsedBytes / t.memTotalBytes) * 100) : 0;
            const hasDisk = Boolean(t?.diskTotalBytes && t.diskTotalBytes > 0 && t.diskUsedBytes !== undefined);
            const diskPct = hasDisk && t?.diskTotalBytes && t.diskUsedBytes !== undefined
              ? Math.round((t.diskUsedBytes / t.diskTotalBytes) * 100)
              : 0;
            const diskFreeBytes = hasDisk && t?.diskTotalBytes && t.diskUsedBytes !== undefined
              ? Math.max(0, t.diskTotalBytes - t.diskUsedBytes)
              : 0;
            const cpuTone = loadTone(cpuPct);
            const memTone = loadTone(memPct);
            const diskTone = loadTone(diskPct);
            const highLoad = Boolean(t && (cpuPct >= 85 || memPct >= 88));
            const deviceAccounts = device.deviceId ? (accountsByDevice[device.deviceId] ?? []) : [];
            const unauthCount = deviceAccounts.filter((a) => a.status === "unauth" || a.status === "conflict" || a.status === "missing").length;
            const isRenaming = renamingId === device.id;
            const canRename = Boolean(device.deviceId || device.sessionId);

            return (
              <article
                className={`nb-dev-card ${highLoad ? "is-high-load" : ""}`}
                key={device.id}
              >
                <div className="nb-dev-card-head">
                  <div className="nb-dev-identity">
                    <span className="nb-dev-icon" aria-hidden="true">
                      <Icon size={18} />
                    </span>
                    <div className="nb-dev-title-col">
                      {isRenaming ? (
                        <form
                          className="nb-dev-rename-form"
                          onSubmit={(e) => {
                            e.preventDefault();
                            void submitRename(device);
                          }}
                        >
                          <input
                            autoFocus
                            maxLength={80}
                            className="nb-dev-rename-input"
                            value={renameDraft}
                            disabled={renameSaving}
                            placeholder={device.hostname || "设备名称"}
                            onChange={(e) => setRenameDraft(e.target.value)}
                            onKeyDown={(e) => {
                              if (e.key === "Escape") {
                                e.preventDefault();
                                cancelRename();
                              }
                            }}
                          />
                          <button type="submit" className="nb-dev-rename-act is-primary" disabled={renameSaving}>
                            {renameSaving ? "保存中…" : "保存"}
                          </button>
                          <button type="button" className="nb-dev-rename-act" disabled={renameSaving} onClick={cancelRename}>
                            取消
                          </button>
                        </form>
                      ) : (
                        <div className="nb-dev-name-row">
                          <strong>{device.name}</strong>
                          {canRename && (
                            <button
                              type="button"
                              className="nb-dev-rename-btn"
                              aria-label={`重命名 ${device.name}`}
                              title="重命名设备"
                              onClick={() => startRename(device)}
                            >
                              <Pencil size={12} aria-hidden="true" />
                            </button>
                          )}
                          {device.isCurrent && <span className="nb-dev-tag is-brand">本机</span>}
                          {device.externalBotName && <span className="nb-dev-tag is-brand">{device.externalBotName}</span>}
                          {highLoad && <span className="nb-dev-tag is-danger">高负载</span>}
                        </div>
                      )}
                      {subtitle && <span className="nb-dev-sub">{subtitle}</span>}
                    </div>
                  </div>
                  <div className="nb-dev-head-actions">
                    {device.online ? (
                      <>
                        <span className="nb-dev-status" data-state="online">
                          <i className="nb-dev-dot" data-state="online" aria-hidden="true" />
                          <span>在线</span>
                        </span>
                        {device.wakeable && device.activeSessions === 0 && (
                          <button
                            type="button"
                            className="nb-dev-delete-pill is-subtle"
                            disabled={busy}
                            onClick={() => void sleepDevice(device)}
                          >
                            休眠
                          </button>
                        )}
                      </>
                    ) : isNexBotUpgradeActive(device.nexbot?.upgrade?.phase) ? (
                      <span className="nb-dev-status" data-state="online">
                        <LoaderCircle size={12} className="na-busy-icon" aria-hidden="true" />
                        <span>{formatNexBotUpgradePhase(device.nexbot) ?? "升级中…"}</span>
                      </span>
                    ) : (
                      <>
                        <span className="nb-dev-status" data-state={device.wakeState === "failed" ? "error" : "offline"}>
                          <i className="nb-dev-dot" data-state={device.wakeState === "failed" ? "error" : "offline"} aria-hidden="true" />
                          <span>{busy || device.wakeState === "waking" ? "唤醒中…" : device.wakeState === "failed" ? "唤醒失效" : "休眠"}</span>
                        </span>
                        {device.wakeable && (
                          <button
                            type="button"
                            className="nb-dev-delete-pill is-subtle"
                            disabled={busy || device.wakeState === "waking"}
                            onClick={() => void wakeDevice(device)}
                          >
                            {busy || device.wakeState === "waking" ? "唤醒中…" : "唤醒"}
                          </button>
                        )}
                      </>
                    )}
                    {canDelete && (
                      <button
                        type="button"
                        className="nb-dev-delete-icon"
                        disabled={busy}
                        onClick={() => promptDelete(device)}
                        aria-label={`删除 ${device.name}`}
                        title={device.online ? "断开并删除设备" : "删除设备"}
                      >
                        <Trash2 size={14} aria-hidden="true" />
                      </button>
                    )}
                  </div>
                </div>

                {!device.online && isNexBotUpgradeActive(device.nexbot?.upgrade?.phase) ? (
                  <div className="nb-dev-telemetry is-pending">
                    <span>
                      {device.nexbot?.upgrade?.targetVersion
                        ? `正在升级并重启至 v${device.nexbot.upgrade.targetVersion.replace(/^v/i, "")}…`
                        : "正在升级并重启…"}
                    </span>
                  </div>
                ) : !device.online && device.wakeable ? (
                  <div className="nb-dev-telemetry is-pending">
                    <span>{device.wakeState === "failed" ? (device.wakeError || "唤醒失效") : busy || device.wakeState === "waking" ? "正在连接开发机…" : "休眠中"}</span>
                  </div>
                ) : t ? (
                  <div className="nb-dev-telemetry">
                    <div className="nb-dev-metric">
                      <div className="nb-dev-metric-row">
                        <div className="nb-dev-cpu-meta">
                          <span className="nb-dev-metric-label is-strong">CPU</span>
                          <span className="nb-dev-mono is-strong" data-tone={cpuTone}>{cpuPct}%</span>
                          {t.loadAvg && (
                            <span className="nb-dev-mono is-muted nb-dev-load-avg">
                              Load {t.loadAvg.map((n) => n.toFixed(2)).join(" ")}
                            </span>
                          )}
                        </div>
                        {t.cpuHistory && t.cpuHistory.length >= 2 && (
                          <CpuSparkline values={t.cpuHistory} tone={cpuTone} />
                        )}
                      </div>
                      <div className="nb-dev-bar-track">
                        <div className="nb-dev-bar-fill" data-tone={cpuTone} style={{ width: `${cpuPct}%` }} />
                      </div>
                    </div>

                    <div className={`nb-dev-submetrics ${hasDisk ? "has-disk" : ""}`}>
                      <div className="nb-dev-metric">
                        <div className="nb-dev-metric-row">
                          <span className="nb-dev-metric-label">内存</span>
                          <span className="nb-dev-mono">{formatMemPair(t.memUsedBytes, t.memTotalBytes)}</span>
                        </div>
                        <div className="nb-dev-bar-track">
                          <div className="nb-dev-bar-fill" data-tone={memTone} style={{ width: `${memPct}%` }} />
                        </div>
                      </div>

                      {hasDisk && (
                        <div className="nb-dev-metric">
                          <div className="nb-dev-metric-row">
                            <span className="nb-dev-metric-label">
                              磁盘{t.diskMount ? ` ${t.diskMount}` : ""}
                            </span>
                            <span className="nb-dev-mono">余 {formatBytesCompact(diskFreeBytes)}</span>
                          </div>
                          <div className="nb-dev-bar-track">
                            <div className="nb-dev-bar-fill" data-tone={diskTone} style={{ width: `${diskPct}%` }} />
                          </div>
                        </div>
                      )}
                    </div>
                  </div>
                ) : (
                  <div className="nb-dev-telemetry is-pending">
                    <span>等待负载上报…</span>
                  </div>
                )}

                <div className="nb-dev-card-foot">
                  <div className="nb-dev-agent-meta">
                    {device.activeSessions > 0 ? (
                      <span className="nb-dev-tag is-brand">{device.activeSessions} 个运行中</span>
                    ) : (
                      <span>空闲</span>
                    )}
                  </div>
                  <div className="nb-dev-foot-right">
                    {device.deviceId && (() => {
                      const nb = device.nexbot;
                      const nbPhase = formatNexBotUpgradePhase(nb);
                      const nbUpgrading = Boolean(nbPhase);
                      const nbVer = nb?.version ? `v${nb.version.replace(/^v/i, "")}` : "";
                      const nbHasUpdate = Boolean(nb?.updateAvailable && !nbUpgrading);
                      return (
                        <>
                          <button
                            type="button"
                            className={`nb-dev-manage-btn${nbHasUpdate ? " is-update" : ""}`}
                            onClick={() => setManaging({ deviceId: device.deviceId!, tab: "nexbot" })}
                            title={
                              nbHasUpdate && nb?.latestVersion
                                ? `NexBot ${nbVer}（可升级至 v${nb.latestVersion.replace(/^v/i, "")}）`
                                : nbVer
                                  ? `NexBot ${nbVer}`
                                  : "查看 NexBot 信息与后台升级"
                            }
                          >
                            {nbUpgrading ? (
                              <LoaderCircle size={13} className="na-busy-icon" aria-hidden="true" />
                            ) : nbHasUpdate ? (
                              <ArrowUpCircle size={13} aria-hidden="true" />
                            ) : (
                              <Package size={13} aria-hidden="true" />
                            )}
                            <span>{nbUpgrading ? nbPhase : nbVer ? `NexBot ${nbVer}` : "NexBot"}</span>
                            {nbHasUpdate && <i className="nb-dev-update-dot" aria-hidden="true" />}
                          </button>
                          <button
                            type="button"
                            className="nb-dev-manage-btn"
                            onClick={() => setManaging({ deviceId: device.deviceId!, tab: "harnesses" })}
                          >
                            <SlidersHorizontal size={13} aria-hidden="true" />
                            <span>Harness 管理</span>
                          </button>
                          <button
                            type="button"
                            className="nb-dev-manage-btn"
                            onClick={() => setManaging({ deviceId: device.deviceId!, tab: "accounts" })}
                          >
                            <KeyRound size={13} aria-hidden="true" />
                            <span>账号管理</span>
                            {unauthCount > 0 && <span className="nb-dev-acc-badge">{unauthCount}</span>}
                          </button>
                        </>
                      );
                    })()}
                  </div>
                </div>
              </article>
            );
          })}
        </div>
      )}

      {clients.length > 0 && (
        <div className="nb-client-list">
          {clients.map((client) => {
            const Icon = platformIcon(client.platform);
            const busy = pendingId === client.id;
            const isRenaming = renamingId === client.id;
            const canRename = Boolean(client.deviceId || client.sessionId);
            return (
              <div className="nb-client-row" key={client.id}>
                <span className="nb-dev-icon is-compact" aria-hidden="true">
                  <Icon size={16} />
                </span>
                <div className="nb-client-meta">
                  {isRenaming ? (
                    <form
                      className="nb-dev-rename-form"
                      onSubmit={(e) => {
                        e.preventDefault();
                        void submitRename(client);
                      }}
                    >
                      <input
                        autoFocus
                        maxLength={80}
                        className="nb-dev-rename-input"
                        value={renameDraft}
                        disabled={renameSaving}
                        placeholder="设备名称"
                        onChange={(e) => setRenameDraft(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Escape") {
                            e.preventDefault();
                            cancelRename();
                          }
                        }}
                      />
                      <button type="submit" className="nb-dev-rename-act is-primary" disabled={renameSaving || !renameDraft.trim()}>
                        {renameSaving ? "保存中…" : "保存"}
                      </button>
                      <button type="button" className="nb-dev-rename-act" disabled={renameSaving} onClick={cancelRename}>
                        取消
                      </button>
                    </form>
                  ) : (
                    <div className="nb-dev-name-row">
                      <strong>{client.name}</strong>
                      {canRename && (
                        <button
                          type="button"
                          className="nb-dev-rename-btn"
                          aria-label={`重命名 ${client.name}`}
                          title="重命名设备"
                          onClick={() => startRename(client)}
                        >
                          <Pencil size={12} aria-hidden="true" />
                        </button>
                      )}
                      {client.isCurrent && <span className="nb-dev-tag is-brand">当前设备</span>}
                    </div>
                  )}
                  <div className="nb-client-presence">
                    <i className="nb-dev-dot" data-state="online" aria-hidden="true" />
                    <span>在线</span>
                  </div>
                </div>
                {!client.isCurrent && (
                  <button
                    type="button"
                    className="nb-dev-delete-pill is-subtle"
                    disabled={busy}
                    onClick={() => promptDelete(client)}
                    title="移除该设备"
                  >
                    <Trash2 size={13} aria-hidden="true" />
                    <span>{pendingId === client.id ? "删除中…" : "删除"}</span>
                  </button>
                )}
              </div>
            );
          })}
        </div>
      )}

      {local?.unknownCalls?.map((call) => (
        <section className="local-device-unresolved" key={str(call.call_id)}>
          <strong>需要核实执行结果</strong>
          <button
            disabled={reconciling}
            onClick={() => void reconcileLocal(str(call.call_id), Number(call.version))}
          >
            核实并解除暂停
          </button>
        </section>
      ))}
      {state.node.unknownCalls.map((call) => (
        <section className="approval" key={str(call.call_id)}>
          <h2>需要核对设备执行结果</h2>
          <pre>{str(call.arguments_json)}</pre>
          <button
            onClick={() =>
              setDialog(
                <ConfirmBody
                  title="确认该调用已停止？"
                  detail="请先检查设备实际执行结果。确认后不会重试原操作。"
                  confirmLabel="确认"
                  onClose={closeDialog}
                  onConfirm={() =>
                    run(async () => {
                      await api("node/reconcile", { callId: call.call_id, version: call.version });
                      closeDialog();
                    })
                  }
                />,
              )
            }
          >
            已核实停止
          </button>
        </section>
      ))}
      {(() => {
        if (!managing) return null;
        const target = computers.find((d) => d.deviceId === managing.deviceId);
        if (!target?.deviceId) return null;
        return (
          <DeviceManageDialog
            key={`${target.deviceId}:${managing.tab}`}
            deviceId={target.deviceId}
            deviceName={target.name}
            platform={target.platform}
            osLabel={target.osLabel}
            online={target.online}
            isCurrentDevice={target.isCurrent}
            initialTab={managing.tab}
            initialAccounts={accountsByDevice[target.deviceId]}
            nexbot={target.nexbot}
            onAccountsChange={(next) => {
              const did = target.deviceId!;
              setAccountsByDevice((prev) => ({ ...prev, [did]: next }));
            }}
            onClose={() => setManaging(null)}
          />
        );
      })()}
    </div>
  );
}
