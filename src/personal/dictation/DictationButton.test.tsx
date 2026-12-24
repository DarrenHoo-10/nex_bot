// @vitest-environment happy-dom
import { act, useRef, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DictationButton } from "./DictationButton";

type Callbacks = {
  level(value: number): void;
  listening?(): void;
  ready?(): void;
  preview?(text: string): void;
  done(text: string, error?: string): void;
};
const capture = vi.hoisted(() => ({ current: null as Callbacks | null, awaitingPermission: false, stop: vi.fn(), cancel: vi.fn() }));
vi.mock("./recording", () => ({
  DictationRecording: class {
    constructor(events: Callbacks) { capture.current = events; }
    get awaitingPermission() { return capture.awaitingPermission; }
    start() {}
    stop = capture.stop;
    cancel = capture.cancel;
  },
}));

let container: HTMLDivElement, root: Root, form: HTMLFormElement, editor: HTMLTextAreaElement;
let nowMs = 1000;
const changed = vi.fn(), sent = vi.fn(), error = vi.fn();
const micButton = () => container.querySelector<HTMLButtonElement>(".dictation-key")!;
const backdrop = () => document.body.querySelector<HTMLElement>(".dictation-backdrop");
const listeningPill = () => container.querySelector<HTMLButtonElement>(".dictation-listening-pill");
const cancelMini = () => container.querySelector<HTMLButtonElement>(".dictation-cancel-mini");

function stubZonePills() {
  const host = backdrop();
  if (!host) return;
  const left = host.querySelector<HTMLElement>(".dictation-zone-pill.is-cancel");
  const right = host.querySelector<HTMLElement>(".dictation-zone-pill.is-send");
  if (left) vi.spyOn(left, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 200, 70, 54));
  if (right) vi.spyOn(right, "getBoundingClientRect").mockReturnValue(new DOMRect(130, 200, 70, 54));
}

function Composer({ initial = "前文后文", canSend = true, disabled = false, floating = false }: { initial?: string; canSend?: boolean; disabled?: boolean; floating?: boolean }) {
  const field = useRef<HTMLTextAreaElement>(null);
  const [draft, setDraft] = useState(initial);
  const [dictating, setDictating] = useState(false);
  return <form onSubmit={event => { event.preventDefault(); if (!dictating) sent(draft); }}>
    <textarea ref={field} placeholder="给 小助手 发消息…" value={draft} onChange={event => setDraft(event.currentTarget.value)}/>
    <DictationButton field={field} change={next => { setDraft(next); changed(next); }} error={error} activeChange={setDictating} canSend={canSend} disabled={disabled} floating={floating} holdField={!floating}/>
    <button type="submit">发送</button>
  </form>;
}

beforeEach(async () => {
  vi.clearAllMocks();
  capture.current = null;
  capture.awaitingPermission = false;
  nowMs = 1000;
  vi.spyOn(performance, "now").mockImplementation(() => nowMs);
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
  await act(async () => root.render(<Composer/>));
  form = container.querySelector("form")!;
  editor = container.querySelector("textarea")!;
  editor.setSelectionRange(2, 2);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function pointer(type: string, y: number, x = 100, targetOverride?: EventTarget) {
  const target: EventTarget = targetOverride ?? (type === "pointerdown" ? micButton() : window);
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX: x, clientY: y });
  Object.defineProperties(event, { pointerId: { value: 5 }, isPrimary: { value: true }, pointerType: { value: "touch" } });
  await act(async () => { target.dispatchEvent(event); });
  stubZonePills();
  return event;
}

async function holdMic(y: number, x = 100) {
  await pointer("pointerdown", y, x);
  nowMs += 260;
  await act(async () => { vi.advanceTimersByTime(260); });
  stubZonePills();
}

const editBox = () => backdrop()!.querySelector<HTMLTextAreaElement>(".dictation-editor")!;
const clickAction = (action: "confirm" | "send" | "cancel") => act(async () => {
  backdrop()!.querySelector<HTMLButtonElement>(`.dictation-edit-btn.is-${action}`)!.click();
});
const typeEdit = (value: string) => act(async () => {
  const input = editBox();
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});

