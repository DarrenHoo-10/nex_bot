import { DailyPanelToggle } from "./todo/TodoSurfaces";
import { lazy, Suspense, useEffect, useId, useRef, useState, type ReactNode } from "react";
import { Switch } from "./ui";
import { AccountControls, AccountDeletion, useAccount } from "./auth";
import { AccountMethods } from "./AccountMethods";
import { BarChart3, BookOpen, ChevronRight, Cpu, Globe, Info, KeyRound, Laptop, Lock, Network, Plug, SlidersHorizontal, Smartphone, UserRound, UsersRound } from "lucide-react";
import { AboutSettings } from "./AboutSettings";
import { api, desktop, type State } from "./api";
import { Devices } from "./DevicesPanel";
import { ConnectorsPage } from "./ConnectorsPage";
import { LibraryFontSize, LibraryPreferences } from "./LibraryPreferences";
import { ModelSettingsPanels } from "./ModelSettings";
import { SecretsSettings } from './SecretsSettings';
import { Confirm, SETTINGS_CATEGORY_LABELS, type SettingsCategory } from "./panel-controls";
export type { SettingsCategory } from "./panel-controls";
import { setCompanionsEnabled, useCompanionsEnabled } from "./components/PixelCompanions";
import type { ThemePreference } from "./components/WorkspaceAccount";
import { eventOrigin, SegmentedControl } from "./ui/motion";
import { disableNotifications, enableNotifications, notificationsEnabled, notificationsSupported } from "./cli-agents/notifications";

const TeamSettings = lazy(() => import("./cli-agents/TeamSettings").then(module => ({ default: module.TeamSettings })));
const StatsDashboard = lazy(() => import("./cli-agents/StatsDashboard").then(module => ({ default: module.StatsDashboard })));
const AgyRotateSettings = lazy(() => import("./AgyRotateSettings").then(module => ({ default: module.AgyRotateSettings })));

const THEME_OPTIONS = [
  { value: "system", label: "跟随系统" },
  { value: "light", label: "浅色" },
  { value: "dark", label: "深色" },
] as const;

const GENERAL_COMPANION_PREVIEW = ["apricot", "iris", "petal", "slate"] as const;
const DEFAULT_MAX_CLIENT_SESSIONS = 10;

function deviceIcon(name: string) {
  const lower = name.toLowerCase();
  if (/\b(?:android|iphone|ipad|ios|mobile|phone|pixel|huawei|xiaomi|redmi|honor|oppo|vivo|oneplus|samsung)\b|手机/.test(lower)) {
    return Smartphone;
  }
  if (/\b(?:browser|chrome|safari|firefox|edge|web)\b|浏览器/.test(lower)) {
    return Globe;
  }
  return Laptop;
}

