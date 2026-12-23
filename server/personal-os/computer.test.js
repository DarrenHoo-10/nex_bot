import { describe, expect, it, vi } from "vitest";
import { Check } from "typebox/value";
import { PREVIEW_JPEG_QUALITY, PREVIEW_MAX_DIMENSION } from "../../shared/computer-preview.ts";
import { ComputerExecutor, computerOperations, computerReads, nativeSdkLibraryName, } from "./computer.ts";
import { createPlatformDesktopTargetInspector, extractDesktopTargetCoords } from "./desktop-inspect.ts";
import { computerUseParameters } from "./pi-extensions/computer-use.ts";
function fixture(options = {}) {
    let desktopTarget = {
        hitWindow: { pid: 100111, windowId: 42, processCreateTime: "Sun Nov 15 09:00:00 2026" },
        focusedWindow: { pid: 100111, windowId: 42, processCreateTime: "Sun Nov 15 09:00:00 2026" },
    };
    let processInspector = (pid) => ({
        pid,
        processCreateTime: "Sun Nov 15 09:00:00 2026",
    });
    let windowOwnerInspector = (windowId) => ({
        pid: windowId === 42 ? 100111 : windowId === 84 ? 100222 : windowId === 99 ? 100333 : windowId === 1 ? 222222 : windowId === 2 ? 333333 : 100111,
        windowId,
        processCreateTime: "Sun Nov 15 09:00:00 2026",
    });
    const executor = new ComputerExecutor({
        inspectDesktopTarget: async () => desktopTarget,
        inspectProcess: async (pid) => processInspector?.(pid) ?? null,
        inspectWindowOwner: async (windowId) => windowOwnerInspector?.(windowId) ?? null,
        ...options,
    });
    const calls = [];
    let interrupt = false, unknown = false, failObservation = false, bgUnavailable = false;
    let runStepsStructuredOverride;
    let nextSnapshot = 1;
    executor.load = async () => ({
        async callTool(name, argsJson) {
            const args = JSON.parse(argsJson);
            calls.push({ name, args });
            if (interrupt)
                throw new Error("synthetic interrupted native transport");
            if (bgUnavailable && !computerReads.includes(name)) {
                return { text: "background_unavailable", images: [], rawJson: '{"error":"background_unavailable"}', isError: true, errorCode: "background_unavailable" };
            }
            const snapshotId = `s${String(nextSnapshot++).padStart(8, "0")}`;
            let structured;
            if (name === "list_windows" || name === "launch_app") {
                structured = { windows: [{ pid: 100111, window_id: 42 }, { pid: 100222, window_id: 84 }] };
            }
            else if (name === "get_window_state") {
                structured = { snapshot_id: snapshotId, screenshot_id: `shot-${snapshotId}` };
            }
            else if (name === "zoom") {
                structured = { screenshot_id: `zoom-${snapshotId}` };
            }
            else if (name === "run_steps") {
                if (runStepsStructuredOverride) {
                    structured = runStepsStructuredOverride(args, snapshotId);
                }
                else if (args.observe) {
                    const steps = Array.isArray(args.steps) ? args.steps : [];
                    const lastStepArgs = [...steps].reverse().find((step) => step.args?.pid && step.args?.window_id)?.args;
                    const obsPid = (args.pid ?? lastStepArgs?.pid);
                    const obsWid = (args.window_id ?? lastStepArgs?.window_id);
                    structured = {
                        observation: { snapshot_id: snapshotId },
                        ...(obsPid && obsWid ? { observed: { pid: obsPid, window_id: obsWid } } : {}),
                    };
                }
            }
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
        async shutdown() { },
    });
    return {
        executor,
        calls,
        callNames: () => calls.map((c) => c.name),
        interrupt() { interrupt = true; },
        unknown() { unknown = true; },
        failObservation() { failObservation = true; },
        setBgUnavailable(v) { bgUnavailable = v; },
        setRunStepsStructured(fn) {
            runStepsStructuredOverride = fn;
        },
        setDesktopTarget(v) { desktopTarget = v; },
        setProcessInspector(fn) { processInspector = fn; },
        setWindowOwnerInspector(fn) { windowOwnerInspector = fn; },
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
        let entered;
        const ready = new Promise((resolve) => { entered = resolve; });
        f.executor.load = async () => ({
            callTool: async (_name, _args, options) => new Promise((_resolve, reject) => { entered(); options?.signal?.addEventListener("abort", () => reject(new Error("synthetic manual stop")), { once: true }); }),
            async listToolsJson() { return '{"tools":[]}'; }, async shutdown() { },
        });
        const controller = new AbortController(), pending = f.executor.execute("type_text", target, 20_000, controller.signal);
        await ready;
        controller.abort();
        expect(await pending).toMatchObject({ unknown: true });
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
            f.failObservation();
            await f.executor.execute("get_window_state", target, 1000);
            await expect(f.executor.execute("click", target, 1000)).rejects.toThrow("get_window_state");
        }
        finally {
            clock.mockRestore();
        }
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
        const obs = await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000);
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
        const res = await f.executor.execute("tools", {}, 1000);
        const names = res.tools.map((t) => t.name);
        expect(names).toEqual(["list_windows", "get_window_state", "run_steps", "launch_app"]);
        expect(names).not.toContain("kill_app");
        expect(names).not.toContain("run_script");
    });
    it("reports interrupted native input as unknown rather than a retryable failure", async () => {
        const f = fixture(), target = { pid: 100111, window_id: 42, text: "synthetic" };
        await f.executor.execute("get_window_state", target, 1000);
        f.interrupt();
        expect(await f.executor.execute("type_text", target, 1000)).toMatchObject({ unknown: true });
        await expect(f.executor.execute("type_text", target, 1000)).rejects.toThrow("重新观察");
        expect(f.callNames()).toEqual(["get_window_state", "type_text"]);
    });
    it("consumes the observation when the native driver reports unknown completion", async () => {
        const f = fixture(), target = { pid: 100111, window_id: 42, text: "synthetic" };
        await f.executor.execute("get_window_state", target, 1000);
        f.unknown();
        expect(await f.executor.execute("type_text", target, 1000)).toMatchObject({ unknown: true });
        await expect(f.executor.execute("type_text", target, 1000)).rejects.toThrow("重新观察");
        expect(f.callNames()).toEqual(["get_window_state", "type_text"]);
    });
    it("normalizes run_steps into {tool, args}, merges outer target fields, and rejects conflicting targets", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("get_window_state", winB, 1000);
        // Conflicting top-level target vs pid/window_id is rejected across actions including set_window_frame.
        await expect(f.executor.execute("click", { target: { kind: "window", ...winA }, pid: winB.pid, window_id: winB.window_id, x: 1, y: 2 }, 1000)).rejects.toThrow("冲突");
        await expect(f.executor.execute("set_window_frame", { target: { kind: "window", ...winA }, pid: winA.pid, window_id: winB.window_id, x: 0, y: 0, width: 400, height: 300 }, 1000)).rejects.toThrow("冲突");
        // Conflicting outer field vs args field in run_steps is rejected before calling driver.
        await expect(f.executor.execute("run_steps", {
            steps: [
                { tool: "click", pid: winA.pid, window_id: winA.window_id, args: { pid: winA.pid, window_id: winB.window_id, x: 5, y: 5 } },
            ],
        }, 1000)).rejects.toThrow("冲突");
        await expect(f.executor.execute("run_steps", {
            pid: winA.pid,
            window_id: winA.window_id,
            steps: [
                { tool: "click", delivery_mode: "background", args: { delivery_mode: "foreground", x: 5, y: 5 } },
            ],
        }, 1000)).rejects.toThrow("冲突");
        // Valid run_steps with outer target fields and shorthand step form are normalized to {tool, args} on dispatch.
        await f.executor.execute("run_steps", {
            pid: winB.pid,
            window_id: winB.window_id,
            steps: [
                { tool: "click", pid: winA.pid, window_id: winA.window_id, delivery_mode: "background", args: { x: 10, y: 20 } },
                { type_text: { text: "ok" }, target: { kind: "window", ...winB } },
            ],
        }, 1000);
        const dispatched = f.calls.at(-1);
        expect(dispatched.name).toBe("run_steps");
        expect(dispatched.args.steps).toEqual([
            { tool: "click", args: { x: 10, y: 20, pid: winA.pid, window_id: winA.window_id, delivery_mode: "background" } },
            { tool: "type_text", args: { text: "ok", target: { kind: "window", pid: winB.pid, window_id: winB.window_id }, pid: winB.pid, window_id: winB.window_id } },
        ]);
        // set_window_frame with target object populates matching top-level pid/window_id.
        await f.executor.execute("list_windows", {}, 1000);
        await f.executor.execute("set_window_frame", {
            target: { kind: "window", ...winA },
            x: 10,
            y: 20,
            width: 600,
            height: 400,
        }, 1000);
        expect(f.calls.at(-1)).toMatchObject({
            name: "set_window_frame",
            args: { pid: winA.pid, window_id: winA.window_id, x: 10, y: 20, width: 600, height: 400 },
        });
    });
    it("gates foreground_fallback to false unless every window target is foregroundAllowed (single action and run_steps)", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        // Single action: without prior background_unavailable, foreground_fallback is rewritten to false.
        await f.executor.execute("get_window_state", winA, 1000);
        f.setBgUnavailable(true);
        await f.executor.execute("hotkey", { ...winA, keys: ["cmd", "s"], foreground_fallback: true }, 1000);
        expect(f.calls.at(-1)?.args.foreground_fallback).toBe(false);
        // Now winA IS foregroundAllowed; after re-observing, single action keeps foreground_fallback: true.
        f.setBgUnavailable(false);
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("hotkey", { ...winA, keys: ["cmd", "s"], foreground_fallback: true }, 1000);
        expect(f.calls.at(-1)?.args.foreground_fallback).toBe(true);
        // Batch run_steps: winA allowed, winB NOT allowed -> rewritten to false.
        await f.executor.execute("get_window_state", winA, 1000);
        f.setBgUnavailable(true);
        await f.executor.execute("click", { ...winA, x: 1, y: 1 }, 1000); // grants foregroundAllowed on winA
        f.setBgUnavailable(false);
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("get_window_state", winB, 1000);
        await f.executor.execute("run_steps", {
            foreground_fallback: true,
            steps: [
                { tool: "click", args: { ...winA, x: 5, y: 5 } },
                { tool: "click", args: { ...winB, x: 6, y: 6 } },
            ],
        }, 1000);
        expect(f.calls.at(-1)?.args.foreground_fallback).toBe(false);
        // Grant foregroundAllowed on BOTH winA and winB -> batch keeps foreground_fallback: true.
        f.setBgUnavailable(true);
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("click", { ...winA, x: 1, y: 1 }, 1000);
        await f.executor.execute("get_window_state", winB, 1000);
        await f.executor.execute("click", { ...winB, x: 1, y: 1 }, 1000);
        f.setBgUnavailable(false);
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("get_window_state", winB, 1000);
        await f.executor.execute("run_steps", {
            foreground_fallback: true,
            steps: [
                { tool: "click", args: { ...winA, x: 5, y: 5 } },
                { tool: "click", args: { ...winB, x: 6, y: 6 } },
            ],
        }, 1000);
        expect(f.calls.at(-1)?.args.foreground_fallback).toBe(true);
    });
    it("passes screenshot_id through single actions, run_steps, and computer_use schema", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const obs = await f.executor.execute("get_window_state", winA, 1000);
        expect(obs.structured?.screenshot_id).toMatch(/^shot-s/);
        const zoomed = await f.executor.execute("zoom", { ...winA, x: 0, y: 0, width: 100, height: 100 }, 1000);
        expect(zoomed.structured?.screenshot_id).toMatch(/^zoom-s/);
        // Single pixel click forwards screenshot_id unchanged.
        await f.executor.execute("click", { ...winA, x: 40, y: 50, screenshot_id: obs.structured?.screenshot_id }, 1000);
        expect(f.calls.at(-1)?.args.screenshot_id).toBe(obs.structured?.screenshot_id);
        // run_steps forwards screenshot_id inside step args (and merges outer screenshot_id into args).
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [
                { tool: "click", args: { x: 10, y: 20, screenshot_id: "shot-inside" } },
                { tool: "click", screenshot_id: "shot-outer", args: { x: 30, y: 40 } },
            ],
        }, 1000);
        expect(f.calls.at(-1)?.args.steps).toEqual([
            { tool: "click", args: { x: 10, y: 20, screenshot_id: "shot-inside", pid: winA.pid, window_id: winA.window_id } },
            { tool: "click", args: { x: 30, y: 40, screenshot_id: "shot-outer", pid: winA.pid, window_id: winA.window_id } },
        ]);
        // computer_use Pi schema accepts screenshot_id and documents it.
        expect(Check(computerUseParameters, {
            deviceId: "dev-1",
            operation: "click",
            parameters: { pid: 100111, window_id: 42, x: 10, y: 20, screenshot_id: "shot-1" },
        })).toBe(true);
        expect(computerUseParameters.properties.parameters.description).toContain("screenshot_id");
    });
    it("refreshes run_steps observation only from structured.observed within validated batch targets and follows unified primary window rules", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        const winStranger = { pid: 100333, window_id: 99 };
        // 1. When Swift returns observation_error (no observed), do NOT refresh observation.
        await f.executor.execute("get_window_state", winA, 1000);
        f.setRunStepsStructured((_args, snap) => ({
            observation: { snapshot_id: snap },
            observation_error: "window_not_visible",
        }));
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 1, y: 2 } }],
            observe: {},
        }, 1000);
        await expect(f.executor.execute("hotkey", { ...winA, keys: ["cmd", "s"] }, 1000)).rejects.toThrow("重新观察");
        // 2. When Swift omits observed (legacy shape with only observation), do NOT refresh via guessed primaryWindow.
        await f.executor.execute("get_window_state", winA, 1000);
        f.setRunStepsStructured((_args, snap) => ({
            observation: { snapshot_id: snap },
        }));
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 1, y: 2 } }],
            observe: {},
        }, 1000);
        await expect(f.executor.execute("hotkey", { ...winA, keys: ["cmd", "s"] }, 1000)).rejects.toThrow("重新观察");
        // 3. When Swift returns observed for an unvalidated third-party window, do NOT refresh it or register its snapshot.
        await f.executor.execute("get_window_state", winA, 1000);
        f.setRunStepsStructured(() => ({
            observation: { snapshot_id: "sdeadbeef" },
            observed: { pid: winStranger.pid, window_id: winStranger.window_id },
        }));
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 1, y: 2 } }],
            observe: {},
        }, 1000);
        await expect(f.executor.execute("click", { ...winStranger, x: 1, y: 2 }, 1000)).rejects.toThrow("重新观察");
        await expect(f.executor.execute("click", { element_token: "sdeadbeef:1" }, 1000)).rejects.toThrow("重新观察");
        // 4. Multi-window batch without top-level pid/window_id: primaryWindow is last write step (winB),
        //    but if observed reports winA, only winA is refreshed and snapshot is bound to winA (not winB).
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("get_window_state", winB, 1000);
        f.setRunStepsStructured(() => ({
            observation: { snapshot_id: "s0000cafe" },
            observed: { pid: winA.pid, window_id: winA.window_id },
        }));
        await f.executor.execute("run_steps", {
            steps: [
                { tool: "click", args: { ...winA, x: 1, y: 1 } },
                { tool: "click", args: { ...winB, x: 2, y: 2 } },
            ],
            observe: {},
        }, 1000, undefined, "call-multi-no-top");
        expect(f.executor.previewTarget).toMatchObject({ callId: "call-multi-no-top", pid: winA.pid, windowId: winA.window_id });
        await expect(f.executor.execute("click", { ...winB, x: 3, y: 3 }, 1000)).rejects.toThrow("重新观察");
        // Token from s0000cafe resolves to winA (which WAS refreshed).
        await f.executor.execute("click", { element_token: "s0000cafe:1" }, 1000);
        expect(f.executor.previewTarget).toMatchObject({ pid: winA.pid, windowId: winA.window_id });
        // 5. Batch WITH top-level pid/window_id (winA) while a step targets winB: primaryWindow is top-level winA.
        await f.executor.execute("get_window_state", winB, 1000);
        f.setRunStepsStructured(() => ({
            observation: { snapshot_id: "s0000babe" },
            observed: { pid: winA.pid, window_id: winA.window_id },
        }));
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { ...winB, x: 2, y: 2 } }],
            observe: {},
        }, 1000, undefined, "call-top-wins");
        expect(f.executor.previewTarget).toMatchObject({ callId: "call-top-wins", pid: winA.pid, windowId: winA.window_id });
        // winA (the top-level batch window) is allowed to be refreshed by observed.
        await f.executor.execute("click", { element_token: "s0000babe:2" }, 1000);
        expect(f.executor.previewTarget).toMatchObject({ pid: winA.pid, windowId: winA.window_id });
    });
    it("lets cua refresh observation only from verified ok/state matching pid/window_id", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        f.executor.activeProvider = "cua";
        f.setRunStepsStructured((args, snap) => ({
            ok: true,
            steps: args.steps.map((s, index) => ({ index, tool: s.tool, ok: true })),
            observation: { ok: true, state: { pid: winA.pid, window_id: winA.window_id, snapshot_id: snap } },
        }));
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("run_steps", { ...winA, steps: [{ tool: "click", args: { x: 1, y: 2 } }], observe: {} }, 1000);
        await f.executor.execute("hotkey", { ...winA, keys: ["cmd", "s"] }, 1000);
        // Multi-window batch without top-level pid/window_id observes primaryWindow (winB); missing state.pid/window_id must NOT refresh.
        f.setRunStepsStructured((args, snap) => ({
            ok: true,
            steps: args.steps.map((s, index) => ({ index, tool: s.tool, ok: true })),
            observation: { ok: true, state: { snapshot_id: snap } },
        }));
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("get_window_state", winB, 1000);
        await f.executor.execute("run_steps", {
            steps: [
                { tool: "click", args: { ...winA, x: 1, y: 1 } },
                { tool: "click", args: { ...winB, x: 2, y: 2 } },
            ],
            observe: {},
        }, 1000);
        await expect(f.executor.execute("click", { ...winA, x: 3, y: 3 }, 1000)).rejects.toThrow("重新观察");
        await expect(f.executor.execute("click", { ...winB, x: 3, y: 3 }, 1000)).rejects.toThrow("重新观察");
    });
    it("normalizes uppercase element_token, rejects unregistered tokens without batch fallback, and injects pid/window_id on both native and cua", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        f.executor.activeProvider = "nex-computer:embedded";
        // Observe winA (and grant foregroundAllowed) and winB (then consume winB's observation).
        await f.executor.execute("get_window_state", winA, 1000);
        f.setBgUnavailable(true);
        await f.executor.execute("click", { ...winA, x: 1, y: 1 }, 1000);
        f.setBgUnavailable(false);
        await f.executor.execute("get_window_state", winA, 1000);
        const obsB = await f.executor.execute("get_window_state", winB, 1000);
        const snapB = obsB.structured.snapshot_id;
        await f.executor.execute("click", { ...winB, x: 2, y: 2 }, 1000); // consumes winB observation
        // Uppercase token for winB resolves to winB (not batch default winA) and is rejected because winB was consumed.
        const upperTokenB = `${snapB.toUpperCase()}:3`;
        await expect(f.executor.execute("run_steps", {
            ...winA,
            delivery_mode: "foreground",
            steps: [{ tool: "click", args: { element_token: upperTokenB } }],
        }, 1000)).rejects.toThrow("重新观察");
        // Unregistered token must NEVER fall back to batch default winA (nor single-step explicit winA).
        await expect(f.executor.execute("run_steps", {
            ...winA,
            delivery_mode: "foreground",
            steps: [{ tool: "click", args: { element_token: "sdeadbeef:1" } }],
        }, 1000)).rejects.toThrow("重新观察");
        await expect(f.executor.execute("click", { ...winA, element_token: "sdeadbeef:1" }, 1000)).rejects.toThrow("重新观察");
        // After re-observing winB, uppercase token succeeds in background and native dispatch includes explicit pid/window_id.
        const obsB2 = await f.executor.execute("get_window_state", winB, 1000);
        const upperTokenB2 = `${obsB2.structured.snapshot_id.toUpperCase()}:5`;
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { element_token: upperTokenB2 } }],
        }, 1000);
        expect(f.calls.at(-1)?.args.steps).toEqual([
            { tool: "click", args: { element_token: upperTokenB2, pid: winB.pid, window_id: winB.window_id } },
        ]);
        // Single-step native action by element_token also includes validated pid/window_id.
        const obsB3 = await f.executor.execute("get_window_state", winB, 1000);
        await f.executor.execute("click", { element_token: `${obsB3.structured.snapshot_id.toUpperCase()}:2` }, 1000);
        expect(f.calls.at(-1)?.args).toMatchObject({
            element_token: `${obsB3.structured.snapshot_id.toUpperCase()}:2`,
            pid: winB.pid,
            window_id: winB.window_id,
        });
        // cua driver ALSO receives explicit pid/window_id per step so CUA 0.68.0 cannot inherit another window's context.
        const fCua = fixture();
        fCua.executor.activeProvider = "cua";
        const cuaObs = await fCua.executor.execute("get_window_state", winA, 1000);
        const cuaToken = `${cuaObs.structured.snapshot_id}:1`;
        await fCua.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { element_token: cuaToken } }],
        }, 1000);
        expect(fCua.calls.at(-1)?.args.steps).toEqual([
            { tool: "click", args: { element_token: cuaToken, pid: winA.pid, window_id: winA.window_id } },
        ]);
    });
    it("grants foreground eligibility only from structured background_unavailable error codes on executed write steps", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        // Custom driver hook to return exact Swift error shapes.
        let nextResult;
        const origLoad = f.executor.load.bind(f.executor);
        f.executor.load = async () => {
            const base = await origLoad();
            return {
                ...base,
                async callTool(name, argsJson, options) {
                    if (nextResult) {
                        const out = nextResult;
                        nextResult = undefined;
                        return out;
                    }
                    return base.callTool(name, argsJson, options);
                },
            };
        };
        // 1. Report scenario: expect { window_title_contains: "background_unavailable" } fails with timeout.
        await f.executor.execute("get_window_state", winA, 1000);
        nextResult = {
            text: '0/1 steps completed\nStep 0 failed. timeout: expect did not match. window_title_contains="background_unavailable"',
            images: [],
            isError: true,
            errorCode: "timeout",
            structuredJson: JSON.stringify({
                steps: [
                    {
                        index: 0,
                        tool: "expect",
                        ok: false,
                        error_code: "timeout",
                        message: 'expect did not match: window_title_contains="background_unavailable"',
                    },
                ],
                completed: 0,
                failed_at: 0,
                error_code: "timeout",
            }),
            rawJson: '{"isError":true,"errorCode":"timeout","text":"window_title_contains=background_unavailable"}',
            action: { completion: 1 },
        };
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ expect: { window_title_contains: "background_unavailable" } }],
        }, 1000);
        await expect(f.executor.execute("click", { ...winA, x: 10, y: 20, delivery_mode: "foreground" }, 1000)).rejects.toThrow("后台输入");
        // 2. Report scenario: invalid screenshot_id: "background_unavailable" echoes string in invalid_arguments error.
        await f.executor.execute("get_window_state", winA, 1000);
        nextResult = {
            text: "invalid_arguments: screenshot_id 'background_unavailable' is unknown or expired",
            images: [],
            isError: true,
            errorCode: "invalid_arguments",
            structuredJson: JSON.stringify({ error_code: "invalid_arguments" }),
            rawJson: '{"isError":true,"errorCode":"invalid_arguments","text":"screenshot_id background_unavailable"}',
            action: { completion: 1 },
        };
        await f.executor.execute("click", { ...winA, x: 10, y: 20, screenshot_id: "background_unavailable" }, 1000);
        await f.executor.execute("get_window_state", winA, 1000);
        await expect(f.executor.execute("click", { ...winA, x: 10, y: 20, delivery_mode: "foreground" }, 1000)).rejects.toThrow("后台输入");
        // 3. Batch failure with missing/invalid failed_at or pointing to a check step must NOT fall back to primaryWindow.
        for (const badStructured of [
            { steps: [], completed: 0, error_code: "background_unavailable" }, // missing failed_at
            { steps: [], completed: 0, failed_at: 99, error_code: "background_unavailable" }, // out-of-range failed_at
            {
                steps: [{ index: 0, tool: "expect", ok: false, error_code: "background_unavailable" }],
                completed: 0,
                failed_at: 0,
                error_code: "background_unavailable",
            }, // check step
            {
                steps: [
                    { index: 0, tool: "expect", ok: true },
                    { index: 1, tool: "click", ok: false, error_code: "timeout" },
                ],
                completed: 1,
                failed_at: 1,
                error_code: "background_unavailable",
            }, // step row error_code is not background_unavailable
        ]) {
            await f.executor.execute("get_window_state", winA, 1000);
            nextResult = {
                text: "failed",
                images: [],
                isError: true,
                errorCode: "background_unavailable",
                structuredJson: JSON.stringify(badStructured),
                rawJson: "{}",
                action: { completion: 1 },
            };
            await f.executor.execute("run_steps", {
                ...winA,
                steps: [
                    { expect: { text_present: "ready" } },
                    { tool: "click", args: { x: 1, y: 2 } },
                ],
            }, 1000);
            await f.executor.execute("get_window_state", winA, 1000);
            await expect(f.executor.execute("click", { ...winA, x: 1, y: 2, delivery_mode: "foreground" }, 1000)).rejects.toThrow("后台输入");
        }
        // 4. Legitimate batch write failure on step 1 (winB) grants foreground ONLY to winB, not batch default winA.
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("get_window_state", winB, 1000);
        nextResult = {
            text: "1/2 steps completed\nStep 1 failed. background_unavailable: requires foreground",
            images: [],
            isError: true,
            errorCode: "background_unavailable",
            structuredJson: JSON.stringify({
                steps: [
                    { index: 0, tool: "click", ok: true, via: "pid-events" },
                    { index: 1, tool: "click", ok: false, error_code: "background_unavailable", message: "requires foreground" },
                ],
                completed: 1,
                failed_at: 1,
                error_code: "background_unavailable",
            }),
            rawJson: "{}",
            action: { completion: 1 },
        };
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [
                { tool: "click", args: { x: 1, y: 1 } },
                { tool: "click", args: { ...winB, x: 2, y: 2 } },
            ],
        }, 1000);
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("get_window_state", winB, 1000);
        await expect(f.executor.execute("click", { ...winA, x: 1, y: 1, delivery_mode: "foreground" }, 1000)).rejects.toThrow("后台输入");
        await f.executor.execute("click", { ...winB, x: 2, y: 2, delivery_mode: "foreground" }, 1000);
    });
    it("rejects {tool} steps missing args and rejects misplaced outer action parameters", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const obs = await f.executor.execute("get_window_state", winA, 1000);
        const token = `${obs.structured.snapshot_id}:3`;
        const callsBefore = f.calls.length;
        // Report trigger: { tool: "click", element_token, action: "show_menu" } missing args.
        await expect(f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", element_token: token, action: "show_menu" }],
        }, 1000)).rejects.toThrow("args");
        // Missing args even without extra action params.
        await expect(f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", element_token: token }],
        }, 1000)).rejects.toThrow("args");
        // args present, but outer action param would otherwise be silently dropped.
        await expect(f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { element_token: token }, action: "show_menu" }],
        }, 1000)).rejects.toThrow("action");
        // Shorthand form with outer action param is also rejected.
        await expect(f.executor.execute("run_steps", {
            ...winA,
            steps: [{ click: { element_token: token }, modifiers: ["cmd"] }],
        }, 1000)).rejects.toThrow("modifiers");
        expect(f.calls).toHaveLength(callsBefore);
    });
    it("preserves valid outer target fields on wait_for/expect check steps while keeping them read-only", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        const winUnobserved = { pid: 100333, window_id: 99 };
        await f.executor.execute("get_window_state", winA, 1000);
        const obsB = await f.executor.execute("get_window_state", winB, 1000);
        const tokenB = `${obsB.structured.snapshot_id}:4`;
        // Grant foreground on winA only (NOT winB / winUnobserved); check steps must not block foreground_fallback.
        f.setBgUnavailable(true);
        await f.executor.execute("click", { ...winA, x: 1, y: 1 }, 1000);
        f.setBgUnavailable(false);
        await f.executor.execute("get_window_state", winA, 1000);
        // Conflicts on check steps are rejected.
        await expect(f.executor.execute("run_steps", {
            ...winA,
            steps: [{ wait_for: { element_token: tokenB, exists: true }, element_token: `${obsB.structured.snapshot_id}:5` }],
        }, 1000)).rejects.toThrow("冲突");
        await expect(f.executor.execute("run_steps", {
            ...winA,
            steps: [{ wait_for: { text_present: "done" }, pid: winA.pid, target: { kind: "window", ...winB } }],
        }, 1000)).rejects.toThrow("冲突");
        await expect(f.executor.execute("run_steps", {
            ...winA,
            steps: [{ expect: { text_present: "done" }, element_token: tokenB, pid: winA.pid, window_id: winA.window_id }],
        }, 1000)).rejects.toThrow("冲突");
        await expect(f.executor.execute("run_steps", {
            ...winA,
            steps: [{ wait_for: { text_present: "done" }, delivery_mode: "foreground" }],
        }, 1000)).rejects.toThrow("delivery_mode");
        // Valid cross-window wait_for / expect: unobserved window allowed, outer fields preserved, read-only.
        // Also test that observed reporting the check-step window is NOT allowed (not in allowedObservedWindowKeys).
        f.setRunStepsStructured(() => ({
            observation: { snapshot_id: "s00007777" },
            observed: { pid: winUnobserved.pid, window_id: winUnobserved.window_id },
        }));
        await f.executor.execute("run_steps", {
            ...winA,
            foreground_fallback: true,
            steps: [
                { tool: "click", args: { x: 10, y: 20 } },
                { wait_for: { text_present: "done" }, pid: winUnobserved.pid, window_id: winUnobserved.window_id },
                { expect: [{ text_present: "ok" }], target: { kind: "window", ...winB } },
                { wait_for: { exists: true, element_token: tokenB }, element_token: tokenB },
            ],
            observe: {},
        }, 1000);
        const dispatched = f.calls.at(-1);
        expect(dispatched.args.foreground_fallback).toBe(true);
        expect(dispatched.args.steps).toEqual([
            { tool: "click", args: { x: 10, y: 20, pid: winA.pid, window_id: winA.window_id } },
            { wait_for: { text_present: "done" }, pid: winUnobserved.pid, window_id: winUnobserved.window_id },
            { expect: [{ text_present: "ok" }], target: { kind: "window", ...winB }, pid: winB.pid, window_id: winB.window_id },
            { wait_for: { exists: true, element_token: tokenB }, element_token: tokenB, pid: winB.pid, window_id: winB.window_id },
        ]);
        expect(dispatched.args.observe).toMatchObject({ pid: winA.pid, window_id: winA.window_id });
        // Check steps did NOT consume winB's write eligibility, and winUnobserved was NOT added to allowedObservedWindowKeys.
        await f.executor.execute("click", { ...winB, x: 5, y: 5 }, 1000);
        await expect(f.executor.execute("click", { ...winUnobserved, x: 5, y: 5 }, 1000)).rejects.toThrow("重新观察");
    });
    it("blocks cua observation refresh on mismatched state.pid/window_id, ok:false, or partial failure, and rejects ambiguous observe", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        f.executor.activeProvider = "cua";
        // Batch/steps target winA, observe explicitly targets winB -> must NOT refresh winA or bind snapshot.
        f.setRunStepsStructured(() => ({
            ok: true,
            steps: [{ index: 0, tool: "click", ok: true }],
            observation: { ok: true, state: { pid: winB.pid, window_id: winB.window_id, snapshot_id: "s00001111" } },
        }));
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 10, y: 20 } }],
            observe: { ...winB },
        }, 1000);
        await expect(f.executor.execute("hotkey", { ...winA, keys: ["cmd", "s"] }, 1000)).rejects.toThrow("重新观察");
        await expect(f.executor.execute("click", { element_token: "s00001111:1" }, 1000)).rejects.toThrow("重新观察");
        // Partial observe target (cannot unambiguously resolve) -> rejected before calling driver.
        await f.executor.execute("get_window_state", winA, 1000);
        await expect(f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 10, y: 20 } }],
            observe: { pid: winA.pid },
        }, 1000)).rejects.toThrow("observe");
        // observe:{} with observation.state carrying mismatched pid/window_id -> must NOT refresh winA.
        f.setRunStepsStructured(() => ({
            ok: true,
            steps: [{ index: 0, tool: "click", ok: true }],
            observation: { ok: true, state: { snapshot_id: "s00002222", pid: winB.pid, window_id: winB.window_id } },
        }));
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 10, y: 20 } }],
            observe: {},
        }, 1000);
        await expect(f.executor.execute("hotkey", { ...winA, keys: ["cmd", "s"] }, 1000)).rejects.toThrow("重新观察");
        // observation.ok === false -> must NOT refresh winA.
        f.setRunStepsStructured(() => ({
            ok: true,
            steps: [{ index: 0, tool: "click", ok: true }],
            observation: { ok: false, state: { snapshot_id: "s00002223", pid: winA.pid, window_id: winA.window_id } },
        }));
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 10, y: 20 } }],
            observe: {},
        }, 1000);
        await expect(f.executor.execute("hotkey", { ...winA, keys: ["cmd", "s"] }, 1000)).rejects.toThrow("重新观察");
        // observe targeting winA AND observation.ok === true matching winA -> DOES refresh winA and binds snapshot.
        f.setRunStepsStructured(() => ({
            ok: true,
            steps: [{ index: 0, tool: "click", ok: true }],
            observation: { ok: true, state: { snapshot_id: "s00003333", pid: winA.pid, window_id: winA.window_id } },
        }));
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 10, y: 20 } }],
            observe: { ...winA },
        }, 1000);
        await f.executor.execute("click", { element_token: "s00003333:1" }, 1000);
    });
    it("refuses to refresh write eligibility on empty observations lacking both snapshot_id and screenshot", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        let customResponse;
        const origLoad = f.executor.load.bind(f.executor);
        f.executor.load = async () => {
            const base = await origLoad();
            return {
                ...base,
                async callTool(name, argsJson, options) {
                    if (customResponse) {
                        const out = customResponse;
                        customResponse = undefined;
                        return out;
                    }
                    return base.callTool(name, argsJson, options);
                },
            };
        };
        // 1. Degraded get_window_state (screenshot unavailable, no tree) must not grant write eligibility.
        customResponse = {
            text: "degraded",
            images: [],
            isError: false,
            rawJson: "{}",
            structuredJson: JSON.stringify({
                snapshot_id: null,
                pid: winA.pid,
                window_id: winA.window_id,
                screenshot: null,
                degraded_reason: "px_capture_unavailable",
            }),
        };
        await f.executor.execute("get_window_state", { ...winA, include_accessibility_tree: false, include_screenshot: true }, 1000);
        await expect(f.executor.execute("click", { ...winA, x: 10, y: 20 }, 1000)).rejects.toThrow("重新观察");
        // 2. Screenshot-only get_window_state WITH non-empty image DOES grant write eligibility.
        customResponse = {
            text: "screenshot ok",
            images: [{ mimeType: "image/jpeg", dataBase64: "ZmFrZQ==" }],
            isError: false,
            rawJson: "{}",
            structuredJson: JSON.stringify({
                snapshot_id: null,
                pid: winA.pid,
                window_id: winA.window_id,
                screenshot: { width: 800, height: 600, screenshot_id: "img00000001" },
                screenshot_id: "img00000001",
            }),
        };
        await f.executor.execute("get_window_state", { ...winA, include_accessibility_tree: false, include_screenshot: true }, 1000);
        await f.executor.execute("click", { ...winA, x: 10, y: 20 }, 1000);
        // 3. run_steps with observed window but degraded empty observation (no snapshot_id, no images) must not refresh.
        await f.executor.execute("get_window_state", winA, 1000);
        customResponse = {
            text: "1/1 steps completed",
            images: [],
            isError: false,
            rawJson: "{}",
            structuredJson: JSON.stringify({
                steps: [{ index: 0, tool: "click", ok: true }],
                completed: 1,
                observed: { pid: winA.pid, window_id: winA.window_id },
                observation: {
                    snapshot_id: null,
                    pid: winA.pid,
                    window_id: winA.window_id,
                    screenshot: null,
                    degraded_reason: "px_capture_unavailable",
                },
            }),
        };
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 1, y: 2 } }],
            observe: { include_accessibility_tree: false, include_screenshot: true },
        }, 1000);
        await expect(f.executor.execute("click", { ...winA, x: 1, y: 2 }, 1000)).rejects.toThrow("重新观察");
        // 4. cua empty observation (no snapshot_id, no images) must not refresh either.
        f.executor.activeProvider = "cua";
        await f.executor.execute("get_window_state", winA, 1000);
        customResponse = {
            text: "1/1 steps completed",
            images: [],
            isError: false,
            rawJson: "{}",
            structuredJson: JSON.stringify({
                ok: true,
                steps: [{ index: 0, tool: "click", ok: true }],
                observation: { ok: true, state: { pid: winA.pid, window_id: winA.window_id, snapshot_id: null } },
            }),
        };
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 1, y: 2 } }],
            observe: {},
        }, 1000);
        await expect(f.executor.execute("click", { ...winA, x: 1, y: 2 }, 1000)).rejects.toThrow("重新观察");
        // 5. run_steps screenshot-only observation WITH non-empty image DOES refresh write eligibility.
        f.executor.activeProvider = "nex-computer:embedded";
        await f.executor.execute("get_window_state", winA, 1000);
        customResponse = {
            text: "1/1 steps completed",
            images: [{ mimeType: "image/jpeg", dataBase64: "ZmFrZQ==" }],
            isError: false,
            rawJson: "{}",
            structuredJson: JSON.stringify({
                observed: { pid: winA.pid, window_id: winA.window_id },
                observation: { snapshot_id: null, screenshot_id: "img00000002" },
            }),
        };
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { x: 1, y: 2 } }],
            observe: { include_accessibility_tree: false, include_screenshot: true },
        }, 1000);
        await f.executor.execute("click", { ...winA, x: 1, y: 2 }, 1000);
    });
    it("does not re-inject stale TS screenshot_id on native pixel actions, preserves explicit IDs, and clears cache on tree-only degrade or resize", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        f.executor.activeProvider = "nex-computer:standalone";
        const windowShots = f.executor.windowScreenshots;
        const zoomShots = f.executor.zoomScreenshots;
        const winAKey = `${winA.pid}:${winA.window_id}`;
        // 1. Successful screenshot + zoom record IDs in TS cache, while omitted screenshot_id stays omitted
        //    so Swift's SnapshotStore resolves its bounded/TTL-checked default geometry directly.
        const obsA = await f.executor.execute("get_window_state", winA, 1000);
        expect(windowShots.get(winAKey)).toBe(obsA.structured.screenshot_id);
        const zoomA = await f.executor.execute("zoom", { ...winA, x1: 0, y1: 0, x2: 100, y2: 100 }, 1000);
        expect(f.calls.at(-1)?.args.screenshot_id).toBeUndefined();
        expect(zoomShots.get(winAKey)).toBe(zoomA.structured.screenshot_id);
        await f.executor.execute("click", { ...winA, x: 10, y: 20 }, 1000);
        expect(f.calls.at(-1)?.args.screenshot_id).toBeUndefined();
        // Explicit screenshot_id is preserved unchanged.
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("drag", { ...winA, from_x: 1, from_y: 2, to_x: 3, to_y: 4, screenshot_id: "img-explicit" }, 1000);
        expect(f.calls.at(-1)?.args.screenshot_id).toBe("img-explicit");
        // 2. Successful screenshot -> degraded tree-only observation (no screenshot_id) -> clears TS caches and omits screenshot_id on pixel action.
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("zoom", { ...winA, x1: 0, y1: 0, x2: 50, y2: 50 }, 1000);
        expect(windowShots.has(winAKey)).toBe(true);
        expect(zoomShots.has(winAKey)).toBe(true);
        const origLoad = f.executor.load.bind(f.executor);
        let nextTreeOnly = false;
        let nextFrame;
        f.executor.load = async () => {
            const base = await origLoad();
            return {
                ...base,
                async callTool(name, argsJson, options) {
                    if (name === "get_window_state" && (nextTreeOnly || nextFrame)) {
                        const parsed = JSON.parse(argsJson);
                        f.calls.push({ name, args: parsed });
                        const structured = { snapshot_id: "s0000bbbb" };
                        if (!nextTreeOnly)
                            structured.screenshot_id = "shot-resized";
                        if (nextFrame)
                            structured.frame = { x: 0, y: 0, ...nextFrame };
                        return { text: "obs", images: [], rawJson: "{}", isError: false, structuredJson: JSON.stringify(structured) };
                    }
                    return base.callTool(name, argsJson, options);
                },
            };
        };
        nextTreeOnly = true;
        await f.executor.execute("get_window_state", winA, 1000);
        expect(windowShots.has(winAKey)).toBe(false);
        expect(zoomShots.has(winAKey)).toBe(false);
        await f.executor.execute("click", { ...winA, x: 10, y: 20 }, 1000);
        expect(f.calls.at(-1)?.args.screenshot_id).toBeUndefined();
        // 3. Window resize clears stale zoom screenshot cache while recording the new window screenshot.
        nextTreeOnly = false;
        nextFrame = { width: 800, height: 600 };
        await f.executor.execute("get_window_state", winA, 1000);
        zoomShots.set(winAKey, "zoom-before-resize");
        nextFrame = { width: 1024, height: 768 };
        await f.executor.execute("get_window_state", winA, 1000);
        expect(zoomShots.has(winAKey)).toBe(false);
        expect(windowShots.get(winAKey)).toBe("shot-resized");
    });
});
describe("computer preview target and capture", () => {
    it("tracks window targets, reuses existing app/title metadata and forwards capturePreviewFrame params", async () => {
        const executor = new ComputerExecutor({
            platform: "darwin",
            inspectDesktopTarget: async () => ({
                hitWindow: { pid: 100111, windowId: 42 },
                focusedWindow: { pid: 100111, windowId: 42 },
            }),
        });
        const capturedParams = [];
        let toolCalls = 0;
        executor.load = async () => ({
            supportsPreview: true,
            async callTool(name, argsJson) {
                toolCalls++;
                const args = JSON.parse(argsJson);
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
                        structuredJson: JSON.stringify(isSecond
                            ? { snapshot_id: "s00000002" }
                            : { snapshot_id: "s00000001", app_name: "Safari", window_title: "NexBot Repo" }),
                    };
                }
                return { text: "ok", images: [], rawJson: "{}", isError: false };
            },
            async captureFrame(params) {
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
            async shutdown() { },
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
        expect("app" in executor.previewTarget).toBe(false);
        expect("title" in executor.previewTarget).toBe(false);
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
        const executor = new ComputerExecutor({ platform: "darwin" });
        executor.load = async () => ({
            async callTool() {
                return { text: "ok", images: [], rawJson: "{}", isError: false };
            },
            async listToolsJson() { return '{"tools":[]}'; },
            async shutdown() { },
        });
        await executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000, undefined, "call-1");
        await expect(executor.capturePreviewFrame()).rejects.toMatchObject({ code: "unsupported" });
    });
    it("sets previewTarget only after driver confirms success and revokes on self_target/failure/cancel", async () => {
        const executor = new ComputerExecutor({ platform: "darwin" });
        let previewSeenDuringCall;
        let nextResult = { text: "ok", images: [], rawJson: "{}", isError: false, structuredJson: JSON.stringify({ snapshot_id: "s00000001" }) };
        executor.load = async () => ({
            supportsPreview: true,
            async callTool() {
                previewSeenDuringCall = executor.previewTarget;
                return nextResult;
            },
            async listToolsJson() { return '{"tools":[]}'; },
            async shutdown() { },
        });
        // Self-process read is rejected before reaching driver.
        await expect(executor.execute("get_window_state", { pid: process.pid, window_id: 1 }, 1000, undefined, "call-self-pid")).rejects.toThrow("NexBot");
        expect(executor.previewTarget).toBeUndefined();
        // Driver rejects with self_target -> previewTarget stays undefined (never set before confirmation).
        nextResult = { text: "self", images: [], rawJson: "{}", isError: true, errorCode: "self_target" };
        await executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000, undefined, "call-self-driver");
        expect(previewSeenDuringCall).toBeUndefined();
        expect(executor.previewTarget).toBeUndefined();
        // Successful read commits previewTarget only AFTER callTool returns.
        nextResult = { text: "ok", images: [], rawJson: "{}", isError: false, structuredJson: JSON.stringify({ snapshot_id: "s00000002", pid: 100111, window_id: 42 }) };
        const genBefore = executor.previewGeneration;
        await executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000, undefined, "call-ok");
        expect(previewSeenDuringCall).toBeUndefined();
        expect(executor.previewTarget).toEqual({ callId: "call-ok", pid: 100111, windowId: 42 });
        expect(executor.previewGeneration).toBe(genBefore + 1);
        // Subsequent self_target on the same HWND revokes previewTarget and bumps generation.
        nextResult = { text: "self", images: [], rawJson: "{}", isError: true, errorCode: "self_target" };
        await executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000, undefined, "call-recycled-self");
        expect(executor.previewTarget).toBeUndefined();
        expect(executor.previewGeneration).toBe(genBefore + 2);
    });
    it("pins A -> B -> omitted-target run_steps and encodes check steps per provider (inside predicate for CUA, outer for native)", async () => {
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        for (const provider of ["cua", "nex-computer:embedded"]) {
            const f = fixture();
            f.executor.activeProvider = provider;
            await f.executor.execute("get_window_state", winA, 1000);
            await f.executor.execute("get_window_state", winB, 1000);
            await f.executor.execute("run_steps", {
                ...winA,
                steps: [
                    { tool: "click", args: { ...winA, x: 1, y: 1 } },
                    { tool: "click", args: { ...winB, x: 2, y: 2 } },
                    { tool: "type_text", args: { text: "stays-on-A" } },
                    provider === "cua"
                        ? { expect: [{ text: "done" }, { role: "button", name: "OK", gone: true }] }
                        : { expect: { text_present: "done" } },
                ],
                observe: {},
            }, 1000);
            const dispatched = f.calls.at(-1);
            const steps = dispatched.args.steps;
            expect(steps[0]).toMatchObject({ tool: "click", args: { pid: winA.pid, window_id: winA.window_id } });
            expect(steps[1]).toMatchObject({ tool: "click", args: { pid: winB.pid, window_id: winB.window_id } });
            expect(steps[2]).toMatchObject({ tool: "type_text", args: { text: "stays-on-A", pid: winA.pid, window_id: winA.window_id } });
            if (provider === "cua") {
                // CUA 0.68.0 parse_step rejects outer pid/window_id on check steps; bind inside each predicate.
                expect(steps[3]).toEqual({
                    expect: [
                        { text: "done", pid: winA.pid, window_id: winA.window_id },
                        { role: "button", name: "OK", gone: true, pid: winA.pid, window_id: winA.window_id },
                    ],
                });
            }
            else {
                expect(steps[3]).toEqual({ expect: { text_present: "done" }, pid: winA.pid, window_id: winA.window_id });
            }
            expect(dispatched.args.observe).toMatchObject({ pid: winA.pid, window_id: winA.window_id });
        }
        // CUA rejects native-only check predicates, fuzzy app/window selectors, >4 expects, and conflicting predicate pid.
        const fCua = fixture();
        fCua.executor.activeProvider = "cua";
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ expect: { text_present: "nope" } }] }, 1000)).rejects.toThrow("text_present");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ wait_for: { text: "hi", app: "Safari" } }] }, 1000)).rejects.toThrow("app/window");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ expect: [{ text: "1" }, { text: "2" }, { text: "3" }, { text: "4" }, { text: "5" }] }] }, 1000)).rejects.toThrow("最多支持 4");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ expect: { text: "hi", pid: winB.pid, window_id: winB.window_id }, ...winA }] }, 1000)).rejects.toThrow("冲突");
        // CUA 0.68.0 wait_for and expect share Check::parse (batch_tools/locate.rs).
        await fCua.executor.execute("run_steps", {
            ...winA,
            steps: [
                { wait_for: { role: "button", name: "Save", enabled: true, timeout_ms: 5000 } },
                { wait_for: { text: "OK", gone: true } },
                { expect: { role: "textbox", value: "ready", selected: false } },
            ],
        }, 1000);
        const cuaCheckSteps = fCua.calls.at(-1).args.steps;
        expect(cuaCheckSteps).toEqual([
            { wait_for: { role: "button", name: "Save", enabled: true, timeout_ms: 5000, pid: winA.pid, window_id: winA.window_id } },
            { wait_for: { text: "OK", gone: true, pid: winA.pid, window_id: winA.window_id } },
            { expect: { role: "textbox", value: "ready", selected: false, pid: winA.pid, window_id: winA.window_id } },
        ]);
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ expect: { gone: true } }] }, 1000)).rejects.toThrow("role、name 或 text");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ wait_for: { gone: true } }] }, 1000)).rejects.toThrow("role、name 或 text");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ expect: { role: "button", name: "OK", gone: true, enabled: false } }] }, 1000)).rejects.toThrow("gone: true");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ expect: { text: "hi", enabled: true } }] }, 1000)).rejects.toThrow("role 或 name");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ wait_for: { text: "hi", timeout_ms: 10001 } }] }, 1000)).rejects.toThrow("timeout_ms");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ wait_for: { text: "hi", timeout_ms: -1 } }] }, 1000)).rejects.toThrow("timeout_ms");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ wait_for: { text: "hi", timeout_ms: 1.5 } }] }, 1000)).rejects.toThrow("timeout_ms");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ expect: { role: "textbox", value: "" } }] }, 1000)).rejects.toThrow("非空字符串");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ expect: { role: "textbox", value: "   " } }] }, 1000)).rejects.toThrow("非空字符串");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ expect: { role: "textbox", value_contains: "" } }] }, 1000)).rejects.toThrow("非空字符串");
        await expect(fCua.executor.execute("run_steps", { ...winA, steps: [{ wait_for: { role: "textbox", value_contains: "  " } }] }, 1000)).rejects.toThrow("非空字符串");
    });
    it("never grants preview eligibility to batch default window A when all actions operate on B without observing A", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        await f.executor.execute("get_window_state", winB, 1000, undefined, "obs-b");
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { ...winB, x: 5, y: 6 } }],
        }, 1000, undefined, "call-default-a-act-b");
        expect(f.executor.previewTarget).toMatchObject({ callId: "call-default-a-act-b", pid: winB.pid, windowId: winB.window_id });
        // Check-only batch with no observe revokes previewTarget and increments generation.
        const genBefore = f.executor.previewGeneration;
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ expect: { text_present: "ok" } }],
        }, 1000, undefined, "call-check-only");
        expect(f.executor.previewTarget).toBeUndefined();
        expect(f.executor.previewGeneration).toBe(genBefore + 1);
        // Trailing observe returning an unverified/failed observation revokes previewTarget.
        await f.executor.execute("get_window_state", winB, 1000, undefined, "obs-b2");
        const genBeforeObsFail = f.executor.previewGeneration;
        f.setRunStepsStructured(() => ({ observation_error: "failed" }));
        await f.executor.execute("run_steps", {
            ...winA,
            steps: [{ tool: "click", args: { ...winB, x: 1, y: 1 } }],
            observe: {},
        }, 1000, undefined, "call-obs-fail");
        expect(f.executor.previewTarget).toBeUndefined();
        expect(f.executor.previewGeneration).toBe(genBeforeObsFail + 1);
    });
    it("parses CUA 0.68.0 failed_step/steps[].code for foreground escalation and refuses replay on partial failure", async () => {
        const f = fixture();
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        f.executor.activeProvider = "cua";
        await f.executor.execute("get_window_state", winA, 1000, undefined, "call-old-a");
        await f.executor.execute("get_window_state", winB, 1000, undefined, "call-old-b");
        const genBeforePartial = f.executor.previewGeneration;
        f.setRunStepsStructured(() => ({
            ok: false,
            failed_step: 1,
            steps: [
                { index: 0, tool: "click", ok: true },
                { index: 1, tool: "click", ok: false, code: "background_unavailable" },
            ],
            observation: { ok: true, state: { pid: winA.pid, window_id: winA.window_id, snapshot_id: "s0000aaaa" } },
        }));
        const callsBefore = f.calls.length;
        const outcome = await f.executor.execute("run_steps", {
            ...winA,
            steps: [
                { tool: "click", args: { x: 1, y: 1 } },
                { tool: "click", args: { ...winB, x: 2, y: 2 } },
            ],
            observe: {},
        }, 1000, undefined, "call-partial");
        expect(outcome.isError).toBe(true);
        expect(f.calls.length).toBe(callsBefore + 1); // never replayed on partial success
        expect(f.executor.previewTarget).toBeUndefined();
        expect(f.executor.previewGeneration).toBe(genBeforePartial + 1);
        // Observation from a failed batch must NOT refresh winA.
        await expect(f.executor.execute("click", { ...winA, x: 1, y: 1 }, 1000)).rejects.toThrow("重新观察");
        // Only winB (failed_step 1) gained foreground eligibility.
        await f.executor.execute("get_window_state", winA, 1000);
        await f.executor.execute("get_window_state", winB, 1000);
        await expect(f.executor.execute("click", { ...winA, x: 1, y: 1, delivery_mode: "foreground" }, 1000)).rejects.toThrow("后台输入");
        await f.executor.execute("click", { ...winB, x: 2, y: 2, delivery_mode: "foreground" }, 1000);
    });
    it("revokes prior preview target on failed, thrown, or unknown run_steps unless generation already advanced", async () => {
        const winA = { pid: 100111, window_id: 42 };
        const winB = { pid: 100222, window_id: 84 };
        // CUA steps[i].code without isError or ok:false still revokes the prior target.
        const fCode = fixture();
        fCode.executor.activeProvider = "cua";
        await fCode.executor.execute("get_window_state", winA, 1000, undefined, "call-prev-code");
        const genCode = fCode.executor.previewGeneration;
        fCode.setRunStepsStructured(() => ({ steps: [{ index: 0, tool: "click", code: "timeout" }] }));
        await fCode.executor.execute("run_steps", { ...winA, steps: [{ tool: "click", args: { x: 1, y: 1 } }] }, 1000, undefined, "call-run-code");
        expect(fCode.executor.previewTarget).toBeUndefined();
        expect(fCode.executor.previewGeneration).toBe(genCode + 1);
        // Check-only run_steps throwing an exception (empty action targets) still revokes the prior target.
        const fThrow = fixture();
        await fThrow.executor.execute("get_window_state", winA, 1000, undefined, "call-prev-throw");
        const genThrow = fThrow.executor.previewGeneration;
        fThrow.interrupt();
        expect(await fThrow.executor.execute("run_steps", { ...winA, steps: [{ expect: { text_present: "ok" } }] }, 1000, undefined, "call-run-throw")).toMatchObject({ unknown: true });
        expect(fThrow.executor.previewTarget).toBeUndefined();
        expect(fThrow.executor.previewGeneration).toBe(genThrow + 1);
        // Unknown completion (completion=2) on run_steps targeting another window still revokes the prior target.
        const fUnk = fixture();
        await fUnk.executor.execute("get_window_state", winA, 1000, undefined, "call-prev-unk");
        await fUnk.executor.execute("get_window_state", winB, 1000, undefined, "call-prev-unk-b");
        const genUnk = fUnk.executor.previewGeneration;
        fUnk.unknown();
        expect(await fUnk.executor.execute("run_steps", { ...winA, steps: [{ tool: "click", args: { x: 1, y: 1 } }] }, 1000, undefined, "call-run-unk")).toMatchObject({ unknown: true });
        expect(fUnk.executor.previewTarget).toBeUndefined();
        expect(fUnk.executor.previewGeneration).toBe(genUnk + 1);
        // A failing run_steps must NOT clear a newer preview target that completed concurrently while awaiting callTool.
        const fConc = new ComputerExecutor();
        let releaseRun;
        let runEntered;
        const runReady = new Promise((resolve) => { runEntered = resolve; });
        fConc.load = async () => ({
            async callTool(name) {
                if (name === "get_window_state") {
                    return { text: "ok", images: [], rawJson: "{}", isError: false, structuredJson: JSON.stringify({ snapshot_id: "s00000001" }) };
                }
                runEntered();
                await new Promise((resolve) => { releaseRun = resolve; });
                return { text: "timeout", images: [], rawJson: "{}", isError: true, errorCode: "timeout" };
            },
            async listToolsJson() { return '{"tools":[]}'; },
            async shutdown() { },
        });
        await fConc.execute("get_window_state", winA, 1000, undefined, "call-older");
        const pendingRun = fConc.execute("run_steps", { ...winA, steps: [{ tool: "click", args: { x: 1, y: 1 } }] }, 5000, undefined, "call-failing-run");
        await runReady;
        await fConc.execute("get_window_state", winB, 1000, undefined, "call-newer");
        const newerGen = fConc.previewGeneration;
        releaseRun();
        await pendingRun;
        expect(fConc.previewTarget).toMatchObject({ callId: "call-newer", pid: winB.pid, windowId: winB.window_id });
        expect(fConc.previewGeneration).toBe(newerGen);
    });
    it("blocks separate GUI process, bundleId, executable path, and PID reuse via protected identity registry (P0-02)", async () => {
        const f = fixture({
            protectedIdentities: [{ pid: 222222, bundleId: "cn.nexorai.nexbot.mac", executablePath: "/Applications/NexBot.app/Contents/MacOS/NexBot" }],
        });
        await f.executor.execute("get_window_state", { pid: 222222, window_id: 1 }, 1000);
        await expect(f.executor.execute("click", { pid: 222222, window_id: 1, x: 5, y: 5 }, 1000)).rejects.toThrow("NexBot");
        // Static bundleId / executablePath fallback protects even unattached NexBot windows
        await f.executor.execute("get_window_state", { pid: 333333, window_id: 2 }, 1000);
        f.setProcessInspector((pid) => (pid === 333333 ? { pid, bundleId: "cn.nexorai.nexbot.mac" } : null));
        await expect(f.executor.execute("click", { pid: 333333, window_id: 2, x: 5, y: 5 }, 1000)).rejects.toThrow("NexBot");
        // launch_app targeting NexBot itself via bundle_id, aumid (incl. fixture AUMID), name, .app path, or file/custom URL is rejected (P1.09)
        const dynProtected = fixture({
            protectedIdentities: [{ executablePath: "/opt/custom-protected/my-runner" }],
        });
        await expect(dynProtected.executor.execute("launch_app", { urls: ["file:///opt/custom-protected/my-runner"] }, 1000)).rejects.toThrow("NexBot");
        for (const badLaunch of [
            { bundle_id: "cn.nexorai.nexbot.mac" },
            { aumid: "com.nexbot.client" },
            { aumid: "com.nexbot.client.fixture.abcdef012345" },
            { name: "NexBot" },
            { name: "NexBot Client" },
            { path: "/Applications/NexBot.app" },
            { urls: ["nexbot://settings"] },
            { urls: ["file:///Applications/NexBot.app/Contents/MacOS/NexBot"] },
        ]) {
            await expect(f.executor.execute("launch_app", badLaunch, 1000)).rejects.toThrow("NexBot");
        }
        // Re-listing windows after PID reuse MUST invalidate A's stale screenshot, snapshot token & foreground grant (P0.02)!
        let reuseCreateTime = "Sun Nov 15 09:00:00 2026";
        f.setProcessInspector((pid) => ({ pid, processCreateTime: reuseCreateTime }));
        f.setWindowOwnerInspector((windowId) => ({ pid: 100111, windowId, processCreateTime: reuseCreateTime }));
        const obsA = await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000);
        const snapA = obsA.structured.snapshot_id;
        // Process B reuses pid 100111 & window_id 42, then list_windows observes B's new createTime
        reuseCreateTime = "Wed Nov 18 14:00:00 2026";
        await f.executor.execute("list_windows", {}, 1000);
        await expect(f.executor.execute("click", { pid: 100111, window_id: 42, x: 5, y: 5 }, 1000)).rejects.toThrow("get_window_state");
        await expect(f.executor.execute("click", { element_token: `${snapA}:1` }, 1000)).rejects.toThrow("element_token");
        f.setProcessInspector((pid) => ({ pid, processCreateTime: "Sun Nov 15 09:00:00 2026" }));
        f.setWindowOwnerInspector((windowId) => ({ pid: 100111, windowId, processCreateTime: "Sun Nov 15 09:00:00 2026" }));
        // Window ownership mismatch (windowId now belongs to another PID) fails closed even on bring_to_front (P0.02)
        await f.executor.execute("list_windows", {}, 1000);
        f.setWindowOwnerInspector((windowId) => ({ pid: 999888, windowId, processCreateTime: "Sun Nov 15 09:00:00 2026" }));
        await expect(f.executor.execute("bring_to_front", { pid: 100111, window_id: 42 }, 1000)).rejects.toThrow("所属进程");
        f.setWindowOwnerInspector((windowId) => ({ pid: 100111, windowId, processCreateTime: "Sun Nov 15 09:00:00 2026" }));
        // bring_to_front requires observed processCreateTime (no exemption when inspectProcess failed during list_windows, P0.02)
        f.setProcessInspector(() => null);
        await f.executor.execute("list_windows", {}, 1000);
        f.setProcessInspector((pid) => ({ pid, processCreateTime: "Sun Nov 15 09:00:00 2026" }));
        await expect(f.executor.execute("bring_to_front", { pid: 100111, window_id: 42 }, 1000)).rejects.toThrow("进程创建身份");
        // element_token mismatch against explicit pid/window_id or missing snapshot fails closed (P0.02)
        await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000);
        await expect(f.executor.execute("click", { pid: 100111, window_id: 42, element_token: "s99999999:1" }, 1000)).rejects.toThrow("element_token");
        // Failed live inspectProcess (null) fails closed on window writes (P0.02)
        f.setProcessInspector(() => null);
        await expect(f.executor.execute("click", { pid: 100111, window_id: 42, x: 5, y: 5 }, 1000)).rejects.toThrow("进程身份");
        // PID reuse detected between observation and write
        let createTime = "Sun Nov 15 09:00:00 2026";
        f.setProcessInspector((pid) => (pid === 100111 ? { pid, processCreateTime: createTime } : null));
        f.setWindowOwnerInspector((windowId) => ({ pid: 100111, windowId, processCreateTime: createTime }));
        await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000);
        createTime = "Mon Nov 16 10:00:00 2026";
        await expect(f.executor.execute("click", { pid: 100111, window_id: 42, x: 5, y: 5 }, 1000)).rejects.toThrow("PID 已复用");
    });
    it("rejects desktop-scope and ambiguous mixed run_steps across outer defaults, step.args, and nested objects (R01 / P2.01)", async () => {
        const f = fixture();
        await f.executor.execute("get_desktop_state", {}, 1000);
        await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000);
        const rejectedBatches = [
            { scope: "desktop", steps: [{ tool: "click", args: { x: 10, y: 20 } }] },
            { target: { kind: "desktop" }, steps: [{ tool: "click", args: { x: 10, y: 20 } }] },
            { pid: 100111, window_id: 42, steps: [{ tool: "click", scope: "desktop", args: { x: 10, y: 20 } }] },
            { pid: 100111, window_id: 42, steps: [{ tool: "click", args: { target: { kind: "desktop" }, x: 10, y: 20 } }] },
            { pid: 100111, window_id: 42, steps: [{ click: { scope: "desktop", x: 10, y: 20 } }] },
            { pid: 100111, window_id: 42, steps: [{ click: { target: { kind: "desktop" }, x: 10, y: 20 } }] },
            { pid: 100111, window_id: 42, steps: [{ click: { args: { scope: "desktop" }, x: 10, y: 20 } }] },
        ];
        for (const batch of rejectedBatches) {
            await expect(f.executor.execute("run_steps", batch, 1000)).rejects.toThrow("run_steps 不支持全局桌面写入");
        }
        // Ambiguous mixed tool + shorthand, multiple shorthand keys, or conflicting top-level vs nested target are rejected (P2.01)
        await expect(f.executor.execute("run_steps", { pid: 100111, window_id: 42, steps: [{ tool: "click", args: { x: 1, y: 2 }, type_text: { text: "hi" } }] }, 1000)).rejects.toThrow("不能同时指定");
        await expect(f.executor.execute("run_steps", { pid: 100111, window_id: 42, steps: [{ click: { x: 1, y: 2 }, type_text: { text: "hi" } }] }, 1000)).rejects.toThrow("多个子操作键");
        await expect(f.executor.execute("run_steps", { pid: 100111, window_id: 42, steps: [{ window_id: 42, click: { window_id: 99, x: 1, y: 2 } }] }, 1000)).rejects.toThrow("参数冲突");
        expect(f.callNames()).toEqual(["get_desktop_state", "get_window_state"]);
        // Valid shorthand preserves top-level pid, window_id and delivery_mode in the ACTUAL dispatched driver args (P2.01)
        await f.executor.execute("run_steps", {
            pid: 100111,
            window_id: 999,
            steps: [{ pid: 100111, window_id: 42, delivery_mode: "background", click: { x: 15, y: 25 } }],
        }, 1000);
        const dispatched = f.calls.at(-1);
        expect(dispatched?.name).toBe("run_steps");
        expect(dispatched?.args.steps).toEqual([
            { tool: "click", args: { pid: 100111, window_id: 42, delivery_mode: "background", x: 15, y: 25 } },
        ]);
    });
    it("extracts operation-specific desktop coordinates and preserves macOS JXA return contract (P1.08)", async () => {
        expect(extractDesktopTargetCoords("hotkey", { keys: ["ctrl", "c"] })).toEqual({ needHit: false, allowCursor: false });
        expect(extractDesktopTargetCoords("click", { x: 12, y: 34 })).toEqual({ needHit: true, allowCursor: false, x: 12, y: 34 });
        expect(extractDesktopTargetCoords("drag", { from_x: 1, from_y: 2, to_x: 9, to_y: 10 })).toEqual({
            needHit: true, allowCursor: false, x: 1, y: 2, endX: 9, endY: 10,
        });
        // macOS JXA script returns JSON and enriches with processCreateTime via inspectProcess
        let seenJxa = "";
        const macInspector = createPlatformDesktopTargetInspector({
            platform: "darwin",
            run: async (file, args) => {
                if (file === "osascript") {
                    seenJxa = args[args.length - 1] ?? "";
                    return {
                        code: 0,
                        stdout: JSON.stringify({
                            hitWindow: { pid: 100111, windowId: 42, bundleId: "com.example.app" },
                            secondaryHitWindow: null,
                            focusedWindow: { pid: 100111, windowId: 42, bundleId: "com.example.app" },
                        }),
                    };
                }
                if (file === "ps")
                    return { code: 0, stdout: "Sun Nov 15 09:00:00 2026 /Applications/Example.app/Contents/MacOS/Example\n" };
                return { code: 0, stdout: '"CFBundleIdentifier"="com.example.app"\n' };
            },
        });
        const snap = await macInspector({ x: 10, y: 20 }, "click");
        expect(seenJxa).toContain("return JSON.stringify(");
        expect(seenJxa).toContain("AXFocusedWindow");
        expect(snap?.hitWindow).toMatchObject({ pid: 100111, windowId: 42, processCreateTime: "Sun Nov 15 09:00:00 2026" });
        expect(snap?.focusedWindow).toMatchObject({ pid: 100111, windowId: 42, processCreateTime: "Sun Nov 15 09:00:00 2026" });
        // Unknown keyboard focus rejects keyboard-only desktop writes, and drag destination mismatch rejects drag (P1.08)
        const f = fixture();
        await f.executor.execute("get_desktop_state", {}, 1000);
        f.setDesktopTarget({ hitWindow: null, focusedWindow: null });
        await expect(f.executor.execute("hotkey", { scope: "desktop", keys: ["ctrl", "c"] }, 1000)).rejects.toThrow("键盘焦点");
        f.setDesktopTarget({
            hitWindow: { pid: 100111, windowId: 42, processCreateTime: "Sun Nov 15 09:00:00 2026" },
            secondaryHitWindow: { pid: 100222, windowId: 99, processCreateTime: "Sun Nov 15 09:00:00 2026" },
            focusedWindow: { pid: 100111, windowId: 42, processCreateTime: "Sun Nov 15 09:00:00 2026" },
        });
        await expect(f.executor.execute("drag", { scope: "desktop", from_x: 1, from_y: 2, to_x: 90, to_y: 90 }, 1000)).rejects.toThrow("拖拽终点");
    });
    it("counts pre-dispatch probes against the execution timeout budget and never dispatches writes after deadline (R3.02)", async () => {
        let inspectCalls = 0;
        const f = fixture({
            inspectProcess: async (pid) => {
                inspectCalls += 1;
                if (inspectCalls >= 2) {
                    await new Promise((resolve) => {
                        const t = setTimeout(resolve, 400);
                        t.unref?.();
                    });
                }
                return { pid, processCreateTime: "Sun Nov 15 09:00:00 2026" };
            },
        });
        await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000);
        const beforeCalls = f.calls.length;
        await expect(f.executor.execute("click", { pid: 100111, window_id: 42, x: 10, y: 10 }, 50)).rejects.toThrow("预算已耗尽");
        expect(f.calls.length).toBe(beforeCalls);
    });
    it("enforces fail-closed hit/focus/protected/windowId/process verification on single-step desktop writes (R01 / P1.08)", async () => {
        // Without inspectDesktopTarget, desktop writes fail closed
        const bare = new ComputerExecutor();
        bare.load = async () => ({
            async callTool() { return { text: "ok", images: [], rawJson: "{}", isError: false }; },
            async listToolsJson() { return '{"tools":[]}'; },
            async shutdown() { },
        });
        await bare.execute("get_desktop_state", {}, 1000);
        await expect(bare.execute("click", { scope: "desktop", x: 10, y: 10 }, 1000)).rejects.toThrow("实时核验");
        const f = fixture({ protectedIdentities: [{ pid: 555555 }] });
        await f.executor.execute("get_desktop_state", {}, 1000);
        // Missing windowId fails closed (P1.08)
        f.setDesktopTarget({ hitWindow: { pid: 100111 }, focusedWindow: { pid: 100111 } });
        await expect(f.executor.execute("click", { scope: "desktop", x: 10, y: 10 }, 1000)).rejects.toThrow("窗口号");
        // Null inspectProcess fails closed (P1.08)
        f.setDesktopTarget({ hitWindow: { pid: 100111, windowId: 42 }, focusedWindow: { pid: 100111, windowId: 42 } });
        f.setProcessInspector(() => null);
        await expect(f.executor.execute("click", { scope: "desktop", x: 10, y: 10 }, 1000)).rejects.toThrow("进程身份");
        f.setProcessInspector((pid) => ({ pid, processCreateTime: "Sun Nov 15 09:00:00 2026" }));
        // Focus mismatch (hit window != focused window)
        f.setDesktopTarget({ hitWindow: { pid: 100111, windowId: 42 }, focusedWindow: { pid: 100222, windowId: 99 } });
        await expect(f.executor.execute("click", { scope: "desktop", x: 10, y: 10 }, 1000)).rejects.toThrow("不一致");
        // Protected focused or hit window
        f.setDesktopTarget({ hitWindow: { pid: 555555, windowId: 7 }, focusedWindow: { pid: 555555, windowId: 7 } });
        await expect(f.executor.execute("click", { scope: "desktop", x: 10, y: 10 }, 1000)).rejects.toThrow("NexBot");
        // Unknown attribution
        f.setDesktopTarget({ hitWindow: null, focusedWindow: { pid: 100111, windowId: 42 } });
        await expect(f.executor.execute("click", { scope: "desktop", x: 10, y: 10 }, 1000)).rejects.toThrow("归属不明");
        expect(f.callNames()).toEqual(["get_desktop_state"]);
    });
    it("invalidates all caches including snapshots on desktopEpoch transitions and blocks late pre-lock writebacks (R01 / P1-10)", async () => {
        const f = fixture();
        const obs = await f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 1000);
        const snap = obs.structured.snapshot_id;
        await f.executor.execute("get_desktop_state", {}, 1000);
        const epochBefore = f.executor.getDesktopEpoch();
        // Screen locks: returns screen_locked immediately without invoking driver
        f.executor.setLockState("locked");
        expect(f.executor.getDesktopEpoch()).toBeGreaterThan(epochBefore);
        const lockedRes = await f.executor.execute("click", { element_token: `${snap}:1` }, 1000);
        expect(lockedRes).toMatchObject({ isError: true, errorCode: "screen_locked" });
        expect(f.callNames()).toEqual(["get_window_state", "get_desktop_state"]);
        // Screen unlocks: ALL prior caches including snapshots were cleared, so element_token & desktop are invalid
        f.executor.setLockState("unlocked");
        await expect(f.executor.execute("click", { element_token: `${snap}:1` }, 1000)).rejects.toThrow();
        await expect(f.executor.execute("click", { scope: "desktop", x: 1, y: 1 }, 1000)).rejects.toThrow("get_desktop_state");
        // Unknown lock state (e.g. helper disconnected) refuses writes
        f.executor.notifyHelperDisconnected();
        expect(f.executor.getLockState()).toBe("unknown");
        await expect(f.executor.execute("click", { pid: 100111, window_id: 42, x: 1, y: 1 }, 1000)).rejects.toThrow("锁态");
        f.executor.setLockState("unlocked");
        // Late-returning pre-lock observation settles original call without repopulating caches
        let releaseObs;
        const obsGate = new Promise((resolve) => { releaseObs = resolve; });
        let markObsDispatched;
        const obsDispatched = new Promise((resolve) => { markObsDispatched = resolve; });
        f.executor.load = async () => ({
            async callTool(name) {
                if (name === "get_window_state") {
                    markObsDispatched();
                    await obsGate;
                    return { text: "late-obs", images: [], rawJson: "{}", isError: false, structuredJson: JSON.stringify({ snapshot_id: "s99999999" }) };
                }
                return { text: "ok", images: [], rawJson: "{}", isError: false };
            },
            async listToolsJson() { return '{"tools":[]}'; },
            async shutdown() { },
        });
        const inFlightObs = f.executor.execute("get_window_state", { pid: 100111, window_id: 42 }, 5000);
        // Explicitly wait until native callTool has been entered before advancing lock state (R4.02)
        await obsDispatched;
        f.executor.setLockState("locked");
        f.executor.setLockState("unlocked");
        releaseObs();
        const settled = await inFlightObs;
        expect(settled.text).toBe("late-obs");
        expect(settled.isError).toBe(false);
        // Neither observed nor snapshots was repopulated by the cross-epoch response!
        await expect(f.executor.execute("click", { element_token: "s99999999:1" }, 1000)).rejects.toThrow();
        await expect(f.executor.execute("click", { pid: 100111, window_id: 42, x: 5, y: 5 }, 1000)).rejects.toThrow("重新观察");
        // Un-dispatched read waiting on load() is rejected if desktopEpoch advances before callTool (P1.10)
        let releaseLoad;
        const loadGate = new Promise((resolve) => { releaseLoad = resolve; });
        let markLoadEntered;
        const loadEntered = new Promise((resolve) => { markLoadEntered = resolve; });
        let dispatchedRead = false;
        f.executor.load = async () => {
            markLoadEntered();
            await loadGate;
            return {
                async callTool() { dispatchedRead = true; return { text: "should-not-run", images: [], rawJson: "{}", isError: false }; },
                async listToolsJson() { return '{"tools":[]}'; },
                async shutdown() { },
            };
        };
        const pendingRead = f.executor.execute("get_desktop_state", {}, 5000);
        await loadEntered;
        f.executor.setLockState("locked");
        f.executor.setLockState("unlocked");
        releaseLoad();
        await expect(pendingRead).rejects.toThrow("桌面状态已变化");
        expect(dispatchedRead).toBe(false);
    });
});
