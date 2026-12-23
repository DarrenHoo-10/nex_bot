// Collaborations a Bot started, polled while any is open and shared with the chat rows and the side panel.
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import type { BotCollaboration, BotCollaborationList, BotCollaborationMember } from "../../shared/bot-collaboration";
import type { CliAnswerDecision, CliRequestView } from "../../shared/cli-agents";
import { api } from "./api";
import { answerRequest } from "./cli-agents/api";
import { ENGINE_LABEL } from "./cli-agents/session-model";

/** The names people use in a sentence. */
export const MEMBER_LABEL = { ...ENGINE_LABEL, agy: "AGY" };

export const collaborationOpen = (item: BotCollaboration) => item.endedAt === null;

export interface CollaborationStore {
  byId: ReadonlyMap<string, BotCollaboration>;
  /** Dispatches whose first message is on screen: their later markers fold into that card. */
  placed: ReadonlySet<string>;
  open(id: string, member: string): void;
  answer(request: CliRequestView, decision: CliAnswerDecision, answers?: Record<string, string>): Promise<void>;
  openSession?(key: string): void;
}
export const CollaborationContext = createContext<CollaborationStore | null>(null);
export const useCollaborations = () => useContext(CollaborationContext);

/** `revision` changes when the chat does, which is when a dispatch starts or ends. */
export function useBotCollaborations(botId: string, enabled: boolean, revision: unknown) {
  const [state, setState] = useState<{ botId: string; list: BotCollaboration[] }>({ botId, list: [] });
  const signature = useRef("");
  const list = state.botId === botId ? state.list : [];
  const active = list.some(collaborationOpen);
  const [nonce, setNonce] = useState(0);
  const reload = useCallback(() => setNonce((n) => n + 1), []);
  useEffect(() => {
    if (!enabled || !botId) return;
    const controller = new AbortController();
    let timer: number | undefined;
    const load = async () => {
      try {
        const next = await api<BotCollaborationList>(`bots/collaborations?botId=${encodeURIComponent(botId)}`, undefined, controller.signal);
        if (controller.signal.aborted || !Array.isArray(next.collaborations)) return;
        const text = botId + JSON.stringify(next.collaborations);
        if (text !== signature.current) {
          signature.current = text;
          setState({ botId, list: next.collaborations });
        }
      } catch { /* An older Core has no such route: the chat keeps its plain markers. */ }
      if (!controller.signal.aborted && active) timer = window.setTimeout(() => { if (document.hidden) wait(); else void load(); }, 2500);
    };
    const wait = () => document.addEventListener("visibilitychange", () => void load(), { once: true, signal: controller.signal });
    void load();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [botId, enabled, revision, active, nonce]);
  const byId = useMemo(() => new Map(list.map((item) => [item.id, item])), [list]);
  return { byId, reload };
}

export async function answerCollaboration(request: CliRequestView, decision: CliAnswerDecision, answers?: Record<string, string>) {
  await answerRequest(request.id, decision, answers);
}

/** The choices a request offers in place, or undefined when it needs its own session (free text, several questions, secrets). */
export function requestChoices(request: CliRequestView): Array<{ label: string; decision: CliAnswerDecision; answers?: Record<string, string>; primary?: boolean }> | undefined {
  if (request.kind === "secret-fill" || request.kind === "secret-reveal") return;
  if (request.kind === "question") {
    const [question] = request.questions ?? [];
    if (request.questions?.length !== 1 || question.multiSelect || !question.options.length || question.options.length > 4) return;
    return question.options.map((option, index) => ({ label: option.label, decision: "allow", answers: { [question.question]: option.label }, primary: index === 0 }));
  }
  return [{ label: "允许", decision: "allow", primary: true }, { label: "拒绝", decision: "deny" }];
}
export const requestTitle = (request: CliRequestView) => request.questions?.[0]?.question || request.summary || request.tool;

export function memberState(member: BotCollaborationMember, waiting: boolean): { label: string; tone: "run" | "wait" | "done" | "fail" | "idle" } {
  if (waiting || member.status === "waiting") return { label: "等你决定", tone: "wait" };
  if (member.status === "starting") return { label: "准备中", tone: "idle" };
  if (member.status === "running") return { label: member.round > 1 ? `第 ${member.round} 轮` : member.lead ? "带队中" : "进行中", tone: "run" };
  if (member.status === "failed") return { label: "失败", tone: "fail" };
  if (member.status === "stopped") return { label: "已停止", tone: "idle" };
  if (member.findings) return { label: `${member.findings} 个问题`, tone: "wait" };
  return { label: "已完成", tone: "done" };
}

export function collaborationState(item: BotCollaboration): { label: string; tone: "run" | "wait" | "done" | "idle" } {
  if (item.requests.length || item.status === "needs_user") return { label: "等你决定", tone: "wait" };
  if (item.status === "accepted") return { label: "已完成", tone: "done" };
  if (item.status === "cancelled") return { label: "已取消", tone: "idle" };
  return { label: item.status === "reviewing" ? "验收中" : "协作中", tone: "run" };
}

export function elapsed(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000)), minutes = Math.floor(seconds / 60);
  if (minutes >= 60) return `${Math.floor(minutes / 60)} 小时 ${minutes % 60} 分`;
  return `${minutes}:${String(seconds % 60).padStart(2, "0")}`;
}