it("inserts a floating hold into the draft without opening the full editor or sending", async () => {
  await act(async () => root.render(<Composer floating/>));
  await pointer("pointerdown", 300);
  nowMs += 300;
  await pointer("pointerup", 300);
  expect(capture.stop).toHaveBeenCalledOnce();
  expect(backdrop()).toBeNull();
  await act(async () => capture.current!.done("你好"));
  expect(editor.value).toBe("前文你好后文");
  expect(sent).not.toHaveBeenCalled();
  expect(container.querySelector(".float-recording")).toBeNull();
});

it("keeps listening after a short floating tap and sends only on explicit request", async () => {
  await act(async () => root.render(<Composer floating/>));
  await pointer("pointerdown", 300);
  nowMs += 299;
  await pointer("pointerup", 300);
  expect(capture.stop).not.toHaveBeenCalled();
  await act(async () => capture.current!.preview?.("你好"));
  expect(container.querySelector(".float-voice-text")?.textContent).toBe("你好");
  await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="发送听写"]')!.click());
  expect(capture.stop).toHaveBeenCalledOnce();
  expect(sent).not.toHaveBeenCalled();
  await act(async () => capture.current!.done("你好。"));
  expect(sent.mock.calls).toEqual([["前文你好。后文"]]);
});

it("opens the editor on release with the live preview and updates untouched text when recognition finishes", async () => {
  await holdMic(300, 100);
  expect(backdrop()).not.toBeNull();
  expect(backdrop()?.dataset.zone).toBe("edit");
  expect(backdrop()?.querySelector(".dictation-bubble")).not.toBeNull();
  expect(backdrop()?.querySelector(".dictation-bubble-placeholder")?.textContent).toBe("请开始说话…");
  expect(backdrop()?.querySelector(".dictation-cue")?.textContent).toBe("松手 编辑");
  const pills = Array.from(backdrop()!.querySelectorAll(".dictation-zone-pill")).map(el => el.textContent);
  expect(pills).toEqual(["取消", "发送"]);

  await act(async () => {
    capture.current!.listening?.();
    capture.current!.level(0.75);
  });
  expect(backdrop()?.querySelector(".dictation-wave")?.getAttribute("data-connecting")).toBeNull();
  expect(backdrop()?.querySelector(".dictation-bubble-placeholder")?.textContent).toBe("正在识别…");

  await act(async () => {
    capture.current!.ready?.();
    capture.current!.preview?.("你好");
  });
  expect(backdrop()?.querySelector(".dictation-bubble-text")?.textContent).toBe("你好");

  // Empty interim frames must not wipe already visible preview text.
  await act(async () => {
    capture.current!.preview?.("");
  });
  expect(backdrop()?.querySelector(".dictation-bubble-text")?.textContent).toBe("你好");

  nowMs += 400;
  await pointer("pointerup", 300, 100);
  expect(backdrop()?.dataset.phase).toBe("editing");
  expect(backdrop()?.textContent).not.toContain("整理中");
  expect(capture.stop).toHaveBeenCalledOnce();
  expect(editBox().value).toBe("你好");
  expect(document.activeElement).toBe(editBox());
  expect(Array.from(backdrop()!.querySelectorAll(".dictation-edit-btn")).map(el => el.textContent)).toEqual(["取消", "确认", "发送"]);
  await act(async () => capture.current!.done("你好，世界。"));
  expect(editBox().value).toBe("你好，世界。");
  expect(changed).not.toHaveBeenCalled();
  await clickAction("confirm");
  expect(editor.value).toBe("前文你好，世界。后文");
  expect(sent).not.toHaveBeenCalled();
});

it("only sends on a deliberate slide to the right and waits for the final words", async () => {
  await holdMic(300, 100);
  await act(async () => capture.current!.preview?.("你好"));
  await pointer("pointermove", 230, 160);
  expect(backdrop()?.dataset.zone).toBe("send");
  expect(backdrop()?.querySelector(".dictation-cue")?.textContent).toBe("松手 发送");
  expect(backdrop()?.querySelector(".dictation-zone-pill.is-send")?.getAttribute("data-active")).toBe("true");
  nowMs += 400;
  await pointer("pointerup", 230, 160);
  expect(backdrop()?.dataset.phase).toBe("finishing");
  expect(sent).not.toHaveBeenCalled();
  await act(async () => { capture.current!.done("你好，世界。"); capture.current!.done("重复"); });
  expect(backdrop()).toBeNull();
  expect(sent.mock.calls).toEqual([["前文你好，世界。后文"]]);
});

