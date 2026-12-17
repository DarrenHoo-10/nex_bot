// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PREVIEW_MAX_JPEG_BYTES, encodeViewerFrame } from "../../../shared/computer-preview";
import { ComputerPreviewEntry } from "./ComputerPreviewEntry";
import { ComputerPreviewViewer } from "./ComputerPreviewViewer";
import { CLOSE_UNAUTHORIZED } from "./state";
import type { SocketLike } from "./stream";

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
      root.render(createElement(ComputerPreviewEntry, { deviceName: "", onOpen }));
    });
    expect(container.querySelector("button.cpv-entry")?.getAttribute("aria-label")).toBe("正在操作 电脑，查看实时画面");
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
      encodeViewerFrame({ seq, width: 640, height: 420, capturedAt: seq * 1000, jpeg: new Uint8Array([0xff, 0xd8, seq]) });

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
      encodeViewerFrame({ seq, width: 640, height: 420, capturedAt: seq * 1000, jpeg: new Uint8Array([0xff, 0xd8, seq]) });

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
        const oversized = encodeViewerFrame({
          seq: 1,
          width: 960,
          height: 600,
          capturedAt: 1_000,
          jpeg: new Uint8Array(PREVIEW_MAX_JPEG_BYTES + 1),
        });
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
});
