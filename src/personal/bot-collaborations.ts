// Collaborations Bots started: polled while any is open and shared by the chat rows, the side panel, the bar above
// the composer and the contact list.
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import type { BotCollaboration, BotCollaborationList, BotCollaborationMember } from "../../shared/bot-collaboration";
import { stripLeadingMemoryContext, unwrapPastedContent, type CliAnswerDecision, type CliItem, type CliRequestView } from "../../shared/cli-agents";
import type { CliTeamPhase } from "../../shared/cli-team";
import { isTeamPromptText } from "../../shared/cli-turn-text";
import { api } from "./api";
import { answerRequest } from "./cli-agents/api";
import { ENGINE_LABEL } from "./cli-agents/session-model";
import { parseTeamCard } from "./cli-agents/team";
import { permissionRequestResult } from "./cli-agents/waiting-queue";
import { isGateReviewer, reviewState } from "./review-phase";

/** The names people use in a sentence. */
export const MEMBER_LABEL = { ...ENGINE_LABEL, agy: "AGY" };
export const collaborationOpen = (item: BotCollaboration) => item.endedAt === null;

export interface CollaborationStore {
  byId: ReadonlyMap<string, BotCollaboration>;
  /** Dispatches whose first message is on screen: their later markers fold into that card. */
  placed: ReadonlySet<string>;
  open(id: string, member: string): void;
  answer(request: CliRequestView, decision: CliAnswerDecision, answers?: Record<string, string>): Promise<void>;
  stop(id: string): Promise<void>;
  /** Answer the Bot's own question in the chat. */
  reply?(item: BotCollaboration): void;
  openSession?(key: string): void;
  /** Opens the shared mobile action sheet for a permission request (falls back to session if unavailable). */
  openRequest?(request: CliRequestView, opener?: HTMLElement | null): void;
}
export const CollaborationContext = createContext<CollaborationStore | null>(null);
export const useCollaborations = () => useContext(CollaborationContext);

const EMPTY: BotCollaboration[] = [];
/** Finished work seen earlier stays, so returning to a chat shows its cards at once. */
function merge(current: BotCollaboration[], next: BotCollaboration[]): BotCollaboration[] {
  const ids = new Set(next.map((item) => item.id));
  return [...next, ...current.filter((item) => !collaborationOpen(item) && !ids.has(item.id))];
}

/** Every Bot's open work plus the finished work of the chat on screen, a Bot's or a group's. `revision` changes when a chat does, which is when a dispatch starts or ends. */
export function useBotCollaborations(enabled: boolean, scope: { botId?: string; groupId?: string }, revision: unknown) {
  const query = scope.groupId ? `?groupId=${encodeURIComponent(scope.groupId)}` : scope.botId ? `?botId=${encodeURIComponent(scope.botId)}` : "";
  const [list, setList] = useState(EMPTY);
  const signature = useRef("[]");
  const [nonce, setNonce] = useState(0);
  const active = list.some(collaborationOpen);
  const reload = useCallback(() => setNonce((n) => n + 1), []);
  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    let timer: number | undefined;
    const load = async () => {
      window.clearTimeout(timer);
      try {
        const next = await api<BotCollaborationList>(`bots/collaborations${query}`, undefined, controller.signal);
        if (controller.signal.aborted || !Array.isArray(next.collaborations)) return;
        const text = JSON.stringify(next.collaborations);
        if (text !== signature.current) {
          signature.current = text;
          setList((current) => merge(current, next.collaborations));
        }
      } catch { /* An older Core has no such route: the chat keeps its plain markers. */ }
      if (!controller.signal.aborted && active && !document.hidden) timer = window.setTimeout(() => void load(), 2500);
    };
    const visible = () => { if (!document.hidden) void load(); };
    document.addEventListener("visibilitychange", visible, { signal: controller.signal });
    void load();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [enabled, query, revision, active, nonce]);
  const byId = useMemo(() => new Map(list.map((item) => [item.id, item])), [list]);
  return { list, byId, reload };
}

export async function answerCollaboration(request: CliRequestView, decision: CliAnswerDecision, answers?: Record<string, string>) {
  if (request.kind === "permission" && decision === "allow" && permissionRequestResult(request) !== "full") {
    throw new Error("未收到完整操作内容，请打开会话确认");
  }
  await answerRequest(request.id, decision, answers);
}
export const stopCollaboration = (id: string) => api<{ stopped: boolean }>("bots/collaborations/stop", { id });

