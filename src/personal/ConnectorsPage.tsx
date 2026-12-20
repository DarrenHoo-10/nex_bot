import { WecomCard, WecomIcon, wecomStatus } from "./WecomCard";
import { Select } from "./ui";
import { userErrorText } from "../lib/http-errors";
import { useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from "react";
import { Check, ChevronDown, ChevronLeft, ChevronRight, LoaderCircle, MoreHorizontal, Plug, Plus, RefreshCw, Search, Trash2, X } from "lucide-react";
import { api, type ConnectorView, type FeishuState, type State } from "./api";
import type { ConnectorMonitorView, MonitorCiMode } from "../../shared/personal-connectors";
import { FeishuCard, FeishuLogo, feishuStatusText } from "./FeishuCard";
import { FeishuAppDetail, type FeishuGroupCache } from "./FeishuAppDetail";
import { GmailConnect } from "./GmailConnect";
import { GithubConnect } from "./GithubConnect";
import { FormSegmented } from "./ui/motion";
const DELIVERY_OPTIONS = [{ value: "notify", label: "通知", title: "通知（直达话题）" }, { value: "task", label: "任务", title: "任务（助手处理）" }] as const;
const TRANSPORT_OPTIONS = [{ value: "http", label: "Streamable HTTP" }, { value: "sse", label: "SSE" }] as const;
import gmailIcon from "./assets/gmail.png";
import githubMark from "./assets/github-mark.svg";

const gmailTools = [
  { name: "gmail.search", label: "搜索邮件", description: "按关键词、发件人和时间查找邮件。" },
  { name: "gmail.read", label: "读取邮件", description: "查看邮件正文与附件信息。" },
  { name: "gmail.thread", label: "读取邮件会话", description: "查看同一会话中的往来邮件。" },
];
const githubTools = [
  { name: "github.repos", label: "列出仓库", description: "查看你有权访问的仓库。" },
  { name: "github.pr.list", label: "列出 PR", description: "查看仓库的 Pull Request。" },
  { name: "github.pr", label: "读取 PR", description: "查看 PR 详情与评审状态。" },
  { name: "github.pr.checks", label: "查看 CI", description: "读取 PR 的检查结果与失败日志。" },
  { name: "github.issues.list", label: "列出 issue", description: "查看仓库的 issue。" },
  { name: "github.issue", label: "读取 issue", description: "查看 issue 详情。" },
  { name: "github.notifications", label: "读取通知", description: "查看未读的 GitHub 通知。" },
  { name: "github.actions.runs", label: "查看 Actions", description: "列出 workflow 运行记录。" },
  { name: "github.actions.log", label: "查看日志", description: "读取 workflow job 的日志尾部。" },
  { name: "github.search", label: "搜索", description: "全站搜索 issue 与 PR。" },
  { name: "github.comment", label: "评论", description: "在 issue 或 PR 下评论。" },
  { name: "github.review", label: "评审", description: "提交 approve 或 request changes。" },
  { name: "github.merge", label: "合并", description: "合并一个 PR。" },
  { name: "github.issue.create", label: "新建 issue", description: "在仓库新建 issue。" },
];
const toolLabel = (name: string) => [...gmailTools, ...githubTools].find((tool) => tool.name === name)?.label ?? name;
const ready = (item: ConnectorView) => item.enabled && !!item.checkedAt && !item.error && (item.provider === "mcp" || item.hasToken);
function connectionStatus(item: ConnectorView) {
  if (!item.enabled) return "已停用";
  if (item.provider !== "mcp" && !item.hasToken) return "需要重新授权";
  if (item.error) return "连接异常";
  if (!item.checkedAt) return "等待测试";
  return item.provider === "mcp" ? "连接测试通过" : "已连接";
}
const ConnectorIcon = ({ gmail = false, github = false }: { gmail?: boolean; github?: boolean }) => <span className={`connector-icon ${gmail ? "is-gmail" : github ? "is-github" : ""}`} aria-hidden="true">{gmail ? <img src={gmailIcon} alt="" width="48" height="48"/> : github ? <img src={githubMark} alt="" width="48" height="48"/> : <Plug size={24}/>}</span>;

type CatalogStatus = { label: string; tone?: "ready" | "error" };
type CatalogFilter = "all" | "connected" | "mcp";

function accountCatalogStatus(accounts: ConnectorView[], available = true): CatalogStatus {
  if (!available) return { label: "暂不可用" };
  if (!accounts.length) return { label: "未连接" };
  const enabled = accounts.filter((account) => account.enabled);
  if (!enabled.length) return { label: "已停用" };
  const issues = enabled.filter((account) => !account.hasToken || account.error);
  if (issues.length) return { label: accounts.length === 1 ? connectionStatus(issues[0]) : `${issues.length} 个账户需处理`, tone: "error" };
  const connected = enabled.filter(ready).length;
  if (!connected) return { label: "等待测试" };
  return connected === enabled.length ? { label: "已连接", tone: "ready" } : { label: "部分已连接" };
}

function feishuCatalogStatus(feishu?: FeishuState): CatalogStatus {
  if (!feishu) return { label: "暂不可用" };
  if (!feishu.apps.length) {
    switch (feishu.job?.stage) {
      case "preparing": return { label: "正在生成二维码" };
      case "qr":
      case "polling": return { label: "等待扫码" };
      case "error": return { label: "连接异常", tone: "error" };
      default: return { label: "未连接" };
    }
  }
  const issues = feishu.apps.filter((app) => app.status === "busy" || app.status === "error");
  if (issues.length) return { label: feishu.apps.length === 1 ? feishuStatusText[issues[0].status] : `${issues.length} 个异常`, tone: "error" };
  const enabled = feishu.apps.filter((app) => app.enabled);
  if (!enabled.length) return { label: "已停用" };
  const connected = enabled.filter((app) => app.status === "connected").length;
  if (!connected) return { label: feishuStatusText[enabled[0].status] ?? "未连接" };
  return connected === enabled.length ? { label: "已连接", tone: "ready" } : { label: "部分已连接" };
}

function CatalogPill({ label, tone }: CatalogStatus) {
  return <span className={`connector-pill ${tone ? "is-" + tone : ""}`}>{label}</span>;
}

interface BuiltinAppRow {
  id: "gmail" | "github" | "wecom" | "feishu";
  name: string;
  description: string;
  icon: ReactNode;
  status: CatalogStatus;
  count?: string;
  connected: boolean;
  action?: ReactNode;
  open(): void;
}

function CatalogRow({ item }: { item: BuiltinAppRow }) {
  const pillLabel = item.status.tone === "ready" && item.count ? item.count : item.status.label;
  if (item.connected) {
    return <div className="connector-row">
      <button type="button" className="connector-row-main" data-connector={item.id} onClick={item.open}>
        <span className="connector-row-icon">
          {item.icon}
          <i className={`connector-live-dot ${item.status.tone ? "is-" + item.status.tone : "is-muted"}`} aria-hidden="true"/>
        </span>
        <span className="connector-row-copy">
          <strong className="connector-row-name">{item.name}</strong>
          <span className="connector-row-desc" title={item.description}>{item.description}</span>
        </span>
        <span className="connector-row-end">
          <CatalogPill label={pillLabel} tone={item.status.tone}/>
          <ChevronRight className="connector-entry-arrow" size={16} aria-hidden="true"/>
        </span>
      </button>
    </div>;
  }
  return <div className="connector-row is-available">
    <button type="button" className="connector-row-main" data-connector={item.id} onClick={item.open}>
      <span className="connector-row-icon">{item.icon}</span>
      <span className="connector-row-copy">
        <strong className="connector-row-name">{item.name}</strong>
        <span className="connector-row-desc" title={item.description}>{item.description}</span>
      </span>
    </button>
    <div className="connector-row-action">
      {item.action ?? <button type="button" className="connector-connect-pill" onClick={item.open}>连接</button>}
    </div>
  </div>;
}

export function ConnectorsPage({ state, refresh }: { state: State; refresh(): Promise<void> }) {
  const groupsCache = useMemo<FeishuGroupCache>(() => new Map(), [state.sync.coreId, state.sync.bootId, state.sync.privacyEpoch]);
  const [view, setView] = useState<"catalog" | "gmail" | "github" | "mcp" | "feishu" | "wecom">(() => typeof location !== "undefined" && new URLSearchParams(location.search).get("settings") === "feishu" ? "feishu" : "catalog");
  const [feishuAppId, setFeishuAppId] = useState("");
  const [editing, setEditing] = useState<ConnectorView | "new" | null>(null);
  const [selectedId, setSelectedId] = useState("");
  const [managedAccount, setManagedAccount] = useState("");
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState<CatalogFilter>("all");
  const searchInput = useRef<HTMLInputElement>(null);
  const clearSearch = () => { setSearch(""); searchInput.current?.focus(); };
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [confirmRemove, setConfirmRemove] = useState("");
  const [monitorEditor, setMonitorEditor] = useState<{ connectorId: string; existing?: ConnectorMonitorView } | null>(null);
  const [webhookNote, setWebhookNote] = useState("");
  const modal = useRef<HTMLElement>(null);
  const page = useRef<HTMLDivElement>(null);
  const returnTo = useRef("gmail");
  const previousView = useRef(view);
  useEffect(() => {
    const back = (event: Event) => {
      if (!editing && !confirmRemove && !managedAccount && view === "catalog") return;
      event.stopImmediatePropagation();
      if (busy) return;
      if (editing) setEditing(null);
      else if (confirmRemove) setConfirmRemove("");
      else if (managedAccount) setManagedAccount("");
      else if (feishuAppId) setFeishuAppId("");
      else { setView("catalog"); setError(""); setNotice(""); }
    };
    window.addEventListener("nex-android-back", back, true);
    return () => window.removeEventListener("nex-android-back", back, true);
  }, [editing, confirmRemove, managedAccount, feishuAppId, view, busy]);
  useEffect(() => {
    if (previousView.current === view) return;
    previousView.current = view;
    const target = view === "catalog"
      ? [...(page.current?.querySelectorAll<HTMLElement>("[data-connector]") ?? [])].find((item) => item.dataset.connector === returnTo.current) ?? searchInput.current
      : page.current?.querySelector<HTMLElement>(".connector-profile-title");
    target?.focus({ preventScroll: true });
    page.current?.scrollIntoView({ block: "start" });
  }, [view]);
  useEffect(() => {
    if (!editing) return;
    const previous = document.activeElement as HTMLElement | null;
    const trap = (event: KeyboardEvent) => {
      if (event.key !== "Tab") return;
      const controls = [...(modal.current?.querySelectorAll<HTMLElement>('button:not(:disabled), input:not(:disabled), select:not(:disabled)') ?? [])];
      const first = controls[0], last = controls.at(-1);
      if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last?.focus(); }
      else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first?.focus(); }
    };
    document.addEventListener("keydown", trap);
    return () => { document.removeEventListener("keydown", trap); if (previous?.isConnected) previous.focus(); };
  }, [editing]);
  // Gmail 与 GitHub 各自成组；其余全部是通用 MCP 连接器。
  const accounts = (state.connectors ?? []).filter((item) => item.provider === "gmail");
  const githubAccounts = (state.connectors ?? []).filter((item) => item.provider === "github");
  const feishuApps = state.feishu?.apps ?? [];
  const connections = (state.connectors ?? []).filter((item) => item.provider === "mcp" && item.kind !== "feishu" && item.kind !== "wecom" && !feishuApps.some((app) => app.id === item.id));
  const feishuApp = feishuApps.find((app) => app.id === feishuAppId);
  const feishuNames = [...new Set(feishuApps.map((app) => app.botName).filter(Boolean))].join("、");
  const selected = connections.find((item) => item.id === selectedId);
  const gmailAvailable = state.connectorCatalog?.find((item) => item.id === "gmail")?.available === true;
  const githubAvailable = state.connectorCatalog?.find((item) => item.id === "github")?.available === true;
  const query = search.trim().toLowerCase();
  const wecomApps = state.wecom?.apps ?? [];
  const wecomNames = [...new Set(wecomApps.map(app => app.botName).filter(Boolean))].join("、");
  const showWecom = !!state.wecom && `企业微信 企微 wecom wework 机器人 群聊 ${wecomApps.map(app => [app.name, app.wecomBotId, app.botName].join(" ")).join(" ")}`.toLowerCase().includes(query);
  const wecomConnections = new Set(wecomApps.map(app => app.connection));
  const wecomLabel = wecomConnections.has("error") ? "连接异常" : wecomConnections.size > 1 && wecomConnections.has("connected") ? "部分已连接"
    : wecomConnections.has("idle") ? "未连接" : wecomStatus[wecomApps[0]?.connection] ?? "未连接";
  const showFeishu = `飞书 feishu lark 群聊 ${feishuNames} ${feishuApps.map((app) => `${app.name ?? ""} ${app.appId}`).join(" ")}`.toLowerCase().includes(query);
  const showGmail = `gmail google 邮箱 邮件 ${accounts.map((item) => item.account).join(" ")}`.toLowerCase().includes(query);
  const showGithub = `github 仓库 pr ci issue ${githubAccounts.map((item) => item.account).join(" ")}`.toLowerCase().includes(query);
  const otherConnections = connections.filter((item) => `自定义 mcp ${item.name} ${item.url}`.toLowerCase().includes(query));
  const tools = accounts[0]?.tools ?? gmailTools;
  const githubToolList = githubAccounts[0]?.tools ?? githubTools;
  const githubConnectorIds = new Set(githubAccounts.map((item) => item.id));
  const usableTools = new Set(gmailAvailable ? accounts.filter(ready).flatMap((item) => item.tools.map((tool) => tool.name)) : []);
  const usableGithubTools = new Set(githubAccounts.filter(ready).flatMap((item) => item.tools.map((tool) => tool.name)));
  const openDetail = (provider: "gmail" | "github" | "mcp" | "feishu" | "wecom", id = "") => {
    returnTo.current = provider === "mcp" ? id : provider;
    setView(provider); setSelectedId(id); setFeishuAppId(""); setManagedAccount(""); setConfirmRemove(""); setError(""); setNotice("");
  };
  const connected = async (id: string) => { setSelectedId(id); setConfirmRemove(""); await refresh(); setNotice("Gmail 已连接"); };
  const githubConnected = async (id: string) => { setSelectedId(id); setConfirmRemove(""); await refresh(); setNotice("GitHub 已连接"); };
  const allBuiltinApps: BuiltinAppRow[] = [
    {
      id: "gmail", name: "Gmail", icon: <ConnectorIcon gmail/>, description: "搜索和读取邮件",
      status: accountCatalogStatus(accounts, gmailAvailable),
      count: accounts.length ? `${accounts.length} 个账户` : undefined,
      connected: accounts.length > 0,
      action: !accounts.length && gmailAvailable
        ? <GmailConnect available={!busy} label="连接" variant="subtle" connected={connected}/>
        : !accounts.length && !gmailAvailable ? <CatalogPill label="暂不可用"/> : undefined,
      open: () => openDetail("gmail"),
    },
    {
      id: "github", name: "GitHub", icon: <ConnectorIcon github/>, description: "仓库、PR、CI 与 Issue",
      status: accountCatalogStatus(githubAccounts),
      count: githubAccounts.length ? `${githubAccounts.length} 个账户` : undefined,
      connected: githubAccounts.length > 0,
      action: !githubAccounts.length && githubAvailable
        ? <GithubConnect available={!busy} label="连接" variant="subtle" connected={githubConnected}/>
        : undefined,
      open: () => openDetail("github"),
    },
    ...(state.wecom ? [{
      id: "wecom" as const, name: "企业微信", icon: <WecomIcon/>, description: wecomNames || "接收和回复企业微信消息",
      status: { label: wecomLabel, tone: (wecomLabel === "已连接" ? "ready" : wecomLabel === "连接异常" ? "error" : undefined) as CatalogStatus["tone"] },
      count: wecomApps.length ? `${wecomApps.length} 个机器人` : undefined,
      connected: wecomApps.length > 0,
      open: () => openDetail("wecom"),
    }] : []),
    {
      id: "feishu", name: "飞书", icon: <FeishuLogo/>, description: feishuNames || "接收和回复飞书消息",
      status: feishuCatalogStatus(state.feishu),
      count: feishuApps.length ? `${feishuApps.length} 个应用` : undefined,
      connected: feishuApps.length > 0,
      open: () => openDetail("feishu"),
    },
  ];
  const visibleBuiltinIds = new Set([
    ...(showGmail ? ["gmail"] : []),
    ...(showGithub ? ["github"] : []),
    ...(showWecom ? ["wecom"] : []),
    ...(showFeishu ? ["feishu"] : []),
  ]);
  const matchedBuiltinApps = allBuiltinApps.filter((item) => visibleBuiltinIds.has(item.id));
  const connectedBuiltinApps = matchedBuiltinApps.filter((item) => item.connected);
  const availableBuiltinApps = matchedBuiltinApps.filter((item) => !item.connected);
  const totalCount = allBuiltinApps.length + connections.length;
  const connectedCount = allBuiltinApps.filter((item) => item.connected).length + connections.filter(ready).length;
  const mcpCount = connections.length;
  const showConnectedGroup = filter !== "mcp" && connectedBuiltinApps.length > 0;
  const showAvailableGroup = filter === "all" && availableBuiltinApps.length > 0;
  const filteredMcpConnections = filter === "connected" ? otherConnections.filter(ready) : otherConnections;
  const showMcpGroup = filter === "mcp" ? (!query || filteredMcpConnections.length > 0) : filteredMcpConnections.length > 0;
  const hasVisibleCatalogItems = showConnectedGroup || showAvailableGroup || filteredMcpConnections.length > 0;
  const action = async (key: string, operation: () => Promise<unknown>, success?: string) => {
    setBusy(key); setError(""); setNotice("");
    try { const result = await operation() as { warning?: string } | undefined; await refresh(); if (result?.warning || success) setNotice(result?.warning ?? success ?? ""); }
    catch (failure) { setError(userErrorText(failure, "操作失败，请重试")); await refresh().catch(() => {}); }
    finally { setBusy(""); }
  };
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault(); const form = event.currentTarget, values = Object.fromEntries(new FormData(form));
    const previous = editing && editing !== "new" ? editing : undefined;
    void action("save", async () => {
      const result = await api<{ id: string }>("connectors/save", { ...values, id: previous?.id, version: previous?.version, enabled: previous?.enabled ?? true, clearToken: values.clearToken === "on" });
      form.reset(); setEditing(null); openDetail("mcp", result.id);
    }, "已保存");
  };
  const ciModeLabel: Record<MonitorCiMode, string> = { default_branch: "仅默认分支", mine: "我的 PR", all: "全部 PR", off: "关闭" };
  const botName = (id: string) => String((state.bots ?? []).find((bot) => bot.id === id)?.name ?? id);
  const monitorSave = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault(); const form = event.currentTarget, values = Object.fromEntries(new FormData(form)) as Record<string, string>;
    const existing = monitorEditor?.existing;
    void action("monitor-save", async () => {
      const saved = await api<ConnectorMonitorView & { webhookSecret?: string; webhookPath?: string }>("connector-monitors/save", {
        id: existing?.id, version: existing?.version, connectorId: monitorEditor?.connectorId, name: values.name, botId: values.botId,
        repos: (values.repos ?? "").split(/[\s,]+/).filter(Boolean),
        ciMode: values.ciMode, delivery: values.delivery, intervalSeconds: Number(values.intervalSeconds),
        mutedRepos: (values.mutedRepos ?? "").split(/[\s,]+/).filter(Boolean), ignoreBranches: (values.ignoreBranches ?? "").split(/[\s,]+/).filter(Boolean),
        enableWebhook: values.webhook === "on", regenerateWebhookSecret: values.regenerate === "on",
      });
      form.reset(); setMonitorEditor(null);
      if (saved.webhookSecret) setWebhookNote(`Webhook 地址：${window.location.origin}${saved.webhookPath}
密钥（仅显示一次）：${saved.webhookSecret}`);
      else setWebhookNote("");
    }, "监视已保存");
  };
  const savePat = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault(); const form = event.currentTarget, values = Object.fromEntries(new FormData(form)) as { token?: string };
    if (!values.token) return;
    void action("pat", async () => {
      const saved = await api<{ id: string; version: number }>("connectors/save", { provider: "github", token: values.token });
      await api("connectors/test", { id: saved.id, version: saved.version });
      form.reset();
    }, "GitHub 已连接");
  };
  const remove = (item: ConnectorView) => <div className="connector-remove">{confirmRemove === item.id ? <><span>{item.provider === "gmail" ? "断开此邮箱？" : item.provider === "github" ? "断开此连接？" : "移除连接器？"}</span><div className="actions"><button className="danger-link" disabled={!!busy} onClick={() => void action("delete", async () => {
    const result = await api<{ warning?: string }>("connectors/delete", { id: item.id, version: item.version }); setConfirmRemove(""); setManagedAccount(""); if (item.provider === "mcp") setView("catalog"); return result;
  })}>{item.provider === "mcp" ? "确认移除" : "确认断开"}</button><button disabled={!!busy} onClick={() => setConfirmRemove("")}>取消</button></div></> : <button className="text-button danger-link" disabled={!!busy} onClick={() => setConfirmRemove(item.id)}><Trash2 size={14}/>{item.provider === "mcp" ? "移除连接器" : "断开连接"}</button>}</div>;
  const controls = (item: ConnectorView) => <>
    <div className="actions connector-account-actions"><button disabled={!!busy || (item.provider !== "mcp" && !item.hasToken)} onClick={() => void action("test", () => api("connectors/test", { id: item.id, version: item.version }), "连接成功")}>{busy === "test" ? <LoaderCircle className="spin" size={15}/> : <RefreshCw size={15}/>}测试连接</button><button disabled={!!busy} onClick={() => void action("toggle", () => api("connectors/toggle", { id: item.id, version: item.version, enabled: !item.enabled }))}>{item.enabled ? "停用" : "启用"}</button>{item.provider === "gmail" && <GmailConnect connector={{ id: item.id, version: item.version }} available={gmailAvailable && !busy} label="重新授权" variant="subtle" connected={connected}/>}{item.provider === "github" && <GithubConnect connector={{ id: item.id, version: item.version }} available={githubAvailable && !busy} label="重新授权" variant="subtle" connected={githubConnected}/>}</div>
    {remove(item)}
  </>;
  return <div className="connectors-page" ref={page}>
    {view !== "catalog" && <div className="connector-navigation">{view === "feishu" && feishuApp ? <button className="connector-back" onClick={() => setFeishuAppId("")}><ChevronLeft size={20}/>飞书</button> : <button className="connector-back" onClick={() => { setView("catalog"); setFeishuAppId(""); setError(""); setNotice(""); }}><ChevronLeft size={20}/>连接器</button>}</div>}
    {error && <div className="connector-feedback is-error" role="alert">{error}</div>}{notice && <div className="connector-feedback" role="status"><Check size={16}/>{notice}</div>}
    {view === "wecom" && <WecomCard state={state} refresh={refresh}/>}
    {view === "feishu" && (feishuApp ? <FeishuAppDetail key={feishuApp.id} app={feishuApp} bots={state.bots} cache={groupsCache} refresh={refresh}/> : <FeishuCard state={state} refresh={refresh} onOpenApp={setFeishuAppId}/>)}
    {view === "catalog" && <section className="connector-catalog" aria-labelledby="connector-directory-title">
      <div className="connector-catalog-heading">
        <h1 id="connector-directory-title">连接器</h1>
        <button type="button" className="primary connector-add-btn" onClick={() => { setEditing("new"); setError(""); }}><Plus size={15} aria-hidden="true"/>添加连接器</button>
      </div>
      <div className="connector-catalog-controls">
        <div className="connector-search" role="search">
          <Search size={16} aria-hidden="true"/>
          <input ref={searchInput} type="search" aria-label="搜索连接器" placeholder="搜索连接器" value={search} onChange={(event) => setSearch(event.target.value)}/>
          {search && <button type="button" onClick={clearSearch} aria-label="清除搜索"><X size={15}/></button>}
        </div>
        <div className="connector-filter-pills" role="tablist" aria-label="筛选连接器">
          {([
            ["all", "全部", totalCount],
            ["connected", "已连接", connectedCount],
            ["mcp", "自定义 MCP", mcpCount],
          ] as const).map(([key, label, count]) => (
            <button key={key} type="button" role="tab" aria-selected={filter === key}
              className={`connector-filter-pill ${filter === key ? "is-active" : ""}`}
              onClick={() => setFilter(key)}>
              {label}<span className="connector-filter-count">{count}</span>
            </button>
          ))}
        </div>
      </div>
      {showConnectedGroup && <section className="connector-directory-section" aria-labelledby="connector-connected-heading">
        <div className="connector-section-head">
          <h2 id="connector-connected-heading">已连接<span>{connectedBuiltinApps.length}</span></h2>
        </div>
        <div className="connector-group-card">
          {connectedBuiltinApps.map((item) => <CatalogRow key={item.id} item={item}/>)}
        </div>
      </section>}
      {showAvailableGroup && <section className="connector-directory-section" aria-labelledby="connector-apps-heading">
        <div className="connector-section-head">
          <h2 id="connector-apps-heading">{connectedBuiltinApps.length > 0 ? "可连接" : "应用"}<span>{availableBuiltinApps.length}</span></h2>
        </div>
        <div className="connector-group-card">
          {availableBuiltinApps.map((item) => <CatalogRow key={item.id} item={item}/>)}
        </div>
      </section>}
      {showMcpGroup && <section className="connector-directory-section" aria-labelledby="connector-mcp-heading">
        <div className="connector-section-head">
          <h2 id="connector-mcp-heading">自定义 MCP<span>{filteredMcpConnections.length}</span></h2>
          {filter !== "connected" && <button type="button" className="connector-section-add" onClick={() => { setEditing("new"); setError(""); }}><Plus size={13} aria-hidden="true"/>添加</button>}
        </div>
        {filteredMcpConnections.length > 0 ? <div className="connector-group-card">
          {filteredMcpConnections.map((item) => {
            const tone = ready(item) ? "ready" : item.enabled && item.error ? "error" : undefined;
            return <div className="connector-row" key={item.id}>
              <button type="button" className="connector-row-main" data-connector={item.id} onClick={() => openDetail("mcp", item.id)}>
                <span className="connector-row-icon">
                  <ConnectorIcon/>
                  <i className={`connector-live-dot ${tone ? "is-" + tone : "is-muted"}`} aria-hidden="true"/>
                </span>
                <span className="connector-row-copy">
                  <strong className="connector-row-name">{item.name}</strong>
                  <span className="connector-row-desc">{item.transport === "sse" ? "SSE" : "Streamable HTTP"}{item.checkedAt ? ` · ${item.tools.length} 个工具` : ""}</span>
                </span>
                <span className="connector-row-end">
                  <CatalogPill label={connectionStatus(item)} tone={tone}/>
                  <ChevronRight className="connector-entry-arrow" size={16} aria-hidden="true"/>
                </span>
              </button>
            </div>;
          })}
        </div> : <button type="button" className="connector-mcp-empty" onClick={() => { setEditing("new"); setError(""); }}>
          <Plus size={16} aria-hidden="true"/>
          <span><strong>添加自定义 MCP 连接器</strong><small>支持 Streamable HTTP 或 SSE 服务</small></span>
        </button>}
      </section>}
      {!hasVisibleCatalogItems && query && <div className="connector-no-results">
        <Search size={24} aria-hidden="true"/><p role="status">没有匹配的连接器</p><button type="button" className="text-button" onClick={clearSearch}>清除搜索</button>
      </div>}
      {!hasVisibleCatalogItems && !query && filter === "connected" && <div className="connector-no-results">
        <Plug size={24} aria-hidden="true"/><p role="status">暂无已连接的连接器</p><button type="button" className="text-button" onClick={() => setFilter("all")}>查看全部</button>
      </div>}
    </section>}
    {view === "gmail" && <section className="connector-detail connector-profile" aria-label="Gmail 连接器详情">
      <div className="connector-profile-heading"><ConnectorIcon gmail/><div><h2 className="connector-profile-title" tabIndex={-1}>Gmail</h2><span>Google</span></div></div>
      <p className="connector-profile-description">搜索、读取邮件与会话。</p>
      <section className="connector-profile-section" aria-labelledby="gmail-accounts-title"><h3 id="gmail-accounts-title">账户</h3><div className="connector-surface connector-accounts">
        {accounts.map((item) => <div className="connector-account" data-account={item.id} key={item.id}>
          <div className="connector-account-heading"><strong>{item.account}</strong><span className={`connection-status ${gmailAvailable && ready(item) ? "is-ready" : ""}`}>{gmailAvailable ? connectionStatus(item) : "暂不可用"}</span><button className="connector-account-menu" aria-label={`管理 ${item.account} 账户`} aria-expanded={managedAccount === item.id} aria-controls={`account-controls-${item.id}`} onClick={() => { setManagedAccount(managedAccount === item.id ? "" : item.id); setConfirmRemove(""); }}><MoreHorizontal size={20}/></button></div>
          {item.error && <p className="connector-account-error" role="alert">{item.error}</p>}
          <div className="connector-account-management" id={`account-controls-${item.id}`} hidden={managedAccount !== item.id}>{managedAccount === item.id && controls(item)}</div>
          {!item.hasToken && managedAccount !== item.id && <GmailConnect connector={{ id: item.id, version: item.version }} available={gmailAvailable && !busy} label="重新授权" variant="subtle" connected={connected}/>}
        </div>)}
        <div className={`connector-account-add ${accounts.length ? "" : "is-empty"}`}><GmailConnect available={gmailAvailable && !busy} label={accounts.length ? "添加其他账户" : "连接 Gmail"} variant={accounts.length ? "text" : "primary"} addAccount={accounts.length > 0} connected={connected}/>{!gmailAvailable && <span className="connector-unavailable">暂时无法连接</span>}</div>
      </div></section>
      <section className="connector-profile-section" aria-labelledby="gmail-tools-title"><h3 id="gmail-tools-title">工具</h3><details className="connector-surface connector-tool-disclosure"><summary><span>{accounts.length ? `可用 ${usableTools.size}/${tools.length} 个` : `${tools.length} 个工具`}</span><ChevronDown size={18}/></summary><div className="connector-capabilities">{tools.map((tool) => <div key={tool.name}><span><strong>{toolLabel(tool.name)}</strong><small>{gmailTools.find((entry) => entry.name === tool.name)?.description ?? tool.description}</small></span>{usableTools.has(tool.name) && <Check size={17} aria-label="可用"/>}</div>)}</div></details></section>
      <section className="connector-profile-section" aria-labelledby="gmail-app-title"><h3 id="gmail-app-title">应用 <span>1</span></h3><div className="connector-surface connector-app-row"><Plug size={22}/><div><strong>Gmail</strong><span>连接器</span></div></div></section>
      <section className="connector-profile-section" aria-labelledby="gmail-info-title"><h3 id="gmail-info-title">信息</h3><dl className="connector-surface connector-information"><div><dt>服务提供方</dt><dd>Google</dd></div><div><dt>访问权限</dt><dd>只读</dd></div><div><dt>类别</dt><dd>邮件</dd></div></dl></section>
    </section>}
    {view === "github" && <section className="connector-detail connector-profile" aria-label="GitHub 连接器详情">
      <div className="connector-profile-heading"><ConnectorIcon github/><div><h2 className="connector-profile-title" tabIndex={-1}>GitHub</h2><span>github.com</span></div></div>
      <p className="connector-profile-description">仓库、PR、CI 与 issue。</p>
      <section className="connector-profile-section" aria-labelledby="github-accounts-title"><h3 id="github-accounts-title">账户</h3><div className="connector-surface connector-accounts">
        {githubAccounts.map((item) => <div className="connector-account" data-account={item.id} key={item.id}>
          <div className="connector-account-heading"><strong>{item.account ?? "令牌连接"}</strong><span className={`connection-status ${ready(item) ? "is-ready" : ""}`}>{connectionStatus(item)}</span><button className="connector-account-menu" aria-label={`管理 ${item.account ?? "令牌"} 账户`} aria-expanded={managedAccount === item.id} aria-controls={`account-controls-${item.id}`} onClick={() => { setManagedAccount(managedAccount === item.id ? "" : item.id); setConfirmRemove(""); }}><MoreHorizontal size={20}/></button></div>
          {item.error && <p className="connector-account-error" role="alert">{item.error}</p>}
          <div className="connector-account-management" id={`account-controls-${item.id}`} hidden={managedAccount !== item.id}>{managedAccount === item.id && controls(item)}</div>
          {!item.hasToken && managedAccount !== item.id && <GithubConnect connector={{ id: item.id, version: item.version }} available={githubAvailable && !busy} label="重新授权" variant="subtle" connected={githubConnected}/>}
        </div>)}
        <div className={`connector-account-add ${githubAccounts.length ? "" : "is-empty"}`}>
          <GithubConnect available={githubAvailable && !busy} label={githubAccounts.length ? "添加其他账户" : "连接 GitHub"} variant={githubAccounts.length ? "text" : "primary"} addAccount={githubAccounts.length > 0} connected={githubConnected}/>
          <form className="connector-pat" onSubmit={savePat}><input name="token" type="password" autoComplete="new-password" placeholder="或粘贴个人令牌（PAT）" required/><button disabled={!!busy}>{busy === "pat" ? "连接中…" : "用令牌连接"}</button></form>
        </div>
      </div></section>
      <section className="connector-profile-section" aria-labelledby="github-tools-title"><h3 id="github-tools-title">工具</h3><details className="connector-surface connector-tool-disclosure"><summary><span>{githubAccounts.length ? `可用 ${usableGithubTools.size}/${githubToolList.length} 个` : `${githubToolList.length} 个工具`}</span><ChevronDown size={18}/></summary><div className="connector-capabilities">{githubToolList.map((tool) => <div key={tool.name}><span><strong>{toolLabel(tool.name)}</strong><small>{githubTools.find((entry) => entry.name === tool.name)?.description ?? tool.description}</small></span>{usableGithubTools.has(tool.name) && <Check size={17} aria-label="可用"/>}</div>)}</div></details></section>
      <section className="connector-profile-section" aria-labelledby="github-monitors-title"><h3 id="github-monitors-title">监视</h3><div className="connector-surface connector-monitors">
        {(state.connectorMonitors ?? []).filter((monitor) => githubConnectorIds.has(monitor.connectorId)).map((monitor) => <div className="connector-account" data-monitor={monitor.id} key={monitor.id}>
          <div className="connector-account-heading"><strong>{monitor.name}</strong><span className={`connection-status ${monitor.enabled && !monitor.lastError ? "is-ready" : ""}`}>{monitor.enabled ? "已启用" : "已停用"}</span><button className="connector-account-menu" aria-label={`管理监视 ${monitor.name}`} aria-expanded={managedAccount === monitor.id} aria-controls={`monitor-controls-${monitor.id}`} onClick={() => { setManagedAccount(managedAccount === monitor.id ? "" : monitor.id); setConfirmRemove(""); }}><MoreHorizontal size={20}/></button></div>
          <p className="connector-monitor-copy">{monitor.repos.join("、")}</p>
          <p className="connector-monitor-copy">{ciModeLabel[monitor.ciMode]} · {monitor.delivery === "task" ? `任务 → ${botName(monitor.botId)}` : `通知 → ${botName(monitor.botId)}`} · 每 {Math.round(monitor.intervalSeconds / 60)} 分钟{monitor.webhookConfigured ? " · Webhook 已配置" : ""}</p>
          {monitor.lastError && <p className="connector-account-error" role="alert">{monitor.lastError}</p>}
          <div className="connector-account-management" id={`monitor-controls-${monitor.id}`} hidden={managedAccount !== monitor.id}>{managedAccount === monitor.id && <div className="actions connector-account-actions"><button disabled={!!busy} onClick={() => void action("monitor-toggle", () => api("connector-monitors/toggle", { id: monitor.id, version: monitor.version, enabled: !monitor.enabled }))}>{monitor.enabled ? "停用" : "启用"}</button><button disabled={!!busy} onClick={() => setMonitorEditor({ connectorId: monitor.connectorId, existing: monitor })}>编辑</button>{confirmRemove === monitor.id ? <><span>删除此监视？</span><button className="danger-link" disabled={!!busy} onClick={() => void action("monitor-delete", () => api("connector-monitors/delete", { id: monitor.id, version: monitor.version }))}>{busy === "monitor-delete" ? "删除中…" : "确认删除"}</button><button disabled={!!busy} onClick={() => setConfirmRemove("")}>取消</button></> : <button className="text-button danger-link" disabled={!!busy} onClick={() => setConfirmRemove(monitor.id)}><Trash2 size={14}/>删除监视</button>}</div>}</div>
        </div>)}
        {!githubAccounts.length && <p className="empty-small">先连接 GitHub 账户，再添加监视。</p>}
        {githubAccounts.length > 0 && <div className={`connector-account-add ${(state.connectorMonitors ?? []).length ? "" : "is-empty"}`}><button className="text-button" disabled={!!busy} onClick={() => setMonitorEditor({ connectorId: githubAccounts[0].id })}><Plus size={15}/>添加监视</button></div>}
      </div></section>
    </section>}
    {view === "mcp" && selected && <section className="connector-detail connector-profile connector-mcp-detail" aria-label="连接器详情"><div className="connector-profile-heading"><ConnectorIcon/><div><h2 className="connector-profile-title" tabIndex={-1}>{selected.name}</h2><span className={`connection-status ${ready(selected) ? "is-ready" : ""}`}>{connectionStatus(selected)}</span></div><button className="text-button" disabled={!!busy} onClick={() => setEditing(selected)}>编辑</button></div>
      <dl className="connection-meta"><div><dt>服务地址</dt><dd>{selected.url}</dd></div><div><dt>认证</dt><dd>{selected.hasToken ? "Bearer Token · 已加密保存" : "无需令牌"}</dd></div><div><dt>传输方式</dt><dd>{selected.transport === "sse" ? "SSE" : "Streamable HTTP"}</dd></div></dl>
      <div className="connector-mcp-controls">{controls(selected)}</div>
      {selected.error && <p className="connector-feedback is-error">{selected.error}</p>}
      <div className="detail-section-title"><h3>工具目录</h3><span>{selected.tools.length}</span></div><div className="connector-tools">{selected.tools.map((tool) => <details key={tool.name}><summary><span><strong>{tool.name}</strong><small>{tool.description || "服务未提供工具说明"}</small></span><ChevronRight size={15}/></summary><pre>{JSON.stringify(tool.inputSchema, null, 2)}</pre></details>)}{!selected.tools.length && <p className="empty-small">测试连接后，工具会显示在这里。</p>}</div>
    </section>}
    {webhookNote && <div className="modal-backdrop" onKeyDown={(event) => { if (event.key === "Escape") setWebhookNote(""); }}><section className="modal connector-modal" role="dialog" aria-modal="true" aria-labelledby="webhook-title"><div className="modal-heading"><h2 id="webhook-title">把 Webhook 配置到 GitHub</h2><button className="icon-button" aria-label="关闭" onClick={() => setWebhookNote("")}><X size={18}/></button></div><p className="muted">在仓库（或组织）Settings → Webhooks 中添加，Content type 选 application/json，事件按需勾选。</p><pre className="connector-webhook-note">{webhookNote}</pre><div className="actions"><button className="primary" onClick={() => setWebhookNote("")}>知道了</button></div></section></div>}
    {monitorEditor && <div className="modal-backdrop" onKeyDown={(event) => { if (event.key === "Escape" && !busy) setMonitorEditor(null); }}><section ref={modal} className="modal connector-modal" role="dialog" aria-modal="true" aria-labelledby="monitor-title"><div className="modal-heading"><h2 id="monitor-title">{monitorEditor.existing ? "编辑监视" : "添加监视"}</h2><button className="icon-button" disabled={!!busy} aria-label="关闭监视编辑" onClick={() => setMonitorEditor(null)}><X size={18}/></button></div>{error && <p role="alert" className="connector-feedback is-error">{error}</p>}<form onSubmit={monitorSave}>
      <label className="field">名称<input name="name" autoFocus required maxLength={80} defaultValue={monitorEditor.existing?.name ?? "GitHub 监视"}/></label>
      <label className="field">仓库（每行一个 owner/name）<textarea name="repos" required rows={3} defaultValue={(monitorEditor.existing?.repos ?? []).join("\n")} placeholder={"owner/repo"}/></label>
      <label className="field">CI 提醒范围<Select name="ciMode" defaultValue={monitorEditor.existing?.ciMode ?? "mine"} options={[
        { value: "mine", label: "我的 PR" }, { value: "default_branch", label: "仅默认分支" },
        { value: "all", label: "全部 PR" }, { value: "off", label: "关闭" },
      ]}/></label>
      <div className="field"><span>投递方式</span><FormSegmented className="field-seg" name="delivery" label="投递方式" defaultValue={monitorEditor.existing?.delivery ?? "notify"} options={DELIVERY_OPTIONS}/></div>
      <label className="field">投递目标助手<Select name="botId" required defaultValue={monitorEditor.existing?.botId}
        options={(state.bots ?? []).map(bot => ({ value: String(bot.id), label: String(bot.name) }))}/></label>
      <label className="field">轮询间隔<Select name="intervalSeconds" defaultValue={String(monitorEditor.existing?.intervalSeconds ?? 300)} options={[
        { value: "60", label: "1 分钟" }, { value: "300", label: "5 分钟" }, { value: "900", label: "15 分钟" },
        { value: "1800", label: "30 分钟" }, { value: "3600", label: "1 小时" },
      ]}/></label>
      <label className="field">忽略分支（可选，逗号分隔，支持 *）<input name="ignoreBranches" defaultValue={(monitorEditor.existing?.ignoreBranches ?? []).join(", ")} placeholder="train/*, gh-readonly-queue/*"/></label>
      <label className="field">静音仓库（可选，逗号分隔）<input name="mutedRepos" defaultValue={(monitorEditor.existing?.mutedRepos ?? []).join(", ")} placeholder="owner/repo"/></label>
      {!monitorEditor.existing && <label className="check-field"><input name="webhook" type="checkbox"/>同时生成 Webhook（实时推送，在仓库 Settings 里配置）</label>}
      {monitorEditor.existing?.webhookConfigured && <label className="check-field"><input name="regenerate" type="checkbox"/>重新生成 Webhook 密钥</label>}
      <div className="actions"><button className="primary" disabled={!!busy}>{busy === "monitor-save" ? "保存中…" : "保存监视"}</button><button type="button" disabled={!!busy} onClick={() => setMonitorEditor(null)}>取消</button></div></form></section></div>}
    {editing && <div className="modal-backdrop" onKeyDown={(event) => { if (event.key === "Escape" && !busy) setEditing(null); }}><section ref={modal} className="modal connector-modal" role="dialog" aria-modal="true" aria-labelledby="connector-title"><div className="modal-heading"><h2 id="connector-title">{editing === "new" ? "添加连接器" : "编辑连接器"}</h2><button className="icon-button" disabled={!!busy} aria-label="关闭连接器编辑" onClick={() => setEditing(null)}><X size={18}/></button></div>{error && <p role="alert" className="connector-feedback is-error">{error}</p>}<form onSubmit={save}><label className="field">名称<input name="name" autoFocus required maxLength={80} defaultValue={editing === "new" ? "" : editing.name} placeholder="例如：团队知识库"/></label><label className="field">MCP 服务地址<input name="url" type="url" required defaultValue={editing === "new" ? "" : editing.url} placeholder="https://example.com/mcp"/></label><div className="field"><span>传输方式</span><FormSegmented className="field-seg" name="transport" label="传输方式" defaultValue={editing === "new" ? "http" : editing.transport} options={TRANSPORT_OPTIONS}/></div><label className="field">Bearer Token（选填）<input name="token" type="password" autoComplete="new-password" placeholder={editing !== "new" && editing.hasToken ? "留空保留原令牌；更换地址时需重新填写" : "服务无需认证时留空"}/></label>{editing !== "new" && editing.hasToken && <label className="check-field"><input name="clearToken" type="checkbox"/>清除已保存的令牌</label>}<p className="muted">地址由后端 Core 访问。本机地址指后端所在的电脑。</p><div className="actions"><button className="primary" disabled={!!busy}>{busy === "save" ? "保存中…" : "保存连接器"}</button><button type="button" disabled={!!busy} onClick={() => setEditing(null)}>取消</button></div></form></section></div>}
  </div>;
}
