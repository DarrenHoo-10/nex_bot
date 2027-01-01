// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliRequestView } from "../../../shared/cli-agents";
import { CliApiError } from "./api";
import { device, permissionRequest, questionRequest, session } from "./fixtures";
import { RequestCard } from "./RequestCard";
import { CliStream, type SocketLike } from "./stream";

const fixture = vi.hoisted(() => ({
  fetchSnapshot: vi.fn(),
  fetchItems: vi.fn(),
  answerRequest: vi.fn(),
  forkSession: vi.fn(),
  branchSession: vi.fn(),
  startSession: vi.fn(),
  fetchSupervision: vi.fn(),
  saveSupervision: vi.fn(),
}));

vi.mock("./api", async (importOriginal) => ({ ...(await importOriginal<typeof import("./api")>()), ...fixture }));
vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    cols = 100;
    rows = 30;
    options = {};
    modes = { applicationCursorKeysMode: false };
    unicode = { activeVersion: "6" };
    loadAddon() {}
    open() {}
    onData() { return { dispose() {} }; }
    onBinary() { return { dispose() {} }; }
    onSelectionChange() { return { dispose() {} }; }
    attachCustomKeyEventHandler() {}
    hasSelection() { return false; }
    getSelection() { return ""; }
    clearSelection() {}
    selectAll() {}
    paste() {}
    write(_data: Uint8Array, done?: () => void) { done?.(); }
    reset() {}
    resize() {}
    focus() {}
    dispose() {}
  },
}));
vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { proposeDimensions() { return { cols: 120, rows: 40 }; } fit() {} } }));
vi.mock("@xterm/addon-unicode-graphemes", () => ({ UnicodeGraphemesAddon: class {} }));
vi.mock("@xterm/addon-search", () => ({
  SearchAddon: class {
    onDidChangeResults() { return { dispose() {} }; }
    findNext() { return false; }
    findPrevious() { return false; }
    clearDecorations() {}
  },
}));
vi.mock("@xterm/addon-web-links", () => ({ WebLinksAddon: class {} }));
vi.mock("@xterm/addon-clipboard", () => ({ ClipboardAddon: class {} }));
vi.mock("@xterm/xterm/css/xterm.css", () => ({}));

import { CliAgentsWorkspace } from "./CliAgentsWorkspace";

class FakeSocket implements SocketLike {
  binaryType = "blob";
  readyState = 0;
  onopen: SocketLike["onopen"] = null;
  onmessage: SocketLike["onmessage"] = null;
  onclose: SocketLike["onclose"] = null;
  onerror: SocketLike["onerror"] = null;
  send() {}
  close() {}
  open() { this.readyState = 1; this.onopen?.({}); }
  push(message: unknown) { this.onmessage?.({ data: JSON.stringify(message) }); }
}

const KEY = "dev1:claude:s1";
let root: Root;
let container: HTMLDivElement;
let socket: FakeSocket;
let stream: CliStream;

const flush = () => act(async () => {
  if (vi.isFakeTimers()) await vi.advanceTimersByTimeAsync(0);
  else await new Promise((resolve) => setTimeout(resolve, 0));
});
const click = (element: Element | null) => act(async () => { (element as HTMLElement).click(); });
const button = (label: string) => [...container.querySelectorAll("button")].find((entry) => entry.textContent?.trim() === label || entry.getAttribute("aria-label") === label) ?? null;
const disabled = (label: string) => button(label)!.matches(':disabled, [aria-disabled="true"]');
const push = (message: unknown) => act(async () => { socket.push(message); });
// Approval controls unlock 500 ms after a card becomes visible, including after a restore.
const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
// The stream's initial attention snapshot completes pending-request reconciliation.
const syncAttention = () => push({ type: "attention", sessions: [], needsYou: 0, unread: 0 });

interface Rows { devices: ReturnType<typeof device>[]; sessions: ReturnType<typeof session>[]; requests?: CliRequestView[] }

