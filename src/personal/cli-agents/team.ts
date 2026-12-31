// Multi-agent collaboration ("协作") view models, strict parsers, transcript card
// extraction and lead/worker lookup indexes. Re-exports shared wire types/parsers
// from `shared/cli-team` so Core and Web UI stay strictly in sync.
import {
  CLI_ERROR_TEXT,
  CLI_OUTDATED_TEXT,
  cliPermissionModes,
  hasCliFeature,
  isCliDeviceId,
  isCliEngine,
  isCliKey,
  parseCliKey,
  type CliDeviceView,
  type CliEngine,
  type CliSessionKey,
  type CliSessionView,
} from "../../../shared/cli-agents";
import {
  CLI_TEAM_CARD_KINDS,
  DEFAULT_TEAM_SETTINGS,
  TEAM_DISPATCH_MODE_LABEL,
  TEAM_FINDING_SEVERITY_LABEL,
  TEAM_RUN_STATUS_LABEL,
  TEAM_WORKER_STATUS_LABEL,
  buildTeamReportBrief,
  buildTeamTaskBrief,
  extractTeamBlockerInfo,
  formatCliTeamStopReason,
  formatFindingCountsSummary,
  isRunLive,
  isTeamPointerLine,
  isWorkerLive,
  isWorkerVisible,
  isWorkerWorking,
  normalizeFindingSeverity,
  parseTeamRun,
  parseTeamRuns,
  parseTeamSettings,
  parseTeamWorker,
  stripTeamMessageFraming,
  summarizeFindingCounts,
  visibleTeamWorkers,
  type CliTeamBlockerInfo,
  type CliTeamCard,
  type CliTeamCardKind,
  type CliTeamDispatchMode,
  type CliTeamFinding,
  type CliTeamFindingCount,
  type CliTeamRetryOptions,
  type CliTeamRunStatus,
  type CliTeamRunView,
  type CliTeamSettings,
  type CliTeamStopKind,
  type CliTeamStopReason,
  type CliTeamTaskBrief,
  type CliTeamWorkerStatus,
  type CliTeamWorkerView,
} from "../../../shared/cli-team";

export {
  CLI_TEAM_CARD_KINDS,
  DEFAULT_TEAM_SETTINGS,
  TEAM_DISPATCH_MODE_LABEL,
  TEAM_FINDING_SEVERITY_LABEL,
  TEAM_RUN_STATUS_LABEL,
  TEAM_WORKER_STATUS_LABEL,
  buildTeamReportBrief,
  buildTeamTaskBrief,
  extractTeamBlockerInfo,
  formatCliTeamStopReason,
  formatFindingCountsSummary,
  isRunLive,
  isTeamPointerLine,
  isWorkerLive,
  isWorkerVisible,
  isWorkerWorking,
  parseTeamRun,
  parseTeamRuns,
  parseTeamSettings,
  parseTeamWorker,
  stripTeamMessageFraming,
  summarizeFindingCounts,
  visibleTeamWorkers,
  type CliTeamBlockerInfo,
  type CliTeamCard,
  type CliTeamCardKind,
  type CliTeamDispatchMode,
  type CliTeamFinding,
  type CliTeamFindingCount,
  type CliTeamRetryOptions,
  type CliTeamRunStatus,
  type CliTeamRunView,
  type CliTeamSettings,
  type CliTeamStopKind,
  type CliTeamStopReason,
  type CliTeamTaskBrief,
  type CliTeamWorkerStatus,
  type CliTeamWorkerView,
};

export interface CliTeamHandoffSuggestion {
  engine: CliEngine;
  accountId?: string;
  accountName?: string;
}

export interface CliTeamHandoffPreview {
  brief: string;
  files: number;
  suggestions: CliTeamHandoffSuggestion[];
}

export interface CliTeamHandoffRequest {
  requestId: string;
  engine: CliEngine;
  accountId?: string;
  model?: string;
  effort?: string;
  note?: string;
}

export interface CliTeamHandoffResult {
  worker: string;
  run?: CliTeamRunView | null;
}

export function formatTeamStopReason(stop?: CliTeamStopReason, now?: number, timeZone?: string): string | null {
  return stop ? formatCliTeamStopReason(stop, now, timeZone) : null;
}

