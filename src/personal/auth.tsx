import { userErrorText } from "../lib/http-errors";
import { BrandMark, LaunchMascot } from "./components/BrandMark";
import { LogOut, UserX } from "lucide-react";
import { UserAvatar, useEditUserAvatar } from "./components/UserAvatar";
import { createContext, useCallback, useContext, useEffect, useId, useRef, useState, type ReactNode } from "react";
import { api, desktop } from "./api";
import { clearLocalCache, purgeLocalCache } from "./local-content-cache";
import { HomePage } from "./HomePage";
import { LoginMethods, SignupLink, type LoginSession } from "./LoginMethods";
import { privacyPolicyUrl } from "./privacy-url";
export type { LoginSession } from "./LoginMethods";

interface IdentityStatus {
  authenticated: boolean; initialized: boolean; canInitialize: boolean; coreId: string;
  sessionId?: string; expiresAt?: number; account?: { displayName: string; protocol?: string; deviceName?: string };
}
const SESSION_CHECK_INTERVAL = 5 * 60_000;
const FOREGROUND_CHECK_MIN_INTERVAL = 60_000;

const Account = createContext<{ status?: IdentityStatus; logout(): Promise<void>; deleteAccount(): Promise<void> }>({ logout: async () => {}, deleteAccount: async () => {} });
export function useAccount() { return useContext(Account); }

type AccountExit = "logout" | "delete";
const EXIT_COPY: Record<AccountExit, { title: string; detail: string; action: string; pending: string; failed: string }> = {
  logout: { title: "退出登录？", detail: "退出后需要重新登录。你的聊天和助手会保留。", action: "退出登录", pending: "正在退出…", failed: "退出未完成，请重试" },
  delete: { title: "注销账号？", detail: "注销后账号立即失效，所有数据将被删除且无法恢复。", action: "注销", pending: "正在注销…", failed: "注销未完成，请重试" },
};

function AccountExitConfirmation({ kind, close, confirm }: { kind: AccountExit; close(): void; confirm(): Promise<void> }) {
  const modal = useRef<HTMLDialogElement>(null), title = useId(), detail = useId();
  const [pending, setPending] = useState(false), [error, setError] = useState("");
  const copy = EXIT_COPY[kind], deleting = kind === "delete";
  useEffect(() => { const dialog = modal.current!; dialog.dataset.dark = document.documentElement.dataset.dark ?? document.querySelector('.rk-workspace')?.getAttribute('data-dark') ?? "0"; dialog.showModal(); return () => dialog.close(); }, []);
  return <dialog ref={modal} className="account-logout-modal" aria-labelledby={title} aria-describedby={detail} onCancel={(event) => { event.preventDefault(); if (!pending) close(); }}>
    <span className={deleting ? "logout-symbol is-danger" : "logout-symbol"}>{deleting ? <UserX size={23}/> : <LogOut size={23}/>}</span><h2 id={title}>{copy.title}</h2><p id={detail}>{copy.detail}</p>
    {error && <p className="login-error" role="alert">{error}</p>}
    {/* Core refuses to delete its owner account (403) with its own wording, shown as is. */}
    <div className="logout-actions"><button autoFocus disabled={pending} onClick={close}>取消</button><button className={deleting ? "danger" : "primary"} disabled={pending} onClick={() => { setPending(true); setError(""); void confirm().catch((e: unknown) => { setError(deleting ? userErrorText(e, copy.failed) : copy.failed); setPending(false); }); }}>{pending ? copy.pending : copy.action}</button></div>
  </dialog>;
}

/** The last row of the account settings. */
export function AccountDeletion() {
  const { deleteAccount } = useContext(Account);
  return <section className="preferences-section preferences-account-delete">
    <button type="button" className="account-delete-button" onClick={() => void deleteAccount()}>注销账号</button>
  </section>;
}

export function AccountControls() {
  const { status, logout } = useContext(Account);
  const editAvatar = useEditUserAvatar();
  const [error, setError] = useState("");
  const name = status?.account?.displayName || "NexorAI 用户";
  const expiresLabel = status?.expiresAt ? new Date(status.expiresAt).toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" }) : "";
  return <section className="preferences-section preferences-account">
    <div className="ds-account-row">
      <button type="button" className="account-avatar" aria-label="更换我的头像" aria-haspopup="dialog" onClick={editAvatar} disabled={!editAvatar}><UserAvatar/></button>
      <div className="ds-account-meta">
        <strong className="ds-account-name">{name}</strong>
      </div>
      <div className="ds-account-actions">
        <button onClick={() => void logout().catch(() => setError("退出未完成，请重试"))}>退出登录</button>
      </div>
    </div>
    <dl className="preferences-facts">{expiresLabel && <div><dt>本次登录有效期</dt><dd>{expiresLabel}</dd></div>}</dl>
    {error ? <p role="alert" className="login-error">{error}</p> : null}
  </section>;
}

