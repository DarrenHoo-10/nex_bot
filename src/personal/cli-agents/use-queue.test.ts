// @vitest-environment happy-dom
// The transcript's queued-message controls, and the separate composer flow for
// editing and resending a message that was already delivered.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Composer, type ComposerProps } from "./Composer";
import { EDIT_WINDOW_MS, editableMessages } from "./TranscriptView";
import { extractRestoredAttachments } from "./composer-additions";
import { session } from "./fixtures";
import { CliApiError, type CliQueueEntry } from "./api";
import { QueuedMessage, type QueuedMessageProps } from "./QueuedMessage";

let root: Root;
let container: HTMLDivElement;

const flush = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
const area = () => container.querySelector<HTMLTextAreaElement>('textarea[aria-label="发送给 Agent 的消息"]')!;
const queueBox = () => container.querySelector<HTMLTextAreaElement>("textarea[aria-label=编辑排队消息]")!;
const sendButton = () => container.querySelector<HTMLButtonElement>("button[aria-label=发送]")!;
const buttons = (label: string) => [...container.querySelectorAll("button")].filter((b) => b.getAttribute("aria-label") === label || b.textContent?.trim() === label);
const entry = (over: Partial<CliQueueEntry> = {}): CliQueueEntry => ({
  id: "e1", seq: 1, text: "排队的消息", status: "pending", version: 3, createdAt: 1, updatedAt: 1, ...over,
});
const showQueued = (props: Partial<QueuedMessageProps>) => act(async () => {
  root.render(createElement(QueuedMessage, { entry: entry(), engine: "claude", ...props }));
});
const clickAction = (label: string) => act(async () => { buttons(label)[0].click(); });
const changeQueueDraft = (value: string) => act(async () => {
  const box = queueBox();
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(box, value);
  box.dispatchEvent(new Event("input", { bubbles: true }));
});

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const running = session({ nativeId: "live1", state: "running" });

async function show(props: Partial<ComposerProps>) {
  await act(async () => {
    root.render(createElement(Composer, {
      session: running,
      onSend: async () => ({}),
      onInterrupt: async () => ({}),
      ...props,
    }));
  });
  await flush();
}

describe("a queued message in the transcript", () => {
  const actions = () => ({ onEdit: vi.fn(async () => {}), onWithdraw: vi.fn(async () => {}), onSteer: vi.fn(async () => {}), steerLabel: "取消提问并引导" });

  it("offers the supplied steer action and pencil; withdraw is inside the editor", async () => {
    const props = actions();
    await showQueued(props);
    expect(container.textContent).toContain(entry().text);
    expect(container.textContent).toContain("排队中");
    expect(buttons("撤销排队")).toHaveLength(0);
    await clickAction(props.steerLabel);
    expect(props.onSteer).toHaveBeenCalledWith("e1", 3);
    await clickAction("编辑排队消息");
    expect(queueBox().value).toBe(entry().text);
    await clickAction("撤销排队");
    expect(props.onWithdraw).toHaveBeenCalledWith("e1", 3);
    expect(props.onEdit).not.toHaveBeenCalled();
  });

  it("discards a canceled edit and prevents saving an empty replacement", async () => {
    const props = actions();
    await showQueued(props);
    await clickAction("编辑排队消息");
    await changeQueueDraft("   ");
    expect(buttons("保存修改")[0].disabled).toBe(true);
    await clickAction("取消修改");
    expect(queueBox()).toBeNull();
    await clickAction("编辑排队消息");
    expect(queueBox().value).toBe(entry().text);
    expect(props.onEdit).not.toHaveBeenCalled();
    expect(props.onWithdraw).not.toHaveBeenCalled();
  });

  it("retains a failed save for retry and sends the edited text with its original version", async () => {
    const props = actions();
    props.onEdit.mockRejectedValueOnce(new CliApiError("保存失败"));
    await showQueued({ ...props, entry: entry({ status: "failed" }) });
    expect(container.textContent).toContain("发送失败");
    expect(buttons(props.steerLabel)).toHaveLength(0);
    await clickAction("编辑排队消息");
    await changeQueueDraft("改好的排队内容");
    await clickAction("保存修改");
    expect(container.querySelector("[role=alert]")?.textContent).toBe("保存失败");
    expect(queueBox().value).toBe("改好的排队内容");
    await clickAction("保存修改");
    expect(props.onEdit.mock.calls).toEqual([["e1", 3, "改好的排队内容"], ["e1", 3, "改好的排队内容"]]);
    expect(queueBox()).toBeNull();
  });

  it.each([["claimed", "投递中"], ["uncertain", "待确认"]] as const)("marks %s entries without offering mutations", async (status, label) => {
    await showQueued({ ...actions(), entry: entry({ status }) });
    expect(container.textContent).toContain(label);
    expect(container.querySelector("button")).toBeNull();
  });

  it("distinguishes a blocked Codex composer from an uncertain receipt", async () => {
    const props = { ...actions(), engine: "codex" };
    await showQueued({ ...props, entry: entry({ status: "failed", errorCode: "read_only", errorMessage: "Codex 输入框可能有草稿" }) });
    expect(container.querySelector("output")?.textContent).toBe("Codex 输入框可能有草稿");
    expect(buttons("编辑排队消息")).toHaveLength(1);
    await showQueued({ ...props, entry: entry({ status: "uncertain" }) });
    expect(container.querySelector("output")?.textContent).toBe("Codex 投递待确认，请勿重复发送");
    expect(container.querySelector("button")).toBeNull();
  });

  it("keeps the draft copyable but not writable if delivery wins the edit race", async () => {
    const props = actions();
    await showQueued(props);
    await clickAction("编辑排队消息");
    await changeQueueDraft("尚未保存的修改");
    await showQueued({ ...props, entry: entry({ status: "sent", version: 4 }) });
    expect(queueBox().value).toBe("尚未保存的修改");
    expect(queueBox().readOnly).toBe(true);
    expect(buttons("保存修改")[0].disabled).toBe(true);
    expect(buttons("撤销排队")).toHaveLength(0);
    expect(container.querySelector("[role=status]")?.textContent).toContain("草稿仍可复制");
    await clickAction("关闭");
    expect(queueBox()).toBeNull();
    expect(props.onEdit).not.toHaveBeenCalled();
  });
});