export function parseTeamHandoffPreview(value: unknown): CliTeamHandoffPreview | null {
  const row = asRecord(value);
  if (!row || typeof row.brief !== "string" || !Array.isArray(row.suggestions)) return null;
  const files = typeof row.files === "number" && Number.isFinite(row.files) && row.files >= 0 ? Math.round(row.files) : 0;
  const suggestions: CliTeamHandoffSuggestion[] = [];
  for (const entry of row.suggestions.slice(0, 50)) {
    const item = asRecord(entry);
    if (!item || !isCliEngine(item.engine)) continue;
    const accountId = typeof item.accountId === "string" && item.accountId.trim() ? item.accountId.trim().slice(0, 128) : undefined;
    const accountName = typeof item.accountName === "string" && item.accountName.trim() ? item.accountName.trim().slice(0, 120) : undefined;
    suggestions.push({
      engine: item.engine,
      ...(accountId ? { accountId } : {}),
      ...(accountName ? { accountName } : {}),
    });
  }
  return {
    brief: row.brief,
    files,
    suggestions,
  };
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : null;
}

const SUPPORTED_TEAM_ENGINES: readonly CliEngine[] = ["claude", "codex", "agy", "pi"];

/** Resolves a collaborator's real target device ID.
 * Prefers `worker.sessionKey` for legacy-Core compatibility, falling back to explicit `worker.deviceId`
 * (e.g. launch failures that never received a session key). */
export function workerDeviceId(worker: Pick<CliTeamWorkerView, "sessionKey" | "deviceId">): string | undefined {
  const fromKey = parseCliKey(worker.sessionKey)?.deviceId;
  if (fromKey) return fromKey;
  if (typeof worker.deviceId === "string") {
    const trimmed = worker.deviceId.trim();
    if (isCliDeviceId(trimmed)) return trimmed;
  }
  return undefined;
}

/** Short device label for a collaborator running on a different device from its lead, or undefined for same-device / legacy unknown. */
export function remoteWorkerDeviceLabel(
  worker: Pick<CliTeamWorkerView, "sessionKey" | "deviceId">,
  leadKey: CliSessionKey,
  deviceById: ReadonlyMap<string, Pick<CliDeviceView, "id" | "name">>,
  fallbackLeadDeviceId?: string,
): string | undefined {
  const targetId = workerDeviceId(worker);
  const leadId = parseCliKey(leadKey)?.deviceId ?? fallbackLeadDeviceId;
  if (!targetId || !leadId || targetId === leadId) return undefined;
  const name = deviceById.get(targetId)?.name?.trim();
  return name || targetId;
}

export interface WorkerRetryTarget {
  deviceId?: string;
  device?: CliDeviceView;
  blocker?: string;
}

export interface WorkerRetryOptions extends WorkerRetryTarget {
  engines: CliEngine[];
}

/** Resolves the real target device for switching engine/model on retry.
 * Never guesses the lead device or a lone visible device when neither `sessionKey` nor `deviceId` is present. */
export function resolveWorkerRetryTarget(
  worker: Pick<CliTeamWorkerView, "sessionKey" | "deviceId">,
  deviceById: ReadonlyMap<string, CliDeviceView>,
): WorkerRetryTarget {
  const targetId = workerDeviceId(worker);
  if (!targetId) return { blocker: "目标电脑未知" };
  const target = deviceById.get(targetId);
  if (!target || !target.online) return { deviceId: targetId, device: target, blocker: "电脑离线" };
  if (!target.cliAgents) return { deviceId: targetId, device: target, blocker: "未开启 Agent 会话" };
  if (!hasCliFeature(target.cliAgents, "team") || !hasCliFeature(target.cliAgents, "permissions")) {
    return { deviceId: targetId, device: target, blocker: CLI_OUTDATED_TEXT };
  }
  return { deviceId: targetId, device: target };
}

/** Resolves live eligible retry engines for a failed worker against its real target device capabilities
 * (matching Core's `device-target.ts`: team, permissions, full dispatch mode, and terminal.ready for Claude/Codex). */
