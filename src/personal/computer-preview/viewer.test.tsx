// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  PREVIEW_MAX_JPEG_BYTES,
  VIEWER_FRAME_HEADER_BYTES,
  VIEWER_FRAME_KIND,
  encodeViewerFrame,
} from "../../../shared/computer-preview";
import { ComputerPreviewEntry } from "./ComputerPreviewEntry";
import { ComputerPreviewSurface, ComputerPreviewViewer } from "./ComputerPreviewViewer";
import { CLOSE_TRY_AGAIN, CLOSE_UNAUTHORIZED, createComputerPreviewState } from "./state";
import type { SocketLike } from "./stream";

function makeJpeg(width: number, height: number, tag = 0): Uint8Array {
  return new Uint8Array([
    0xff, 0xd8,
    0xff, 0xc0, 0x00, 0x0b, 0x08,
    (height >> 8) & 0xff, height & 0xff,
    (width >> 8) & 0xff, width & 0xff,
    0x01, 0x01, 0x11, 0x00,
    0xff, 0xfe, 0x00, 0x03, tag & 0xff,
    0xff, 0xd9,
  ]);
}

function makeRawFrame(seq: number, width: number, height: number, capturedAt: number, jpeg: Uint8Array): Uint8Array {
  const out = new Uint8Array(VIEWER_FRAME_HEADER_BYTES + jpeg.byteLength);
  const view = new DataView(out.buffer);
  view.setUint8(0, VIEWER_FRAME_KIND);
  view.setUint32(1, seq, true);
  view.setUint16(5, width, true);
  view.setUint16(7, height, true);
  view.setFloat64(9, capturedAt, true);
  out.set(jpeg, VIEWER_FRAME_HEADER_BYTES);
  return out;
}

class FakeSocket implements SocketLike {
  binaryType = "blob";
  readyState = 0;
  onopen: SocketLike["onopen"] = null;
  onmessage: SocketLike["onmessage"] = null;
  onclose: SocketLike["onclose"] = null;
  onerror: SocketLike["onerror"] = null;
  sent: string[] = [];
  closed: number | undefined;
  send(data: string) {
    this.sent.push(data);
  }
  close(code?: number) {
    this.closed = code ?? 1000;
    this.readyState = 3;
  }
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
  receive(data: unknown) {
    this.onmessage?.({ data });
  }
  drop(code = 1006) {
    this.readyState = 3;
    this.onclose?.({ code });
  }
}

class FakeImage {
  static instances: FakeImage[] = [];
  onload: (() => void) | null = null;
  onerror: (() => void) | null = null;
  private _src = "";
  constructor() {
    FakeImage.instances.push(this);
  }
  get src() {
    return this._src;
  }
  set src(value: string) {
    this._src = value;
  }
  finishLoad() {
    this.onload?.();
  }
  finishError() {
    this.onerror?.();
  }
}

let container: HTMLDivElement;
let root: Root;
let createdBlobs: string[];
let revokedBlobs: string[];
let originalCreateObjectURL: typeof URL.createObjectURL;
let originalRevokeObjectURL: typeof URL.revokeObjectURL;

function setDocumentVisibility(hidden: boolean) {
  Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    value: hidden ? "hidden" : "visible",
  });
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  setDocumentVisibility(false);
  FakeImage.instances = [];
  vi.stubGlobal("Image", FakeImage);
  createdBlobs = [];
  revokedBlobs = [];
  originalCreateObjectURL = URL.createObjectURL;
  originalRevokeObjectURL = URL.revokeObjectURL;
  let seq = 0;
  URL.createObjectURL = () => {
    const url = `blob:cpv-${++seq}`;
    createdBlobs.push(url);
    return url;
  };
  URL.revokeObjectURL = (url: string) => {
    revokedBlobs.push(url);
  };
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => {
    root.unmount();
  });
  container.remove();
  setDocumentVisibility(false);
  URL.createObjectURL = originalCreateObjectURL;
  URL.revokeObjectURL = originalRevokeObjectURL;
  vi.unstubAllGlobals();
});

