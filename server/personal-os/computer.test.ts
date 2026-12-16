import { describe, expect, it, vi } from "vitest";
import { PREVIEW_JPEG_QUALITY, PREVIEW_MAX_DIMENSION } from "../../shared/computer-preview.ts";
import { ComputerExecutor, computerOperations, computerReads, nativeSdkLibraryName, type CapturedFrame, type FrameCaptureParams } from "./computer.ts";

function fixture() {
  const executor = new ComputerExecutor(), calls: Array<{ name: string; args: Record<string, unknown> }> = [];
  let interrupt = false, unknown = false, failObservation = false, bgUnavailable = false;
  let nextSnapshot = 1;
  executor.load = async () => ({
    async callTool(name: string, argsJson: string) {
      const args = JSON.parse(argsJson) as Record<string, unknown>;
      calls.push({ name, args });
      if (interrupt) throw new Error("synthetic interrupted native transport");
      if (bgUnavailable && !computerReads.includes(name)) {
        return { text: "background_unavailable", images: [], rawJson: '{"error":"background_unavailable"}', isError: true, errorCode: "background_unavailable" };
      }
      const snapshotId = `s${String(nextSnapshot++).padStart(8, "0")}`;
      const structured =
        name === "list_windows" || name === "launch_app"
          ? { windows: [{ pid: 100111, window_id: 42 }] }
          : name === "get_window_state"
            ? { snapshot_id: snapshotId }
            : name === "run_steps" && args.observe
              ? { observation: { snapshot_id: snapshotId } }
              : undefined;
      return {
        text: "synthetic",
        images: [],
        rawJson: "{}",
        isError: failObservation && (name === "get_window_state" || name === "get_desktop_state"),
        ...(structured ? { structuredJson: JSON.stringify(structured) } : {}),
        ...(unknown ? { action: { completion: 2 } } : {}),
      };
    },
    async listToolsJson() {
      return JSON.stringify({
        tools: [
          { name: "list_windows", inputSchema: {} },
          { name: "get_window_state", inputSchema: {} },
          { name: "run_steps", inputSchema: {} },
          { name: "launch_app", inputSchema: {} },
          { name: "kill_app", inputSchema: {} },
          { name: "run_script", inputSchema: {} },
        ],
      });
    },
    async shutdown() {},
  });
  return {
    executor,
    calls,
    callNames: () => calls.map((c) => c.name),
    interrupt() { interrupt = true; },
    unknown() { unknown = true; },
    failObservation() { failObservation = true; },
    setBgUnavailable(v: boolean) { bgUnavailable = v; },
  };
}

