import { userErrorText } from "../lib/http-errors";
import { NICKNAME_MAX_LENGTH, parseNicknameInput, type UserNicknameQuota, type UserProfile } from "../../shared/user-profile";
import { BrandMark, LaunchMascot } from "./components/BrandMark";
import { LogOut, UserX } from "lucide-react";
import { isMobileAuthViewport, useMobileAuth } from "./components/auth-handoff";
import { DuoAuthStage } from "./components/DuoAuthStage";
import { NicknameField } from "./components/NicknameField";
import { UserAvatar, useEditUserAvatar } from "./components/UserAvatar";
import { createContext, lazy, Suspense, useCallback, useContext, useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";
import { api, desktop, getSessionAuthVersion, isSessionVersionNewer, resetSessionAuthVersion, updateSessionAuthVersion, type SessionAuthVersion } from "./api";
import { clearLocalCache, purgeLocalCache } from "./local-content-cache";
import { LegalFooter, LoginMethods, type LoginSession } from "./LoginMethods";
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
    needsNickname?: boolean;
    suggestedNickname?: string;
    protocol?: string;
    deviceName?: string;
  };
}
const SESSION_CHECK_INTERVAL = 5 * 60_000;
const FOREGROUND_CHECK_MIN_INTERVAL = 60_000;

