import { userErrorText } from "../../lib/http-errors";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertCircle, ArrowLeft, Check, Copy, ExternalLink, KeyRound, LoaderCircle, Pencil, Plus, RefreshCw, SquareTerminal, Trash2, X } from "lucide-react";
import {
  CLI_ACCOUNT_ENGINES,
  cliAgyPoolGatewayUrl,
  cliApiBaseUrl,
  defaultCliAccountId,
  isCliModel,
  supportsCliApi,
  type CliAccountEngine,
  type CliAccountView,
  type CliAgyPoolLocalImport,
  type CliShellImport,
  type CliAuthFlowView,
  type CliAuthMethod,
} from "../../../shared/cli-agents";
import {
  authCancel,
  authStart,
  authSubmit,
  cliErrorText,
  fetchAccounts,
  fetchAccountSupport,
  fetchHarnessStatus,
  fetchModels,
  importShellAccounts,
  installHarness,
  probeAccounts,
  removeAccount,
  scanAgyPool,
  scanShellAccounts,
  setDefaultAccount,
  upsertAccount,
} from "./api";
import { CliStream } from "./stream";
import { AGENT_LABEL } from "./session-model";
import { HarnessMark } from "./tokendance/HarnessMark";
import {
  AccountUsage,
  accountDefaultLabel,
  accountHost,
  accountStatusMeta,
  agyPoolAccountAction,
  defaultAgyAccountFallback,
  resolveInitialAccountRoute,
} from "./AccountWeeklyQuota";
import { saveNewSessionAccount } from "./composer-additions";
import { providerProblem, tidyEndpoint } from "../credential-shapes";
import { Switch } from "../ui/Switch";
import "./cli-accounts.css";

export interface AccountManagerDialogProps {
  deviceId: string;
  deviceName: string;
  isCurrentDevice?: boolean;
  initialAccounts?: readonly CliAccountView[];
  /** Optional shared stream from CliAgentsWorkspace; when omitted, an ephemeral stream is used while open. */
  stream?: CliStream;
  /** Jump directly into the login screen for this account. */
  initialAuthAccountId?: string;
  /** Render only the inner body inside a parent dialog (e.g. DeviceManageDialog). */
  embedded?: boolean;
  /** Increment to trigger an explicit account probe while embedded. */
  refreshKey?: number;
  onSubViewChange?(inSub: boolean): void;
  onAccountsChange?(accounts: CliAccountView[]): void;
  onClose(): void;
}

type View =
  | { kind: "list" }
  | { kind: "form"; engine: CliAccountEngine; editing?: CliAccountView }
  | { kind: "pool"; editing?: CliAccountView }
  | { kind: "auth"; account: CliAccountView }
  | { kind: "shell" }
  | { kind: "confirmRemove"; account: CliAccountView };

type PoolStepKey = "install" | "login" | "register" | "heartbeat" | "models";
type PoolStepStatus = "pending" | "running" | "done" | "error";

interface PoolStepState {
  key: PoolStepKey;
  label: string;
  status: PoolStepStatus;
  detail?: string;
}

interface PoolConnectState {
  mode: "code" | "import" | "edit";
  gatewayUrl: string;
  accountName: string;
  team: boolean;
  accountId?: string;
  modelCount?: number;
  needsLogin?: boolean;
  failedStep?: PoolStepKey;
  done?: boolean;
  steps: PoolStepState[];
}

const POOL_STEP_ORDER: readonly PoolStepKey[] = ["install", "login", "register", "heartbeat", "models"];

function poolDefaultName(gatewayUrl: string): string {
  const raw = gatewayUrl.trim();
  if (!raw) return "";
  try {
    return new URL(raw).hostname.replace(/^\[|\]$/g, "");
  } catch {
    return "";
  }
}

function initialPoolSteps(mode: PoolConnectState["mode"]): PoolStepState[] {
  return [
    { key: "install", label: "检查 Antigravity CLI", status: "pending" },
    { key: "login", label: "检查本机登录", status: "pending" },
    { key: "register", label: mode === "import" ? "导入本机账号池" : mode === "edit" ? "更新账号池配置" : "注册账号池", status: "pending" },
    { key: "heartbeat", label: "确认连接", status: "pending" },
    { key: "models", label: "读取模型列表", status: "pending" },
  ];
}