it("never replaces manual edits, including deleting the entire preview", async () => {
  await holdMic(300);
  await act(async () => capture.current!.preview?.("编辑草稿"));
  nowMs += 400;
  await pointer("pointerup", 300);
  await typeEdit("");
  await act(async () => { capture.current!.preview?.("迟到的预览"); capture.current!.done("迟到的定稿"); });
  expect(editBox().value).toBe("");
  await typeEdit("改完再发");
  await clickAction("send");
  expect(sent.mock.calls).toEqual([["前文改完再发后文"]]);
});

it.each(["cancel", "confirm", "send"] as const)("accepts %s before recognition finishes and ignores its late result", async action => {
  await holdMic(300);
  nowMs += 400;
  await pointer("pointerup", 300);
  expect(editBox().value).toBe("");
  await typeEdit("手动输入");
  await clickAction(action);
  expect(capture.cancel).toHaveBeenCalledOnce();
  await act(async () => capture.current!.done("迟到的转写"));
  expect(backdrop()).toBeNull();
  expect(editor.value).toBe(action === "cancel" ? "前文后文" : "前文手动输入后文");
  expect(sent).toHaveBeenCalledTimes(action === "send" ? 1 : 0);
});

it("explains an empty transcript without closing the editor or sending an existing draft", async () => {
  await holdMic(300);
  nowMs += 500;
  await pointer("pointerup", 300);
  await act(async () => capture.current!.done(""));
  expect(backdrop()?.querySelector('[role="alert"]')?.textContent).toBe("未识别到语音，请重试");
  await typeEdit("手动输入");
  expect(backdrop()?.querySelector('[role="alert"]')).toBeNull();
  await clickAction("cancel");
  expect(editor.value).toBe("前文后文");
  expect(sent).not.toHaveBeenCalled();
});

it("keeps the preview editable on a recognition timeout", async () => {
  await holdMic(300);
  await act(async () => capture.current!.preview?.("保留这句话"));
  nowMs += 400;
  await pointer("pointerup", 300);
  await act(async () => capture.current!.done("", "语音识别超时"));
  expect(editBox().value).toBe("保留这句话");
  expect(backdrop()?.querySelector('[role="alert"]')?.textContent).toBe("语音识别超时");
  await clickAction("confirm");
  expect(editor.value).toBe("前文保留这句话后文");
  expect(sent).not.toHaveBeenCalled();
});

it("does not send when the new Send target overlaps the original press or the finger returns to center", async () => {
  await holdMic(230, 160);
  await pointer("pointermove", 230, 180);
  expect(backdrop()?.dataset.zone).toBe("send");
  await pointer("pointermove", 230, 100);
  expect(backdrop()?.dataset.zone).toBe("edit");
  await act(async () => capture.current!.done("提前完成"));
  nowMs += 400;
  await pointer("pointerup", 230, 160);
  expect(editBox().value).toBe("提前完成");
  expect(sent).not.toHaveBeenCalled();
});

it("slides left into Cancel zone and discards even an early final transcript", async () => {
  await holdMic(300, 100);
  await act(async () => { capture.current!.done("这句取消"); });
  expect(changed).not.toHaveBeenCalled();

  await pointer("pointermove", 230, 40);
  expect(backdrop()?.dataset.zone).toBe("cancel");
  expect(backdrop()?.querySelector(".dictation-cue")?.textContent).toBe("松手 取消");
  expect(backdrop()?.querySelector(".dictation-zone-pill.is-cancel")?.getAttribute("data-active")).toBe("true");

  nowMs += 400;
  await pointer("pointerup", 230, 40);
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(backdrop()).toBeNull();
  expect(editor.value).toBe("前文后文");
  expect(sent).not.toHaveBeenCalled();
});

