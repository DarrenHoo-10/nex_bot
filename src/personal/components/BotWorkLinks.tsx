import { useCallback, useEffect, useId, useRef, useState, type FormEvent } from "react";
import { X } from "lucide-react";
import { userErrorText } from "../../lib/http-errors";
import { api } from "../api";
import { ConfirmDialog } from "../ui/Dialog";
import { ENGINE_LABEL, folderLabel, sessionStatusLabel, sessionTone } from "../cli-agents/session-model";
import { isAbsoluteCwd, parseCliKey, type CliEngine } from "../../../shared/cli-agents";

export interface BotProject { id: string; deviceId: string; cwd: string; label: string; deviceName?: string }
export type BotDispatchStatus = "running" | "reviewing" | "accepted" | "needs_user" | "cancelled";
export interface BotDispatch { id: string; title: string; status: BotDispatchStatus; reworkCount: number; question?: string | null }
export type BotSessionState = "running" | "waiting" | "idle" | "stopped";
export interface BotLinkedSession {
  key: string; deviceId: string; engine: string; title: string; cwd: string;
  state: BotSessionState; online: boolean; lastActivityAt: number;
  origin: "started" | "linked" | "assigned" | "project";
  gone?: boolean;
  dispatch?: BotDispatch | null;
}
export interface BotCandidateSession { key: string; deviceId: string; engine: string; title: string; cwd: string; state: string; online: boolean; lastActivityAt: number }
export interface BotLinks {
  projects: BotProject[];
  sessions: BotLinkedSession[];
  candidates: BotCandidateSession[];
  devices?: { id: string; name: string; online: boolean }[];
}

/** Rework stops at this many rounds (Core enforces it; the badge shows n/2). */
const REWORK_LIMIT = 2;
const POLL_MS = 10_000;

export type BotLinkTone = "running" | "attention" | "muted";
/** Gone links take precedence over any last known dispatch or session state. */
export function sessionBadge(session: Pick<BotLinkedSession, "state" | "online" | "dispatch" | "gone">): { label: string; tone: BotLinkTone } {
  if (session.gone) return { label: "已失效", tone: "muted" };
  const dispatch = session.dispatch;
  if (dispatch?.status === "running") return { label: dispatch.reworkCount > 0 ? `返工 ${dispatch.reworkCount}/${REWORK_LIMIT}` : "派活中", tone: "running" };
  if (dispatch?.status === "reviewing") return { label: "待验收", tone: "attention" };
  if (dispatch?.status === "needs_user") return { label: "待你决定", tone: "attention" };
  const tone = sessionTone(session);
  return { label: sessionStatusLabel(session), tone: tone === "running" ? "running" : tone === "waiting" ? "attention" : "muted" };
}

const engineLabel = (engine: string) => ENGINE_LABEL[engine as CliEngine] ?? engine;
function sessionTitle(session: Pick<BotLinkedSession, "title" | "cwd" | "key" | "engine" | "gone">) {
  const title = session.title?.trim();
  if (title) return title;
  if (session.gone) return engineLabel(parseCliKey(session.key)?.engine ?? session.engine);
  return session.cwd ? folderLabel(session.cwd) : session.key;
}

function normalize(value: Partial<BotLinks> | null | undefined): BotLinks {
  return {
    projects: Array.isArray(value?.projects) ? value.projects : [],
    sessions: Array.isArray(value?.sessions) ? value.sessions : [],
    candidates: Array.isArray(value?.candidates) ? value.candidates : [],
    devices: Array.isArray(value?.devices) ? value.devices : undefined,
  };
}

interface ProjectDraft { deviceId: string; cwd: string; label: string; error?: string }

export interface BotWorkLinksProps {
  botId: string;
  /** Refreshes the app state after a change (bots[].projects, the sidebar). */
  onChanged(): unknown;
  /** Opens the session in the Agent area; without it rows are not clickable. */
  onOpenSession?(key: string): void;
}

/** The 工作 tab's 项目 and Agent 会话 blocks for one Agent. */
export function BotWorkLinks(props: BotWorkLinksProps) {
  return <AgentWorkLinks key={props.botId} {...props}/>;
}