export function SettingsPage({ state, openMemories, run, category, onCategory, mobileDetail = true, hideStatsNav = false, statsFocusDate, statsFocusNonce, secretFocusItemId, secretFocusNonce, theme, onTheme, refresh, setDialog, closeDialog }: { state: State; openMemories: (id?: string) => void; run: (fn: () => Promise<unknown>) => Promise<void>; category: SettingsCategory; onCategory: (category: SettingsCategory) => void; mobileDetail?: boolean; hideStatsNav?: boolean; statsFocusDate?: string | null; statsFocusNonce?: number; secretFocusItemId?: string | null; secretFocusNonce?: number; theme?: ThemePreference; onTheme?: (next: ThemePreference, origin?: { x: number; y: number }) => void; refresh: () => Promise<void>; setDialog: (node: ReactNode) => void; closeDialog: () => void }) {
  const sectionId = useId();
  const [visitedTeam, setVisitedTeam] = useState(false);
  const [visitedAgyRotate, setVisitedAgyRotate] = useState(false);
  useEffect(() => { if (category === "team") setVisitedTeam(true); }, [category]);
  useEffect(() => { if (category === "agyRotate") setVisitedAgyRotate(true); }, [category]);
  const pageRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (pageRef.current) pageRef.current.scrollTop = 0;
  }, [category, mobileDetail]);
  const categories: Array<{ id: SettingsCategory; label: string; icon: typeof UserRound }> = [
    { id: "general", label: SETTINGS_CATEGORY_LABELS.general, icon: SlidersHorizontal },
    { id: "account", label: SETTINGS_CATEGORY_LABELS.account, icon: UserRound },
    { id: "model", label: SETTINGS_CATEGORY_LABELS.model, icon: KeyRound },
    { id: "library", label: SETTINGS_CATEGORY_LABELS.library, icon: BookOpen },
    { id: "secrets", label: SETTINGS_CATEGORY_LABELS.secrets, icon: Lock },
    { id: "connectors", label: SETTINGS_CATEGORY_LABELS.connectors, icon: Plug },
    { id: "devices", label: SETTINGS_CATEGORY_LABELS.devices, icon: Cpu },
    { id: "agyRotate", label: SETTINGS_CATEGORY_LABELS.agyRotate, icon: UsersRound },
    { id: "team", label: SETTINGS_CATEGORY_LABELS.team, icon: Network },
    { id: "stats", label: SETTINGS_CATEGORY_LABELS.stats, icon: BarChart3 },
    { id: "about", label: SETTINGS_CATEGORY_LABELS.about, icon: Info },
  ];
  return <div ref={pageRef} className="preferences-page" data-mobile-view={mobileDetail ? "detail" : "index"}>
    <h1 className="sr-only">设置</h1>
    <div className="preferences-layout">
      <nav className="preferences-nav" aria-label="设置分类">
        <div className="preferences-nav-title" aria-hidden="true">设置</div>
        {categories.filter(({ id }) => !hideStatsNav || id !== "stats").map(({ id, label, icon: Icon }) => <button key={id} type="button" aria-current={category === id ? "page" : undefined} aria-controls={`${sectionId}-${id}`} onClick={() => onCategory(id)}>
          <span className="preferences-nav-icon" aria-hidden="true"><Icon size={17}/></span>
          <span className="preferences-nav-label">{label}</span>
          <ChevronRight size={16} className="preferences-nav-chevron" aria-hidden="true"/>
        </button>)}
      </nav>
      <div className="preferences-content">
        <section id={`${sectionId}-general`} hidden={category !== "general"} aria-label="通用" className="preferences-panel preferences-panel-general">
          <div className="preferences-panel-heading"><h2>通用</h2></div>
          <GeneralSettingsPanel state={state} theme={theme} onTheme={onTheme} refresh={refresh}/>
        </section>
        <section id={`${sectionId}-account`} hidden={category !== "account"} aria-label="账号与登录设备" className="preferences-panel preferences-panel-account">
          <div className="preferences-panel-heading"><h2>账号与登录设备</h2></div>
          <AccountControls/>
          {category === "account" && <AccountMethods/>}
          <ClientSessions cursor={state.sync.cursor} run={run} setDialog={setDialog} closeDialog={closeDialog}/>
          <AccountDeletion/>
        </section>
        <ModelSettingsPanels state={state} refresh={refresh} sectionId={sectionId} category={category}/>
        <section id={`${sectionId}-library`} hidden={category !== "library"} aria-label="知识库" className="preferences-panel">
          <div className="preferences-panel-heading"><h2>知识库</h2></div>
          {category === "library" && <LibraryPreferences state={state} openMemories={openMemories}/>}
        </section>
        <section id={`${sectionId}-secrets`} hidden={category !== "secrets"} aria-label="密钥" className="preferences-panel">
          <div className="preferences-panel-heading"><h2>密钥</h2></div>
          <SecretsSettings active={category === "secrets"} focusItemId={secretFocusItemId} focusNonce={secretFocusNonce} setDialog={setDialog} closeDialog={closeDialog}/>
        </section>
        <section id={`${sectionId}-connectors`} hidden={category !== "connectors"} aria-label="连接器" className="preferences-panel">
          <ConnectorsPage state={state} refresh={refresh}/>
        </section>
        <section id={`${sectionId}-devices`} hidden={category !== "devices"} aria-label="设备" className="preferences-panel">
          <Devices state={state} run={run} setDialog={setDialog} closeDialog={closeDialog} active={category === "devices"}/>
        </section>
        <section id={`${sectionId}-agyRotate`} hidden={category !== "agyRotate"} aria-label="AGY 账号池" className="preferences-panel">
          {(visitedAgyRotate || category === "agyRotate") && <Suspense fallback={null}><AgyRotateSettings active={category === "agyRotate"} onOpenTeam={() => onCategory("team")}/></Suspense>}
        </section>
        <section id={`${sectionId}-team`} hidden={category !== "team"} aria-label="协作" className="preferences-panel">
          {(visitedTeam || category === "team") && <Suspense fallback={null}><TeamSettings active={category === "team"}/></Suspense>}
        </section>
        <section id={`${sectionId}-stats`} hidden={category !== "stats"} aria-label="用量统计" className="preferences-panel preferences-panel-stats">
          {category === "stats" && mobileDetail && <Suspense fallback={null}><StatsDashboard embedded focusDate={statsFocusDate} focusNonce={statsFocusNonce}/></Suspense>}
        </section>
        <section id={`${sectionId}-about`} hidden={category !== "about"} aria-label="关于" className="preferences-panel">
          <AboutSettings/>
        </section>
      </div>
    </div>
  </div>;
}