it("taps the mic for hands-free listening, streams live text into draft, and keeps final text editable on second tap", async () => {
  await pointer("pointerdown", 300, 100);
  expect(backdrop()).toBeNull();
  nowMs += 80;
  await pointer("pointerup", 300, 100);
  expect(capture.cancel).not.toHaveBeenCalled();
  expect(capture.stop).not.toHaveBeenCalled();
  expect(backdrop()).toBeNull();
  expect(listeningPill()?.textContent).toBe("正在听");

  await act(async () => { capture.current!.preview?.("你好"); });
  expect(editor.value).toBe("前文你好后文");

  // Empty interim frames must not wipe live text already streamed into the draft.
  await act(async () => { capture.current!.preview?.(""); });
  expect(editor.value).toBe("前文你好后文");

  await act(async () => { capture.current!.preview?.("你好世界"); });
  expect(editor.value).toBe("前文你好世界后文");

  await act(async () => { listeningPill()!.click(); });
  expect(capture.stop).toHaveBeenCalledOnce();
  expect(listeningPill()?.textContent).toBe("识别中");
  expect(sent).not.toHaveBeenCalled();

  await act(async () => { capture.current!.done("你好，世界。"); });
  expect(listeningPill()).toBeNull();
  expect(editor.value).toBe("前文你好，世界。后文");
  expect(sent).not.toHaveBeenCalled();
  expect(error).not.toHaveBeenCalled();
});

it("rolls back live draft on cancel during hands-free listening and preserves manual edits", async () => {
  await pointer("pointerdown", 300, 100);
  nowMs += 80;
  await pointer("pointerup", 300, 100);
  await act(async () => { capture.current!.preview?.("临时内容"); });
  expect(editor.value).toBe("前文临时内容后文");

  await act(async () => { cancelMini()!.click(); });
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(listeningPill()).toBeNull();
  expect(editor.value).toBe("前文后文");

  // If the user edits the draft manually while listening, do not clobber their text.
  editor.setSelectionRange(2, 2);
  await pointer("pointerdown", 300, 100);
  nowMs += 80;
  await pointer("pointerup", 300, 100);
  await act(async () => { capture.current!.preview?.("口述"); });
  expect(editor.value).toBe("前文口述后文");
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(editor, "用户手改");
    editor.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => { capture.current!.preview?.("更多口述"); });
  expect(editor.value).toBe("用户手改");
  await act(async () => { listeningPill()!.click(); });
  await act(async () => { capture.current!.done("最终口述"); });
  expect(editor.value).toBe("用户手改");
  expect(sent).not.toHaveBeenCalled();
});

it("falls back to editing when direct send is unavailable, even on a right slide", async () => {
  await act(async () => root.render(<Composer canSend={false}/>));
  await holdMic(300, 100);
  await pointer("pointermove", 230, 160);
  expect(backdrop()?.querySelector(".dictation-cue")?.textContent).toBe("松手 编辑");
  nowMs += 400;
  await pointer("pointerup", 230, 160);
  await act(async () => { capture.current!.done("草稿词"); });
  expect(backdrop()?.querySelector<HTMLButtonElement>(".dictation-edit-btn.is-send")?.disabled).toBe(true);
  await clickAction("confirm");
  expect(editor.value).toBe("前文草稿词后文");
  expect(sent).not.toHaveBeenCalled();
});

it("preserves draft edits made while finishing and ignores late results after switching conversations", async () => {
  await holdMic(300, 100);
  nowMs += 400;
  await pointer("pointerup", 300, 100);
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(editor, "刚改的草稿");
    editor.dispatchEvent(new Event("input", { bubbles: true }));
    editor.setSelectionRange(3, 3);
  });
  await act(async () => capture.current!.done("语音"));
  expect(backdrop()?.dataset.phase).toBe("editing");
  await act(async () => {
    backdrop()!.querySelector<HTMLButtonElement>(".dictation-edit-btn.is-confirm")!.click();
  });
  expect(editor.value).toBe("刚改的语音草稿");
  expect(sent).not.toHaveBeenCalled();

  await holdMic(300, 100);
  nowMs += 400;
  await pointer("pointerup", 300, 100);
  const previous = capture.current!;
  await act(async () => root.render(<Composer key="another-chat" initial="另一个草稿"/>));
  await act(async () => previous.done("旧会话"));
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(container.querySelector("textarea")!.value).toBe("另一个草稿");
});