export interface RequestChoice { label: string; hint?: string; decision: CliAnswerDecision; answers?: Record<string, string>; primary?: boolean }
/** The choices a request offers in place, or undefined when it needs its own session (free text, several questions, secrets). */
export function requestChoices(request: CliRequestView): RequestChoice[] | undefined {
  if (request.kind === "secret-fill" || request.kind === "secret-reveal") return;
  if (request.kind === "question") {
    const [question] = request.questions ?? [];
    if (request.questions?.length !== 1 || question.multiSelect || !question.options.length || question.options.length > 4) return;
    // The CLIs list "No, exit" first in some dialogs. The filled button must never be the one that backs out.
    const first = question.options.findIndex((option) => !REFUSES.test(option.label));
    return question.options.map((option, index) => ({
      label: isTrust(request) ? REFUSES.test(option.label) ? "不信任" : "信任" : option.label,
      hint: option.description, decision: "allow", answers: { [question.question]: option.label }, primary: index === first,
    }));
  }
  if (permissionRequestResult(request) !== "full") {
    return [{ label: "拒绝", decision: "deny" }];
  }
  return [{ label: "允许", decision: "allow", primary: true }, { label: "拒绝", decision: "deny" }];
}
const REFUSES = /^(?:no\b|cancel|exit|back\b|quit|don.t|不|否|取消|退出|返回)/i;
/** A CLI asking whether it may work in a folder: always two answers, in English, with the path in the text. */
const isTrust = (request: CliRequestView) => {
  const [question] = request.questions ?? [];
  return question?.header === "目录信任" && question.options.length === 2 && question.options.filter((option) => REFUSES.test(option.label)).length === 1;
};
const lines = (request: CliRequestView) => (request.questions?.[0]?.question ?? "").split("\n").map((text) => text.trim()).filter(Boolean);
export const requestTitle = (request: CliRequestView) => isTrust(request) ? "信任这个文件夹吗？" : lines(request)[0] || request.summary || request.tool;
/** What the user should see before answering: the command, the folder, or the rest of a long question. */
export function requestDetail(request: CliRequestView): string | undefined {
  if (request.kind === "permission") return request.detail;
  if (isTrust(request)) return lines(request).find((text) => /^(?:[\\/~]|[A-Za-z]:[\\/])/.test(text));
  return lines(request).slice(1).join("\n").slice(0, 600) || undefined;
}

export type CollaborationTone = "run" | "wait" | "done" | "fail" | "idle";
export interface CollaborationState { label: string; tone: CollaborationTone }

export function memberState(member: BotCollaborationMember, waiting: boolean, alone = false): CollaborationState {
  if (waiting || member.status === "waiting") return { label: "等你决定", tone: "wait" };
  const review = member.status === "failed" || member.status === "stopped" ? undefined : reviewState(member);
  if (review) return review;
  if (member.status === "starting") return { label: "准备中", tone: "idle" };
  if (member.status === "running") return { label: member.round > 1 ? `第 ${member.round} 轮` : member.lead && !alone ? "带队中" : "进行中", tone: "run" };
  if (member.status === "failed") return { label: "失败", tone: "fail" };
  if (member.status === "stopped") return { label: "已停止", tone: "idle" };
  // Amber means the user must act. A reviewer's findings go back to the worker by themselves.
  if (member.findings) return { label: `${member.findings} 个问题`, tone: "run" };
  return { label: "已完成", tone: "done" };
}

const PHASE_LABEL: Partial<Record<CliTeamPhase, string>> = { reviewing: "审查中", fixing: "修改中", needs_decision: "裁决中" };

export function collaborationState(item: BotCollaboration): CollaborationState {
  if (item.requests.length || item.status === "needs_user") return { label: "等你决定", tone: "wait" };
  if (item.status === "accepted") return { label: "已完成", tone: "done" };
  if (item.status === "cancelled") return { label: "已停止", tone: "idle" };
  if (item.status === "reviewing") return { label: "验收中", tone: "run" };
  // With one piece under review the card can say exactly where it is. Several at once are just a collaboration.
  const gates = item.members.filter((member) => member.phase && !isGateReviewer(member));
  const label = gates.length === 1 ? PHASE_LABEL[gates[0].phase!] : undefined;
  if (label) return { label, tone: "run" };
  return { label: item.members.length > 1 ? "协作中" : "进行中", tone: "run" };
}

