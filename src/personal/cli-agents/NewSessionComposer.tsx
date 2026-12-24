// A new session, started from the same message box every session has (attachments, goal mode, skills, model):
// the project, CLI, branch/worktree, and (when supported) permission chips sit in a row above it, and sending
// starts the session with that message.
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Check, GitBranch, Layers, ShieldAlert, ShieldCheck, X } from "lucide-react";
import { SidebarToggleIcon } from "../components/SidebarToggleIcon";
import {
  CLI_WORKTREE_NAME_MAX,
  cliPermissionLabel,
  hasCliFeature,
  isCliEffort,
  cliPermissionModes,
  normalizeWorktreePathKey,
  type CliDeviceView,
  type CliEngine,
  type CliGitBranches,
  type CliNamedWorktree,
  type CliPermissionMode,
  type CliPasteRange,
  type CliSessionKey,
  type CliSessionView,
} from "../../../shared/cli-agents";
import type { CliStatsCalendarDay } from "../../../shared/cli-stats";
import { useAnchoredPopover } from "../components/anchored-popover";
import { useCompactComposer } from "../components/use-compact-composer";
import { cliErrorText, fetchBranches, probeDevice } from "./api";
import { useModelCatalog, type LaunchChoice } from "./CliModelMenu";
import { Composer, type ComposerStarter } from "./Composer";
import { getNewSessionAccounts, getNewSessionPermissions, saveNewSessionAccount, saveNewSessionPermission } from "./composer-additions";
import { DirectoryPicker, type DirectoryChoice } from "./DirectoryPicker";
import { AccountPicker, HarnessPicker, STARTABLE } from "./HarnessPicker";
import type { DirectorySource } from "./directory-source";
import { AGENT_LABEL, canReprobe, deviceBlocker } from "./session-model";
import { engineAccounts, resolveAccount } from "./AccountWeeklyQuota";
import { HarnessMark } from "./tokendance/HarnessMark";
import { branchProblem, randomBranch, type LaunchRequest } from "./use-launches";
import { BrandMark } from "../components/BrandMark";
import { TokenActivityCalendar } from "./TokenActivityCalendar";
import { BranchPickerField, NamedWorktreePanel, occupiedBranchLabel, sortNamedWorktreesByRecency } from "./WorktreePicker";
import type { PastedTextCard } from "../paste-cards";

export type NewSessionRequest = LaunchRequest;

const EMPTY_FEATURES: readonly string[] = [];
const NOOP_ASYNC = async () => undefined;

function middleTrunc(text: string, limit: number): string {
  if (text.length <= limit) return text;
  const head = Math.floor((limit - 1) / 2);
  const tail = limit - 1 - head;
  return `${text.slice(0, head)}…${text.slice(text.length - tail)}`;
}

interface GitChoice {
  /** The computer and folder these options were chosen for. */
  target: string;
  selectedBranch: string;
  baseBranch: string;
  worktreeOn: boolean;
  worktreeTab: "named" | "new";
  newWorktreeName: string;
  newBranch: string;
  selectedNamedId: string;
  worktreeBranch: string;
  worktreeCreateBranch: boolean;
}

/** Everything chosen in an unsent new-session form, so leaving the form and coming back changes nothing. */
export interface NewSessionForm {
  draftKey: CliSessionKey;
  /** The user changed an option. An untouched form follows the session it is opened from. */
  touched: boolean;
  deviceId: string;
  dir: DirectoryChoice | null;
  engine: CliEngine;
  enginePicked: boolean;
  accountByKey: Record<string, string>;
  choice: LaunchChoice;
  permissions: Partial<Record<CliEngine, CliPermissionMode>>;
  git?: GitChoice;
}

export interface NewSessionComposerProps {
  devices: readonly CliDeviceView[];
  initialDeviceId?: string;
  initialCwd?: string;
  /** An unsent form to continue. It wins over the initial computer and folder. */
  resume?: NewSessionForm;
  /** Receives the form after every change. */
  onFormChange?(form: NewSessionForm): void;
  /** recent project roots per computer, newest first */
  recents(deviceId: string): readonly string[];
  source(deviceId: string): DirectorySource;
  onLaunch(request: NewSessionRequest): void;
  /** Narrow screens show the full-width session directory. */
  onShowDirectory(): void;
  /** TokenDance daily activity calendar shown below the NexAgent hero in the new-session view. */
  calendarDays?: readonly CliStatsCalendarDay[];
  streakDays?: number;
  /** Opens the usage statistics detail view filtered to the chosen calendar date (YYYY-MM-DD). */
  onOpenStatsDate?(date: string): void;
  /** Opens a pasted long-text card in the right-side preview window. */
  onInspectPaste?(card: PastedTextCard, onExpand: () => void, onRemove: () => void): void;
  /** Opens the per-device account manager dialog (optionally straight into login for one account). */
  onManageAccounts?(deviceId: string, authAccountId?: string): void;
}

