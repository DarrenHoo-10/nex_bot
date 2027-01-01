// Pure helpers for main session rows in the Agent sidebar:
// title cleanup (polite-prefix stripping), prioritized progress line, and weakened location metadata.
import {
  CLI_LIMITS,
  modelFailureReason,
  summarizeUserMessage,
  type CliBriefKind,
  type CliDeviceView,
  type CliEngine,
  type CliSessionKey,
  type CliSessionView,
} from "../../../shared/cli-agents";
import { isTeamPointerLine } from "../../../shared/cli-team";
import type { CliAttentionView } from "./attention";
import { ENGINE_LABEL, folderLabel, isScratchCwd, stripLongPath, type ProjectRef } from "./session-model";
import { isWorkerVisible, isWorkerWorking, TEAM_WORKER_STATUS_LABEL, type CliTeamRunStatus, type CliTeamWorkerView } from "./team";

const LEADING_GREETING = /^(?:你好|您好|哈喽|嗨|hi|hello|hey)[，,！!。:：\s]+/i;
const LEADING_ZH_POLITE =
  /^(?:我想让你|我想要你|我想请你|我先让你|先让你|我再让你|麻烦你帮我|麻烦帮我|请您帮我|请帮我|麻烦你|劳烦你|劳烦|麻烦|请你|请您|帮我|帮忙|你帮我|你可以帮我|你能帮我|能否帮我|能不能帮我|可以帮我|你去看下|你去看看|你去看一下|你去|你先帮我|先帮我|再帮我)(?:看(?:一下|一看|看|下)|查(?:一下|看|下))?[，,：:\s]*/;
