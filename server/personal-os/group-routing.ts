import { jevApiKey, requestJev } from "./feishu/jev.ts";
import type { GroupRules } from "../../shared/personal-groups.ts";

export interface RoutingSnapshot {
  version: number;
  defaultsVersion: number;
  rules: GroupRules;
  members: { id: string; name: string; duties: string }[];
  groupName: string;
  recent: { author: string; content: string }[];
  quote: { author: string; content: string } | null;
  message: string;
}

export type GroupVerdict = { route: "selected"; botId: string } | { route: "quiet" | "choose" };
export type GroupJudge = (input: RoutingSnapshot, signal: AbortSignal) => Promise<GroupVerdict>;

function object(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("Jev 返回无效");
  return value as Record<string, unknown>;
}

function probability(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0 || value > 1) throw new Error("Jev 概率无效");
  return value;
}

export const judgeGroup: GroupJudge = async (input, signal) => {
  const key = jevApiKey();
  if (!key) throw new Error("Jev 未配置");
  const { members, rules, groupName, recent, quote, message } = input;
  if (!members.length) return { route: "quiet" };
  const options = Object.fromEntries(members.map((m) => [m.id, { name: m.name, duties: m.duties }]));
  const questions: Record<string, unknown> = {
    addressed: {
      type: "noul",
      instructions: "按本群分工，当前用户消息是否需要群内某位助手回复？",
      criteria: {
        true: "在提问、交办工作或跟进需要答复的问题。",
        false: "仅分享资料、致谢、闲谈或没有可承接的事项。",
      },
    },
  };
  if (members.length > 1)
    questions.recipient = {
      type: "choice",
      instructions: "哪位成员的职责与当前请求最匹配？参考群规则、引用和近期发言。",
      criteria: options,
    };
  const response = await requestJev(
    {
      state: {
        groupName,
        routingRules: rules.instructions,
        ...(members.length === 1 ? { member: members[0] } : {}),
        recent,
        quote,
        message,
      },
      questions,
    },
    key,
    signal,
  );
  return readGroupVerdict(response, members, rules);
};

export function readGroupVerdict(
  response: unknown,
  members: RoutingSnapshot["members"],
  rules: GroupRules,
): GroupVerdict {
  if (!members.length) return { route: "quiet" };
  const answers = object(object(response).answers);
  const addressed = object(answers.addressed);
  if (addressed.type !== "noul") throw new Error("Jev 应答类型无效");
  const needsReply = probability(addressed.noul);
  let recipient = members[0].id;
  let ambiguous = false;
  if (members.length > 1) {
    const selection = object(answers.recipient);
    const probabilities = object(selection.probabilities);
    if (
      selection.type !== "choice" ||
      typeof selection.choice !== "string" ||
      !members.some((m) => m.id === selection.choice) ||
      Object.keys(probabilities).length !== members.length
    )
      throw new Error("Jev 候选无效");
    recipient = selection.choice;
    const score = probability(probabilities[recipient]);
    const alternatives = members.filter((m) => m.id !== recipient).map((m) => probability(probabilities[m.id]));
    const runnerUp = Math.max(...alternatives);
    if (runnerUp > score || Math.abs(alternatives.reduce((sum, p) => sum + p, score) - 1) > 0.01)
      throw new Error("Jev 候选概率分布无效");
    ambiguous = score === runnerUp || score < rules.minimum || score - runnerUp < rules.margin;
  }
  if (needsReply < 0.5 && needsReply <= 1 - rules.minimum) return { route: "quiet" };
  if (needsReply < rules.minimum || ambiguous) return { route: "choose" };
  return { route: "selected", botId: recipient };
}
