import { useCallback, useEffect, useState, type ReactNode } from "react";
import { Globe, Laptop, Monitor, Smartphone, Terminal, Trash2 } from "lucide-react";
import { inferClientPlatform, type ManagedDevicePlatform, type ManagedDeviceView } from "../../shared/device-telemetry";
import { userErrorText } from "../lib/http-errors";
import { useAccount } from "./auth";
import { api, desktop, str, type LocalDeviceState, type State } from "./api";

interface DeviceSession {
  session_id: string;
  name: string;
  last_seen_at?: number;
  expires_at: number;
  revoked_at: number | null;
}

interface ClientsResponse {
  sessions: DeviceSession[];
  currentSessionId?: string;
  devices?: ManagedDeviceView[];
}

const ENGINE_LABELS: Record<string, string> = {
  claude: "Claude Code",
  codex: "Codex",
  zcode: "ZCode",
};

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

export function formatOfflineSince(lastSeenAt: number | undefined, nowMs: number): string {
  if (!lastSeenAt || lastSeenAt <= 0) return "离线";
  const diff = Math.max(0, nowMs - lastSeenAt);
  if (diff < 60_000) return "离线 · 刚刚";
  if (diff < 3_600_000) return `离线 · ${Math.floor(diff / 60_000)} 分钟前`;
  if (diff < 86_400_000) return `离线 · ${Math.floor(diff / 3_600_000)} 小时前`;
  return `离线 · ${Math.floor(diff / 86_400_000)} 天前`;
}

function loadTone(pct: number): "ok" | "warn" | "danger" {
  if (pct >= 88) return "danger";
  if (pct >= 72) return "warn";
  return "ok";
}

function hardwareSubtitle(device: ManagedDeviceView): string {
  const parts: string[] = [];
  const os = device.osLabel || platformTag(device.platform);
  if (os) parts.push(os);
  if (device.telemetry?.cpuModel) parts.push(device.telemetry.cpuModel);
  if (device.telemetry?.cpuCores) parts.push(`${device.telemetry.cpuCores} 核`);
  return parts.join(" · ");
}