describe("edit-and-resend", () => {
  it("puts the words back like a plain draft and sends them at once, not into the queue", async () => {
    const onSend = vi.fn(async (_text: string) => ({}));
    await show({ onSend, revision: { messageId: "u9", text: "原来的问题" } });
    expect(area().value).toBe("原来的问题");
    // no banner, no cancel button, no queue/steer choice for a resend
    expect(container.querySelector(".na-revising")).toBeNull();
    expect(buttons("取消编辑重发")).toHaveLength(0);
    expect(container.querySelector("[role=radiogroup]")).toBeNull();
    await act(async () => { sendButton().click(); });
    expect(onSend).toHaveBeenCalledWith("原来的问题");
  });

  it("emptying the box drops the edit", async () => {
    const onCancelRevision = vi.fn();
    await show({ onCancelRevision, revision: { messageId: "u9", text: "原来的问题" } });
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(area(), "");
      area().dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(onCancelRevision).toHaveBeenCalled();
  });

  it("restores clean text plus image/file attachments when editing a recorded message and resends them", async () => {
    const onSend = vi.fn(async (_text: string) => ({}));
    const raw = [
      "请看这个报错截图",
      "![screenshot.png](/api/cli-agents/images/11111111-1111-4111-8111-111111111111)",
      "附件：notes.txt\n/tmp/notes.txt",
    ].join("\n\n");
    const extracted = extractRestoredAttachments(raw);
    expect(extracted.body).toBe("请看这个报错截图");
    expect(extracted.attachments).toHaveLength(2);

    await show({ onSend, revision: { messageId: "u10", text: raw } });
    expect(area().value).toBe("请看这个报错截图");
    expect(buttons("查看图片 screenshot.png")).toHaveLength(1);
    expect(container.textContent).toContain("notes.txt");

    await act(async () => { sendButton().click(); });
    expect(onSend).toHaveBeenCalledTimes(1);
    const sentText = String(onSend.mock.calls[0]?.[0] ?? "");
    expect(sentText).toContain("请看这个报错截图");
    expect(sentText).toContain("/api/cli-agents/images/11111111-1111-4111-8111-111111111111");
    expect(sentText).toContain("附件：notes.txt\n/tmp/notes.txt");
  });

  it("allows editing the latest user message while active or within 20s even after assistant output begins", () => {
    expect(EDIT_WINDOW_MS).toBe(20_000);
    const blocks = [
      { kind: "user" as const, id: "u1", item: { kind: "user" as const, id: "u1", ts: 1000, text: "older" } },
      { kind: "user" as const, id: "u2", item: { kind: "user" as const, id: "u2", ts: 50_000, text: "latest" } },
      { kind: "assistant" as const, id: "a1", item: { kind: "assistant" as const, id: "a1", ts: 52_000, text: "working..." } },
    ];
    // Active turn stays editable even past 20s and after assistant output started.
    expect([...editableMessages(blocks, 90_000, true).ids]).toEqual(["u2"]);
    // Idle within 20s is still editable with expiry timer.
    const within = editableMessages(blocks, 65_000, false);
    expect([...within.ids]).toEqual(["u2"]);
    expect(within.next).toBe(70_000);
    // Idle past 20s is no longer editable.
    expect([...editableMessages(blocks, 70_001, false).ids]).toEqual([]);
  });
});