function isHomeRoute() { return !desktop && ["#home", "#top", "#features", "#platforms", "#start", "#login"].includes(window.location.hash); }

export function LoginGate({ children }: { children: ReactNode }) {
  const [home, setHome] = useState(isHomeRoute);
  useEffect(() => {
    const navigate = () => setHome(isHomeRoute());
    window.addEventListener("hashchange", navigate);
    return () => window.removeEventListener("hashchange", navigate);
  }, []);
  const [status, setStatus] = useState<IdentityStatus>(), [loading, setLoading] = useState(true), [error, setError] = useState("");
  const [confirmExit, setConfirmExit] = useState<AccountExit>();
  const [failedChecks, setFailedChecks] = useState(0);
  const generation = useRef(0);
  const checkedStatus = useRef<IdentityStatus | undefined>(undefined);
  const lastCheckedAt = useRef(-Infinity);
  const checkInFlight = useRef<number | undefined>(undefined);
  const loggingOut = useRef(false);
  const returningToLogin = useRef(false);
  const checkingDenial = useRef(false);
  const [verifying, setVerifying] = useState(false);
  const refresh = useCallback(async (background = false, denied = checkingDenial.current) => {
    if (loggingOut.current || returningToLogin.current || checkInFlight.current !== undefined) return;
    if (background && Date.now() - lastCheckedAt.current < FOREGROUND_CHECK_MIN_INTERVAL) return;
    const current = ++generation.current;
    checkInFlight.current = current;
    checkingDenial.current = denied;
    setVerifying(denied);
    try {
      const result = denied
        ? await api<IdentityStatus>("auth/status", undefined, AbortSignal.timeout(8_000))
        : await api<IdentityStatus>("auth/status");
      if (current !== generation.current || loggingOut.current) return;
      checkingDenial.current = false;
      setVerifying(false);
      const saved = checkedStatus.current;
      if (saved?.authenticated && (!result.authenticated || saved.sessionId !== result.sessionId || saved.coreId !== result.coreId)) clearLocalCache();
      checkedStatus.current = result;
      lastCheckedAt.current = Date.now();
      setFailedChecks(0);
      if (result.authenticated) setError("");
      if (!result.authenticated && desktop?.forgetLogin) {
        returningToLogin.current = true; setStatus(undefined); setLoading(true);
        try { await desktop.forgetLogin(); } catch { returningToLogin.current = false; setError("无法返回登录页，请重启应用"); }
        return;
      }
      setStatus(result);
    }
    catch (e) {
      if (current === generation.current) {
        const saved = checkedStatus.current;
        const rejected = e instanceof Error && "status" in e && (e.status === 401 || e.status === 403);
        if (rejected || !saved?.authenticated || (saved.expiresAt !== undefined && saved.expiresAt <= Date.now())) {
          checkingDenial.current = false;
          setVerifying(false);
          checkedStatus.current = undefined;
          clearLocalCache();
          setStatus(undefined);
        }
        lastCheckedAt.current = -Infinity;
        setFailedChecks(failures => failures + 1);
        setError(userErrorText(e, "无法验证登录，请重试"));
      }
    }
    finally {
      if (checkInFlight.current === current) checkInFlight.current = undefined;
      if (current === generation.current && !returningToLogin.current) setLoading(false);
    }
  }, []);
  useEffect(() => {
    void refresh();
    const expired = () => {
      if (loggingOut.current || returningToLogin.current) return;
      if (!checkedStatus.current?.authenticated && checkInFlight.current !== undefined) return;
      ++generation.current;
      checkInFlight.current = undefined;
      checkedStatus.current = undefined;
      clearLocalCache();
      setStatus(undefined);
      setLoading(true);
      setError("登录已失效，请重新登录");
      void refresh();
    };
    const denied = () => {
      if (!checkedStatus.current?.authenticated || checkingDenial.current || loggingOut.current || returningToLogin.current) return;
      // A status check started before the 401 cannot confirm the current session.
      checkInFlight.current = undefined;
      void refresh(false, true);
    };
    const visible = () => { if (document.visibilityState === "visible") void refresh(true); };
    window.addEventListener("nex-session-check", denied);
    window.addEventListener("nex-session-expired", expired);
    window.addEventListener("online", visible);
    document.addEventListener("visibilitychange", visible);
    return () => {
      ++generation.current;
      checkInFlight.current = undefined;
      window.removeEventListener("nex-session-check", denied);
      window.removeEventListener("nex-session-expired", expired);
      window.removeEventListener("online", visible);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [refresh]);
  useEffect(() => {
    if (!status?.authenticated && !failedChecks) return;
    const interval = failedChecks ? 15_000 * (2 ** Math.min(failedChecks - 1, 2)) : SESSION_CHECK_INTERVAL;
    const timer = setInterval(() => {
      if (document.visibilityState === "visible") void refresh(true);
    }, interval);
    return () => clearInterval(timer);
  }, [refresh, status?.authenticated, failedChecks]);
  /** Logout and account deletion leave the same way: Core first, then this device's cache, then the login screen. */
  async function leave(revoke: () => Promise<unknown>) {
    loggingOut.current = true;
    checkingDenial.current = false;
    setVerifying(false);
    try {
      ++generation.current;
      checkInFlight.current = undefined;
      await revoke();
      await purgeLocalCache();
      if (desktop?.forgetLogin) { await desktop.forgetLogin(); return; }
      checkedStatus.current = undefined;
      setConfirmExit(undefined); setStatus(undefined); setError("");
      loggingOut.current = false; await refresh();
    }
    finally { loggingOut.current = false; }
  }
  // Local access is revoked first by Core, even if upstream logout is down.
  const logout = () => leave(async () => { await desktop?.stopDevice?.(); await api("auth/logout", {}); });
  // Core has already revoked every session of the deleted account; logout only clears this browser's cookie.
  const deleteAccount = () => leave(async () => { await api("account/delete", { confirm: "DELETE" }); await api("auth/logout", {}).catch(() => {}); });
  /** Every sign-in method ends here with Core's login result, exactly as the password path always has. */
  async function finish(session: LoginSession) {
    await desktop?.rememberLogin?.(session);
    if (!desktop) { history.replaceState(null, "", `${location.pathname}${location.search}#workspace`); setHome(false); }
    ++generation.current;
    checkInFlight.current = undefined;
    await refresh();
  }
  if (status?.authenticated) return <Account.Provider key={JSON.stringify([status.coreId, status.sessionId])} value={{ status, logout: async () => { setConfirmExit("logout"); }, deleteAccount: async () => { setConfirmExit("delete"); } }}>
    {/* Keep the workspace mounted so returning home preserves drafts and the selected conversation. */}
    <div inert={verifying} style={{ display: home || (verifying && failedChecks > 0) ? "none" : "contents" }}>{children}</div>
    {!home && verifying && failedChecks > 0 && <main className="boot"><p role="alert">{error}</p><button onClick={() => void refresh()}>重新检查</button></main>}
    {home && <HomePage signedIn/>}
    {!verifying && confirmExit && <AccountExitConfirmation key={confirmExit} kind={confirmExit} close={() => setConfirmExit(undefined)} confirm={confirmExit === "delete" ? deleteAccount : logout}/>}
  </Account.Provider>;
  if (loading && !status) return <main className={desktop ? "boot" : "home-splash"} aria-busy="true"><LaunchMascot/></main>;
  const errorLine = error ? <p className="login-error" role="alert">{error}</p> : null;
  const privacyLink = <div className="login-privacy"><a href={privacyPolicyUrl()} target="_blank" rel="noopener noreferrer" onClick={(event) => {
    if (desktop?.openExternal) {
      event.preventDefault();
      void desktop.openExternal(event.currentTarget.href).catch(() => setError("无法打开隐私政策，请稍后重试"));
    }
  }}>隐私政策</a></div>;
  const card = <section className="login-card"><BrandMark size={56}/><h1>登录 NexBot</h1>{loading ? <><p role="status">正在检查登录状态…</p>{errorLine}<SignupLink setError={setError}/></> : !status?.initialized && !status?.canInitialize ? <><p>暂时无法登录，请稍后重试。</p><button onClick={() => void refresh()}>重新检查</button>{errorLine}<SignupLink setError={setError}/></> : <LoginMethods passwordOnly={!status?.initialized} error={error} setError={setError} finish={finish}/>}{privacyLink}</section>;
  // Browsers get the public homepage; desktop and Android shells keep the bare login screen.
  if (!desktop) return <HomePage login={card}/>;
  return <main className="login-screen">{card}</main>;
}