interface AccountContextValue {
  openDefaultChat?: boolean;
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

function mergeAuthenticatedStatus(
  previous: IdentityStatus | undefined,
  incoming: IdentityStatus,
): IdentityStatus {
  if (!incoming.authenticated || !previous?.authenticated) return incoming;
  if (previous.coreId !== incoming.coreId || previous.sessionId !== incoming.sessionId) {
    return incoming;
  }
  const prevAccount = previous.account;
  const nextAccount = incoming.account;
  if (!prevAccount || !nextAccount) return incoming;
  const prevVersion = prevAccount.nicknameVersion;
  const nextVersion = nextAccount.nicknameVersion;
  const isStaleProfile =
    typeof prevVersion === "number" && (
      typeof nextVersion === "number"
        ? nextVersion < prevVersion
        : (prevAccount.needsNickname === false && nextAccount.needsNickname === true)
    );
  if (!isStaleProfile) return incoming;
  return {
    ...incoming,
    account: {
      ...nextAccount,
      displayName: prevAccount.displayName,
      nickname: prevAccount.nickname,
      nicknameIsCustom: prevAccount.nicknameIsCustom,
      nicknameVersion: prevAccount.nicknameVersion,
      nicknameQuota: prevAccount.nicknameQuota,
      needsNickname: prevAccount.needsNickname,
      suggestedNickname: prevAccount.suggestedNickname,
    },
  };
}

function applyUserProfile(
  prev: IdentityStatus | undefined,
  profile: UserProfile,
  expectedSession?: { coreId: string; sessionId?: string },
): IdentityStatus | undefined {
  if (!prev?.authenticated) return prev;
  if (expectedSession && (prev.coreId !== expectedSession.coreId || prev.sessionId !== expectedSession.sessionId)) {
    return prev;
  }
  const cur = prev.account;
  if (
    typeof cur?.nicknameVersion === "number" &&
    typeof profile.version === "number" &&
    profile.version < cur.nicknameVersion
  ) {
    return prev;
  }
  const nextNeedsNickname = profile.needsNickname === true;
  const nextSuggestedNickname = nextNeedsNickname ? profile.suggestedNickname : undefined;
  const sameQuota = cur?.nicknameQuota?.used === profile.quota.used
    && cur?.nicknameQuota?.limit === profile.quota.limit
    && cur?.nicknameQuota?.remaining === profile.quota.remaining
    && cur?.nicknameQuota?.resetAt === profile.quota.resetAt;
  if (
    cur?.displayName === profile.nickname
    && cur?.nickname === profile.nickname
    && cur?.nicknameIsCustom === profile.isCustom
    && cur?.nicknameVersion === profile.version
    && (cur?.needsNickname === true) === nextNeedsNickname
    && cur?.suggestedNickname === nextSuggestedNickname
    && sameQuota
  ) {
    return prev;
  }
  return {
    ...prev,
    account: {
      ...cur,
      displayName: profile.nickname,
      nickname: profile.nickname,
      nicknameIsCustom: profile.isCustom,
      nicknameVersion: profile.version,
      nicknameQuota: profile.quota,
      needsNickname: nextNeedsNickname,
      suggestedNickname: nextSuggestedNickname,
    },
  };
}

function applyNicknameQuota(
  prev: IdentityStatus | undefined,
  quota: UserNicknameQuota,
  expectedSession?: { coreId: string; sessionId?: string },
): IdentityStatus | undefined {
  if (!prev?.authenticated) return prev;
  if (expectedSession && (prev.coreId !== expectedSession.coreId || prev.sessionId !== expectedSession.sessionId)) {
    return prev;
  }
  return {
    ...prev,
    account: {
      ...prev.account,
      displayName: prev.account?.displayName || "NexorAI 用户",
      nicknameQuota: quota,
    },
  };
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

/** Step 4 onboarding card shown after new-account sign-in until the user chooses a nickname. */
function NicknameOnboardingCard({ suggestedNickname, onSubmit, onLogout }: {
  suggestedNickname: string;
  onSubmit(nickname: string): Promise<void>;
  onLogout(): Promise<boolean>;
}) {
  const mobile = useMobileAuth();
  const inputId = useId();
  const inputRef = useRef<HTMLInputElement>(null);
  const mountedRef = useRef(true);
  const [draft, setDraft] = useState(suggestedNickname);
  const [busy, setBusy] = useState<"" | "save" | "logout">("");
  const [error, setError] = useState("");

  useEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; };
  }, []);

  useEffect(() => {
    setDraft(suggestedNickname);
    setError("");
    inputRef.current?.focus({ preventScroll: true });
  }, [suggestedNickname]);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const trimmed = draft.trim();
    if (!trimmed) {
      setError("请输入昵称");
      inputRef.current?.focus();
      return;
    }
    let parsed: string;
    try {
      parsed = parseNicknameInput(draft);
    } catch (e) {
      setError(userErrorText(e, "请输入有效昵称"));
      inputRef.current?.focus();
      return;
    }
    setBusy("save");
    setError("");
    try {
      await onSubmit(parsed);
    } catch (e) {
      if (!mountedRef.current) return;
      setError(userErrorText(e, "设置昵称失败，请重试"));
      setBusy("");
      inputRef.current?.focus();
    }
  }

  async function handleLogout() {
    if (busy) return;
    setBusy("logout");
    setError("");
    try {
      const left = await onLogout();
      if (!left && mountedRef.current) {
        setBusy("");
      }
    } catch {
      if (mountedRef.current) {
        setError("退出未完成，请重试");
        setBusy("");
      }
    }
  }

  return (
    <DuoAuthStage nickname saving={!!busy}>
      <div className="login-card-header"><BrandMark size={38} /><h1>怎么称呼你</h1></div>
      <form className="login-form" noValidate onSubmit={(event) => void submit(event)}>
        <div className="field">
          <label className="field-label" htmlFor={inputId}>昵称</label>
          <div className={error ? "input-box is-error" : "input-box"}>
            <input
              ref={inputRef}
              id={inputId}
              name="nickname"
              type="text"
              autoFocus
              required
              maxLength={NICKNAME_MAX_LENGTH}
              autoComplete="nickname"
              disabled={!mobile && !!busy}
              aria-invalid={error ? true : undefined}
              placeholder="输入你的昵称"
              value={draft}
              onChange={(event) => {
                if (busy) return;
                setDraft(event.target.value);
                if (error) setError("");
              }}
            />
          </div>
        </div>
        {error && <p className="login-error" role="alert">{error}</p>}
        <button className="primary" disabled={!!busy}>{busy === "save" ? "正在进入…" : "进入 NexBot"}</button>
      </form>
      <div className="login-card-footer">
        <button type="button" className="login-logout-link" disabled={!!busy} onClick={() => void handleLogout()}>
          {busy === "logout" ? "正在退出…" : "退出登录"}
        </button>
      </div>
    </DuoAuthStage>
  );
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

function isHomeRoute() {
  return !desktop && ["#home", "#top", "#features", "#platforms", "#start", "#login", "#register"].includes(window.location.hash);
}