export function NewSessionComposer({ devices, initialDeviceId, initialCwd, resume, onFormChange, recents, source, onLaunch, onShowDirectory, calendarDays, streakDays, onOpenStatsDate, onInspectPaste, onManageAccounts }: NewSessionComposerProps) {
  const compact = useCompactComposer();
  const [toolOpen, setToolOpen] = useState(false);
  const cardIconRef = useRef<HTMLButtonElement>(null);
  // An online, usable computer wins; a sleeping cloud computer is only the fallback.
  const initial = devices.find((entry) => entry.id === initialDeviceId);
  const defaultDevice = (initial?.online && !deviceBlocker(initial) ? initial : undefined)
    ?? devices.find((entry) => entry.online && !deviceBlocker(entry))
    ?? (initial?.wakeable ? initial : undefined)
    ?? devices.find((entry) => !entry.online && entry.wakeable)
    ?? devices.find((entry) => entry.online)
    ?? devices[0];
  const [resumed] = useState(() => resume && devices.some((entry) => entry.id === resume.deviceId) ? resume : undefined);
  const touched = useRef(resumed?.touched ?? false);
  const [selectedDeviceId, setDeviceId] = useState(() => resumed?.deviceId ?? defaultDevice?.id ?? "");
  const deviceId = selectedDeviceId || defaultDevice?.id || "";
  const device = devices.find((entry) => entry.id === deviceId);
  const engines = useMemo(() => {
    if (!device?.online && device?.wakeable) {
      // A sleeping computer keeps the engines it reported last time it was online.
      const known = STARTABLE.filter((engine) => device.cliAgents?.engines.includes(engine));
      return known.length ? known : [...STARTABLE];
    }
    return STARTABLE.filter((engine) => device?.cliAgents?.engines.includes(engine) && !deviceBlocker(device, engine));
  }, [device]);
  const [engine, setEngine] = useState<CliEngine>(resumed?.engine ?? engines[0] ?? "claude");
  const [accountByKey, setAccountByKey] = useState<Record<string, string>>(() => resumed?.accountByKey ?? getNewSessionAccounts());
  const supportsAccounts = !!device?.cliAgents?.features?.includes("accounts");
  const currentEngineAccounts = useMemo(
    () => (supportsAccounts ? engineAccounts(device?.accounts, engine) : []),
    [supportsAccounts, device?.accounts, engine],
  );
  const activeAccount = useMemo(
    () => (supportsAccounts ? resolveAccount(device?.accounts, engine, accountByKey[`${deviceId}\n${engine}`]) : undefined),
    [supportsAccounts, device?.accounts, engine, deviceId, accountByKey],
  );
  const accountUnauth = !!activeAccount && (activeAccount.status === "unauth" || activeAccount.status === "missing" || activeAccount.status === "conflict");
  const showAccountControl = supportsAccounts && !!activeAccount && (currentEngineAccounts.length > 1 || accountUnauth);
  // A computer that can look for its CLIs again keeps a missing CLI the user picked (the form says it is missing and offers 重新检测).
  const missingPickable = !!device?.online && hasCliFeature(device.cliAgents, "probe");
  const picked = useRef(resumed?.enginePicked ?? false);
  const [probing, setProbing] = useState(false);
  const [probeError, setProbeError] = useState("");
  // The draft belongs to this form while the device list and tool capabilities load.
  const [draftKey] = useState(() => resume?.draftKey ?? `${deviceId || "none"}:${engine}:new-session` as CliSessionKey);
  const blocker = deviceBlocker(device, engine);
  const recent = useMemo(() => recents(deviceId), [recents, deviceId]);
  const defaultPath = (initialDeviceId && initialDeviceId !== deviceId ? undefined : initialCwd) ?? recent[0];
  const [dir, setDir] = useState<DirectoryChoice | null>(() => resumed ? resumed.dir : deviceId && defaultPath ? { path: defaultPath, create: false } : null);
  const [git, setGit] = useState(false);
  const [branchInfo, setBranchInfo] = useState<CliGitBranches | null>(null);
  const [selectedBranch, setSelectedBranch] = useState("");
  const [baseBranch, setBaseBranch] = useState("");
  // Plan B worktree state: Worktree toggle ON switches between "named" (saved aliases) and "new" (fresh worktree).
  const [worktreeOn, setWorktreeOn] = useState(false);
  const [worktreeTab, setWorktreeTab] = useState<"named" | "new">("new");
  const [newWorktreeName, setNewWorktreeName] = useState("");
  const [newBranch, setNewBranch] = useState("");
  const [namedWorktrees, setNamedWorktrees] = useState<CliNamedWorktree[]>([]);
  const [selectedNamedId, setSelectedNamedId] = useState("");
  const [worktreeBranchInfo, setWorktreeBranchInfo] = useState<CliGitBranches | null>(null);
  const [worktreeBranch, setWorktreeBranch] = useState("");
  const [worktreeCreateBranch, setWorktreeCreateBranch] = useState(false);
  const [worktreeDirtyAction, setWorktreeDirtyAction] = useState<"discard" | "keep">();
  const [choice, setChoice] = useState<LaunchChoice>(resumed?.choice ?? { model: "", effort: "" });
  // Antigravity's permission choice applies to this form. Other CLIs remember theirs.
  const [modeOf, setModeOf] = useState<Partial<Record<CliEngine, CliPermissionMode>>>(() => resumed?.permissions ?? getNewSessionPermissions());
  // a dirty tree refuses the switch until the user says what happens to the changes
  const [dirtyAction, setDirtyAction] = useState<"discard" | "keep">();

  const features = device?.cliAgents?.features ?? EMPTY_FEATURES;
  const canPickBranch = features.includes("gitBranch");
  const readClaudeDefaults = engine === "claude" && !!device?.online && features.includes("models") && features.includes("launchOptions");
  const { catalog } = useModelCatalog(deviceId, engine, readClaudeDefaults, true, activeAccount?.id);
  // Keep the device default separate from manual picks. Older executors use high if effort is omitted.
  const launchChoice = readClaudeDefaults && !choice.effort && isCliEffort(engine, catalog.currentEffort)
    ? { ...choice, effort: catalog.currentEffort }
    : choice;

  useEffect(() => {
    if (selectedDeviceId || !deviceId) return;
    setDeviceId(deviceId);
    if (defaultPath) setDir((picked) => picked ?? { path: defaultPath, create: false });
  }, [selectedDeviceId, deviceId, defaultPath]);
  useEffect(() => { if (engines.length && !engines.includes(engine) && !(picked.current && missingPickable)) setEngine(engines[0]); }, [engines, engine, missingPickable]);
  const choiceTarget = useRef(`${deviceId}\n${engine}`);
  useEffect(() => {
    const target = `${deviceId}\n${engine}`;
    if (choiceTarget.current === target) return;
    choiceTarget.current = target;
    setChoice({ model: "", effort: "" });
    setProbeError("");
  }, [engine, deviceId]);

  // Only options the user changed are kept, defaults are worked out again from the repository. They are recorded
  // once the folder's branches are known, so the reset below never overwrites them.
  const gitTarget = `${deviceId}\n${dir?.path ?? ""}`;
  const gitChoice = useRef<GitChoice | undefined>(resumed?.git);
  const gitEdited = useRef(resumed?.git?.target);
  const editGit = <A extends unknown[]>(change: (...args: A) => void) => (...args: A) => {
    touched.current = true;
    gitEdited.current = gitTarget;
    change(...args);
  };
  if (branchInfo?.git && gitEdited.current === gitTarget) gitChoice.current = {
    target: gitTarget, selectedBranch, baseBranch, worktreeOn, worktreeTab, newWorktreeName, newBranch,
    selectedNamedId, worktreeBranch, worktreeCreateBranch,
  };

  // a worktree or branch switch needs a Git folder that exists
  useEffect(() => {
    let live = true;
    // Reopening the form or a computer reconnecting reloads the same folder: put the user's options back.
    const kept = gitChoice.current?.target === gitTarget ? gitChoice.current : undefined;
    const abort = new AbortController();
    setBranchInfo(null);
    setNamedWorktrees([]);
    setSelectedNamedId("");
    setWorktreeBranchInfo(null);
    setWorktreeBranch("");
    setWorktreeCreateBranch(false);
    setWorktreeDirtyAction(undefined);
    setWorktreeOn(false);
    setWorktreeTab("new");
    setNewWorktreeName("");
    setNewBranch("");
    setGit(false);
    setDirtyAction(undefined);
    setSelectedBranch("");
    setBaseBranch("");
    if (!dir || dir.create || !device?.online) return;
    let listingGit: boolean | null = null;
    source(deviceId).list(dir.path).then((listing) => {
      if (!live) return;
      listingGit = !!listing.git;
      if (listing.git) setGit(true);
      else if (!canPickBranch) { setGit(false); setWorktreeOn(false); }
    }).catch(() => undefined);
    if (canPickBranch) {
      fetchBranches(deviceId, dir.path, abort.signal).then((info) => {
        if (!live) return;
        setBranchInfo(info);
        setNamedWorktrees(info.namedWorktrees ?? []);
        if (info.git) {
          setGit(true);
          // Prefer main or master when it can be checked out in the project directory.
          const fallback = info.current && info.branches.includes(info.current) ? info.current : "";
          const preferred = info.branches.includes("main") ? "main" : info.branches.includes("master") ? "master" : fallback;
          const occupied = occupiedBranchLabel(preferred, dir.path, info.worktrees, info.repoRoot, info.namedWorktrees ?? []);
          setSelectedBranch(kept && (!kept.selectedBranch || info.branches.includes(kept.selectedBranch)) ? kept.selectedBranch
            : info.dirty || occupied ? fallback : preferred);
          setBaseBranch(kept && info.branches.includes(kept.baseBranch) ? kept.baseBranch : "");
          if (kept) {
            const named = info.namedWorktrees?.some((entry) => entry.id === kept.selectedNamedId && !entry.stale);
            const usable = kept.worktreeTab === "new" || named;
            setNewWorktreeName(kept.newWorktreeName);
            setNewBranch(kept.newBranch);
            if (usable) {
              setWorktreeOn(kept.worktreeOn);
              setWorktreeTab(kept.worktreeTab);
            }
            if (named) {
              setSelectedNamedId(kept.selectedNamedId);
              setWorktreeBranch(kept.worktreeBranch);
              setWorktreeCreateBranch(kept.worktreeCreateBranch);
            }
          }
        } else {
          setGit(false);
          setWorktreeOn(false);
        }
      }).catch(() => {
        if (!live) return;
        if (listingGit === false) { setGit(false); setWorktreeOn(false); }
      });
    }
    return () => { live = false; abort.abort(); };
  }, [dir, deviceId, device?.online, source, canPickBranch, gitTarget]);

  const activeNamed = useMemo(
    () => sortNamedWorktreesByRecency(namedWorktrees.filter((entry) => !entry.stale)),
    [namedWorktrees],
  );
  const selectedNamed = useMemo(
    () => (worktreeOn && worktreeTab === "named" ? activeNamed.find((entry) => entry.id === selectedNamedId) ?? null : null),
    [worktreeOn, worktreeTab, activeNamed, selectedNamedId],
  );

  // Lazily fetch live dirty & branch state for the chosen named worktree.
  useEffect(() => {
    if (!selectedNamed || !canPickBranch || !deviceId) {
      setWorktreeBranchInfo(null);
      return;
    }
    let live = true;
    const abort = new AbortController();
    setWorktreeBranchInfo(null);
    fetchBranches(deviceId, selectedNamed.path, abort.signal).then((info) => {
      if (!live) return;
      setWorktreeBranchInfo(info);
      if (info.current) {
        setWorktreeBranch((current) => current || info.current || "");
        setNamedWorktrees((list) => list.map((entry) => entry.id === selectedNamed.id ? { ...entry, branch: info.current } : entry));
      }
    }).catch(() => undefined);
    return () => { live = false; abort.abort(); };
  }, [selectedNamed?.id, selectedNamed?.path, canPickBranch, deviceId]);

  const selectNamed = (item: CliNamedWorktree | null) => {
    setSelectedNamedId(item?.id ?? "");
    setWorktreeBranch(item?.branch ?? "");
    setWorktreeCreateBranch(false);
    setWorktreeDirtyAction(undefined);
  };

  const gitRoot = branchInfo?.repoRoot ?? branchInfo?.worktrees?.[0]?.path;
  const repoRoot = gitRoot ?? dir?.path ?? "";
  const rawWorktrees = worktreeBranchInfo?.worktrees ?? branchInfo?.worktrees ?? [];
  const canUseNamedWorktrees = canPickBranch;

  const permissionModes = cliPermissionModes(engine, features);
  const preferred = modeOf[engine] ?? "full";
  const selectedPermissions = permissionModes.includes(preferred) ? preferred : permissionModes.includes("full") ? "full" : permissionModes[0];
  const canChoosePermissions = permissionModes.length > 0;

  const switchingInPlace = !worktreeOn && !!selectedBranch && selectedBranch !== branchInfo?.current;
  const dirtySwitch = switchingInPlace && !!branchInfo?.dirty;
  const dirtySwitchError = dirtySwitch && !dirtyAction ? "当前目录有未提交改动" : null;

  const worktreeCurrentBranch = worktreeBranchInfo?.current ?? selectedNamed?.branch;
  const worktreeBranches = worktreeBranchInfo?.branches ?? branchInfo?.branches ?? [];
  const worktreeDirty = !!worktreeBranchInfo?.dirty;
  const effectiveWorktreeBranch = worktreeBranch || worktreeCurrentBranch || "";
  const worktreeSwitching = !!selectedNamed && !!effectiveWorktreeBranch && (worktreeCreateBranch || effectiveWorktreeBranch !== worktreeCurrentBranch);
  const worktreeDirtySwitch = worktreeSwitching && worktreeDirty;
  const worktreeDirtyError = worktreeDirtySwitch && !worktreeDirtyAction ? "该工作树有未提交改动" : null;

  const creatingNewWorktree = worktreeOn && worktreeTab === "new";
  const branchError = creatingNewWorktree
    ? branchProblem(newBranch)
    : worktreeOn && worktreeTab === "named"
      ? (!selectedNamed ? "请选择一个常用工作树" : worktreeCreateBranch ? branchProblem(worktreeBranch) ?? worktreeDirtyError : worktreeDirtyError)
      : dirtySwitchError;

  const launchCwd = creatingNewWorktree ? (repoRoot || dir?.path || "") : (selectedNamed?.path || dir?.path || "");
  const ready = !blocker && !accountUnauth && !!device && engines.includes(engine) && !!dir && !branchError;
  // the box below is the session's own message box: it only needs the computer, CLI and folder
  const draft: CliSessionView = useMemo(() => ({
    key: draftKey, deviceId, engine, nativeId: "new-session", configDir: "", cwd: launchCwd,
    title: "", state: "idle", lastActivityAt: 0, hidden: false, online: !!(device?.online || device?.wakeable),
    ...(activeAccount ? { accountId: activeAccount.id } : {}),
  }), [draftKey, deviceId, engine, launchCwd, device?.online, device?.wakeable, activeAccount]);

  const start = (message: string, files: File[], preserveWhitespace?: boolean, pasteRanges?: CliPasteRange[]) => {
    if (!dir || !ready) return;
    if (canChoosePermissions && selectedPermissions) saveNewSessionPermission(engine, selectedPermissions);
    const trimmedWorktreeName = newWorktreeName.trim();
    onLaunch({
      deviceId, engine, cwd: launchCwd, repoRoot: selectedNamed?.repoRoot ?? gitRoot,
      ...(activeAccount ? { accountId: activeAccount.id } : {}),
      message, ...(preserveWhitespace ? { preserveWhitespace: true, pasteRanges } : {}), files, attach: features.includes("attach"),
      ...(dir.create && !selectedNamed && !creatingNewWorktree ? { createDir: true } : {}),
      ...(creatingNewWorktree
        ? {
            branch: newBranch.trim(),
            ...(baseBranch ? { baseBranch } : {}),
            ...(trimmedWorktreeName ? { worktreeName: trimmedWorktreeName } : {}),
          }
        : selectedNamed
          ? (worktreeSwitching
            ? {
                switchBranch: effectiveWorktreeBranch,
                ...(worktreeCreateBranch ? { switchCreate: true } : {}),
                ...(worktreeDirtySwitch && worktreeDirtyAction ? { switchDirty: worktreeDirtyAction } : {}),
              }
            : {})
          : switchingInPlace ? { switchBranch: selectedBranch, ...(dirtySwitch && dirtyAction ? { switchDirty: dirtyAction } : {}) } : {}),
      choice: features.includes("launchOptions") ? launchChoice : { model: "", effort: "" },
      ...(canChoosePermissions ? { permissions: selectedPermissions } : {}),
    });
  };

  // No dependency list: the form also changes through its branch and worktree controls. A layout effect, so
  // nothing is reported after the form has been sent.
  useLayoutEffect(() => {
    onFormChange?.({
      draftKey, touched: touched.current, deviceId, dir, engine, enginePicked: picked.current,
      accountByKey, choice, permissions: modeOf, git: gitChoice.current,
    });
  });

  const startRef = useRef(start);
  startRef.current = start;
  const starter = useMemo<ComposerStarter>(
    () => ({ ready, onStart: (message, files, preserveWhitespace, pasteRanges) => startRef.current(message, files, preserveWhitespace, pasteRanges) }),
    [ready],
  );

  const toggleWorktree = (nextOn: boolean) => {
    setWorktreeOn(nextOn);
    if (!nextOn) return;
    if (!newBranch) setNewBranch(randomBranch());
    // carrying the branch the user picked themselves is honoured; the
    // auto-filled current branch is not, so the default stays the
    // repository's main (the device resolves it)
    if (selectedBranch && selectedBranch !== branchInfo?.current) setBaseBranch(selectedBranch);
    if (activeNamed.length > 0) {
      setWorktreeTab("named");
      const current = activeNamed.find((entry) => entry.id === selectedNamedId) ?? activeNamed[0];
      selectNamed(current);
    } else {
      setWorktreeTab("new");
    }
  };

  const switchToNewWorktree = () => {
    setWorktreeOn(true);
    setWorktreeTab("new");
    setNewBranch(randomBranch());
    if (selectedBranch && selectedBranch !== branchInfo?.current) setBaseBranch(selectedBranch);
  };

  const accountError = accountUnauth && activeAccount
    ? `${AGENT_LABEL[engine]}「${activeAccount.name}」${activeAccount.api ? activeAccount.statusDetail ?? "配置不可用" : activeAccount.status === "unauth" ? "未登录" : activeAccount.status === "missing" ? "目录缺失" : "配置冲突"}`
    : null;
  const status = deviceId ? blocker ?? accountError ?? branchError ?? (dir ? null : "先选择工作目录") : "等待电脑连接";
  const problem = probeError || (deviceId ? blocker ?? accountError ?? branchError : null);
  const reprobable = !!status && status === blocker && canReprobe(device, engine);
  // the computer's new row arrives with the device list; the message, folder and options stay as they are
  const reprobe = async () => {
    if (!deviceId || probing) return;
    setProbing(true); setProbeError("");
    try { await probeDevice(deviceId); } catch (error) { setProbeError(cliErrorText(error, "检测失败")); } finally { setProbing(false); }
  };
  const manageAccountsCb = deviceId && onManageAccounts && supportsAccounts ? () => onManageAccounts(deviceId) : undefined;
  const toolDisabled = !device?.wakeable && (!device?.online || !device.cliAgents);
  const showPathSlash = !!dir && (worktreeOn || !!selectedBranch);

  const directoryNode = (
    <DirectoryPicker
      appearance={compact ? "card" : "cap"}
      align={compact ? "start" : "end"}
      devices={devices}
      disabled={!deviceId}
      deviceId={deviceId}
      onDevice={(id) => { touched.current = true; setDeviceId(id); setDir(null); }}
      value={dir}
      onChange={(next) => { touched.current = true; setDir(next); }}
      source={source}
      recents={recent}
    />
  );

  const optionsNode = (
    <SessionOptions
      appearance={compact ? "card" : "cap"}
      align={compact ? "start" : "end"}
      git={git}
      dirPath={dir?.path ?? ""}
      repoRoot={repoRoot}
      worktreeOn={worktreeOn}
      onToggleWorktree={editGit(toggleWorktree)}
      onSwitchToNewWorktree={editGit(switchToNewWorktree)}
      worktreeTab={worktreeTab}
      onWorktreeTab={editGit((nextTab: "named" | "new") => {
        setWorktreeTab(nextTab);
        if (nextTab === "new" && !newBranch) setNewBranch(randomBranch());
        if (nextTab === "named" && !selectedNamed && activeNamed.length > 0) selectNamed(activeNamed[0]);
      })}
      canUseNamedWorktrees={canUseNamedWorktrees}
      rawWorktrees={rawWorktrees}
      namedWorktrees={namedWorktrees}
      onNamedWorktreesChange={(next) => {
        setNamedWorktrees(next);
        // keep selectedNamed synced if it was renamed
        if (selectedNamedId) {
          const found = next.find((entry) => entry.id === selectedNamedId && !entry.stale);
          if (!found) selectNamed(sortNamedWorktreesByRecency(next.filter((entry) => !entry.stale))[0] ?? null);
        }
      }}
      selectedNamed={selectedNamed}
      onSelectNamed={editGit(selectNamed)}
      newWorktreeName={newWorktreeName}
      onNewWorktreeName={editGit(setNewWorktreeName)}
      newBranch={newBranch}
      onNewBranch={editGit(setNewBranch)}
      branches={branchInfo?.branches ?? []}
      currentBranch={branchInfo?.current}
      dirty={branchInfo?.dirty}
      selectedBranch={selectedBranch}
      onSelectedBranch={editGit((next: string) => { setSelectedBranch(next); setDirtyAction(undefined); })}
      baseBranch={baseBranch}
      onBaseBranch={editGit(setBaseBranch)}
      worktreeBranches={worktreeBranches}
      worktreeCurrentBranch={worktreeCurrentBranch}
      worktreeDirty={worktreeDirty}
      worktreeBranch={worktreeBranch}
      worktreeCreateBranch={worktreeCreateBranch}
      onWorktreeBranch={editGit((next: string, opts?: { create?: boolean }) => {
        setWorktreeBranch(next);
        setWorktreeCreateBranch(!!opts?.create);
        setWorktreeDirtyAction(undefined);
      })}
      worktreeDirtyAction={worktreeDirtyAction}
      onWorktreeDirtyAction={setWorktreeDirtyAction}
      problem={branchError}
      dirtyAction={dirtyAction}
      onDirtyAction={setDirtyAction}
    />
  );

  const permissionNode = canChoosePermissions && selectedPermissions ? (
    <PermissionPicker
      appearance={compact ? "card" : "cap"}
      engine={engine}
      modes={permissionModes}
      value={selectedPermissions}
      onChange={(mode) => {
        touched.current = true;
        saveNewSessionPermission(engine, mode);
        setModeOf((current) => ({ ...current, [engine]: mode }));
      }}
    />
  ) : null;

  const accountNode = showAccountControl && activeAccount ? (
    <AccountPicker
      appearance={compact ? "card" : "cap"}
      engine={engine}
      accounts={currentEngineAccounts}
      activeAccount={activeAccount}
      onSelect={(nextAccountId) => {
        touched.current = true;
        // Another account can serve other models.
        if (nextAccountId !== activeAccount.id) setChoice({ model: "", effort: "" });
        setAccountByKey((prev) => ({ ...prev, [`${deviceId}\n${engine}`]: nextAccountId }));
        // The default is not a pick: a later change of default should reach this form too.
        saveNewSessionAccount(deviceId, engine, currentEngineAccounts.some((acc) => acc.id === nextAccountId && acc.isDefault) ? undefined : nextAccountId);
      }}
      onManageAccounts={manageAccountsCb}
      disabled={toolDisabled}
    />
  ) : null;

  const contextBar = compact ? (
    <div className="na-new-options na-new-card" role="group" aria-label="会话设置">
      <button
        ref={cardIconRef}
        type="button"
        className="na-ctx-brand-btn"
        aria-label="切换运行工具"
        disabled={toolDisabled}
        onClick={() => setToolOpen((v) => !v)}
      >
        <HarnessMark agentId={engine} size="md"/>
      </button>
      <div className="na-ctx-meta">
        <div className="na-ctx-line1">
          <div className="na-ctx-line1-main">
            <HarnessPicker
              appearance="card"
              open={toolOpen}
              onOpenChange={setToolOpen}
              extraInsideRef={cardIconRef}
              engines={engines}
              value={engine}
              onChange={(next) => { touched.current = picked.current = true; setEngine(next); }}
              accounts={device?.accounts}
              accountId={activeAccount?.id}
              accountIdForEngine={(e) => accountByKey[`${deviceId}\n${e}`]}
              onManageAccounts={manageAccountsCb}
              disabled={toolDisabled}
              agyNeedsUpdate={device?.cliAgents?.agyNeedsUpdate}
              missingPickable={missingPickable}
            />
            {accountNode}
          </div>
          {permissionNode}
        </div>
        <div className="na-ctx-line2">
          {directoryNode}
          {showPathSlash ? <span className="na-ctx-slash" aria-hidden="true">/</span> : null}
          {optionsNode}
        </div>
      </div>
    </div>
  ) : (
    <div className="na-new-options na-new-cap" role="group" aria-label="会话设置">
      <div className="na-cap-left">
        <HarnessPicker
          appearance="cap"
          engines={engines}
          value={engine}
          onChange={(next) => { touched.current = picked.current = true; setEngine(next); }}
          accounts={device?.accounts}
          accountId={activeAccount?.id}
          accountIdForEngine={(e) => accountByKey[`${deviceId}\n${e}`]}
          onManageAccounts={manageAccountsCb}
          disabled={toolDisabled}
          agyNeedsUpdate={device?.cliAgents?.agyNeedsUpdate}
          missingPickable={missingPickable}
        />
        {accountNode}
      </div>
      <div className="na-cap-right">
        {directoryNode}
        {showPathSlash ? <span className="na-ctx-slash" aria-hidden="true">/</span> : null}
        {optionsNode}
        {permissionNode}
      </div>
    </div>
  );

  return (
    <section className="cli-pane na-new" aria-label="新建会话" data-testid="cli-new-session">
      <header className="cli-pane-head">
        <button type="button" className="icon-button cli-back" aria-label="打开会话目录" onClick={onShowDirectory}><SidebarToggleIcon direction="expand" size={19}/></button>
        <div className="cli-pane-title"><strong>新建会话</strong></div>
      </header>
      <div className="na-new-shell">
        <div className="na-new-body">
          <div className="na-new-upper">
            <div className="na-new-hero">
              <BrandMark agent size={34}/>
              <h2>NexAgent</h2>
            </div>
            {calendarDays?.length ? (
              <div className="na-new-heatmap">
                <TokenActivityCalendar
                  compact
                  days={calendarDays}
                  streakDays={streakDays}
                  onSelectDate={onOpenStatsDate}
                />
              </div>
            ) : null}
          </div>
        </div>
        <div className="na-new-dock na-new-stack">
          {compact ? contextBar : null}
          {/* only what needs attention; the folder's full path is on its trigger */}
          {status || probeError ? <div className="na-new-status">
            <span className="na-new-path" role={problem ? "alert" : "status"} data-tone={problem ? "danger" : undefined}>{probeError || status}</span>
            {reprobable ? <button type="button" className="na-new-probe" disabled={probing} onClick={() => void reprobe()}>{probing ? "正在检测…" : "重新检测"}</button> : null}
            {!reprobable && accountUnauth && activeAccount && deviceId && onManageAccounts ? (
              <button type="button" className="na-new-probe" onClick={() => onManageAccounts(deviceId, activeAccount.id)}>{activeAccount.api ? "编辑配置" : "前往登录"}</button>
            ) : null}
          </div> : null}
          <Composer key={draft.key} session={draft} features={features} launch={launchChoice} onLaunch={(next) => { touched.current = true; setChoice(next); }}
            header={compact ? undefined : contextBar}
            starter={starter} onSend={NOOP_ASYNC} onInterrupt={NOOP_ASYNC} onInspectPaste={onInspectPaste}/>
        </div>
      </div>
    </section>
  );
}