function GeneralSettingsPanel({ state, theme, onTheme, refresh }: { state: State; theme?: ThemePreference; onTheme?: (next: ThemePreference, origin?: { x: number; y: number }) => void; refresh: () => Promise<void> }) {
  const isAndroid = desktop?.platform === "android";
  const companionsEnabled = useCompanionsEnabled();
  const notifySupported = notificationsSupported();
  const [notifyOn, setNotifyOn] = useState(() => notificationsEnabled());
  const [notifyHint, setNotifyHint] = useState("");
  const [notifyPending, setNotifyPending] = useState(false);

  const toggleNotify = async (next: boolean) => {
    setNotifyHint("");
    if (!next) {
      disableNotifications();
      setNotifyOn(false);
      return;
    }
    setNotifyPending(true);
    try {
      const granted = await enableNotifications();
      setNotifyOn(granted);
      if (!granted) setNotifyHint("浏览器未允许通知权限，请在系统或浏览器设置中开启");
    } finally {
      setNotifyPending(false);
    }
  };

  return (
    <div className="pref-groups">
      <div className="pref-group">
        <h3 className="pref-group-label">外观与界面</h3>
        <div className="pref-card">
          {theme && onTheme ? (
            <div className="pref-row pref-row-theme">
              <div className="pref-copy">
                <strong>外观</strong>
              </div>
              <SegmentedControl
                label="外观"
                options={THEME_OPTIONS}
                value={theme}
                onChange={(value, event) => onTheme(value, eventOrigin(event))}
              />
            </div>
          ) : null}
          <LibraryFontSize/>
          <div className="pref-row">
            <div className="pref-copy">
              <strong>输入框桌宠</strong>
            </div>
            <div className="pref-row-right">
              <span className="pref-mini-pets" data-off={!companionsEnabled || undefined} aria-hidden="true">
                {GENERAL_COMPANION_PREVIEW.map((id) => (
                  <img key={id} src={`/companions/plush/${id}.webp`} alt="" draggable={false}/>
                ))}
              </span>
              <Switch
                aria-label="输入框桌宠"
                checked={companionsEnabled}
                onChange={(event) => setCompanionsEnabled(event.target.checked)}
              />
            </div>
          </div>
        </div>
      </div>

      {(!isAndroid || state.todoSummary) ? (
        <div className="pref-group">
          <h3 className="pref-group-label">{isAndroid ? "工作区" : "工作区与通知"}</h3>
          <div className="pref-card">
            {state.todoSummary ? (
              <div className="pref-row pref-row-todo">
                <div className="pref-copy">
                  <strong>今日待办</strong>
                </div>
                <DailyPanelToggle enabled={state.todoSummary.dailyPanelEnabled} refresh={refresh} asSwitch/>
              </div>
            ) : null}
            {!isAndroid ? (
              <div className="pref-row">
                <div className="pref-copy">
                  <strong>会话通知</strong>
                  {!notifySupported ? <small>当前环境不支持系统通知</small> : notifyHint ? <small>{notifyHint}</small> : null}
                </div>
                <Switch
                  aria-label="会话通知"
                  checked={notifyOn}
                  disabled={!notifySupported || notifyPending}
                  onChange={(event) => void toggleNotify(event.target.checked)}
                />
              </div>
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}

function ClientSessions({ cursor, run, setDialog, closeDialog }: { cursor: number; run: (fn: () => Promise<unknown>) => Promise<void>; setDialog: (node: ReactNode) => void; closeDialog: () => void }) {
  const { status } = useAccount();
  const [sessions, setSessions] = useState<Array<{ session_id: string; name: string; last_seen_at?: number; expires_at: number; revoked_at: number | null }>>([]);
  const [currentId, setCurrentId] = useState<string>();
  const [maxSessions, setMaxSessions] = useState<number>(DEFAULT_MAX_CLIENT_SESSIONS);
  const [loadError, setLoadError] = useState(false), [loaded, setLoaded] = useState(false);
  const [pendingId, setPendingId] = useState<string>();
  useEffect(() => {
    let current = true;
    void api<{ sessions: typeof sessions; currentSessionId?: string; maxSessions?: number }>("clients").then((result) => {
      if (current) {
        setSessions(result.sessions.filter((s) => !s.revoked_at && s.expires_at > Date.now()));
        setCurrentId(result.currentSessionId ?? status?.sessionId);
        if (typeof result.maxSessions === "number" && result.maxSessions > 0) setMaxSessions(result.maxSessions);
        setLoaded(true); setLoadError(false);
      }
    }).catch(() => { if (current) { setLoaded(true); setLoadError(true); } });
    return () => { current = false; };
  }, [cursor, status?.sessionId]);
  const activeCurrentId = currentId ?? status?.sessionId;
  const ordered = [...sessions].sort((a, b) =>
    Number(b.session_id === activeCurrentId) - Number(a.session_id === activeCurrentId)
    || (b.last_seen_at ?? b.expires_at) - (a.last_seen_at ?? a.expires_at));
  return <section className="preferences-section">
    <div className="preferences-section-heading"><h3>登录设备</h3>{loaded && !loadError && <span className="preferences-status">{ordered.length} / {maxSessions}</span>}</div>

    {!loaded && <p className="preferences-description" role="status">正在加载登录设备…</p>}
    {loadError && <p className="preferences-notice" role="alert">登录设备暂时无法加载，请稍后重新打开设置。</p>}
    {loaded && !loadError && !ordered.length && <p className="preferences-description">暂无其他有效登录。</p>}
    <div className="ds-session-list">
      {ordered.map((session) => {
        const isCurrent = session.session_id === activeCurrentId;
        const DeviceIcon = deviceIcon(session.name);
        const label = session.name || "未命名设备";
        return <div className={`ds-session-item ${isCurrent ? "is-current" : ""}`} key={session.session_id}>
          <DeviceIcon size={18} aria-hidden="true"/>
          <div className="ds-session-meta">
            <strong>
              <span>{label}</span>
              {isCurrent ? <i className="ds-current-pill">当前设备</i> : null}
            </strong>
            <small className="muted">到期时间：{new Date(session.expires_at).toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })}</small>
          </div>
          {!isCurrent ? <button type="button" className="ds-session-revoke" disabled={!!pendingId} onClick={() => setDialog(
            <Confirm title="撤销该设备的登录？" detail={`撤销后「${label}」需要重新登录。`} onClose={closeDialog} onConfirm={async () => {
              closeDialog();
              setPendingId(session.session_id);
              await run(() => api("clients/revoke", { sessionId: session.session_id })).finally(() => setPendingId(undefined));
            }}/>
          )}>{pendingId === session.session_id ? "撤销中…" : "撤销登录"}</button> : null}
        </div>;
      })}
    </div>
  </section>;
}
export { Devices } from "./DevicesPanel";
