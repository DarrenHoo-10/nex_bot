// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MAX_SEND_TEXT, utf8ByteLength, type CliSessionKey } from "../../../shared/cli-agents";
import { createPastedTextCard, type PastedTextCard } from "../paste-cards";
import { PastedTextCards } from "../components/PastedTextCards";
import { CliApiError } from "./api";
import { getExtras, saveExtras } from "./composer-additions";
import { session } from "./fixtures";
import { readNotes, storeNotes, type Note } from "./WorkbenchReview";

const uploadAttachment = vi.hoisted(() =>
  vi.fn(async () => ({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000000" })),
);
const fetchSkills = vi.hoisted(() => vi.fn(async (): Promise<Array<{ name: string; description: string }>> => []));
vi.mock("./api", async (original) => ({ ...(await original<typeof import("./api")>()), uploadAttachment, fetchSkills }));
vi.mock("../components/use-compact-composer", () => ({ useCompactComposer: () => false }));

const dictationState = vi.hoisted(() => ({
  renders: 0,
  change: undefined as ((value: string) => void) | undefined,
}));
vi.mock("../dictation/DictationButton", () => ({
  DictationButton: ({ change }: { change(value: string): void }) => {
    dictationState.renders += 1;
    dictationState.change = change;
    return createElement("button", { type: "button", "aria-label": "语音输入" });
  },
}));

import { Composer, discardComposerDraft, type ComposerProps } from "./Composer";

let root: Root;
let container: HTMLDivElement;
const createdKeys = new Set<string>();

const flush = () =>
  act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
const area = () => container.querySelector<HTMLTextAreaElement>("textarea")!;
const sendButton = () => container.querySelector<HTMLButtonElement>("button[aria-label=发送]")!;
const pasteCards = () => [...container.querySelectorAll<HTMLElement>("[data-testid=paste-text-card]")];

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("CSS", { supports: () => true });
  HTMLElement.prototype.showPopover ??= function () {};
  HTMLElement.prototype.hidePopover ??= function () {};
  uploadAttachment.mockClear();
  fetchSkills.mockReset();
  fetchSkills.mockResolvedValue([]);
  dictationState.renders = 0;
  dictationState.change = undefined;
  createdKeys.clear();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  for (const key of createdKeys) discardComposerDraft(key);
  createdKeys.clear();
  container.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function renderComposer(props: Partial<ComposerProps> & { nativeId?: string } = {}) {
  const row = props.session ?? session({ nativeId: props.nativeId ?? `paste-${createdKeys.size + 1}` });
  createdKeys.add(row.key);
  await act(async () => {
    root.render(
      createElement(Composer, {
        session: row,
        onSend: async () => ({ turn: 1 }),
        onInterrupt: async () => ({}),
        ...props,
      }),
    );
  });
  return row;
}

async function type(value: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    setter.call(area(), value);
    area().dispatchEvent(new Event("input", { bubbles: true }));
  });
}

async function pastePlain(
  text: string,
  extra: { items?: Array<{ kind: string; type?: string; getAsFile?: () => File | null }>; files?: File[] } = {},
) {
  let event!: Event & { clipboardData: unknown };
  await act(async () => {
    event = new Event("paste", { bubbles: true, cancelable: true }) as Event & { clipboardData: unknown };
    event.clipboardData = {
      items: extra.items ?? [{ kind: "string", type: "text/plain" }],
      files: extra.files ?? [],
      getData: (typeName: string) => (typeName === "text/plain" ? text : ""),
    };
    area().dispatchEvent(event);
  });
  return event;
}

const submit = async () => {
  await act(async () => {
    sendButton().click();
  });
  await flush();
};

describe("Composer pasted text attachments", () => {
  it("leaves <= 200 Unicode code points to native paste and converts > 200 into a minimal card without moving caret or focus", async () => {
    await renderComposer({ nativeId: "threshold" });
    const input = area();
    await type("你好世界");
    input.focus();
    input.setSelectionRange(2, 2);

    const shortEmoji = await pastePlain("😀".repeat(200));
    expect(shortEmoji.defaultPrevented).toBe(false);
    expect(pasteCards()).toHaveLength(0);

    const shortCjk = await pastePlain("中".repeat(200));
    expect(shortCjk.defaultPrevented).toBe(false);
    expect(pasteCards()).toHaveLength(0);

    const secretPayload = "  UNIQUE_FIRST_LINE\n    " + "😀".repeat(199) + "ab\n  ";
    const longPaste = await pastePlain(secretPayload);
    expect(longPaste.defaultPrevented).toBe(true);
    expect(pasteCards()).toHaveLength(1);
    expect(pasteCards()[0]!.textContent).toBe("粘贴文本");
    expect(pasteCards()[0]!.textContent).not.toContain("UNIQUE_FIRST_LINE");
    expect(pasteCards()[0]!.textContent).not.toContain("字");
    expect(pasteCards()[0]!.textContent).not.toContain("行");
    expect(input.value).toBe("你好世界");
    expect(input.selectionStart).toBe(2);
    expect(input.selectionEnd).toBe(2);
    expect(document.activeElement).toBe(input);
  });

  it("never converts typing, IME composition, deletion, dictation, programmatic fill, or non-media file paste", async () => {
    await renderComposer({ nativeId: "non-paste" });
    const longText = "汉".repeat(260);
    await type(longText);
    expect(pasteCards()).toHaveLength(0);

    await act(async () => {
      area().dispatchEvent(new Event("compositionstart", { bubbles: true }));
    });
    await type(longText + "候选");
    await act(async () => {
      area().dispatchEvent(new Event("compositionend", { bubbles: true }));
    });
    expect(pasteCards()).toHaveLength(0);

    await type(longText.slice(0, 220));
    expect(pasteCards()).toHaveLength(0);

    await act(async () => {
      dictationState.change?.("听写" + "a".repeat(240));
    });
    expect(pasteCards()).toHaveLength(0);

    const pdf = new File([new Uint8Array([37, 80, 68, 70])], "spec.pdf", { type: "application/pdf" });
    const filePaste = await pastePlain("x".repeat(250), {
      files: [pdf],
      items: [{ kind: "file", type: "application/pdf", getAsFile: () => pdf }],
    });
    expect(filePaste.defaultPrevented).toBe(false);
    expect(pasteCards()).toHaveLength(0);
  });

  it("previews on demand in the fallback dialog with copy, remove, and non-reconverting expand", async () => {
    const writeText = vi.fn(async () => undefined);
    const originalClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      await renderComposer({ nativeId: "preview-local" });
      const first = "  alpha\n" + "a".repeat(210) + "\n";
      const second = "  beta\n" + "b".repeat(210) + "\n";
      const third = "  gamma\n" + "c".repeat(210) + "\n";
      await pastePlain(first);
      await pastePlain(second);
      await pastePlain(third);
      expect(pasteCards()).toHaveLength(3);
      expect(container.querySelector(".paste-preview-content")).toBeNull();

      // Open the first card, verify verbatim text, and copy it.
      await act(async () => {
        pasteCards()[0]!.querySelector<HTMLButtonElement>(".paste-card-main")!.click();
      });
      expect(container.querySelector(".paste-preview-content")?.textContent).toBe(first);
      const copyBtn = [...container.querySelectorAll<HTMLButtonElement>(".paste-preview-btn")].find((b) =>
        b.textContent?.includes("复制"),
      )!;
      await act(async () => {
        copyBtn.click();
      });
      await flush();
      expect(writeText).toHaveBeenCalledWith(first);

      // Expand the first card back into the textarea without re-converting into a card.
      const expandBtn = [...container.querySelectorAll<HTMLButtonElement>(".paste-preview-btn")].find((b) =>
        b.textContent?.includes("展开编辑"),
      )!;
      await act(async () => {
        expandBtn.click();
      });
      expect(area().value).toBe(first);
      expect(pasteCards()).toHaveLength(2);
      expect(container.querySelector(".paste-preview-content")).toBeNull();

      // Open the second (now first) card and remove it from inside the preview.
      await act(async () => {
        pasteCards()[0]!.querySelector<HTMLButtonElement>(".paste-card-main")!.click();
      });
      expect(container.querySelector(".paste-preview-content")?.textContent).toBe(second);
      await act(async () => {
        container.querySelector<HTMLButtonElement>('dialog.paste-preview-dialog button[aria-label="移除粘贴文本"]')!.click();
      });
      expect(pasteCards()).toHaveLength(1);
      expect(container.querySelector(".paste-preview-content")).toBeNull();

      // Remove the last card directly from its chip.
      await act(async () => {
        pasteCards()[0]!.querySelector<HTMLButtonElement>(".paste-card-remove")!.click();
      });
      expect(pasteCards()).toHaveLength(0);
    } finally {
      if (originalClipboard) Object.defineProperty(navigator, "clipboard", originalClipboard);
      else delete (navigator as unknown as { clipboard?: unknown }).clipboard;
    }
  });

  it("opens an internal preview dialog when PastedTextCards is rendered without onInspect or onExpand", async () => {
    const card = createPastedTextCard("standalone\n" + "z".repeat(210));
    const onRemove = vi.fn();
    await act(async () => {
      root.render(createElement(PastedTextCards, { cards: [card], onRemove }));
    });
    expect(pasteCards()).toHaveLength(1);
    expect(container.querySelector(".paste-preview-content")).toBeNull();
    await act(async () => {
      pasteCards()[0]!.querySelector<HTMLButtonElement>(".paste-card-main")!.click();
    });
    expect(container.querySelector(".paste-preview-content")?.textContent).toBe(card.content);
    await act(async () => {
      container.querySelector<HTMLButtonElement>('dialog.paste-preview-dialog button[aria-label="移除粘贴文本"]')!.click();
    });
    expect(onRemove).toHaveBeenCalledWith(card);
    expect(container.querySelector(".paste-preview-content")).toBeNull();
  });

  it("forwards expand/remove callbacks to onInspectPaste and ignores duplicate, cross-session, or unmounted calls", async () => {
    const inspect = vi.fn<(card: PastedTextCard, expand: () => void, remove: () => void) => void>();
    const sessionA = session({ nativeId: "inspect-ext-a" });
    const sessionB = session({ nativeId: "inspect-ext-b" });
    await renderComposer({ session: sessionA, onInspectPaste: inspect });
    const raw = "  ext\n" + "e".repeat(210);
    await pastePlain(raw);
    await act(async () => {
      pasteCards()[0]!.querySelector<HTMLButtonElement>(".paste-card-main")!.click();
    });
    expect(inspect).toHaveBeenCalledTimes(1);
    const [cardA, expandA, removeA] = inspect.mock.calls[0]!;

    // Switch to session B (even with a colliding card id) — stale callbacks from A must be ignored.
    saveExtras(sessionB.key, { files: [], pastes: [{ id: cardA.id, content: "session-b-card" }], goal: null });
    await renderComposer({ session: sessionB, onInspectPaste: inspect });
    await type("keep B");
    await act(async () => {
      expandA();
      removeA();
    });
    expect(area().value).toBe("keep B");
    expect(getExtras(sessionB.key).pastes.map((entry) => entry.content)).toEqual(["session-b-card"]);
    expect(getExtras(sessionA.key).pastes.map((entry) => entry.content)).toEqual([raw]);

    // Back to session A: expanding twice inserts only once.
    await renderComposer({ session: sessionA, onInspectPaste: inspect });
    await act(async () => {
      expandA();
      expandA();
    });
    expect(area().value).toBe(raw);
    expect(pasteCards()).toHaveLength(0);

    // After unmount, stale callback does not mutate drafts or throw.
    await type("");
    await pastePlain(raw);
    await act(async () => {
      pasteCards()[0]!.querySelector<HTMLButtonElement>(".paste-card-main")!.click();
    });
    const [, expandBeforeUnmount] = inspect.mock.calls[1]!;
    await act(async () => root.unmount());
    root = createRoot(container);
    expect(() => expandBeforeUnmount()).not.toThrow();
    expect(getExtras(sessionA.key).pastes).toHaveLength(1);
  });

  it("sends text and cards inline once without uploading them, preserves whitespace, coexists with images, queues, and recovers on failure", async () => {
    const onSend = vi.fn(async (_text: string, _delivery?: "send" | "queue" | "steer") => ({ turn: 1 }));
    await renderComposer({ nativeId: "send-flow", onSend, features: ["attach"] });
    const code = "  \n    fn main() {\n\tprintln!(\"hi\");\n    }\n" + " ".repeat(180);
    await type("  看这段  ");
    await pastePlain(code);
    await submit();
    expect(uploadAttachment).not.toHaveBeenCalled();
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(onSend).toHaveBeenCalledWith(`看这段\n\n${code}`);
    expect(pasteCards()).toHaveLength(0);

    // Failure restores both text and pasted cards when the box is still empty.
    let rejectSend!: (err: Error) => void;
    onSend.mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectSend = reject;
        }),
    );
    await type("重试");
    await pastePlain(code);
    await act(async () => {
      sendButton().click();
    });
    await act(async () => {
      rejectSend(new CliApiError("boom", "invalid", 500, "发送失败"));
    });
    await flush();
    expect(area().value).toBe("重试");
    expect(pasteCards()).toHaveLength(1);

    // Retry together with a pasted PNG uploads only the PNG and sends inline card once.
    const png = new File([new Uint8Array([137, 80, 78, 71])], "shot.png", { type: "image/png" });
    await act(async () => {
      const ev = new Event("paste", { bubbles: true, cancelable: true }) as Event & { clipboardData: unknown };
      ev.clipboardData = { items: [{ kind: "file", type: png.type, getAsFile: () => png }], files: [png] };
      area().dispatchEvent(ev);
    });
    await submit();
    expect(uploadAttachment).toHaveBeenCalledTimes(1);
    expect(onSend).toHaveBeenLastCalledWith(
      `重试\n\n${code}\n\n![shot.png](/api/cli-agents/images/12345678-0000-4000-8000-000000000000)`,
    );

    // Failure must not overwrite a newer draft typed while the previous send was in flight; offer merge/discard instead.
    onSend.mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectSend = reject;
        }),
    );
    await pastePlain(code);
    await act(async () => {
      sendButton().click();
    });
    await type("新草稿");
    await act(async () => {
      rejectSend(new CliApiError("boom2", "invalid", 500, "再次失败"));
    });
    await flush();
    expect(area().value).toBe("新草稿");
    expect(pasteCards()).toHaveLength(0);
    expect(container.querySelector(".float-restore")?.textContent).toContain("再次失败");
    expect(sendButton().disabled).toBe(true);
    await act(async () => {
      [...container.querySelectorAll<HTMLButtonElement>(".float-restore button")]
        .find((button) => button.textContent === "丢弃上一条")!
        .click();
    });
    expect(container.querySelector(".float-restore")).toBeNull();
    expect(area().value).toBe("新草稿");
    expect(sendButton().disabled).toBe(false);
    await type("");

    // Queued delivery while running.
    await renderComposer({ session: session({ nativeId: "send-flow", state: "running" }), onSend });
    await pastePlain(code);
    await submit();
    expect(onSend).toHaveBeenLastCalledWith(code, "queue");
  });

  it("delivers pasted cards inline once with preserveWhitespace while keeping plain starter text trimmed", async () => {
    const onStart = vi.fn<(text: string, files: File[], preserveWhitespace?: boolean) => void>();
    await renderComposer({
      nativeId: "starter-new",
      starter: { ready: true, onStart },
    });
    await type("  普通  ");
    await submit();
    expect(onStart).toHaveBeenLastCalledWith("普通", []);

    const raw = "  start\n" + "s".repeat(220) + "\n  ";
    await pastePlain(raw);
    await submit();
    expect(uploadAttachment).not.toHaveBeenCalled();
    expect(onStart).toHaveBeenLastCalledWith(raw, [], true);
    expect(pasteCards()).toHaveLength(0);
    expect(area().value).toBe("");

    await type("  启动  ");
    await pastePlain(raw);
    await submit();
    expect(onStart).toHaveBeenLastCalledWith(`启动\n\n${raw}`, [], true);
  });

  it("isolates pasted drafts across sessions and restores cards to the forked key on failed takeover", async () => {
    const first = session({ nativeId: "iso-a" });
    const second = session({ nativeId: "iso-b" });
    const raw = "a".repeat(230);
    await renderComposer({ session: first });
    await pastePlain(raw);
    expect(pasteCards()).toHaveLength(1);

    await renderComposer({ session: second });
    expect(pasteCards()).toHaveLength(0);

    await renderComposer({ session: first });
    expect(pasteCards()).toHaveLength(1);

    const forked = session({ nativeId: "iso-forked" });
    const forkedKey: CliSessionKey = forked.key;
    createdKeys.add(forkedKey);
    const blocked = session({
      nativeId: "takeover-src",
      online: true,
      state: "idle",
      liveIn: "desktop",
      terminal: undefined,
      sendVia: undefined,
    });
    await renderComposer({
      session: blocked,
      onTakeover: async (prepare) => {
        const prepared = await prepare(forkedKey);
        expect(prepared).toBe(raw);
        throw new Error("接管失败");
      },
    });
    await pastePlain(raw);
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    await flush();
    // Matches SessionPane.takeover finally calling onKeyChange(nextKey).
    await renderComposer({ session: forked });
    expect(getExtras(forkedKey).pastes.map((entry) => entry.content)).toEqual([raw]);
    expect(pasteCards()).toHaveLength(1);
    expect(container.querySelector(".cli-composer-error")?.textContent).toBe("接管失败");
  });

  it("enforces MAX_SEND_TEXT without re-rendering the isolated toolbar on intermediate keystrokes", async () => {
    const onSend = vi.fn(async () => ({ turn: 1 }));
    await renderComposer({ nativeId: "budget-toolbar", onSend });
    await type("a");
    const rendersAfterFirstChar = dictationState.renders;
    await type("ab");
    await type("abc");
    expect(dictationState.renders).toBe(rendersAfterFirstChar);

    const card = "x".repeat(MAX_SEND_TEXT - 5); // "abc" (3) + "\n\n" (2) + card = MAX_SEND_TEXT
    await pastePlain(card);
    expect(utf8ByteLength(`abc\n\n${card}`)).toBe(MAX_SEND_TEXT);
    expect(sendButton().disabled).toBe(false);

    await type("abcd");
    expect(sendButton().disabled).toBe(true);
    expect(container.querySelector(".cli-composer-error")?.textContent).toBe("内容太长");
    await submit();
    expect(onSend).not.toHaveBeenCalled();

    await type("abc");
    expect(sendButton().disabled).toBe(false);
    await submit();
    expect(onSend).toHaveBeenCalledTimes(1);
  });

  it("skips JS scrollHeight reads when field-sizing: content is supported and falls back cleanly when unsupported", async () => {
    await renderComposer({ nativeId: "autosize-native" });
    let nativeReads = 0;
    Object.defineProperty(area(), "scrollHeight", {
      configurable: true,
      get: () => {
        nativeReads += 1;
        return 80;
      },
    });
    await type("hello");
    await type("hello\nworld");
    expect(nativeReads).toBe(0);
    expect(area().style.height).toBe("");

    await act(async () => root.unmount());
    root = createRoot(container);
    vi.stubGlobal("CSS", { supports: () => false });
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      frames.push(cb);
      return frames.length;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => {
      frames[id - 1] = () => {};
    });
    const resizeCallbacks: ResizeObserverCallback[] = [];
    class FakeResizeObserver {
      callback: ResizeObserverCallback;
      constructor(callback: ResizeObserverCallback) {
        this.callback = callback;
        resizeCallbacks.push(callback);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal("ResizeObserver", FakeResizeObserver);

    let mockHeight = 0;
    let mockScrollTop = 0;
    const heightsAtRead: string[] = [];
    await renderComposer({ nativeId: "autosize-fallback" });
    const input = area();
    Object.defineProperty(input, "scrollTop", {
      configurable: true,
      get: () => mockScrollTop,
      set: (value: number) => {
        mockScrollTop = value;
      },
    });
    Object.defineProperty(input, "scrollHeight", {
      configurable: true,
      get: () => {
        heightsAtRead.push(input.style.height);
        // Simulate browser resetting scrollTop to 0 when height collapses to "auto".
        if (input.style.height === "auto") mockScrollTop = 0;
        return mockHeight;
      },
    });
    const flushFrames = async () => {
      await act(async () => {
        while (frames.length) {
          const cb = frames.shift();
          cb?.(0);
        }
      });
    };

    // Hidden initially (scrollHeight === 0): does not lock height to 0px.
    await type("a");
    await type("ab");
    await type("line1\nline2\nline3");
    expect(frames).toHaveLength(1); // multiple edits in one frame coalesce to a single measurement
    await flushFrames();
    expect(heightsAtRead).toEqual(["auto"]);
    expect(input.style.height).toBe("");

    // Hidden-to-visible recovery re-measures via ResizeObserver; same-width observation is a no-op.
    heightsAtRead.length = 0;
    mockHeight = 96;
    await act(async () => {
      for (const cb of resizeCallbacks) {
        cb([{ contentRect: { width: 320 } } as ResizeObserverEntry], {} as ResizeObserver);
      }
    });
    await flushFrames();
    expect(input.style.height).toBe("96px");
    heightsAtRead.length = 0;
    await act(async () => {
      for (const cb of resizeCallbacks) {
        cb([{ contentRect: { width: 320 } } as ResizeObserverEntry], {} as ResizeObserver);
      }
    });
    await flushFrames();
    expect(heightsAtRead).toEqual([]);

    // Caps at 140px and scrolls a trailing focused caret into view.
    mockHeight = 220;
    const wideCjk = "汉".repeat(40);
    await type(wideCjk);
    input.focus();
    input.setSelectionRange(wideCjk.length, wideCjk.length);
    await flushFrames();
    expect(input.style.height).toBe("140px");
    expect(mockScrollTop).toBe(220);

    // Replacing wide CJK with longer narrow ASCII still shrinks accurately and preserves mid-text scrollTop.
    mockHeight = 76;
    const longerNarrow = "i".repeat(60);
    await type(longerNarrow);
    input.setSelectionRange(2, 2);
    mockScrollTop = 24;
    await flushFrames();
    expect(input.style.height).toBe("76px");
    expect(mockScrollTop).toBe(24);

    // Width change re-measures cleanly.
    mockHeight = 110;
    await act(async () => {
      for (const cb of resizeCallbacks) {
        cb([{ contentRect: { width: 200 } } as ResizeObserverEntry], {} as ResizeObserver);
      }
    });
    await flushFrames();
    expect(input.style.height).toBe("110px");

    // Clearing returns to empty inline height synchronously without reading scrollHeight.
    heightsAtRead.length = 0;
    await type("");
    expect(heightsAtRead).toEqual([]);
    expect(input.style.height).toBe("");
  });
});

