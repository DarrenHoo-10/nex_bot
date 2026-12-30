import { useEffect, useMemo, useState } from "react";
import { CheckCircle2, CircleAlert, ExternalLink, LoaderCircle, RefreshCw, ShieldCheck, Terminal, UsersRound } from "lucide-react";
import { api, desktop } from "./api";
import { CodeBlock } from "./ui/code-block";
import { fetchModels, fetchSnapshot, fetchTeamSettings, installHarness, type CliSnapshot } from "./cli-agents/api";
import type { CliTeamSettings } from "../../shared/cli-team";
import type { CliModelCatalog } from "../../shared/cli-agents";
import { userErrorText } from "../lib/http-errors";

const DEFAULT_REMOTE_GATEWAY = "https://agy.cctessera.top";
const DEFAULT_LOCAL_GATEWAY = "http://127.0.0.1:18120";
type AgyRotateDeployment = "remote" | "local";
type RotateMode = "shim" | "endpoint";
type RuntimeStatus = {
  mode: "off" | "endpoint" | "shim";
  configured: boolean;
  endpoint: string | null;
  shimConfigured: boolean;
  configError?: string;
  runtime: "loaded" | "restart_required";
};
type GatewayCheck = { endpoint: string; reachable: boolean; healthy: boolean; status: number | null };
type Preflight = {
  team: CliTeamSettings | null;
  snapshot: CliSnapshot | null;
  modelCatalog: CliModelCatalog | null;
  modelError?: string;
  error?: string;
};

function savedGateway(): string {
  try { return window.localStorage.getItem("nexbot.agyRotate.gateway")?.trim() || DEFAULT_REMOTE_GATEWAY; } catch { return DEFAULT_REMOTE_GATEWAY; }
}

function saveGateway(value: string) {
  try { window.localStorage.setItem("nexbot.agyRotate.gateway", value); } catch { /* private mode */ }
}

function shellQuote(value: string): string {
  return `'${value.replaceAll("'", "'\\''")}'`;
}

function openExternal(url: string) {
  if (desktop?.openExternal) {
    void desktop.openExternal(url);
    return;
  }
  const page = window.open(url, "_blank", "noopener,noreferrer");
  if (page) page.opener = null;
}

function StatusIcon({ ok, pending = false }: { ok: boolean; pending?: boolean }) {
  if (pending) return <LoaderCircle size={16} className="agy-rotate-spin" aria-hidden="true"/>;
  return ok ? <CheckCircle2 size={16} className="agy-rotate-ok" aria-hidden="true"/> : <CircleAlert size={16} className="agy-rotate-warn" aria-hidden="true"/>;
}

function CopyableCode({ code, language = "sh" }: { code: string; language?: string }) {
  return <CodeBlock code={code} language={language}/>;
}