it("explains why a disabled microphone cannot record and does not start capture", async () => {
  await act(async () => root.render(<Composer disabled/>));
  await pointer("pointerdown", 300);
  expect(error).toHaveBeenCalledExactlyOnceWith("当前无法听写，请稍后重试");
  expect(backdrop()).toBeNull();
  expect(capture.current).toBeNull();
});

it("never starts hands-free listening when the browser cancels a possible tap", async () => {
  await pointer("pointerdown", 300);
  await pointer("pointercancel", 300);
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(container.querySelector(".dictation-listening-bar")).toBeNull();
  expect(sent).not.toHaveBeenCalled();
});

it.each(["blur", "pointercancel"])("reports a startup interruption on %s and lets the next hold start", async event => {
  capture.awaitingPermission = true;
  await pointer("pointerdown", 300);
  const interrupted = capture.current!;
  if (event === "blur") await act(async () => { window.dispatchEvent(new Event("blur")); });
  else await pointer("pointercancel", 300);
  expect(backdrop()).toBeNull();
  expect(capture.cancel).toHaveBeenCalledOnce();
  expect(error).toHaveBeenCalledExactlyOnceWith("录音已中断，请重新按住说话");
  capture.awaitingPermission = false;
  await holdMic(300);
  await act(async () => interrupted.done("旧结果"));
  expect(backdrop()?.dataset.phase).toBe("recording");
  expect(sent).not.toHaveBeenCalled();
});

it.each([false, true])("never promotes a canceled mic tap to hands-free listening (preview=%s)", async hasPreview => {
  await pointer("pointerdown", 300);
  const interrupted = capture.current!;
  await act(async () => {
    interrupted.listening?.();
    if (hasPreview) interrupted.preview?.("已有文字");
  });
  nowMs += 80;
  await pointer("pointercancel", 300);
  expect(capture.cancel).toHaveBeenCalledTimes(hasPreview ? 0 : 1);
  expect(capture.stop).toHaveBeenCalledTimes(hasPreview ? 1 : 0);
  expect(listeningPill()).toBeNull();
  await act(async () => {
    vi.advanceTimersByTime(300);
    interrupted.done("已有文字");
  });
  expect(editor.value).toBe(hasPreview ? "前文已有文字后文" : "前文后文");
  expect(backdrop()).toBeNull();
  expect(sent).not.toHaveBeenCalled();
  expect(micButton().getAttribute("aria-pressed")).toBe("false");
});

it("saves spoken text to draft on unexpected pointercancel and cancels on Escape or page hide", async () => {
  await holdMic(300, 100);
  await pointer("pointercancel", 0, 100);
  expect(capture.stop).toHaveBeenCalledOnce();
  expect(capture.cancel).not.toHaveBeenCalled();
  await act(async () => { capture.current!.done("保底文字"); });
  expect(editor.value).toBe("前文保底文字后文");
  expect(sent).not.toHaveBeenCalled();

  await holdMic(300, 100);
  await act(async () => { window.dispatchEvent(new Event("blur")); });
  expect(backdrop()).not.toBeNull();
  expect(capture.cancel).not.toHaveBeenCalled();

  Object.defineProperty(document, "hidden", { configurable: true, value: true });
  try {
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    expect(capture.cancel).toHaveBeenCalledOnce();
    expect(backdrop()).toBeNull();
  } finally {
    Object.defineProperty(document, "hidden", { configurable: true, value: false });
  }

  await holdMic(300, 100);
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  });
  expect(capture.cancel).toHaveBeenCalledTimes(2);
  expect(backdrop()).toBeNull();
});