describe("async failed send recovery", () => {
  const restoreButton = (label: "合并草稿" | "丢弃上一条") =>
    [...container.querySelectorAll<HTMLButtonElement>(".float-restore button")].find(
      (button) => button.textContent === label,
    )!;

  it("keeps failed pasted cards and text behind merge/discard when new text or another card is entered, blocking accidental send", async () => {
    let rejectSend!: (err: Error) => void;
    const onSend = vi
      .fn<(_text: string) => Promise<unknown>>(async () => ({ turn: 2 }))
      .mockImplementationOnce(
        () =>
          new Promise((_resolve, reject) => {
            rejectSend = reject;
          }),
      );
    await renderComposer({ nativeId: "retry-merge", onSend });
    const oldCard = "  old\n" + "o".repeat(210);
    const newCard = "  new\n" + "n".repeat(210);
    await type("旧正文");
    await pastePlain(oldCard);
    await act(async () => {
      sendButton().click();
    });

    await type("新正文");
    await pastePlain(newCard);
    await act(async () => {
      rejectSend(new CliApiError("fail", "invalid", 500, "发送失败"));
    });
    await flush();

    // Must not auto-merge into the newer draft and must block both button click and Enter submit.
    expect(area().value).toBe("新正文");
    expect(pasteCards()).toHaveLength(1);
    expect(container.querySelector(".float-restore")?.textContent).toContain("发送失败");
    expect(sendButton().disabled).toBe(true);
    await act(async () => {
      area().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    });
    expect(onSend).toHaveBeenCalledTimes(1);

    // Merging keeps old-before-new order and lets the user submit once.
    await act(async () => {
      restoreButton("合并草稿").click();
    });
    expect(container.querySelector(".float-restore")).toBeNull();
    expect(area().value).toBe("旧正文\n\n新正文");
    expect(pasteCards()).toHaveLength(2);
    expect(sendButton().disabled).toBe(false);
    await submit();
    expect(onSend).toHaveBeenCalledTimes(2);
    expect(onSend).toHaveBeenLastCalledWith(`旧正文\n\n新正文\n\n${oldCard}\n\n${newCard}`);
  });

  it("preserves order and deduplicates colliding card ids on merge", async () => {
    let rejectSend!: (err: Error) => void;
    const onSend = vi.fn(
      () =>
        new Promise((_resolve, reject) => {
          rejectSend = reject;
        }),
    );
    const row = await renderComposer({ nativeId: "retry-dedupe", onSend });
    const first = "a".repeat(210);
    const second = "b".repeat(210);
    await pastePlain(first);
    const sentCard = getExtras(row.key).pastes[0]!;
    await act(async () => {
      sendButton().click();
    });

    // Simulate the same card id already present alongside a newer card before rejecting.
    saveExtras(row.key, {
      files: [],
      pastes: [
        { id: sentCard.id, content: "duplicate-id" },
        { id: "newer-card", content: second },
      ],
      goal: null,
    });
    await act(async () => {
      rejectSend(new CliApiError("fail", "invalid", 500, "发送失败"));
    });
    await flush();
    expect(container.querySelector(".float-restore")).not.toBeNull();

    await act(async () => {
      restoreButton("合并草稿").click();
    });
    expect(getExtras(row.key).pastes.map((entry) => entry.content)).toEqual([first, second]);
  });

  it("isolates failures when the same Composer instance is reused for another session and recovers on return", async () => {
    let rejectA!: (err: Error) => void;
    const onSendA = vi.fn(
      () =>
        new Promise((_resolve, reject) => {
          rejectA = reject;
        }),
    );
    const onSendB = vi.fn(async () => ({ turn: 1 }));
    const sessionA = session({ nativeId: "reuse-a" });
    const sessionB = session({ nativeId: "reuse-b" });
    const cardA = "x".repeat(220);

    await renderComposer({ session: sessionA, onSend: onSendA });
    await type("A旧正文");
    await pastePlain(cardA);
    await act(async () => {
      sendButton().click();
    });

    // Switch session prop on the same mounted instance while A is still in flight.
    await renderComposer({ session: sessionB, onSend: onSendB });
    expect(sendButton().disabled).toBe(true); // empty B
    await type("B正文");
    expect(sendButton().disabled).toBe(false); // A's in-flight send must not block B

    await act(async () => {
      rejectA(new CliApiError("fail-a", "invalid", 500, "A发送失败"));
    });
    await flush();

    // B stays clean, does not receive A's text/card/error, and can send normally.
    expect(area().value).toBe("B正文");
    expect(pasteCards()).toHaveLength(0);
    expect(container.querySelector("[role=alert]")).toBeNull();
    await submit();
    expect(onSendB).toHaveBeenCalledWith("B正文");

    // Returning to empty A directly restores A's failed draft and card.
    await renderComposer({ session: sessionA, onSend: onSendA });
    expect(area().value).toBe("A旧正文");
    expect(pasteCards()).toHaveLength(1);
    expect(container.querySelector(".float-restore")).toBeNull();
    expect(container.querySelector(".cli-composer-error")?.textContent).toBe("A发送失败");
  });

  it("recovers a failed send with a newer draft after unmounting and reopening the session, and keeps floating mode working", async () => {
    let rejectA!: (err: Error) => void;
    const onSendA = vi.fn(
      () =>
        new Promise((_resolve, reject) => {
          rejectA = reject;
        }),
    );
    const sessionA = session({ nativeId: "reopen-a" });
    const sessionB = session({ nativeId: "reopen-b" });
    const cardOld = "m".repeat(210);
    const cardNew = "k".repeat(210);

    await renderComposer({ session: sessionA, onSend: onSendA });
    await pastePlain(cardOld);
    await act(async () => {
      sendButton().click();
    });
    await type("A新正文");
    await pastePlain(cardNew);

    // Unmount A and mount B while A is still pending, then fail A.
    await act(async () => root.unmount());
    root = createRoot(container);
    await renderComposer({ session: sessionB });
    await act(async () => {
      rejectA(new CliApiError("fail-reopen", "invalid", 500, "离线失败"));
    });
    await flush();
    expect(area().value).toBe("");
    expect(container.querySelector("[role=alert]")).toBeNull();

    // Reopen A: shows merge/discard without overwriting A's new draft or card, and blocks send.
    await act(async () => root.unmount());
    root = createRoot(container);
    await renderComposer({ session: sessionA, onSend: onSendA });
    expect(area().value).toBe("A新正文");
    expect(pasteCards()).toHaveLength(1);
    expect(container.querySelector(".float-restore")?.textContent).toContain("离线失败");
    expect(sendButton().disabled).toBe(true);

    // Floating mode preserves the same merge/discard prompt and does not call onFloatSent on failure.
    let rejectFloat!: (err: Error) => void;
    const onFloatSent = vi.fn();
    const floatSession = session({ nativeId: "reopen-float" });
    await act(async () => root.unmount());
    root = createRoot(container);
    await renderComposer({
      session: floatSession,
      onFloatSent,
      onSend: () =>
        new Promise((_resolve, reject) => {
          rejectFloat = reject;
        }),
    });
    await type("浮窗旧");
    await pastePlain(cardOld);
    await act(async () => {
      sendButton().click();
    });
    await type("浮窗新");
    await act(async () => {
      rejectFloat(new CliApiError("float-fail", "invalid", 500, "浮窗失败"));
    });
    await flush();
    expect(onFloatSent).not.toHaveBeenCalled();
    expect(container.querySelector(".float-restore")?.textContent).toContain("浮窗失败");
    await act(async () => {
      restoreButton("丢弃上一条").click();
    });
    expect(area().value).toBe("浮窗新");
    expect(pasteCards()).toHaveLength(0);
  });

  it("keeps sending disabled when reopening a session whose send is still pending, then clears on resolve", async () => {
    let resolveSend!: (value: unknown) => void;
    const row = session({ nativeId: "reopen-pending" });
    await renderComposer({
      session: row,
      onSend: () =>
        new Promise((resolve) => {
          resolveSend = resolve;
        }),
    });
    await type("发送中");
    await act(async () => {
      sendButton().click();
    });

    await act(async () => root.unmount());
    root = createRoot(container);
    await renderComposer({ session: row });
    await type("下一条");
    expect(sendButton().disabled).toBe(true);

    await act(async () => {
      resolveSend({ turn: 1 });
    });
    await flush();
    expect(sendButton().disabled).toBe(false);
    expect(area().value).toBe("下一条");
  });

  it("keeps multi-mount composers for the same key synchronized on pending, failure, merge, and discard", async () => {
    const row = session({ nativeId: "dual-mount" });
    const container2 = document.createElement("div");
    document.body.append(container2);
    const root2 = createRoot(container2);
    const sendBtnIn = (host: HTMLElement) => host.querySelector<HTMLButtonElement>("button[aria-label=发送]")!;
    const restoreBtnIn = (host: HTMLElement, label: "合并草稿" | "丢弃上一条") =>
      [...host.querySelectorAll<HTMLButtonElement>(".float-restore button")].find(
        (button) => button.textContent === label,
      )!;
    try {
      let resolveFirst!: (value: unknown) => void;
      let rejectSecond!: (err: Error) => void;
      let rejectThird!: (err: Error) => void;
      let rejectFourth!: (err: Error) => void;
      const onSend = vi
        .fn<(_text: string) => Promise<unknown>>(async () => ({ turn: 9 }))
        .mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve; }))
        .mockImplementationOnce(() => new Promise((_resolve, reject) => { rejectSecond = reject; }))
        .mockImplementationOnce(() => new Promise((_resolve, reject) => { rejectThird = reject; }))
        .mockImplementationOnce(() => new Promise((_resolve, reject) => { rejectFourth = reject; }));
      const renderSecond = async () => {
        await act(async () => {
          root2.render(
            createElement(Composer, {
              session: row,
              onSend,
              onInterrupt: async () => ({}),
            }),
          );
        });
      };

      await renderComposer({ session: row, onSend });
      await renderSecond();

      // Resolving clears sending on both mounted instances (first is not overwritten by second).
      await type("第一条");
      await act(async () => {
        sendBtnIn(container).click();
      });
      await type("待发");
      expect(sendBtnIn(container).getAttribute("aria-busy")).toBe("true");
      expect(sendBtnIn(container2).getAttribute("aria-busy")).toBe("true");
      expect(sendBtnIn(container).disabled).toBe(true);
      await act(async () => {
        resolveFirst({ turn: 1 });
      });
      await flush();
      expect(sendBtnIn(container).getAttribute("aria-busy")).toBe("false");
      expect(sendBtnIn(container2).getAttribute("aria-busy")).toBe("false");
      expect(sendBtnIn(container).disabled).toBe(false);
      await type("");

      // Failing with a new draft shows and clears the merge banner across both instances without duplicating cards.
      const cardOld = "u".repeat(210);
      const cardNew = "v".repeat(210);
      await pastePlain(cardOld);
      await act(async () => {
        sendBtnIn(container).click();
      });
      await type("新草稿");
      await pastePlain(cardNew);
      await act(async () => {
        rejectSecond(new CliApiError("dual-fail", "invalid", 500, "双挂载失败"));
      });
      await flush();
      expect(sendBtnIn(container).getAttribute("aria-busy")).toBe("false");
      expect(sendBtnIn(container2).getAttribute("aria-busy")).toBe("false");
      expect(container.querySelector(".float-restore")).not.toBeNull();
      expect(container2.querySelector(".float-restore")).not.toBeNull();
      await act(async () => {
        restoreBtnIn(container, "合并草稿").click();
      });
      expect(container.querySelector(".float-restore")).toBeNull();
      expect(container2.querySelector(".float-restore")).toBeNull();
      expect(getExtras(row.key).pastes.map((entry) => entry.content)).toEqual([cardOld, cardNew]);
      expect(container2.querySelectorAll("[data-testid=paste-text-card]")).toHaveLength(2);
      expect(container2.querySelector<HTMLTextAreaElement>("textarea")!.value).toBe("新草稿");
      saveExtras(row.key, { files: [], pastes: [], goal: null });
      await type("");

      // Discarding from the second instance clears the banner on the first instance too.
      await pastePlain(cardOld);
      await act(async () => {
        sendBtnIn(container).click();
      });
      await type("留着");
      await act(async () => {
        rejectThird(new CliApiError("dual-discard", "invalid", 500, "可丢弃失败"));
      });
      await flush();
      await act(async () => {
        restoreBtnIn(container2, "丢弃上一条").click();
      });
      expect(container.querySelector(".float-restore")).toBeNull();
      expect(container2.querySelector(".float-restore")).toBeNull();
      await type("");

      // Failing with an empty box restores once without duplicating the card.
      await pastePlain(cardOld);
      await act(async () => {
        sendBtnIn(container).click();
      });
      await act(async () => {
        rejectFourth(new CliApiError("dual-empty", "invalid", 500, "空框失败"));
      });
      await flush();
      expect(getExtras(row.key).pastes.map((entry) => entry.content)).toEqual([cardOld]);
      expect(container2.querySelectorAll("[data-testid=paste-text-card]")).toHaveLength(1);
    } finally {
      await act(async () => root2.unmount());
      container2.remove();
    }
  });

  it("preserves subsequent skill and notes on failed send without auto-overwriting or cross-session note bleed", async () => {
    const makeNote = (id: string, body: string): Note => ({
      id,
      message: "m1",
      num: 1,
      start: 0,
      end: 2,
      quote: "选区",
      body,
    });
    fetchSkills.mockResolvedValue([
      { name: "review", description: "审查" },
      { name: "plan", description: "规划" },
    ]);
    const row = session({ nativeId: "skill-notes-retry" });
    let currentNotes: Note[] = [makeNote("n1", "旧注释")];
    storeNotes(row.key, currentNotes);
    let rejectFirst!: (err: Error) => void;
    let rejectSecond!: (err: Error) => void;
    const onSend = vi
      .fn<(_text: string) => Promise<unknown>>(async () => ({ turn: 1 }))
      .mockImplementationOnce(() => new Promise((_resolve, reject) => { rejectFirst = reject; }))
      .mockImplementationOnce(() => new Promise((_resolve, reject) => { rejectSecond = reject; }));
    const onNotes = vi.fn((next: Note[]) => {
      currentNotes = next;
      storeNotes(row.key, next);
    });
    const renderStateful = async (nextNotes: Note[] = currentNotes) => {
      currentNotes = nextNotes;
      await renderComposer({
        session: row,
        features: ["skills"],
        notes: currentNotes,
        onNotes,
        onSend,
      });
    };
    const pickSkill = async (name: string) => {
      await type(`/${name}`);
      await flush();
      await act(async () => {
        container.querySelector<HTMLButtonElement>(`button[data-skill-result="${name}"]`)!.click();
      });
      await flush();
    };

    await renderStateful();
    await pickSkill("review");
    await type("旧文");
    await act(async () => {
      sendButton().click();
    });
    expect(onNotes).toHaveBeenLastCalledWith([]);
    await renderStateful([]);

    // User adds a new note and selects a new skill while the first send is in flight.
    const n2 = makeNote("n2", "新注释");
    storeNotes(row.key, [n2]);
    await renderStateful([n2]);
    await pickSkill("plan");

    await act(async () => {
      rejectFirst(new CliApiError("sn-fail", "invalid", 500, "技能注释失败"));
    });
    await flush();
    expect(container.querySelector(".float-restore")?.textContent).toContain("技能注释失败");
    expect(container.querySelector(".na-skill-chip")?.textContent).toContain("/plan");
    expect(currentNotes.map((entry) => entry.id)).toEqual(["n2"]);

    await act(async () => {
      restoreButton("合并草稿").click();
    });
    expect(container.querySelector(".na-skill-chip")?.textContent).toContain("/plan");
    expect(area().value).toBe("/review\n\n旧文");
    expect(currentNotes.map((entry) => entry.id)).toEqual(["n1", "n2"]);

    // Discarding keeps subsequent skill and note intact when the failed send had neither.
    storeNotes(row.key, []);
    await renderStateful([]);
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-skill-chip")!.click();
    });
    await type("普通旧文");
    await act(async () => {
      sendButton().click();
    });
    const n3 = makeNote("n3", "保留注释");
    storeNotes(row.key, [n3]);
    await renderStateful([n3]);
    await pickSkill("plan");
    await act(async () => {
      rejectSecond(new CliApiError("sn-discard", "invalid", 500, "丢弃保留"));
    });
    await flush();
    expect(container.querySelector(".float-restore")).not.toBeNull();
    await act(async () => {
      restoreButton("丢弃上一条").click();
    });
    expect(container.querySelector(".na-skill-chip")?.textContent).toContain("/plan");
    expect(currentNotes.map((entry) => entry.id)).toEqual(["n3"]);

    // Switching back with a stale notes array reference from another session (mirrors useNotes effect timing)
    // must not leak that other session's notes into the restored draft.
    const staleRow = session({ nativeId: "skill-notes-stale" });
    const other = session({ nativeId: "skill-notes-other" });
    let rejectThird!: (err: Error) => void;
    const onSendThird = vi.fn(() => new Promise((_resolve, reject) => { rejectThird = reject; }));
    const onNotesRow = vi.fn();
    storeNotes(staleRow.key, [makeNote("nr", "A原注释")]);
    await renderComposer({ session: staleRow, notes: [makeNote("nr", "A原注释")], onNotes: onNotesRow, onSend: onSendThird });
    await act(async () => {
      sendButton().click();
    });
    storeNotes(staleRow.key, []);
    const staleOtherNotes = [makeNote("no", "B注释")];
    storeNotes(other.key, staleOtherNotes);
    await renderComposer({ session: other, notes: staleOtherNotes, onNotes: vi.fn() });
    await act(async () => {
      rejectThird(new CliApiError("stale-ref", "invalid", 500, "切回恢复"));
    });
    await flush();
    onNotesRow.mockClear();
    await renderComposer({ session: staleRow, notes: staleOtherNotes, onNotes: onNotesRow });
    expect(container.querySelector(".float-restore")).toBeNull();
    expect(onNotesRow).toHaveBeenCalledTimes(1);
    expect(onNotesRow).toHaveBeenCalledWith([expect.objectContaining({ id: "nr" })]);
  });
});

