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
import { resetSessionAuthVersion, updateSessionAuthVersion, type SessionAuthVersion } from "../api";
import { ComputerPreviewEntry } from "./ComputerPreviewEntry";
import {
  AUTH_RETRY_BASE_DELAY_MS,
  AUTH_RETRY_MAX_SAME_VERSION,
  ComputerPreviewSurface,
  ComputerPreviewViewer,
  RESYNC_BASE_COOLDOWN_MS,
  RESYNC_MAX_COOLDOWN_MS,
  STOP_CONFIRM_TIMEOUT_MS,
  STOP_REQUEST_TIMEOUT_MS,
  STOP_TRANSPORT_TIMEOUT_MS,
} from "./ComputerPreviewViewer";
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

  it("keeps stop request alive across unmount, deduplicates on remount, and retries after settlement", async () => {
    const sockets: FakeSocket[] = [];
    const deferreds: Array<{ resolve: () => void; reject: (err: Error) => void }> = [];
    const onCancelTask = vi.fn(
      (_taskId: string) =>
        new Promise<void>((resolve, reject) => {
          deferreds.push({ resolve, reject });
        }),
    );

    const mountViewer = () => {
      act(() => {
        root.render(
          createElement(ComputerPreviewViewer, {
            taskId: "t8",
            deviceId: "d1",
            deviceName: "Mac",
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
      const ws = sockets[sockets.length - 1]!;
      act(() => {
        ws.open();
        ws.receive(JSON.stringify({ type: "state", taskId: "t8", status: "live", deviceId: "d1" }));
      });
      return document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
    };

    try {
      const dialog1 = mountViewer();
      act(() => {
        dialog1.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      expect(onCancelTask).toHaveBeenCalledTimes(1);
      expect(onCancelTask.mock.calls[0]).toEqual(["t8"]);

      // 卸载不应中止已发出的停止请求，重挂同 taskId 再次点击应复用在途请求
      act(() => {
        root.unmount();
      });
      root = createRoot(container);

      const dialog2 = mountViewer();
      act(() => {
        dialog2.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      expect(onCancelTask).toHaveBeenCalledTimes(1);
      expect(dialog2.querySelector<HTMLButtonElement>("button.cpv-action-btn")?.disabled).toBe(true);
      expect(dialog2.querySelector("button.cpv-action-btn")?.textContent).toContain("正在停止…");

      // 在途请求失败结算后，可再次发起新请求
      await act(async () => {
        deferreds[0]!.reject(new Error("网络波动"));
        await Promise.resolve();
        await Promise.resolve();
      });
      expect(dialog2.querySelector(".cpv-stop-error")?.textContent).toBe("网络波动");
      expect(dialog2.querySelector<HTMLButtonElement>("button.cpv-action-btn")?.disabled).toBe(false);

      act(() => {
        dialog2.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      expect(onCancelTask).toHaveBeenCalledTimes(2);

      await act(async () => {
        deferreds[1]!.resolve();
        await Promise.resolve();
      });
      expect(dialog2.querySelector("button.cpv-action-btn")?.textContent).toContain("已请求停止…");
    } finally {
      for (const deferred of deferreds) {
        deferred.resolve();
      }
    }
  });

  it("times out stop UI without aborting POST /api/cancel, aborts only status probe on unmount, and reconciles late success", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(10_000);
    const sockets: FakeSocket[] = [];
    const cancelSignals: Array<AbortSignal | undefined> = [];
    const statusSignals: Array<AbortSignal | undefined> = [];
    const cancelResolvers: Array<(res: Response) => void> = [];
    const statusResolvers: Array<(res: Response) => void> = [];
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation((input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url === "/api/cancel") {
        expect(init?.method).toBe("POST");
        cancelSignals.push(init?.signal ?? undefined);
        return new Promise<Response>((resolve) => {
          cancelResolvers.push(resolve);
        });
      }
      if (url === "/api/state?view=summary") {
        statusSignals.push(init?.signal ?? undefined);
        return new Promise<Response>((resolve) => {
          statusResolvers.push(resolve);
        });
      }
      throw new Error(`unexpected fetch url: ${url}`);
    });

    try {
      act(() => {
        root.render(
          createElement(ComputerPreviewViewer, {
            taskId: "t9",
            deviceId: "d1",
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
      const ws = sockets[0]!;
      act(() => {
        ws.open();
        ws.receive(JSON.stringify({ type: "state", taskId: "t9", status: "live", deviceId: "d1" }));
      });

      act(() => {
        dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      expect(cancelSignals).toHaveLength(1);
      expect(cancelSignals[0]).toBeInstanceOf(AbortSignal);
      expect(cancelSignals[0]?.aborted).toBe(false);

      // 到达默认 10s 请求超时：不中止 POST /api/cancel，仅发起状态查询并在仍 running 时允许重试
      await act(async () => {
        vi.advanceTimersByTime(STOP_REQUEST_TIMEOUT_MS);
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(cancelSignals[0]?.aborted).toBe(false);
      expect(statusSignals).toHaveLength(1);
      expect(statusSignals[0]?.aborted).toBe(false);

      await act(async () => {
        statusResolvers[0]!(
          new Response(JSON.stringify({ tasks: [{ id: "t9", status: "running" }] }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
        );
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(dialog.querySelector(".cpv-stop-error")?.textContent).toBe("停止请求超时，请重试");
      expect(dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn")?.disabled).toBe(false);

      // 超时后原请求延迟成功：自动进入「已请求停止…」并启动确认超时
      await act(async () => {
        cancelResolvers[0]!(
          new Response(JSON.stringify({ ok: true }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
        );
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(dialog.querySelector(".cpv-stop-error")).toBeNull();
      expect(dialog.querySelector("button.cpv-action-btn")?.textContent).toContain("已请求停止…");

      // 确认超时发起的只读状态查询应在卸载时被中止
      await act(async () => {
        vi.advanceTimersByTime(STOP_CONFIRM_TIMEOUT_MS);
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(statusSignals).toHaveLength(2);
      expect(statusSignals[1]?.aborted).toBe(false);

      act(() => {
        root.unmount();
      });
      root = createRoot(container);
      expect(statusSignals[1]?.aborted).toBe(true);
      expect(cancelSignals[0]?.aborted).toBe(false);
    } finally {
      for (const resolve of cancelResolvers) {
        resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
      }
      for (const resolve of statusResolvers) {
        resolve(new Response(JSON.stringify({ tasks: [] }), { status: 200 }));
      }
      fetchSpy.mockRestore();
      vi.useRealTimers();
    }
  });

  it("schedules trailing resync with bounded backoff and cancels/resets on valid frame, ended, or unmount", () => {
    vi.useFakeTimers();
    vi.setSystemTime(10_000);
    const setTimeoutSpy = vi.spyOn(window, "setTimeout");
    const clearTimeoutSpy = vi.spyOn(window, "clearTimeout");

    const countResyncs = (socket: FakeSocket) =>
      socket.sent
        .map((entry) => JSON.parse(entry) as { type: string })
        .filter((entry) => entry.type === "resync").length;
    const mkInvalid = (seq: number) =>
      makeRawFrame(seq, 640, 420, seq * 1_000, makeJpeg(320, 240, seq)).buffer;
    const mkValid = (seq: number) =>
      encodeViewerFrame({ seq, width: 640, height: 420, capturedAt: seq * 1_000, jpeg: makeJpeg(640, 420, seq) }).buffer;
    const findScheduledTimer = (expectedDelay: number) => {
      const idx = setTimeoutSpy.mock.calls.findIndex(([, delay]) => delay === expectedDelay);
      expect(idx).toBeGreaterThanOrEqual(0);
      return setTimeoutSpy.mock.results[idx]?.value as number;
    };

    try {
      const sockets: FakeSocket[] = [];
      const mount = (taskId: string) => {
        act(() => {
          root.render(
            createElement(ComputerPreviewViewer, {
              taskId,
              deviceId: "d1",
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
        const socket = sockets[sockets.length - 1]!;
        act(() => {
          socket.open();
          socket.receive(JSON.stringify({ type: "state", taskId, status: "live", deviceId: "d1" }));
        });
        return socket;
      };

      const ws1 = mount("t10");

      // 首次失败立即发送（leading），冷却期内多次失败仅合并为一次 2000ms trailing
      act(() => {
        ws1.receive(mkInvalid(1));
        vi.advanceTimersByTime(200);
        ws1.receive(mkInvalid(2));
        vi.advanceTimersByTime(300);
        ws1.receive(mkInvalid(3));
      });
      expect(countResyncs(ws1)).toBe(1);

      act(() => {
        vi.advanceTimersByTime(RESYNC_BASE_COOLDOWN_MS - 501);
      });
      expect(countResyncs(ws1)).toBe(1);

      act(() => {
        vi.advanceTimersByTime(1);
      });
      expect(countResyncs(ws1)).toBe(2);

      // 第二次退避到 4000ms（不会在 2000ms 提前触发）
      act(() => {
        ws1.receive(mkInvalid(4));
        vi.advanceTimersByTime(RESYNC_BASE_COOLDOWN_MS);
      });
      expect(countResyncs(ws1)).toBe(2);
      act(() => {
        vi.advanceTimersByTime(RESYNC_BASE_COOLDOWN_MS - 1);
      });
      expect(countResyncs(ws1)).toBe(2);
      act(() => {
        vi.advanceTimersByTime(1);
      });
      expect(countResyncs(ws1)).toBe(3);

      // 第三次起退避上限为 8000ms
      act(() => {
        ws1.receive(mkInvalid(5));
        vi.advanceTimersByTime(RESYNC_MAX_COOLDOWN_MS - 1);
      });
      expect(countResyncs(ws1)).toBe(3);
      act(() => {
        vi.advanceTimersByTime(1);
      });
      expect(countResyncs(ws1)).toBe(4);

      act(() => {
        ws1.receive(mkInvalid(6));
        vi.advanceTimersByTime(RESYNC_MAX_COOLDOWN_MS);
      });
      expect(countResyncs(ws1)).toBe(5);

      // 有效帧解码成功应取消已排期的 trailing resync 并重置退避回到 2000ms
      act(() => {
        ws1.receive(mkInvalid(7));
        vi.advanceTimersByTime(100);
        ws1.receive(mkValid(8));
        FakeImage.instances[FakeImage.instances.length - 1]!.finishLoad();
        vi.advanceTimersByTime(RESYNC_MAX_COOLDOWN_MS);
      });
      expect(countResyncs(ws1)).toBe(5);

      act(() => {
        ws1.receive(mkInvalid(9));
        ws1.receive(mkInvalid(10));
      });
      expect(countResyncs(ws1)).toBe(6);
      act(() => {
        vi.advanceTimersByTime(RESYNC_BASE_COOLDOWN_MS);
      });
      expect(countResyncs(ws1)).toBe(7);

      // 收到 ended 取消待触发的 trailing resync
      setTimeoutSpy.mockClear();
      clearTimeoutSpy.mockClear();
      act(() => {
        ws1.receive(mkInvalid(11));
      });
      const endedTimer = findScheduledTimer(RESYNC_BASE_COOLDOWN_MS * 2);
      act(() => {
        ws1.receive(JSON.stringify({ type: "state", taskId: "t10", status: "ended", reason: "finished" }));
        vi.advanceTimersByTime(RESYNC_MAX_COOLDOWN_MS);
      });
      expect(clearTimeoutSpy).toHaveBeenCalledWith(endedTimer);
      expect(countResyncs(ws1)).toBe(7);

      // 卸载取消待触发的 trailing resync
      act(() => {
        root.unmount();
      });
      root = createRoot(container);
      const ws2 = mount("t11");
      act(() => {
        ws2.receive(mkInvalid(1));
      });
      expect(countResyncs(ws2)).toBe(1);
      setTimeoutSpy.mockClear();
      clearTimeoutSpy.mockClear();
      act(() => {
        ws2.receive(mkInvalid(2));
      });
      const unmountTimer = findScheduledTimer(RESYNC_BASE_COOLDOWN_MS);
      act(() => {
        root.unmount();
      });
      root = createRoot(container);
      expect(clearTimeoutSpy).toHaveBeenCalledWith(unmountTimer);
    } finally {
      setTimeoutSpy.mockRestore();
      clearTimeoutSpy.mockRestore();
      vi.useRealTimers();
    }
  });

  it("evicts wedged stop requests after STOP_TRANSPORT_TIMEOUT_MS without aborting on unmount and isolates late replies", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(20_000);
    const sockets: FakeSocket[] = [];
    const cancelSignals: Array<AbortSignal | undefined> = [];
    const cancelResolvers: Array<(res: Response) => void> = [];
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation((input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url === "/api/cancel") {
        cancelSignals.push(init?.signal ?? undefined);
        return new Promise<Response>((resolve) => {
          cancelResolvers.push(resolve);
        });
      }
      if (url === "/api/state?view=summary") {
        return Promise.resolve(
          new Response(JSON.stringify({ tasks: [{ id: "t12", status: "running" }] }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
        );
      }
      throw new Error(`unexpected fetch url: ${url}`);
    });

    const mountViewer = (taskId: string, extra?: { onCancelTask?: (id: string) => Promise<unknown>; stopRequestTimeoutMs?: number }) => {
      act(() => {
        root.render(
          createElement(ComputerPreviewViewer, {
            taskId,
            deviceId: "d1",
            deviceName: "Win",
            onClose: vi.fn(),
            ...extra,
            createSocket: () => {
              const socket = new FakeSocket();
              sockets.push(socket);
              return socket;
            },
          }),
        );
      });
      const ws = sockets[sockets.length - 1]!;
      act(() => {
        ws.open();
        ws.receive(JSON.stringify({ type: "state", taskId, status: "live", deviceId: "d1" }));
      });
      return document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
    };

    try {
      const d1 = mountViewer("t12");
      act(() => {
        d1.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      expect(cancelSignals).toHaveLength(1);
      expect(cancelSignals[0]?.aborted).toBe(false);

      // Unmounting before the transport deadline must NOT abort the in-flight cancel request.
      act(() => {
        vi.advanceTimersByTime(4_000);
        root.unmount();
      });
      root = createRoot(container);
      expect(cancelSignals[0]?.aborted).toBe(false);

      // Reaching STOP_TRANSPORT_TIMEOUT_MS aborts the wedged request and releases the slot.
      await act(async () => {
        vi.advanceTimersByTime(STOP_TRANSPORT_TIMEOUT_MS - 4_000);
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(cancelSignals[0]?.aborted).toBe(true);

      // Remounting and clicking stop after expiry starts a brand-new POST /api/cancel; stale reply is ignored.
      const d2 = mountViewer("t12");
      act(() => {
        d2.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      expect(cancelSignals).toHaveLength(2);
      expect(cancelSignals[1]?.aborted).toBe(false);
      await act(async () => {
        cancelResolvers[0]!(new Response(JSON.stringify({ ok: true }), { status: 200, headers: { "Content-Type": "application/json" } }));
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(d2.querySelector("button.cpv-action-btn")?.textContent).toContain("正在停止…");
      await act(async () => {
        cancelResolvers[1]!(new Response(JSON.stringify({ ok: true }), { status: 200, headers: { "Content-Type": "application/json" } }));
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(d2.querySelector("button.cpv-action-btn")?.textContent).toContain("已请求停止…");

      // Custom onCancelTask hanging past STOP_TRANSPORT_TIMEOUT_MS is also evicted for fresh retry.
      act(() => {
        root.unmount();
      });
      root = createRoot(container);
      const customResolvers: Array<() => void> = [];
      const onCancelTask = vi.fn(() => new Promise<void>((resolve) => { customResolvers.push(resolve); }));
      const d3 = mountViewer("t13", { onCancelTask, stopRequestTimeoutMs: 1_000 });
      act(() => {
        d3.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.click();
      });
      expect(onCancelTask).toHaveBeenCalledTimes(1);
      await act(async () => {
        vi.advanceTimersByTime(STOP_TRANSPORT_TIMEOUT_MS);
        await vi.advanceTimersByTimeAsync(0);
      });
      act(() => {
        d3.querySelector<HTMLButtonElement>("button.cpv-action-btn")?.click();
      });
      expect(onCancelTask).toHaveBeenCalledTimes(2);
      await act(async () => {
        customResolvers[0]!();
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(d3.querySelector("button.cpv-action-btn")?.textContent).toContain("正在停止…");
      await act(async () => {
        customResolvers[1]!();
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(d3.querySelector("button.cpv-action-btn")?.textContent).toContain("已请求停止…");
    } finally {
      for (const resolve of cancelResolvers) {
        resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
      }
      fetchSpy.mockRestore();
      vi.useRealTimers();
    }
  });

  it("routes desktop Core session_lost + 4401 through auth_pending with full scrubbing, resets stopping, keeps Tab focus accessible, and recovers on rotation/reconnect", () => {
    const sockets: FakeSocket[] = [];
    const onExpired = vi.fn();
    let resolveCancel!: () => void;
    const onCancelTask = vi.fn(() => new Promise<void>((resolve) => { resolveCancel = resolve; }));
    const authChecks: Array<SessionAuthVersion | undefined> = [];
    const onAuthCheckNeeded = (event: Event) => {
      authChecks.push((event as CustomEvent<SessionAuthVersion | undefined>).detail);
    };
    const winWithNex = window as unknown as { nex?: { checkSessionAuth?: ReturnType<typeof vi.fn> } };
    const previousNex = winWithNex.nex;
    winWithNex.nex = { checkSessionAuth: vi.fn() };
    resetSessionAuthVersion();
    updateSessionAuthVersion({ loginGeneration: 3, tokenVersion: 5 });
    window.addEventListener("nex-session-expired", onExpired);
    window.addEventListener("nex-auth-check-needed", onAuthCheckNeeded);
    try {
      act(() => {
        root.render(
          createElement(ComputerPreviewViewer, {
            taskId: "t-desktop-4401",
            deviceId: "win-1",
            deviceName: "Office PC",
            devicePlatform: "windows",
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
      const ws1 = sockets[0]!;
      act(() => {
        ws1.open();
        ws1.receive(
          JSON.stringify({
            type: "state",
            taskId: "t-desktop-4401",
            status: "live",
            deviceId: "win-1",
            deviceName: "Office PC",
            devicePlatform: "windows",
            app: "Edge",
            title: "Sensitive Window",
          }),
        );
        ws1.receive(
          JSON.stringify({
            type: "step",
            taskId: "t-desktop-4401",
            callId: "c1",
            text: "正在填写机密表单",
            status: "running",
            at: Date.now(),
          }),
        );
        ws1.receive(
          encodeViewerFrame({
            seq: 1,
            width: 640,
            height: 360,
            capturedAt: Date.now(),
            jpeg: makeJpeg(640, 360, 1),
          }).buffer,
        );
      });
      act(() => {
        FakeImage.instances.at(-1)?.finishLoad();
      });
      const dialog = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
      expect(dialog.querySelector("img.cpv-frame-img")).not.toBeNull();
      expect(dialog.querySelector(".cpv-steps")?.textContent).toContain("正在填写机密表单");
      expect(dialog.querySelector(".cpv-device-name")?.textContent).toBe("Office PC");
      expect(dialog.querySelector(".cpv-window-subtitle")?.textContent).toContain("Sensitive Window");

      // Click stop while live -> stop button enters stopping/disabled state before Core sends session_lost + 4401.
      const stopBtnBefore = dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")!;
      act(() => {
        stopBtnBefore.click();
      });
      expect(stopBtnBefore.disabled).toBe(true);
      expect(stopBtnBefore.textContent).toContain("正在停止…");

      // 1. Simulate REAL Core endViewer order: `{ type: "state", status: "ended", reason: "session_lost" }` BEFORE close(4401)!
      //    Desktop MUST scrub frame + ALL metadata (matching browser 4401), reset isStopping/stopAccepted,
      //    enter pending-auth (NEVER "登录已失效"), and dispatch nex-auth-check-needed once.
      act(() => {
        ws1.receive(
          JSON.stringify({
            type: "state",
            taskId: "t-desktop-4401",
            status: "ended",
            reason: "session_lost",
          }),
        );
        ws1.drop(CLOSE_UNAUTHORIZED);
      });
      expect(onExpired).not.toHaveBeenCalled();
      expect(authChecks).toEqual([{ loginGeneration: 3, tokenVersion: 5 }]);
      expect(dialog.querySelector("img.cpv-frame-img")).toBeNull();
      expect(dialog.querySelector(".cpv-dim-scrim.is-opaque")).not.toBeNull();
      expect(dialog.querySelector(".cpv-steps")).toBeNull();
      expect(dialog.querySelector(".cpv-window-subtitle")).toBeNull();
      expect(dialog.querySelector(".cpv-device-name")?.textContent).toBe("电脑");
      expect(revokedBlobs).toContain("blob:cpv-1");
      expect(dialog.querySelector(".cpv-status-pill")?.textContent).toContain("核实登录中");
      expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).toBe("正在核实登录状态…");
      expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).not.toBe("登录已失效");

      // Stopping state MUST be cleared so the stop button is not permanently stuck disabled!
      const stopBtnPending = dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")!;
      expect(stopBtnPending.disabled).toBe(false);
      expect(stopBtnPending.textContent).toContain("停止");

      // Focus trap Tab / Shift+Tab MUST include close -> reconnect -> stop -> close!
      const closeBtn = dialog.querySelector<HTMLButtonElement>("button.cpv-close-btn")!;
      const reconnectBtnPending = dialog.querySelector<HTMLButtonElement>("button.cpv-reconnect-btn")!;
      expect(reconnectBtnPending.textContent).toBe("重新连接");
      closeBtn.focus();
      expect(document.activeElement).toBe(closeBtn);
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true }));
      expect(document.activeElement).toBe(reconnectBtnPending);
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true }));
      expect(document.activeElement).toBe(stopBtnPending);
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true }));
      expect(document.activeElement).toBe(closeBtn);
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", shiftKey: true, bubbles: true, cancelable: true }));
      expect(document.activeElement).toBe(stopBtnPending);
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", shiftKey: true, bubbles: true, cancelable: true }));
      expect(document.activeElement).toBe(reconnectBtnPending);

      // 2. Authority confirms newer rotated version -> nex-session-rotated immediately resumes preview stream!
      act(() => {
        updateSessionAuthVersion({ loginGeneration: 3, tokenVersion: 6 });
        window.dispatchEvent(new Event("nex-session-rotated"));
      });
      expect(sockets).toHaveLength(2);
      const ws2 = sockets[1]!;
      act(() => {
        ws2.open();
        ws2.receive(
          JSON.stringify({
            type: "state",
            taskId: "t-desktop-4401",
            status: "live",
            deviceId: "win-1",
            deviceName: "Office PC",
            devicePlatform: "windows",
            app: "Edge",
          }),
        );
      });
      expect(dialog.querySelector(".cpv-status-pill")?.textContent).toContain("实时");
      expect(dialog.querySelector(".cpv-device-name")?.textContent).toBe("Office PC");
      expect(dialog.querySelector("button.cpv-reconnect-btn")).toBeNull();
      expect(dialog.querySelector<HTMLButtonElement>("button.cpv-action-btn.is-stop")?.disabled).toBe(false);

      // 3. Another WS 4401 -> manual "重新连接" button recovers stream directly (e.g. after transient network_error).
      act(() => {
        ws2.drop(CLOSE_UNAUTHORIZED);
      });
      expect(authChecks).toEqual([
        { loginGeneration: 3, tokenVersion: 5 },
        { loginGeneration: 3, tokenVersion: 6 },
      ]);
      const reconnectBtn = dialog.querySelector<HTMLButtonElement>("button.cpv-reconnect-btn");
      expect(reconnectBtn).not.toBeNull();
      act(() => {
        reconnectBtn!.click();
      });
      expect(sockets).toHaveLength(3);

      // 4. Confirmed invalidation via nex-session-expired -> transitions to ended/session_lost and displays "登录已失效".
      const ws3 = sockets[2]!;
      act(() => {
        ws3.open();
        ws3.drop(CLOSE_UNAUTHORIZED);
      });
      act(() => {
        window.dispatchEvent(new Event("nex-session-expired"));
      });
      expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).toBe("登录已失效");
      expect(dialog.querySelector("button.cpv-reconnect-btn")).toBeNull();
    } finally {
      resolveCancel?.();
      window.removeEventListener("nex-session-expired", onExpired);
      window.removeEventListener("nex-auth-check-needed", onAuthCheckNeeded);
      if (previousNex === undefined) {
        delete winWithNex.nex;
      } else {
        winWithNex.nex = previousNex;
      }
      resetSessionAuthVersion();
    }
  });

  it("backs off and caps repeated same-version desktop auth rejections on valid/nex-session-rotated, and resets after normal traffic", () => {
    vi.useFakeTimers();
    const sockets: FakeSocket[] = [];
    const authChecks: Array<SessionAuthVersion | undefined> = [];
    const onAuthCheckNeeded = (event: Event) => {
      authChecks.push((event as CustomEvent<SessionAuthVersion | undefined>).detail);
    };
    const winWithNex = window as unknown as { nex?: { checkSessionAuth?: ReturnType<typeof vi.fn> } };
    const previousNex = winWithNex.nex;
    winWithNex.nex = { checkSessionAuth: vi.fn() };
    resetSessionAuthVersion();
    updateSessionAuthVersion({ loginGeneration: 2, tokenVersion: 4 });
    window.addEventListener("nex-auth-check-needed", onAuthCheckNeeded);
    try {
      act(() => {
        root.render(
          createElement(ComputerPreviewViewer, {
            taskId: "t-desktop-loop-guard",
            deviceId: "win-2",
            deviceName: "Lab PC",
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
      expect(AUTH_RETRY_MAX_SAME_VERSION).toBe(2);

      // Rejection #1 on version 2:4 -> dispatches auth check #1; same-version nex-session-rotated waits base backoff.
      act(() => {
        sockets[0]!.drop(CLOSE_UNAUTHORIZED);
      });
      expect(authChecks).toHaveLength(1);
      act(() => {
        window.dispatchEvent(new Event("nex-session-rotated"));
      });
      expect(sockets).toHaveLength(1);
      act(() => {
        vi.advanceTimersByTime(AUTH_RETRY_BASE_DELAY_MS - 1);
      });
      expect(sockets).toHaveLength(1);
      act(() => {
        vi.advanceTimersByTime(1);
      });
      expect(sockets).toHaveLength(2);

      // Rejection #2 immediately on same version 2:4 -> auth check #2; backs off 2x base delay.
      act(() => {
        sockets[1]!.drop(CLOSE_UNAUTHORIZED);
      });
      expect(authChecks).toHaveLength(2);
      act(() => {
        window.dispatchEvent(new Event("nex-session-rotated"));
      });
      act(() => {
        vi.advanceTimersByTime(AUTH_RETRY_BASE_DELAY_MS);
      });
      expect(sockets).toHaveLength(2);
      act(() => {
        vi.advanceTimersByTime(AUTH_RETRY_BASE_DELAY_MS);
      });
      expect(sockets).toHaveLength(3);

      // Rejection #3 immediately on same version 2:4 -> exceeds cap: stops firing nex-auth-check-needed AND stops auto-reconnecting!
      act(() => {
        sockets[2]!.drop(CLOSE_UNAUTHORIZED);
      });
      expect(authChecks).toHaveLength(2);
      const dialog = document.body.querySelector<HTMLElement>('.cpv-overlay[role="dialog"]')!;
      expect(dialog.querySelector(".cpv-status-pill")?.textContent).toContain("连接受限");
      expect(dialog.querySelector(".cpv-placeholder-title")?.textContent).toBe("暂时无法恢复画面");

      act(() => {
        window.dispatchEvent(new Event("nex-session-rotated"));
        vi.advanceTimersByTime(AUTH_RETRY_BASE_DELAY_MS * 8);
      });
      expect(sockets).toHaveLength(3);
      expect(authChecks).toHaveLength(2);

      // Manual reconnect works and normal live state message resets consecutive failure counter.
      act(() => {
        dialog.querySelector<HTMLButtonElement>("button.cpv-reconnect-btn")!.click();
      });
      expect(sockets).toHaveLength(4);
      act(() => {
        sockets[3]!.open();
        sockets[3]!.receive(
          JSON.stringify({
            type: "state",
            taskId: "t-desktop-loop-guard",
            status: "live",
            deviceId: "win-2",
            deviceName: "Lab PC",
            devicePlatform: "windows",
            app: "Edge",
          }),
        );
      });
      act(() => {
        sockets[3]!.drop(CLOSE_UNAUTHORIZED);
      });
      expect(authChecks).toHaveLength(3);
    } finally {
      window.removeEventListener("nex-auth-check-needed", onAuthCheckNeeded);
      if (previousNex === undefined) {
        delete winWithNex.nex;
      } else {
        winWithNex.nex = previousNex;
      }
      resetSessionAuthVersion();
      vi.useRealTimers();
    }
  });
});