export function AccountManagerDialog({
  deviceId,
  deviceName,
  isCurrentDevice = false,
  initialAccounts,
  stream,
  initialAuthAccountId,
  embedded = false,
  refreshKey,
  onSubViewChange,
  onAccountsChange,
  onClose,
}: AccountManagerDialogProps) {
  const [accounts, setAccounts] = useState<CliAccountView[]>(() => [...(initialAccounts ?? [])]);
  const [view, setView] = useState<View>(() => resolveInitialAccountRoute(initialAuthAccountId, initialAccounts));
  const [probing, setProbing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [flow, setFlow] = useState<CliAuthFlowView | null>(null);
  const [copied, setCopied] = useState(false);

  // Form state
  const startsWith = view.kind === "form" || view.kind === "pool" ? view.editing : undefined;
  const [name, setName] = useState(startsWith?.name ?? "");
  const [useApi, setUseApi] = useState(Boolean(view.kind === "form" && startsWith?.api));
  const [baseUrl, setBaseUrl] = useState(view.kind === "form" ? (startsWith?.api?.baseUrl ?? "") : "");
  const [apiKey, setApiKey] = useState("");
  const [model, setModel] = useState(view.kind === "form" ? (startsWith?.api?.model ?? "") : "");
  const [team, setTeam] = useState(view.kind === "pool" ? (startsWith ? startsWith.team === true : true) : startsWith?.team === true);
  const [support, setSupport] = useState({ api: false, shell: false, pool: false });
  const [shell, setShell] = useState<{ imports: CliShellImport[]; picked: ReadonlySet<string> } | null>(null);
  const [sharedHome, setSharedHome] = useState(true);
  const [configDir, setConfigDir] = useState("");
  const [mainDir, setMainDir] = useState("");
  const [poolUrl, setPoolUrl] = useState(view.kind === "pool" ? (startsWith?.agyPool?.gatewayUrl ?? "") : "");
  const [poolCode, setPoolCode] = useState("");
  const [poolImport, setPoolImport] = useState<CliAgyPoolLocalImport | null>(null);
  const [poolProgress, setPoolProgress] = useState<PoolConnectState | null>(null);

  // Auth input state
  const [codexMethod, setCodexMethod] = useState<CliAuthMethod>("device");
  const [claudeType, setClaudeType] = useState<"sub" | "console">("sub");
  const [authInput, setAuthInput] = useState("");

  const expectedFlowRef = useRef<{ deviceId: string; accountId: string; flowId: string } | null>(null);
  const poolRunRef = useRef(0);
  const poolPendingResumeRef = useRef<(() => void) | null>(null);
  const poolNameEditedRef = useRef(view.kind === "pool" && Boolean(startsWith));
  const onAccountsChangeRef = useRef(onAccountsChange);
  onAccountsChangeRef.current = onAccountsChange;

  const updateAccounts = useCallback((next: CliAccountView[]) => {
    setAccounts(next);
    onAccountsChangeRef.current?.(next);
  }, []);

  const refresh = useCallback(async (probe: boolean) => {
    setProbing(true);
    setError("");
    try {
      const next = probe ? await probeAccounts(deviceId, undefined, true) : await fetchAccounts(deviceId);
      updateAccounts(next);
    } catch (err) {
      setError(cliErrorText(err, "读取账号失败"));
    } finally {
      setProbing(false);
    }
  }, [deviceId, updateAccounts]);

  useEffect(() => {
    void refresh(true);
  }, [refresh]);

  useEffect(() => {
    let live = true;
    fetchAccountSupport(deviceId).then((next) => { if (live) setSupport(next); }).catch(() => undefined);
    return () => { live = false; };
  }, [deviceId]);

  const refreshPoolImport = useCallback(() => {
    if (!support.pool) return;
    scanAgyPool(deviceId).then((next) => setPoolImport(next)).catch(() => undefined);
  }, [deviceId, support.pool]);

  useEffect(() => {
    if (!support.pool) {
      setPoolImport(null);
      return;
    }
    let live = true;
    scanAgyPool(deviceId).then((next) => { if (live) setPoolImport(next); }).catch(() => undefined);
    return () => { live = false; };
  }, [deviceId, support.pool]);

  const prevRefreshKeyRef = useRef(refreshKey ?? 0);
  useEffect(() => {
    const next = refreshKey ?? 0;
    if (next > prevRefreshKeyRef.current) {
      prevRefreshKeyRef.current = next;
      void refresh(true);
    }
  }, [refreshKey, refresh]);

  useEffect(() => {
    onSubViewChange?.(view.kind !== "list");
  }, [onSubViewChange, view.kind]);

  useEffect(() => {
    const owned = !stream;
    const s = stream ?? new CliStream();
    const off = s.on((event) => {
      if (event.type !== "message") return;
      const msg = event.message;
      if (msg.type === "cli.accounts" && msg.deviceId === deviceId) {
        updateAccounts(msg.accounts);
      } else if (msg.type === "cli.auth") {
        const expected = expectedFlowRef.current;
        // Strictly ignore cli.auth events unless deviceId, accountId, AND flowId all match our initiated flow.
        if (!expected || msg.flow.deviceId !== expected.deviceId || msg.flow.accountId !== expected.accountId || msg.flow.flowId !== expected.flowId) {
          return;
        }
        setFlow((curr) => (curr && curr.flowId === msg.flow.flowId && curr.updatedAt > msg.flow.updatedAt ? curr : msg.flow));
        if (msg.flow.phase === "succeeded") {
          expectedFlowRef.current = null;
          void refresh(false);
          const resume = poolPendingResumeRef.current;
          if (resume) {
            poolPendingResumeRef.current = null;
            resume();
          }
        } else if (msg.flow.phase === "failed" || msg.flow.phase === "cancelled") {
          expectedFlowRef.current = null;
        }
      }
    });
    const release = owned ? s.subscribeList() : undefined;
    if (owned) s.start();
    return () => {
      off();
      release?.();
      if (owned) s.stop();
    };
  }, [stream, deviceId, updateAccounts, refresh]);

  const cancelActiveFlow = useCallback(async () => {
    const expected = expectedFlowRef.current;
    if (!expected) return;
    expectedFlowRef.current = null;
    await authCancel(expected.deviceId, expected.flowId).catch(() => undefined);
  }, []);

  const handleClose = useCallback(() => {
    void cancelActiveFlow();
    onClose();
  }, [cancelActiveFlow, onClose]);

  useEffect(() => {
    if (!embedded) return;
    return () => {
      void cancelActiveFlow();
    };
  }, [embedded, cancelActiveFlow]);

  const openForm = (engine: CliAccountEngine, editing?: CliAccountView) => {
    setError("");
    setName(editing?.name ?? "");
    setUseApi(Boolean(editing?.api));
    setBaseUrl(editing?.api?.baseUrl ?? "");
    setApiKey("");
    setModel(editing?.api?.model ?? "");
    setTeam(editing?.team === true);
    setSharedHome(editing ? editing.sharedHome : engine === "codex");
    setConfigDir("");
    setMainDir("");
    setView({ kind: "form", engine, editing });
  };

  const openPool = (editing?: CliAccountView) => {
    poolRunRef.current += 1;
    poolPendingResumeRef.current = null;
    poolNameEditedRef.current = Boolean(editing);
    setError("");
    setFlow(null);
    setPoolProgress(null);
    setPoolUrl(editing?.agyPool?.gatewayUrl ?? "");
    setPoolCode("");
    setName(editing?.name ?? "");
    setTeam(editing ? editing.team === true : true);
    setView({ kind: "pool", editing });
    refreshPoolImport();
  };

  const openAuth = (account: CliAccountView) => {
    setError("");
    setFlow(null);
    setAuthInput("");
    setCopied(false);
    setCodexMethod("device");
    setClaudeType("sub");
    setView({ kind: "auth", account });
  };

  const submitForm = async (e: React.FormEvent) => {
    e.preventDefault();
    if (view.kind !== "form" || busy) return;
    const trimmed = name.trim();
    if (!trimmed) {
      setError("请输入账号名称");
      return;
    }
    const isApi = useApi && supportsCliApi(view.engine);
    let endpoint = baseUrl.trim();
    const trimmedKey = apiKey.trim();
    const trimmedModel = model.trim();
    if (isApi) {
      endpoint = tidyEndpoint(endpoint, "").endpoint;
      // Claude Code adds /v1/messages itself.
      if (view.engine === "claude") endpoint = endpoint.replace(/\/v1\/?$/i, "");
      setBaseUrl(endpoint);
      const problem = providerProblem("endpoint", endpoint)
        ?? (cliApiBaseUrl(endpoint) ? undefined : "接口地址包含不支持的字符")
        ?? providerProblem("apiKey", apiKey, Boolean(view.editing?.api))
        ?? (trimmedKey && !/^[\x21-\x7e]+$/.test(trimmedKey) ? "API Key 仅支持英文可见字符" : undefined)
        ?? (trimmedModel && !isCliModel(trimmedModel) ? "默认模型名称格式无效" : undefined);
      if (problem) {
        setError(problem);
        return;
      }
    }
    setBusy(true);
    setError("");
    try {
      const saved = await upsertAccount(deviceId, {
        ...(view.editing ? { id: view.editing.id } : {}),
        engine: view.engine,
        name: trimmed,
        ...(isApi ? { api: { baseUrl: endpoint, ...(trimmedKey ? { key: trimmedKey } : {}), model: trimmedModel } } : {}),
        ...(support.api && !view.editing?.isDefault ? { team } : {}),
        ...(view.engine === "codex" && !isApi ? { sharedHome } : {}),
        ...(configDir.trim() ? { configDir: configDir.trim() } : {}),
        ...(view.engine === "codex" && mainDir.trim() ? { mainDir: mainDir.trim() } : {}),
      });
      await refresh(false);
      setApiKey("");
      if (!view.editing && !saved.api && saved.status !== "ok") {
        openAuth(saved);
      } else {
        setView({ kind: "list" });
      }
    } catch (err) {
      setError(cliErrorText(err, "保存账号失败"));
    } finally {
      setBusy(false);
    }
  };

  const runPoolConnect = async (opts: {
    mode: PoolConnectState["mode"];
    gatewayUrl: string;
    accountName: string;
    team: boolean;
    accessCode?: string;
    existingId?: string;
    existingIsDefault?: boolean;
    startFrom?: PoolStepKey;
    prevSteps?: PoolStepState[];
  }) => {
    const runId = ++poolRunRef.current;
    poolPendingResumeRef.current = null;
    const startIdx = POOL_STEP_ORDER.indexOf(opts.startFrom ?? "install");
    let steps: PoolStepState[] = (opts.prevSteps ?? initialPoolSteps(opts.mode)).map((step, idx) =>
      idx < startIdx ? { ...step, status: "done" } : { ...step, status: "pending", detail: undefined },
    );
    let connectedId = opts.existingId;

    const pushProgress = (patch: Partial<PoolConnectState> = {}) => {
      if (poolRunRef.current !== runId) return;
      setPoolProgress({
        mode: opts.mode,
        gatewayUrl: opts.gatewayUrl,
        accountName: opts.accountName,
        team: opts.team,
        ...(connectedId ? { accountId: connectedId } : {}),
        steps: [...steps],
        ...patch,
      });
    };

    const setStep = (key: PoolStepKey, status: PoolStepStatus, detail?: string) => {
      steps = steps.map((s) => (s.key === key ? { ...s, status, detail } : s));
      pushProgress();
    };

    setBusy(true);
    setError("");
    pushProgress();

    try {
      // 1. Ensure Antigravity CLI is installed (auto-install if absent).
      if (startIdx <= 0) {
        setStep("install", "running");
        const harnesses = await fetchHarnessStatus(deviceId).catch(() => []);
        if (poolRunRef.current !== runId) return;
        const agy = harnesses.find((h) => h.engine === "agy");
        if (!agy?.installed) {
          setStep("install", "running", "正在安装 Antigravity CLI…");
          const installed = await installHarness(deviceId, "agy");
          if (poolRunRef.current !== runId) return;
          setStep("install", "done", installed.version ? `v${installed.version}` : "已安装");
        } else {
          setStep("install", "done", agy.version ? `v${agy.version}` : "已安装");
        }
      }

      // 2. Ensure this computer has a local Antigravity Google sign-in.
      if (startIdx <= 1) {
        setStep("login", "running");
        const builtInId = defaultCliAccountId("agy");
        const probed = await probeAccounts(deviceId, builtInId, false).catch(() => accounts);
        if (poolRunRef.current !== runId) return;
        const builtIn = probed.find((a) => a.id === builtInId);
        if (builtIn && builtIn.status === "unauth") {
          setStep("login", "running", "需要先登录本机 Antigravity");
          pushProgress({ needsLogin: true });
          poolPendingResumeRef.current = () => {
            void runPoolConnect({
              ...opts,
              existingId: connectedId,
              startFrom: "register",
              prevSteps: steps.map((s) => (s.key === "login" ? { ...s, status: "done", detail: "已登录" } : s)),
            });
          };
          setBusy(false);
          return;
        }
        setStep("login", "done", "已就绪");
      }

      // 3. Register / import / update pool account. Never re-register once connectedId is saved.
      if (startIdx <= 2) {
        setStep("register", "running");
        const saved = await upsertAccount(deviceId, {
          ...(connectedId ? { id: connectedId } : {}),
          engine: "agy",
          name: opts.accountName,
          agyPool: {
            gatewayUrl: opts.gatewayUrl,
            ...(opts.mode === "import" ? { importLocal: true } : {}),
            ...(opts.accessCode ? { accessCode: opts.accessCode } : {}),
          },
          ...((support.api || support.pool) && !opts.existingIsDefault ? { team: opts.team } : {}),
        });
        if (poolRunRef.current !== runId) return;
        connectedId = saved.id;
        setPoolCode("");
        setStep("register", "done", opts.mode === "import" ? "已导入" : "已注册");
      }

      // 4. Confirm machine token with heartbeat.
      if (startIdx <= 3) {
        if (!connectedId) throw new Error("账号未保存");
        setStep("heartbeat", "running");
        const probedList = await probeAccounts(deviceId, connectedId, false);
        if (poolRunRef.current !== runId) return;
        const probed = probedList.find((a) => a.id === connectedId);
        if (!probed || probed.status !== "ok") {
          throw new Error(probed?.statusDetail || "账号池连接确认失败");
        }
        setStep("heartbeat", "done", "正常");
      }

      // 5. Read model list through the account pool.
      if (startIdx <= 4) {
        if (!connectedId) throw new Error("账号未保存");
        setStep("models", "running");
        const catalog = await fetchModels(deviceId, "agy", connectedId);
        if (poolRunRef.current !== runId) return;
        if (!catalog.models.length) throw new Error("账号池未返回可用模型");
        setStep("models", "done", `${catalog.models.length} 个模型`);
        await refresh(false);
        refreshPoolImport();
        pushProgress({ done: true, modelCount: catalog.models.length });
      }
    } catch (err) {
      if (poolRunRef.current !== runId) return;
      const failedStep = steps.find((s) => s.status === "running")?.key ?? opts.startFrom ?? "register";
      const message = cliErrorText(err, "接入失败");
      steps = steps.map((s) => (s.key === failedStep ? { ...s, status: "error", detail: message } : s));
      pushProgress({ failedStep });
      if (connectedId) void refresh(false);
    } finally {
      if (poolRunRef.current === runId) setBusy(false);
    }
  };

  const startLocalPoolImport = (gatewayUrl: string) => {
    const hostName = poolDefaultName(gatewayUrl) || accountHost(gatewayUrl);
    const trimmedName = (view.kind === "pool" && poolNameEditedRef.current ? name.trim() : "") || hostName;
    const allowTeam = view.kind === "pool" ? team : true;
    setError("");
    setFlow(null);
    setPoolUrl(gatewayUrl);
    setPoolCode("");
    setName(trimmedName);
    setTeam(allowTeam);
    setView({ kind: "pool" });
    void runPoolConnect({ mode: "import", gatewayUrl, accountName: trimmedName, team: allowTeam });
  };

  const submitPool = async (e: React.FormEvent) => {
    e.preventDefault();
    if (view.kind !== "pool" || busy) return;
    const rawUrl = poolUrl.trim();
    const normalizedUrl = cliAgyPoolGatewayUrl(rawUrl);
    if (!rawUrl) { setError("请输入账号池地址"); return; }
    if (!normalizedUrl) { setError("账号池地址必须是 HTTPS，本机回环地址可使用 HTTP"); return; }
    const trimmedName = name.trim() || poolDefaultName(normalizedUrl);
    if (!trimmedName) { setError("请输入名称"); return; }
    const trimmedCode = poolCode.trim();
    const editing = view.editing;
    const urlChanged = Boolean(editing?.agyPool && editing.agyPool.gatewayUrl !== normalizedUrl);
    if ((!editing || urlChanged) && !trimmedCode) {
      setError("请输入接入码，或使用本机已接入的账号池");
      return;
    }
    if (editing && !urlChanged && !trimmedCode && editing.status === "ok") {
      // Name / team metadata edit only on an already-healthy pool account.
      setBusy(true);
      setError("");
      try {
        await upsertAccount(deviceId, {
          id: editing.id,
          engine: "agy",
          name: trimmedName,
          agyPool: { gatewayUrl: normalizedUrl },
          ...((support.api || support.pool) && !editing.isDefault ? { team } : {}),
        });
        await refresh(false);
        setView({ kind: "list" });
      } catch (err) {
        setError(cliErrorText(err, "保存失败"));
      } finally {
        setBusy(false);
      }
      return;
    }
    void runPoolConnect({
      mode: editing && !trimmedCode ? "edit" : "code",
      gatewayUrl: normalizedUrl,
      accountName: trimmedName,
      team,
      ...(trimmedCode ? { accessCode: trimmedCode } : {}),
      ...(editing ? { existingId: editing.id, existingIsDefault: editing.isDefault } : {}),
    });
  };

  const handleSetDefault = async (account: CliAccountView) => {
    setBusy(true);
    setError("");
    try {
      await setDefaultAccount(deviceId, account.id);
      saveNewSessionAccount(deviceId, account.engine);
      await refresh(false);
    } catch (err) {
      setError(cliErrorText(err, "设置默认失败"));
    } finally {
      setBusy(false);
    }
  };

  const handleRemove = async (account: CliAccountView) => {
    setBusy(true);
    setError("");
    try {
      await removeAccount(deviceId, account.id);
      await refresh(false);
      refreshPoolImport();
      setView({ kind: "list" });
    } catch (err) {
      setError(cliErrorText(err, "移除账号失败"));
    } finally {
      setBusy(false);
    }
  };

  const openShell = async () => {
    setError("");
    setShell(null);
    setView({ kind: "shell" });
    try {
      const imports = await scanShellAccounts(deviceId);
      setShell({ imports, picked: new Set(imports.filter((entry) => !entry.added).map((entry) => entry.id)) });
    } catch (err) {
      setShell({ imports: [], picked: new Set() });
      setError(cliErrorText(err, "读取终端配置失败"));
    }
  };

  const importShell = async () => {
    if (!shell?.picked.size || busy) return;
    setBusy(true);
    setError("");
    try {
      updateAccounts(await importShellAccounts(deviceId, [...shell.picked]));
      setView({ kind: "list" });
    } catch (err) {
      setError(cliErrorText(err, "导入失败"));
    } finally {
      setBusy(false);
    }
  };

  const startAuth = async (account: CliAccountView, method: CliAuthMethod, cType?: "sub" | "console") => {
    setBusy(true);
    setError("");
    setAuthInput("");
    setCopied(false);
    try {
      await cancelActiveFlow();
      const flowId = crypto.randomUUID();
      expectedFlowRef.current = { deviceId, accountId: account.id, flowId };
      const started = await authStart(deviceId, {
        flowId,
        accountId: account.id,
        method,
        ...(account.engine === "claude" && cType ? { claudeType: cType } : {}),
      });
      if (expectedFlowRef.current?.flowId !== flowId) return;
      setFlow((curr) => (curr && curr.flowId === started.flowId && curr.updatedAt > started.updatedAt ? curr : started));
      if (["succeeded", "failed", "cancelled"].includes(started.phase)) {
        expectedFlowRef.current = null;
      }
    } catch (err) {
      expectedFlowRef.current = null;
      setError(cliErrorText(err, "启动登录失败"));
    } finally {
      setBusy(false);
    }
  };

  const submitAuthValue = async (e: React.FormEvent) => {
    e.preventDefault();
    const expected = expectedFlowRef.current;
    if (!flow || !expected || flow.flowId !== expected.flowId || busy || !authInput.trim()) return;
    setBusy(true);
    setError("");
    try {
      const updated = await authSubmit(deviceId, { flowId: flow.flowId, value: authInput.trim() });
      if (expectedFlowRef.current?.flowId === updated.flowId) {
        setFlow((curr) => (curr && curr.flowId === updated.flowId && curr.updatedAt > updated.updatedAt ? curr : updated));
        if (updated.phase === "succeeded") {
          expectedFlowRef.current = null;
          void refresh(false);
          const resume = poolPendingResumeRef.current;
          if (resume) {
            poolPendingResumeRef.current = null;
            resume();
          }
        } else if (updated.phase === "failed" || updated.phase === "cancelled") {
          expectedFlowRef.current = null;
        }
      }
      setAuthInput("");
    } catch (err) {
      setError(cliErrorText(err, "提交失败"));
    } finally {
      setBusy(false);
    }
  };

  const copyCode = async (code: string) => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    } catch { /* ignore */ }
  };

  const grouped = useMemo(() => {
    return CLI_ACCOUNT_ENGINES.map((engine) => ({
      engine,
      label: AGENT_LABEL[engine],
      items: accounts.filter((a) => a.engine === engine),
    }));
  }, [accounts]);

  const title = view.kind === "list"
    ? `${deviceName} · 账号`
    : view.kind === "form"
      ? (view.editing ? `编辑 ${view.editing.name}` : `添加 ${AGENT_LABEL[view.engine]} 账号`)
      : view.kind === "pool" ? (view.editing ? `编辑 ${view.editing.name}` : "接入账号池")
      : view.kind === "shell" ? "从终端 alias 导入"
      : view.kind === "auth"
        ? `登录 ${view.account.name}`
        : `移除 ${view.account.name}`;

  const backToList = () => {
    poolRunRef.current += 1;
    poolPendingResumeRef.current = null;
    void cancelActiveFlow();
    setFlow(null);
    setPoolProgress(null);
    setError("");
    setView({ kind: "list" });
  };

  const bodyContent = (
    <>
      {embedded && view.kind !== "list" && (
        <div className="na-dm-subback">
          <button type="button" className="na-acc-back-btn" onClick={backToList}>
            <ArrowLeft size={14} />返回账号列表
          </button>
          <span className="na-dm-subback-title">{title}</span>
        </div>
      )}
      {error && <div className="na-acc-error" role="alert">{error}</div>}

          {view.kind === "list" && support.shell && (
            <button type="button" className="na-acc-shell-btn" onClick={() => void openShell()}>
              <SquareTerminal size={15} />从终端 alias 导入
            </button>
          )}
          {view.kind === "list" && support.pool && poolImport?.available && poolImport.gatewayUrl && !poolImport.added && (
            <div className="na-acc-pool-import">
              <div className="na-acc-pool-import-main">
                <span className="na-acc-pool-import-title">使用这台电脑已接入的账号池</span>
                <span className="na-acc-card-sub" title={poolImport.gatewayUrl}>{accountHost(poolImport.gatewayUrl)}</span>
              </div>
              <button
                type="button"
                className="na-acc-btn is-primary"
                disabled={busy}
                onClick={() => startLocalPoolImport(poolImport.gatewayUrl!)}
              >
                一键接入
              </button>
            </div>
          )}
          {view.kind === "list" && support.pool && (
            <button type="button" className="na-acc-shell-btn" onClick={() => openPool()}>
              <KeyRound size={15} />接入账号池
            </button>
          )}

          {view.kind === "list" && grouped.map(({ engine, label, items }) => (
            <section key={engine} className="na-acc-group">
              <div className="na-acc-group-head">
                <span className="na-acc-group-title">
                  <HarnessMark agentId={engine} size="sm" />
                  {label}
                </span>
                <button type="button" className="na-acc-btn" onClick={() => openForm(engine)}>
                  <Plus size={13} />添加
                </button>
              </div>
              {items.length === 0 ? (
                <div className="na-acc-card-sub">{probing ? "检测中…" : "暂无账号"}</div>
              ) : items.map((acc) => {
                const defaultTag = accountDefaultLabel(acc);
                const st = accountStatusMeta(acc);
                const poolAction = agyPoolAccountAction(acc);
                return (
                  <div key={acc.id} className="na-acc-card">
                    <div className="na-acc-card-main">
                      <div className="na-acc-row-head">
                        <span className="na-acc-row-name">{acc.name}</span>
                        {defaultTag && <span className="na-acc-tag" data-tone="accent">{defaultTag}</span>}
                        {acc.api && <span className="na-acc-tag">API</span>}
                        {acc.agyPool && <span className="na-acc-tag">账号池</span>}
                        {acc.team && !acc.isDefault && <span className="na-acc-tag">协作可用</span>}
                        {engine === "codex" && acc.sharedHome && !acc.builtIn && !acc.api && <span className="na-acc-tag">共享会话</span>}
                        {st && <span className="na-acc-tag" data-tone={st.tone}>{st.label}</span>}
                      </div>
                      {!acc.api && !acc.agyPool && (acc.dirLabel || acc.statusDetail) && (
                        <div className="na-acc-card-sub" title={acc.statusDetail || acc.dirLabel}>
                          {acc.statusDetail || acc.dirLabel}
                        </div>
                      )}
                      <AccountUsage account={acc} />
                    </div>
                    <div className="na-acc-card-actions">
                      {!acc.isDefault && (
                        <button type="button" className="na-acc-btn" disabled={busy} onClick={() => void handleSetDefault(acc)}>
                          设为默认
                        </button>
                      )}
                      {poolAction === "loginLocal" && (
                        <button
                          type="button"
                          className="na-acc-btn is-primary"
                          disabled={busy}
                          onClick={() => {
                            const builtInAgy = accounts.find((a) => a.id === defaultCliAccountId("agy")) ?? defaultAgyAccountFallback();
                            openAuth(builtInAgy);
                          }}
                        >
                          <KeyRound size={13} />
                          登录本机
                        </button>
                      )}
                      {poolAction === "reconnect" && (
                        <button type="button" className="na-acc-btn is-primary" disabled={busy} onClick={() => openPool(acc)}>
                          <KeyRound size={13} />
                          重新接入
                        </button>
                      )}
                      {!acc.api && !acc.agyPool && <button
                        type="button"
                        className={`na-acc-btn${acc.status !== "ok" ? " is-primary" : ""}`}
                        disabled={busy}
                        onClick={() => openAuth(acc)}
                        title={acc.status === "ok" ? "重新登录" : "登录"}
                      >
                        <KeyRound size={13} />
                        {acc.status === "ok" ? "重登" : "登录"}
                      </button>}
                      <button type="button" className="na-acc-btn is-icon" aria-label="编辑" disabled={busy} onClick={() => (acc.agyPool ? openPool(acc) : openForm(engine, acc))}>
                        <Pencil size={13} />
                      </button>
                      {!acc.builtIn && (
                        <button type="button" className="na-acc-btn is-icon is-danger" aria-label="移除" disabled={busy} onClick={() => { setError(""); setView({ kind: "confirmRemove", account: acc }); }}>
                          <Trash2 size={13} />
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
            </section>
          ))}

          {view.kind === "form" && (
            <form className="na-acc-form" onSubmit={(e) => void submitForm(e)}>
              {!view.editing && support.api && supportsCliApi(view.engine) && (
                <div className="na-dm-tabs na-acc-kind" role="radiogroup" aria-label="账号类型">
                  {([[false, "原生登录"], [true, "API 配置"]] as const).map(([value, label]) => (
                    <button key={label} type="button" role="radio" aria-checked={useApi === value} className={`na-dm-tab${useApi === value ? " is-active" : ""}`} onClick={() => { setError(""); setUseApi(value); }}>{label}</button>
                  ))}
                </div>
              )}
              {!view.editing && support.pool && view.engine === "agy" && (
                <div className="na-dm-tabs na-acc-kind" role="radiogroup" aria-label="账号类型">
                  <button type="button" role="radio" aria-checked={true} className="na-dm-tab is-active">原生登录</button>
                  <button type="button" role="radio" aria-checked={false} className="na-dm-tab" onClick={() => openPool()}>账号池</button>
                </div>
              )}
              <label className="na-acc-field">
                <span>名称</span>
                <input autoFocus maxLength={80} value={name} onChange={(e) => setName(e.target.value)} placeholder={useApi ? "如：GLM、公司中转" : "如：工作、个人"} />
              </label>
              {useApi && (
                <>
                  <label className="na-acc-field">
                    <span>接口地址</span>
                    <input inputMode="url" autoComplete="off" spellCheck={false} value={baseUrl} onChange={(e) => setBaseUrl(e.target.value)} placeholder={view.engine === "codex" ? "https://api.example.com/v1" : "https://api.example.com"} />
                  </label>
                  <label className="na-acc-field">
                    <span>API Key</span>
                    <input type="password" autoComplete="off" value={apiKey} onChange={(e) => setApiKey(e.target.value)} placeholder={view.editing?.api ? `已保存${view.editing.api.keyHint ? ` …${view.editing.api.keyHint}` : ""}，留空不改` : "sk-..."} />
                  </label>
                  <label className="na-acc-field">
                    <span>默认模型</span>
                    <input autoComplete="off" spellCheck={false} value={model} onChange={(e) => setModel(e.target.value)} placeholder="选填" />
                  </label>
                </>
              )}
              {support.api && !view.editing?.isDefault && (
                <div className="na-acc-toggle">
                  <span id="na-acc-team">允许协作使用</span>
                  <Switch size="sm" aria-labelledby="na-acc-team" checked={team} onChange={(e) => setTeam(e.target.checked)} />
                </div>
              )}
              {view.engine === "codex" && !useApi && !view.editing?.builtIn && (
                <label className="na-acc-toggle">
                  <span>共享会话历史</span>
                  <input type="checkbox" checked={sharedHome} onChange={(e) => setSharedHome(e.target.checked)} />
                </label>
              )}
              {!useApi && !view.editing?.builtIn && (
                <details className="na-acc-advanced">
                  <summary>高级选项</summary>
                  <div className="na-acc-advanced-body">
                    <label className="na-acc-field">
                      <span>{view.engine === "codex" ? (sharedHome ? "凭证目录" : "CODEX_HOME") : "配置目录"}</span>
                      <input value={configDir} onChange={(e) => setConfigDir(e.target.value)} placeholder="留空自动管理，或填已有目录复用登录" />
                    </label>
                    {view.engine === "codex" && sharedHome && (
                      <label className="na-acc-field">
                        <span>主目录</span>
                        <input value={mainDir} onChange={(e) => setMainDir(e.target.value)} placeholder="默认 ~/.codex" />
                      </label>
                    )}
                  </div>
                </details>
              )}
              <div className="na-acc-foot">
                <button type="button" className="na-acc-btn" disabled={busy} onClick={() => setView({ kind: "list" })}>取消</button>
                <button type="submit" className="na-acc-btn is-primary" disabled={busy}>{busy ? "保存中…" : "保存"}</button>
              </div>
            </form>
          )}

          {view.kind === "pool" && !poolProgress && (
            <form className="na-acc-form" onSubmit={(e) => void submitPool(e)}>
              {!view.editing && (
                <div className="na-dm-tabs na-acc-kind" role="radiogroup" aria-label="账号类型">
                  <button type="button" role="radio" aria-checked={false} className="na-dm-tab" onClick={() => openForm("agy")}>原生登录</button>
                  <button type="button" role="radio" aria-checked={true} className="na-dm-tab is-active">账号池</button>
                </div>
              )}
              {!view.editing && poolImport?.available && poolImport.gatewayUrl && (
                <div className="na-acc-pool-import">
                  <div className="na-acc-pool-import-main">
                    <span className="na-acc-pool-import-title">使用这台电脑已接入的账号池</span>
                    <span className="na-acc-card-sub" title={poolImport.gatewayUrl}>{poolImport.gatewayUrl}</span>
                  </div>
                  <button
                    type="button"
                    className="na-acc-btn is-primary"
                    disabled={busy}
                    onClick={() => startLocalPoolImport(poolImport.gatewayUrl!)}
                  >
                    一键接入
                  </button>
                </div>
              )}
              <label className="na-acc-field">
                <span>名称</span>
                <input
                  autoFocus
                  maxLength={80}
                  value={name}
                  onChange={(e) => {
                    const next = e.target.value;
                    setName(next);
                    poolNameEditedRef.current = next.trim().length > 0;
                  }}
                  placeholder={poolDefaultName(poolUrl) || "默认使用地址主机名"}
                />
              </label>
              <label className="na-acc-field">
                <span>账号池地址</span>
                <input
                  inputMode="url"
                  autoComplete="url"
                  spellCheck={false}
                  value={poolUrl}
                  onChange={(e) => {
                    const next = e.target.value;
                    setPoolUrl(next);
                    if (!view.editing && !poolNameEditedRef.current) {
                      setName(poolDefaultName(next));
                    }
                  }}
                  placeholder="https://pool.example.com"
                />
              </label>
              <label className="na-acc-field">
                <span>接入码</span>
                <input
                  autoComplete="off"
                  type="password"
                  value={poolCode}
                  onChange={(e) => setPoolCode(e.target.value)}
                  placeholder={view.editing?.agyPool && view.editing.status === "ok" ? "已保存，留空不改" : "粘贴一次性接入码"}
                />
              </label>
              {(support.api || support.pool) && !view.editing?.isDefault && (
                <div className="na-acc-toggle">
                  <span id="na-acc-pool-team">允许协作使用</span>
                  <Switch size="sm" aria-labelledby="na-acc-pool-team" checked={team} onChange={(e) => setTeam(e.target.checked)} />
                </div>
              )}
              <div className="na-acc-foot">
                <button type="button" className="na-acc-btn" disabled={busy} onClick={() => setView({ kind: "list" })}>取消</button>
                <button type="submit" className="na-acc-btn is-primary" disabled={busy}>
                  {busy ? "接入中…" : view.editing?.agyPool && view.editing.status === "ok" && !poolCode.trim() ? "保存" : "接入"}
                </button>
              </div>
            </form>
          )}

          {view.kind === "pool" && poolProgress && (
            <div className="na-acc-form">
              <div className="na-acc-card">
                <div className="na-acc-card-main">
                  <div className="na-acc-row-head">
                    <span className="na-acc-row-name">{poolProgress.accountName}</span>
                    <span className="na-acc-tag">账号池</span>
                  </div>
                  <div className="na-acc-card-sub" title={poolProgress.gatewayUrl}>{accountHost(poolProgress.gatewayUrl)}</div>
                </div>
              </div>

              <div className="na-acc-steps" aria-live="polite">
                {poolProgress.steps.map((step) => (
                  <div key={step.key} className="na-acc-step" data-state={step.status}>
                    <span className="na-acc-step-icon">
                      {step.status === "running" ? <LoaderCircle size={14} className="na-busy-icon" />
                        : step.status === "done" ? <Check size={14} />
                        : step.status === "error" ? <AlertCircle size={14} />
                        : <span className="na-acc-step-dot" />}
                    </span>
                    <div className="na-acc-step-body">
                      <span>{step.label}</span>
                      {step.detail && <span className="na-acc-step-detail">{step.detail}</span>}
                    </div>
                  </div>
                ))}
              </div>

              {poolProgress.needsLogin && (
                <div className="na-acc-form">
                  {!flow && (
                    <div className="na-acc-foot">
                      <button
                        type="button"
                        className="na-acc-btn is-primary"
                        disabled={busy}
                        onClick={() => {
                          const builtIn = accounts.find((a) => a.id === defaultCliAccountId("agy")) ?? {
                            id: defaultCliAccountId("agy"),
                            engine: "agy",
                            name: "默认",
                            builtIn: true,
                            isDefault: true,
                            sharedHome: false,
                            continuationKey: "",
                            dirLabel: "",
                            status: "unauth",
                          };
                          void startAuth(builtIn, "oauth");
                        }}
                      >
                        使用 Google 登录
                      </button>
                    </div>
                  )}
                  {flow && flow.phase === "starting" && (
                    <div className="na-acc-card-sub"><LoaderCircle size={14} className="na-busy-icon" /> 正在连接电脑…</div>
                  )}
                  {flow?.url && (
                    <a className="na-acc-btn is-primary" href={flow.url} target="_blank" rel="noopener noreferrer">
                      <ExternalLink size={14} />打开登录页面
                    </a>
                  )}
                  {flow && flow.phase === "code_input" && (
                    <form className="na-acc-form" onSubmit={(e) => void submitAuthValue(e)}>
                      <label className="na-acc-field">
                        <span>授权码或回调链接</span>
                        <input autoFocus value={authInput} onChange={(e) => setAuthInput(e.target.value)} placeholder="粘贴到此处" />
                      </label>
                      <div className="na-acc-foot">
                        <button type="submit" className="na-acc-btn is-primary" disabled={busy || !authInput.trim()}>
                          {busy ? "验证中…" : "提交"}
                        </button>
                      </div>
                    </form>
                  )}
                  {flow && (flow.phase === "failed" || flow.phase === "cancelled") && (
                    <div className="na-acc-form">
                      {flow.error && <div className="na-acc-error">{userErrorText(flow.error)}</div>}
                      <div className="na-acc-foot">
                        <button type="button" className="na-acc-btn" onClick={() => setFlow(null)}>重试登录</button>
                      </div>
                    </div>
                  )}
                </div>
              )}

              {poolProgress.done && (
                <div className="na-acc-pool-connected">
                  <span>已连接{poolProgress.modelCount ? ` · ${poolProgress.modelCount} 个模型` : ""}</span>
                  <button type="button" className="na-acc-btn is-primary" onClick={backToList}>完成</button>
                </div>
              )}

              {poolProgress.failedStep && (
                <div className="na-acc-foot">
                  {!poolProgress.accountId && (
                    <button type="button" className="na-acc-btn" disabled={busy} onClick={() => setPoolProgress(null)}>
                      返回修改
                    </button>
                  )}
                  <button type="button" className="na-acc-btn" disabled={busy} onClick={backToList}>取消</button>
                  <button
                    type="button"
                    className="na-acc-btn is-primary"
                    disabled={busy}
                    onClick={() => void runPoolConnect({
                      mode: poolProgress.mode,
                      gatewayUrl: poolProgress.gatewayUrl,
                      accountName: poolProgress.accountName,
                      team: poolProgress.team,
                      ...(poolProgress.accountId ? { existingId: poolProgress.accountId } : {}),
                      ...(poolProgress.failedStep === "register" && poolCode.trim() ? { accessCode: poolCode.trim() } : {}),
                      startFrom: poolProgress.failedStep,
                      prevSteps: poolProgress.steps,
                    })}
                  >
                    重试
                  </button>
                </div>
              )}
            </div>
          )}

          {view.kind === "shell" && (
            <div className="na-acc-form">
              {!shell ? <div className="na-acc-card-sub"><LoaderCircle size={14} className="na-busy-icon" /> 正在读取终端配置…</div>
                : !shell.imports.length ? <div className="na-acc-card-sub">没有找到带接口地址和 Key 的 alias</div>
                : shell.imports.map((entry) => (
                  <label key={entry.id} className="na-acc-card na-acc-shell-row" data-added={entry.added || undefined}>
                    <input
                      type="checkbox"
                      checked={entry.added || shell.picked.has(entry.id)}
                      disabled={entry.added || busy}
                      onChange={(e) => {
                        const picked = new Set(shell.picked);
                        if (e.target.checked) picked.add(entry.id);
                        else picked.delete(entry.id);
                        setShell({ ...shell, picked });
                      }}
                    />
                    <HarnessMark agentId={entry.engine} size="sm" />
                    <span className="na-acc-card-main">
                      <span className="na-acc-row-head">
                        <span className="na-acc-row-name">{entry.name}</span>
                        {entry.added && <span className="na-acc-tag">已添加</span>}
                      </span>
                      <span className="na-acc-card-sub">{[accountHost(entry.baseUrl), entry.model, entry.keyHint && `Key …${entry.keyHint}`].filter(Boolean).join(" · ")}</span>
                    </span>
                  </label>
                ))}
              <div className="na-acc-foot">
                <button type="button" className="na-acc-btn" disabled={busy} onClick={() => setView({ kind: "list" })}>取消</button>
                <button type="button" className="na-acc-btn is-primary" disabled={busy || !shell?.picked.size} onClick={() => void importShell()}>
                  {busy ? "导入中…" : shell?.picked.size ? `导入 ${shell.picked.size} 个` : "导入"}
                </button>
              </div>
            </div>
          )}

          {view.kind === "auth" && (
            <div className="na-acc-form">
              {view.account.engine === "codex" && (
                <div className="na-acc-auth-tabs">
                  <button type="button" className={`na-acc-btn${codexMethod === "device" ? " is-primary" : ""}`} disabled={busy} onClick={() => { void cancelActiveFlow(); setCodexMethod("device"); setFlow(null); }}>设备码</button>
                  <button type="button" className={`na-acc-btn${codexMethod === "apikey" ? " is-primary" : ""}`} disabled={busy} onClick={() => { void cancelActiveFlow(); setCodexMethod("apikey"); setFlow(null); }}>API Key</button>
                  {isCurrentDevice && (
                    <button type="button" className={`na-acc-btn${codexMethod === "browser" ? " is-primary" : ""}`} disabled={busy} onClick={() => { void cancelActiveFlow(); setCodexMethod("browser"); setFlow(null); }}>本机浏览器</button>
                  )}
                </div>
              )}

              {view.account.engine === "claude" && (
                <div className="na-acc-auth-tabs">
                  <button type="button" className={`na-acc-btn${claudeType === "sub" ? " is-primary" : ""}`} disabled={busy} onClick={() => { void cancelActiveFlow(); setClaudeType("sub"); setFlow(null); }}>Claude 订阅</button>
                  <button type="button" className={`na-acc-btn${claudeType === "console" ? " is-primary" : ""}`} disabled={busy} onClick={() => { void cancelActiveFlow(); setClaudeType("console"); setFlow(null); }}>Anthropic Console</button>
                </div>
              )}

              {!flow && (
                <div className="na-acc-foot">
                  <button
                    type="button"
                    className="na-acc-btn is-primary"
                    disabled={busy}
                    onClick={() => void startAuth(
                      view.account,
                      view.account.engine === "codex" ? codexMethod : "oauth",
                      view.account.engine === "claude" ? claudeType : undefined,
                    )}
                  >
                    {busy ? <LoaderCircle size={14} className="na-busy-icon" /> : null}
                    {view.account.engine === "agy" ? "使用 Google 登录" : "开始登录"}
                  </button>
                </div>
              )}

              {flow && flow.phase === "starting" && (
                <div className="na-acc-card-sub"><LoaderCircle size={14} className="na-busy-icon" /> 正在连接电脑…</div>
              )}

              {flow?.url && (
                <a className="na-acc-btn is-primary" href={flow.url} target="_blank" rel="noopener noreferrer">
                  <ExternalLink size={14} />打开登录页面
                </a>
              )}

              {flow?.userCode && (
                <div className="na-acc-auth-code">
                  <span>{flow.userCode}</span>
                  <button type="button" className="na-acc-btn" onClick={() => void copyCode(flow.userCode!)}>
                    {copied ? <Check size={14} /> : <Copy size={14} />}
                    {copied ? "已复制" : "复制"}
                  </button>
                </div>
              )}

              {flow && flow.phase === "code_input" && (
                <form className="na-acc-form" onSubmit={(e) => void submitAuthValue(e)}>
                  <label className="na-acc-field">
                    <span>{flow.method === "apikey" ? "API Key" : view.account.engine === "agy" ? "授权码或回调链接" : "授权码"}</span>
                    <input
                      autoFocus
                      type={flow.method === "apikey" ? "password" : "text"}
                      value={authInput}
                      onChange={(e) => setAuthInput(e.target.value)}
                      placeholder={flow.method === "apikey" ? "sk-..." : "粘贴到此处"}
                    />
                  </label>
                  <div className="na-acc-foot">
                    <button type="submit" className="na-acc-btn is-primary" disabled={busy || !authInput.trim()}>
                      {busy ? "验证中…" : "提交"}
                    </button>
                  </div>
                </form>
              )}

              {flow && flow.phase === "submitting" && (
                <div className="na-acc-card-sub"><LoaderCircle size={14} className="na-busy-icon" /> 正在完成授权…</div>
              )}

              {flow && (flow.phase === "device_code" || flow.phase === "browser") && (
                <div className="na-acc-card-sub">等待浏览器确认…</div>
              )}

              {flow && flow.phase === "succeeded" && (
                <div className="na-acc-foot">
                  <span className="na-acc-tag">登录成功</span>
                  <button type="button" className="na-acc-btn is-primary" onClick={() => { setFlow(null); setView({ kind: "list" }); }}>完成</button>
                </div>
              )}

              {flow && (flow.phase === "failed" || flow.phase === "cancelled") && (
                <div className="na-acc-form">
                  {flow.error && <div className="na-acc-error">{userErrorText(flow.error)}</div>}
                  <div className="na-acc-foot">
                    <button type="button" className="na-acc-btn" onClick={() => setFlow(null)}>重试</button>
                  </div>
                </div>
              )}
            </div>
          )}

          {view.kind === "confirmRemove" && (
            <div className="na-acc-form">
              <div className="na-acc-card-sub">
                {view.account.api
                  ? "同时删除这台电脑上保存的 API Key，会话历史保留。"
                  : view.account.agyPool
                    ? "同时删除这台电脑上保存的账号池令牌，不影响本机 agy-rotate 配置和会话历史。"
                    : "仅从 NexBot 移除该账号配置，不删除电脑本地文件与会话历史。"}
              </div>
              <div className="na-acc-foot">
                <button type="button" className="na-acc-btn" disabled={busy} onClick={() => setView({ kind: "list" })}>取消</button>
                <button type="button" className="na-acc-btn is-danger" disabled={busy} onClick={() => void handleRemove(view.account)}>
                  {busy ? "移除中…" : "确认移除"}
                </button>
              </div>
            </div>
          )}
    </>
  );

  if (embedded) return bodyContent;

  return (
    <div
      className="na-acc-backdrop"
      onClick={(e) => { if (e.target === e.currentTarget && !busy) handleClose(); }}
      onKeyDown={(e) => { if (e.key === "Escape" && !busy) { e.stopPropagation(); handleClose(); } }}
    >
      <div className="na-acc-dialog" role="dialog" aria-modal="true" aria-label={title}>
        <header className="na-acc-head">
          <div className="na-acc-head-title">
            {view.kind !== "list" && (
              <button
                type="button"
                className="na-acc-btn is-icon"
                aria-label="返回"
                onClick={backToList}
              >
                <ArrowLeft size={16} />
              </button>
            )}
            <h2>{title}</h2>
          </div>
          <div className="na-acc-head-actions">
            {view.kind === "list" && (
              <button type="button" className="na-acc-btn is-icon" aria-label="刷新" disabled={probing} onClick={() => void refresh(true)}>
                <RefreshCw size={15} className={probing ? "na-busy-icon" : undefined} />
              </button>
            )}
            <button type="button" className="na-acc-btn is-icon" aria-label="关闭" onClick={handleClose}>
              <X size={16} />
            </button>
          </div>
        </header>

        <div className="na-acc-body">
          {bodyContent}
        </div>
      </div>
    </div>
  );
}
