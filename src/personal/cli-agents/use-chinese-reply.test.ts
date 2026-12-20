// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { isEnglishReply, resetReplyTranslations, splitReply, STABLE_MS } from "./use-chinese-reply";

vi.mock("../AgentDesktop", () => ({ RichText: ({ value }: { value: string }) => createElement("p", { "data-testid": "rich" }, value) }));

import { CLI_TRANSLATION_POLICY_VERSION, canOfferManualCliTranslation, hasCliTranslationText, hasTranslatableEnglishCandidate, translatableCliReplies, type CliSessionKey } from "../../../shared/cli-agents";
import { CORE_STREAM_STABLE_MS, ReplyText } from "./TranscriptView";
import { AnnotatedMessage } from "./AnnotatedMessage";
import { noteContext } from "./note-anchor";

const ENGLISH = "Please restart the server and check the logs again.";
const zh = (text: string) => `[中]${text}`;

let container: HTMLDivElement;
let root: Root;
const translate = vi.fn(async (text: string) => zh(text));
const availability = vi.fn(async (): Promise<string> => "available");
const create = vi.fn(async () => ({ translate }));

function install(state: string) {
  availability.mockResolvedValue(state);
  vi.stubGlobal("Translator", { availability, create });
  (window as unknown as { Translator: unknown }).Translator = { availability, create };
}
async function render(source: string, supplied?: string, localAuto = false) {
  await act(async () => { root.render(createElement(ReplyText, { source, supplied, localAuto })); });
}
async function advance(ms: number) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}
const shown = () => container.querySelector("[data-testid=rich]")?.textContent;
const button = () => container.querySelector("button")?.textContent ?? "";

