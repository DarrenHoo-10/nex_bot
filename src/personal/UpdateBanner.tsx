import { useEffect, useState } from "react";
import { X } from "lucide-react";
import { desktop, type ClientUpdateState } from "./api";

const issues = {
  scope: ["更新已暂停，旧连接的任务归属不明", "为保护其他会话，未结束任何任务。若仍无法核对，请复制诊断信息并联系支持。"],
  cleanup: ["更新已暂停，后台清理尚未完成", "请在后台清理完成后重新核对。"],
  profile: ["更新已暂停，无法核实本机配置", "请重新核对。若仍有异常，请复制诊断信息并联系支持。"],
  network: ["暂时连不上更新服务", "请检查网络后重新连接。"],
  package: ["更新文件已丢失或损坏", "请重新检查更新并下载安装包。"],
  handoff: ["更新已暂停，后台交接未完成", "请确认后台状态后重试。"],
};

// Shared by the banner and About. Diagnostics never include server or exception text.
export function UpdateIssue({ state, about = false }: { state: ClientUpdateState; about?: boolean }) {
  const [expanded, setExpanded] = useState(about);
  const [collapsed, setCollapsed] = useState(false);
  const [hover, setHover] = useState(false);
  const [focus, setFocus] = useState(false);
  const [pending, setPending] = useState(false);
  const [feedback, setFeedback] = useState("");
  useEffect(() => {
    if (expanded || collapsed || hover || focus) return;
    const timer = window.setTimeout(() => setCollapsed(true), 5000);
    return () => window.clearTimeout(timer);
  }, [expanded, collapsed, hover, focus]);
  const issue = state.issue;
  if (desktop?.platform !== "win32" || !issue || !Object.hasOwn(issues, issue)) return null;
  const [title, reason] = issues[issue];
  const checkFile = issue === "package" || issue === "network" || state.status !== "ready";
  const verifyHistory = async () => {
    setPending(true);
    try {
      const done = await desktop?.verifyUpdateHistory?.();
      setFeedback(done ? "已核验一条旧记录" : "旧记录已保留");
    } catch { setFeedback("核验失败，请稍后重试"); }
    finally { setPending(false); }
  };
  const retry = async () => {
    setPending(true);
    try {
      if (checkFile) await desktop?.checkUpdate?.();
      else {
        await desktop?.recheckUpdate?.();
        setFeedback("已重新核对");
      }
    } catch { setFeedback("核对失败，请稍后重试"); }
    finally { setPending(false); }
  };
  const copy = async () => {
    const version = [state.current, state.version].filter(v => v && /^\d+(?:\.\d+){1,3}$/.test(v)).join(" → ");
    const text = `NexBot Windows ${version} [${issue}]`;
    try { await navigator.clipboard.writeText(text); setFeedback("已复制诊断信息"); }
    catch { setFeedback(text); }
  };
  return <div className={about ? "preferences-actions update-issue" : "update-banner update-issue"} role="status"
    onMouseEnter={() => setHover(true)} onMouseLeave={() => setHover(false)}
    onFocus={() => setFocus(true)} onBlur={event => setFocus(event.currentTarget.contains(event.relatedTarget))}>
    {collapsed ? <button type="button" onClick={() => { setCollapsed(false); setExpanded(true); }}>更新异常</button> : <>
      <strong>{title}</strong>
      {!about && <button type="button" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>{expanded ? "收起" : "查看原因"}</button>}
      {expanded && <>
        <span>{reason}</span>
        <button type="button" onClick={() => void copy()}>复制诊断信息</button>
        <button type="button" disabled={pending} onClick={() => void retry()}>{pending ? "核对中…" : checkFile ? "重新检查更新" : "重新核对"}</button>
        {issue === "scope" && !checkFile && desktop.verifyUpdateHistory &&
          <button type="button" disabled={pending} onClick={() => void verifyHistory()}>核验旧记录</button>}
        {feedback && <span>{feedback}</span>}
      </>}
    </>}
  </div>;
}

export function CancelUpdateWait({ state }: { state: ClientUpdateState }) {
  return desktop?.platform === "win32" && state.waiting && state.canCancel && desktop.cancelUpdateWait
    ? <button type="button" onClick={() => void desktop?.cancelUpdateWait?.()}>取消等待</button> : null;
}

// Keep dismissals across chat/settings remounts within this renderer.
let dismissedVersion: string | undefined;
let announcedVersion: string | undefined;
export function UpdateBanner({ state, installing, watching, install }: {
  state?: ClientUpdateState; installing: boolean; watching: boolean; install?: () => void;
}) {
  const windows = desktop?.platform === "win32";
  const [dismissed, setDismissed] = useState(dismissedVersion);
  const [success, setSuccess] = useState<string>();
  const completed = windows ? state?.completedVersion : undefined;
  useEffect(() => {
    if (completed && completed !== announcedVersion) {
      announcedVersion = completed;
      setSuccess(completed);
    }
  }, [completed]);
  useEffect(() => {
    if (!success) return;
    const timer = window.setTimeout(() => setSuccess(undefined), 3000);
    return () => window.clearTimeout(timer);
  }, [success]);
  if (windows && state?.issue) return <UpdateIssue key={`${state.version}/${state.status}/${state.issue}`} state={state}/>;
  if (state?.status === "installing" && desktop) return <div role="status" className="update-banner">
    {state.waiting ? "正在等待后台任务完成后自动更新…" : state.version ? `正在准备更新至 ${state.version}…` : "正在准备更新…"}
    <CancelUpdateWait state={state}/>
  </div>;
  if (success) return <div role="status" className="update-banner">{`已更新至 ${success}`}</div>;
  if (state?.status === "ready" && install && !(windows && dismissed && dismissed === state.version)) return <div role="status" className="update-banner">
    {desktop ? `新版本 ${state.version} 已就绪` : "网页有新版本"}
    <button type="button" disabled={installing} onClick={install}>{installing ? "正在更新…" : desktop ? "立即更新" : "刷新页面"}</button>
    {windows && <button type="button" aria-label="收起更新提示" onClick={() => { dismissedVersion = state.version; setDismissed(state.version); }}><X size={14}/></button>}
  </div>;
  if ((windows || watching) && state?.status === "downloading" && desktop) return <div role="status" className="update-banner">
    {`发现更新版本 ${state.version ?? ""}，正在下载${typeof state.progress === "number" ? ` ${Math.round(state.progress * 100)}%` : "…"}`}
  </div>;
  return null;
}