/** Branch and Worktree picker. Keeps the Worktree toggle switch, and when enabled switches cleanly
 * between user-named favorite worktrees (with in-worktree branch picking) and creating a fresh worktree. */
function SessionOptions({
  appearance = "cap",
  align = "start",
  git,
  dirPath,
  repoRoot,
  worktreeOn,
  onToggleWorktree,
  onSwitchToNewWorktree,
  worktreeTab,
  onWorktreeTab,
  canUseNamedWorktrees,
  rawWorktrees,
  namedWorktrees,
  onNamedWorktreesChange,
  selectedNamed,
  onSelectNamed,
  newWorktreeName,
  onNewWorktreeName,
  newBranch,
  onNewBranch,
  branches,
  currentBranch,
  dirty,
  selectedBranch,
  onSelectedBranch,
  baseBranch,
  onBaseBranch,
  worktreeBranches,
  worktreeCurrentBranch,
  worktreeDirty,
  worktreeBranch,
  worktreeCreateBranch,
  onWorktreeBranch,
  worktreeDirtyAction,
  onWorktreeDirtyAction,
  problem,
  dirtyAction,
  onDirtyAction,
}: {
  appearance?: "cap" | "card";
  align?: "start" | "end";
  git: boolean;
  dirPath: string;
  repoRoot: string;
  worktreeOn: boolean;
  onToggleWorktree(next: boolean): void;
  onSwitchToNewWorktree(): void;
  worktreeTab: "named" | "new";
  onWorktreeTab(next: "named" | "new"): void;
  canUseNamedWorktrees: boolean;
  rawWorktrees: readonly NonNullable<CliGitBranches["worktrees"]>[number][];
  namedWorktrees: readonly CliNamedWorktree[];
  onNamedWorktreesChange(next: CliNamedWorktree[]): void;
  selectedNamed: CliNamedWorktree | null;
  onSelectNamed(item: CliNamedWorktree | null): void;
  newWorktreeName: string;
  onNewWorktreeName(next: string): void;
  newBranch: string;
  onNewBranch(next: string): void;
  branches: readonly string[];
  currentBranch?: string;
  dirty?: boolean;
  selectedBranch: string;
  onSelectedBranch(next: string): void;
  baseBranch: string;
  onBaseBranch(next: string): void;
  worktreeBranches: readonly string[];
  worktreeCurrentBranch?: string;
  worktreeDirty?: boolean;
  worktreeBranch: string;
  worktreeCreateBranch: boolean;
  onWorktreeBranch(next: string, options?: { create?: boolean }): void;
  worktreeDirtyAction?: "discard" | "keep";
  onWorktreeDirtyAction(next: "discard" | "keep" | undefined): void;
  problem: string | null;
  dirtyAction?: "discard" | "keep";
  onDirtyAction(next: "discard" | "keep" | undefined): void;
}) {
  const compact = useCompactComposer();
  const [open, setOpen] = useState(false);
  const [branchPickerOpen, setBranchPickerOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null), panel = useRef<HTMLDivElement>(null);
  useAnchoredPopover(open, panel, () => trigger.current, () => [root.current], () => setOpen(false), 376, align, false, compact ? "sheet" : "anchored");

  const activeNamedCount = useMemo(() => namedWorktrees.filter((entry) => !entry.stale).length, [namedWorktrees]);
  const switching = !worktreeOn && !!selectedBranch && selectedBranch !== currentBranch;
  const effectiveWorktreeBranch = worktreeBranch || worktreeCurrentBranch || "";
  const worktreeSwitching = !!selectedNamed && !!effectiveWorktreeBranch && (worktreeCreateBranch || effectiveWorktreeBranch !== worktreeCurrentBranch);
  const customNewName = newWorktreeName.trim();

  // Outer trigger never leaks raw paths: shows custom alias (plus target branch when switching), "Worktree", or current branch.
  const desktopLabel = worktreeOn
    ? (worktreeTab === "named"
      ? (selectedNamed ? (worktreeSwitching ? `${selectedNamed.name} · ${effectiveWorktreeBranch}` : selectedNamed.name) : "常用工作树")
      : (customNewName || "Worktree"))
    : selectedBranch;

  const mobileBranch = worktreeOn
    ? (worktreeTab === "named"
      ? (effectiveWorktreeBranch || selectedNamed?.name || "常用工作树")
      : (newBranch.trim() || "Worktree"))
    : selectedBranch;

  const mobileWorktreeBadge = worktreeOn
    ? (worktreeTab === "named" ? (selectedNamed?.name || "Worktree") : (customNewName || "Worktree"))
    : null;

  const chipTitle = worktreeOn
    ? (worktreeTab === "named" && selectedNamed
      ? `${selectedNamed.name} · ${effectiveWorktreeBranch || "分离 HEAD"}`
      : worktreeTab === "named"
        ? "常用工作树"
        : ([customNewName || "Worktree", baseBranch ? `基于 ${baseBranch}` : "", newBranch || ""].filter(Boolean).join(" · ")))
    : (selectedBranch ? `分支 · ${selectedBranch}` : "分支与 Worktree");

  const close = () => { setOpen(false); setBranchPickerOpen(false); if (!compact) trigger.current?.focus(); };
  useEffect(() => { if (!open) setBranchPickerOpen(false); }, [open]);
  useEffect(() => { setBranchPickerOpen(false); }, [worktreeOn, worktreeTab]);

  // Show whether current directory is itself a linked worktree when computing occupied branches
  const currentActivePath = dirPath || repoRoot;
  const namedActivePathKey = selectedNamed ? normalizeWorktreePathKey(selectedNamed.path) : "";
  const showCurrentAlert = !!problem && !(worktreeOn && worktreeTab === "named" && selectedNamed && worktreeDirty && worktreeSwitching && !worktreeDirtyAction);

  return <div className="model-menu-root na-options-slot" ref={root}>
    <button
      ref={trigger}
      type="button"
      className={appearance === "card" ? "na-ctx-hit na-ctx-branch-btn" : worktreeOn ? "na-ctx-wt-btn" : "na-ctx-hit na-cap-branch-btn"}
      data-on={worktreeOn || switching || undefined}
      data-worktree={worktreeOn || undefined}
      data-invalid={problem ? true : undefined}
      aria-label="会话选项"
      aria-haspopup="dialog"
      aria-expanded={open}
      title={chipTitle}
      onClick={() => setOpen(!open)}
    >
      {appearance === "card" ? (
        <>
          {mobileBranch
            ? <span className="na-ctx-mono na-ctx-branch-text">{middleTrunc(mobileBranch, 22)}</span>
            : <GitBranch size={12}/>}
          {mobileWorktreeBadge ? <span className="na-ctx-wt-pill">{mobileWorktreeBadge}</span> : null}
        </>
      ) : worktreeOn ? (
        <span className="na-ctx-wt-pill">{middleTrunc(desktopLabel, 24)}</span>
      ) : desktopLabel ? (
        <span className="na-ctx-mono na-cap-branch-text">{middleTrunc(desktopLabel, 24)}</span>
      ) : (
        <GitBranch size={13}/>
      )}
    </button>
    {open && <div ref={panel} popover="manual" className="model-menu na-model-menu na-options-menu" data-sheet={compact || undefined} role="dialog" aria-label="会话选项"
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          close();
        }
      }}>
      {compact ? <>
        <div className="na-dir-handle" aria-hidden="true"/>
        <div className="na-options-sheet-head">
          <strong>分支与 Worktree</strong>
          <button type="button" className="icon-button" aria-label="关闭分支与 Worktree" onClick={close}><X size={17}/></button>
        </div>
      </> : null}
      <div className="na-options-body">
        <label className="na-option-row" data-disabled={!git || undefined}>
          <span className="na-option-text"><b>Worktree</b>{git ? null : <small>不是 Git 仓库</small>}</span>
          <input type="checkbox" role="switch" className="na-switch" checked={worktreeOn} disabled={!git} onChange={(event) => onToggleWorktree(event.target.checked)}/>
        </label>
        {git && !worktreeOn && branches.length > 0 ? <div className="na-option-field">
          <span className="na-option-label">
            <span>分支</span>
            {dirty ? <em className="na-option-badge is-warn">有未提交改动</em> : null}
          </span>
          <BranchPickerField label="选择分支" value={selectedBranch} branches={branches} currentBranch={currentBranch}
            onChange={(next) => onSelectedBranch(next)} expanded={branchPickerOpen} onExpanded={setBranchPickerOpen} compact={compact}
            emptyLabel="不切换（保持当前分支）"
            occupiedBy={(b) => occupiedBranchLabel(b, currentActivePath, rawWorktrees, repoRoot, namedWorktrees)}/>
        </div> : null}
        {worktreeOn && canUseNamedWorktrees ? <div className="na-mode-tabs" role="tablist" aria-label="Worktree 模式">
          <button type="button" role="tab" className="na-mode-tab" aria-selected={worktreeTab === "named"}
            onClick={() => onWorktreeTab("named")}>
            <span>常用工作树</span>
            {activeNamedCount > 0 ? <span className="na-tab-count">{activeNamedCount}</span> : null}
          </button>
          <button type="button" role="tab" className="na-mode-tab" aria-selected={worktreeTab === "new"}
            onClick={() => onWorktreeTab("new")}>
            <span>新建工作树</span>
          </button>
        </div> : null}
        {worktreeOn && worktreeTab === "named" ? <NamedWorktreePanel
          key={namedActivePathKey || "named"}
          repoRoot={repoRoot}
          rawWorktrees={rawWorktrees}
          namedWorktrees={namedWorktrees}
          onNamedWorktreesChange={onNamedWorktreesChange}
          selectedId={selectedNamed?.id ?? ""}
          onSelect={onSelectNamed}
          onSwitchToNew={() => onWorktreeTab("new")}
          worktreeBranches={worktreeBranches}
          worktreeCurrentBranch={worktreeCurrentBranch}
          worktreeDirty={worktreeDirty}
          worktreeBranch={worktreeBranch}
          worktreeCreateBranch={worktreeCreateBranch}
          onWorktreeBranch={onWorktreeBranch}
          worktreeDirtyAction={worktreeDirtyAction}
          onWorktreeDirtyAction={onWorktreeDirtyAction}
          branchPickerOpen={branchPickerOpen}
          onBranchPickerOpen={setBranchPickerOpen}
          compact={compact}
        /> : null}
        {worktreeOn && worktreeTab === "new" ? <>
          <label className="na-option-field"><span>工作树名称</span>
            <span className="model-menu-search"><Layers size={14} aria-hidden="true"/><input aria-label="工作树名称" value={newWorktreeName}
              maxLength={CLI_WORKTREE_NAME_MAX} placeholder="留空将随机命名" spellCheck={false} autoComplete="off"
              onChange={(event) => onNewWorktreeName(event.target.value)} onKeyDown={(event) => { if (event.key === "Enter") { event.preventDefault(); close(); } }}/></span>
          </label>
          {branches.length > 0 ? <div className="na-option-field">
            <span className="na-option-label"><span>基准分支</span></span>
            <BranchPickerField label="基准分支" value={baseBranch} branches={branches} currentBranch={currentBranch}
              onChange={(next) => onBaseBranch(next)} expanded={branchPickerOpen} onExpanded={setBranchPickerOpen} compact={compact}/>
          </div> : null}
          <label className="na-option-field"><span>新分支</span>
            <span className="model-menu-search"><GitBranch size={14}/><input aria-label="新分支名称" value={newBranch} spellCheck={false} autoComplete="off"
              onChange={(event) => onNewBranch(event.target.value)} onKeyDown={(event) => { if (event.key === "Enter") { event.preventDefault(); close(); } }}/></span>
          </label>
        </> : null}
        {showCurrentAlert ? <div className="na-option-alert" role="alert">
          <span>{problem}</span>
          {dirty && !worktreeOn && switching && !dirtyAction ? <>
            <button type="button" className="na-option-alert-action na-option-alert-danger" onClick={() => onDirtyAction("discard")}>丢弃变更切换</button>
            <button type="button" className="na-option-alert-action" onClick={() => onDirtyAction("keep")}>带着变更切换</button>
            <button type="button" className="na-option-alert-action" onClick={onSwitchToNewWorktree}>改用 Worktree</button>
          </> : null}
        </div> : null}
      </div>
    </div>}
  </div>;
}

