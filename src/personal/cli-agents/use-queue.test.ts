// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RegenerationEditor } from "./SentMessageActions";
import { extractRestoredAttachments } from "./composer-additions";
import { CliApiError, type CliQueueEntry } from "./api";
import { QueueTray, type QueueTrayProps } from "./QueuedMessage";
import { isOutgoingQueueEntry, isVisibleQueueEntry } from "./use-queue";
import { useQueueTranscript } from "./queue-transcript";
import { useCliRequests } from "./use-requests";
import { CliStream } from "./stream";
import { questionRequest } from "./fixtures";
import * as api from "./api";

let root: Root;
let container: HTMLDivElement;

const queueBox = () => container.querySelector<HTMLTextAreaElement>("textarea[aria-label=编辑排队消息]")!;
const buttons = (label: string) => [...document.querySelectorAll("button")].filter((b) => b.getAttribute("aria-label") === label || b.textContent?.trim() === label);
const entry = (over: Partial<CliQueueEntry> = {}): CliQueueEntry => ({
  id: "e1", seq: 1, text: "排队的消息", status: "pending", version: 3, createdAt: 1, updatedAt: 1, ...over,
});
const showQueued = (props: Partial<QueueTrayProps> & { entry?: CliQueueEntry }) => act(async () => {
  const { entry: single, entries, ...rest } = props;
  root.render(createElement(QueueTray, { entries: entries ?? [single ?? entry()], engine: "claude", ...rest }));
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

it("keeps a reissued question open when a late HTTP error and the socket update share a render", async () => {
  const key = "d1:codex:s1", id = "codex-ask:s1:original";
  const stream = new CliStream();
  const subscription = vi.spyOn(stream, "on");
  const card = questionRequest({ key, id, tool: "request_user_input_async", createdAt: 1, expiresAt: Date.now() + 60_000 });
  let requests: ReturnType<typeof useCliRequests>;
  function Cards() {
    requests = useCliRequests(stream);
    return createElement("output", null, requests.store.get(key)?.[0]?.closed ? "closed" : "open");
  }
  const apiCall = vi.spyOn(api, "answerRequest").mockRejectedValueOnce(new CliApiError("待确认", "unknown"));
  try {
    await act(async () => root.render(createElement(Cards)));
    const emit = subscription.mock.calls[0][0];
    await act(async () => emit({ type: "message", message: { type: "requests", key, requests: [card] } }));
    await act(async () => {
      const response = requests.answer(key, id, "allow", { color: "blue" });
      emit({ type: "message", message: { type: "request.resolved", key, id, by: "nexbot" } });
      emit({ type: "message", message: { type: "requests", key, requests: [{ ...card, createdAt: 2 }] } });
      await expect(response).rejects.toMatchObject({ code: "unknown" });
    });
    expect(container.textContent).toBe("open");
    expect(apiCall).toHaveBeenCalledTimes(1);
  } finally {
    apiCall.mockRestore();
  }
});

it("does not fabricate a delivered Codex guide from a disappearing claim or a stale reconnect", async () => {
  function Timeline({ entries }: { entries: CliQueueEntry[] }) {
    const { timeline } = useQueueTranscript("d1:codex:s1", entries, [], new Set());
    return createElement("output", null, timeline.length);
  }
  const claimed = entry({ delivery: "steer", status: "claimed" });
  for (const entries of [[claimed], [], [claimed], [entry({ status: "uncertain" })], [], [entry()], [entry({ status: "sent" })]]) {
    await act(async () => root.render(createElement(Timeline, { entries })));
    expect(container.textContent).toBe("0");
  }
});

describe("a queued message in the docked tray", () => {
  const actions = () => ({ onEdit: vi.fn(async () => {}), onWithdraw: vi.fn(async () => {}), onSteer: vi.fn(async () => {}), onOpenInSide: vi.fn(async () => {}), steerLabel: "取消提问并引导" });

  it("offers inline steer, direct trash withdraw, and a more menu for edit / side chat / close queue", async () => {
    const props = actions();
    await showQueued(props);
    expect(container.textContent).toContain(entry().text);
    expect(buttons("撤销排队")).toHaveLength(1);
    await clickAction(props.steerLabel);
    expect(props.onSteer).toHaveBeenCalledWith("e1", 3);
    await clickAction("更多操作");
    expect(buttons("编辑消息")).toHaveLength(1);
    expect(buttons("在侧边聊天中打开")).toHaveLength(1);
    expect(buttons("关闭排队")).toHaveLength(1);
    await clickAction("编辑消息");
    expect(queueBox().value).toBe(entry().text);
    await clickAction("撤销排队");
    expect(props.onWithdraw).toHaveBeenCalledWith("e1", 3);
    expect(props.onEdit).not.toHaveBeenCalled();
  });

  it("opens in side chat and closes queue via the more menu", async () => {
    const props = actions();
    await showQueued(props);
    await clickAction("更多操作");
    await clickAction("在侧边聊天中打开");
    expect(props.onOpenInSide).toHaveBeenCalledWith(entry());
    await clickAction("更多操作");
    await clickAction("关闭排队");
    expect(props.onWithdraw).toHaveBeenCalledWith("e1", 3);
  });

  it("discards a canceled edit and prevents saving an empty replacement", async () => {
    const props = actions();
    await showQueued(props);
    await clickAction("更多操作");
    await clickAction("编辑消息");
    await changeQueueDraft("   ");
    expect(buttons("保存修改")[0].disabled).toBe(true);
    await clickAction("取消修改");
    expect(queueBox()).toBeNull();
    await clickAction("更多操作");
    await clickAction("编辑消息");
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
    await clickAction("更多操作");
    await clickAction("编辑消息");
    await changeQueueDraft("改好的排队内容");
    await clickAction("保存修改");
    expect(container.querySelector("[role=alert]")?.textContent).toBe("保存失败");
    expect(queueBox().value).toBe("改好的排队内容");
    await clickAction("保存修改");
    expect(props.onEdit.mock.calls).toEqual([["e1", 3, "改好的排队内容"], ["e1", 3, "改好的排队内容"]]);
    expect(queueBox()).toBeNull();
  });

  it("offers no mutations and no delivery status once an entry is claimed", async () => {
    await showQueued({ ...actions(), entry: entry({ status: "claimed" }) });
    expect(container.querySelector("output")).toBeNull();
    expect(container.querySelector("button")).toBeNull();
  });

  it("shows uncertain entries as failed while still offering fallback withdraw", async () => {
    const props = actions();
    await showQueued({ ...props, entry: entry({ status: "uncertain" }) });
    expect(container.querySelector("output")?.textContent).toBe("发送失败");
    expect(buttons("更多操作")).toHaveLength(0);
    expect(buttons(props.steerLabel)).toHaveLength(0);
    expect(buttons("撤销排队")).toHaveLength(1);
    await clickAction("撤销排队");
    expect(props.onWithdraw).toHaveBeenCalledWith("e1", 3);
  });

  it("distinguishes a blocked Codex composer from an uncertain receipt and keeps withdraw available", async () => {
    const props = { ...actions(), engine: "codex" };
    await showQueued({ ...props, entry: entry({ status: "failed", errorCode: "read_only", errorMessage: "Codex 输入框可能有草稿" }) });
    expect(container.querySelector("output")?.textContent).toBe("Codex 输入框可能有草稿");
    expect(buttons("更多操作")).toHaveLength(1);
    await showQueued({ ...props, entry: entry({ status: "uncertain" }) });
    expect(container.querySelector("output")?.textContent).toBe("发送失败");
    expect(buttons("更多操作")).toHaveLength(0);
    expect(buttons("撤销排队")).toHaveLength(1);
    await clickAction("撤销排队");
    expect(props.onWithdraw).toHaveBeenCalledWith("e1", 3);
  });

  it("keeps the draft copyable but not writable if delivery wins the edit race", async () => {
    const props = actions();
    await showQueued(props);
    await clickAction("更多操作");
    await clickAction("编辑消息");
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

  it("does not flash the stale warning while its own save updates the entry version", async () => {
    let finishSave!: () => void;
    const props = {
      ...actions(),
      onEdit: vi.fn(() => new Promise<void>((resolve) => { finishSave = resolve; })),
    };
    await showQueued(props);
    await clickAction("更多操作");
    await clickAction("编辑消息");
    await changeQueueDraft("保存中的修改");
    await clickAction("保存修改");
    await showQueued({ ...props, entry: entry({ text: "保存中的修改", version: 4 }) });
    expect(container.querySelector("[role=status]")).toBeNull();
    expect(buttons("撤销排队")).toHaveLength(1);
    await act(async () => { finishSave(); });
    expect(queueBox()).toBeNull();
    expect(document.activeElement).not.toBe(buttons("更多操作")[0]);
  });

  it("restores focus to the more button only when cancelling with Escape", async () => {
    const props = actions();
    await showQueued(props);
    await clickAction("更多操作");
    await clickAction("编辑消息");
    await clickAction("取消修改");
    expect(document.activeElement).not.toBe(buttons("更多操作")[0]);
    await clickAction("更多操作");
    await clickAction("编辑消息");
    await act(async () => {
      queueBox().dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(queueBox()).toBeNull();
    expect(document.activeElement).toBe(buttons("更多操作")[0]);
  });

  it("separates markdown image references while editing and preserves them on save", async () => {
    const props = actions();
    const imageRef = "![image.png](/api/cli-agents/images/11111111-1111-4111-8111-111111111111)";
    await showQueued({ ...props, entry: entry({ text: `原说明\n\n${imageRef}` }) });
    await clickAction("更多操作");
    await clickAction("编辑消息");
    expect(queueBox().value).toBe("原说明");
    expect(container.textContent).toContain("image.png");
    expect(queueBox().value).not.toContain("/api/cli-agents/images/");
    await changeQueueDraft("新说明");
    await clickAction("保存修改");
    expect(props.onEdit).toHaveBeenCalledWith("e1", 3, `新说明\n\n${imageRef}`);
  });

  it("hides internal /model and /effort setup commands from visible queued bubbles", () => {
    expect(isVisibleQueueEntry(entry({ text: "/effort xhigh" }))).toBe(false);
    expect(isVisibleQueueEntry(entry({ text: "/model sonnet" }))).toBe(false);
    expect(isVisibleQueueEntry(entry({ text: "  /effort high  " }))).toBe(false);
    expect(isVisibleQueueEntry(entry({ text: "/effort xhigh\n额外说明" }))).toBe(true);
    expect(isVisibleQueueEntry(entry({ text: "这里如果没有就不要渲染" }))).toBe(true);
    for (const delivery of ["send", "queue"] as const) {
      expect(isVisibleQueueEntry(entry({ status: "claimed", delivery }))).toBe(false);
      expect(isOutgoingQueueEntry(entry({ status: "claimed", delivery }))).toBe(true);
    }
    expect(isOutgoingQueueEntry(entry({ status: "claimed", text: "/effort high" }))).toBe(false);
    expect(isOutgoingQueueEntry(entry({ status: "claimed", delivery: "send", text: "<!-- nexagent-team:{} -->\n完成" }))).toBe(false);
  });
});

describe("regenerating a sent message", () => {
  it("preserves the original attachment references independently of the composer", async () => {
    const regenerate = vi.fn(async () => {});
    const raw = [
      "请看这个报错截图",
      "![screenshot.png](/api/cli-agents/images/11111111-1111-4111-8111-111111111111)",
      "附件：notes.txt\n/tmp/notes.txt",
    ].join("\n\n");
    const extracted = extractRestoredAttachments(raw);
    expect(extracted.body).toBe("请看这个报错截图");
    expect(extracted.attachments).toHaveLength(2);

    await act(async () => root.render(createElement(RegenerationEditor, { id: "u10", text: raw, current: true, regenerate, close: vi.fn() })));
    expect(container.querySelector("textarea")?.value).toBe(extracted.body);
    expect(container.textContent).toContain("notes.txt");
    expect(container.querySelector('[role="status"]')).toBeNull();
    expect(container.textContent).not.toMatch(/中断当前回复|保留原对话记录/);
    await clickAction("重新生成");
    expect(regenerate).toHaveBeenCalledExactlyOnceWith("u10", raw, expect.any(String));
  });

  it("keeps a draft copyable but never revives it when another turn starts", async () => {
    const regenerate = vi.fn(async () => {});
    const render = (active: boolean, online = true) => act(async () => root.render(createElement(RegenerationEditor, {
      id: "u10", text: "原文", current: active, regenerate: active && online ? regenerate : undefined, close: vi.fn(),
    })));
    await render(true);
    const box = container.querySelector("textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(box, "改好的草稿");
      box.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await render(true, false);
    expect(buttons("重新生成")[0].disabled).toBe(true);
    await render(true);
    expect(buttons("重新生成")[0].disabled).toBe(false);
    await render(false);
    await render(true);
    expect(box.value).toBe("改好的草稿");
    expect(buttons("复制草稿")).toHaveLength(1);
    expect(buttons("重新生成")[0].disabled).toBe(true);
    expect(regenerate).not.toHaveBeenCalled();
  });
});