it("keeps touch taps on the native editor and starts dictation only on hold", async () => {
  try {
    (window as unknown as { nex?: { platform: string } }).nex = { platform: "android" };
    await act(async () => root.render(<Composer key="touch-composer" initial=""/>));
    form = container.querySelector("form")!;
    const mic = micButton();
    editor = container.querySelector("textarea")!;

    // U1: keep the textarea's native placeholder visible on mobile; press-to-talk hint lives on the mic button.
    expect(form.querySelector(".dictation-field-bar")).toBeNull();
    expect(form.dataset.dictationFieldBar).toBeUndefined();
    expect(editor.getAttribute("placeholder")).toBe("给 小助手 发消息…");
    expect(editor.dataset.dictationFieldHold).toBe("1");
    expect(mic.getAttribute("title")).toBe("轻点听写，长按说话");
    expect(mic.getAttribute("aria-label")).toBe("轻点听写，长按说话");

    const down = await pointer("pointerdown", 30, 120, editor);
    await pointer("pointermove", 30, 132);
    expect(document.activeElement).not.toBe(editor);
    const up = await pointer("pointerup", 30, 132, editor);
    // WebView can omit the compatibility mouse events. Focus must already be set.
    expect(document.activeElement).toBe(editor);
    const tap = new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 });
    await act(async () => { editor.dispatchEvent(tap); });
    expect(down.defaultPrevented).toBe(false);
    expect(up.defaultPrevented).toBe(false);
    expect(tap.defaultPrevented).toBe(false);
    await act(async () => { vi.advanceTimersByTime(200); });
    expect(capture.current).toBeNull();

    expect(editor.dataset.dictationFieldHold).toBeUndefined();
    await act(async () => editor.blur());

    // A drag or cancellation must not reopen the keyboard.
    await pointer("pointerdown", 30, 120, editor);
    await pointer("pointerup", 65, 120, editor);
    expect(document.activeElement).not.toBe(editor);
    await pointer("pointerdown", 30, 120, editor);
    await pointer("pointercancel", 30, 120, editor);
    await pointer("pointerup", 30, 120, editor);
    expect(document.activeElement).not.toBe(editor);

    // A release just after the hold arms cancels the empty recording and still types.
    await pointer("pointerdown", 30, 120, editor);
    await act(async () => { vi.advanceTimersByTime(200); });
    expect(backdrop()).not.toBeNull();
    nowMs += 50;
    await pointer("pointerup", 30, 120);
    expect(backdrop()).toBeNull();
    expect(capture.cancel).toHaveBeenCalledOnce();
    expect(document.activeElement).toBe(editor);
    expect(sent).not.toHaveBeenCalled();
    await act(async () => editor.blur());

    // Hold for >= 180ms starts full-screen dictation without focusing the textarea.
    await pointer("pointerdown", 30, 120, editor);
    await act(async () => { vi.advanceTimersByTime(200); });
    expect(backdrop()).not.toBeNull();
    nowMs += 400;
    const afterHoldUp = await pointer("pointerup", 30, 120);
    const afterHold = new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 });
    await act(async () => { editor.dispatchEvent(afterHold); });
    expect(afterHoldUp.defaultPrevented).toBe(true);
    expect(afterHold.defaultPrevented).toBe(true);
    expect(backdrop()?.dataset.phase).toBe("editing");
    await act(async () => { capture.current!.done("按住说"); });
    expect(editBox().value).toBe("按住说");
    expect(sent).not.toHaveBeenCalled();
  } finally {
    delete (window as unknown as { nex?: unknown }).nex;
  }
});

it("recovers mic taps when Android WebView delivers isPrimary=false, skips pointerdown, or pauses mid-hold", async () => {
  // 1. Touch pointerdown with isPrimary=false (Chromium phantom primary pointer) still starts dictation.
  const ghostDown = new MouseEvent("pointerdown", { bubbles: true, cancelable: true, button: 0, clientX: 220, clientY: 300 });
  Object.defineProperties(ghostDown, { pointerId: { value: 9 }, isPrimary: { value: false }, pointerType: { value: "touch" } });
  await act(async () => { micButton().dispatchEvent(ghostDown); });
  const firstSession = capture.current;
  expect(firstSession).not.toBeNull();

  // 2. Android pause event clears an active touch hold so the next press is never stuck.
  await act(async () => { window.dispatchEvent(new Event("nex-android-pause")); });
  expect(capture.cancel).toHaveBeenCalledTimes(1);

  // 3. If pointerdown is skipped completely, a real tap click (detail=1) falls back to hands-free dictation.
  nowMs += 1_000;
  await act(async () => {
    micButton().dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }));
  });
  expect(capture.current).not.toBeNull();
  expect(capture.current).not.toBe(firstSession);
  expect(listeningPill()).not.toBeNull();
});