export function resolveWorkerRetryOptions(
  worker: Pick<CliTeamWorkerView, "sessionKey" | "deviceId" | "engine">,
  deviceById: ReadonlyMap<string, CliDeviceView>,
  enabledEngines: readonly CliEngine[],
): WorkerRetryOptions {
  const target = resolveWorkerRetryTarget(worker, deviceById);
  if (target.blocker || !target.device?.cliAgents) {
    return { ...target, engines: [] };
  }
  const cap = target.device.cliAgents;
  const features = cap.features ?? [];
  const candidates = SUPPORTED_TEAM_ENGINES.filter((engine) =>
    cap.engines.includes(engine)
    && enabledEngines.includes(engine)
    && cliPermissionModes(engine, features).includes("full"),
  );
  const engines = candidates.filter((engine) =>
    (engine !== "claude" && engine !== "codex") || cap.terminal.ready,
  );
  if (!engines.length) {
    return {
      ...target,
      engines: [],
      blocker: candidates.length > 0 && !cap.terminal.ready ? CLI_ERROR_TEXT.hc_unavailable : "没有可用的协作引擎",
    };
  }
  engines.sort((a, b) => Number(a === worker.engine) - Number(b === worker.engine));
  return { ...target, engines };
}

// ---------------------------------------------------------------------------
// Indexes for SessionList & SessionPane

export interface TeamWorkerBinding {
  run: CliTeamRunView;
  worker: CliTeamWorkerView;
  /** True when the worker belongs to the lead's current active/paused run. */
  isActiveRun: boolean;
  /** Only a current participant belongs in the lead's primary group. */
  inPrimaryGroup: boolean;
}

export interface TeamIndex {
  runs: readonly CliTeamRunView[];
  /** Runs per lead, live run first, then historical newest first. */
  runsByLead: ReadonlyMap<CliSessionKey, CliTeamRunView[]>;
  /** Currently active or paused run for a lead, if any. */
  activeRunByLead: ReadonlyMap<CliSessionKey, CliTeamRunView>;
  /** Finished runs retain their own members, including workers with no remaining session. */
  historyByLead: ReadonlyMap<CliSessionKey, CliTeamRunView[]>;
  /** Current binding, or the latest historical owner for native session management. */
  workerBySession: ReadonlyMap<CliSessionKey, TeamWorkerBinding>;
  /** All known worker session keys belonging to a lead (across active and historical runs). */
  workerKeysByLead: ReadonlyMap<CliSessionKey, CliSessionKey[]>;
}

/** A report belongs to (run.id, worker.id). Session keys and short names may repeat. */
export function teamHistoryRuns(runs: readonly CliTeamRunView[]): CliTeamRunView[] {
  return runs.flatMap(run => {
    if (isRunLive(run.status)) return [];
    const workers = run.workers.filter(worker => worker.runId === run.id && !worker.unused);
    return workers.length || run.summary?.trim() ? [{ ...run, workers }] : [];
  });
}

function compareRuns(a: CliTeamRunView, b: CliTeamRunView): number {
  // A late update from the previous run may arrive before its closing snapshot.
  const liveA = isRunLive(a.status), liveB = isRunLive(b.status);
  if (liveA !== liveB) return liveA ? -1 : 1;
  if (liveA && a.createdAt !== b.createdAt) return b.createdAt - a.createdAt;
  return (b.finishedAt ?? b.updatedAt) - (a.finishedAt ?? a.updatedAt)
    || b.createdAt - a.createdAt || a.id.localeCompare(b.id);
}

/** Accept only membership rows from this run, once per participant. */
function normalizeRun(run: CliTeamRunView): CliTeamRunView {
  const members = new Map<string, CliTeamWorkerView>();
  for (const worker of run.workers) {
    if (worker.runId !== run.id) continue;
    const previous = members.get(worker.id);
    if (!previous || previous.updatedAt < worker.updatedAt) members.set(worker.id, worker);
  }
  return members.size === run.workers.length ? run : { ...run, workers: [...members.values()] };
}