describe("computer use boundary", () => {
  it("resolves cross-platform native SDK libraries for Windows, macOS and Linux", () => {
    expect(nativeSdkLibraryName("win32")).toBe("cua_driver_sdk.dll");
    expect(nativeSdkLibraryName("darwin")).toBe("libcua_driver_sdk.dylib");
    expect(nativeSdkLibraryName("linux")).toBe("libcua_driver_sdk.so");
    expect(computerOperations).toContain("run_steps");
    expect(computerOperations).toContain("launch_app");
    expect(computerOperations).toContain("hotkey");
    expect(computerOperations).toContain("verify_state");
    expect(computerOperations).toContain("get_desktop_state");
    expect(computerOperations).not.toContain("kill_app");
    expect(computerOperations).not.toContain("run_script");
  });

  it("propagates a manual stop to native input and preserves unknown completion without replay", async () => {
    const f = fixture(), target = { pid: 100111, window_id: 42, text: "synthetic" };
    await f.executor.execute("get_window_state", target, 1000);
    let entered!: () => void; const ready = new Promise<void>((resolve) => { entered = resolve; });
    f.executor.load = async () => ({
      callTool: async (_name, _args, options) => new Promise((_resolve, reject) => { entered(); options?.signal?.addEventListener("abort", () => reject(new Error("synthetic manual stop")), { once: true }); }),
      async listToolsJson() { return '{"tools":[]}'; }, async shutdown() {},
    });
    const controller = new AbortController(), pending = f.executor.execute("type_text", target, 20_000, controller.signal);
    await ready; controller.abort(); expect(await pending).toMatchObject({ unknown: true });
    await expect(f.executor.execute("type_text", target, 1000)).rejects.toThrow("重新观察");
  });

  it("restores a genuinely enumerated window but requires a fresh screenshot before input", async () => {
    const f = fixture(), target = { pid: 100111, window_id: 42 };
    await expect(f.executor.execute("bring_to_front", target, 1000)).rejects.toThrow("list_windows");
    await f.executor.execute("list_windows", {}, 1000);
    await expect(f.executor.execute("bring_to_front", { ...target, window_id: 99 }, 1000)).rejects.toThrow("list_windows");
    await expect(f.executor.execute("click", target, 1000)).rejects.toThrow("get_window_state");
    await f.executor.execute("bring_to_front", target, 1000);
    await expect(f.executor.execute("type_text", target, 1000)).rejects.toThrow("get_window_state");
    await f.executor.execute("get_window_state", target, 1000);
    await f.executor.execute("type_text", target, 1000);
    expect(f.callNames()).toEqual(["list_windows", "bring_to_front", "get_window_state", "type_text"]);
  });

  it("expires enumerated targets and invalidates a prior screenshot when a new observation fails", async () => {
    const f = fixture(), target = { pid: 100111, window_id: 42 };
    const clock = vi.spyOn(Date, "now").mockReturnValue(1_000_000);
    try {
      await f.executor.execute("list_windows", {}, 1000);
      clock.mockReturnValue(1_120_001);
      await expect(f.executor.execute("bring_to_front", target, 1000)).rejects.toThrow("list_windows");
      await f.executor.execute("get_window_state", target, 1000);
      f.failObservation(); await f.executor.execute("get_window_state", target, 1000);
      await expect(f.executor.execute("click", target, 1000)).rejects.toThrow("get_window_state");
    } finally { clock.mockRestore(); }
    expect(f.callNames()).toEqual(["list_windows", "get_window_state", "get_window_state"]);
  });

  it("refuses arbitrary connections, file outputs and global desktop input on window-only tools", async () => {
    const f = fixture();
    for (const parameters of [{ session: "other" }, { screenshot_out_file: "private.txt" }, { scope: "desktop" }, { target: { kind: "desktop" } }]) {
      await expect(f.executor.execute("get_window_state", parameters, 1000)).rejects.toThrow();
    }
    await expect(f.executor.execute("kill_app", {}, 1000)).rejects.toThrow();
    await expect(f.executor.execute("run_script", { script: "1+1" }, 1000)).rejects.toThrow();
    expect(f.callNames()).toEqual([]);
  });

  it("requires a fresh observation and cannot approve actions by operating the host window", async () => {
    const f = fixture(), target = { pid: 100111, window_id: 42, text: "synthetic" };
    await expect(f.executor.execute("type_text", target, 1000)).rejects.toThrow("重新观察");
    await f.executor.execute("get_window_state", target, 1000);
    await expect(f.executor.execute("type_text", { ...target, pid: process.pid }, 1000)).rejects.toThrow("NexBot");
    await expect(f.executor.execute("type_text", { ...target, delivery_mode: "foreground" }, 1000)).rejects.toThrow("后台输入");
    await f.executor.execute("type_text", target, 1000);
    await expect(f.executor.execute("type_text", target, 1000)).rejects.toThrow("重新观察");
    expect(f.callNames()).toEqual(["get_window_state", "type_text"]);
  });

  it("supports element_token target resolution, target object, and background_unavailable foreground escalation", async () => {
    const f = fixture();
    const obs = await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000) as { structured?: { snapshot_id?: string } };
    const snap = obs.structured?.snapshot_id;
    expect(snap).toMatch(/^s[0-9a-f]{8}$/);
    // Clicking via element_token alone resolves pid/window_id from the observed snapshot.
    f.setBgUnavailable(true);
    await f.executor.execute("click", { element_token: `${snap}:7` }, 1000);
    // After background_unavailable, re-observe and escalate to foreground using target object.
    f.setBgUnavailable(false);
    await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000);
    await f.executor.execute("click", { target: { kind: "window", pid: 100111, window_id: 42 }, x: 10, y: 20, delivery_mode: "foreground" }, 1000);
    expect(f.callNames()).toEqual(["get_window_state", "click", "get_window_state", "click"]);
  });

  it("supports desktop-scope input only after a fresh get_desktop_state observation", async () => {
    const f = fixture();
    await expect(f.executor.execute("click", { target: { kind: "desktop", display_id: "primary" }, x: 100, y: 200 }, 1000)).rejects.toThrow("get_desktop_state");
    await f.executor.execute("get_desktop_state", {}, 1000);
    await f.executor.execute("click", { target: { kind: "desktop", display_id: "primary" }, x: 100, y: 200 }, 1000);
    // Consumes desktop observation after write.
    await expect(f.executor.execute("hotkey", { scope: "desktop", keys: ["ctrl", "c"] }, 1000)).rejects.toThrow("get_desktop_state");
    expect(f.callNames()).toEqual(["get_desktop_state", "click"]);
  });

  it("validates run_steps steps, blocks self-window targeting, and refreshes observation when observe:{} succeeds", async () => {
    const f = fixture();
    await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000);
    await expect(f.executor.execute("run_steps", { pid: process.pid, window_id: 42, steps: [{ tool: "click", args: { x: 1, y: 2 } }] }, 1000)).rejects.toThrow("NexBot");
    await expect(f.executor.execute("run_steps", { pid: 100111, window_id: 42, steps: [{ tool: "kill_app", args: { pid: 100111 } }] }, 1000)).rejects.toThrow("不支持");
    await expect(f.executor.execute("run_steps", { pid: 100111, window_id: 42, steps: [{ tool: "click", args: { session: "x" } }] }, 1000)).rejects.toThrow("外部");
    // Valid batch with observe:{} keeps observation fresh for immediate follow-up action!
    await f.executor.execute("run_steps", {
      pid: 100111,
      window_id: 42,
      steps: [
        { tool: "click", args: { x: 10, y: 20 } },
        { tool: "type_text", args: { text: "hello" } },
      ],
      observe: {},
    }, 1000);
    await f.executor.execute("hotkey", { pid: 100111, window_id: 42, keys: ["ctrl", "s"] }, 1000);
    expect(f.callNames()).toEqual(["get_window_state", "run_steps", "hotkey"]);
  });

  it("filters tools list to allowlisted operations only", async () => {
    const f = fixture();
    const res = await f.executor.execute("tools", {}, 1000) as { tools: Array<{ name: string }> };
    const names = res.tools.map((t) => t.name);
    expect(names).toEqual(["list_windows", "get_window_state", "run_steps", "launch_app"]);
    expect(names).not.toContain("kill_app");
    expect(names).not.toContain("run_script");
  });

  it("reports interrupted native input as unknown rather than a retryable failure", async () => {
    const f = fixture(), target = { pid: 100111, window_id: 42, text: "synthetic" };
    await f.executor.execute("get_window_state", target, 1000); f.interrupt();
    expect(await f.executor.execute("type_text", target, 1000)).toMatchObject({ unknown: true });
    await expect(f.executor.execute("type_text", target, 1000)).rejects.toThrow("重新观察");
    expect(f.callNames()).toEqual(["get_window_state", "type_text"]);
  });

  it("consumes the observation when the native driver reports unknown completion", async () => {
    const f = fixture(), target = { pid: 100111, window_id: 42, text: "synthetic" };
    await f.executor.execute("get_window_state", target, 1000); f.unknown();
    expect(await f.executor.execute("type_text", target, 1000)).toMatchObject({ unknown: true });
    await expect(f.executor.execute("type_text", target, 1000)).rejects.toThrow("重新观察");
    expect(f.callNames()).toEqual(["get_window_state", "type_text"]);
  });
});

