import { describe, expect, it } from "vitest";
import { ElicitationAnswerError, elicitationContent, elicitationFields, elicitationQuestions } from "./agy-elicitation.ts";
describe("Antigravity ask_question forms", () => {
    it("shows titled single choices by title and answers with their values", () => {
        const schema = {
            type: "object",
            properties: {
                db: { type: "string", title: "数据库", description: "用哪个数据库？", oneOf: [{ const: "pg", title: "Postgres", description: "推荐" }, { const: "lite", title: "SQLite" }] },
            },
            required: ["db"],
        };
        const fields = elicitationFields(schema, "选一下");
        expect(elicitationQuestions(fields)).toEqual([
            { question: "用哪个数据库？", header: "数据库", options: [{ label: "Postgres", description: "推荐" }, { label: "SQLite" }], allowOther: false },
        ]);
        expect(elicitationContent(fields, { "用哪个数据库？": "SQLite" })).toEqual({ db: "lite" });
        expect(() => elicitationContent(fields, { "用哪个数据库？": "MySQL" })).toThrow(ElicitationAnswerError);
    });
    it("reads plain enums, legacy enumNames, booleans, numbers and free text", () => {
        const fields = elicitationFields({
            type: "object",
            properties: {
                color: { type: "string", title: "颜色？", enum: ["r", "g"], enumNames: ["红", "绿"] },
                size: { type: "string", title: "大小？", enum: ["S", "M"] },
                ok: { type: "boolean", title: "继续？" },
                count: { type: "integer", title: "几个？" },
                note: { type: "string", title: "备注？" },
            },
        });
        expect(elicitationQuestions(fields).map((q) => [q.question, q.options.map((o) => o.label)])).toEqual([
            ["颜色？", ["红", "绿"]],
            ["大小？", ["S", "M"]],
            ["继续？", ["是", "否"]],
            ["几个？", []],
            ["备注？", []],
        ]);
        expect(elicitationContent(fields, { "颜色？": "绿", "大小？": "M", "继续？": "否", "几个？": "3", "备注？": "随意" }))
            .toEqual({ color: "g", size: "M", ok: false, count: 3, note: "随意" });
        expect(() => elicitationContent(fields, { "颜色？": "绿", "大小？": "M", "继续？": "否", "几个？": "3.5", "备注？": "x" })).toThrow("数字");
    });
    it("asks several-choice arrays as multi-select, labels with commas included", () => {
        const fields = elicitationFields({
            type: "object",
            properties: {
                targets: { type: "array", title: "发布到哪些端？", minItems: 1, maxItems: 2, items: { anyOf: [{ const: "win", title: "Windows" }, { const: "mac", title: "Mac, iPhone" }, { const: "web", title: "Web" }] } },
            },
        });
        expect(elicitationQuestions(fields)[0]).toMatchObject({ multiSelect: true, options: [{ label: "Windows" }, { label: "Mac, iPhone" }, { label: "Web" }] });
        expect(elicitationContent(fields, { "发布到哪些端？": "Windows, Mac, iPhone" })).toEqual({ targets: ["win", "mac"] });
        expect(() => elicitationContent(fields, { "发布到哪些端？": "Windows, Mac, iPhone, Web" })).toThrow("数量");
        expect(() => elicitationContent(fields, { "发布到哪些端？": "Windows, Linux" })).toThrow(ElicitationAnswerError);
        const untitled = elicitationFields({ type: "object", properties: { tags: { type: "array", title: "标签？", items: { type: "string", enum: ["a", "b"] } } } });
        expect(elicitationContent(untitled, { "标签？": "b, a" })).toEqual({ tags: ["b", "a"] });
    });
    it("names a lone untitled question by the message and refuses forms a card cannot ask", () => {
        const fields = elicitationFields({ type: "object", properties: { answer: { type: "string" } } }, "你想叫它什么？");
        expect(fields[0].label).toBe("你想叫它什么？");
        expect(elicitationContent(fields, undefined, "Nex")).toEqual({ answer: "Nex" });
        expect(elicitationFields({ type: "object", properties: { x: { type: "object" } } })).toBeNull();
        expect(elicitationFields({ type: "object", properties: { x: { type: "array", items: { type: "string" } } } })).toBeNull();
        expect(elicitationFields({ type: "object", properties: { x: { type: "string", enum: ["a"], enumNames: ["A", "B"] } } })).toBeNull();
        expect(elicitationFields({ type: "object", properties: { x: { type: "string", oneOf: [{ const: "a", title: "同" }, { const: "b", title: "同" }] } } })).toBeNull();
        expect(elicitationFields({ type: "object", properties: {} })).toBeNull();
        // two questions with the same title stay apart by their keys
        const same = elicitationFields({ type: "object", properties: { a: { type: "string", title: "原因？" }, b: { type: "string", title: "原因？" } } });
        expect(same.map((field) => field.label)).toEqual(["原因？", "原因？ (b)"]);
    });
    it("merges Antigravity Optional free-form answer pairs into one question and routes custom answers to the companion key", () => {
        const schema = {
            type: "object",
            properties: {
                q0: {
                    type: "string",
                    description: "这次重构的范围希望怎么定？",
                    enum: ["all", "nexagent", "nexbot"],
                    enumNames: ["全站统一重构", "先重构 NexAgent", "先重构 NexBot"],
                },
                q0_freeform: {
                    type: "string",
                    description: "Optional free-form answer to: 这次重构的范围希望怎么定？",
                },
                q1: {
                    type: "string",
                    description: "目标视觉风格更偏向哪一种？",
                    oneOf: [{ const: "warm", title: "极简暖中性" }, { const: "cold", title: "极净黑白冷灰" }],
                },
                q1_freeform: {
                    type: "string",
                    description: "Optional free-form answer to: 目标视觉风格更偏向哪一种？",
                },
                q2: {
                    type: "array",
                    description: "你提到的「时间线没啥用」具体指哪一块？",
                    items: { type: "string", enum: ["gantt", "rail"], enumNames: ["独立甘特图视图", "会话内跳转轨"] },
                },
                q2_freeform: {
                    type: "string",
                    description: "Optional free-form answer to: 你提到的「时间线没啥用」具体指哪一块？",
                },
            },
        };
        const fields = elicitationFields(schema);
        expect(fields).toHaveLength(3);
        expect(fields.map((f) => [f.key, f.freeformKey])).toEqual([
            ["q0", "q0_freeform"],
            ["q1", "q1_freeform"],
            ["q2", "q2_freeform"],
        ]);
        const questions = elicitationQuestions(fields);
        expect(questions).toHaveLength(3);
        expect(questions.every((q) => q.allowOther === undefined)).toBe(true);
        expect(elicitationContent(fields, {
            "这次重构的范围希望怎么定？": "先重构 NexAgent",
            "目标视觉风格更偏向哪一种？": "保持当前配色只优化间距",
            "你提到的「时间线没啥用」具体指哪一块？": "独立甘特图视图, 右侧时间轴也没必要显示",
        })).toEqual({
            q0: "nexagent",
            q1_freeform: "保持当前配色只优化间距",
            q2: ["gantt"],
            q2_freeform: "右侧时间轴也没必要显示",
        });
        expect(elicitationContent(fields, {
            "这次重构的范围希望怎么定？": "先重构 NexAgent",
            "目标视觉风格更偏向哪一种？": "极简暖中性",
            "你提到的「时间线没啥用」具体指哪一块？": "只保留会话列表，其它全部去掉",
        })).toEqual({
            q0: "nexagent",
            q1: "warm",
            q2_freeform: "只保留会话列表，其它全部去掉",
        });
    });
    it("accepts up to 8 paired questions (16 raw schema properties) and respects optional unmerged fields", () => {
        const properties = {};
        for (let i = 0; i < 5; i++) {
            properties[`q${i}`] = { type: "string", description: `问题 ${i + 1}`, enum: ["a", "b"] };
            properties[`q${i}_other`] = { type: "string", description: `Optional free-form answer to: 问题 ${i + 1}` };
        }
        properties.notes = { type: "string", title: "补充说明" };
        const fields = elicitationFields({ type: "object", properties, required: ["q0", "q1", "q2", "q3", "q4"] });
        expect(fields).toHaveLength(6);
        expect(elicitationQuestions(fields)[5]).toMatchObject({ question: "补充说明", optional: true, options: [] });
        expect(elicitationContent(fields, { "问题 1": "a", "问题 2": "b", "问题 3": "自定义", "问题 4": "a", "问题 5": "b" })).toEqual({ q0: "a", q1: "b", q2_other: "自定义", q3: "a", q4: "b" });
    });
});