export function indexTeams(runs: readonly CliTeamRunView[]): TeamIndex {
  const runsByLead = new Map<CliSessionKey, CliTeamRunView[]>();
  const activeRunByLead = new Map<CliSessionKey, CliTeamRunView>();
  const historyByLead = new Map<CliSessionKey, CliTeamRunView[]>();
  const workerBySession = new Map<CliSessionKey, TeamWorkerBinding>();
  const workerKeysByLead = new Map<CliSessionKey, CliSessionKey[]>();

  const latest = new Map<string, CliTeamRunView>();
  for (const run of runs) {
    const previous = latest.get(run.id);
    if (!previous || previous.updatedAt < run.updatedAt) latest.set(run.id, run);
  }
  // Process live bindings before *any* history, even across a lead key change.
  const normalized = [...latest.values()].map(normalizeRun).sort(compareRuns);
  for (const run of normalized) {
    const list = runsByLead.get(run.leadKey) ?? [];
    list.push(run);
    runsByLead.set(run.leadKey, list);
    if (isRunLive(run.status) && !activeRunByLead.has(run.leadKey)) activeRunByLead.set(run.leadKey, run);
    const isActiveRun = activeRunByLead.get(run.leadKey) === run;
    const keys = workerKeysByLead.get(run.leadKey) ?? [];
    for (const worker of run.workers) {
      if (!worker.sessionKey || workerBySession.has(worker.sessionKey)) continue;
      keys.push(worker.sessionKey);
      workerBySession.set(worker.sessionKey, { run, worker, isActiveRun, inPrimaryGroup: isActiveRun });
    }
    workerKeysByLead.set(run.leadKey, keys);
  }
  for (const [leadKey, list] of runsByLead) {
    const history = teamHistoryRuns(list);
    if (history.length) historyByLead.set(leadKey, history);
  }

  return { runs: normalized, runsByLead, activeRunByLead, historyByLead, workerBySession, workerKeysByLead };
}

/** A workbench row can still carry the automatic task title from an earlier run. Keep custom renames. */
export function teamSessionTitle(index: TeamIndex | undefined, key: CliSessionKey, title?: string): string | undefined {
  const binding = index?.workerBySession.get(key);
  if (!binding) return title;
  if (!title || (binding.isActiveRun && index?.historyByLead.get(binding.run.leadKey)?.some(run =>
    run.workers.some(worker => worker.sessionKey === key && worker.title === title)))) return binding.worker.title;
  return title;
}

/** Counts workers of a lead's active run that are currently working (not waiting on user). */
export function activeWorkingWorkers(
  run: CliTeamRunView | undefined,
  sessionsByKey: ReadonlyMap<CliSessionKey, CliSessionView>,
  pending?: ReadonlyMap<string, number>,
): { working: number; waiting: number } {
  if (!run || !isRunLive(run.status)) return { working: 0, waiting: 0 };
  let working = 0;
  let waiting = 0;
  for (const worker of run.workers) {
    if (worker.runId !== run.id || !isWorkerVisible(worker) || worker.status === "stopped") continue;
    const session = worker.sessionKey ? sessionsByKey.get(worker.sessionKey) : undefined;
    const hasPending = worker.sessionKey ? (pending?.get(worker.sessionKey) ?? 0) > 0 : false;
    if (hasPending || worker.pendingRequest || worker.status === "waiting" || (session?.online && session.state === "waiting")) {
      waiting++;
    } else if (isWorkerWorking(worker.status)) {
      working++;
    }
  }
  return { working, waiting };
}

// ---------------------------------------------------------------------------
// Collaboration message cards in transcript

export type ResolveTeamCardSession = (card: CliTeamCard) => CliSessionKey | undefined;

/** Resolve new mail by membership. Legacy mail needs a unique current session key. */
export function createTeamCardResolver(runs: readonly CliTeamRunView[]): ResolveTeamCardSession {
  const active = runs.find(run => isRunLive(run.status));
  if (!active) return () => undefined;
  const sessions = new Map<string, CliSessionKey>();
  const legacyKeys = new Map<CliSessionKey, boolean>();
  for (const run of runs) {
    for (const worker of run.workers) {
      const key = worker.sessionKey;
      if (!key) continue;
      const current = run === active && worker.runId === active.id && !worker.unused;
      if (current) sessions.set(worker.id, key);
      legacyKeys.set(key, current && !legacyKeys.has(key));
    }
  }
  return card => {
    const key = card.sourceSessionKey ?? card.targetSessionKey;
    if (card.runId === undefined && card.workerId === undefined) return key && legacyKeys.get(key) ? key : undefined;
    if (card.runId !== active.id || !card.workerId) return undefined;
    const current = sessions.get(card.workerId);
    return !key || key === current ? current : undefined;
  };
}

