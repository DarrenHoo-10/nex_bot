import { askDecision } from "./decisions.ts";
export async function judgeGroup(store, input, signal) {
    const { members, rules, groupName, recent, quote, message } = input;
    if (!members.length)
        return { route: "quiet" };
    const result = await askDecision(store, "groupRouting", {
        state: {
            groupName,
            routingRules: rules.instructions,
            ...(members.length === 1 ? { member: members[0] } : {}),
            recent, quote, message,
        },
        questions: {
            addressed: {
                type: "yesno",
                instructions: "按本群分工，当前用户消息是否需要群内某位助手回复？",
                criteria: { yes: "在提问、交办工作或跟进需要答复的问题。", no: "仅分享资料、致谢、闲谈或没有可承接的事项。" },
            },
            ...(members.length > 1 ? { recipient: {
                    type: "choice",
                    instructions: "哪位成员的职责与当前请求最匹配？参考群规则、引用和近期发言。",
                    options: Object.fromEntries(members.map(m => [m.id, { name: m.name, duties: m.duties }])),
                } } : {}),
        },
    }, { signal });
    if (!result.ok)
        throw new Error(`Jev: ${result.reason}`);
    const { addressed, recipient } = result.answers;
    if (addressed.p < 0.5 && addressed.p <= 1 - rules.minimum)
        return { route: "quiet" };
    if (addressed.p < rules.minimum || (recipient &&
        (recipient.margin === 0 || recipient.pTop < rules.minimum || recipient.margin < rules.margin)))
        return { route: "choose" };
    return { route: "selected", botId: recipient?.choice ?? members[0].id };
}
