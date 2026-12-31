import { userErrorText } from "../lib/http-errors";
import { useEffect, useRef, useState } from "react";
import { ArrowUpRight } from "lucide-react";
import { desktop, type ClientUpdateState } from "./api";
import { AgentAvatar } from "./components/AgentAvatar";
import { privacyPolicyUrl } from "./privacy-url";
import { CancelUpdateWait, UpdateIssue } from "./UpdateBanner";
import { webUpdates } from "./web-updates";

export function AboutSettings() {
  const updater = desktop ?? webUpdates;
  const [update, setUpdate] = useState<ClientUpdateState>();
  const [privacyUrl, setPrivacyUrl] = useState(() => privacyPolicyUrl());
  const [pendingAction, setPendingAction] = useState<"install" | "check" | null>(null);
  const [error, setError] = useState("");
  const operation = useRef(false);
  const updateRef = useRef<ClientUpdateState | undefined>(undefined);
  updateRef.current = update;
  const readOrigin = desktop?.coreOrigin;
  useEffect(() => {
    if (!readOrigin) { setPrivacyUrl(privacyPolicyUrl()); return; }
    let active = true;
    void readOrigin().then(origin => { if (active) setPrivacyUrl(privacyPolicyUrl(origin)); }, () => {});
    return () => { active = false; };
  }, [readOrigin]);
  useEffect(() => {
    let active = true, changed = false;
    const unsubscribe = updater.onUpdateState?.(state => { changed = true; if (active) setUpdate(state); });
    void updater.updateState?.().then(state => { if (active && !changed) setUpdate(state); })
      .catch(() => { if (active) setError("无法读取版本信息"); });
    return () => { active = false; unsubscribe?.(); };
  }, [updater]);
  const perform = async (install: boolean) => {
    if (operation.current) return;
    const previous = updateRef.current;
    operation.current = true; setPendingAction(install ? "install" : "check"); setError("");
    try {
      if (install) await updater.installUpdate?.();
      else {
        setUpdate(state => ({ ...state, status: "checking", error: undefined }));
        const state = await updater.checkUpdate?.();
        if (state) setUpdate(state);
      }
    } catch (cause) {
      setError(userErrorText(cause instanceof Error ? new Error(cause.message.replace(/^Error invoking remote method '[^']+': Error: /, "")) : cause, "检查更新失败"));
      if (!install) setUpdate(state => previous?.status === "ready" ? previous : ({ ...state, status: "error" }));
    } finally { operation.current = false; setPendingAction(null); }
  };
  const installing = update?.status === "installing";
  const busy = pendingAction !== null || update?.status === "checking" || update?.status === "downloading" || installing;
  const ready = update?.status === "ready";
  const message = update?.status === "checking" ? "正在检查更新…"
    : update?.status === "current" ? "已是最新版"
    : update?.status === "downloading" ? `新版本 ${update.version ?? ""} 正在下载${typeof update.progress === "number" ? ` ${Math.round(update.progress * 100)}%` : "…"}`
    : installing ? (update.waiting ? "正在等待后台任务完成后自动更新…" : update.version ? `正在准备更新至 ${update.version}…` : "正在准备更新…")
    : ready ? (desktop ? `新版本 ${update.version} 已就绪` : "网页有新版本")
    : update?.status === "unsupported" ? "此安装方式不支持应用内更新"
    : update?.status === "error" && !error ? `检查更新失败${update.error ? `：${update.error}` : ""}` : "";
  const alertError = error || (ready && update?.error ? `检查更新失败：${update.error}` : "");
  return <>
    <div className="preferences-panel-heading"><h2>关于</h2></div>
    <div className="about-hero">
      <h3>NexBot</h3>
      <p><span>当前版本</span><span>{update?.current || "—"}</span></p>
      {desktop?.platform === "win32" && update?.issue ? <UpdateIssue key={`${update.version}/${update.issue}`} state={update} about/> : <>
      {message ? <p role="status">{message}</p>
        : !updater.checkUpdate && update?.status !== "unsupported" ? <p role="status">此版本暂不支持手动检查更新</p> : null}
      {alertError ? <p role="alert" className="model-error">{alertError}</p> : null}
      <div className="preferences-actions">
        {installing && <CancelUpdateWait state={update}/>}
        {(ready || installing) && updater.installUpdate ? <>
          <button type="button" className="primary" disabled={busy} onClick={() => void perform(true)}>{installing || pendingAction === "install" ? "正在更新…" : desktop ? "立即更新" : "刷新页面"}</button>
          {desktop && updater.checkUpdate ? <button type="button" disabled={busy} onClick={() => void perform(false)}>检查更新</button> : null}
        </>
          : updater.checkUpdate && update?.status !== "unsupported" ? <button type="button" disabled={busy} onClick={() => void perform(false)}>{update?.status === "downloading" ? "正在下载…" : busy ? "检查中…" : "检查更新"}</button> : null}
      </div>
      </>}
      <AgentAvatar appearance={{ kind: "plush", id: "blue" }} size={228} state={update?.status === "current" ? "done" : "idle"} showBadge={false}/>
    </div>
    <div className="pref-card">
      <div className="pref-row"><div className="pref-copy"><strong>字体</strong></div><span className="pref-value">Inter · MiSans（小米）</span></div>
      <a className="pref-row pref-row-link" href={privacyUrl} target="_blank" rel="noopener noreferrer" onClick={(event) => {
        if (desktop?.openExternal) {
          event.preventDefault();
          void desktop.openExternal(event.currentTarget.href).catch(() => setError("无法打开隐私政策，请稍后重试"));
        }
      }}><span className="pref-copy"><strong>隐私政策</strong></span><ArrowUpRight size={16} aria-hidden="true"/></a>
    </div>
  </>;
}