function skipTagFor(source: string) {
  vi.stubGlobal("crypto", { subtle: { digest: async (_algorithm: string, data: Uint8Array) =>
    new Uint8Array(32).fill(new TextDecoder().decode(data) === source ? 0xab : 0).buffer } });
  return {
    verdict: "chinese", offerManual: false, decidedBy: "jev", decision: "skip",
    policyVersion: CLI_TRANSLATION_POLICY_VERSION, sourceHash: "ab".repeat(32), confidence: 0.98,
  } as const;
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  translate.mockClear();
  availability.mockReset();
  create.mockClear();
  resetReplyTranslations();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  delete (window as unknown as { Translator?: unknown }).Translator;
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("splitReply", () => {
  it("rebuilds the input and never marks code, links, URLs or paths for translation", () => {
    const text = [
      "Run `npm run build` first, then open https://example.com/docs?a=1 in the browser.",
      "",
      "```bash",
      "echo hello world from the shell",
      "```",
      "",
      "- Edit src/app/main.ts and see [the guide](https://example.com/guide) for details.",
      "    indented code stays as it is here",
      "| name | note |",
      "| --- | --- |",
      "| alpha | This is a note about alpha |",
    ].join("\n");
    const segments = splitReply(text);
    expect(segments.map((s) => s.text).join("")).toBe(text);
    const sent = segments.filter((s) => s.translate).map((s) => s.text);
    expect(sent.join("\n")).not.toMatch(/npm run build|example\.com|echo hello|src\/app\/main\.ts|indented code/);
    expect(sent).toContain("first, then open");
    expect(sent).toContain("This is a note about alpha");
    expect(sent.some((s) => s.startsWith("-"))).toBe(false);
  });

  it("keeps an unclosed fence verbatim", () => {
    const segments = splitReply("Intro sentence here.\n```ts\nconst answer = 42; // do the thing now");
    expect(segments.filter((s) => s.translate).map((s) => s.text)).toEqual(["Intro sentence here."]);
  });
});

describe("isEnglishReply", () => {
  it("accepts English prose and rejects Chinese, mixed-Chinese, code-only and tiny replies", () => {
    expect(isEnglishReply(ENGLISH)).toBe(true);
    expect(isEnglishReply("请重启服务器，然后再检查一次日志。")).toBe(false);
    expect(isEnglishReply("请运行 npm install 然后重启服务")).toBe(false);
    expect(isEnglishReply("```ts\nconst longVariableName = anotherLongName;\n```")).toBe(false);
    expect(isEnglishReply("OK")).toBe(false);
  });
});

describe("Core reply translation", () => {
  it("stays passive by default until clicked, then toggles the Core translation", async () => {
    const fetchTranslation = vi.fn<typeof fetch>();
    let finish!: (response: Response) => void;
    fetchTranslation.mockImplementation(() => new Promise(resolve => { finish = resolve; }));
    vi.stubGlobal("fetch", fetchTranslation);
    const core = { key: "fixture:claude:session" as CliSessionKey, id: "reply" };
    await act(async () => { root.render(createElement(ReplyText, { source: ENGLISH, local: false })); });
    expect(shown()).toBe(ENGLISH);
    expect(fetchTranslation).not.toHaveBeenCalled();
    await act(async () => { root.render(createElement(ReplyText, { source: ENGLISH, local: false, core })); });
    expect(shown()).toBe(ENGLISH);
    expect(fetchTranslation).not.toHaveBeenCalled();
    expect(button()).toContain("翻译成中文");
    await act(async () => { container.querySelector("button")!.click(); });
    expect(fetchTranslation.mock.calls[0]?.[0]).toBe("/api/cli-agents/translate");
    expect(JSON.parse(String(fetchTranslation.mock.calls[0]?.[1]?.body))).toMatchObject({ itemId: "reply", manual: true });
    await act(async () => finish(Response.json({ translation: "请重启服务器，然后再检查一次日志。" })));
    expect(shown()).toBe("请重启服务器，然后再检查一次日志。");
    await act(async () => { container.querySelector("button")!.click(); });
    expect(shown()).toBe(ENGLISH);
    // Switching models resets to original without auto-fetching in passive mode.
    await act(async () => { root.render(createElement(ReplyText, { source: ENGLISH, local: false, core: { ...core, generation: 2 } })); });
    expect(shown()).toBe(ENGLISH);
    expect(fetchTranslation).toHaveBeenCalledTimes(1);
    expect(button()).toContain("翻译成中文");
  });

  it("shows original while waiting and toggles when auto-translation is explicitly enabled", async () => {
    const fetchTranslation = vi.fn<typeof fetch>();
    let finish!: (response: Response) => void;
    fetchTranslation.mockImplementation(() => new Promise(resolve => { finish = resolve; }));
    vi.stubGlobal("fetch", fetchTranslation);
    const core = { key: "fixture:claude:session" as CliSessionKey, id: "reply", auto: true };
    await act(async () => { root.render(createElement(ReplyText, { source: ENGLISH, local: false, core })); });
    expect(shown()).toBe(ENGLISH);
    expect(fetchTranslation.mock.calls[0]?.[0]).toBe("/api/cli-agents/translate");
    await act(async () => finish(Response.json({ translation: "请重启服务器，然后再检查一次日志。" })));
    expect(shown()).toBe("请重启服务器，然后再检查一次日志。");
    await act(async () => { container.querySelector("button")!.click(); });
    expect(shown()).toBe(ENGLISH);
  });

  it("offers a manual translate button while streaming and when auto-translation skips a reply", async () => {
    const fetchTranslation = vi.fn<typeof fetch>();
    fetchTranslation.mockResolvedValueOnce(Response.json({ translation: "请重启服务器，然后再检查一次日志。" }));
    vi.stubGlobal("fetch", fetchTranslation);
    const streamingCore = { key: "fixture:claude:session" as CliSessionKey, id: "stream-1", auto: false };

    await act(async () => { root.render(createElement(ReplyText, { source: ENGLISH, local: false, core: streamingCore })); });
    expect(fetchTranslation).not.toHaveBeenCalled();
    expect(button()).toContain("翻译成中文");

    await act(async () => { container.querySelector("button")!.click(); });
    expect(fetchTranslation).toHaveBeenCalledTimes(1);
    expect(JSON.parse(String(fetchTranslation.mock.calls[0]?.[1]?.body))).toMatchObject({ itemId: "stream-1", manual: true });
    expect(shown()).toBe("请重启服务器，然后再检查一次日志。");
    expect(button()).toContain("查看原文");

    // Flipping auto to true once the stream settles must not re-fetch an already translated reply.
    await act(async () => { root.render(createElement(ReplyText, { source: ENGLISH, local: false, core: { ...streamingCore, auto: true } })); });
    expect(fetchTranslation).toHaveBeenCalledTimes(1);

    // If auto-translation returns null, a manual button stays available to force translation.
    const autoCore = { key: "fixture:claude:session" as CliSessionKey, id: "skip-1", auto: true };
    fetchTranslation
      .mockResolvedValueOnce(Response.json({ translation: null }))
      .mockResolvedValueOnce(Response.json({ translation: "已手动翻译。" }));
    await act(async () => { root.render(createElement(ReplyText, { source: "Checking the logs now.", local: false, core: autoCore })); });
    expect(fetchTranslation).toHaveBeenCalledTimes(2);
    expect(button()).toContain("翻译成中文");

    await act(async () => { container.querySelector("button")!.click(); });
    expect(fetchTranslation).toHaveBeenCalledTimes(3);
    expect(JSON.parse(String(fetchTranslation.mock.calls[2]?.[1]?.body))).toMatchObject({ itemId: "skip-1", manual: true });
    expect(shown()).toBe("已手动翻译。");
  });

  it("auto-translates a live streaming block after it stays unchanged for the debounce window", async () => {
    const fetchTranslation = vi.fn<typeof fetch>();
    fetchTranslation.mockResolvedValueOnce(Response.json({ translation: "请重启服务器，然后再检查一次日志。" }));
    vi.stubGlobal("fetch", fetchTranslation);
    const debouncedCore = { key: "fixture:claude:session" as CliSessionKey, id: "stream-debounce", auto: false, debounce: true };

    await act(async () => { root.render(createElement(ReplyText, { source: "Please restart the server", local: false, core: debouncedCore })); });
    await advance(CORE_STREAM_STABLE_MS - 400);
    await act(async () => { root.render(createElement(ReplyText, { source: ENGLISH, local: false, core: debouncedCore })); });
    await advance(CORE_STREAM_STABLE_MS - 400);
    expect(fetchTranslation).not.toHaveBeenCalled();
    expect(button()).toContain("翻译成中文");

    await advance(500);
    expect(fetchTranslation).toHaveBeenCalledTimes(1);
    expect(JSON.parse(String(fetchTranslation.mock.calls[0]?.[1]?.body))).toEqual({
      key: debouncedCore.key,
      itemId: "stream-debounce",
      source: ENGLISH,
      settled: true,
    });
    expect(shown()).toBe("请重启服务器，然后再检查一次日志。");
    expect(button()).toContain("查看原文");

    // Settling the turn later does not re-fetch the already translated reply.
    await act(async () => { root.render(createElement(ReplyText, { source: ENGLISH, local: false, core: { ...debouncedCore, auto: true, debounce: false } })); });
    expect(fetchTranslation).toHaveBeenCalledTimes(1);
  });

  it("hides the manual button on Chinese replies containing only code or technical nouns", async () => {
    const fetchTranslation = vi.fn<typeof fetch>();
    vi.stubGlobal("fetch", fetchTranslation);
    const core = { key: "fixture:claude:session" as CliSessionKey, id: "zh-1", auto: false };
    const chineseWithCode = "已修复 `src/api.ts` 中的 React 问题。\n```ts\nconst restartServerNow = true;\n```";
    await act(async () => { root.render(createElement(ReplyText, { source: chineseWithCode, local: false, core })); });
    expect(container.querySelector("button")).toBeNull();
    expect(hasTranslatableEnglishCandidate(chineseWithCode)).toBe(false);
    expect(canOfferManualCliTranslation(chineseWithCode)).toBe(false);
    expect(canOfferManualCliTranslation("请看下面：\n```ts\nconst unclosedStreamingCode = 1;")).toBe(false);
    expect(canOfferManualCliTranslation("已修复。The streaming handler now translates properly.")).toBe(true);
    // Chinese prose >= 50% (after stripping code blocks and filenames) stays clean with no translate button.
    expect(canOfferManualCliTranslation("已完成本机排查，修复了 TokenDance Desktop UI 的注册协议和配额上报问题，现在刷新页面就能看到数据了。")).toBe(false);
    expect(canOfferManualCliTranslation("已更新 collector-sidecar.test.ts 和 build.gradle.kts 中的配置。\n```ts\nconst fallbackRuleEnabled = true;\n```")).toBe(false);
    // Chinese ratio < 50% after stripping code blocks & filenames exposes translation as fallback.
    expect(canOfferManualCliTranslation("已修好。The worker now persists verdicts in collector-sidecar.test.ts.")).toBe(true);
  });

  it("asks Core silently about mixed technical text and keeps the strict local fallback", async () => {
    install("available");
    const fetchTranslation = vi.fn<typeof fetch>();
    let finish!: (response: Response) => void;
    fetchTranslation.mockImplementation(() => new Promise(resolve => { finish = resolve; }));
    vi.stubGlobal("fetch", fetchTranslation);
    const source = "检查完毕。\n\n### Hook failed（P1）\n\n已检查 PowerShell 配置。\n\ngit push origin main";
    const verdict = skipTagFor(source);
    expect(hasCliTranslationText(source)).toBe(true);
    expect(hasTranslatableEnglishCandidate(source)).toBe(false);
    expect(canOfferManualCliTranslation(source)).toBe(false);
    expect(hasTranslatableEnglishCandidate("修复了 TokenDance Desktop 的 bug")).toBe(false);
    expect(hasTranslatableEnglishCandidate("检查结果：The tests passed.")).toBe(true);
    await render(source);
    await advance(STABLE_MS + 10);
    expect(availability).not.toHaveBeenCalled();
    const core = {
      key: "fixture:claude:session" as CliSessionKey, id: "technical", auto: true,
      verdict: { verdict: "non_chinese" as const, offerManual: true, decidedBy: "rule" as const },
    };
    await act(async () => { root.render(createElement(ReplyText, { source: "已完成。\n```sh\nnpm run build\n```", core })); });
    expect(fetchTranslation).not.toHaveBeenCalled();
    await act(async () => { root.render(createElement(ReplyText, { source, core, actions: true })); });
    expect(fetchTranslation).toHaveBeenCalledTimes(1);
    expect(shown()).toBe(source);
    expect(container.querySelector(".na-original")).toBeNull();
    await act(async () => finish(Response.json({ ...verdict, translation: null })));
    expect(container.querySelector(".na-reply-actions")?.textContent).toBe("复制");
  });

  it("hides the manual button when Jev/Core returns a chinese verdict and skips redundant requests for persisted verdicts", async () => {
    const fetchTranslation = vi.fn<typeof fetch>();
    fetchTranslation.mockResolvedValueOnce(Response.json({
      translation: null,
      verdict: "chinese",
      offerManual: false,
      decidedBy: "jev",
    }));
    vi.stubGlobal("fetch", fetchTranslation);

    const text = "示例句：The worker is updating the cache.";
    const autoCore = { key: "fixture:claude:session" as CliSessionKey, id: "jev-zh-1", auto: true };
    await act(async () => { root.render(createElement(ReplyText, { source: text, local: false, core: autoCore })); });
    expect(fetchTranslation).toHaveBeenCalledTimes(1);
    expect(container.querySelector("button")).toBeNull();

    const source = "示例句：The task has already finished.";
    const persistedCore = {
      key: "fixture:claude:session" as CliSessionKey,
      id: "jev-zh-2",
      auto: true,
      verdict: skipTagFor(source),
    };
    await act(async () => { root.render(createElement(ReplyText, { source, local: false, core: persistedCore })); });
    await advance(60_000);
    expect(fetchTranslation).toHaveBeenCalledTimes(1);
    expect(container.querySelector("button")).toBeNull();
    fetchTranslation.mockResolvedValueOnce(Response.json({ translation: "检查日志。" }));
    await act(async () => { root.render(createElement(ReplyText, { source: "Check the logs.", core: persistedCore })); });
    expect(fetchTranslation).toHaveBeenCalledTimes(2);
    expect(shown()).toBe("检查日志。");
  });

  it("rechecks a provisional skip, honors Jev over a grammar guess and reloads after switching translation models", async () => {
    const source = "提示：Retry later.";
    const skip = skipTagFor(source);
    const core = {
      key: "fixture:codex:session" as CliSessionKey, id: "retry", auto: true,
      verdict: { ...skip, decidedBy: "rule" as const, retryAt: Date.now() + 4_000 },
    };
    const approved = { ...skip, decision: "translate", verdict: "non_chinese", offerManual: true };
    const fetchTranslation = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(Response.json({ ...approved, translation: "提示：稍后重试。" }))
      .mockResolvedValueOnce(Response.json({ ...approved, translation: "提示：请稍后再试。" }));
    vi.stubGlobal("fetch", fetchTranslation);
    await act(async () => { root.render(createElement(ReplyText, { source, core })); });
    await advance(3_999);
    expect(fetchTranslation).not.toHaveBeenCalled();
    expect(shown()).toBe(source);
    expect(button()).toBe("");
    await advance(1);
    expect(shown()).toBe("提示：稍后重试。");
    await advance(60_000);
    expect(fetchTranslation).toHaveBeenCalledTimes(1);
    await act(async () => { root.render(createElement(ReplyText, { source, core: { ...core, generation: 2 } })); });
    expect(fetchTranslation).toHaveBeenCalledTimes(2);
    expect(shown()).toBe("提示：请稍后再试。");
  });

  it("drops expired fallback translations when Jev decides to skip and never reuses a legacy rule tag", async () => {
    const source = "检查完毕。Hook failed";
    const skip = skipTagFor(source);
    const core = {
      key: "fixture:claude:session" as CliSessionKey, id: "fallback", auto: true,
      verdict: { verdict: "chinese" as const, offerManual: false, decidedBy: "rule" as const },
    };
    const fetchTranslation = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(Response.json({ ...skip, decision: "translate", verdict: "non_chinese", decidedBy: "rule",
        translation: "检查完毕。Hook 失败", retryAt: Date.now() + 4_000 }))
      .mockResolvedValueOnce(Response.json({ ...skip, translation: null }));
    vi.stubGlobal("fetch", fetchTranslation);
    await act(async () => { root.render(createElement(ReplyText, { source, core })); });
    expect(shown()).toBe("检查完毕。Hook 失败");
    await advance(4_000);
    expect(shown()).toBe(source);
    expect(button()).toBe("");
    await advance(60_000);
    expect(fetchTranslation).toHaveBeenCalledTimes(2);
  });

  it("marks settled streaming blocks translatable while leaving the active tail pending", () => {
    const settled = translatableCliReplies([
      { kind: "user", id: "u1", ts: 1, text: "fix" },
      { kind: "assistant", id: "a1", ts: 2, text: "Checking files." },
      { kind: "tool", id: "t1", ts: 3, name: "Read", input: "a.ts", status: "running" },
      { kind: "assistant", id: "a2", ts: 4, text: "Streaming tail..." },
    ], true);
    expect([...settled]).toEqual(["a1"]);

    const explicitFinal = translatableCliReplies([
      { kind: "user", id: "u1", ts: 1, text: "fix" },
      { kind: "assistant", id: "a1", ts: 2, text: "All done.", replyPhase: "final" },
    ], true);
    expect([...explicitFinal]).toEqual(["a1"]);

    const waiting = translatableCliReplies([
      { kind: "user", id: "u1", ts: 1, text: "fix" },
      { kind: "assistant", id: "a1", ts: 2, text: "Should I proceed?" },
    ], false);
    expect([...waiting]).toEqual(["a1"]);
  });
});

describe("ReplyText Chinese reading", () => {
  it("keeps one footer outside the annotated body and reanchors the quote in both languages", async () => {
    const source = "Please check Widget again.";
    const supplied = "请检查 Widget。";
    const start = supplied.indexOf("Widget");
    const note = {
      id: "n1", message: "a1", num: 1, quote: "Widget", body: "检查版本", start, end: start + 6,
      context: noteContext(supplied, start, start + 6),
    };
    const missing = { ...note, id: "n2", num: 2, quote: "查看中文" };
    const bounds = vi.spyOn(window.Range.prototype, "getBoundingClientRect").mockImplementation(function (this: Range) {
      return new DOMRect(this.startOffset, 20, 30, 10);
    });
    try {
      await act(async () => { root.render(createElement(ReplyText, {
        source, supplied, actions: true, onBranch: vi.fn(), execution: createElement("button", null, "执行详情"),
        after: createElement("aside", null, "交付物"),
        wrapContent: children => createElement(AnnotatedMessage, { id: "a1", notes: [note, missing], onNotes: vi.fn(), children }),
      })); });
      const footer = container.querySelector(".na-reply-actions")!;
      expect(footer.previousElementSibling?.textContent).toBe("交付物");
      expect([...footer.querySelectorAll("button")].map(b => b.textContent)).toEqual(["查看原文", "复制", "分支", "执行详情"]);
      const pin = () => container.querySelector<HTMLElement>(".na-ann-badge")!;
      for (const text of [supplied, source, supplied]) {
        if (shown() !== text) await act(async () => { footer.querySelector("button")!.click(); });
        expect(shown()).toBe(text);
        expect(container.querySelectorAll(".na-ann-badge")).toHaveLength(1);
        expect(pin().style.left).toBe(`${text.indexOf("Widget") + 30}px`);
      }
      const input = () => document.querySelector<HTMLInputElement>(".na-note-input");
      await act(async () => pin().click());
      await act(async () => input()!.click());
      expect(input()?.value).toBe(note.body);
      await act(async () => container.click());
      expect(input()).toBeNull();
      await act(async () => pin().click());
      expect(input()?.value).toBe(note.body);
      await act(async () => pin().click());
      expect(input()).toBeNull();
    } finally { bounds.mockRestore(); }
  });

  it("waits for a click by default even when the browser translator is available", async () => {
    install("available");
    await render(ENGLISH);
    await advance(STABLE_MS + 10);
    expect(shown()).toBe(ENGLISH);
    expect(create).not.toHaveBeenCalled();
    expect(translate).not.toHaveBeenCalled();
    expect(button()).toContain("翻译成中文");
    await act(async () => { container.querySelector("button")!.click(); });
    await advance(0);
    expect(create).toHaveBeenCalledTimes(1);
    expect(translate).toHaveBeenCalledTimes(1);
    expect(shown()).toBe(zh(ENGLISH));
    expect(button()).toContain("查看原文");
    await act(async () => { container.querySelector("button")!.click(); });
    expect(shown()).toBe(ENGLISH);
    expect(button()).toContain("查看中文");
    await act(async () => { container.querySelector("button")!.click(); });
    expect(shown()).toBe(zh(ENGLISH));

    // Reopening waits for a click, then serves the cached translation without re-translating.
    await act(async () => root.unmount());
    root = createRoot(container);
    await render(ENGLISH);
    await advance(0);
    expect(shown()).toBe(ENGLISH);
    expect(button()).toContain("翻译成中文");
    await act(async () => { container.querySelector("button")!.click(); });
    expect(shown()).toBe(zh(ENGLISH));
    expect(translate).toHaveBeenCalledTimes(1);
  });

  it("translates automatically when localAuto is enabled and offers the original", async () => {
    install("available");
    await render(ENGLISH, undefined, true);
    expect(shown()).toBe(ENGLISH);
    expect(translate).not.toHaveBeenCalled();
    await advance(STABLE_MS + 10);
    expect(shown()).toBe(zh(ENGLISH));
    expect(button()).toContain("查看原文");
    await act(async () => { container.querySelector("button")!.click(); });
    expect(shown()).toBe(ENGLISH);
    expect(button()).toContain("查看中文");
    await act(async () => { container.querySelector("button")!.click(); });
    expect(shown()).toBe(zh(ENGLISH));
  });

  it("also auto-translates when localAuto is enabled and the older API reports readily", async () => {
    install("readily");
    await render(ENGLISH, undefined, true);
    await advance(STABLE_MS + 10);
    expect(shown()).toBe(zh(ENGLISH));
  });

  it("waits for the user when a language pack must be downloaded", async () => {
    install("downloadable");
    await render(ENGLISH, undefined, true);
    await advance(STABLE_MS + 10);
    expect(shown()).toBe(ENGLISH);
    expect(create).not.toHaveBeenCalled();
    expect(button()).toContain("翻译成中文");
    await act(async () => { container.querySelector("button")!.click(); });
    await advance(0);
    expect(create).toHaveBeenCalledTimes(1);
    expect(shown()).toBe(zh(ENGLISH));
  });

  it("leaves the original alone, with no control, when translation is unavailable or absent", async () => {
    install("unavailable");
    await render(ENGLISH);
    await advance(STABLE_MS + 10);
    expect(shown()).toBe(ENGLISH);
    expect(container.querySelector("button")).toBeNull();
    expect(create).not.toHaveBeenCalled();
    delete (window as unknown as { Translator?: unknown }).Translator;
    await render(`${ENGLISH} Again.`);
    await advance(STABLE_MS + 10);
    expect(container.querySelector("button")).toBeNull();
  });

  it("offers a retry when translating fails and recovers on retry", async () => {
    install("available");
    translate.mockRejectedValueOnce(new Error("boom"));
    await render(ENGLISH);
    await advance(0);
    expect(button()).toContain("翻译成中文");
    await act(async () => { container.querySelector("button")!.click(); });
    await advance(0);
    expect(shown()).toBe(ENGLISH);
    expect(button()).toContain("重试翻译");
    await act(async () => { container.querySelector("button")!.click(); });
    await advance(0);
    expect(shown()).toBe(zh(ENGLISH));
  });

  it("sends only prose to the translator and keeps code, commands and links byte-identical", async () => {
    install("available");
    const source = [
      "Run `npm run build` first, then open https://example.com/docs in the browser.",
      "",
      "```bash",
      "echo hello world from the shell",
      "```",
      "",
      "- Edit src/app/main.ts and read [the guide](https://example.com/guide) carefully.",
    ].join("\n");
    await render(source);
    await advance(0);
    await act(async () => { container.querySelector("button")!.click(); });
    await advance(0);
    const sent = translate.mock.calls.map((call) => call[0]);
    expect(sent.join("\n")).not.toMatch(/npm run build|example\.com|echo hello|main\.ts/);
    const text = shown()!;
    for (const kept of ["`npm run build`", "https://example.com/docs", "```bash\necho hello world from the shell\n```", "src/app/main.ts", "](https://example.com/guide)", "- "]) expect(text).toContain(kept);
    expect(text).toContain(zh("first, then open"));
  });

  it("does not translate Chinese replies", async () => {
    install("available");
    await render("请重启服务器，然后再检查一次日志。");
    await advance(STABLE_MS + 10);
    expect(availability).not.toHaveBeenCalled();
    expect(container.querySelector("button")).toBeNull();
  });

  it("uses supplied review translations without calling the translator", async () => {
    install("available");
    await render(ENGLISH, "已提供的译文");
    await advance(STABLE_MS + 10);
    expect(shown()).toBe("已提供的译文");
    expect(translate).not.toHaveBeenCalled();
    expect(availability).not.toHaveBeenCalled();
  });

  it("does not translate streaming text until it stops changing when localAuto is enabled", async () => {
    install("available");
    await render("Please restart the server", undefined, true);
    await advance(STABLE_MS - 300);
    await render("Please restart the server and check", undefined, true);
    await advance(STABLE_MS - 300);
    await render(ENGLISH, undefined, true);
    await advance(STABLE_MS - 300);
    expect(translate).not.toHaveBeenCalled();
    expect(shown()).toBe(ENGLISH);
    await advance(400);
    expect(translate).toHaveBeenCalledTimes(1);
    expect(translate.mock.calls[0][0]).toBe(ENGLISH);
    expect(shown()).toBe(zh(ENGLISH));
  });

  it("serves a cached translation without translating again, including after the in-memory copy is gone", async () => {
    install("available");
    await render(ENGLISH, undefined, true);
    await advance(STABLE_MS + 10);
    expect(translate).toHaveBeenCalledTimes(1);

    await act(async () => root.unmount());
    root = createRoot(container);
    await render(ENGLISH, undefined, true);
    expect(shown()).toBe(zh(ENGLISH));
    await advance(STABLE_MS + 10);
    expect(translate).toHaveBeenCalledTimes(1);

    // a page reload keeps sessionStorage but loses module memory
    const keyName = Object.keys(window.sessionStorage).find((key) => key.startsWith("nexbot.cli-reply-zh."))!;
    const saved = window.sessionStorage.getItem(keyName)!;
    expect(saved).toContain("[中]");
    await act(async () => root.unmount());
    root = createRoot(container);
    resetReplyTranslations();
    window.sessionStorage.setItem(keyName, saved);
    await render(ENGLISH, undefined, true);
    expect(shown()).toBe(zh(ENGLISH));
    expect(translate).toHaveBeenCalledTimes(1);
  });
});