/** Who is moving the work right now, for one line outside the card: the last worker still running, else the lead. */
export function currentStep(item: BotCollaboration): string {
  const [request] = item.requests;
  if (request) return requestTitle(request);
  if (item.status === "needs_user" && item.question) return item.question;
  const gated = item.members.filter((member) => member.phase && isGateReviewer(member));
  if (gated.length === 1) {
    const [reviewer] = gated, issues = reviewer.reviewIssues?.length ?? 0;
    if (reviewer.phase === "reviewing") return `${MEMBER_LABEL[reviewer.engine]} 第 ${reviewer.reviewRound ?? 1} 轮审查`;
    if (reviewer.phase === "needs_decision") return `${MEMBER_LABEL[item.members[0].engine]} ${issues ? "裁决剩下的问题" : "决定怎么审"}`;
    const writer = item.members.find((member) => member.phase === "fixing" && !isGateReviewer(member));
    if (writer) return `${MEMBER_LABEL[writer.engine]} ${issues ? `修改 ${issues} 个问题` : "按审查意见修改"}`;
  }
  const running = item.members.filter((member) => member.status === "running");
  const member = running.filter((entry) => !entry.lead).at(-1) ?? running[0];
  return member ? `${MEMBER_LABEL[member.engine]} ${member.activity}` : collaborationState(item).label;
}

/** How many times the work was reviewed, for the line that sums it up. */
export const reviewRounds = (item: BotCollaboration) =>
  Math.max(0, ...item.members.map((member) => member.phase ? member.reviewRound ?? 0 : member.findings !== undefined ? member.round : 0));

/** Open ones, whoever waits for the user first, then the newest. */
export function openCollaborations(list: readonly BotCollaboration[], botId?: string): BotCollaboration[] {
  const waits = (item: BotCollaboration) => Number(collaborationState(item).tone === "wait");
  return list.filter((item) => collaborationOpen(item) && (!botId || (item.botId === botId && !item.group)))
    .sort((a, b) => waits(b) - waits(a) || b.createdAt - a.createdAt);
}

/** One line per Bot or group for the contact list, so whoever waits for the user is found without opening each chat. */
export function contactLines(list: readonly BotCollaboration[]) {
  const lines = new Map<string, { text: string; wait: boolean }>();
  for (const item of openCollaborations(list)) {
    const owner = item.group ? `group:${item.group.id}` : item.botId;
    if (!lines.has(owner)) lines.set(owner, { text: currentStep(item), wait: collaborationState(item).tone === "wait" });
  }
  return lines;
}

export function elapsed(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000)), minutes = Math.floor(seconds / 60);
  if (minutes >= 60) return `${Math.floor(minutes / 60)} 小时 ${minutes % 60} 分`;
  return `${minutes}:${String(seconds % 60).padStart(2, "0")}`;
}

// ---------------------------------------------------------------------------
// The side panel's reading of a session: what people said and what was done, without the text Core added.

export type PanelEntry =
  | { kind: "said"; id: string; text: string }
  | { kind: "reply"; id: string; text: string }
  | { kind: "event"; id: string; title: string; text: string }
  | { kind: "steps"; id: string; steps: Array<{ id: string; name: string; input: string; failed: boolean; running: boolean }> };

const BOT_HEADER = /^\s*\[来自 Bot「[^」\r\n]+」，不是用户本人\](?:\r?\n)*/;
const TEAM_BRIEF = /\n+你负责带队和把关。[\s\S]*$/;
const EVENT_LABEL: Record<string, string> = { task: "收到任务", report: "收到汇报", review: "收到审查", followup: "收到修改要求", question: "收到提问", answer: "收到答复", nudge: "提醒", escalation: "出现异常", done: "交付" };
const line = (text: string, max = 160) => text.replace(/\s+/g, " ").trim().slice(0, max);

export function panelEntries(items: readonly CliItem[]): PanelEntry[] {
  const out: PanelEntry[] = [];
  for (const item of items) {
    if (item.kind === "tool") {
      const step = { id: item.id, name: item.name, input: line(item.input), failed: item.status === "error", running: item.status === "running" };
      const last = out.at(-1);
      if (last?.kind === "steps") last.steps.push(step);
      else out.push({ kind: "steps", id: item.id, steps: [step] });
    } else if (item.kind === "user") {
      const card = parseTeamCard(item.text);
      if (card) { out.push({ kind: "event", id: item.id, title: [EVENT_LABEL[card.kind], card.workerName ?? card.assignee].filter(Boolean).join(" · "), text: line(card.brief ?? card.goal ?? card.body ?? card.subtitle ?? "", 400) }); continue; }
      if (isTeamPromptText(item.text)) continue;
      const text = stripLeadingMemoryContext(unwrapPastedContent(item.text)).replace(BOT_HEADER, "").replace(TEAM_BRIEF, "").trim();
      if (text) out.push({ kind: "said", id: item.id, text });
    } else if (item.kind === "assistant" && item.text.trim()) out.push({ kind: "reply", id: item.id, text: item.text });
    else if (item.kind === "notice" && item.level !== "info") out.push({ kind: "event", id: item.id, title: line(item.text, 200), text: "" });
  }
  return out;
}