type TeamCardLink = Pick<CliTeamCard, "runId" | "workerId" | "sourceSessionKey" | "targetSessionKey">;

function parseTeamCardLink(meta: Record<string, unknown>): TeamCardLink {
  const { runId, workerId, sourceSessionKey, targetSessionKey } = meta;
  const link: TeamCardLink = {};
  // Partial or malformed identity must never fall back to a session-only legacy link.
  if (runId !== undefined || workerId !== undefined) {
    if (!validCardId(runId) || !validCardId(workerId)) return {};
    link.runId = runId;
    link.workerId = workerId;
  }
  if (sourceSessionKey != null) {
    if (!isCliKey(sourceSessionKey)) return {};
    link.sourceSessionKey = sourceSessionKey;
  }
  if (targetSessionKey != null) {
    if (!isCliKey(targetSessionKey)) return {};
    link.targetSessionKey = targetSessionKey;
  }
  return link;
}

function validCardId(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= 128 && !/[\s\p{Cc}]/u.test(value);
}

const CARD_ENVELOPE_RE = /^\s*<!--\s*nexagent-team:([\s\S]*?)-->\s*([\s\S]*)$/;
const PLAIN_TEAM_HEAD_RE = /^\[NexAgent team\]\s+From\s+([^\s·]+)\s+·\s+([^\s·]+)\s+·\s+([^\n]+)(?:\n+([\s\S]*))?$/;
const PLAIN_NUDGE_RE = /^\[NexAgent\]\s+(Your turn ended without a report\.[\s\S]*)$/;
const PLAIN_ASSIGN_RE = /^\[NexAgent\]\s+The lead assigned you a task\.[\s\S]*$/;
const PLAIN_INBOX_RE = /^\[NexAgent\]\s+You have (\d+) new team messages?\.[\s\S]*$/;
const SUBTITLE_PREFIX_RE = /^(?:跟进要求|补充说明|阻塞升级|提问|答复)\s*·\s*/;

function trimOptional(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value.trim() : undefined;
}

function cleanTaskTitleFromSubtitle(subtitle?: string): string | undefined {
  if (!subtitle) return undefined;
  const cleaned = subtitle.replace(SUBTITLE_PREFIX_RE, "").trim();
  return cleaned || undefined;
}

function inferAssigneeFromHeading(heading: string): string | undefined {
  const arrow = /→\s*([^·\n]+)/.exec(heading);
  if (arrow?.[1]?.trim()) return arrow[1].trim();
  const assign = /^派发给\s+([^·\n]+)/.exec(heading);
  if (assign?.[1]?.trim()) return assign[1].trim();
  return undefined;
}

function inferWorkerFromHeading(heading: string): string | undefined {
  if (heading.includes("→")) return undefined;
  const head = heading.split("·")[0]?.trim();
  if (!head || head === "主会话" || head === "NexAgent" || head === "系统催促" || head.startsWith("协作通知")) {
    return undefined;
  }
  return head;
}

function parseFindingCounts(value: unknown): CliTeamFindingCount[] | undefined {
  if (!Array.isArray(value)) return undefined;
  const out: CliTeamFindingCount[] = [];
  for (const entry of value.slice(0, 20)) {
    const row = asRecord(entry);
    if (!row || typeof row.severity !== "string" || typeof row.count !== "number" || !Number.isFinite(row.count) || row.count <= 0) continue;
    const normalized = normalizeFindingSeverity(row.severity);
    out.push({
      severity: normalized.severity,
      label: typeof row.label === "string" && row.label.trim() ? row.label.trim().slice(0, 16) : normalized.label,
      count: Math.round(row.count),
    });
  }
  return out.length ? out : undefined;
}