describe("ComputerPreviewEntry", () => {
  it("renders accessible label, fallback device name, and triggers onOpen", () => {
    const onOpen = vi.fn();
    act(() => {
      root.render(createElement(ComputerPreviewEntry, { deviceName: "Fan 的 Mac mini", onOpen }));
    });
    const button = container.querySelector<HTMLButtonElement>("button.cpv-entry");
    expect(button).not.toBeNull();
    expect(button?.getAttribute("aria-label")).toBe("正在操作 Fan 的 Mac mini，查看实时画面");
    expect(button?.textContent).toContain("正在操作 Fan 的 Mac mini");
    expect(button?.textContent).toContain("点按查看实时画面");
    expect(button?.textContent).toContain("查看");

    act(() => {
      button?.click();
    });
    expect(onOpen).toHaveBeenCalledTimes(1);

    act(() => {
      root.render(createElement(ComputerPreviewEntry, { deviceName: "", subtitle: "  打开 PR #34  ", onOpen }));
    });
    expect(container.querySelector("button.cpv-entry")?.getAttribute("aria-label")).toBe("正在操作 电脑，查看实时画面");
    expect(container.querySelector(".cpv-entry-subtitle")?.textContent).toBe("打开 PR #34");
  });
});

describe("ComputerPreviewViewer", () => {
  it("portals to body, focuses close button, drops intermediate frames, revokes old blob URLs, and closes on Escape", async () => {
    const sockets: FakeSocket[] = [];
    const onClose = vi.fn();
    const cancelDeferred: { reject?: (err: Error) => void } = {};
    const onCancelTask = vi.fn(
      () =>
        new Promise<void>((_resolve, reject) => {
          cancelDeferred.reject = reject;
        }),
    );

    act(() => {
      root.render(
        createElement(ComputerPreviewViewer, {
          taskId: "t1",
          deviceId: "d1",
          deviceName: "Fan 的 Mac mini",
          onClose,
          onCancelTask,
          createSocket: () => {
            const socket = new FakeSocket();
            sockets.push(socket);
            return socket;
          },
        }),
      );
    });

    const dialog = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog?.getAttribute("aria-modal")).toBe("true");
    expect(dialog?.getAttribute("aria-label")).toBe("实时画面");

    const closeBtn = dialog?.querySelector<HTMLButtonElement>("button.cpv-close-btn");
    expect(document.activeElement).toBe(closeBtn);

    const ws = sockets[0]!;
    act(() => {
      ws.open();
      ws.receive(JSON.stringify({ type: "state", taskId: "t1", status: "live", app: "Safari", title: "PR" }));
    });

    // 连发三帧：第 1 帧解码中时，第 2 帧被第 3 帧顶掉丢弃，只解码第 1 帧与第 3 帧
    const mkFrame = (seq: number) =>
      encodeViewerFrame({ seq, width: 640, height: 420, capturedAt: seq * 1000, jpeg: makeJpeg(640, 420, seq) });

    act(() => {
      ws.receive(mkFrame(1).buffer);
      ws.receive(mkFrame(2).buffer);
      ws.receive(mkFrame(3).buffer);
    });
    expect(createdBlobs).toEqual(["blob:cpv-1"]);
    expect(FakeImage.instances).toHaveLength(1);

    // 第 1 帧解码完成，立即显示并开始解码最新的第 3 帧（跳过第 2 帧）
    act(() => {
      FakeImage.instances[0]!.finishLoad();
    });
    expect(createdBlobs).toEqual(["blob:cpv-1", "blob:cpv-2"]);
    expect(dialog?.querySelector<HTMLImageElement>("img.cpv-frame-img")?.getAttribute("src")).toBe("blob:cpv-1");
    expect(revokedBlobs).toEqual([]);

    // 第 3 帧解码完成并通知 <img> onLoad 后再回收旧的 blob:cpv-1
    act(() => {
      FakeImage.instances[1]!.finishLoad();
    });
    const imgEl = dialog?.querySelector<HTMLImageElement>("img.cpv-frame-img");
    expect(imgEl?.getAttribute("src")).toBe("blob:cpv-2");
    act(() => {
      imgEl?.dispatchEvent(new Event("load"));
    });
    expect(revokedBlobs).toEqual(["blob:cpv-1"]);

    // 点击停止按钮进入 stopping 状态，失败后显示接口错误消息并恢复按钮
    const stopBtn = dialog?.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop");
    expect(stopBtn?.textContent).toContain("停止");
    act(() => {
      stopBtn?.click();
    });
    expect(onCancelTask).toHaveBeenCalledWith("t1");
    expect(dialog?.querySelector("button.cpv-action-btn")?.textContent).toContain("正在停止…");
    expect(dialog?.querySelector<HTMLButtonElement>("button.cpv-action-btn")?.disabled).toBe(true);

    await act(async () => {
      cancelDeferred.reject?.(new Error("设备离线，无法停止"));
      await Promise.resolve();
    });
    expect(dialog?.querySelector(".cpv-stop-error")?.textContent).toBe("设备离线，无法停止");
    expect(dialog?.querySelector<HTMLButtonElement>("button.cpv-action-btn")?.disabled).toBe(false);

    // 收到 ended 后底部按钮切换为「关闭」并清空残留 stopError
    act(() => {
      ws.receive(JSON.stringify({ type: "state", taskId: "t1", status: "ended", reason: "cancelled" }));
    });
    expect(dialog?.querySelector("button.cpv-action-btn.is-close")?.textContent).toBe("关闭");
    expect(dialog?.querySelector(".cpv-stop-error")).toBeNull();

    // 按 Escape 关闭并释放剩余 blob URL 与断开 WS
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(ws.closed).toBe(1000);
    expect(revokedBlobs).toContain("blob:cpv-2");
  });

  it("clears old frame/title/pointer on device switch or waiting and discards in-flight decode", () => {
    const sockets: FakeSocket[] = [];
    act(() => {
      root.render(
        createElement(ComputerPreviewViewer, {
          taskId: "t2",
          deviceId: "mac-a",
          deviceName: "Mac A",
          onClose: vi.fn(),
          createSocket: () => {
            const socket = new FakeSocket();
            sockets.push(socket);
            return socket;
          },
        }),
      );
    });

    const dialog = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
    const ws = sockets[0]!;
    const mkFrame = (seq: number) =>
      encodeViewerFrame({ seq, width: 640, height: 420, capturedAt: seq * 1000, jpeg: makeJpeg(640, 420, seq) });

    act(() => {
      ws.open();
      ws.receive(
        JSON.stringify({
          type: "state",
          taskId: "t2",
          status: "live",
          deviceId: "mac-a",
          deviceName: "Mac A",
          app: "Safari",
          title: "GitHub",
        }),
      );
      ws.receive(mkFrame(1).buffer);
    });

    // 首帧显示后附加点击标记，再入队一帧在途解码
    act(() => {
      FakeImage.instances[0]!.finishLoad();
      ws.receive(
        JSON.stringify({
          type: "step",
          callId: "c-click",
          text: "点击",
          status: "done",
          at: 100,
          pointer: { x: 0.5, y: 0.5 },
        }),
      );
      ws.receive(mkFrame(2).buffer);
    });
    expect(dialog.querySelector("img.cpv-frame-img")).not.toBeNull();
    expect(dialog.querySelector(".cpv-window-subtitle")?.textContent).toBe("Safari · GitHub");
    expect(dialog.querySelector(".cpv-pointer")).not.toBeNull();
    const inFlightImg = FakeImage.instances[1]!;

    // 切到 Mac B 的 waiting：旧画面、旧标题、点击标记全部清空，并展示等待占位
    act(() => {
      ws.receive(
        JSON.stringify({
          type: "state",
          taskId: "t2",
          status: "waiting",
          deviceId: "mac-b",
          deviceName: "Mac B",
        }),
      );
    });
    expect(dialog.querySelector("img.cpv-frame-img")).toBeNull();
    expect(dialog.querySelector(".cpv-window-subtitle")).toBeNull();
    expect(dialog.querySelector(".cpv-pointer")).toBeNull();
    expect(dialog.querySelector(".cpv-device-name")?.textContent).toBe("Mac B");
    expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).toBe("等待 bot 选中窗口");
    expect(revokedBlobs).toContain("blob:cpv-1");
    expect(revokedBlobs).toContain("blob:cpv-2");

    // 即使在途解码对象稍后触发 finishLoad，也绝不能把 waiting 翻回 live 或显示旧帧
    act(() => {
      inFlightImg.finishLoad();
    });
    expect(dialog.querySelector("img.cpv-frame-img")).toBeNull();
    expect(dialog.querySelector(".cpv-status-pill")?.textContent).toBe("等待画面");
  });

  it("disconnects when document becomes hidden, reconnects when visible, and skips reconnect after ended", () => {
    const sockets: FakeSocket[] = [];
    act(() => {
      root.render(
        createElement(ComputerPreviewViewer, {
          taskId: "t3",
          deviceId: "mac-a",
          deviceName: "Mac A",
          onClose: vi.fn(),
          createSocket: () => {
            const socket = new FakeSocket();
            sockets.push(socket);
            return socket;
          },
        }),
      );
    });

    const dialog = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
    expect(sockets).toHaveLength(1);
    act(() => {
      sockets[0]!.open();
      sockets[0]!.receive(JSON.stringify({ type: "state", taskId: "t3", status: "live", deviceId: "mac-a" }));
    });
    expect(dialog.querySelector(".cpv-status-pill")?.textContent).toBe("实时");

    // 页面切后台：立即断开推流，不再显示「实时」
    act(() => {
      setDocumentVisibility(true);
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(sockets[0]!.closed).toBe(1000);
    expect(dialog.querySelector(".cpv-status-pill")?.textContent).toBe("重连中");

    // 回到可见：主动重建连接，收到首个状态前保持「重连中」
    act(() => {
      setDocumentVisibility(false);
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(sockets).toHaveLength(2);
    act(() => {
      sockets[1]!.open();
    });
    expect(dialog.querySelector(".cpv-status-pill")?.textContent).toBe("重连中");
    act(() => {
      sockets[1]!.receive(JSON.stringify({ type: "state", taskId: "t3", status: "live", deviceId: "mac-a" }));
    });
    expect(dialog.querySelector(".cpv-status-pill")?.textContent).toBe("实时");

    // 任务结束后再切后台→回前台，不再建立新连接
    act(() => {
      sockets[1]!.receive(JSON.stringify({ type: "state", taskId: "t3", status: "ended", reason: "finished" }));
      setDocumentVisibility(true);
      document.dispatchEvent(new Event("visibilitychange"));
      setDocumentVisibility(false);
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(sockets).toHaveLength(2);
  });

  it("keeps connecting placeholder on initial reconnect, drops >1.5MB frames, and clears stopError on 4401", async () => {
    vi.useFakeTimers();
    try {
      const sockets: FakeSocket[] = [];
      const onCancelTask = vi.fn(() => Promise.reject(new Error("取消超时")));
      act(() => {
        root.render(
          createElement(ComputerPreviewViewer, {
            taskId: "t4",
            deviceId: "mac-a",
            deviceName: "Mac A",
            onClose: vi.fn(),
            onCancelTask,
            createSocket: () => {
              const socket = new FakeSocket();
              sockets.push(socket);
              return socket;
            },
          }),
        );
      });

      const dialog = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
      expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).toBe("正在连接画面…");

      // 首次建连失败进入重连（尚未收到 viewerStatus）：占位仍复用「正在连接画面…」而非「等待 bot 选中窗口」
      act(() => {
        sockets[0]!.drop(1006);
      });
      expect(dialog.querySelector(".cpv-status-pill")?.textContent).toBe("重连中");
      expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).toBe("正在连接画面…");

      // 退避重连后连上新 socket，收到超限帧（> 1.5 MB）：直接丢弃，不创建 Blob URL 也不触发解码
      act(() => {
        vi.advanceTimersByTime(600);
      });
      expect(sockets).toHaveLength(2);
      const ws2 = sockets[1]!;
      act(() => {
        ws2.open();
        ws2.receive(JSON.stringify({ type: "state", taskId: "t4", status: "live", deviceId: "mac-a" }));
        const oversized = makeRawFrame(1, 960, 600, 1_000, new Uint8Array(PREVIEW_MAX_JPEG_BYTES + 1));
        ws2.receive(oversized.buffer);
      });
      expect(createdBlobs).toEqual([]);
      expect(FakeImage.instances).toHaveLength(0);

      // 停止失败后显示报错，收到 4401 登录失效结束时清空残留 stopError
      await act(async () => {
        dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
        await Promise.resolve();
      });
      expect(dialog.querySelector(".cpv-stop-error")?.textContent).toBe("取消超时");

      act(() => {
        ws2.drop(CLOSE_UNAUTHORIZED);
      });
      expect(dialog.querySelector(".cpv-stop-error")).toBeNull();
      expect(dialog.querySelector("button.cpv-action-btn.is-close")?.textContent).toBe("关闭");
    } finally {
      vi.useRealTimers();
    }
  });

  it("scrubs frame and metadata on 4401 and nex-session-expired, and masks privacy pauses with platform copy", () => {
    const sockets: FakeSocket[] = [];
    const onExpired = vi.fn();
    window.addEventListener("nex-session-expired", onExpired);
    try {
      act(() => {
        root.render(
          createElement(ComputerPreviewViewer, {
            taskId: "t5",
            deviceId: "win-1",
            deviceName: "Office PC",
            devicePlatform: "windows",
            onClose: vi.fn(),
            createSocket: () => {
              const socket = new FakeSocket();
              sockets.push(socket);
              return socket;
            },
          }),
        );
      });
      const dialog = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
      expect(dialog.querySelector(".cpv-topbar > .cpv-drag-region")).not.toBeNull();
      const ws = sockets[0]!;
      const frame = (seq: number) =>
        encodeViewerFrame({ seq, width: 640, height: 420, capturedAt: seq * 1000, jpeg: makeJpeg(640, 420, seq) });

      act(() => {
        ws.open();
        ws.receive(
          JSON.stringify({
            type: "state",
            taskId: "t5",
            status: "live",
            deviceId: "win-1",
            deviceName: "Office PC",
            devicePlatform: "windows",
            app: "Edge",
            title: "Bank",
          }),
        );
        ws.receive(JSON.stringify({ type: "step", callId: "s1", text: "输入信息", status: "done", at: 100 }));
        ws.receive(frame(1).buffer);
        FakeImage.instances[0]!.finishLoad();
      });
      expect(dialog.querySelector("img.cpv-frame-img")).not.toBeNull();

      // screen_locked 清除画面并展示不透明黑色遮罩与 Windows 文案
      act(() => {
        ws.receive(JSON.stringify({ type: "state", taskId: "t5", status: "paused", reason: "screen_locked" }));
      });
      expect(dialog.querySelector("img.cpv-frame-img")).toBeNull();
      expect(dialog.querySelector(".cpv-dim-scrim.is-opaque")).not.toBeNull();
      expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).toBe("Windows 已锁屏");
      expect(dialog.querySelector(".cpv-window-subtitle")).toBeNull();
      expect(revokedBlobs).toContain("blob:cpv-1");

      // permission 同样不透明遮罩且不显示 macOS 权限路径
      act(() => {
        ws.receive(JSON.stringify({ type: "state", taskId: "t5", status: "paused", reason: "permission" }));
      });
      expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).toBe("Windows 无法获取画面权限");
      expect(dialog.querySelector(".cpv-placeholder-detail")?.textContent).not.toContain("录屏与系统录音");

      // 恢复 live 后收到 4401：彻底清空画面、步骤、设备名并派发一次 nex-session-expired
      act(() => {
        ws.receive(JSON.stringify({ type: "state", taskId: "t5", status: "live", deviceId: "win-1", deviceName: "Office PC", app: "Edge" }));
        ws.receive(frame(2).buffer);
        FakeImage.instances[1]!.finishLoad();
        ws.drop(CLOSE_UNAUTHORIZED);
      });
      expect(dialog.querySelector("img.cpv-frame-img")).toBeNull();
      expect(dialog.querySelector(".cpv-dim-scrim.is-opaque")).not.toBeNull();
      expect(dialog.querySelector(".cpv-steps")).toBeNull();
      expect(dialog.querySelector(".cpv-device-name")?.textContent).toBe("电脑");
      expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).toBe("登录已失效");
      expect(revokedBlobs).toContain("blob:cpv-2");
      expect(onExpired).toHaveBeenCalledTimes(1);
    } finally {
      window.removeEventListener("nex-session-expired", onExpired);
    }

    // Surface 在 privacyMask 下即使传入 frameUrl 也不渲染 <img>
    act(() => {
      root.render(
        createElement(ComputerPreviewSurface, {
          state: createComputerPreviewState({ taskId: "t5", linkPhase: "open", viewerStatus: "live", hasFrame: true }),
          frameUrl: "blob:secret",
          delayed: false,
          privacyMask: true,
          onStop: vi.fn(),
          onClose: vi.fn(),
        }),
      );
    });
    const surface = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
    expect(surface.querySelector("img.cpv-frame-img")).toBeNull();
    expect(surface.querySelector(".cpv-dim-scrim.is-opaque")).not.toBeNull();
  });

  it("clears frame on 1013 and visibilitychange, starts idle when mounted hidden, and reconnects", () => {
    vi.useFakeTimers();
    try {
      const sockets: FakeSocket[] = [];
      setDocumentVisibility(true);
      act(() => {
        root.render(
          createElement(ComputerPreviewViewer, {
            taskId: "t6",
            deviceId: "mac-1",
            deviceName: "Mac",
            onClose: vi.fn(),
            createSocket: () => {
              const socket = new FakeSocket();
              sockets.push(socket);
              return socket;
            },
          }),
        );
      });
      const dialog = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
      expect(sockets).toHaveLength(0);
      expect(dialog.querySelector(".cpv-dim-scrim.is-opaque")).not.toBeNull();

      act(() => {
        setDocumentVisibility(false);
        document.dispatchEvent(new Event("visibilitychange"));
      });
      expect(sockets).toHaveLength(1);
      const frame = (seq: number) =>
        encodeViewerFrame({ seq, width: 640, height: 420, capturedAt: seq * 1000, jpeg: makeJpeg(640, 420, seq) });

      act(() => {
        sockets[0]!.open();
        sockets[0]!.receive(JSON.stringify({ type: "state", taskId: "t6", status: "live", deviceId: "mac-1" }));
        sockets[0]!.receive(frame(1).buffer);
        FakeImage.instances[0]!.finishLoad();
      });
      expect(dialog.querySelector("img.cpv-frame-img")).not.toBeNull();

      // 1013 临时断开：清画面但不结束，退避后重连
      act(() => {
        sockets[0]!.drop(CLOSE_TRY_AGAIN);
      });
      expect(dialog.querySelector("img.cpv-frame-img")).toBeNull();
      expect(revokedBlobs).toContain("blob:cpv-1");
      expect(dialog.querySelector(".cpv-status-pill")?.textContent).toBe("重连中");
      expect(dialog.querySelector("button.cpv-action-btn.is-stop")).not.toBeNull();

      act(() => {
        vi.advanceTimersByTime(600);
        sockets[1]!.open();
        sockets[1]!.receive(JSON.stringify({ type: "state", taskId: "t6", status: "live", deviceId: "mac-1" }));
        sockets[1]!.receive(frame(2).buffer);
        FakeImage.instances[1]!.finishLoad();
      });
      expect(dialog.querySelector("img.cpv-frame-img")).not.toBeNull();

      // visibilitychange hidden 清除画面并断开
      act(() => {
        setDocumentVisibility(true);
        document.dispatchEvent(new Event("visibilitychange"));
      });
      expect(dialog.querySelector("img.cpv-frame-img")).toBeNull();
      expect(revokedBlobs).toContain("blob:cpv-2");
      expect(sockets[1]!.closed).toBe(1000);
    } finally {
      vi.useRealTimers();
    }
  });

  it("handles stop request timeout, confirm timeout with task check, and rate-limited resync on decode failure", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(10_000);
    try {
      const sockets: FakeSocket[] = [];
      let resolveCancel: (() => void) | undefined;
      const onCancelTask = vi.fn(
        () =>
          new Promise<void>((resolve) => {
            resolveCancel = resolve;
          }),
      );
      const onCheckTaskStatus = vi.fn<(id: string) => Promise<string | undefined>>().mockResolvedValue("running");

      act(() => {
        root.render(
          createElement(ComputerPreviewViewer, {
            taskId: "t7",
            deviceId: "d1",
            deviceName: "Mac",
            onClose: vi.fn(),
            onCancelTask,
            onCheckTaskStatus,
            stopRequestTimeoutMs: 1_000,
            stopConfirmTimeoutMs: 1_500,
            createSocket: () => {
              const socket = new FakeSocket();
              sockets.push(socket);
              return socket;
            },
          }),
        );
      });
      const dialog = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
      const ws = sockets[0]!;
      const frame = (seq: number) =>
        encodeViewerFrame({ seq, width: 640, height: 420, capturedAt: seq * 1000, jpeg: makeJpeg(640, 420, seq) });

      act(() => {
        ws.open();
        ws.receive(JSON.stringify({ type: "state", taskId: "t7", status: "live", deviceId: "d1" }));
        ws.receive(frame(1).buffer);
        FakeImage.instances[0]!.finishLoad();
      });
      expect(dialog.querySelector("img.cpv-frame-img")).not.toBeNull();

      // 解码失败清空旧帧并发送 resync，2 秒内再次 frame_invalid 不重复发送
      act(() => {
        ws.receive(frame(2).buffer);
        FakeImage.instances[1]!.finishError();
        ws.receive(makeRawFrame(3, 640, 420, 3_000, makeJpeg(320, 240, 3)).buffer);
      });
      expect(dialog.querySelector("img.cpv-frame-img")).toBeNull();
      expect(revokedBlobs).toContain("blob:cpv-1");
      expect(ws.sent.map((entry) => JSON.parse(entry))).toEqual([{ type: "resync" }]);

      act(() => {
        vi.advanceTimersByTime(2_000);
        ws.receive(makeRawFrame(4, 640, 420, 4_000, makeJpeg(320, 240, 4)).buffer);
      });
      expect(ws.sent.map((entry) => JSON.parse(entry))).toEqual([{ type: "resync" }, { type: "resync" }]);

      // 首次停止请求超时 -> 查询任务状态仍 running -> 恢复重试
      act(() => {
        dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      await act(async () => {
        vi.advanceTimersByTime(1_000);
        await Promise.resolve();
        await Promise.resolve();
      });
      expect(onCheckTaskStatus).toHaveBeenCalledTimes(1);
      expect(dialog.querySelector(".cpv-stop-error")?.textContent).toBe("停止请求超时，请重试");
      expect(dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn")?.disabled).toBe(false);

      // 第二次停止请求被接受但未收到 ended -> 显示「已请求停止…」，确认超时后再次查询仍 running -> 可重试
      act(() => {
        dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      await act(async () => {
        resolveCancel?.();
        await Promise.resolve();
      });
      expect(dialog.querySelector("button.cpv-action-btn")?.textContent).toContain("已请求停止…");
      await act(async () => {
        vi.advanceTimersByTime(1_500);
        await Promise.resolve();
        await Promise.resolve();
      });
      expect(onCheckTaskStatus).toHaveBeenCalledTimes(2);
      expect(dialog.querySelector(".cpv-stop-error")?.textContent).toBe("已发送停止请求，设备尚未确认停止，可重试。");
      expect(dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn")?.disabled).toBe(false);

      // 第三次停止确认超时时任务已 cancelled -> 自动切到 ended 并关闭连接
      onCheckTaskStatus.mockResolvedValueOnce("cancelled");
      act(() => {
        dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      await act(async () => {
        resolveCancel?.();
        await Promise.resolve();
        vi.advanceTimersByTime(1_500);
        await Promise.resolve();
        await Promise.resolve();
      });
      expect(dialog.querySelector("button.cpv-action-btn.is-close")?.textContent).toBe("关闭");
      expect(ws.closed).toBe(1000);
    } finally {
      vi.useRealTimers();
    }
  });
});
