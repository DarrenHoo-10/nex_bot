import { describe, expect, it } from "vitest";
import { dispatchPromptHash } from "./bot-links.ts";
import { botSenderHeader, prependBotSenderHeader, prependSupervisorSenderHeader, prependTeamSenderHeader, SUPERVISOR_SENDER_HEADER, TEAM_SENDER_HEADER, } from "./sender-label.ts";
describe("automated sender headers", () => {
    it("prepends Bot sender header as the first line without duplicating existing headers", () => {
        const labeled = prependBotSenderHeader("研发助手", "请修一下测试");
        expect(labeled).toBe("[来自 Bot「研发助手」，不是用户本人]\n请修一下测试");
        expect(prependBotSenderHeader("研发助手", labeled)).toBe(labeled);
        expect(prependBotSenderHeader("另一个Bot", labeled)).toBe(labeled);
        expect(botSenderHeader("  \n  ")).toBe("[来自 Bot「Bot」，不是用户本人]");
    });
    it("keeps dispatchPromptHash stable with or without leading Bot sender header and memory context", () => {
        const raw = "请完成接口重构并跑测试";
        const withBot = prependBotSenderHeader("主理人", raw);
        const withMemoryAndBot = `<nexbot-memory-context>\n记住要跑单测\n</nexbot-memory-context>\n\n${withBot}`;
        expect(dispatchPromptHash(withBot)).toBe(dispatchPromptHash(raw));
        expect(dispatchPromptHash(withMemoryAndBot)).toBe(dispatchPromptHash(raw));
    });
    it("prepends Team sender header only when an equivalent Team header is absent", () => {
        expect(prependTeamSenderHeader("协作规则：\n- 只做这个任务")).toBe(`${TEAM_SENDER_HEADER}\n协作规则：\n- 只做这个任务`);
        expect(prependTeamSenderHeader(`${TEAM_SENDER_HEADER}\n正文`)).toBe(`${TEAM_SENDER_HEADER}\n正文`);
        const mail = "[NexAgent team] From lead · message · 跟进\n\n请修复第 2 条";
        expect(prependTeamSenderHeader(mail)).toBe(mail);
        const pointer = "[NexAgent] The lead assigned you a task. Run `nex task` and follow it.";
        expect(prependTeamSenderHeader(pointer)).toBe(pointer);
        const inbox = "[NexAgent] You have 2 new team messages. Run `nex inbox`.";
        expect(prependTeamSenderHeader(inbox)).toBe(inbox);
        const nudge = "[NexAgent] Your turn ended without a report. If the task is done, run nex report.";
        expect(prependTeamSenderHeader(nudge)).toBe(nudge);
    });
    it("prepends automatic supervisor header without duplicating", () => {
        const labeled = prependSupervisorSenderHeader("继续");
        expect(labeled).toBe(`${SUPERVISOR_SENDER_HEADER}\n继续`);
        expect(prependSupervisorSenderHeader(labeled)).toBe(labeled);
    });
});