export function AgyRotateSettings({ active, onOpenTeam }: { active: boolean; onOpenTeam: () => void }) {
  const [deployment, setDeployment] = useState<AgyRotateDeployment>("remote");
  const [gatewayUrl, setGatewayUrl] = useState(savedGateway);
  const [machineName, setMachineName] = useState("mac-air");
  const [mode, setMode] = useState<RotateMode>("shim");
  const [bootstrapToken, setBootstrapToken] = useState("");
  const [runtime, setRuntime] = useState<RuntimeStatus | null>(null);
  const [gateway, setGateway] = useState<GatewayCheck | null>(null);
  const [preflight, setPreflight] = useState<Preflight>({ team: null, snapshot: null, modelCatalog: null });
  const [pending, setPending] = useState(false);
  const [checking, setChecking] = useState(false);
  const [gatewayError, setGatewayError] = useState("");
  const [installingAgy, setInstallingAgy] = useState(false);
  const [installError, setInstallError] = useState("");

  const installCommand = useMemo(() => deployment === "remote" ? [
    `printf '%s' ${shellQuote(bootstrapToken || "<从面板复制的一次性 Token>")} | agy-rotate client install \\`,
    `  --server ${shellQuote(gatewayUrl.trim() || DEFAULT_REMOTE_GATEWAY)} \\`,
    `  --token-stdin \\`,
    `  --name ${shellQuote(machineName.trim() || "mac-air")}`,
  ].join("\n") : [
    "agy-rotate setup",
    "make image",
    "make deploy",
    "agy-rotate shim install",
    "agy-rotate ca trust",
  ].join("\n"), [bootstrapToken, deployment, gatewayUrl, machineName]);
  const envCommand = mode === "shim"
    ? 'export NEXBOT_AGY_ROTATE_MODE=shim\nexport NEXBOT_AGY_ROTATE_SHIM="$HOME/.local/bin/agy"'
    : 'export NEXBOT_AGY_ROTATE_MODE=endpoint\nexport NEXBOT_AGY_ROTATE_ENDPOINT=http://127.0.0.1:18121';

  async function refresh() {
    setPending(true);
    setPreflight({ team: null, snapshot: null, modelCatalog: null });
    const [runtimeResult, teamResult, snapshotResult] = await Promise.allSettled([
      api<RuntimeStatus>("cli-agents/agy-rotate"),
      fetchTeamSettings(),
      fetchSnapshot(),
    ]);
    const nextRuntime = runtimeResult.status === "fulfilled" ? runtimeResult.value : null;
    const team = teamResult.status === "fulfilled" ? teamResult.value : null;
    const snapshot = snapshotResult.status === "fulfilled" ? snapshotResult.value : null;
    let modelCatalog: CliModelCatalog | null = null;
    let modelError = "";
    const target = snapshot?.devices.find((device) => device.online && device.cliAgents?.engines.includes("agy") && device.cliAgents?.agyRotate?.configured);
    if (target) {
      try {
        modelCatalog = await fetchModels(target.id, "agy");
      } catch (error) {
        modelError = userErrorText(error, "模型读取失败");
      }
    }
    setRuntime(nextRuntime);
    setPreflight({
      team,
      snapshot,
      modelCatalog,
      ...(modelError ? { modelError } : {}),
      ...(!team && !snapshot ? { error: "协作状态暂时无法读取，请确认当前 Core 已更新" } : {}),
    });
    setPending(false);
  }

  async function checkGateway() {
    const endpoint = gatewayUrl.trim();
    setChecking(true);
    setGateway(null);
    setGatewayError("");
    saveGateway(endpoint);
    try {
      setGateway(await api<GatewayCheck>("cli-agents/agy-rotate/check", { endpoint }));
    } catch (error) {
      setGateway({ endpoint, reachable: false, healthy: false, status: null });
      setGatewayError(userErrorText(error, "网关检查失败"));
    } finally {
      setChecking(false);
    }
  }

  async function installAgy() {
    const target = preflight.snapshot?.devices.find((device) => device.online && device.cliAgents?.terminal.ready);
    if (!target) {
      setInstallError("没有可安装的在线设备，请先连接运行 NexBot 的电脑");
      return;
    }
    setInstallingAgy(true);
    setInstallError("");
    try {
      await installHarness(target.id, "agy");
      await refresh();
    } catch (error) {
      setInstallError(userErrorText(error, "AGY CLI 安装失败"));
    } finally {
      setInstallingAgy(false);
    }
  }

  function selectDeployment(next: AgyRotateDeployment) {
    setDeployment(next);
    setGatewayUrl(next === "local" ? DEFAULT_LOCAL_GATEWAY : DEFAULT_REMOTE_GATEWAY);
    setBootstrapToken("");
    setGateway(null);
    setGatewayError("");
  }

  useEffect(() => {
    if (active) void refresh();
  }, [active]);

  const devices = preflight.snapshot?.devices.filter((device) => device.cliAgents?.engines.includes("agy")) ?? [];
  const installTarget = preflight.snapshot?.devices.find((device) => device.online && device.cliAgents?.terminal.ready);
  const teamEnabled = preflight.team?.enabledEngines.includes("agy") === true;
  const agyInstalled = devices.length > 0;
  const rotateDevice = devices.find((device) => device.online && device.cliAgents?.agyRotate?.configured);
  const rotateLoaded = Boolean(rotateDevice);
  const modelsReady = Boolean(preflight.modelCatalog?.models.length);
  const onlineDevice = devices.find((device) => device.online);

  return <div className="agy-rotate-settings">
    <div className="preferences-panel-heading">
      <h2>AGY 账号池</h2>
      <p>把 agy-rotate 的账号池接到 NexBot，AGY 会在协作派活时使用已授权的账号池。</p>
    </div>

    <div className="pref-groups">
      <section className="pref-group" aria-label="账号池位置">
        <h3 className="pref-group-label">1 · 选择账号池位置</h3>
        <div className="pref-choices agy-rotate-deployment-choices" role="radiogroup" aria-label="账号池位置">
          <button type="button" className="pref-choice" aria-checked={deployment === "remote"} role="radio" onClick={() => selectDeployment("remote")}>
            <ExternalLink size={18}/><strong>VPS 账号池</strong><small>账号池留在远程网关，本机只安装客户端。适合多台设备共用。</small>
          </button>
          <button type="button" className="pref-choice" aria-checked={deployment === "local"} role="radio" onClick={() => selectDeployment("local")}>
            <Terminal size={18}/><strong>本机账号池</strong><small>账号池、面板和 AGY agent 都在当前机器运行。</small>
          </button>
        </div>
      </section>

      <section className="pref-group" aria-label="网关连接">
        <div className="pref-group-head">
          <h3 className="pref-group-label">2 · 检查网关</h3>
          <button type="button" className="agy-rotate-icon-button" onClick={() => void refresh()} disabled={pending} aria-label="刷新接入状态" title="刷新接入状态">
            <RefreshCw size={15} className={pending ? "agy-rotate-spin" : undefined}/>
          </button>
        </div>
        <div className="pref-card agy-rotate-card">
          <label className="field"><span>agy-rotate 网关 URL</span><input value={gatewayUrl} onChange={(event) => setGatewayUrl(event.target.value)} placeholder={deployment === "local" ? DEFAULT_LOCAL_GATEWAY : DEFAULT_REMOTE_GATEWAY} inputMode="url"/></label>
          <div className="preferences-actions">
            <button type="button" className="primary" onClick={() => void checkGateway()} disabled={checking || !gatewayUrl.trim()}>{checking ? "检查中…" : "检查网关"}</button>
            <button type="button" onClick={() => openExternal(`${gatewayUrl.trim() || (deployment === "local" ? DEFAULT_LOCAL_GATEWAY : DEFAULT_REMOTE_GATEWAY)}/#accounts`)}><ExternalLink size={14}/>打开真实面板</button>
          </div>
          {gateway ? <p className={`agy-rotate-result ${gateway.healthy ? "is-ok" : "is-warn"}`} role="status"><StatusIcon ok={gateway.healthy}/>{gateway.healthy ? `网关在线 · HTTP ${gateway.status}` : gateway.reachable ? `网关可达，但健康检查返回 HTTP ${gateway.status}` : "网关不可达"}</p> : null}
          {gatewayError ? <p className="preferences-notice" role="alert">{gatewayError}</p> : null}
        </div>
      </section>

      <section className="pref-group" aria-label="接入步骤">
        <div className="pref-group-head"><h3 className="pref-group-label">3 · 授权运行机器</h3><span className="preferences-status">{deployment === "local" ? "本机初始化" : "Token 只在面板生成"}</span></div>
        <div className="agy-rotate-steps">
          {deployment === "remote" ? <div className="agy-rotate-step"><span className="agy-rotate-step-number">1</span><div><strong>打开面板的「接入机器」</strong><small>创建一次性安装 Token。Token 只保留在当前页面内存，不会写入 NexBot。</small></div></div> : <div className="agy-rotate-step"><span className="agy-rotate-step-number">1</span><div><strong>在当前机器初始化 agy-rotate</strong><small>需要 Docker Compose。命令会启动本机面板和本机网关。</small></div></div>}
          {deployment === "remote" ? <div className="agy-rotate-step"><span className="agy-rotate-step-number">2</span><div><label className="field"><span>一次性 Token（可选，仅临时使用）</span><input type="password" value={bootstrapToken} onChange={(event) => setBootstrapToken(event.target.value)} autoComplete="off" placeholder="粘贴后生成完整命令"/></label><label className="field"><span>运行 NexBot 的机器名称</span><input value={machineName} onChange={(event) => setMachineName(event.target.value)} maxLength={64}/></label><CopyableCode code={installCommand}/><small className="agy-rotate-hint">也可以不填 Token，复制命令后在终端手动替换占位符。</small></div></div> : <div className="agy-rotate-step"><span className="agy-rotate-step-number">2</span><div><CopyableCode code={installCommand}/><small className="agy-rotate-hint">本机账号池启动后，在面板添加账号并安装 shim。</small></div></div>}
          <div className="agy-rotate-step"><span className="agy-rotate-step-number">{deployment === "remote" ? "3" : "3"}</span><div><strong>安装完成后刷新本页</strong><small>页面会读取在线设备的真实 bridge 状态和 AGY 模型列表。</small></div></div>
        </div>
      </section>

      <section className="pref-group" aria-label="NexBot 启动配置">
        <div className="pref-group-head"><h3 className="pref-group-label">4 · 配置 NexBot</h3><span className="preferences-status">重启后应用</span></div>
        <div className="pref-card agy-rotate-card">
          <div className="pref-choices agy-rotate-mode-choices" role="radiogroup" aria-label="AGY 接入模式">
            <button type="button" className="pref-choice" aria-checked={mode === "shim"} role="radio" onClick={() => setMode("shim")}><Terminal size={18}/><strong>shim · 推荐</strong><small>客户端接管 AGY 请求，适合 VPS 账号池。</small></button>
            <button type="button" className="pref-choice" aria-checked={mode === "endpoint"} role="radio" onClick={() => setMode("endpoint")}><ShieldCheck size={18}/><strong>本机 endpoint</strong><small>只连接本机 loopback agent。</small></button>
          </div>
          <div className="agy-rotate-config"><CopyableCode code={envCommand}/><p className="agy-rotate-hint">把环境变量加入运行 NexBot 的启动环境，然后完全退出并重新打开 NexBot。账号池 Token 不需要填入 NexBot。</p></div>
        </div>
      </section>

      <section className="pref-group" aria-label="协作预检">
        <div className="pref-group-head"><h3 className="pref-group-label">5 · 协作预检</h3>{pending ? <span className="preferences-status">检查中…</span> : null}</div>
        <div className="pref-card agy-rotate-checks">
          <div className="pref-row"><div className="pref-copy"><strong>AGY 已安装</strong><small>{devices.length ? devices.map((device) => device.name).join("、") : "等待设备上报"}</small></div>{!agyInstalled && installTarget ? <button type="button" onClick={() => void installAgy()} disabled={installingAgy || pending}>{installingAgy ? "安装中…" : "自动安装 AGY CLI"}</button> : <StatusIcon ok={agyInstalled} pending={pending}/>}</div>
          <div className="pref-row"><div className="pref-copy"><strong>允许协作派给 AGY</strong><small>协作设置中的可用 Agent</small></div><StatusIcon ok={teamEnabled} pending={pending}/></div>
          <div className="pref-row"><div className="pref-copy"><strong>agy-rotate 已加载</strong><small>{rotateDevice ? `${rotateDevice.name} · ${rotateDevice.cliAgents?.agyRotate?.mode}` : onlineDevice ? `${onlineDevice.name} 在线，但尚未加载账号池模式` : "等待运行机器在线"}</small></div><StatusIcon ok={rotateLoaded} pending={pending}/></div>
          <div className="pref-row"><div className="pref-copy"><strong>AGY 模型可读取</strong><small>{modelsReady ? `${preflight.modelCatalog?.models.length} 个模型` : preflight.modelError || "等待账号池连接"}</small></div><StatusIcon ok={modelsReady} pending={pending}/></div>
        </div>
        {preflight.error ? <p className="preferences-notice" role="alert">{preflight.error}</p> : null}
        {installError ? <p className="preferences-notice" role="alert">{installError}</p> : null}
        {!agyInstalled && !installTarget && !pending ? <p className="preferences-feedback" role="status">连接一台在线电脑后，这里会出现 AGY CLI 自动安装按钮。</p> : null}
        <div className="preferences-actions"><button type="button" onClick={() => void refresh()} disabled={pending}>{pending ? "刷新中…" : "重新预检"}</button><button type="button" className="primary" onClick={onOpenTeam}><UsersRound size={14}/>打开协作设置</button></div>
      </section>

      {runtime ? <section className="pref-group" aria-label="Core 运行时状态"><h3 className="pref-group-label">Core 运行时</h3><div className="pref-card"><div className="pref-row"><div className="pref-copy"><strong>{runtime.configured ? "已加载 AGY 账号池配置" : "未加载 AGY 账号池配置"}</strong><small>{runtime.configError || (runtime.mode === "off" ? "当前 Core 环境为 off" : `当前模式 · ${runtime.mode}`)}</small></div><StatusIcon ok={runtime.configured}/></div></div></section> : null}
    </div>
  </div>;
}
