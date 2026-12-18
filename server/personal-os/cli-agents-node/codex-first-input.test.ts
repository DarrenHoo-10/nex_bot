import { appendFile, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { codexComposerContainsDraft, codexEmptyComposer, codexReceipt, inspectCodexComposer } from "./codex-first-input.ts";

const prompt = "› Ask Codex to do anything";
const status = "  GPT-6.2-Astra xhigh fast · D:\\work\\example · Example session";
const shortcuts = "  ← for agents · ? for shortcuts";
const warning = "⚠ 2 warnings · f2 to view";
const hints = `${shortcuts}                       ${warning}`;

describe("Codex empty input box", () => {
  it.each([
    ["two-line footer with warnings", [status, hints]],
    ["session suffix wrapped after the separator", [`${status} ·`, "  0123abcd", hints]],
    ["compact footer", [status, shortcuts]],
    ["separate warning row", [status, warning]],
    ["warning on the model row", [`${status}    ${warning}`]],
    ["shortcut-only footer", ["  ? for shortcuts"]],
    ["context footer", ["  92% context left", hints]],
    ["status split before its path", ["  GPT-6.2-Astra xhigh fast ·", "  D:\\work\\example · Example session", hints]],
  ] as const)("recognizes %s", (_layout, footer) => {
    expect(codexEmptyComposer([prompt, "", ...footer].join("\r\n"), 120)).not.toBeNull();
  });

  it("does not confuse a numbered answer above an empty box with a menu", () => {
    expect(codexEmptyComposer(["  1. 第一项", "  2) 第二项", prompt, status, hints].join("\n"), 120)).not.toBeNull();
  });

  it.each([
    ["dialog", ["› 1. Yes", "  2. No", prompt, status, hints]],
    ["dialog", [prompt, status, "  1. Trust and continue", hints]],
    ["dialog", [prompt, status, hints, "Enter to confirm · Esc to cancel"]],
    ["dialog", ["  enter confirm · esc skip", prompt, status, hints]],
    ["selection", ["Text selection · Enter to copy · Esc to cancel", prompt, status, hints]],
    ["working", ["Working · esc to interrupt", prompt, status, hints]],
    ["draft", ["› unsent words", status, hints]],
    ["unrecognized", [prompt, "  unknown footer"]],
  ] as const)("reports %s without exposing terminal text", (reason, rows) => {
    expect(inspectCodexComposer(rows.join("\n"), 120)).toEqual({ frame: null, reason });
  });

  it("accepts an indented title continuation only at the terminal margin", () => {
    const screen = [prompt, status, "  continued title", hints].join("\n");
    expect(codexEmptyComposer(screen, status.length)).not.toBeNull();
    expect(codexEmptyComposer(screen, 120)).toBeNull();
  });

  it.each([
    ["single-line draft", ["› keep my draft", status, hints]],
    ["multiline draft starting with placeholder text", [prompt, "  keep my second line", status, hints]],
    ["indented chevron in a draft", ["› keep this", `  ${prompt}`, status, hints]],
    ["footer-like draft", [prompt, status, shortcuts, status, hints]],
    ["history above a picker", [prompt, status, "› 1. Trust this folder", hints]],
    ["approval overlay", [prompt, status, hints, "  Enter to confirm · Esc to cancel"]],
    ["running turn", ["Working · esc to interrupt", prompt, status, hints]],
    ["unknown overlay", [prompt, status, "  something else has the keyboard", hints]],
    ["warning without an idle footer", [prompt, warning]],
  ] as const)("refuses %s", (_reason, lines) => {
    expect(codexEmptyComposer(lines.join("\n"), 120)).toBeNull();
  });
});

describe("Codex pasted draft verification", () => {
  const imagePrompt = [
    "只处理这几个pr，你拉一个release分支，把变更都合入进去，然后cr一下",
    "",
    "![image.png](/api/cli-agents/images/ab134016-cb90-4be7-8945-06953daad92c)",
    "本地图片：C:\\Users\\ADMINI~1\\AppData\\Local\\Temp\\nexbot-attachments\\codex-01a2a7431bcda4b0\\ab134016-cb90-4be7-8945-06953daad92c.webp",
  ].join("\n");

  const stuckLines = [
    "› 只处理这几个pr，你拉一个release分支，把变更都合入进去，然后cr一下",
    "",
    "  ![image.png](/api/cli-agents/images/ab134016-cb90-4be7-8945-06953daad92c)",
    "  本地图片：C:\\Users\\ADMINI~1\\AppData\\Local\\Temp\\nexbot-attachments\\codex-01a2",
    "  a7431bcda4b0\\ab134016-cb90-4be7-8945-06953daad92c.webp",
    "",
    "  GPT-6.3-Astra xhigh · work · NexAgent 新会话 · 1bcda4b0",
  ];

  it("matches a multiline image prompt stuck in the composer with or without shortcuts footer", () => {
    const cols = stuckLines[3].length + "本地图片：".length;
    expect(codexComposerContainsDraft(stuckLines.join("\n"), cols, imagePrompt, "working")).toBe(true);
    expect(codexComposerContainsDraft([...stuckLines, hints].join("\r\n"), cols, imagePrompt, "working")).toBe(true);
    expect(codexComposerContainsDraft(stuckLines.join("\n"), cols + 1, imagePrompt, "working")).toBe(false);
  });

  it("matches a prompt that contains its own numbered list", () => {
    const numbered = "排查两件事：\n1. 为什么引导失败\n2. 托盘怎么兜底";
    const screen = ["› 排查两件事：", "  1. 为什么引导失败", "  2. 托盘怎么兜底", status, hints].join("\n");
    expect(codexComposerContainsDraft(screen, 120, numbered, "working")).toBe(true);
  });

  it.each([
    ["empty placeholder", [prompt, status, hints], "same", "working"],
    ["foreign draft", ["› unrelated local draft", status, hints], "same", "working"],
    ["edited prefix only", ["› review every pending change", status], "review every pending change\ndo not push", "working"],
    ["edited suffix only", ["› review every pending change", status], "do not push\nreview every pending change", "working"],
    ["removed space", ["› gitpush", status], "git push", "working"],
    ["changed indentation", ["› if ok:", "  work()", status], "if ok:\n  work()", "working"],
    ["removed blank line", ["› first", "  second", status], "first\n\nsecond", "working"],
    ["new text below footer", ["› same", status, "  more text"], "same", "working"],
    ["picker below composer", ["› same", status, "  1. Trust and continue", hints], "same", "working"],
    ["approval overlay", ["› same", status, hints, "Enter to confirm · Esc to cancel"], "same", "working"],
    ["selection mode", ["Text selection · Enter to copy · Esc to cancel", "› same", status, hints], "same", "working"],
    ["working indicator in idle mode", ["Working · esc to interrupt", "› same", status, hints], "same", "idle"],
  ] as const)("rejects %s", (_label, rows, text, mode) => {
    expect(codexComposerContainsDraft(rows.join("\n"), 120, text, mode)).toBe(false);
  });
});

describe("Codex receipt boundary", () => {
  const event = (payload: object) => JSON.stringify({ type: "event_msg", payload }) + "\n";
  const user = (text: string, thread = "target") => event({ type: "item_completed", thread_id: thread, item: { type: "UserMessage", content: [{ type: "text", text }] } });

  it.each([
    ["fresh record", event({ type: "task_started" }) + user("same"), true],
    ["fresh input_text", event({ type: "item_completed", item: { type: "UserMessage", content: [{ type: "input_text", text: "same" }] } }), true],
    ["incomplete user record", event({ type: "item_completed", item: { type: "UserMessage" } }) + user("same"), false],
    ["older duplicate only", "", false],
    ["foreign thread", user("same", "other"), false],
    ["a later turn", event({ type: "task_complete" }) + user("same"), false],
    ["an intervening input", user("different") + user("same"), false],
    ["an interruption", event({ type: "turn_aborted" }) + user("same"), false],
  ] as const)("matches only new, attributable user input: %s", async (_case, fresh, expected) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-receipt-"));
    const file = path.join(root, "rollout.jsonl");
    try {
      await writeFile(file, user("same"));
      const receipt = await codexReceipt(file, "target");
      try {
        await appendFile(file, fresh);
        expect(await receipt?.confirmed("same", Date.now() + 200)).toBe(expected);
      } finally { await receipt?.close(); }
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  it("matches trailing newlines and preserves file cursor across two-phase poll calls", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-receipt-poll-"));
    const file = path.join(root, "rollout.jsonl");
    try {
      await writeFile(file, event({ type: "task_started" }));
      const receipt = await codexReceipt(file, "target");
      try {
        expect(await receipt?.poll("line1\nline2", Date.now() + 30, "target")).toBe("timeout");
        expect(receipt?.unchangedAtEof()).toBe(true);
        const record = user("line1\nline2\n");
        await appendFile(file, record.slice(0, -1));
        expect(receipt?.unchangedAtEof()).toBe(false);
        expect(await receipt?.poll("line1\nline2", Date.now() + 30, "target")).toBe("timeout");
        expect(receipt?.unchangedAtEof()).toBe(false);
        await appendFile(file, "\n");
        expect(await receipt?.poll("line1\nline2", Date.now() + 200, "target")).toBe("confirmed");
        expect(receipt?.unchangedAtEof()).toBe(false);
      } finally { await receipt?.close(); }
    } finally { await rm(root, { recursive: true, force: true }); }
  });
});