async function open(rows: Rows = { devices: [device()], sessions: [session()] }, extra: Record<string, unknown> = {}) {
  fixture.fetchSnapshot.mockResolvedValue({ teams: [], ...rows });
  localStorage.setItem("nexbot.cliSelected", KEY);
  await act(async () => {
    root.render(createElement(CliAgentsWorkspace, { sidebar: null, dark: false, collapsed: false, onSwitchMode: () => {}, stream, ...extra }));
  });
  await flush();
  await act(async () => { socket.open(); });
  await syncAttention();
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new Error("Offline fixture")));
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} unobserve() {} });
  localStorage.clear();
  localStorage.setItem("nexagent.timeSort", "0");
  for (const mock of Object.values(fixture)) mock.mockReset();
  fixture.fetchItems.mockResolvedValue({ items: [], more: false });
  fixture.answerRequest.mockResolvedValue({ outcome: "answered" });
  socket = new FakeSocket();
  stream = new CliStream({ url: "ws://test", createSocket: () => socket });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("request cards in the workspace", () => {
  beforeEach(() => { vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] }); });
  afterEach(() => { vi.useRealTimers(); });

  const queuedRequests = () => [
    permissionRequest({ id: "r1" }),
    permissionRequest({ id: "r2", tool: "Edit", summary: "a.ts", detail: JSON.stringify({ file_path: "a.ts", old_string: "before", new_string: "after" }) }),
  ];

  it.each(["desktop", "phone"])("requires one explicit choice for a session message on %s", async layout => {
    const media = window.matchMedia.bind(window);
    const match = vi.spyOn(window, "matchMedia").mockImplementation(query =>
      media(query === "(max-width: 720px)" && layout === "phone" ? "(min-width: 0px)" : query));
    const view = permissionRequest({
      tool: "nexbot:message:confirm", summary: "发给乙", always: true,
      detail: "来源：甲 (wb-a)\n目标：乙 (wb-b)\n\n  <b>原文</b>\n" + "文".repeat(1900) + "\n末行  ",
    });
    try {
      await act(async () => root.render(createElement(RequestCard, {
        record: { view, closed: false }, now: Date.now(), onAnswer: fixture.answerRequest, onMinimize: vi.fn(),
        sheetContext: { who: "甲", fullViewport: layout === "phone" },
      })));
      const card = container.querySelector('[role="dialog"]')!;
      expect(card.textContent).toContain("发送会话消息");
      expect(card.textContent).toContain(view.summary);
      expect(card.textContent).not.toContain(view.tool);
      expect(card.querySelector(".na-message-confirm-text")?.textContent).toBe(view.detail);
      expect(card.querySelector("details, .na-sheet-code, .na-sheet-diff-wrap, .na-message-confirm-text b")).toBeNull();
      expect([...card.querySelectorAll("button")].map(el => el.textContent).filter(Boolean)).toEqual(["拒绝", "同意发送"]);
      await act(async () => { document.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })); });
      expect(fixture.answerRequest).not.toHaveBeenCalled();
      const allow = layout === "desktop";
      await click(button(allow ? "同意发送" : "拒绝"));
      expect(fixture.answerRequest).toHaveBeenCalledExactlyOnceWith(view.id, allow ? "allow" : "deny", undefined, undefined);
    } finally { match.mockRestore(); }
  });

  it("does not permit sending based on a target summary alone", async () => {
    await open();
    const view = permissionRequest({ tool: "nexbot:message:confirm", summary: "发给乙", always: true });
    await push({ type: "requests", key: KEY, requests: [view] });
    expect(container.querySelector(".cli-request")?.textContent).toContain("未收到完整消息");
    expect(button("拒绝")).not.toBeNull();
    expect(button("同意发送")).toBeNull();
    expect(button("本会话总是允许")).toBeNull();
    expect(button("先聊两句")).toBeNull();
    const detail = "甲 (wb-a) → 乙 (wb-b)\n\n正文";
    await push({ type: "requests", key: KEY, requests: [{ ...view, detail }] });
    expect(container.querySelector(".na-message-confirm-text")?.textContent).toBe(detail);
    expect(button("同意发送")).not.toBeNull();
    expect(button("本会话总是允许")).toBeNull();
  });

  it.each([true, false])("keeps the approval card in chat and the waiting tag on its session row (sidebar list: %s)", async (sidebarList) => {
    await open({ devices: [device()], sessions: [session(), session({ nativeId: "other", title: "另一条会话", lastActivityAt: Date.now() })] }, { sidebarList });
    await click(container.querySelector('.cli-list button[aria-current="true"]'));
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    const card = container.querySelector(".cli-request")!;
    expect(card.textContent).toContain("Bash");
    expect(card.textContent).toContain("rm -rf build");
    expect(card.getAttribute("data-state")).toBe("pending");
    expect([...card.querySelectorAll(".conversation-action")].map((button) => [button.textContent, button.getAttribute("data-tone")]))
      .toEqual([["先聊两句", "dark"], ["拒绝", "dark"], ["允许", "light"]]);
    expect(container.querySelector(".na-workspace-status")).toBeNull();
    expect(container.querySelector('.cli-pane-head [data-tone="waiting"]')).toBeNull();
    expect(container.querySelector('.cli-list [aria-current="true"] .cli-waiting-tag')?.textContent).toBe("等你批准");
    const otherRow = container.querySelector('.cli-list [data-session-key="dev1:claude:other"]')!;
    expect(otherRow.querySelector(".cli-waiting-tag")).toBeNull();
  });

  it("takes the pending requests of the first HTTP read and shows strictly one pending card at a time", async () => {
    await open({ devices: [device()], sessions: [session()], requests: queuedRequests() });
    expect(container.querySelectorAll(".cli-request")).toHaveLength(1);
    expect(container.querySelector(".cli-request")?.textContent).toContain("rm -rf build");
    expect(container.querySelector(".na-island-queue-badge")?.textContent).toBe("待审 1 / 2");
    expect(container.querySelector(".cli-row .cli-waiting-tag")?.textContent).toBe("等你批准 2");
    expect(container.querySelector(".na-workspace-status")).toBeNull();
  });

  it("advances serially to the next queued card once the first is answered", async () => {
    await open({ devices: [device()], sessions: [session()], requests: queuedRequests() });
    expect(container.querySelectorAll(".cli-request")).toHaveLength(1);
    expect(container.querySelector(".cli-request")?.textContent).toContain("rm -rf build");

    await advance(500);
    await click(button("允许"));
    await flush();
    expect(fixture.answerRequest).toHaveBeenCalledWith("r1", "allow", undefined, undefined);

    const cards = [...container.querySelectorAll(".cli-request")];
    expect(cards).toHaveLength(1);
    expect(cards[0].textContent).toContain("Edit");
    expect(cards[0].textContent).toContain("a.ts");
    expect(cards[0].querySelector(".na-island-queue-badge")).toBeNull();
    expect([...cards[0].querySelectorAll(".conversation-action")].map((b) => b.textContent)).toEqual(["先聊两句", "拒绝", "允许"]);
  });

  it("replaces the pending list of a session without touching the others", async () => {
    const other = session({ nativeId: "s2", title: "写测试" });
    await open({ devices: [device()], sessions: [session(), other] });
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" }), permissionRequest({ id: "r2" })] });
    await push({ type: "requests", key: other.key, requests: [permissionRequest({ id: "r3", key: other.key })] });
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r2", summary: "pwd" })] });
    // A removed request gives way to the next one after the "elsewhere" notice.
    await advance(1_000);
    expect(container.querySelectorAll(".cli-request")).toHaveLength(1);
    expect(container.querySelector(".cli-request")?.textContent).toContain("pwd");
    expect([...container.querySelectorAll(".cli-device .cli-row .cli-waiting-tag")].map((entry) => entry.textContent)).toEqual(["等你批准", "等你批准"]);
  });

  it("marks a request handled in the terminal and does not bring it back", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    await push({ type: "request.resolved", key: KEY, id: "r1", by: "terminal" });
    const card = container.querySelector(".cli-request")!;
    expect(card.getAttribute("data-state")).toBe("terminal");
    expect(card.textContent).toContain("已在终端处理");
    expect(card.querySelector("button")).toBeNull();
    expect(container.querySelector(".cli-waiting-tag")).toBeNull();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    expect(container.querySelector(".cli-request")!.getAttribute("data-state")).toBe("terminal");
  });

  it("drops what was pending when the list is sent again", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    await advance(500);
    expect(disabled("允许")).toBe(false);
    await push({ type: "list", devices: [device()], sessions: [session()] });
    // A partial reconnect must lock the old card until attention is authoritative.
    expect(disabled("允许")).toBe(true);
    await syncAttention();
    expect(container.querySelector(".cli-request")).toBeNull();
    await advance(1_000);
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    expect(container.querySelectorAll(".cli-request")).toHaveLength(1);
  });

  it("answers allow and shows the card as allowed", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    await advance(500);
    await click(button("允许"));
    await flush();
    expect(fixture.answerRequest).toHaveBeenCalledWith("r1", "allow", undefined, undefined);
    const card = container.querySelector(".cli-request")!;
    expect(card.getAttribute("data-state")).toBe("allowed");
    expect(card.textContent).toContain("已允许");
    expect(container.querySelector(".cli-waiting-tag")).toBeNull();
    // Core's own request.resolved after the answer does not change what this page recorded
    await push({ type: "request.resolved", key: KEY, id: "r1", by: "nexbot" });
    expect(container.querySelector(".cli-request")!.getAttribute("data-state")).toBe("allowed");
  });

  it("omits raw parameter details and allows for the rest of the session when the request offers it", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1", detail: JSON.stringify({ command: "rm -rf build" }, null, 2), always: true })] });
    const card = container.querySelector(".cli-request")!;
    expect(card.querySelector(".cli-request-detail")).toBeNull();
    await advance(500);
    await click(button("本会话总是允许"));
    await flush();
    expect(fixture.answerRequest).toHaveBeenCalledWith("r1", "allow", undefined, true);
    expect(container.querySelector(".cli-request")!.getAttribute("data-state")).toBe("always");
    expect(container.querySelector(".cli-request")!.textContent).toContain("本会话已允许");
  });

  it("offers no session-wide allow when the request does not", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    expect(button("本会话总是允许")).toBeNull();
    expect(container.querySelector(".cli-request-detail")).toBeNull();
  });

  it("discusses a permission without offering skip or a shortcut, then focuses the composer", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "p", always: true })] });
    expect(button("跳过")).toBeNull();
    expect(button("先聊两句")?.hasAttribute("data-key")).toBe(false);
    expect(button("本会话总是允许")?.hasAttribute("data-key")).toBe(false);
    expect(button("允许")?.getAttribute("data-key")).toBe("↩");
    await advance(500);
    await click(button("先聊两句"));
    await flush();
    expect(fixture.answerRequest).toHaveBeenCalledWith("p", "discuss", undefined, undefined);
    expect(document.activeElement).toBe(container.querySelector(".cli-composer textarea"));
  });

  it.each(["discuss", "skip"])("discards partial choices on %s without confirming a question", async decision => {
    await open();
    await push({ type: "requests", key: KEY, requests: [questionRequest({ id: "q" })] });
    await click(container.querySelector(".cli-request input"));
    expect(button("先聊两句")).not.toBeNull();
    expect(button("跳过")?.hasAttribute("data-key")).toBe(false);
    await advance(500);
    await click(button(decision === "skip" ? "跳过" : "先聊两句"));
    await flush();
    expect(fixture.answerRequest).toHaveBeenCalledWith("q", decision, undefined, undefined);
    expect(container.querySelector(".cli-request")?.getAttribute("data-state")).toBe("answered");
    expect(button("跳过")).toBeNull();
    if (decision === "discuss") expect(document.activeElement).toBe(container.querySelector(".cli-composer textarea"));
  });

  it("keeps Escape for minimizing and Enter for allowing once", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "p", always: true })] });
    const key = (name: string) => act(async () => { document.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true })); });
    await key("Escape");
    expect(fixture.answerRequest).not.toHaveBeenCalled();
    await click(container.querySelector(".na-request-minimized-pill"));
    await advance(500);
    await key("Enter");
    expect(fixture.answerRequest).toHaveBeenCalledWith("p", "allow", undefined, undefined);
  });

  it("answers deny", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    await advance(500);
    await click(button("拒绝"));
    await flush();
    expect(fixture.answerRequest).toHaveBeenCalledWith("r1", "deny", undefined, undefined);
    expect(container.querySelector(".cli-request")!.getAttribute("data-state")).toBe("denied");
  });

  it("dismisses the modal immediately while answerRequest is still in flight, then settles asynchronously", async () => {
    let resolveAnswer!: (value: { outcome: string }) => void;
    fixture.answerRequest.mockImplementationOnce(() => new Promise<{ outcome: string }>((resolve) => { resolveAnswer = resolve; }));
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    expect(container.querySelector(".na-request-modal-overlay")).not.toBeNull();
    await advance(500);
    await click(button("允许"));
    // Immediately closed without waiting for HTTP round trip.
    expect(container.querySelector(".na-request-modal-overlay")).toBeNull();
    expect(container.querySelector(".cli-request")!.getAttribute("data-state")).toBe("allowed");
    resolveAnswer({ outcome: "answered" });
    await flush();
    expect(container.querySelector(".cli-banner.cli-answer-error")).toBeNull();
  });

  it("shows an inline session banner (no modal popup) and minimizes the reopened card when Core refuses the answer", async () => {
    fixture.answerRequest.mockRejectedValueOnce(new CliApiError("x", "device_offline", 502));
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    await advance(500);
    await click(button("允许"));
    await flush();
    expect(container.querySelector(".na-request-modal-overlay")).toBeNull();
    expect(container.querySelector(".cli-banner.cli-answer-error[role=alert]")?.textContent).toContain("电脑离线");
    expect(container.querySelector(".na-request-minimized-pill")).not.toBeNull();
  });

  it("shows an inline session banner instead of a modal dialog when answer outcome is unknown", async () => {
    fixture.answerRequest.mockResolvedValueOnce({ outcome: "unknown" });
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    await advance(500);
    await click(button("允许"));
    await flush();
    expect(container.querySelector(".na-request-modal-overlay")).toBeNull();
    expect(container.querySelector(".cli-banner.cli-answer-error[role=alert]")?.textContent).toContain("未确认");
  });

  it("steps through multi-question cards one at a time, auto-advances on single choice, and lets the user go back", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [questionRequest({ id: "q1" })] });
    // Step 1 of 2: only the first question is live; moving on waits for an answer
    expect(container.querySelector(".na-island-q-step")?.textContent).toBe("1 / 2");
    expect(container.querySelector(".na-island-q-text")?.textContent).toBe("用哪个框架？");
    expect(disabled("上一题")).toBe(true);
    expect(button("提交")).toBeNull();
    expect(disabled("下一题")).toBe(true);
    expect(disabled("继续")).toBe(true);

    // Picking a single-choice preset shows the pick, then advances to Step 2 of 2
    const step1Inputs = [...container.querySelectorAll<HTMLInputElement>(".cli-request input")];
    await click(step1Inputs[1]); // Vue
    expect(container.querySelector(".na-island-q-step")?.textContent).toBe("1 / 2");
    expect(step1Inputs[1].checked).toBe(true);
    await advance(500);
    expect(container.querySelector(".na-island-q-step")?.textContent).toBe("2 / 2");
    expect(container.querySelector(".na-island-q-text")?.textContent).toBe("要哪些功能？");
    expect(disabled("上一题")).toBe(false);
    expect(disabled("提交")).toBe(true);

    // Going back preserves the previous answer and changing it auto-advances again
    await click(button("上一题"));
    expect(container.querySelector(".na-island-q-step")?.textContent).toBe("1 / 2");
    const backInputs = [...container.querySelectorAll<HTMLInputElement>(".cli-request input")];
    expect(backInputs[1].checked).toBe(true);
    await click(backInputs[0]); // React -> auto-advances back to step 2
    await advance(500);
    expect(container.querySelector(".na-island-q-step")?.textContent).toBe("2 / 2");

    // Step 2 is multi-select: select both checkboxes and submit
    const step2Inputs = [...container.querySelectorAll<HTMLInputElement>(".cli-request input")];
    await click(step2Inputs[0]); // 路由
    await click(step2Inputs[1]); // 测试
    expect(disabled("提交")).toBe(false);
    await click(button("提交"));
    await flush();
    expect(fixture.answerRequest).toHaveBeenCalledWith("q1", "allow", { "用哪个框架？": "React", "要哪些功能？": "路由, 测试" }, undefined);
    expect(container.querySelector(".cli-request")!.getAttribute("data-state")).toBe("answered");
  });

  it("hides '其他' when allowOther is false, renders direct input for 0-option questions, and allows skipping optional steps", async () => {
    await open();
    await push({
      type: "requests",
      key: KEY,
      requests: [
        questionRequest({
          id: "q-strict",
          questions: [
            { question: "严格单选？", options: [{ label: "是" }, { label: "否" }], allowOther: false },
            { question: "可选备注？", options: [], optional: true },
            { question: "必填文本？", options: [] },
          ],
        }),
      ],
    });
    expect(container.querySelector(".na-island-other-input")).toBeNull();
    await click(container.querySelectorAll<HTMLInputElement>(".cli-request input")[0]);
    await advance(500);
    // The primary action skips just this optional step. "跳过" dismisses the entire request.
    expect(container.querySelector(".na-island-q-step")?.textContent).toBe("2 / 3");
    expect(container.querySelector<HTMLInputElement>(".na-island-other-input")).not.toBeNull();
    expect(disabled("跳过本题")).toBe(false);
    await click(button("跳过本题"));
    expect(fixture.answerRequest).not.toHaveBeenCalled();
    // Step 3: required 0-option question
    expect(container.querySelector(".na-island-q-step")?.textContent).toBe("3 / 3");
    expect(disabled("提交")).toBe(true);
    const freeInput = container.querySelector<HTMLInputElement>(".na-island-other-input")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(freeInput, "完成");
      freeInput.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(disabled("提交")).toBe(false);
    await click(button("提交"));
    await flush();
    expect(fixture.answerRequest).toHaveBeenCalledWith("q-strict", "allow", { "严格单选？": "是", "必填文本？": "完成" }, undefined);
  });

  it("takes a typed answer from the last row of a single-choice question", async () => {
    await open();
    await push({
      type: "requests",
      key: KEY,
      requests: [
        questionRequest({
          id: "q-other",
          questions: [
            {
              question: "用哪个框架？",
              header: "框架",
              options: [
                { label: "React", description: "组件化" },
                { label: "Vue", description: "渐进式" },
              ],
            },
          ],
        }),
      ],
    });
    await advance(500);
    expect(disabled("提交")).toBe(true);
    const radios = [...container.querySelectorAll<HTMLInputElement>('.cli-request input[type="radio"]')];
    await click(radios[0]); // React, then typing replaces it
    const customInput = container.querySelector<HTMLInputElement>(".na-island-other-input")!;
    expect(customInput).not.toBeNull();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(customInput, "SolidJS");
      customInput.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(radios[0].checked).toBe(false);
    expect(disabled("提交")).toBe(false);
    await click(button("提交"));
    await flush();
    expect(fixture.answerRequest).toHaveBeenCalledWith("q-other", "allow", { "用哪个框架？": "SolidJS" }, undefined);
    expect(container.querySelector(".cli-request.is-resolved")?.getAttribute("data-state")).toBe("answered");
  });

  it("opens pending questions in a modal, puts '详情' outside long options, and preserves state across minimize/expand", async () => {
    const longOption = "全端统一：手机端在页面最底部显示三 Tab；桌面端把三 Tab 放在左侧栏并支持收起与展开";
    await open();
    await push({
      type: "requests",
      key: KEY,
      requests: [
        questionRequest({
          id: "q-modal",
          questions: [
            {
              question: "桌面端布局希望怎么处理？",
              options: [{ label: longOption }, { label: "保持不变" }],
            },
          ],
        }),
      ],
    });
    expect(container.querySelector(".na-request-modal-overlay")).not.toBeNull();
    const detailBtn = container.querySelector<HTMLButtonElement>(".na-island-detail-btn");
    expect(detailBtn).not.toBeNull();
    // Detail button sits outside the selectable option label.
    expect(detailBtn!.closest(".na-island-opt")).toBeNull();

    await click(detailBtn);
    const detailOverlay = container.querySelector(".na-request-detail-overlay")!;
    expect(detailOverlay).not.toBeNull();
    expect(detailOverlay.textContent).toContain(longOption);
    // Single close button in detail header.
    expect(detailOverlay.querySelectorAll('button[aria-label^="关闭"]')).toHaveLength(1);

    await advance(500);
    await click(button("选择此项"));
    expect(container.querySelector(".na-request-detail-overlay")).toBeNull();
    expect(container.querySelector<HTMLInputElement>(".cli-request input")!.checked).toBe(true);

    // Minimize modal to pill, then expand again: chosen option stays selected.
    await click(button("收起"));
    expect(container.querySelector(".na-request-modal-overlay")).toBeNull();
    const pill = container.querySelector<HTMLButtonElement>(".na-request-minimized-pill")!;
    expect(pill).not.toBeNull();
    await click(pill);
    expect(container.querySelector(".na-request-modal-overlay")).not.toBeNull();
    expect(container.querySelector<HTMLInputElement>(".cli-request input")!.checked).toBe(true);
  });

  it("offsets the request modal overlay below the pane header so the mobile back button stays clickable (U5)", async () => {
    await open();
    const head = container.querySelector<HTMLElement>("section.cli-pane > .cli-pane-head")!;
    vi.spyOn(head, "getBoundingClientRect").mockReturnValue({
      top: 0, left: 0, right: 390, bottom: 58, width: 390, height: 58, x: 0, y: 0, toJSON: () => ({}),
    });
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "p-top-offset" })] });
    const overlay = container.querySelector<HTMLElement>(".na-request-modal-overlay")!;
    expect(overlay).not.toBeNull();
    expect(overlay.style.getPropertyValue("--na-request-overlay-top")).toBe("58px");
    expect(head.querySelector(".cli-back")).not.toBeNull();
  });

  it("expires a card whose time ran out", async () => {
    vi.setSystemTime(10_000);
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1", expiresAt: 12_000 })] });
    expect(container.querySelector(".cli-request")!.getAttribute("data-state")).toBe("pending");
    await advance(8_000);
    expect(container.querySelector(".cli-request")!.getAttribute("data-state")).toBe("expired");
    expect(container.querySelector(".cli-waiting-tag")).toBeNull();
  });
});