export function parseTeamCard(text: string): CliTeamCard | null {
  const envelope = CARD_ENVELOPE_RE.exec(text);
  if (envelope) {
    try {
      const meta = asRecord(JSON.parse(envelope[1]!.trim()));
      const rawBody = envelope[2]?.trim() || (typeof meta?.body === "string" ? meta.body.trim() : undefined);
      const isPointerBody = Boolean(rawBody && isTeamPointerLine(rawBody));
      const cleanedBody = rawBody && !isPointerBody ? stripTeamMessageFraming(rawBody) : undefined;
      if (meta && typeof meta.kind === "string" && (CLI_TEAM_CARD_KINDS as readonly string[]).includes(meta.kind) && typeof meta.heading === "string") {
        const kind = meta.kind as CliTeamCardKind;
        const findings: CliTeamFinding[] | undefined = Array.isArray(meta.findings)
          ? meta.findings
            .map((entry) => asRecord(entry))
            .filter((entry): entry is Record<string, unknown> => !!entry && typeof entry.file === "string" && typeof entry.issue === "string")
            .map((entry) => ({
              severity: typeof entry.severity === "string" ? entry.severity : "medium",
              file: String(entry.file),
              ...(typeof entry.line === "number" ? { line: entry.line } : {}),
              issue: String(entry.issue),
            }))
          : undefined;
        const files = Array.isArray(meta.files) ? meta.files.filter((entry): entry is string => typeof entry === "string" && !!entry.trim()) : undefined;
        const outcome = meta.outcome === "succeeded" || meta.outcome === "failed" ? meta.outcome : undefined;
        const subtitle = trimOptional(meta.subtitle);
        const actorLabel = trimOptional(meta.actorLabel);
        const targetLabel = trimOptional(meta.targetLabel);
        const role = trimOptional(meta.role);
        const taskTitle = trimOptional(meta.taskTitle) ?? cleanTaskTitleFromSubtitle(subtitle);
        const explicitBrief = trimOptional(meta.brief) ?? trimOptional(meta.summary);
        const explicitGoal = trimOptional(meta.goal);
        const explicitBlocker = trimOptional(meta.blocker);
        const explicitNeedsHelp = trimOptional(meta.needsHelp) ?? trimOptional(meta.needs);
        const metaCounts = parseFindingCounts(meta.findingCounts);

        const isDispatchLike = kind === "task" || kind === "followup";
        const isReportLike = kind === "report" || kind === "review" || kind === "escalation";
        const assignee = trimOptional(meta.assignee)
          ?? (isDispatchLike ? (targetLabel ?? trimOptional(meta.workerName) ?? inferAssigneeFromHeading(meta.heading)) : undefined);
        const workerName = trimOptional(meta.workerName)
          ?? (isReportLike || kind === "question" ? (actorLabel ?? inferWorkerFromHeading(meta.heading)) : undefined);

        let goal = explicitGoal;
        let brief = explicitBrief;
        let findingCounts = metaCounts;
        let blocker = explicitBlocker;
        let needsHelp = explicitNeedsHelp;

        if (isDispatchLike) {
          const taskSummary = buildTeamTaskBrief({
            title: taskTitle ?? subtitle,
            goal: explicitGoal,
            brief: explicitBrief,
            body: cleanedBody,
          });
          goal = kind === "task" ? (taskSummary.goal || explicitGoal) : explicitGoal;
          brief = taskSummary.brief || explicitBrief;
        } else if (isReportLike) {
          const reportSummary = (explicitBrief || cleanedBody || findings?.length)
            ? buildTeamReportBrief({
              brief: explicitBrief,
              body: cleanedBody,
              findings,
              isReview: kind === "review",
              outcome: kind === "escalation" ? "failed" : outcome,
            })
            : null;
          const blockerInfo = extractTeamBlockerInfo({
            blocker: explicitBlocker,
            needsHelp: explicitNeedsHelp,
            body: cleanedBody,
            brief: reportSummary?.brief,
            kind,
            outcome,
          });
          findingCounts = metaCounts ?? (reportSummary?.findingCounts.length ? reportSummary.findingCounts : undefined);
          brief = reportSummary?.brief || explicitBrief;
          blocker = blockerInfo.blocker;
          needsHelp = blockerInfo.needsHelp;
        }

        return {
          kind,
          heading: meta.heading,
          ...(subtitle ? { subtitle } : {}),
          ...(isCliEngine(meta.actorEngine) ? { actorEngine: meta.actorEngine } : {}),
          ...(actorLabel ? { actorLabel } : {}),
          ...(isCliEngine(meta.targetEngine) ? { targetEngine: meta.targetEngine } : {}),
          ...(targetLabel ? { targetLabel } : {}),
          ...parseTeamCardLink(meta),
          ...(role ? { role } : {}),
          ...(assignee ? { assignee } : {}),
          ...(workerName ? { workerName } : {}),
          ...(taskTitle ? { taskTitle } : {}),
          ...(goal ? { goal } : {}),
          ...(outcome ? { outcome } : {}),
          ...(brief ? { brief } : {}),
          ...(blocker ? { blocker } : {}),
          ...(needsHelp ? { needsHelp } : {}),
          ...(findingCounts?.length ? { findingCounts } : {}),
          ...(cleanedBody ? { body: cleanedBody } : {}),
          ...(files?.length ? { files } : {}),
          ...(findings?.length ? { findings } : {}),
        };
      }
    } catch {
      // fall through to plain-text matchers
    }
  }

  const trimmed = text.trim();
  const plain = PLAIN_TEAM_HEAD_RE.exec(trimmed);
  if (plain) {
    const [, sender, rawType, subject, body] = plain;
    const type = rawType!.toLowerCase();
    const cleanedBody = body ? stripTeamMessageFraming(body) : undefined;
    const looksLikeReview = type === "report" && (
      /审|review/i.test(subject ?? "") ||
      (cleanedBody ? summarizeFindingCounts(undefined, cleanedBody).length > 0 : false)
    );
    const kind: CliTeamCardKind =
      looksLikeReview ? "review"
        : type === "report" ? "report"
          : type === "task" ? "task"
            : type === "question" ? "question"
              : type === "answer" ? "answer"
                : type === "escalation" ? "escalation"
                  : type === "message" ? "followup" : "report";
    const typeLabel: Record<CliTeamCardKind, string> = {
      task: "任务派发",
      report: "完成报告",
      review: "审查结果",
      followup: "修改要求",
      question: "提问",
      answer: "答复",
      nudge: "催促汇报",
      escalation: "异常升级",
      done: "交付摘要",
    };
    const subtitle = subject?.trim();
    const taskTitle = cleanTaskTitleFromSubtitle(subtitle);
    const isDispatchLike = kind === "task" || kind === "followup";
    const isReportLike = kind === "report" || kind === "review" || kind === "escalation";
    const taskSummary = isDispatchLike ? buildTeamTaskBrief({ title: taskTitle ?? subtitle, body: cleanedBody }) : null;
    const reportSummary = isReportLike && cleanedBody
      ? buildTeamReportBrief({
        body: cleanedBody,
        isReview: kind === "review",
        ...(kind === "escalation" ? { outcome: "failed" as const } : {}),
      })
      : null;
    const blockerInfo = isReportLike
      ? extractTeamBlockerInfo({ body: cleanedBody, brief: reportSummary?.brief, kind })
      : null;
    const workerName = isReportLike && sender && sender !== "主会话" && sender !== "NexAgent" ? sender : undefined;
    return {
      kind,
      heading: `${sender} · ${typeLabel[kind]}`,
      ...(subtitle ? { subtitle } : {}),
      actorLabel: sender,
      ...(workerName ? { workerName } : {}),
      ...(taskTitle ? { taskTitle } : {}),
      ...(kind === "task" && taskSummary?.goal ? { goal: taskSummary.goal } : {}),
      ...(taskSummary?.brief ? { brief: taskSummary.brief } : reportSummary?.brief ? { brief: reportSummary.brief } : {}),
      ...(blockerInfo?.blocker ? { blocker: blockerInfo.blocker } : {}),
      ...(blockerInfo?.needsHelp ? { needsHelp: blockerInfo.needsHelp } : {}),
      ...(reportSummary?.findingCounts.length ? { findingCounts: reportSummary.findingCounts } : {}),
      ...(cleanedBody ? { body: cleanedBody } : {}),
    };
  }

  const nudge = PLAIN_NUDGE_RE.exec(trimmed);
  if (nudge) {
    return {
      kind: "nudge",
      heading: "系统催促",
      subtitle: "本轮结束但尚未汇报",
      body: nudge[1],
    };
  }

  if (PLAIN_ASSIGN_RE.test(trimmed)) {
    return {
      kind: "task",
      heading: "主会话 · 已派发任务",
      subtitle: "通过 nex task 读取任务说明",
      brief: "已派发新任务，工人通过 nex task 读取完整任务目标与说明。",
    };
  }

  const inbox = PLAIN_INBOX_RE.exec(trimmed);
  if (inbox) {
    return {
      kind: "nudge",
      heading: `协作通知 · ${inbox[1]} 条新消息`,
      subtitle: "通过 nex inbox 读取",
    };
  }

  return null;
}