function synthesizeDevicesFromSessions(
  sessions: readonly DeviceSession[],
  currentSessionId: string | undefined,
  clock: number,
): ManagedDeviceView[] {
  return sessions
    .filter((s) => !s.revoked_at && s.expires_at > clock)
    .map((s): ManagedDeviceView => {
      const platform = inferClientPlatform(s.name || "");
      const isComputer = platform === "linux" || platform === "windows" || platform === "macos";
      const online = typeof s.last_seen_at === "number" && clock - s.last_seen_at < 90_000;
      return {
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
    })
    .sort((a, b) =>
      Number(b.isCurrent) - Number(a.isCurrent)
      || Number(b.kind === "computer") - Number(a.kind === "computer")
      || Number(b.online) - Number(a.online)
      || (b.lastSeenAt ?? 0) - (a.lastSeenAt ?? 0),
    );
}

function CpuSparkline({ values, tone }: { values: readonly number[]; tone: "ok" | "warn" | "danger" }) {
  if (values.length < 2) return null;
  const width = 68;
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
  const [devices, setDevices] = useState<ManagedDeviceView[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState("");
  const [pendingId, setPendingId] = useState<string>();
  const [cleaning, setCleaning] = useState(false);
  const [reconciling, setReconciling] = useState(false);
  const [clock, setClock] = useState(() => Date.now());

  const fetchDevices = useCallback(async () => {
    const results = await Promise.allSettled([
      api<ClientsResponse>("clients"),
      desktop?.deviceState?.() ?? Promise.resolve(undefined),
    ]);
    const [clients, device] = results;
    const nowMs = Date.now();
    setClock(nowMs);
    setLoaded(true);
    if (clients.status === "fulfilled") {
      const payload = clients.value;
      const currentSessionId = payload.currentSessionId ?? status?.sessionId;
      const list = Array.isArray(payload.devices)
        ? payload.devices
        : synthesizeDevicesFromSessions(payload.sessions ?? [], currentSessionId, nowMs);
      setDevices(list);
      setError("");
    } else {
      setError("设备列表加载失败");
    }
    if (device.status === "fulfilled") {
      setLocal(device.value);
    }
  }, [status?.sessionId]);

  useEffect(() => {
    if (!active) return;
    let alive = true;
    const load = () => {
      void fetchDevices().catch(() => {
        if (alive) setError("设备列表加载失败");
      });
    };
    load();
    const timer = setInterval(load, 2000);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, [active, fetchDevices]);

  const effectiveDevices = devices.map((device) => {
    const isCurrent = device.isCurrent || (Boolean(local?.deviceId) && device.deviceId === local?.deviceId);
    const isHost = Boolean(device.isHost) || (Boolean(state.hostDeviceId) && device.deviceId === state.hostDeviceId);
    return { ...device, isCurrent, isHost };
  });

  const computers = effectiveDevices.filter((d) => d.kind === "computer");
  const clients = effectiveDevices.filter((d) => d.kind === "client");
  const totalCount = effectiveDevices.length;
  const onlineCount = effectiveDevices.filter((d) => d.online).length;
  const activeAgentCount = computers.reduce((sum, d) => sum + (d.online ? d.activeSessions : 0), 0);
  const removableOffline = effectiveDevices.filter((d) => !d.online && !d.isCurrent && !d.isHost);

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
      await fetchDevices();
    } catch (e) {
      setError(userErrorText(e, "删除设备失败"));
    } finally {
      setPendingId(undefined);
    }
  };

  const cleanOffline = async () => {
    setCleaning(true);
    setError("");
    try {
      await api("devices/clean-offline", {});
      await fetchDevices();
    } catch (e) {
      setError(userErrorText(e, "清理离线设备失败"));
    } finally {
      setCleaning(false);
    }
  };

  const promptDelete = (device: ManagedDeviceView) => {
    const title = device.online && device.kind === "computer" ? "断开并删除设备？" : "删除设备？";
    const detail = !device.online
      ? `将移除离线设备「${device.name}」的记录与凭据。`
      : device.kind === "computer"
        ? `「${device.name}」当前在线，删除后将断开连接并撤销其登录与设备凭据。`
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

  const promptCleanOffline = () => {
    const count = removableOffline.length;
    if (!count) return;
    setDialog(
      <ConfirmBody
        title="清理全部离线设备？"
        detail={`将移除当前列表中 ${count} 台离线设备记录，不影响在线设备。`}
        confirmLabel="确认清理"
        onClose={closeDialog}
        onConfirm={async () => {
          closeDialog();
          await cleanOffline();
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

  const resumePausedLocal = async () => {
    if (!desktop?.setDevicePaused) return;
    setReconciling(true);
    setError("");
    try {
      setLocal(await desktop.setDevicePaused(false));
    } catch (e) {
      setError(userErrorText(e, "恢复控制失败").replace(/^Error invoking remote method '[^']+': Error: /, ""));
    } finally {
      setReconciling(false);
    }
  };

  return (
    <div className="content-page ds-settings-page nb-devices-page">
      <div className="preferences-panel-heading nb-devices-header">
        <div className="nb-devices-heading-text">
          <h2>设备</h2>
          {loaded && !error && totalCount > 0 && (
            <div className="nb-devices-summary">
              <span className="nb-devices-summary-online">
                <i className="nb-dev-dot" data-state="online" aria-hidden="true" />
                {onlineCount}/{totalCount} 在线
              </span>
              {activeAgentCount > 0 && (
                <>
                  <span aria-hidden="true">·</span>
                  <span>运行中 Agent {activeAgentCount}</span>
                </>
              )}
            </div>
          )}
        </div>
        {removableOffline.length > 0 && (
          <button
            type="button"
            className="nb-dev-clean-btn"
            disabled={cleaning || Boolean(pendingId)}
            onClick={promptCleanOffline}
          >
            <Trash2 size={13} aria-hidden="true" />
            <span>{cleaning ? "清理中…" : `清理离线 (${removableOffline.length})`}</span>
          </button>
        )}
      </div>

      {!loaded && <p className="preferences-description" role="status">正在加载…</p>}
      {loaded && !error && totalCount === 0 && <p className="preferences-description">暂无设备</p>}
      {error && <p role="alert" className="model-error nb-devices-error">{error}</p>}

      {computers.length > 0 && (
        <div className="nb-dev-grid">
          {computers.map((device) => {
            const Icon = platformIcon(device.platform);
            const canDelete = !device.isCurrent && !device.isHost;
            const busy = pendingId === device.id || cleaning;
            const subtitle = hardwareSubtitle(device);

            if (!device.online) {
              const diskTotal = device.telemetry?.diskTotalBytes;
              const diskUsed = device.telemetry?.diskUsedBytes;
              return (
                <article className="nb-dev-card is-offline" key={device.id}>
                  <div className="nb-dev-card-head">
                    <div className="nb-dev-identity">
                      <span className="nb-dev-icon is-muted" aria-hidden="true">
                        <Icon size={18} />
                      </span>
                      <div className="nb-dev-title-col">
                        <div className="nb-dev-name-row">
                          <strong>{device.name}</strong>
                          <span className="nb-dev-tag is-muted">{platformTag(device.platform)}</span>
                        </div>
                        {subtitle && <span className="nb-dev-sub">{subtitle}</span>}
                      </div>
                    </div>
                    {canDelete && (
                      <button
                        type="button"
                        className="nb-dev-delete-pill"
                        disabled={busy}
                        onClick={() => promptDelete(device)}
                        title="删除此离线设备"
                      >
                        <Trash2 size={13} aria-hidden="true" />
                        <span>{pendingId === device.id ? "删除中…" : "删除"}</span>
                      </button>
                    )}
                  </div>
                  <div className="nb-dev-offline-foot">
                    <span className="nb-dev-offline-time">
                      <i className="nb-dev-dot" data-state="offline" aria-hidden="true" />
                      <span>{formatOfflineSince(device.lastSeenAt, clock)}</span>
                    </span>
                    {diskTotal && diskUsed !== undefined && (
                      <span className="nb-dev-mono">
                        磁盘上次 {formatMemPair(diskUsed, diskTotal)}
                      </span>
                    )}
                  </div>
                </article>
              );
            }

            const t = device.telemetry;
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
            const isPaused = Boolean(device.isCurrent && local?.paused);
            const engineNames = device.engines.map((e) => ENGINE_LABELS[e] ?? e);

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
                      <div className="nb-dev-name-row">
                        <strong>{device.name}</strong>
                        {device.isCurrent && <span className="nb-dev-tag is-brand">本机</span>}
                        {highLoad && <span className="nb-dev-tag is-danger">高负载</span>}
                      </div>
                      {subtitle && <span className="nb-dev-sub">{subtitle}</span>}
                    </div>
                  </div>
                  <div className="nb-dev-head-actions">
                    <span className="nb-dev-status" data-state={isPaused ? "paused" : "online"}>
                      <i className="nb-dev-dot" data-state={isPaused ? "paused" : "online"} aria-hidden="true" />
                      <span>{isPaused ? "已暂停" : "在线"}</span>
                    </span>
                    {canDelete && (
                      <button
                        type="button"
                        className="nb-dev-delete-icon"
                        disabled={busy}
                        onClick={() => promptDelete(device)}
                        aria-label={`删除 ${device.name}`}
                        title="断开并删除设备"
                      >
                        <Trash2 size={14} aria-hidden="true" />
                      </button>
                    )}
                  </div>
                </div>

                {t ? (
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
                      <span className="nb-dev-tag is-brand">{device.activeSessions} 个 Agent 运行中</span>
                    ) : (
                      <span>Agent 空闲</span>
                    )}
                    {engineNames.length > 0 && (
                      <span className="nb-dev-engines">· {engineNames.slice(0, 3).join(" / ")}</span>
                    )}
                  </div>
                  {t && <span className="nb-dev-uptime">{formatUptime(t.uptimeSec)}</span>}
                </div>
                {isPaused && desktop?.setDevicePaused && (
                  <div className="nb-dev-paused-bar">
                    <span>设备控制当前已暂停</span>
                    <button type="button" disabled={reconciling} onClick={() => void resumePausedLocal()}>
                      {reconciling ? "恢复中…" : "恢复控制"}
                    </button>
                  </div>
                )}
              </article>
            );
          })}
        </div>
      )}

      {clients.length > 0 && (
        <div className="nb-client-list">
          {clients.map((client) => {
            const Icon = platformIcon(client.platform);
            const busy = pendingId === client.id || cleaning;
            return (
              <div className={`nb-client-row ${client.online ? "" : "is-offline"}`} key={client.id}>
                <span className={`nb-dev-icon is-compact ${client.online ? "" : "is-muted"}`} aria-hidden="true">
                  <Icon size={16} />
                </span>
                <div className="nb-client-meta">
                  <div className="nb-dev-name-row">
                    <strong>{client.name}</strong>
                    {client.isCurrent && <span className="nb-dev-tag is-brand">当前设备</span>}
                  </div>
                  <div className="nb-client-presence">
                    <i className="nb-dev-dot" data-state={client.online ? "online" : "offline"} aria-hidden="true" />
                    <span>{client.online ? "在线" : formatOfflineSince(client.lastSeenAt, clock)}</span>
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
    </div>
  );
}