describe("request notifications", () => {
  const shown: Array<{ title: string; options: NotificationOptions }> = [];
  beforeEach(() => {
    shown.length = 0;
    vi.stubGlobal("Notification", class {
      static permission = "granted";
      onclick: (() => void) | null = null;
      constructor(title: string, options: NotificationOptions) { shown.push({ title, options }); }
      close() {}
    });
    localStorage.setItem("nexbot.cliNotify", "1");
  });
  afterEach(() => { delete (document as { hidden?: boolean }).hidden; });

  it("notifies for a new request while the page is hidden, not for the ones already there", async () => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
    await open({ devices: [device()], sessions: [session()], requests: [permissionRequest({ id: "old" })] });
    expect(shown).toHaveLength(0);
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "old" }), permissionRequest({ id: "new", tool: "Edit", summary: "src/a.ts" })] });
    expect(shown).toHaveLength(1);
    expect(shown[0].title).toBe("修复登录");
    expect(shown[0].options.body).toBe("Edit src/a.ts");
    expect(shown[0].options.tag).toBe(KEY);
  });

  it("says a request once even when the session starts waiting with it", async () => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
    await open();
    await act(async () => {
      socket.push({ type: "list.delta", upserts: [session({ state: "waiting" })], removes: [] });
      socket.push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    });
    expect(shown.map((entry) => entry.options.body)).toEqual(["Bash rm -rf build"]);
    shown.length = 0;
    await push({ type: "list.delta", upserts: [session({ nativeId: "s2", title: "写测试", state: "waiting" })], removes: [] });
    expect(shown).toHaveLength(1);
  });

  it("stays quiet while the page is in front", async () => {
    await open();
    await push({ type: "requests", key: KEY, requests: [permissionRequest({ id: "r1" })] });
    expect(shown).toHaveLength(0);
  });
});