/** Synthesizes a read-only inline dispatch card for the lead session transcript without injecting fake mail. */
export function teamDispatchCard(worker: CliTeamWorkerView, leadEngine?: CliEngine): CliTeamCard {
  const title = worker.title.trim() || worker.name;
  return {
    kind: "task",
    runId: worker.runId,
    workerId: worker.id,
    heading: `派发给 ${worker.name}`,
    subtitle: title !== worker.name ? title : undefined,
    actorEngine: leadEngine,
    actorLabel: "主会话",
    targetEngine: worker.engine,
    targetLabel: worker.name,
    targetSessionKey: worker.sessionKey ?? undefined,
    role: worker.role,
    assignee: worker.name,
    workerName: worker.name,
    taskTitle: title,
    brief: worker.summary?.trim() || undefined,
    outcome: worker.status === "failed" ? "failed" : undefined,
  };
}

export interface TeamDispatchCutoff {
  readonly ts: number;
  readonly inclusive: boolean;
}

export interface TeamDispatchCursor {
  readonly total: number;
  /** Consume eligible workers whose `createdAt` precedes `untilTs` (`<` when exclusive, `<=` when inclusive). */
  take(untilTs?: number, inclusive?: boolean): CliTeamWorkerView[];
}

export function createTeamDispatchCursor(
  workers: readonly CliTeamWorkerView[],
  firstBlockTs: number,
  hasMoreOlder: boolean,
): TeamDispatchCursor {
  const eligible = hasMoreOlder && firstBlockTs > 0
    ? workers.filter((worker) => worker.createdAt >= firstBlockTs)
    : workers;
  let index = 0;
  return {
    total: eligible.length,
    take(untilTs?: number, inclusive = false): CliTeamWorkerView[] {
      const batch: CliTeamWorkerView[] = [];
      while (index < eligible.length) {
        const worker = eligible[index]!;
        if (untilTs !== undefined && (inclusive ? worker.createdAt > untilTs : worker.createdAt >= untilTs)) {
          break;
        }
        batch.push(worker);
        index++;
      }
      return batch;
    },
  };
}

/**
 * Returns the causal flush cutoff before a transcript block inside a turn:
 * - Before a `user` block: flush strictly earlier workers (`< ts`), keeping workers spawned by that prompt below it.
 * - Before an `assistant` block: flush at-or-earlier workers (`<= cutoff`), using `max(ts, turn.endedAt)` for a
 *   settled conclusion so workers spawned during the turn appear above the lead's final conclusion.
 */
export function teamDispatchCutoffForBlock(
  block: { readonly id: string; readonly kind: string; readonly ts?: number },
  turn: { readonly conclusion?: string; readonly state: string; readonly endedAt?: number },
): TeamDispatchCutoff | null {
  if (block.kind === "user") {
    return block.ts && block.ts > 0 ? { ts: block.ts, inclusive: false } : null;
  }
  if (block.kind === "assistant") {
    const base = block.ts && block.ts > 0 ? block.ts : 0;
    const isSettledConclusion = block.id === turn.conclusion && turn.state !== "running";
    const ts = isSettledConclusion ? Math.max(base, turn.endedAt ?? 0) : base;
    return ts > 0 ? { ts, inclusive: true } : null;
  }
  return null;
}
