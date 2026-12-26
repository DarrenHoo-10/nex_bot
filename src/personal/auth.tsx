import { userErrorText } from "../lib/http-errors";
import type { UserNicknameQuota, UserProfile } from "../../shared/user-profile";
import { BrandMark, LaunchMascot } from "./components/BrandMark";
import { LogOut, UserX } from "lucide-react";
import { NicknameField } from "./components/NicknameField";
import { UserAvatar, useEditUserAvatar } from "./components/UserAvatar";
import { createContext, lazy, Suspense, useCallback, useContext, useEffect, useId, useRef, useState, type ReactNode } from "react";
import { api, desktop, getSessionAuthVersion, isSessionVersionNewer, resetSessionAuthVersion, updateSessionAuthVersion, type SessionAuthVersion } from "./api";
import { clearLocalCache, purgeLocalCache } from "./local-content-cache";
import { LoginMethods, RegistrationPage, SignupLink, type LoginSession } from "./LoginMethods";
import { privacyPolicyUrl } from "./privacy-url";
export type { LoginSession } from "./LoginMethods";

const HomePage = lazy(() => import("./HomePage").then(module => ({ default: module.HomePage })));

export interface IdentityStatus {
  authenticated: boolean; initialized: boolean; canInitialize: boolean; coreId: string;
  sessionId?: string; expiresAt?: number;
  account?: {
    displayName: string;
    nickname?: string;
    nicknameIsCustom?: boolean;
    nicknameVersion?: number;
    nicknameQuota?: UserNicknameQuota;
    protocol?: string;
    deviceName?: string;
  };
}
const SESSION_CHECK_INTERVAL = 5 * 60_000;
const FOREGROUND_CHECK_MIN_INTERVAL = 60_000;

interface AccountContextValue {
  status?: IdentityStatus;
  logout(): Promise<void>;
  deleteAccount(): Promise<void>;
  updateNickname?(nickname: string): Promise<UserProfile>;
  syncUserProfile?(profile: UserProfile): void;
}
const Account = createContext<AccountContextValue>({ logout: async () => {}, deleteAccount: async () => {} });
export function useAccount() { return useContext(Account); }

function isNicknameQuota(value: unknown): value is UserNicknameQuota {
  if (!value || typeof value !== "object") return false;
  const q = value as Record<string, unknown>;
  return typeof q.used === "number" && typeof q.limit === "number" && typeof q.remaining === "number";
}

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
  const { status, logout, updateNickname } = useContext(Account);
  const editAvatar = useEditUserAvatar();
  const [error, setError] = useState("");
  const name = status?.account?.displayName || "NexorAI 用户";
  const quota = status?.account?.nicknameQuota;
  const expiresLabel = status?.expiresAt ? new Date(status.expiresAt).toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" }) : "";
  return <section className="preferences-section preferences-account">
    <div className="ds-account-row">
      <button type="button" className="account-avatar" aria-label="更换我的头像" aria-haspopup="dialog" onClick={editAvatar} disabled={!editAvatar}><UserAvatar/></button>
      <div className="ds-account-meta">
        <NicknameField
          value={name}
          quota={quota}
          onSave={status?.authenticated ? updateNickname : undefined}
          variant="inline"
          textClassName="ds-account-name"
          showQuotaInReadMode
        />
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
function isRegisterRoute() { return window.location.hash === "#register"; }