describe("session reply actions", () => {
  const bots = [{ id: "bot1", name: "财务" }, { id: "bot2", name: "日常" }];

  it("omits the 交给助手 button from the header even when assistants exist", async () => {
    await open(undefined, { bots });
    expect(button("交给助手")).toBeNull();
  });

  it("copies and forks a CLI session from the selected conclusion, with no actions on interim replies", async () => {
    fixture.fetchItems.mockResolvedValue({ more: false, items: [
      { id: "u1", kind: "user", ts: 1, text: "First task" },
      { id: "progress", kind: "assistant", ts: 2, text: "Working on the task" },
      { id: "a1", kind: "assistant", ts: 3, text: "Earlier conclusion" },
      { id: "u2", kind: "user", ts: 4, text: "Second task" },
      { id: "a2", kind: "assistant", ts: 5, text: "Later conclusion" },
    ] });
    fixture.branchSession.mockResolvedValue({ id: "wb-fork-1", version: 1 });
    fixture.startSession.mockResolvedValue({ key: "dev1:claude:s2" });
    const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    try {
      await open(undefined, { bots });
      expect(container.textContent).not.toContain("Working on the task");
      const [first, last] = container.querySelectorAll('[data-testid="cli-assistant"]');
      await click(first.querySelector('button[aria-label="执行详情"]'));
      const interim = container.querySelector(".na-execution")!;
      expect(interim.textContent).toContain("Working on the task");
      expect(interim.querySelector('button[title="复制"], button[title="分支到新会话"]')).toBeNull();
      expect(last.querySelector('button[title="复制"]')).not.toBeNull();
      const copy = first.querySelector(':scope > .na-reply-actions button[title="复制"], button[title="复制"]');
      const branch = first.querySelector(':scope > .na-reply-actions button[title="分支到新会话"], button[title="分支到新会话"]');
      expect(copy?.textContent).toBe("复制");
      expect(branch?.textContent).toBe("分支");
      await click(copy);
      expect(write).toHaveBeenCalledWith("Earlier conclusion");
      await click(branch);
      await flush();
      expect(fixture.branchSession).toHaveBeenCalledWith(KEY, "", expect.any(String));
      expect(fixture.startSession).toHaveBeenCalledWith("dev1", "claude", "D:\\work\\alpha", { parentId: "wb-fork-1", forkFrom: KEY });
      expect(fixture.forkSession).not.toHaveBeenCalled();
    } finally {
      write.mockRestore();
    }
  });

  it("dismisses the selection menu when the highlight clears and copies only the selected text", async () => {
    fixture.fetchItems.mockResolvedValue({ more: false, items: [
      { id: "a1", kind: "assistant", ts: 1, text: "Part of the reply" },
    ] });
    await open();
    await flush();
    const paragraph = container.querySelector('[data-testid="cli-assistant"] p')!;
    const selection = window.getSelection()!;
    const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    const menu = () => document.querySelector(".na-note-editor");
    const select = () => act(async () => {
      const range = document.createRange();
      range.setStart(paragraph.firstChild!, 0);
      range.setEnd(paragraph.firstChild!, 4);
      range.getBoundingClientRect = () => new DOMRect(10, 20, 30, 10);
      selection.addRange(range);
      paragraph.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));
    });
    try {
      await select();
      expect(menu()?.textContent).toContain("添加注释");
      await act(async () => {
        selection.removeAllRanges();
        document.dispatchEvent(new Event("selectionchange"));
      });
      expect(menu()).toBeNull();
      await select();
      await click([...menu()!.querySelectorAll("button")].find(button => button.textContent === "复制") ?? null);
      expect(write).toHaveBeenCalledWith("Part");
      expect(menu()).toBeNull();
    } finally {
      selection.removeAllRanges();
      write.mockRestore();
    }
  });

  it("shows the selection menu when a selection spans a clickable filename without opening the file", async () => {
    fixture.fetchItems.mockResolvedValue({ more: false, items: [
      { id: "a1", kind: "assistant", ts: 1, text: "已修改 `src/app.ts` 文件" },
    ] });
    await open();
    await act(async () => { await vi.dynamicImportSettled(); });
    const paragraph = container.querySelector('[data-testid="cli-assistant"] .markdown p')!;
    const fileRef = paragraph.querySelector<HTMLElement>(".file-ref")!;
    expect(fileRef).not.toBeNull();
    expect(fileRef.tagName).toBe("SPAN");
    expect(fileRef.getAttribute("role")).toBe("link");

    const selection = window.getSelection()!;
    const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    const menu = () => document.querySelector(".na-note-editor");
    try {
      await act(async () => {
        const range = document.createRange();
        range.selectNodeContents(paragraph);
        range.getBoundingClientRect = () => new DOMRect(10, 20, 140, 18);
        selection.removeAllRanges();
        selection.addRange(range);
        fileRef.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));
        fileRef.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
      });
      expect(menu()?.textContent).toContain("添加注释");
      expect(container.querySelector(".na-file")).toBeNull();
      await click([...menu()!.querySelectorAll("button")].find(button => button.textContent === "复制") ?? null);
      expect(write).toHaveBeenCalledWith("已修改 src/app.ts 文件");
      expect(menu()).toBeNull();
    } finally {
      selection.removeAllRanges();
      write.mockRestore();
    }
  });
});

describe("workspace header", () => {
  it("omits device breadcrumbs and the supervision gear", async () => {
    await open();
    expect(button("自动处理设置")).toBeNull();
    expect(container.querySelector(".na-breadcrumb")).toBeNull();
  });
});