function AgentWorkLinks({ botId, onChanged, onOpenSession }: BotWorkLinksProps) {
  const [view, setView] = useState<{ links?: BotLinks; error?: string; missing?: boolean }>({});
  const [busy, setBusy] = useState(false);
  const [errors, setErrors] = useState<{ projects?: string; sessions?: string }>({});
  const [draft, setDraft] = useState<ProjectDraft>();
  const [picking, setPicking] = useState(false);
  const [confirmUnlink, setConfirmUnlink] = useState<BotLinkedSession | null>(null);
  const mounted = useRef(false);
  const latest = useRef(0);
  const listId = useId();

  const load = useCallback(async () => {
    const request = ++latest.current;
    try {
      const links = normalize(await api<Partial<BotLinks>>("bots/links?botId=" + encodeURIComponent(botId)));
      if (mounted.current && request === latest.current) setView({ links });
    } catch (cause) {
      if (!mounted.current || request !== latest.current) return;
      const missing = (cause as { status?: number } | null)?.status === 404;
      setView((previous) => ({ links: previous.links, error: userErrorText(cause, "加载失败"), missing }));
    }
  }, [botId]);

  useEffect(() => {
    mounted.current = true;
    void load();
    return () => { mounted.current = false; };
  }, [load]);

  useEffect(() => {
    if (view.missing) return;
    const timer = setInterval(() => { if (document.visibilityState !== "hidden") void load(); }, POLL_MS);
    return () => clearInterval(timer);
  }, [load, view.missing]);

  const links = view.links;
  if (view.missing && !links) return null;

  const write = async (area: "projects" | "sessions", path: string, body: Record<string, unknown>, onSuccess?: () => void) => {
    setBusy(true);
    setErrors((shown) => ({ ...shown, [area]: undefined }));
    try {
      await api(path, body);
    } catch (cause) {
      if (!mounted.current) return;
      setErrors((shown) => ({ ...shown, [area]: userErrorText(cause, "操作失败") }));
      setBusy(false);
      return;
    }
    if (!mounted.current) return;
    await Promise.all([load(), Promise.resolve().then(onChanged).catch(() => undefined)]);
    if (!mounted.current) return;
    setBusy(false);
    onSuccess?.();
  };

  const sessions = links?.sessions ?? [], candidates = links?.candidates ?? [], projects = links?.projects ?? [];
  const deviceNames = new Map((links?.devices ?? []).map((device) => [device.id, device.name || device.id]));
  const devices = links?.devices?.length
    ? links.devices.map((device) => ({ id: device.id, name: device.name || device.id, online: device.online }))
    : [...new Set([...sessions, ...candidates].map((session) => session.deviceId).filter(Boolean))].map((id) => ({ id, name: id, online: true }));
  const deviceId = devices.find((device) => device.id === draft?.deviceId)?.id ?? devices[0]?.id ?? "";
  const suggestedCwds = () => [...new Set([...sessions, ...candidates]
    .filter((session) => session.deviceId === deviceId && session.cwd).map((session) => session.cwd))];

  const openDraft = () => {
    setErrors((shown) => ({ ...shown, projects: undefined }));
    setDraft({ deviceId: devices[0]?.id ?? "", cwd: "", label: "" });
  };
  const submitDraft = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!draft || busy) return;
    const cwd = draft.cwd.trim(), label = draft.label.trim();
    if (cwd.split(/[\\/]/).some((segment) => segment === "." || segment === "..")) {
      setDraft({ ...draft, error: "目录不能包含 . 或 .. 段" });
      return;
    }
    if (!isAbsoluteCwd(cwd)) { setDraft({ ...draft, error: "请填写绝对路径" }); return; }
    if (!deviceId) return;
    setDraft({ ...draft, error: undefined });
    await write("projects", "bots/projects/add", { botId, deviceId, cwd, ...(label ? { label } : {}) }, () => setDraft(undefined));
  };
  const link = (key: string) => write("sessions", "bots/sessions/link", { botId, key }, () => setPicking(false));

  return <>
    <h2>项目<button type="button" className="bot-link-action" disabled={!links} aria-expanded={!!draft}
      onClick={() => draft ? setDraft(undefined) : openDraft()}>添加</button></h2>
    <div className="bot-link-block is-projects">
      {draft ? <form className="bot-link-form" onSubmit={(event) => void submitDraft(event)}>
        <select aria-label="设备" value={deviceId} disabled={busy || !devices.length}
          onChange={(event) => setDraft({ ...draft, deviceId: event.target.value })}>
          {devices.length ? devices.map((device) => <option key={device.id} value={device.id}>{device.online ? device.name : `${device.name}（离线）`}</option>)
            : <option value="">没有设备</option>}
        </select>
        <input aria-label="目录" placeholder="项目目录的绝对路径" list={listId} value={draft.cwd} disabled={busy} spellCheck={false} autoComplete="off"
          aria-invalid={draft.error ? true : undefined} onChange={(event) => setDraft({ ...draft, cwd: event.target.value, error: undefined })}/>
        <datalist id={listId}>{suggestedCwds().map((cwd) => <option key={cwd} value={cwd}/>)}</datalist>
        <input aria-label="名称" placeholder="名称（选填）" maxLength={80} value={draft.label} disabled={busy}
          onChange={(event) => setDraft({ ...draft, label: event.target.value })}/>
        {draft.error ? <p className="bot-link-error" role="alert">{draft.error}</p> : null}
        <div className="bot-link-form-actions">
          <button type="submit" className="primary" disabled={busy || !deviceId}>添加</button>
          <button type="button" disabled={busy} onClick={() => setDraft(undefined)}>取消</button>
        </div>
      </form> : null}
      {links ? projects.length ? <ul className="bot-link-list">
        {projects.map((project) => {
          const name = project.label.trim() || folderLabel(project.cwd);
          return <li className="bot-link-row" key={project.id}>
            <div className="bot-link-body">
              <strong className="bot-link-title">{name}</strong>
              <span className="bot-link-sub" title={project.cwd}>{project.deviceName || deviceNames.get(project.deviceId) || project.deviceId} · {project.cwd}</span>
            </div>
            <button type="button" className="icon-button bot-link-remove" aria-label={`移除项目 ${name}`} title="移除" disabled={busy}
              onClick={() => void write("projects", "bots/projects/remove", { id: project.id })}><X size={14} aria-hidden="true"/></button>
          </li>;
        })}
      </ul> : <p className="bot-link-empty">还没有项目</p> : view.error ? <p className="bot-link-error" role="alert">{view.error}</p> : null}
      {errors.projects ? <p className="bot-link-error" role="alert">{errors.projects}</p> : null}
    </div>

    <h2>Agent 会话<button type="button" className="bot-link-action" disabled={!links} aria-expanded={picking}
      onClick={() => { setErrors((shown) => ({ ...shown, sessions: undefined })); setPicking((open) => !open); }}>关联</button></h2>
    <div className="bot-link-block is-sessions">
      {picking && links ? candidates.length ? <ul className="bot-link-list bot-link-candidates" aria-label="可关联的会话">
        {candidates.map((candidate) => {
          const title = sessionTitle(candidate);
          return <li key={candidate.key}>
            <button type="button" className="bot-link-candidate" disabled={busy} title={candidate.cwd} onClick={() => void link(candidate.key)}>
              <span className="bot-link-candidate-title">{title}</span><span className="bot-link-candidate-cwd"> · {candidate.cwd}</span>
            </button>
          </li>;
        })}
      </ul> : <p className="bot-link-empty">没有可关联的会话</p> : null}
      {links ? sessions.length ? <ul className="bot-link-list">
        {sessions.map((session) => {
          const title = sessionTitle(session), badge = sessionBadge(session);
          const question = !session.gone && session.dispatch?.status === "needs_user" ? session.dispatch.question?.trim() : undefined;
          const body = <>
            <span className="bot-link-line"><strong className="bot-link-title">{title}</strong><span className={`bot-link-stage is-${badge.tone}`}>{badge.label}</span></span>
            {!session.gone && <span className="bot-link-sub" title={session.cwd}>{engineLabel(session.engine)} · {session.cwd}</span>}
            {question ? <span className="bot-link-question">{question}</span> : null}
          </>;
          return <li className="bot-link-row" key={session.key}>
            {onOpenSession && !session.gone
              ? <button type="button" className="bot-link-body bot-link-open" onClick={() => onOpenSession(session.key)}>{body}</button>
              : <div className="bot-link-body">{body}</div>}
            {session.origin !== "project" ? <button type="button" className="icon-button bot-link-remove" aria-label={`解除关联 ${title}`} title="解除关联" disabled={busy}
              onClick={() => {
                const openDispatch = Boolean(
                  session.dispatch
                  && (session.dispatch.status === "running" || session.dispatch.status === "reviewing" || session.dispatch.status === "needs_user"),
                );
                if (openDispatch) setConfirmUnlink(session);
                else void write("sessions", "bots/sessions/unlink", { key: session.key });
              }}><X size={14} aria-hidden="true"/></button> : null}
          </li>;
        })}
      </ul> : <p className="bot-link-empty">还没有 Agent 会话</p> : null}
      {errors.sessions ? <p className="bot-link-error" role="alert">{errors.sessions}</p> : null}
    </div>
    {confirmUnlink ? (
      <ConfirmDialog
        open
        title="取消关联"
        description="当前派活会被取消，确认取消关联？"
        onClose={() => setConfirmUnlink(null)}
        onConfirm={() => {
          const target = confirmUnlink;
          setConfirmUnlink(null);
          return write("sessions", "bots/sessions/unlink", { key: target.key });
        }}
      />
    ) : null}
  </>;
}

/** 设置 tab: whether this Agent is the main one, or a button to make it so. */
export function MainAgentField({ botId, isMain, onChanged }: { botId: string; isMain: boolean; onChanged(): unknown }) {
  const [busy, setBusy] = useState(false), [error, setError] = useState("");
  const promote = async () => {
    setBusy(true); setError("");
    try {
      await api("bots/main", { botId });
    } catch (cause) {
      setError(userErrorText(cause, "设置失败"));
      setBusy(false);
      return;
    }
    await Promise.resolve().then(onChanged).catch(() => undefined);
    setBusy(false);
  };
  return <div className="ds-field-group">
    <div className="ds-field-label">主 Bot</div>
    <div className="ds-field-card bot-link-main-field">
      {isMain ? <span className="bot-link-muted">当前为主 Bot</span>
        : <button type="button" className="ds-pill-btn" disabled={busy} onClick={() => void promote()}>设为主 Bot</button>}
      {error ? <p className="bot-link-error" role="alert">{error}</p> : null}
    </div>
  </div>;
}