export function LoginGate({ children, initialStatus }: { children: ReactNode; initialStatus?: Promise<IdentityStatus | undefined> }) {
  const startup = useRef(initialStatus);
  const [home, setHome] = useState(isHomeRoute);
  const [registering, setRegistering] = useState(isRegisterRoute);
  const [registeredEmail, setRegisteredEmail] = useState<string>();
  useEffect(() => {
    const navigate = () => { setHome(isHomeRoute()); setRegistering(isRegisterRoute()); };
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
    const reqVersion = getSessionAuthVersion();
    checkInFlight.current = current;
    checkingDenial.current = denied;
    setVerifying(denied);
    try {
      const first = startup.current;
      startup.current = undefined;
      const early = first && !denied ? await first : undefined;
      if (current !== generation.current || loggingOut.current) return;
      const result = denied
        ? await api<IdentityStatus>("auth/status", undefined, AbortSignal.timeout(8_000))
        : early && (early.expiresAt === undefined || early.expiresAt > Date.now()) ? early : await api<IdentityStatus>("auth/status");
      if (current !== generation.current || loggingOut.current) return;
      if (!result.authenticated && desktop?.checkSessionAuth) {
        // Consult Daemon authority BEFORE ever clearing login on HTTP 200 `{ authenticated: false }` (S2.09 / R05).
        const authority = await desktop.checkSessionAuth(reqVersion).catch(() => ({
          action: "network_error" as const,
          session: undefined,
        }));
        if (current !== generation.current || loggingOut.current) return;
        const rotatedWhileWaiting = isSessionVersionNewer(getSessionAuthVersion(), reqVersion);
        if (authority.action === "use_newer_token" || authority.action === "valid" || rotatedWhileWaiting) {
          if ("session" in authority && authority.session) {
            updateSessionAuthVersion({
              loginGeneration: authority.session.loginGeneration,
              tokenVersion: authority.session.tokenVersion,
            });
          }
          // Main process already awaited setSessionCookie before resolving checkSessionAuth; reopen SSE/CLI streams.
          window.dispatchEvent(new Event("nex-session-rotated"));
          // Retry idempotent GET auth/status ONLY — NEVER replay writes and NEVER fall through to forgetLogin!
          const retried = await api<IdentityStatus>("auth/status").catch(() => null);
          if (current !== generation.current || loggingOut.current) return;
          if (retried?.authenticated) {
            checkingDenial.current = false;
            setVerifying(false);
            checkedStatus.current = retried;
            lastCheckedAt.current = Date.now();
            setFailedChecks(0);
            setError("");
            setStatus(retried);
            return;
          }
          // Daemon confirmed session is still valid/newer: treat stale unauthenticated response as transient (S2.09).
          checkingDenial.current = false;
          setVerifying(false);
          setFailedChecks(failures => failures + 1);
          setError("登录状态同步中，请稍后重试");
          return;
        }
        if (authority.action !== "invalidated") {
          setFailedChecks(failures => failures + 1);
          setError("网络暂不可用，请重试");
          return;
        }
        // Final main-process confirmation BEFORE wiping UI or dispatching `nex-session-expired` (S2.09 / S2.34):
        // if main process keeps the session (rotated / valid / network error), keep workspace UI intact!
        if (desktop?.forgetLogin) {
          returningToLogin.current = true;
          let forgetRes: { kept?: boolean; reason?: string } | void;
          try {
            forgetRes = await desktop.forgetLogin();
          } catch {
            returningToLogin.current = false;
            setFailedChecks(failures => failures + 1);
            setError("无法核实登录状态，请重试");
            return;
          }
          if (forgetRes && typeof forgetRes === "object" && forgetRes.kept === true) {
            returningToLogin.current = false;
            checkingDenial.current = false;
            setVerifying(false);
            if (forgetRes.reason === "valid" || forgetRes.reason === "use_newer_token") {
              window.dispatchEvent(new Event("nex-session-rotated"));
              setError("");
            } else {
              setFailedChecks(failures => failures + 1);
              setError("网络暂不可用，请重试");
            }
            return;
          }
          checkingDenial.current = false;
          setVerifying(false);
          window.dispatchEvent(new Event("nex-session-expired"));
          clearLocalCache();
          checkedStatus.current = result;
          setStatus(undefined);
          setLoading(true);
          return;
        }
        checkingDenial.current = false;
        setVerifying(false);
        window.dispatchEvent(new Event("nex-session-expired"));
      }
      checkingDenial.current = false;
      setVerifying(false);
      const saved = checkedStatus.current;
      if (saved?.authenticated && (!result.authenticated || saved.sessionId !== result.sessionId || saved.coreId !== result.coreId)) clearLocalCache();
      checkedStatus.current = result;
      lastCheckedAt.current = Date.now();
      setFailedChecks(0);
      if (result.authenticated) setError("");
      if (!result.authenticated && desktop?.forgetLogin) {
        returningToLogin.current = true;
        try {
          const forgetRes = await desktop.forgetLogin();
          if (forgetRes && typeof forgetRes === "object" && forgetRes.kept === true) {
            returningToLogin.current = false;
            setFailedChecks(failures => failures + 1);
            setError("登录状态核验中，请稍后重试");
            return;
          }
          setStatus(undefined);
          setLoading(true);
        } catch {
          returningToLogin.current = false;
          setError("无法返回登录页，请重启应用");
        }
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
    const offSession = desktop?.onSessionChanged?.((snap) => {
      if (typeof snap.loginGeneration === "number" && typeof snap.tokenVersion === "number") {
        const advanced = updateSessionAuthVersion({
          loginGeneration: snap.loginGeneration,
          tokenVersion: snap.tokenVersion,
        });
        if (advanced && snap.state === "active") {
          window.dispatchEvent(new Event("nex-session-rotated"));
        }
      }
    });
    void refresh();
    const teardownConfirmedInvalidation = () => {
      if (loggingOut.current || returningToLogin.current) return;
      ++generation.current;
      checkInFlight.current = undefined;
      checkingDenial.current = false;
      setVerifying(false);
      checkedStatus.current = undefined;
      clearLocalCache();
      setStatus(undefined);
      setLoading(true);
      setError("登录已失效，请重新登录");
      void refresh();
    };
    const authCheckNeeded = (event: Event) => {
      if (loggingOut.current || returningToLogin.current) return;
      if (!checkedStatus.current?.authenticated && checkInFlight.current !== undefined) return;
      const detail = (event as CustomEvent<SessionAuthVersion | undefined>).detail;
      const reqVersion = detail && typeof detail.loginGeneration === "number" && typeof detail.tokenVersion === "number"
        ? detail
        : getSessionAuthVersion();
      if (desktop?.checkSessionAuth) {
        // Consult Daemon authoritative `(loginGeneration, tokenVersion, refreshing)` BEFORE tearing down workspace/login (S2.09 / S2.34).
        void desktop.checkSessionAuth(reqVersion).then(async (authority) => {
          if (loggingOut.current || returningToLogin.current) return;
          const rotatedWhileWaiting = isSessionVersionNewer(getSessionAuthVersion(), reqVersion);
          if (authority.action === "use_newer_token" || authority.action === "valid" || rotatedWhileWaiting) {
            if (authority.session) {
              updateSessionAuthVersion({
                loginGeneration: authority.session.loginGeneration,
                tokenVersion: authority.session.tokenVersion,
              });
            }
            window.dispatchEvent(new Event("nex-session-rotated"));
            lastCheckedAt.current = -Infinity;
            void refresh(false);
            return;
          }
          if (authority.action !== "invalidated") return;
          if (desktop?.forgetLogin) {
            returningToLogin.current = true;
            const forgetRes = await desktop.forgetLogin().catch(() => ({ kept: true, reason: "ipc_error" }));
            if (forgetRes && typeof forgetRes === "object" && forgetRes.kept === true) {
              returningToLogin.current = false;
              if (forgetRes.reason === "valid" || forgetRes.reason === "use_newer_token") {
                window.dispatchEvent(new Event("nex-session-rotated"));
              }
              return;
            }
            returningToLogin.current = false;
          }
          // Confirmed invalidated: notify workspace streams to abort/close and proceed to login screen.
          window.dispatchEvent(new Event("nex-session-expired"));
        }).catch(() => {});
        return;
      }
      teardownConfirmedInvalidation();
    };
    const expired = () => {
      if (loggingOut.current || returningToLogin.current) return;
      if (!checkedStatus.current?.authenticated && checkInFlight.current !== undefined) return;
      teardownConfirmedInvalidation();
    };
    const denied = () => {
      if (!checkedStatus.current?.authenticated || checkingDenial.current || loggingOut.current || returningToLogin.current) return;
      // A status check started before the 401 cannot confirm the current session.
      checkInFlight.current = undefined;
      void refresh(false, true);
    };
    const visible = () => { if (document.visibilityState === "visible") void refresh(true); };
    window.addEventListener("nex-auth-check-needed", authCheckNeeded);
    window.addEventListener("nex-session-check", denied);
    window.addEventListener("nex-session-expired", expired);
    window.addEventListener("online", visible);
    document.addEventListener("visibilitychange", visible);
    return () => {
      offSession?.();
      ++generation.current;
      checkInFlight.current = undefined;
      window.removeEventListener("nex-auth-check-needed", authCheckNeeded);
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
  async function leave(revoke: () => Promise<boolean | void>) {
    loggingOut.current = true;
    checkingDenial.current = false;
    setVerifying(false);
    try {
      ++generation.current;
      checkInFlight.current = undefined;
      const proceeded = await revoke();
      if (proceeded === false) {
        // Authoritative Daemon/main skipped logout because a newer session/account took over:
        // ABORT immediately — NEVER call Core `/api/auth/logout`, NEVER purge cache, NEVER forgetLogin (S2.19)!
        setConfirmExit(undefined);
        window.dispatchEvent(new Event("nex-session-rotated"));
        return;
      }
      await purgeLocalCache();
      resetSessionAuthVersion();
      if (desktop?.forgetLogin) {
        const forgetRes = await desktop.forgetLogin();
        if (forgetRes && typeof forgetRes === "object" && forgetRes.kept === true) {
          setConfirmExit(undefined);
          window.dispatchEvent(new Event("nex-session-rotated"));
        }
        return;
      }
      checkedStatus.current = undefined;
      setConfirmExit(undefined); setStatus(undefined); setError("");
      loggingOut.current = false; await refresh();
    }
    finally { loggingOut.current = false; }
  }
  // Local access is revoked first by Core, even if upstream logout is down.
  const logout = () => leave(async () => {
    const stopRes = await desktop?.stopDevice?.();
    if (stopRes && typeof stopRes === "object" && stopRes.skipped === true) return false;
    await api("auth/logout", {});
  });
  // Core has already revoked every session of the deleted account; logout only clears this browser's cookie.
  const deleteAccount = () => leave(async () => { await api("account/delete", { confirm: "DELETE" }); await api("auth/logout", {}).catch(() => {}); });
  /** Every sign-in method ends here with Core's login result, exactly as the password path always has. */
  async function finish(session: LoginSession) {
    await desktop?.rememberLogin?.(session);
    setRegisteredEmail(undefined);
    if (!desktop || isRegisterRoute()) { history.replaceState(null, "", `${location.pathname}${location.search}#workspace`); setHome(false); setRegistering(false); }
    ++generation.current;
    checkInFlight.current = undefined;
    await refresh();
  }
  const syncUserProfile = useCallback((profile: UserProfile) => {
    setStatus((prev) => {
      if (!prev?.authenticated) return prev;
      const cur = prev.account;
      const sameQuota = cur?.nicknameQuota?.used === profile.quota.used
        && cur?.nicknameQuota?.limit === profile.quota.limit
        && cur?.nicknameQuota?.remaining === profile.quota.remaining
        && cur?.nicknameQuota?.resetAt === profile.quota.resetAt;
      if (
        cur?.displayName === profile.nickname
        && cur?.nickname === profile.nickname
        && cur?.nicknameIsCustom === profile.isCustom
        && cur?.nicknameVersion === profile.version
        && sameQuota
      ) {
        return prev;
      }
      const next: IdentityStatus = {
        ...prev,
        account: {
          ...cur,
          displayName: profile.nickname,
          nickname: profile.nickname,
          nicknameIsCustom: profile.isCustom,
          nicknameVersion: profile.version,
          nicknameQuota: profile.quota,
        },
      };
      checkedStatus.current = next;
      return next;
    });
  }, []);
  const syncNicknameQuota = useCallback((quota: UserNicknameQuota) => {
    setStatus((prev) => {
      if (!prev?.authenticated) return prev;
      const next: IdentityStatus = {
        ...prev,
        account: {
          ...prev.account,
          displayName: prev.account?.displayName || "NexorAI 用户",
          nicknameQuota: quota,
        },
      };
      checkedStatus.current = next;
      return next;
    });
  }, []);
  const updateNickname = useCallback(async (nickname: string): Promise<UserProfile> => {
    try {
      const profile = await api<UserProfile>("user/nickname", { nickname });
      syncUserProfile(profile);
      return profile;
    } catch (e) {
      const quota = (e as { quota?: unknown })?.quota;
      if (isNicknameQuota(quota)) syncNicknameQuota(quota);
      throw e;
    }
  }, [syncUserProfile, syncNicknameQuota]);
  if (status?.authenticated) return <Account.Provider key={JSON.stringify([status.coreId, status.sessionId])} value={{ status, logout: async () => { setConfirmExit("logout"); }, deleteAccount: async () => { setConfirmExit("delete"); }, updateNickname, syncUserProfile }}>
    {/* Keep the workspace mounted so returning home preserves drafts and the selected conversation. */}
    <div inert={verifying} style={{ display: home || (verifying && failedChecks > 0) ? "none" : "contents" }}>{children}</div>
    {!home && verifying && failedChecks > 0 && <main className="boot"><p role="alert">{error}</p><button onClick={() => void refresh()}>重新检查</button></main>}
    {home && <Suspense fallback={null}><HomePage signedIn/></Suspense>}
    {!verifying && confirmExit && <AccountExitConfirmation key={confirmExit} kind={confirmExit} close={() => setConfirmExit(undefined)} confirm={confirmExit === "delete" ? deleteAccount : logout}/>}
  </Account.Provider>;
  const splash = <main className={desktop ? "boot" : "home-splash"} aria-busy="true"><LaunchMascot/></main>;
  if (loading && !status) return splash;
  const errorLine = error ? <p className="login-error" role="alert">{error}</p> : null;
  const privacyLink = <div className="login-privacy"><a href={privacyPolicyUrl()} target="_blank" rel="noopener noreferrer" onClick={(event) => {
    if (desktop?.openExternal) {
      event.preventDefault();
      void desktop.openExternal(event.currentTarget.href).catch(() => setError("无法打开隐私政策，请稍后重试"));
    }
  }}>隐私政策</a></div>;
  if (registering) return <RegistrationPage finish={finish} available={!!status?.initialized} privacyLink={privacyLink}
    onRegistered={email => { setRegisteredEmail(email); setError(""); }}/>;
  const card = <section className="login-card"><BrandMark size={40}/><h1>登录 NexBot</h1>
    {loading ? <><p role="status">正在检查登录状态…</p>{errorLine}<SignupLink/></>
      : !status?.initialized && !status?.canInitialize ? <><p>暂时无法登录，请稍后重试。</p><button onClick={() => void refresh()}>重新检查</button>{errorLine}<SignupLink/></>
        : <LoginMethods passwordOnly={!status?.initialized} initialEmail={registeredEmail} error={error} setError={setError} finish={finish}/>}
    {privacyLink}
  </section>;
  // Browsers get the public homepage; desktop and Android shells keep the bare login screen.
  if (!desktop) return <Suspense fallback={splash}><HomePage login={card}/></Suspense>;
  return <main className="login-screen">{card}</main>;
}