function PermissionPicker({
  appearance = "cap",
  engine,
  modes,
  value,
  onChange,
}: {
  appearance?: "cap" | "card";
  engine: CliEngine;
  modes: readonly CliPermissionMode[];
  value: CliPermissionMode;
  onChange(next: CliPermissionMode): void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null), trigger = useRef<HTMLButtonElement>(null), panel = useRef<HTMLDivElement>(null);
  useAnchoredPopover(open, panel, () => trigger.current, () => [root.current], () => setOpen(false), 220, "end", false, "anchored");

  const currentLabel = cliPermissionLabel(engine, value);
  const close = () => { setOpen(false); trigger.current?.focus(); };

  return <div className="model-menu-root na-perm-slot" ref={root}>
    <button
      ref={trigger}
      type="button"
      className={appearance === "card" ? "na-ctx-perm-btn is-icon" : "na-ctx-perm-btn"}
      data-warn={value !== "full" || undefined}
      aria-label="权限"
      aria-haspopup="dialog"
      aria-expanded={open}
      title={`权限 · ${currentLabel}`}
      onClick={() => setOpen(!open)}
    >
      {value === "full" ? <ShieldCheck size={14}/> : <ShieldAlert size={14}/>}
      {appearance === "cap" ? <span>{currentLabel}</span> : null}
    </button>
    {open && <div ref={panel} popover="manual" className="model-menu na-model-menu na-options-menu na-perm-menu" role="dialog" aria-label="权限"
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          close();
        }
      }}>
      <div className="na-model-head"><span>操作权限</span></div>
      <div className="na-options-body">
        <div className="na-option-modes" role="radiogroup" aria-label="权限">
          {modes.map((mode) => <button key={mode} type="button" role="radio" aria-checked={value === mode}
            onClick={() => { onChange(mode); close(); }}>
            {mode === "full" ? <ShieldCheck size={14}/> : <ShieldAlert size={14}/>}
            <span>{cliPermissionLabel(engine, mode)}</span>
            {value === mode ? <Check size={14}/> : null}
          </button>)}
        </div>
      </div>
    </div>}
  </div>;
}