describe("computer preview target and capture", () => {
  it("tracks window targets, reuses existing app/title metadata and forwards capturePreviewFrame params", async () => {
    const executor = new ComputerExecutor();
    const capturedParams: FrameCaptureParams[] = [];
    let toolCalls = 0;
    executor.load = async () => ({
      supportsPreview: true,
      async callTool(name: string, argsJson: string) {
        toolCalls++;
        const args = JSON.parse(argsJson) as Record<string, unknown>;
        if (name === "list_windows") {
          return {
            text: "windows",
            images: [],
            rawJson: "{}",
            isError: false,
            structuredJson: JSON.stringify({
              windows: [
                { pid: 100111, window_id: 42, app_name: "Safari", title: "Home" },
              ],
            }),
          };
        }
        if (name === "get_window_state") {
          const isSecond = args.window_id === 99;
          return {
            text: "window",
            images: [],
            rawJson: "{}",
            isError: false,
            structuredJson: JSON.stringify(
              isSecond
                ? { snapshot_id: "s00000002" }
                : { snapshot_id: "s00000001", app_name: "Safari", window_title: "NexBot Repo" },
            ),
          };
        }
        return { text: "ok", images: [], rawJson: "{}", isError: false };
      },
      async captureFrame(params: FrameCaptureParams): Promise<CapturedFrame> {
        capturedParams.push(params);
        return {
          hash: "abc123",
          unchanged: false,
          width: 960,
          height: 600,
          frame: { x: 0, y: 0, width: 960, height: 600 },
          capturedAt: 1700000000123,
          mimeType: "image/jpeg",
          jpeg: "ZmFrZQ==",
        };
      },
      async listToolsJson() { return '{"tools":[]}'; },
      async shutdown() {},
    });

    expect(executor.previewTarget).toBeUndefined();
    await expect(executor.capturePreviewFrame()).rejects.toMatchObject({ code: "no_window" });

    // list_windows caches metadata without setting a preview window target.
    await executor.execute("list_windows", {}, 1000, undefined, "call-list");
    expect(executor.previewTarget).toBeUndefined();

    // Read-only get_window_state updates preview target and refreshes title from structured response.
    await executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000, undefined, "call-obs-1");
    expect(executor.previewTarget).toEqual({
      callId: "call-obs-1",
      pid: 100111,
      windowId: 42,
      app: "Safari",
      title: "NexBot Repo",
    });

    const frame = await executor.capturePreviewFrame("prev-hash-1");
    expect(frame.hash).toBe("abc123");
    expect(capturedParams).toEqual([
      {
        pid: 100111,
        windowId: 42,
        maxDimension: PREVIEW_MAX_DIMENSION,
        quality: PREVIEW_JPEG_QUALITY,
        previousHash: "prev-hash-1",
      },
    ]);

    // Subsequent click via element_token reuses cached app/title without extra tool calls.
    const beforeClickToolCalls = toolCalls;
    await executor.execute("click", { element_token: "s00000001:3" }, 1000, undefined, "call-click-1");
    expect(toolCalls).toBe(beforeClickToolCalls + 1);
    expect(executor.previewTarget).toEqual({
      callId: "call-click-1",
      pid: 100111,
      windowId: 42,
      app: "Safari",
      title: "NexBot Repo",
    });

    // Window without available metadata omits app and title keys.
    await executor.execute("get_window_state", { pid: 200222, window_id: 99 }, 1000, undefined, "call-obs-2");
    expect(executor.previewTarget).toEqual({
      callId: "call-obs-2",
      pid: 200222,
      windowId: 99,
    });
    expect("app" in executor.previewTarget!).toBe(false);
    expect("title" in executor.previewTarget!).toBe(false);

    // Rejected write preconditions do not overwrite the valid preview target.
    await expect(executor.execute("click", { pid: 100111, window_id: 42 }, 1000, undefined, "call-rejected")).rejects.toThrow("重新观察");
    expect(executor.previewTarget).toEqual({
      callId: "call-obs-2",
      pid: 200222,
      windowId: 99,
    });

    // Desktop operations set { callId, desktop: true } and refuse frame capture.
    await executor.execute("get_desktop_state", {}, 1000, undefined, "call-desktop-obs");
    expect(executor.previewTarget).toEqual({ callId: "call-desktop-obs", desktop: true });
    await expect(executor.capturePreviewFrame()).rejects.toMatchObject({ code: "desktop_scope" });
    expect(capturedParams).toHaveLength(1);

    await executor.execute("click", { scope: "desktop", x: 10, y: 20 }, 1000, undefined, "call-desktop-click");
    expect(executor.previewTarget).toEqual({ callId: "call-desktop-click", desktop: true });
  });

  it("rejects capturePreviewFrame when the loaded driver lacks captureFrame (cua)", async () => {
    const executor = new ComputerExecutor();
    executor.load = async () => ({
      async callTool() {
        return { text: "ok", images: [], rawJson: "{}", isError: false };
      },
      async listToolsJson() { return '{"tools":[]}'; },
      async shutdown() {},
    });
    await executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000, undefined, "call-1");
    await expect(executor.capturePreviewFrame()).rejects.toMatchObject({ code: "unsupported" });
  });
});