export function LoginGate({ children, initialStatus }: { children: ReactNode; initialStatus?: Promise<IdentityStatus | undefined> }) {
  const mobile = useMobileAuth();
  const [firstChat, setFirstChat] = useState<string>();
  const startup = useRef(initialStatus);
  const [home, setHome] = useState(isHomeRoute);
  useEffect(() => {
    const navigate = () => { setHome(isHomeRoute()); };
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
  const workspaceReadyConfirmedRef = useRef("");
  const workspaceReadyInFlightRef = useRef<{ key: string; promise: Promise<void> } | null>(null);
  const [verifying, setVerifying] = useState(false);
  const requestWorkspaceReady = useCallback((key: string) => {
    if (!key || desktop?.platform !== "win32" || !desktop.workspaceReady) return;
    if (workspaceReadyConfirmedRef.current === key || workspaceReadyInFlightRef.current?.key === key) return;
    const entry: { key: string; promise: Promise<void> } = { key, promise: Promise.resolve() };
    entry.promise = Promise.resolve(desktop.workspaceReady())
      .then((res) => {
        const confirmed = !res || typeof res !== "object" || (res as { ready?: unknown }).ready !== false;
        if (confirmed && checkedStatus.current?.authenticated && checkedStatus.current.account?.needsNickname !== true) {
          const liveKey = JSON.stringify([checkedStatus.current.coreId, checkedStatus.current.sessionId]);
          if (liveKey === key) workspaceReadyConfirmedRef.current = key;
        }
      })
      .catch(() => {})
      .finally(() => {
        if (workspaceReadyInFlightRef.current === entry) workspaceReadyInFlightRef.current = null;
      });
    workspaceReadyInFlightRef.current = entry;
  }, []);
  const refresh = useCallback(async (background = false, denied = checkingDenial.current) => {
    if (loggingOut.current || returningToLogin.current || checkInFlight.current !== undefined) return;
    if (background && Date.now() - lastCheckedAt.current < FOREGROUND_CHECK_MIN_INTERVAL) return;
    const current = ++generation.current;
    const reqVersion = getSessionAuthVersion();
    checkInFlight.current = current;
    checkingDenial.current = denied;
    setVerifying(denied);
    const verifyUnauthenticatedWithAuthority = async (
      attemptGen: number,
      versionAtRequest: SessionAuthVersion,
      fallbackResult?: IdentityStatus,
    ): Promise<"handled" | "invalidated"> => {
      if (!desktop?.checkSessionAuth) return "invalidated";
      // Consult Daemon authority BEFORE ever clearing login on HTTP 200 `{ authenticated: false }`
      // or HTTP 401/403 errors (S2.09 / R05).
      const authority = await desktop.checkSessionAuth(versionAtRequest).catch(() => ({
        action: "network_error" as const,
        session: undefined,
      }));
      if (attemptGen !== generation.current || loggingOut.current) return "handled";
      const rotatedWhileWaiting = isSessionVersionNewer(getSessionAuthVersion(), versionAtRequest);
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
        if (attemptGen !== generation.current || loggingOut.current) return "handled";
        if (retried?.authenticated) {
          const prev = checkedStatus.current;
          if (prev?.authenticated && (prev.sessionId !== retried.sessionId || prev.coreId !== retried.coreId)) {
            clearLocalCache();
          }
          const merged = mergeAuthenticatedStatus(prev, retried);
          const prevUnlockedKey = prev?.authenticated && prev.account?.needsNickname !== true
            ? JSON.stringify([prev.coreId, prev.sessionId])
            : "";
          checkingDenial.current = false;
          setVerifying(false);
          checkedStatus.current = merged;
          lastCheckedAt.current = Date.now();
          setFailedChecks(0);
          setError("");
          setStatus((currentStatus) => mergeAuthenticatedStatus(currentStatus, merged));
          if (merged.account?.needsNickname !== true) {
            const nextKey = JSON.stringify([merged.coreId, merged.sessionId]);
            if (prevUnlockedKey === nextKey) requestWorkspaceReady(nextKey);
          }
          return "handled";
        }
        // Daemon confirmed session is still valid/newer: treat stale unauthenticated response as transient (S2.09).
        checkingDenial.current = false;
        setVerifying(false);
        lastCheckedAt.current = -Infinity;
        setFailedChecks(failures => failures + 1);
        setError("登录状态同步中，请稍后重试");
        return "handled";
      }
      if (authority.action !== "invalidated") {
        lastCheckedAt.current = -Infinity;
        setFailedChecks(failures => failures + 1);
        setError("网络暂不可用，请重试");
        return "handled";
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
          lastCheckedAt.current = -Infinity;
          setFailedChecks(failures => failures + 1);
          setError("无法核实登录状态，请重试");
          return "handled";
        }
        if (forgetRes && typeof forgetRes === "object" && forgetRes.kept === true) {
          returningToLogin.current = false;
          checkingDenial.current = false;
          setVerifying(false);
          if (forgetRes.reason === "valid" || forgetRes.reason === "use_newer_token") {
            window.dispatchEvent(new Event("nex-session-rotated"));
            setError("");
          } else {
            lastCheckedAt.current = -Infinity;
            setFailedChecks(failures => failures + 1);
            setError("网络暂不可用，请重试");
          }
          return "handled";
        }
        checkingDenial.current = false;
        setVerifying(false);
        window.dispatchEvent(new Event("nex-session-expired"));
        clearLocalCache();
        checkedStatus.current = fallbackResult;
        setStatus(undefined);
        setLoading(true);
        return "handled";
      }
      checkingDenial.current = false;
      setVerifying(false);
      window.dispatchEvent(new Event("nex-session-expired"));
      return "invalidated";
    };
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
        const outcome = await verifyUnauthenticatedWithAuthority(current, reqVersion, result);
        if (outcome === "handled" || current !== generation.current || loggingOut.current) return;
      }
      checkingDenial.current = false;
      setVerifying(false);
      const saved = checkedStatus.current;
      if (saved?.authenticated && (!result.authenticated || saved.sessionId !== result.sessionId || saved.coreId !== result.coreId)) clearLocalCache();
      const merged = mergeAuthenticatedStatus(saved, result);
      checkedStatus.current = merged;
      lastCheckedAt.current = Date.now();
      setFailedChecks(0);
      if (merged.authenticated) setError("");
      if (!merged.authenticated && desktop?.forgetLogin) {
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
      const prevUnlockedKey = saved?.authenticated && saved.account?.needsNickname !== true
        ? JSON.stringify([saved.coreId, saved.sessionId])
        : "";
      setStatus((currentStatus) => mergeAuthenticatedStatus(currentStatus, merged));
      if (merged.authenticated && merged.account?.needsNickname !== true) {
        const nextKey = JSON.stringify([merged.coreId, merged.sessionId]);
        if (prevUnlockedKey === nextKey) requestWorkspaceReady(nextKey);
      }
    }
    catch (e) {
      if (current === generation.current) {
        const saved = checkedStatus.current;
        const httpStatus = e instanceof Error && "status" in e ? (e as { status?: unknown }).status : undefined;
        const is401 = httpStatus === 401;
        const is403 = httpStatus === 403;
        if (saved?.authenticated && desktop?.checkSessionAuth && (is401 || is403)) {
          const outcome = await verifyUnauthenticatedWithAuthority(current, reqVersion);
          if (outcome === "handled" || current !== generation.current || loggingOut.current) return;
          checkingDenial.current = false;
          setVerifying(false);
          checkedStatus.current = undefined;
          clearLocalCache();
          setStatus(undefined);
          lastCheckedAt.current = -Infinity;
          setFailedChecks(failures => failures + 1);
          setError(userErrorText(e, "无法验证登录，请重试"));
          return;
        }
        // In plain browsers (no desktop.checkSessionAuth), Core's GET /api/auth/status never uses 403
        // for session expiry (it returns 200 { authenticated: false } or 401); treat 403 on an
        // authenticated session as a transient proxy/WAF error rather than clearing login state.
        const expiredLocally = saved?.expiresAt !== undefined && saved.expiresAt <= Date.now();
        if (is401 || !saved?.authenticated || expiredLocally) {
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
  /** Logout and account deletion leave the same way: Core first, then this device's cache, then the login screen. Returns false if kept by a newer session. */
  async function leave(revoke: () => Promise<boolean | void>): Promise<boolean> {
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
        loggingOut.current = false;
        lastCheckedAt.current = -Infinity;
        await refresh(false);
        return false;
      }
      await purgeLocalCache();
      resetSessionAuthVersion();
      if (desktop?.forgetLogin) {
        const forgetRes = await desktop.forgetLogin();
        if (forgetRes && typeof forgetRes === "object" && forgetRes.kept === true) {
          setConfirmExit(undefined);
          window.dispatchEvent(new Event("nex-session-rotated"));
          loggingOut.current = false;
          lastCheckedAt.current = -Infinity;
          await refresh(false);
          return false;
        }
        return true;
      }
      checkedStatus.current = undefined;
      setConfirmExit(undefined); setStatus(undefined); setError("");
      loggingOut.current = false; await refresh();
      return true;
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
  const deleteAccount = async () => { await leave(async () => { await api("account/delete", { confirm: "DELETE" }); await api("auth/logout", {}).catch(() => {}); }); };
  const clearAuthError = useCallback(() => setError(""), []);
  const workspaceReadyKey = status?.authenticated && status.account?.needsNickname !== true
    ? JSON.stringify([status.coreId, status.sessionId])
    : "";
  useEffect(() => {
    if (!workspaceReadyKey) {
      workspaceReadyConfirmedRef.current = "";
      return;
    }
    if (workspaceReadyConfirmedRef.current && workspaceReadyConfirmedRef.current !== workspaceReadyKey) {
      workspaceReadyConfirmedRef.current = "";
    }
    requestWorkspaceReady(workspaceReadyKey);
    if (desktop?.platform !== "win32") return;
    const retryReady = () => {
      if (document.visibilityState !== "hidden") requestWorkspaceReady(workspaceReadyKey);
    };
    window.addEventListener("online", retryReady);
    window.addEventListener("nex-session-rotated", retryReady);
    document.addEventListener("visibilitychange", retryReady);
    return () => {
      window.removeEventListener("online", retryReady);
      window.removeEventListener("nex-session-rotated", retryReady);
      document.removeEventListener("visibilitychange", retryReady);
    };
  }, [workspaceReadyKey, requestWorkspaceReady]);
  /** Every sign-in method ends here with Core's login result, exactly as the password path always has. */
  async function finish(session: LoginSession) {
    await desktop?.rememberLogin?.(session);
    if (!desktop || window.location.hash === "#register" || window.location.hash === "#login") {
      history.replaceState(null, "", `${location.pathname}${location.search}#workspace`);
      setHome(false);
    }
    ++generation.current;
    checkInFlight.current = undefined;
    await refresh();
  }
  const syncUserProfile = useCallback((profile: UserProfile, expectedSession?: { coreId: string; sessionId?: string }) => {
    const nextChecked = applyUserProfile(checkedStatus.current, profile, expectedSession);
    if (nextChecked !== checkedStatus.current) checkedStatus.current = nextChecked;
    setStatus((prev) => applyUserProfile(prev, profile, expectedSession));
  }, []);
  const syncNicknameQuota = useCallback((quota: UserNicknameQuota, expectedSession?: { coreId: string; sessionId?: string }) => {
    const nextChecked = applyNicknameQuota(checkedStatus.current, quota, expectedSession);
    if (nextChecked !== checkedStatus.current) checkedStatus.current = nextChecked;
    setStatus((prev) => applyNicknameQuota(prev, quota, expectedSession));
  }, []);
  const updateNickname = useCallback(async (nickname: string): Promise<UserProfile> => {
    const active = checkedStatus.current;
    const expectedSession = active?.authenticated
      ? { coreId: active.coreId, sessionId: active.sessionId }
      : undefined;
    try {
      const profile = await api<UserProfile>("user/nickname", { nickname });
      const live = checkedStatus.current;
      if (expectedSession && (!live?.authenticated || live.coreId !== expectedSession.coreId || live.sessionId !== expectedSession.sessionId)) {
        return profile;
      }
      syncUserProfile(profile, expectedSession);
      if (isMobileAuthViewport() && live?.account?.needsNickname && checkedStatus.current?.account?.needsNickname === false) {
        setFirstChat(JSON.stringify([live.coreId, live.sessionId]));
      }
      return profile;
    } catch (e) {
      const quota = (e as { quota?: unknown })?.quota;
      const live = checkedStatus.current;
      if (
        isNicknameQuota(quota)
        && (!expectedSession || (live?.authenticated && live.coreId === expectedSession.coreId && live.sessionId === expectedSession.sessionId))
      ) {
        syncNicknameQuota(quota, expectedSession);
      }
      throw e;
    }
  }, [mobile, syncUserProfile, syncNicknameQuota]);

  // Only the first workspace mount after this session's successful nickname save.
  useEffect(() => {
    if (firstChat && !status?.account?.needsNickname) setFirstChat(undefined);
  }, [firstChat, status]);

  if (status?.authenticated) {
    const providerKey = JSON.stringify([status.coreId, status.sessionId]);
    if (status.account?.needsNickname === true) {
      const submittedCoreId = status.coreId;
      const submittedSessionId = status.sessionId;
      return (
        <Account.Provider key={providerKey} value={{ status, logout: async () => { await logout(); }, deleteAccount: async () => { setConfirmExit("delete"); }, updateNickname, syncUserProfile }}>
          <main className="login-screen">
            <NicknameOnboardingCard
              suggestedNickname={status.account.suggestedNickname ?? ""}
              onSubmit={async (nickname) => {
                await updateNickname(nickname);
                const live = checkedStatus.current;
                if (!live?.authenticated || live.coreId !== submittedCoreId || live.sessionId !== submittedSessionId) {
                  return;
                }
                if (!desktop && home) {
                  history.replaceState(null, "", `${location.pathname}${location.search}#workspace`);
                  setHome(false);
                }
              }}
              onLogout={logout}
            />
          </main>
        </Account.Provider>
      );
    }
    return <Account.Provider key={providerKey} value={{ status, openDefaultChat: mobile && firstChat === providerKey, logout: async () => { setConfirmExit("logout"); }, deleteAccount: async () => { setConfirmExit("delete"); }, updateNickname, syncUserProfile }}>
      {/* Keep the workspace mounted so returning home preserves drafts and the selected conversation. */}
      <div data-auth-workspace={mobile || undefined} inert={verifying} style={{ display: home || (verifying && failedChecks > 0) ? "none" : "contents" }}>{children}</div>
      {!home && verifying && failedChecks > 0 && <main className="boot"><p role="alert">{error}</p><button onClick={() => void refresh()}>重新检查</button></main>}
      {!home && !verifying && failedChecks > 0 && error && (
        <div className="auth-transient-banner" role="status" aria-live="polite">
          <span>{error}</span>
          <button type="button" onClick={() => void refresh()}>重新检查</button>
        </div>
      )}
      {home && <Suspense fallback={null}><HomePage signedIn/></Suspense>}
      {!verifying && confirmExit && <AccountExitConfirmation key={confirmExit} kind={confirmExit} close={() => setConfirmExit(undefined)} confirm={confirmExit === "delete" ? deleteAccount : async () => { await logout(); }}/>}
    </Account.Provider>;
  }
  const splash = <main className={desktop ? "boot" : "home-splash"} aria-busy="true"><LaunchMascot/></main>;
  if (loading && !status) return splash;
  const errorLine = error ? <p className="login-error" role="alert">{error}</p> : null;
  const card = (
    <DuoAuthStage>
      {loading ? (
        <>
          <div className="login-card-header"><BrandMark size={38} /><h1>登录或注册 NexBot</h1></div>
          <p className="login-checking" role="status">正在检查登录状态…</p>
          {errorLine}
          <LegalFooter onError={setError} />
        </>
      ) : !status?.initialized && !status?.canInitialize ? (
        <>
          <div className="login-card-header"><BrandMark size={38} /><h1>登录或注册 NexBot</h1></div>
          <p className="login-subtle-copy">暂时无法登录，请稍后重试。</p>
          <button type="button" className="login-secondary-btn" onClick={() => void refresh()}>重新检查</button>
          {errorLine}
          <LegalFooter onError={setError} />
        </>
      ) : (
        <LoginMethods passwordOnly={!status?.initialized} error={error} setError={setError} finish={finish} />
      )}
    </DuoAuthStage>
  );
  // Browsers get the public homepage; desktop and Android shells keep the bare login screen.
  if (!desktop) return <Suspense fallback={splash}><HomePage login={card} hasAuthError={Boolean(error)} onAuthClose={clearAuthError}/></Suspense>;
  return <main className="login-screen">{card}</main>;
}
