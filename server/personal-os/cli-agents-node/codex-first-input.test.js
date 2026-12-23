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
        ["session on its own row", [status, "  NexAgent 新会话 · 11111111"]],
        ["separate warning row", [status, warning]],
        ["warning on the model row", [`${status}    ${warning}`]],
        ["shortcut-only footer", ["  ? for shortcuts"]],
        ["context footer", ["  92% context left", hints]],
        ["status split before its path", ["  GPT-6.2-Astra xhigh fast ·", "  D:\\work\\example · Example session", hints]],
        ["session title word-wrapped at CJK token", [
                "  GPT-6.3-Astra xhigh · D:\\ProgrammingProjects\\.nexbot-worktrees\\nex_bot\\nexagent-new-feature-pro-ced59a9a · NexAgent",
                "  新会话 · 05f9886c",
                hints,
            ]],
        ["multi-line NexAgent footer after separator", [status + " ·", "  NexAgent 新会话 ·", "  05f9886c", hints]],
    ])("recognizes %s", (_layout, footer) => {
        expect(codexEmptyComposer([prompt, "", ...footer].join("\r\n"), 120)).not.toBeNull();
    });
    it("recognizes a narrow managed status only for the exact path and session, even with a pending async question", () => {
        const target = { cwd: "D:\\Projects\\.worktrees\\long-directory\\中文项目", nativeId: "019a0000-0000-7000-8000-000000000037" };
        const rows = ["• Queued follow-up inputs", "  ? 1 question", "    shift+← to answer", prompt,
            "  GPT-6.3-Astra xhigh ·", "  D:\\Projects\\", "  .worktrees\\long-", "  directory\\中文项目 ·", "  NexAgent 新会话 ·", "  00000037", hints];
        const screen = rows.join("\n");
        const check = (text) => inspectCodexComposer(text, 28, "working", target).frame;
        expect(check(screen)).not.toBeNull();
        expect(check(screen.replace("2 warnings", "1 warning"))).toEqual(check(screen));
        expect(check(screen.replace("00000037", "00000038"))).toBeNull();
        expect(check(screen.replace("中文项目", "另一个目录"))).toBeNull();
        expect(check(screen.replace(prompt, `${prompt}\n  private draft`))).toBeNull();
        expect(check(screen.replace("  ? 1 question", "› 1. Allow"))).toBeNull();
        expect(check(`${screen}\n  unexpected overlay`)).toBeNull();
    });
    it("does not confuse a numbered answer above an empty box with a menu", () => {
        expect(codexEmptyComposer(["  1. 第一项", "  2) 第二项", prompt, status, hints].join("\n"), 120)).not.toBeNull();
    });
    it("does not take the rotating tip of a long turn for an open dialog", () => {
        const rows = ["• Working (33s • esc to interrupt)", "  └ Tip: Use /agents to open the agent command center.", "", prompt, status, hints];
        expect(inspectCodexComposer(rows.join("\n"), 120, "working").frame).not.toBeNull();
        expect(inspectCodexComposer(rows.join("\n").replace("  └ Tip: Use /agents to open the agent command center.", "  Agent command center"), 120, "working")).toEqual({ frame: null, reason: "dialog" });
    });
    it("treats a sent message that starts with a number as history once the transcript continues below it", () => {
        const sent = "› 1. check the failing branch";
        expect(inspectCodexComposer([sent, "", "• Working (3s • esc to interrupt)", "", prompt, status, hints].join("\n"), 120, "working").frame).not.toBeNull();
        expect(inspectCodexComposer([sent, "", prompt, status, hints].join("\n"), 120, "working")).toEqual({ frame: null, reason: "dialog" });
    });
    it.each([
        ["dialog", ["› 1. Yes", "  2. No", prompt, status, hints]],
        ["dialog", [prompt, status, "  1. Trust and continue", hints]],
        ["dialog", [prompt, status, hints, "Enter to confirm · Esc to cancel"]],
        ["dialog", ["  enter confirm · esc skip", prompt, status, hints]],
        ["selection", ["Text selection · Enter to copy · Esc to cancel", prompt, status, hints]],
        ["working", ["Working · esc to interrupt", prompt, status, hints]],
        ["draft", ["› unsent words", status, hints]],
        ["draft", ["› 第一行", "  第二行", status, hints]],
        ["draft", ["› wrapped", "  continuation", status, shortcuts]],
        ["unrecognized", ["no input visible"]],
        ["footer", ["› earlier user message", "  answer still streaming"]],
        ["footer", [prompt, "  unknown footer"]],
    ])("reports %s without exposing terminal text", (reason, rows) => {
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
        ["session without model status", [prompt, "  NexAgent 新会话 · 11111111", hints]],
    ])("refuses %s", (_reason, lines) => {
        expect(codexEmptyComposer(lines.join("\n"), 120)).toBeNull();
    });
});
describe("Codex pasted draft verification", () => {
    const imagePrompt = [
        "检查示例图片并总结内容",
        "",
        "![sample.png](/api/cli-agents/images/sample-image)",
        "本地图片：C:\\Temp\\example\\sample.webp",
    ].join("\n");
    const stuckLines = [
        "› 检查示例图片并总结内容",
        "",
        "  ![sample.png](/api/cli-agents/images/sample-image)",
        "  本地图片：C:\\Temp\\example\\sample.webp",
        "",
        "  GPT-6.3-Astra xhigh · D:\\work\\example",
        "  NexAgent 新会话 · 11111111",
    ];
    it("rejects a partial or whitespace-altered draft, including text below a fake footer", () => {
        const foreign = "this draft has at least twenty four characters";
        expect(codexComposerContainsDraft(["› " + foreign, status, hints].join("\n"), 80, "prefix " + foreign)).toBe(false);
        expect(codexComposerContainsDraft(["› foo bar", status].join("\n"), 80, "foobar")).toBe(false);
        expect(codexComposerContainsDraft(["› hello", status, "  extra text", hints].join("\n"), 80, "hello")).toBe(false);
    });
    it("matches a multiline image prompt stuck in the composer with or without shortcuts footer", () => {
        expect(codexComposerContainsDraft(stuckLines.join("\n"), 80, imagePrompt, "working")).toBe(true);
        expect(codexComposerContainsDraft([...stuckLines, hints].join("\r\n"), 80, imagePrompt, "working")).toBe(true);
    });
    it("accepts a soft wrap only at the right margin, accounting for double-width characters", () => {
        const first = "本地图片：" + "a".repeat(68);
        const screen = [`› ${first}`, "  .webp", status].join("\n");
        expect(codexComposerContainsDraft(screen, 80, `${first}.webp`, "working")).toBe(true);
        // Codex keeps the last column free, so one spare cell is still its own wrap; two are not.
        expect(codexComposerContainsDraft(screen, 81, `${first}.webp`, "working")).toBe(true);
        expect(codexComposerContainsDraft(screen, 82, `${first}.webp`, "working")).toBe(false);
    });
    it("accepts the breaks Codex makes at words, and no break with room left for the next word", () => {
        const rows = ["› please keep the existing behaviour and", "  only touch the failing branch", "  tab to queue message"];
        const text = "please keep the existing behaviour and only touch the failing branch";
        expect(codexComposerContainsDraft(rows.join("\n"), 44, text, "working")).toBe(true);
        expect(codexComposerContainsDraft(rows.join("\n"), 60, text, "working")).toBe(false);
        expect(codexComposerContainsDraft(rows.join("\n"), 44, text.replace("and only", "andonly"), "working")).toBe(false);
    });
    it("recognizes a draft under the footer a running turn shows, whatever number it starts with", () => {
        const rows = ["• Working (9s • esc to interrupt)", "", "› 1. check the failing branch", "", status, "  tab to queue message"];
        expect(codexComposerContainsDraft(rows.join("\n"), 120, "1. check the failing branch", "working")).toBe(true);
        expect(codexComposerContainsDraft(rows.join("\n"), 120, "check the failing branch", "working")).toBe(false);
    });
    it.each([
        ["the first", ["› tool 60 s6first point", "  second point", "  third point"]],
        ["two in a row", ["› tool 60 s6first pointsecond point", "  third point"]],
        ["the last", ["› tool 60 s6", "  first point", "  second pointthird point"]],
    ])("still recognizes our draft when the terminal dropped a line break: %s", (_which, rows) => {
        const text = "tool 60 s6\nfirst point\nsecond point\nthird point";
        expect(codexComposerContainsDraft([...rows, "", status, "  tab to queue message"].join("\n"), 120, text, "working")).toBe(true);
        expect(codexComposerContainsDraft([...rows, "", status, "  tab to queue message"].join("\n"), 120, text.replace("third", "last"), "working")).toBe(false);
    });
    it("ignores a lost blank line but not a lost indentation", () => {
        expect(codexComposerContainsDraft(["› first", "  second", status].join("\n"), 120, "first\n\nsecond", "working")).toBe(true);
        expect(codexComposerContainsDraft(["› if ok:work()", status].join("\n"), 120, "if ok:\n  work()", "working")).toBe(false);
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
        ["added line break", ["› first", "  second", status], "first second", "working"],
        ["new text below footer", ["› same", status, "  more text"], "same", "working"],
        ["picker below composer", ["› same", status, "  1. Trust and continue", hints], "same", "working"],
        ["approval overlay", ["› same", status, hints, "Enter to confirm · Esc to cancel"], "same", "working"],
        ["selection mode", ["Text selection · Enter to copy · Esc to cancel", "› same", status, hints], "same", "working"],
        ["working indicator in idle mode", ["Working · esc to interrupt", "› same", status, hints], "same", "idle"],
    ])("rejects %s", (_label, rows, text, mode) => {
        expect(codexComposerContainsDraft(rows.join("\n"), 120, text, mode)).toBe(false);
    });
});
describe("Codex receipt boundary", () => {
    const event = (payload) => JSON.stringify({ type: "event_msg", payload }) + "\n";
    const user = (text, thread = "target") => event({ type: "item_completed", thread_id: thread, item: { type: "UserMessage", content: [{ type: "text", text }] } });
    it.each([
        ["fresh record", event({ type: "task_started" }) + user("same"), true],
        ["fresh input_text", event({ type: "item_completed", item: { type: "UserMessage", content: [{ type: "input_text", text: "same" }] } }), true],
        ["incomplete user record", event({ type: "item_completed", item: { type: "UserMessage" } }) + user("same"), false],
        ["older duplicate only", "", false],
        ["foreign thread", user("same", "other"), false],
        ["malformed gap", "{broken}\n" + user("same"), false],
        ["a later turn", event({ type: "task_complete" }) + user("same"), false],
        ["an intervening input", user("different") + user("same"), false],
        ["an interruption", event({ type: "turn_aborted" }) + user("same"), false],
    ])("matches only new, attributable user input: %s", async (_case, fresh, expected) => {
        const root = await mkdtemp(path.join(os.tmpdir(), "codex-receipt-"));
        const file = path.join(root, "rollout.jsonl");
        try {
            await writeFile(file, user("same"));
            const receipt = await codexReceipt(file, "target");
            try {
                await appendFile(file, fresh);
                expect(await receipt?.confirmed("same", Date.now() + 200)).toBe(expected);
            }
            finally {
                await receipt?.close();
            }
        }
        finally {
            await rm(root, { recursive: true, force: true });
        }
    });
    it("confirms a message that lost its trailing newline on submit or a line break in the terminal", async () => {
        const root = await mkdtemp(path.join(os.tmpdir(), "codex-receipt-trim-"));
        const file = path.join(root, "rollout.jsonl");
        try {
            await writeFile(file, event({ type: "task_started" }));
            const receipt = await codexReceipt(file, "target");
            try {
                await appendFile(file, user("answer\nsecond line"));
                expect(await receipt?.confirmed("answer\nsecond line\n", Date.now() + 200)).toBe(true);
            }
            finally {
                await receipt?.close();
            }
            const joined = await codexReceipt(file, "target");
            try {
                await appendFile(file, user("answersecond line"));
                expect(await joined?.confirmed("answer\nsecond line", Date.now() + 200)).toBe(true);
            }
            finally {
                await joined?.close();
            }
        }
        finally {
            await rm(root, { recursive: true, force: true });
        }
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
            }
            finally {
                await receipt?.close();
            }
        }
        finally {
            await rm(root, { recursive: true, force: true });
        }
    });
});
