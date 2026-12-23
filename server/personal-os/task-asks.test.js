import { describe, expect, it } from "vitest";
import { askFromCall, validateAskChoice, validateAskConnect } from "./task-asks.ts";
const call = (tool_name, args) => ({ id: "call-1", tool_name, arguments_json: JSON.stringify(args) });
describe("asks from a reply", () => {
    it("accepts a recommendation with 2–4 distinct options and rejects the rest", () => {
        const options = [{ label: "周一上午", detail: "4 人都有空" }, { label: "周二下午" }];
        expect(() => validateAskChoice({ title: "评审会改到哪天", fields: options, note: "周一大家都在" })).not.toThrow();
        expect(() => validateAskChoice({ title: "评审会改到哪天", fields: options.slice(0, 1) })).toThrow("2–4");
        expect(() => validateAskChoice({ title: "x", fields: [options[0], options[0]] })).toThrow("不能重复");
        expect(() => validateAskChoice({ title: "x", fields: ["周一", "周二"] })).toThrow("{label, detail}");
        expect(() => validateAskChoice({ title: "x", fields: [{ label: "a".repeat(41) }, { label: "b" }] })).toThrow();
    });
    it("accepts a connection request with at most four sources", () => {
        expect(() => validateAskConnect({ tool: "飞书日历", note: "要看 4 位参会人的空闲时间", sources: ["用户：帮我约下周的评审"] })).not.toThrow();
        expect(() => validateAskConnect({ tool: "飞书日历", note: "x", sources: ["1", "2", "3", "4", "5"] })).toThrow("最多 4");
        expect(() => validateAskConnect({ tool: "飞书日历" })).toThrow();
    });
    it("turns succeeded calls into the cards under the reply", () => {
        expect(askFromCall(call("ask.choice", { title: " 评审会改到哪天 ", fields: [{ label: "周一上午", detail: "4 人都有空" }, { label: "周二下午", detail: " " }, { nope: 1 }], note: "周一大家都在" })))
            .toEqual({ id: "call-1", kind: "choice", title: "评审会改到哪天", options: [{ label: "周一上午", detail: "4 人都有空" }, { label: "周二下午" }], note: "周一大家都在" });
        expect(askFromCall(call("ask.connect", { tool: "飞书日历", note: "要看空闲时间", sources: ["用户原话", "", 3] })))
            .toEqual({ id: "call-1", kind: "connect", tool: "飞书日历", note: "要看空闲时间", sources: ["用户原话"] });
        expect(askFromCall(call("ask.choice", { title: "只剩一个", fields: [{ label: "a" }] }))).toBeUndefined();
        expect(askFromCall(call("plan.propose", { title: "x" }))).toBeUndefined();
        expect(askFromCall({ id: "x", tool_name: "ask.connect", arguments_json: "{" })).toBeUndefined();
    });
});
