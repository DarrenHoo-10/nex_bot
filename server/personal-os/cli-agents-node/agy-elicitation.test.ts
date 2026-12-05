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
    const fields = elicitationFields(schema, "选一下")!;
    expect(elicitationQuestions(fields)).toEqual([
      { question: "用哪个数据库？", header: "数据库", options: [{ label: "Postgres", description: "推荐" }, { label: "SQLite" }] },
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
    })!;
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
    })!;
    expect(elicitationQuestions(fields)[0]).toMatchObject({ multiSelect: true, options: [{ label: "Windows" }, { label: "Mac, iPhone" }, { label: "Web" }] });
    expect(elicitationContent(fields, { "发布到哪些端？": "Windows, Mac, iPhone" })).toEqual({ targets: ["win", "mac"] });
    expect(() => elicitationContent(fields, { "发布到哪些端？": "Windows, Mac, iPhone, Web" })).toThrow("数量");
    expect(() => elicitationContent(fields, { "发布到哪些端？": "Windows, Linux" })).toThrow(ElicitationAnswerError);
    const untitled = elicitationFields({ type: "object", properties: { tags: { type: "array", title: "标签？", items: { type: "string", enum: ["a", "b"] } } } })!;
    expect(elicitationContent(untitled, { "标签？": "b, a" })).toEqual({ tags: ["b", "a"] });
  });

  it("names a lone untitled question by the message and refuses forms a card cannot ask", () => {
    const fields = elicitationFields({ type: "object", properties: { answer: { type: "string" } } }, "你想叫它什么？")!;
    expect(fields[0]!.label).toBe("你想叫它什么？");
    expect(elicitationContent(fields, undefined, "Nex")).toEqual({ answer: "Nex" });
    expect(elicitationFields({ type: "object", properties: { x: { type: "object" } } })).toBeNull();
    expect(elicitationFields({ type: "object", properties: { x: { type: "array", items: { type: "string" } } } })).toBeNull();
    expect(elicitationFields({ type: "object", properties: { x: { type: "string", enum: ["a"], enumNames: ["A", "B"] } } })).toBeNull();
    expect(elicitationFields({ type: "object", properties: { x: { type: "string", oneOf: [{ const: "a", title: "同" }, { const: "b", title: "同" }] } } })).toBeNull();
    expect(elicitationFields({ type: "object", properties: {} })).toBeNull();
    // two questions with the same title stay apart by their keys
    const same = elicitationFields({ type: "object", properties: { a: { type: "string", title: "原因？" }, b: { type: "string", title: "原因？" } } })!;
    expect(same.map((field) => field.label)).toEqual(["原因？", "原因？ (b)"]);
  });
});