const LEADING_EN_POLITE =
  /^(?:(?:please|kindly)\s+(?:help\s+me\s+(?:to\s+)?)?|(?:can|could|would)\s+you\s+(?:please\s+)?(?:help\s+me\s+(?:to\s+)?)?|i(?:'d\s+like|\s+want)\s+you\s+to\s+|help\s+me\s+(?:to\s+)?)/i;
const HAS_CJK = /[\u3400-\u9fff\uf900-\ufaff]/;
const TITLE_URL = /https?:\/\/[^\s<>()"'…「」『』【】（）\u3000-\u9fff\uf900-\ufaff\uff00-\uffef]+/gi;
const URL_TRAILING_PUNCT = /[.,;:!?\]}]+$/;
const GITHUB_RESERVED_PATHS = new Set([
  "settings", "notifications", "marketplace", "explore", "topics", "trending",
  "login", "signup", "orgs", "issues", "pulls", "search", "sponsors", "features",
  "pricing", "enterprise", "about", "contact", "security", "codespaces",
  "collections", "events", "new", "organizations",
]);

function shortenSingleUrl(rawUrl: string): string {
  try {
    const parsed = new URL(rawUrl);
    const host = parsed.hostname.toLowerCase().replace(/^www\./, "");
    if (!host || (!host.includes(".") && host !== "localhost")) return rawUrl;
    if (host === "github.com") {
      const parts = parsed.pathname.split("/").filter(Boolean);
      if (parts.length >= 2 && !GITHUB_RESERVED_PATHS.has(parts[0]!.toLowerCase())) {
        const repo = parts[1]!.replace(/\.git$/i, "");
        if (repo) return `${parts[0]}/${repo}`;
      }
      return "github.com";
    }
    return host;
  } catch {
    return rawUrl;
  }
}

/** Shortens URLs for sidebar display only: GitHub repo URLs become `owner/repo`,
 * other HTTP(S) URLs become their hostname (without leading `www.`). */
export function shortenTitleUrls(title: string): string {
  if (!title || !/https?:\/\//i.test(title)) return title;
  return title.replace(TITLE_URL, (match, offset: number, source: string) => {
    const punct = URL_TRAILING_PUNCT.exec(match)?.[0] ?? "";
    const core = punct ? match.slice(0, -punct.length) : match;
    const short = shortenSingleUrl(core);
    if (short === core) return match;
    const prev = offset > 0 ? source[offset - 1]! : "";
    const next = source[offset + match.length] ?? "";
    const leadSpace = prev && HAS_CJK.test(prev) ? " " : "";
    const tailSpace = !punct && next && HAS_CJK.test(next) ? " " : "";
    return `${leadSpace}${short}${punct}${tailSpace}`;
  });
}

const UNSAFE_SUMMARY =
  /^(?:[[{<$]|~~~)|`{3}|:\/\/|\/api\/|[?&]\w+=|[\w+/=-]{28,}|(?:authorization|bearer|cookie|password|passwd|secret|token|api[_ -]?key|private[_ -]?key)\b|密码|口令|令牌|密钥|验证码|私钥|凭据|凭证/i;
const SENTENCE_SPLIT = /(?<=[。！？；])|(?<=[!?;])(?=\s)/;
const SHORT_SUMMARY_MIN_CHARS = 10;

function isSubstantialTitle(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed) return false;
  const charCount = Array.from(trimmed).length;
  if (HAS_CJK.test(trimmed)) return charCount >= 4;
  return charCount >= 6 && trimmed.split(/\s+/).length >= 2;
}

/** Deterministically strips conversational/polite leading prefixes from a session title.
 * Preserves the original text when stripping would leave the title too short. */
export function cleanSessionTitle(raw: string): string {
  const base = summarizeUserMessage(raw).replace(/\s+/g, " ").trim();
  if (!base || isTeamPointerLine(base)) return "";
  let current = base;
  for (let pass = 0; pass < 2; pass++) {
    const next = current
      .replace(LEADING_GREETING, "")
      .replace(LEADING_ZH_POLITE, "")
      .replace(LEADING_EN_POLITE, "")
      .trim();
    if (!next || next === current) break;
    current = next;
  }
  return isSubstantialTitle(current) ? current : base;
}

export interface MainRowTitleInput {
  session: Pick<CliSessionView, "title" | "engine" | "titleSource">;
  /** Explicit user rename or workbench title. Preserved as-is without stripping polite prefixes. */
  rename?: string | null;
  /** Active collaboration title for a lead session when not renamed by the user. */
  teamTitle?: string | null;
}

/** Main row title priority:
 * user rename > collaboration title > engine-written title (native) > memory library title > cleaned first user message > engine fallback. */
export function resolveMainRowTitle({ session, rename, teamTitle }: MainRowTitleInput): string {
  const renamed = rename ? summarizeUserMessage(rename).replace(/\s+/g, " ").trim() : "";
  if (renamed) return renamed;
  const collab = teamTitle ? cleanSessionTitle(teamTitle) : "";
  if (collab) return collab;
  const isWritten = session.titleSource === "native" || session.titleSource === "memory";
  const resolved = isWritten
    ? summarizeUserMessage(session.title).replace(/\s+/g, " ").trim()
    : cleanSessionTitle(session.title);
  if (resolved) return resolved;
  return `${ENGINE_LABEL[session.engine as CliEngine]} 会话`;
}

type GraphemeSegmenter = { segment(text: string): Iterable<{ segment: string }> };

const GRAPHEME_SEGMENTER: GraphemeSegmenter | undefined =
  typeof Intl !== "undefined" && "Segmenter" in Intl
    ? new (Intl as unknown as {
      Segmenter: new (locale?: string, options?: { granularity: "grapheme" }) => GraphemeSegmenter;
    }).Segmenter(undefined, { granularity: "grapheme" })
    : undefined;

function compareUtf16(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

function takeUtf16Prefix(text: string, maxUnits: number): string {
  if (maxUnits <= 0) return "";
  if (text.length <= maxUnits) return text;
  let out = "";
  let used = 0;
  if (GRAPHEME_SEGMENTER) {
    for (const { segment } of GRAPHEME_SEGMENTER.segment(text)) {
      const len = segment.length;
      if (used + len > maxUnits) break;
      out += segment;
      used += len;
    }
    return out;
  }
  for (const cp of text) {
    const len = cp.length;
    if (used + len > maxUnits) break;
    out += cp;
    used += len;
  }
  return out;
}

function truncateUtf16WithEllipsis(text: string, maxUnits: number): string {
  if (maxUnits <= 0) return "";
  if (text.length <= maxUnits) return text;
  return `${takeUtf16Prefix(text, maxUnits - 1)}…`;
}

/** Keep raw tool payloads, credential prompts and URLs out of sidebar summaries.
 * Joins a short (< 10 char) leading sentence with the following sentence and caps at `CLI_LIMITS.brief` UTF-16 units. */
export function safeSidebarSummary(raw?: string | null): string | undefined {
  const trimmed = raw?.trim();
  const sample = trimmed ? takeUtf16Prefix(trimmed, 360) : undefined;
  if (!sample || UNSAFE_SUMMARY.test(sample)) return undefined;
  const normalized = sample.replace(/\s+/g, " ").trim();
  if (!normalized) return undefined;
  const parts = normalized.split(SENTENCE_SPLIT).map((p) => p.trim()).filter(Boolean);
  let candidate = "";
  for (const part of parts) {
    if (!candidate) candidate = part;
    else candidate = /[。！？；]$/.test(candidate) ? candidate + part : `${candidate} ${part}`;
    if (Array.from(candidate).length >= SHORT_SUMMARY_MIN_CHARS) break;
  }
  candidate = candidate || normalized;
  return truncateUtf16WithEllipsis(candidate, CLI_LIMITS.brief);
}

function normalizeForCompare(text: string): string {
  return text.toLocaleLowerCase().replace(/[\s。！？!?,，.…]+/g, "");
}

function dedupAgainstTitle(summary: string | undefined, title: string): string | undefined {
  if (!summary) return undefined;
  const normSummary = normalizeForCompare(summary);
  const normTitle = normalizeForCompare(title);
  if (!normSummary || normSummary === normTitle) return undefined;
  return summary;
}

export type MainRowProgressTone = "waiting" | "failed" | "running" | "done" | "bot" | "muted" | "paused" | "offline";

export interface MainRowProgress {
  tone?: MainRowProgressTone;
  statusLabel?: string;
  separator?: "colon" | "dot";
  text?: string;
  showDoneDot?: boolean;
  emphasis?: "waiting" | "error";
  /** True when the rendered status chip comes from AttentionStatus phase semantics (e.g. "在问你"). */
  isAttentionTag?: boolean;
}

export interface MainRowTeamCounts {
  status: CliTeamRunStatus;
  working: number;
  waiting: number;
  done: number;
  total: number;
}

export interface MainRowProgressInput {
  title: string;
  tone: "offline" | "running" | "waiting" | "idle" | "stopped" | "failed" | "reported";
  waiting: boolean;
  asked: number;
  waitingFor?: string;
  waitingLine?: string;
  hasChildWaiting: boolean;
  attention?: CliAttentionView;
  team?: MainRowTeamCounts;
  brief?: string;
  lastSummary?: string;
  workerSummary?: string;
}

function formatTeamCompletion(done: number, total: number): string | undefined {
  if (total <= 0) return undefined;
  if (total === 1 && done === 0) return undefined;
  return `已完成 ${done}/${total}`;
}

function stripErrorPrefix(text: string): string {
  return text.replace(/^(?:出错了|出错|错误)[：:]\s*/, "").trim();
}

function formatWaitingLine(
  waitingLine: string,
  asked: number,
): Pick<MainRowProgress, "statusLabel" | "separator" | "text"> {
  const suffix = asked > 1 ? ` ${asked}` : "";
  if (waitingLine.startsWith("要运行 ")) {
    const cmd = waitingLine.slice(4).trim();
    return { statusLabel: `等你批准${suffix}`, separator: "colon", text: cmd || "执行命令" };
  }
  if (/^要(?:修改|改动|使用) /.test(waitingLine)) {
    return { statusLabel: `等你批准${suffix}`, separator: "colon", text: waitingLine.slice(1).trim() };
  }
  if (waitingLine === "需要你的批准" || waitingLine === "要运行命令" || waitingLine === "要修改文件") {
    return { statusLabel: `等你处理${suffix}`, separator: "colon", text: waitingLine };
  }
  if (asked <= 1 && /^(?:等待|等你|需要你)/.test(waitingLine)) {
    return { statusLabel: waitingLine };
  }
  const isQuestion = /[？?]$/.test(waitingLine) || /^(?:用|选|是否|要不要|请确认|接下来|哪)/.test(waitingLine);
  return {
    statusLabel: isQuestion ? `问你${suffix}` : `等你处理${suffix}`,
    separator: "colon",
    text: waitingLine,
  };
}

/** Resolves the prioritized second-line progress for a main session row:
 * 1. Waiting / needs user action
 * 2. Error
 * 3. Active collaboration team
 * 4. Running / dispatched
 * 5. Latest turn summary (last reply sentence or last user prompt) */
export function resolveMainRowProgress(input: MainRowProgressInput): MainRowProgress {
  const {
    title,
    tone,
    waiting,
    asked,
    waitingFor,
    waitingLine,
    hasChildWaiting,
    attention,
    team,
    brief,
    lastSummary,
    workerSummary,
  } = input;

  // 1. Waiting / needs user action
  if (attention?.phase === "decide" && !waiting && !hasChildWaiting) {
    return {
      tone: "waiting",
      statusLabel: "待你决定",
      separator: "colon",
      text: safeSidebarSummary(attention.dispatch?.question || attention.mobilePreview),
      emphasis: "waiting",
      isAttentionTag: true,
    };
  }
  if (waiting || hasChildWaiting || attention?.phase === "needs_you") {
    const cleanWaitingLine = waitingLine ? safeSidebarSummary(waitingLine) : undefined;
    if (cleanWaitingLine) {
      return {
        tone: "waiting",
        ...formatWaitingLine(cleanWaitingLine, asked),
        emphasis: "waiting",
        isAttentionTag: true,
      };
    }
    if (team && team.waiting > 0 && !waiting) {
      const extra = [
        team.status === "paused"
          ? "协作已暂停"
          : team.working > 0
            ? `${team.working} 个 Agent 工作中`
            : "",
        formatTeamCompletion(team.done, team.total) ?? "",
      ].filter(Boolean).join(" · ");
      return {
        tone: "waiting",
        statusLabel: `${team.waiting} 项待处理`,
        separator: "dot",
        text: extra || safeSidebarSummary(attention?.workerCards?.[0]?.preview),
        emphasis: "waiting",
        isAttentionTag: true,
      };
    }
    const cleanWaitingFor = safeSidebarSummary(waitingFor);
    if (cleanWaitingFor) {
      if (asked <= 1 && /^(?:等待|等你|需要你)/.test(cleanWaitingFor)) {
        return {
          tone: "waiting",
          statusLabel: cleanWaitingFor,
          emphasis: "waiting",
          isAttentionTag: true,
        };
      }
      return {
        tone: "waiting",
        statusLabel: asked > 1 ? `等你处理 ${asked}` : "等你处理",
        separator: "colon",
        text: cleanWaitingFor,
        emphasis: "waiting",
        isAttentionTag: true,
      };
    }
    const cardPreview = safeSidebarSummary(attention?.workerCards?.[0]?.preview || attention?.mobilePreview);
    return {
      tone: "waiting",
      statusLabel: asked > 1 ? `等你处理 ${asked}` : "等你处理",
      separator: cardPreview ? "colon" : undefined,
      text: cardPreview,
      emphasis: "waiting",
      isAttentionTag: true,
    };
  }
  if (attention?.phase === "asked") {
    const question = safeSidebarSummary(attention.mobilePreview || lastSummary);
    return {
      tone: "done",
      statusLabel: "在问你",
      separator: question ? "colon" : undefined,
      text: question,
      isAttentionTag: true,
    };
  }

  // 2. Error
  if (attention?.phase === "error" || tone === "failed") {
    const rawError = attention?.error;
    const friendly = rawError ? modelFailureReason(rawError) : null;
    const cleanError = friendly
      ?? safeSidebarSummary(rawError)
      ?? safeSidebarSummary(attention?.mobilePreview)
      ?? safeSidebarSummary(lastSummary);
    const body = cleanError ? stripErrorPrefix(cleanError) : "";
    return {
      tone: "failed",
      statusLabel: "出错",
      separator: "colon",
      text: body || "上一轮执行出错",
      emphasis: "error",
      isAttentionTag: true,
    };
  }

  // 3. Active collaboration team
  if (team && (team.working > 0 || team.status === "paused")) {
    if (team.status === "paused") {
      const doneText = formatTeamCompletion(team.done, team.total);
      return {
        tone: "paused",
        statusLabel: "协作已暂停",
        separator: doneText ? "dot" : undefined,
        text: doneText,
      };
    }
    const doneText = formatTeamCompletion(team.done, team.total);
    return {
      tone: "running",
      statusLabel: `${team.working} 个 Agent 工作中`,
      separator: doneText ? "dot" : undefined,
      text: doneText,
    };
  }
  if (attention?.mobileTeam && attention.mobileTeam.total > 0 && (tone === "running" || attention.phase === "working")) {
    const activeCount = Math.max(1, attention.mobileTeam.total - attention.mobileTeam.done);
    const doneText = formatTeamCompletion(attention.mobileTeam.done, attention.mobileTeam.total);
    return {
      tone: "running",
      statusLabel: `${activeCount} 个 Agent 工作中`,
      separator: doneText ? "dot" : undefined,
      text: doneText,
    };
  }

  // 4. Running / dispatched
  if (attention?.phase === "dispatched") {
    const count = attention.dispatch?.reworkCount ?? 0;
    const detail = dedupAgainstTitle(
      safeSidebarSummary(attention.mobilePreview)
        || safeSidebarSummary(attention.dispatch?.title)
        || safeSidebarSummary(lastSummary),
      title,
    );
    return {
      tone: "bot",
      statusLabel: count > 0 ? `续派 ${count} 次` : "派活中",
      separator: detail ? "dot" : undefined,
      text: detail,
      isAttentionTag: true,
    };
  }
  if (tone === "running" || attention?.phase === "working") {
    const activity = dedupAgainstTitle(
      safeSidebarSummary(attention?.mobilePreview)
        || safeSidebarSummary(lastSummary)
        || safeSidebarSummary(workerSummary),
      title,
    );
    return {
      tone: "running",
      statusLabel: "运行中",
      separator: activity ? "dot" : undefined,
      text: activity,
    };
  }

  // 5. Rest (unread done, or read idle / stopped / offline)
  const summary = dedupAgainstTitle(
    safeSidebarSummary(attention?.mobilePreview)
      || safeSidebarSummary(brief)
      || safeSidebarSummary(lastSummary)
      || safeSidebarSummary(workerSummary),
    title,
  );
  if (attention?.phase === "completed") {
    return {
      tone: "done",
      statusLabel: "已完成",
      separator: summary ? "dot" : undefined,
      text: summary,
      isAttentionTag: true,
    };
  }
  if (attention?.phase === "failed") {
    return {
      tone: "failed",
      statusLabel: "失败",
      separator: summary ? "dot" : undefined,
      text: summary,
      isAttentionTag: true,
    };
  }
  if (attention?.phase === "cancelled") {
    return {
      tone: "muted",
      statusLabel: "已取消",
      separator: summary ? "dot" : undefined,
      text: summary,
      isAttentionTag: true,
    };
  }
  if (attention?.phase === "done") {
    return {
      showDoneDot: true,
      text: summary,
    };
  }
  if (tone === "offline") {
    return summary
      ? { text: summary }
      : { tone: "offline", statusLabel: "电脑离线" };
  }
  return summary ? { text: summary } : {};
}

export interface MainRowPlace {
  project: string;
  device?: string;
  offlineTag?: string;
  full: string;
}

/** Resolves weakened project/device location metadata.
 * Device name only appears in all-devices mode when more than one device exists. */
export function resolveMainRowPlace(input: {
  project: ProjectRef;
  online: boolean;
  device?: CliDeviceView;
  deviceCount: number;
  activeDeviceId: string | null;
}): MainRowPlace {
  const { project, online, device, deviceCount, activeDeviceId } = input;
  const showDevice = deviceCount > 1 && !activeDeviceId && Boolean(device);
  const deviceLabel = showDevice && device
    ? (device.online ? device.name : `${device.name} · ${device.wakeable ? "休眠" : "离线"}`)
    : undefined;
  const offlineTag = !showDevice && !online
    ? (device?.wakeable ? "休眠" : "离线")
    : undefined;
  const full = [project.label, deviceLabel, offlineTag].filter(Boolean).join(" · ");
  return {
    project: project.label,
    ...(deviceLabel ? { device: deviceLabel } : {}),
    ...(offlineTag ? { offlineTag } : {}),
    full,
  };
}

export interface OutlineBranchEntry {
  session: CliSessionView;
  depth: number;
  childCount: number;
  guides: number[];
}

export const PROJECT_GROUP_DEFAULT_LIMIT = 4;
export const COLD_PROJECT_MAX_AGE_MS = 7 * 24 * 3_600_000;
export const OTHER_GROUP_KEY = "\u0000other";

export interface ProjectOverviewBranch<T extends OutlineBranchEntry = OutlineBranchEntry> {
  root: CliSessionView;
  waiting: boolean;
  live: boolean;
  unread: boolean;
  isError: boolean;
  isOpen: boolean;
  duplicateTitle: boolean;
  entries: T[];
}

export interface ProjectOverviewGroup<T extends OutlineBranchEntry = OutlineBranchEntry> {
  key: string;
  name: string;
  openCount: number;
  latestAt: number;
  branches: ProjectOverviewBranch<T>[];
}

export interface ProjectOverviewLayout<T extends OutlineBranchEntry = OutlineBranchEntry> {
  /** Cross-project active/waiting roots shown at the top ("现在"区), waiting first. */
  nowBranches: ProjectOverviewBranch<T>[];
  /** Named project groups (by `session.projectName`), ordered by latest activity desc. */
  groups: ProjectOverviewGroup<T>[];
  /** Sessions without `projectName` plus demoted cold project groups (>7d, no open/error/unread/live/waiting), folded at bottom as "其他". */
  otherBranches: ProjectOverviewBranch<T>[];
}

function compareBranchesByTimeDesc<T extends OutlineBranchEntry>(
  a: ProjectOverviewBranch<T>,
  b: ProjectOverviewBranch<T>,
): number {
  return b.root.lastActivityAt - a.root.lastActivityAt || compareUtf16(a.root.key, b.root.key);
}

function branchAttentionPriority<T extends OutlineBranchEntry>(b: ProjectOverviewBranch<T>): number {
  return b.isOpen ? 3 : b.isError ? 2 : b.unread ? 1 : 0;
}

/** Orders branches inside a project group:
 * 1. Priority-picks the default exposed `limit` (4) rows so open / error / unread items are never folded away.
 * 2. Sorts those default exposed rows by `lastActivityAt` desc (newest first).
 * 3. Sorts the remaining overflow rows by `lastActivityAt` desc as well. */
export function orderProjectGroupBranches<T extends OutlineBranchEntry>(
  branches: readonly ProjectOverviewBranch<T>[],
  limit = PROJECT_GROUP_DEFAULT_LIMIT,
): ProjectOverviewBranch<T>[] {
  if (branches.length <= 1) return [...branches];
  const prioritized = [...branches].sort(
    (a, b) =>
      branchAttentionPriority(b) - branchAttentionPriority(a) ||
      compareBranchesByTimeDesc(a, b),
  );
  const cutoff = Math.max(0, limit);
  const featured = prioritized.slice(0, cutoff).sort(compareBranchesByTimeDesc);
  const overflow = prioritized.slice(cutoff).sort(compareBranchesByTimeDesc);
  return [...featured, ...overflow];
}

/** Returns true when a named project group is cold (>7 days inactive and has no open/error/unread/waiting/live items)
 * and should be demoted into the bottom "其他" bucket. */
export function isColdProjectGroup<T extends OutlineBranchEntry>(
  group: Pick<ProjectOverviewGroup<T>, "latestAt" | "openCount" | "branches">,
  options: { now: number; hasNowBranch: boolean; maxAgeMs?: number },
): boolean {
  const maxAgeMs = options.maxAgeMs ?? COLD_PROJECT_MAX_AGE_MS;
  if (options.hasNowBranch || group.openCount > 0) return false;
  if (group.branches.some((b) => b.isOpen || b.isError || b.unread || b.waiting || b.live)) {
    return false;
  }
  return options.now - group.latestAt > maxAgeMs;
}

function markDuplicateTitles<T extends OutlineBranchEntry>(
  branches: ProjectOverviewBranch<T>[],
  titleOf: (session: CliSessionView) => string,
) {
  const counts = new Map<string, number>();
  for (const b of branches) {
    const t = titleOf(b.root).trim();
    if (!t) continue;
    counts.set(t, (counts.get(t) ?? 0) + 1);
  }
  for (const b of branches) {
    const t = titleOf(b.root).trim();
    b.duplicateTitle = Boolean(t && (counts.get(t) ?? 0) >= 2);
  }
}

/** Returns true when no session in the full unfiltered list carries a non-empty `projectName`
 * (legacy Core compatibility: enables `repoRoot` folder-name fallback). */
export function usesLegacyRepoProjectFallback(
  sessions: readonly Pick<CliSessionView, "projectName">[],
): boolean {
  return !sessions.some((session) => Boolean(session.projectName?.trim()));
}

/** Resolves display project name for a session: prefers `session.projectName`;
 * only falls back to Git `repoRoot` folder name when `allowRepoFallback` is true (legacy Core). */
export function fallbackRepoProjectName(
  session: Pick<CliSessionView, "projectName" | "repoRoot">,
  allowRepoFallback = false,
): string | undefined {
  const explicit = session.projectName?.trim();
  if (explicit) return explicit;
  if (!allowRepoFallback) return undefined;
  const repo = session.repoRoot?.trim();
  if (!repo || isScratchCwd(repo)) return undefined;
  const label = folderLabel(stripLongPath(repo));
  if (!label || label === "/" || label === "\\" || label === "未知目录") return undefined;
  return label;
}

/** Builds Layout D ("现在" + project groups by `projectName` + "其他"):
 * - Active/waiting main sessions move to `nowBranches` (waiting first) and never repeat below.
 * - Remaining sessions group by `projectName` (falling back to Git `repoRoot` folder name only when `allowRepoFallback` is true on legacy Cores); cold groups (>7d with no open/error/unread/waiting/live) demote into `otherBranches`.
 * - Active groups sort by latest activity; inside each group, priority-pick top 4 (open/error/unread first), then sort both featured 4 and overflow by `lastActivityAt` desc.
 * - Remaining sessions (no project name + demoted cold groups) go into `otherBranches`, sorted by `lastActivityAt` desc.
 * - Duplicate titles within the same group are flagged so overflow rows still show their brief. */
export function buildProjectOverviewLayout<T extends OutlineBranchEntry>(
  outline: readonly T[],
  options: {
    isWaiting: (root: CliSessionView, entries: readonly T[]) => boolean;
    isLive: (root: CliSessionView, entries: readonly T[]) => boolean;
    isUnread: (root: CliSessionView) => boolean;
    isError: (root: CliSessionView) => boolean;
    isOpen: (root: CliSessionView) => boolean;
    titleOf: (root: CliSessionView) => string;
    projectNameOf?: (root: CliSessionView) => string | undefined;
    allowRepoFallback?: boolean;
    now?: number;
  },
): ProjectOverviewLayout<T> {
  const nowMs = options.now ?? Date.now();
  const allowRepoFallback = options.allowRepoFallback ?? false;
  const nowBranches: ProjectOverviewBranch<T>[] = [];
  const nowProjectNames = new Set<string>();
  const groupMap = new Map<string, ProjectOverviewGroup<T>>();
  const otherBranches: ProjectOverviewBranch<T>[] = [];

  for (let i = 0; i < outline.length;) {
    let end = i + 1;
    while (end < outline.length && outline[end]!.depth > 0) end++;
    const entries = outline.slice(i, end);
    const root = entries[0]!.session;
    const waiting = options.isWaiting(root, entries);
    const live = options.isLive(root, entries);
    const unread = options.isUnread(root);
    const isError = options.isError(root);
    const isOpen = options.isOpen(root);
    const pname = (
      options.projectNameOf
        ? options.projectNameOf(root)
        : fallbackRepoProjectName(root, allowRepoFallback)
    )?.trim();
    const branch: ProjectOverviewBranch<T> = {
      root,
      waiting,
      live,
      unread,
      isError,
      isOpen,
      duplicateTitle: false,
      entries,
    };

    if (waiting || live) {
      nowBranches.push(branch);
      if (pname) nowProjectNames.add(pname);
    } else if (pname) {
      const existing = groupMap.get(pname);
      if (existing) {
        existing.branches.push(branch);
        if (isOpen) existing.openCount += 1;
        existing.latestAt = Math.max(existing.latestAt, root.lastActivityAt);
      } else {
        groupMap.set(pname, {
          key: pname,
          name: pname,
          openCount: isOpen ? 1 : 0,
          latestAt: root.lastActivityAt,
          branches: [branch],
        });
      }
    } else {
      otherBranches.push(branch);
    }
    i = end;
  }

  nowBranches.sort(
    (a, b) =>
      Number(b.waiting) - Number(a.waiting) ||
      compareBranchesByTimeDesc(a, b),
  );
  markDuplicateTitles(nowBranches, options.titleOf);

  const groups: ProjectOverviewGroup<T>[] = [];
  for (const group of groupMap.values()) {
    if (isColdProjectGroup(group, { now: nowMs, hasNowBranch: nowProjectNames.has(group.name) })) {
      otherBranches.push(...group.branches);
    } else {
      group.branches = orderProjectGroupBranches(group.branches, PROJECT_GROUP_DEFAULT_LIMIT);
      markDuplicateTitles(group.branches, options.titleOf);
      groups.push(group);
    }
  }
  groups.sort(
    (a, b) => b.latestAt - a.latestAt || compareUtf16(a.name, b.name),
  );

  otherBranches.sort(compareBranchesByTimeDesc);
  markDuplicateTitles(otherBranches, options.titleOf);

  return { nowBranches, groups, otherBranches };
}

export interface VisibleOverviewOptions {
  expandedKeys: ReadonlySet<string>;
  showAll: boolean;
  selectedKey?: CliSessionKey | null;
  limit?: number;
  allowRepoFallback?: boolean;
}

export interface VisibleOverviewGroup<T extends OutlineBranchEntry = OutlineBranchEntry> {
  group: ProjectOverviewGroup<T>;
  /** Branches rendered before the fold header in ordinary ("default") row style. */
  primaryBranches: ProjectOverviewBranch<T>[];
  /** Overflow branches rendered after the fold header when expanded (weakened/compact style). */
  expandedBranches: ProjectOverviewBranch<T>[];
  /** All currently visible branches in exact visual/keyboard order (`primaryBranches` + `expandedBranches`). */
  visibleBranches: ProjectOverviewBranch<T>[];
  /** Number of branches currently folded away (0 when expanded, `showAll`, or nothing left to fold). */
  foldedCount: number;
  /** Whether this group's overflow is currently expanded (`showAll` with items, or user-expanded). */
  expanded: boolean;
  /** Whether to render the fold toggle ("另外 N 个" / "收起另外 N 个"). */
  showFoldToggle: boolean;
}

export interface VisibleOverviewOther<T extends OutlineBranchEntry = OutlineBranchEntry> {
  /** Branches rendered before the "其他" fold header (or directly when no named projects exist / `showAll`) in ordinary row style. */
  primaryBranches: ProjectOverviewBranch<T>[];
  /** Branches rendered after the "其他" fold header when expanded (weakened/compact style). */
  expandedBranches: ProjectOverviewBranch<T>[];
  /** All currently visible branches in exact visual/keyboard order (`primaryBranches` + `expandedBranches`). */
  visibleBranches: ProjectOverviewBranch<T>[];
  /** Number of "其他" branches currently folded away (0 when expanded, `showAll`, no named projects exist, or nothing left to fold). */
  foldedCount: number;
  /** Whether "其他" is currently expanded (`showAll` with items, or user-expanded). */
  expanded: boolean;
  /** Whether to render the "其他 · N 个" fold header. */
  showFoldToggle: boolean;
}

export interface VisibleOverviewLayout<T extends OutlineBranchEntry = OutlineBranchEntry> {
  nowBranches: ProjectOverviewBranch<T>[];
  groups: VisibleOverviewGroup<T>[];
  other: VisibleOverviewOther<T>;
  /** All currently visible branches across Now, Groups, and Other in exact visual/keyboard order. */
  visibleBranches: ProjectOverviewBranch<T>[];
}

function branchContainsKey<T extends OutlineBranchEntry>(
  branch: ProjectOverviewBranch<T>,
  selectedKey?: CliSessionKey | null,
): boolean {
  if (!selectedKey) return false;
  if (branch.root.key === selectedKey) return true;
  return branch.entries.some((entry) => entry.session.key === selectedKey);
}

/** Resolves which branches in Layout D are visible, how many remain folded, and whether fold headers render.
 * - `showAll` (search / filter / archive): expose all branches with no fold headers.
 * - When project groups are empty and no "现在" session has a project name (via `fallbackRepoProjectName`): expose "其他"
 *   directly in ordinary style with no fold header.
 * - Otherwise: top `limit` (4) per project group, "其他" folded by default, `expandedKeys` expands its section.
 * - When `selectedKey` (or any child entry inside a branch) falls in a folded bucket: surface that branch in ordinary
 *   style right before the fold header, decrement `foldedCount` by 1, and hide the fold header if `foldedCount` reaches 0.
 * - Never mutates `expandedKeys` and never duplicates a branch across primary and expanded zones. */
export function resolveVisibleOverview<T extends OutlineBranchEntry>(
  layout: ProjectOverviewLayout<T>,
  options: VisibleOverviewOptions,
): VisibleOverviewLayout<T> {
  const { expandedKeys, showAll, selectedKey } = options;
  const allowRepoFallback = options.allowRepoFallback ?? false;
  const limit = Math.max(0, options.limit ?? PROJECT_GROUP_DEFAULT_LIMIT);
  const nowBranches = [...layout.nowBranches];

  const groups: VisibleOverviewGroup<T>[] = layout.groups.map((group) => {
    if (showAll) {
      const primaryBranches = [...group.branches];
      return {
        group,
        primaryBranches,
        expandedBranches: [],
        visibleBranches: primaryBranches,
        foldedCount: 0,
        expanded: primaryBranches.length > 0,
        showFoldToggle: false,
      };
    }

    const defaultBranches = group.branches.slice(0, limit);
    const overflowBranches = group.branches.slice(limit);
    if (overflowBranches.length === 0) {
      return {
        group,
        primaryBranches: defaultBranches,
        expandedBranches: [],
        visibleBranches: defaultBranches,
        foldedCount: 0,
        expanded: false,
        showFoldToggle: false,
      };
    }

    if (expandedKeys.has(group.key)) {
      return {
        group,
        primaryBranches: defaultBranches,
        expandedBranches: overflowBranches,
        visibleBranches: [...defaultBranches, ...overflowBranches],
        foldedCount: 0,
        expanded: true,
        showFoldToggle: true,
      };
    }

    const promoted: ProjectOverviewBranch<T>[] = [];
    const remaining: ProjectOverviewBranch<T>[] = [];
    for (const branch of overflowBranches) {
      if (branchContainsKey(branch, selectedKey)) promoted.push(branch);
      else remaining.push(branch);
    }
    const primaryBranches = [...defaultBranches, ...promoted];
    return {
      group,
      primaryBranches,
      expandedBranches: [],
      visibleBranches: primaryBranches,
      foldedCount: remaining.length,
      expanded: false,
      showFoldToggle: remaining.length > 0,
    };
  });

  let other: VisibleOverviewOther<T>;
  const otherBranches = layout.otherBranches;
  const hasNamedNow = nowBranches.some((branch) => Boolean(fallbackRepoProjectName(branch.root, allowRepoFallback)));
  if (otherBranches.length === 0) {
    other = {
      primaryBranches: [],
      expandedBranches: [],
      visibleBranches: [],
      foldedCount: 0,
      expanded: false,
      showFoldToggle: false,
    };
  } else if (showAll) {
    const primaryBranches = [...otherBranches];
    other = {
      primaryBranches,
      expandedBranches: [],
      visibleBranches: primaryBranches,
      foldedCount: 0,
      expanded: true,
      showFoldToggle: false,
    };
  } else if (layout.groups.length === 0 && !hasNamedNow) {
    const primaryBranches = [...otherBranches];
    other = {
      primaryBranches,
      expandedBranches: [],
      visibleBranches: primaryBranches,
      foldedCount: 0,
      expanded: false,
      showFoldToggle: false,
    };
  } else if (expandedKeys.has(OTHER_GROUP_KEY)) {
    const expandedBranches = [...otherBranches];
    other = {
      primaryBranches: [],
      expandedBranches,
      visibleBranches: expandedBranches,
      foldedCount: 0,
      expanded: true,
      showFoldToggle: true,
    };
  } else {
    const promoted: ProjectOverviewBranch<T>[] = [];
    const remaining: ProjectOverviewBranch<T>[] = [];
    for (const branch of otherBranches) {
      if (branchContainsKey(branch, selectedKey)) promoted.push(branch);
      else remaining.push(branch);
    }
    other = {
      primaryBranches: promoted,
      expandedBranches: [],
      visibleBranches: promoted,
      foldedCount: remaining.length,
      expanded: false,
      showFoldToggle: remaining.length > 0,
    };
  }

  const visibleBranches: ProjectOverviewBranch<T>[] = [
    ...nowBranches,
    ...groups.flatMap((g) => g.visibleBranches),
    ...other.visibleBranches,
  ];

  return { nowBranches, groups, other, visibleBranches };
}

export interface ActiveTeamBriefItem {
  text: string;
  waiting: boolean;
}

export interface ActiveTeamWorkerBrief {
  text: string;
  items: ActiveTeamBriefItem[];
}

export interface LayoutDBrief {
  text: string;
  kind: CliBriefKind;
  /** Structured active worker segments when derived from live collaboration workers (Layout D "现在"). */
  items?: ActiveTeamBriefItem[];
}

const REVIEW_ROLE_RE = /review|审查|复审|评审|验收|复核/i;
const REVIEW_TITLE_PREFIX_RE = /^审查\s*·\s*/;
const TEAM_BRIEF_SEP = " · ";

function appendEllipsisToLast(out: ActiveTeamBriefItem[], used: number, maxUnits: number): void {
  const last = out[out.length - 1];
  if (!last || last.text.endsWith("…")) return;
  if (used < maxUnits) {
    last.text = `${last.text}…`;
  } else {
    const lastMaxUnits = maxUnits - (used - last.text.length);
    last.text = `${takeUtf16Prefix(last.text, Math.max(0, lastMaxUnits - 1))}…`;
  }
}

function clipTeamBriefItems(
  items: readonly ActiveTeamBriefItem[],
  maxChars: number = CLI_LIMITS.brief,
): ActiveTeamBriefItem[] {
  if (maxChars <= 0) return [];
  const out: ActiveTeamBriefItem[] = [];
  let used = 0;
  for (const item of items) {
    const sepLen = out.length > 0 ? TEAM_BRIEF_SEP.length : 0;
    const itemLen = item.text.length;
    const remaining = maxChars - used - sepLen;
    if (remaining <= 0) {
      appendEllipsisToLast(out, used, maxChars);
      break;
    }
    if (itemLen <= remaining) {
      out.push({ text: item.text, waiting: item.waiting });
      used += sepLen + itemLen;
    } else {
      if (remaining === 1) {
        appendEllipsisToLast(out, used, maxChars);
      } else {
        const prefix = takeUtf16Prefix(item.text, remaining - 1);
        if (!prefix && out.length > 0) {
          appendEllipsisToLast(out, used, maxChars);
        } else {
          out.push({ text: `${prefix}…`, waiting: item.waiting });
        }
      }
      break;
    }
  }
  return out;
}

/** Builds a concise overview brief from currently active (working/waiting) collaboration workers.
 * - Uses only already-loaded team workers (`isWorkerVisible` + `isWorkerWorking` / waiting).
 * - Orders waiting workers first, then non-review workers, then review workers; within each bucket, most recently started (`createdAt` desc) first.
 * - Omits review workers whose title starts with `审查 · ` when the reviewed task is already in the list.
 * - Reuses existing title cleaning, safety filtering, and `CLI_LIMITS.brief` length rules. */
export function resolveActiveTeamWorkerBrief(
  workers?: readonly CliTeamWorkerView[],
  options?: {
    sessionsByKey?: ReadonlyMap<CliSessionKey, Pick<CliSessionView, "online" | "state">>;
    pending?: ReadonlyMap<string, number>;
    maxChars?: number;
  },
): ActiveTeamWorkerBrief | undefined {
  if (!workers?.length) return undefined;
  const sessionsByKey = options?.sessionsByKey;
  const pending = options?.pending;

  interface Candidate {
    id: string;
    text: string;
    norm: string;
    waiting: boolean;
    isReview: boolean;
    reviewTargetNorm?: string;
    createdAt: number;
    updatedAt: number;
  }

  const candidates: Candidate[] = [];
  for (const worker of workers) {
    if (!isWorkerVisible(worker)) continue;
    const session = worker.sessionKey ? sessionsByKey?.get(worker.sessionKey) : undefined;
    const hasPending = worker.sessionKey ? (pending?.get(worker.sessionKey) ?? 0) > 0 : false;
    const waiting = hasPending || worker.status === "waiting" || Boolean(session?.online && session.state === "waiting");
    const working = !waiting && (isWorkerWorking(worker.status) || Boolean(session?.online && session.state === "running"));
    if (!waiting && !working) continue;

    const rawTitle = worker.title?.trim() ?? "";
    if (!rawTitle) continue;

    const hasReviewPrefix = REVIEW_TITLE_PREFIX_RE.test(rawTitle);
    let displayTitle: string | undefined;
    let reviewTargetNorm: string | undefined;
    if (hasReviewPrefix) {
      const rawTarget = rawTitle.replace(REVIEW_TITLE_PREFIX_RE, "").trim();
      const cleanedTarget = rawTarget ? cleanSessionTitle(rawTarget) : "";
      const safeTarget = cleanedTarget ? safeSidebarSummary(cleanedTarget) : undefined;
      if (!safeTarget) continue;
      displayTitle = safeSidebarSummary(`审查 · ${safeTarget}`);
      reviewTargetNorm = normalizeForCompare(safeTarget);
    } else {
      const cleaned = cleanSessionTitle(rawTitle);
      displayTitle = cleaned ? safeSidebarSummary(cleaned) : undefined;
    }
    if (!displayTitle) continue;

    const norm = normalizeForCompare(displayTitle);
    if (!norm) continue;
    const isReview = hasReviewPrefix || Boolean(worker.role && REVIEW_ROLE_RE.test(worker.role));
    candidates.push({
      id: worker.id,
      text: displayTitle,
      norm,
      waiting,
      isReview,
      reviewTargetNorm: reviewTargetNorm || undefined,
      createdAt: worker.createdAt,
      updatedAt: worker.updatedAt,
    });
  }

  if (!candidates.length) return undefined;

  const existingTaskNorms = new Set<string>();
  for (const candidate of candidates) {
    if (!candidate.reviewTargetNorm) {
      existingTaskNorms.add(candidate.norm);
    }
  }
  const waitingFromDedupedReview = new Set<string>();
  const dedupedCandidates: Candidate[] = [];
  for (const candidate of candidates) {
    if (candidate.reviewTargetNorm && existingTaskNorms.has(candidate.reviewTargetNorm)) {
      if (candidate.waiting) waitingFromDedupedReview.add(candidate.reviewTargetNorm);
      continue;
    }
    dedupedCandidates.push(candidate);
  }
  for (const candidate of dedupedCandidates) {
    if (!candidate.reviewTargetNorm && waitingFromDedupedReview.has(candidate.norm)) {
      candidate.waiting = true;
    }
  }

  dedupedCandidates.sort(
    (a, b) =>
      Number(b.waiting) - Number(a.waiting) ||
      Number(a.isReview) - Number(b.isReview) ||
      b.createdAt - a.createdAt ||
      b.updatedAt - a.updatedAt ||
      compareUtf16(a.id, b.id),
  );

  const seen = new Set<string>();
  const rawItems: ActiveTeamBriefItem[] = [];
  for (const candidate of dedupedCandidates) {
    if (seen.has(candidate.norm)) continue;
    seen.add(candidate.norm);
    rawItems.push({ text: candidate.text, waiting: candidate.waiting });
  }

  const items = clipTeamBriefItems(rawItems, options?.maxChars ?? CLI_LIMITS.brief);
  if (!items.length) return undefined;
  return {
    text: items.map((item) => item.text).join(TEAM_BRIEF_SEP),
    items,
  };
}

/** Resolves semantic brief text + kind for Layout D without guessing from text prefixes when `briefKind` is provided.
 * When `teamWorkers` is supplied (Layout D "现在" rows), active collaboration worker task titles take priority. */
export function resolveLayoutDBrief(input: {
  session: Pick<CliSessionView, "brief" | "briefKind" | "lastSummary">;
  title: string;
  progressText?: string;
  attentionError?: string;
  attentionPhase?: CliAttentionView["phase"];
  teamWorkers?: readonly CliTeamWorkerView[];
  sessionsByKey?: ReadonlyMap<CliSessionKey, Pick<CliSessionView, "online" | "state">>;
  pending?: ReadonlyMap<string, number>;
}): LayoutDBrief | undefined {
  const { session, title, progressText, attentionError, attentionPhase, teamWorkers, sessionsByKey, pending } = input;
  if (teamWorkers?.length) {
    const activeTeamBrief = resolveActiveTeamWorkerBrief(teamWorkers, { sessionsByKey, pending });
    if (activeTeamBrief) {
      return { text: activeTeamBrief.text, kind: "done", items: activeTeamBrief.items };
    }
  }
  const rawBrief = safeSidebarSummary(session.brief);
  if (rawBrief) {
    const deduped = dedupAgainstTitle(rawBrief, title);
    if (deduped) {
      if (progressText) {
        const nb = normalizeForCompare(deduped);
        const np = normalizeForCompare(progressText);
        if (nb === np || np.includes(nb) || nb.includes(np)) return undefined;
      }
      const kind: CliBriefKind = session.briefKind
        ?? (attentionPhase === "error" ? "error" : "done");
      return { text: deduped, kind };
    }
  }
  if (attentionPhase === "error") {
    const friendly = attentionError ? modelFailureReason(attentionError) : null;
    const text = friendly ?? safeSidebarSummary(attentionError) ?? "出错了";
    return { text, kind: "error" };
  }
  const fallback = dedupAgainstTitle(safeSidebarSummary(session.lastSummary), title);
  if (!fallback) return undefined;
  if (progressText) {
    const nb = normalizeForCompare(fallback);
    const np = normalizeForCompare(progressText);
    if (nb === np || np.includes(nb) || nb.includes(np)) return undefined;
  }
  return { text: fallback, kind: "done" };
}

export interface HoverCardSubtask {
  key: string;
  title: string;
  statusLabel: string;
  tone: "running" | "waiting" | "reported" | "failed" | "muted";
}

export interface HoverCardModel {
  title: string;
  engine: CliEngine;
  project?: string;
  timeText?: string;
  doing?: string;
  doingBrief?: string;
  doingBriefItems?: ActiveTeamBriefItem[];
  remaining?: string;
  subtasks: HoverCardSubtask[];
  moreSubtasks: number;
}

const HOVER_SUBTASK_LIMIT = 5;

function workerTone(status: CliTeamWorkerView["status"]): HoverCardSubtask["tone"] {
  if (status === "running" || status === "starting") return "running";
  if (status === "waiting") return "waiting";
  if (status === "reported") return "reported";
  if (status === "failed") return "failed";
  return "muted";
}

function workerPriority(status: CliTeamWorkerView["status"]): number {
  if (status === "waiting") return 4;
  if (status === "running" || status === "starting") return 3;
  if (status === "failed") return 2;
  if (status === "reported") return 1;
  return 0;
}

/** Builds a compact, zero-fetch desktop hover overview card from already-loaded sidebar list data. */
export function buildHoverCardModel(input: {
  session: Pick<CliSessionView, "engine" | "brief" | "briefKind" | "lastSummary" | "waitingFor" | "state" | "projectName">;
  title: string;
  place?: MainRowPlace;
  timeText?: string;
  progress?: MainRowProgress;
  waitingLine?: string;
  attention?: CliAttentionView;
  teamWorkers?: readonly CliTeamWorkerView[];
  childSessions?: readonly { key: string; title: string; state: CliSessionView["state"] }[];
  /** When true (Layout D "现在" rows), mirrors active collaboration worker titles from `resolveActiveTeamWorkerBrief`. */
  useActiveWorkerBrief?: boolean;
  sessionsByKey?: ReadonlyMap<CliSessionKey, Pick<CliSessionView, "online" | "state">>;
  pending?: ReadonlyMap<string, number>;
}): HoverCardModel {
  const {
    session,
    title,
    place,
    timeText,
    progress,
    waitingLine,
    attention,
    teamWorkers,
    childSessions,
    useActiveWorkerBrief,
    sessionsByKey,
    pending,
  } = input;
  const rawBrief = safeSidebarSummary(session.brief);
  const briefIsOpen = Boolean(
    rawBrief && (session.briefKind ? session.briefKind === "open" : /^还差[：:]/.test(rawBrief)),
  );
  const activeWorkerBrief = useActiveWorkerBrief && teamWorkers?.length
    ? resolveActiveTeamWorkerBrief(teamWorkers, { sessionsByKey, pending })
    : undefined;

  // 1. "正在做什么"
  let doing: string | undefined;
  if (progress?.statusLabel && progress.text) {
    const sep = progress.separator === "colon" ? "：" : " · ";
    doing = `${progress.statusLabel}${sep}${progress.text}`;
  } else if (progress?.statusLabel) {
    doing = progress.statusLabel;
  } else if (progress?.text) {
    doing = progress.text;
  } else {
    doing = dedupAgainstTitle(safeSidebarSummary(session.lastSummary), title);
  }

  // 2. "还差什么"
  let remaining: string | undefined;
  if (!activeWorkerBrief && briefIsOpen && rawBrief) {
    remaining = rawBrief.replace(/^还差[：:]\s*/, "").trim() || undefined;
  } else if (waitingLine && safeSidebarSummary(waitingLine)) {
    const candidate = safeSidebarSummary(waitingLine);
    if (candidate && (!doing || normalizeForCompare(candidate) !== normalizeForCompare(doing))) {
      remaining = candidate;
    }
  } else if (attention?.phase === "decide" && attention.dispatch?.question) {
    const candidate = safeSidebarSummary(attention.dispatch.question);
    if (candidate && (!doing || normalizeForCompare(candidate) !== normalizeForCompare(doing))) {
      remaining = candidate;
    }
  } else if (!activeWorkerBrief && rawBrief && (!doing || normalizeForCompare(rawBrief) !== normalizeForCompare(doing))) {
    remaining = rawBrief;
  }

  // 3. Top 5 subtasks & statuses (team workers first, then direct child sessions)
  const seenKeys = new Set<string>();
  const allSubtasks: HoverCardSubtask[] = [];
  if (teamWorkers?.length) {
    const sorted = [...teamWorkers].sort(
      (a, b) => workerPriority(b.status) - workerPriority(a.status) || b.updatedAt - a.updatedAt,
    );
    for (const w of sorted) {
      const k = w.sessionKey || w.id;
      if (seenKeys.has(k)) continue;
      seenKeys.add(k);
      allSubtasks.push({
        key: k,
        title: w.title || w.name || "子任务",
        statusLabel: TEAM_WORKER_STATUS_LABEL[w.status] ?? w.status,
        tone: workerTone(w.status),
      });
    }
  }
  if (childSessions?.length) {
    for (const child of childSessions) {
      if (seenKeys.has(child.key)) continue;
      seenKeys.add(child.key);
      const tone: HoverCardSubtask["tone"] =
        child.state === "running"
          ? "running"
          : child.state === "waiting"
            ? "waiting"
            : "muted";
      const statusLabel =
        child.state === "running"
          ? "运行中"
          : child.state === "waiting"
            ? "等你处理"
            : "空闲";
      allSubtasks.push({
        key: child.key,
        title: child.title || "子会话",
        statusLabel,
        tone,
      });
    }
  }

  const subtasks = allSubtasks.slice(0, HOVER_SUBTASK_LIMIT);
  const moreSubtasks = Math.max(0, allSubtasks.length - subtasks.length);

  return {
    title,
    engine: session.engine,
    ...(place?.full ? { project: place.full } : {}),
    ...(timeText ? { timeText } : {}),
    ...(doing ? { doing } : {}),
    ...(activeWorkerBrief ? { doingBrief: activeWorkerBrief.text, doingBriefItems: activeWorkerBrief.items } : {}),
    ...(remaining ? { remaining } : {}),
    subtasks,
    moreSubtasks,
  };
}