describe("fork takeover snapshot isolation and editable paste interception", () => {
  const blockedSession = (nativeId: string) =>
    session({
      nativeId,
      online: true,
      state: "idle",
      liveIn: "desktop",
      terminal: undefined,
      sendVia: undefined,
    });
  const restoreButton = (label: "合并草稿" | "丢弃上一条") =>
    [...container.querySelectorAll<HTMLButtonElement>(".float-restore button")].find(
      (button) => button.textContent === label,
    )!;
  const makeNote = (id: string, body: string): Note => ({
    id,
    message: "m1",
    num: 1,
    start: 0,
    end: 2,
    quote: "选区",
    body,
  });

  it("consumes only the snapshotted items on takeover success and preserves cards, text, and notes added while waiting", async () => {
    const src = blockedSession("tk-ok-src");
    const forked = session({ nativeId: "tk-ok-fork" });
    createdKeys.add(forked.key);
    const cardA = "a".repeat(210);
    const cardB = "b".repeat(210);
    const n1 = makeNote("tn1", "快照注释");
    const n2 = makeNote("tn2", "新增注释");
    storeNotes(src.key, [n1]);
    const onNotes = vi.fn((next: Note[]) => storeNotes(src.key, next));

    let resolveFork!: (key: CliSessionKey) => void;
    let preparedPayload: string | null = null;
    await renderComposer({
      session: src,
      notes: [n1],
      onNotes,
      onTakeover: async (prepare) => {
        const nextKey = await new Promise<CliSessionKey>((resolve) => { resolveFork = resolve; });
        preparedPayload = await prepare(nextKey);
      },
    });
    await type("旧");
    await pastePlain(cardA);
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    expect(container.querySelector<HTMLButtonElement>(".na-takeover-action")!.disabled).toBe(true);

    // Add card B, edit text, and append note n2 while waiting for fork creation.
    await type("旧改");
    await pastePlain(cardB);
    storeNotes(src.key, [n1, n2]);
    await renderComposer({ session: src, notes: [n1, n2], onNotes, onTakeover: vi.fn(async () => {}) });

    await act(async () => {
      resolveFork(forked.key);
    });
    await flush();
    expect(preparedPayload).toBe(`旧\n\n${cardA}\n\n引用「选区」\n注释：快照注释`);

    // Matches SessionPane.takeover finally calling onKeyChange(nextKey).
    await renderComposer({ session: forked, notes: readNotes(forked.key) });
    expect(getExtras(src.key).pastes).toEqual([]);
    expect(readNotes(src.key)).toEqual([]);
    expect(area().value).toBe("旧改");
    expect(getExtras(forked.key).pastes.map((entry) => entry.content)).toEqual([cardB]);
    expect(readNotes(forked.key).map((entry) => entry.id)).toEqual(["tn2"]);
  });

  it("keeps newly added cards separate behind merge/discard on failed takeover without overwriting target or other sessions", async () => {
    const cardA = "c".repeat(210);
    const cardB = "d".repeat(210);
    const cardD = "e".repeat(210);

    // 1. Target is empty: card B moves to forked key and card A waits behind merge/discard.
    const src1 = blockedSession("tk-fail-src1");
    const fork1 = session({ nativeId: "tk-fail-fork1" });
    createdKeys.add(fork1.key);
    let resolveFork1!: (key: CliSessionKey) => void;
    await renderComposer({
      session: src1,
      onTakeover: async (prepare) => {
        const nextKey = await new Promise<CliSessionKey>((resolve) => { resolveFork1 = resolve; });
        expect(await prepare(nextKey)).toBe(`旧\n\n${cardA}`);
        throw new Error("分支发送失败");
      },
    });
    await type("旧");
    await pastePlain(cardA);
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    await pastePlain(cardB);
    await act(async () => {
      resolveFork1(fork1.key);
    });
    await flush();
    await renderComposer({ session: fork1 });
    expect(area().value).toBe("");
    expect(getExtras(fork1.key).pastes.map((entry) => entry.content)).toEqual([cardB]);
    expect(container.querySelector(".float-restore")?.textContent).toContain("分支发送失败");
    expect(sendButton().disabled).toBe(true);
    await act(async () => {
      restoreButton("合并草稿").click();
    });
    expect(area().value).toBe("旧");
    expect(getExtras(fork1.key).pastes.map((entry) => entry.content)).toEqual([cardA, cardB]);

    // 2. Target already has draft D: D is untouched, A is behind merge/discard, and B stays on src2.
    const src2 = blockedSession("tk-fail-src2");
    const fork2 = session({ nativeId: "tk-fail-fork2" });
    createdKeys.add(fork2.key);
    saveExtras(fork2.key, { files: [], pastes: [createPastedTextCard(cardD)], goal: null });
    let resolveFork2!: (key: CliSessionKey) => void;
    await renderComposer({
      session: src2,
      onTakeover: async (prepare) => {
        const nextKey = await new Promise<CliSessionKey>((resolve) => { resolveFork2 = resolve; });
        await prepare(nextKey);
        throw new Error("目标冲突");
      },
    });
    await pastePlain(cardA);
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    await pastePlain(cardB);
    await act(async () => {
      resolveFork2(fork2.key);
    });
    await flush();
    await renderComposer({ session: fork2 });
    expect(getExtras(fork2.key).pastes.map((entry) => entry.content)).toEqual([cardD]);
    expect(container.querySelector(".float-restore")?.textContent).toContain("目标冲突");
    expect(getExtras(src2.key).pastes.map((entry) => entry.content)).toEqual([cardB]);

    // 3. Switching away to session C while takeover is pending leaves C unblocked and untouched.
    const src3 = blockedSession("tk-fail-src3");
    const fork3 = session({ nativeId: "tk-fail-fork3" });
    const other = session({ nativeId: "tk-fail-other" });
    createdKeys.add(fork3.key);
    let resolveFork3!: (key: CliSessionKey) => void;
    await renderComposer({
      session: src3,
      onTakeover: async (prepare) => {
        const nextKey = await new Promise<CliSessionKey>((resolve) => { resolveFork3 = resolve; });
        await prepare(nextKey);
        throw new Error("后台接管失败");
      },
    });
    await pastePlain(cardA);
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    const onSendOther = vi.fn(async () => ({ turn: 1 }));
    await renderComposer({ session: other, onSend: onSendOther });
    await type("C正常发送");
    expect(sendButton().disabled).toBe(false);
    await submit();
    expect(onSendOther).toHaveBeenCalledWith("C正常发送");
    await type("C保留");
    await act(async () => {
      resolveFork3(fork3.key);
    });
    await flush();
    expect(area().value).toBe("C保留");
    expect(pasteCards()).toHaveLength(0);
    expect(container.querySelector("[role=alert]")).toBeNull();

    // 4. Failing before prepare (fork creation error) keeps both A and B untouched on src4.
    const src4 = blockedSession("tk-fail-src4");
    let rejectFork4!: (err: Error) => void;
    await renderComposer({
      session: src4,
      onTakeover: () => new Promise<void>((_resolve, reject) => { rejectFork4 = reject; }),
    });
    await pastePlain(cardA);
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    await pastePlain(cardB);
    await act(async () => {
      rejectFork4(new Error("创建分支失败"));
    });
    await flush();
    expect(getExtras(src4.key).pastes.map((entry) => entry.content)).toEqual([cardA, cardB]);
    expect(container.querySelector(".cli-composer-error")?.textContent).toBe("创建分支失败");

    // 5. Failing inside prepare before snapshot consumption (upload failure) moves A once without duplicating.
    const src5 = blockedSession("tk-fail-src5");
    const fork5 = session({ nativeId: "tk-fail-fork5" });
    createdKeys.add(fork5.key);
    const png = new File([new Uint8Array([1, 2, 3])], "fail.png", { type: "image/png" });
    uploadAttachment.mockRejectedValueOnce(new Error("上传失败"));
    let resolveFork5!: (key: CliSessionKey) => void;
    await renderComposer({
      session: src5,
      features: ["attach"],
      onTakeover: async (prepare) => {
        const nextKey = await new Promise<CliSessionKey>((resolve) => { resolveFork5 = resolve; });
        await prepare(nextKey);
      },
    });
    await pastePlain(cardA);
    await pastePlain("", { items: [{ kind: "file", type: png.type, getAsFile: () => png }], files: [png] });
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    await pastePlain(cardB);
    await act(async () => {
      resolveFork5(fork5.key);
    });
    await flush();
    expect(getExtras(src5.key).pastes).toEqual([]);
    await renderComposer({ session: fork5 });
    expect(getExtras(fork5.key).pastes.map((entry) => entry.content)).toEqual([cardB]);
    expect(container.querySelector(".float-restore")?.textContent).toContain("上传失败");
  });

  it("matches paste interception to textarea editability while Stop is in flight and on read-only side drafts", async () => {
    let resolveInterrupt!: (value: unknown) => void;
    const runningRow = session({ nativeId: "stop-paste", state: "running" });
    await renderComposer({
      session: runningRow,
      onInterrupt: () => new Promise((resolve) => { resolveInterrupt = resolve; }),
    });
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="停止"]')!.click();
    });
    expect(area().readOnly).toBe(false);

    const longText = "p".repeat(220);
    const textEvent = await pastePlain(longText);
    expect(textEvent.defaultPrevented).toBe(true);
    expect(area().value).toBe("");
    expect(pasteCards()).toHaveLength(1);
    const cardButtons = [...pasteCards()[0]!.querySelectorAll<HTMLButtonElement>("button")];
    expect(cardButtons.length).toBeGreaterThan(0);
    expect(cardButtons.every((button) => !button.disabled)).toBe(true);

    const png = new File([new Uint8Array([4, 5, 6])], "stop.png", { type: "image/png" });
    const mediaEvent = await pastePlain("", {
      items: [{ kind: "file", type: png.type, getAsFile: () => png }],
      files: [png],
    });
    expect(mediaEvent.defaultPrevented).toBe(true);
    expect(container.querySelectorAll(".na-file-chip[data-image]")).toHaveLength(1);
    expect(sendButton().disabled).toBe(true);

    await act(async () => {
      resolveInterrupt({});
    });
    await flush();
    expect(sendButton().disabled).toBe(false);

    // Side draft with busy=true sets textarea readOnly=true; paste returns early without intercepting.
    createdKeys.add("side-busy");
    await renderComposer({
      session: session({ nativeId: "side-parent" }),
      draft: {
        id: "side-busy",
        quote: "片段",
        model: "claude-sonnet",
        effort: "标准",
        busy: true,
        configure: vi.fn(),
      },
    });
    expect(area().readOnly).toBe(true);
    const blockedEvent = await pastePlain(longText);
    expect(blockedEvent.defaultPrevented).toBe(false);
    expect(pasteCards()).toHaveLength(0);
  });

  it("enforces the 5-media limit (picked + restored) before send, start, upload, and takeover without dropping drafts", async () => {
    const png = (name: string) => new File([new Uint8Array([1, 2, 3])], name, { type: "image/png" });
    const restored = (id: string, kind: "image" | "video" | "file") => ({
      id,
      kind,
      name: `${id}.${kind === "file" ? "txt" : kind === "video" ? "mp4" : "png"}`,
      reference: `${id}-ref`,
    });
    const pasteFiles = (files: File[]) =>
      pastePlain("", { items: files.map((file) => ({ kind: "file", type: file.type, getAsFile: () => file })), files });

    // Normal session: send 5 images, add 1 while pending, fail and merge -> 6 blocked until 1 is removed.
    const normal = session({ nativeId: "media-cap-normal" });
    let rejectFirst!: (err: Error) => void;
    const onSend = vi
      .fn<(_text: string) => Promise<unknown>>(async () => ({ turn: 2 }))
      .mockImplementationOnce(() => new Promise((_resolve, reject) => { rejectFirst = reject; }));
    await renderComposer({ session: normal, onSend });
    await pasteFiles([png("1.png"), png("2.png"), png("3.png"), png("4.png"), png("5.png")]);
    await submit();
    await pasteFiles([png("6.png")]);
    await act(async () => {
      rejectFirst(new CliApiError("m-fail", "invalid", 500, "发送失败"));
    });
    await flush();
    await act(async () => {
      restoreButton("合并草稿").click();
    });
    expect(getExtras(normal.key).files).toHaveLength(6);
    uploadAttachment.mockClear();
    onSend.mockClear();
    await submit();
    expect(uploadAttachment).not.toHaveBeenCalled();
    expect(onSend).not.toHaveBeenCalled();
    expect(getExtras(normal.key).files).toHaveLength(6);
    expect(container.querySelector(".cli-composer-error")?.textContent).toContain("最多添加 5 个图片或视频");
    expect(container.querySelector(".cli-composer-error")?.textContent).toContain("移除");
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-file-remove")!.click();
    });
    expect(container.querySelector(".cli-composer-error")).toBeNull();
    await submit();
    expect(onSend).toHaveBeenCalledTimes(1);

    // Floating, starter, and takeover all count picked + restored images/videos together before any request.
    const overMedia = () => ({
      files: ["f1", "f2", "f3"].map((id) => ({ id, file: png(`${id}.png`) })),
      restored: [restored("r1", "image"), restored("r2", "image"), restored("rv1", "video")],
      pastes: [],
      goal: null,
    });
    const floatRow = session({ nativeId: "media-cap-float" });
    createdKeys.add(floatRow.key);
    saveExtras(floatRow.key, overMedia());
    const onFloatSend = vi.fn(async () => ({ turn: 1 }));
    uploadAttachment.mockClear();
    await renderComposer({ session: floatRow, onFloatSent: vi.fn(), onSend: onFloatSend });
    await submit();
    expect(onFloatSend).not.toHaveBeenCalled();
    expect(uploadAttachment).not.toHaveBeenCalled();
    expect(container.querySelector(".cli-composer-error")?.textContent).toContain("移除");

    const starterRow = session({ nativeId: "media-cap-starter" });
    createdKeys.add(starterRow.key);
    saveExtras(starterRow.key, overMedia());
    const onStart = vi.fn();
    await renderComposer({ session: starterRow, starter: { ready: true, onStart } });
    await submit();
    expect(onStart).not.toHaveBeenCalled();
    expect(getExtras(starterRow.key).files).toHaveLength(3);
    expect(container.querySelector(".cli-composer-error")?.textContent).toContain("移除");

    const tkRow = blockedSession("media-cap-takeover");
    createdKeys.add(tkRow.key);
    saveExtras(tkRow.key, overMedia());
    const onTakeover = vi.fn(async () => {});
    uploadAttachment.mockClear();
    await renderComposer({ session: tkRow, features: ["attach"], onTakeover });
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    await flush();
    expect(onTakeover).not.toHaveBeenCalled();
    expect(uploadAttachment).not.toHaveBeenCalled();
    expect(getExtras(tkRow.key).files).toHaveLength(3);
    expect(container.querySelector(".cli-composer-error")?.textContent).toContain("移除");

    // Non-media files do not count toward the 5-media cap.
    const exactRow = session({ nativeId: "media-cap-exact" });
    createdKeys.add(exactRow.key);
    saveExtras(exactRow.key, {
      files: [
        ...["e1", "e2", "e3"].map((id) => ({ id, file: png(`${id}.png`) })),
        { id: "t1", file: new File(["hello"], "note.txt", { type: "text/plain" }) },
      ],
      restored: [restored("ri", "image"), restored("rv", "video"), restored("rf", "file")],
      pastes: [],
      goal: null,
    });
    const onExactSend = vi.fn(async () => ({ turn: 1 }));
    await renderComposer({ session: exactRow, onSend: onExactSend });
    await submit();
    expect(onExactSend).toHaveBeenCalledTimes(1);
  });

  it("locks only snapshotted paste cards during fork takeover (including stale preview callbacks) and unlocks after finish", async () => {
    const cardA = "x".repeat(210);
    const cardB = "y".repeat(210);
    const removeBtn = (index: number) => pasteCards()[index]!.querySelector<HTMLButtonElement>(".paste-card-remove")!;

    // External preview callbacks captured before takeover are blocked only for snapshotted card A on src.
    const src = blockedSession("tk-lock-src");
    const other = session({ nativeId: "tk-lock-other" });
    createdKeys.add(other.key);
    let expandA!: () => void;
    let removeA!: () => void;
    let rejectFork!: (err: Error) => void;
    const onTakeover = vi.fn(() => new Promise<void>((_resolve, reject) => { rejectFork = reject; }));
    await renderComposer({
      session: src,
      onTakeover,
      onInspectPaste: (_card, onExpand, onRemove) => {
        expandA = onExpand;
        removeA = onRemove;
      },
    });
    await pastePlain(cardA);
    const savedA = getExtras(src.key).pastes[0]!;
    await act(async () => {
      pasteCards()[0]!.querySelector<HTMLButtonElement>(".paste-card-main")!.click();
    });
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    expect(removeBtn(0).disabled).toBe(true);
    await act(async () => {
      expandA();
      removeA();
    });
    expect(area().value).toBe("");
    expect(getExtras(src.key).pastes.map((entry) => entry.id)).toEqual([savedA.id]);

    // Typing and newly pasted card B stay fully editable/removable while A remains locked.
    await type("新增");
    await pastePlain(cardB);
    expect(removeBtn(0).disabled).toBe(true);
    expect(removeBtn(1).disabled).toBe(false);
    await act(async () => {
      removeBtn(1).click();
    });
    expect(getExtras(src.key).pastes.map((entry) => entry.id)).toEqual([savedA.id]);

    // Lock is scoped per key: another session reusing the same card id stays unlocked; returning keeps A locked.
    saveExtras(other.key, { files: [], pastes: [savedA], goal: null });
    await renderComposer({ session: other });
    expect(removeBtn(0).disabled).toBe(false);
    await act(async () => {
      expandA();
    });
    expect(area().value).toBe("");
    await renderComposer({ session: src, onTakeover });
    expect(removeBtn(0).disabled).toBe(true);

    // Rejecting takeover unlocks A so both remove button and previously captured expand callback work again.
    await act(async () => {
      rejectFork(new Error("建分支失败"));
    });
    await flush();
    expect(removeBtn(0).disabled).toBe(false);
    area().blur();
    await act(async () => {
      expandA();
    });
    expect(area().value).toBe(`新增\n${cardA}`);
    expect(getExtras(src.key).pastes).toEqual([]);

    // Built-in preview dialog hides expand/remove for locked A while keeping copy, and failed merge has only one A.
    const src2 = blockedSession("tk-lock-src2");
    const fork2 = session({ nativeId: "tk-lock-fork2" });
    createdKeys.add(fork2.key);
    let resolveFork2!: (key: CliSessionKey) => void;
    await renderComposer({
      session: src2,
      onTakeover: async (prepare) => {
        const nextKey = await new Promise<CliSessionKey>((resolve) => { resolveFork2 = resolve; });
        expect(await prepare(nextKey)).toBe(cardA);
        throw new Error("发送失败");
      },
    });
    await pastePlain(cardA);
    await act(async () => {
      pasteCards()[0]!.querySelector<HTMLButtonElement>(".paste-card-main")!.click();
    });
    const dialogLabels = () =>
      [...container.querySelectorAll<HTMLButtonElement>("dialog.paste-preview-dialog button")].map((b) => b.textContent?.trim());
    expect(dialogLabels()).toEqual(expect.arrayContaining(["展开编辑", "复制", "移除"]));
    await act(async () => {
      container.querySelector<HTMLButtonElement>(".na-takeover-action")!.click();
    });
    expect(dialogLabels()).not.toContain("展开编辑");
    expect(dialogLabels()).not.toContain("移除");
    expect(dialogLabels()).toContain("复制");
    await pastePlain(cardB);
    await act(async () => {
      resolveFork2(fork2.key);
    });
    await flush();
    await renderComposer({ session: fork2 });
    expect(area().value).toBe("");
    await act(async () => {
      restoreButton("合并草稿").click();
    });
    expect(area().value).toBe("");
    expect(getExtras(fork2.key).pastes.map((entry) => entry.content)).toEqual([cardA, cardB]);
    expect(removeBtn(0).disabled).toBe(false);
  });
});
