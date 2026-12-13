import { appendFile, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { codexEmptyComposer, codexReceipt, inspectCodexComposer } from "./codex-first-input.ts";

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
});
