import { afterEach, describe, expect, it } from "vitest";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { createPersonalApp } from "./index.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";
import { COMPUTER_USE_TOOL_NAME, discoverPiExtensionPaths, extensionToolStepName, isBridgedExtensionTool, resolveBridgedExtensionTool, } from "./pi-extensions/index.ts";
const cleanup = [];
afterEach(async () => {
    for (const close of cleanup.splice(0).reverse())
        await close();
});
async function waitFor(check, timeoutMs = 30_000) {
    const deadline = Date.now() + timeoutMs;
    while (!check()) {
        if (Date.now() > deadline)
            throw new Error("Timed out waiting for condition");
        await new Promise((resolve) => setTimeout(resolve, 40));
    }
}
describe("NexBot Pi extensions", () => {
    it("resolves bridged computer_use arguments deterministically and rejects forged action overrides", () => {
        expect(isBridgedExtensionTool(COMPUTER_USE_TOOL_NAME)).toBe(true);
        expect(isBridgedExtensionTool("broker")).toBe(false);
        expect(isBridgedExtensionTool("custom_tool")).toBe(false);
        expect(resolveBridgedExtensionTool(COMPUTER_USE_TOOL_NAME, {
            deviceId: "dev-1",
            operation: "list_windows",
            parameters: { pid: 42 },
        })).toEqual({
            action: "device.computer",
            deviceId: "dev-1",
            operation: "list_windows",
            parameters: { pid: 42 },
        });
        expect(resolveBridgedExtensionTool(COMPUTER_USE_TOOL_NAME, {
            action: "device.exec",
            deviceId: "dev-1",
            operation: "list_windows",
        })).toBeUndefined();
        expect(extensionToolStepName("weather_lookup")).toBe("pi.weather_lookup");
        expect(extensionToolStepName("pi.weather_lookup")).toBe("pi.weather_lookup");
    });
    it("discovers only explicit managed Pi extensions and never ambient directories", () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-pi-ext-discover-"));
        cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
        const managed = path.join(dir, "pi-extensions");
        mkdirSync(path.join(managed, "pkg-ext"), { recursive: true });
        mkdirSync(path.join(managed, "ignored-dir"), { recursive: true });
        mkdirSync(path.join(dir, ".pi", "extensions"), { recursive: true });
        const fileExt = path.join(managed, "alpha.ts");
        const pkgExt = path.join(managed, "pkg-ext");
        writeFileSync(fileExt, "export default function () {}\n");
        writeFileSync(path.join(pkgExt, "index.ts"), "export default function () {}\n");
        writeFileSync(path.join(managed, "ignored-dir", "notes.txt"), "not an extension\n");
        writeFileSync(path.join(dir, ".pi", "extensions", "ambient.ts"), "export default function () {}\n");
        const found = discoverPiExtensionPaths(dir);
        expect(found).toEqual([path.resolve(fileExt), path.resolve(pkgExt)].sort((a, b) => a.localeCompare(b)));
    });
    it("exposes computer_use as a first-party Pi extension tool alongside broker and executes via Core/DeviceNode", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-pi-computer-"));
        cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
        const model = await startFakeModel();
        cleanup.push(() => model.close());
        const app = await createPersonalApp({
            dir,
            key: randomBytes(32),
            token: "synthetic",
            identity: false,
            memoryRuntime: false,
            modelCatalog: { fetchDisabled: true, readSnapshot: () => undefined, log: () => { } },
        });
        cleanup.push(() => app.close());
        await waitFor(() => app.node.status === "已连接");
        app.node.computer.available = () => true;
        const executed = [];
        const tinyPng = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aSu8AAAAASUVORK5CYII=";
        app.node.computer.execute = async (operation, parameters) => {
            executed.push({ operation, parameters });
            return {
                text: operation === "get_window_state" ? "window_id=456 [1] Button 提交" : "ok",
                images: operation === "get_window_state" ? [{ type: "image", mimeType: "image/png", data: tinyPng }] : [],
                isError: false,
                errorCode: undefined,
                structured: undefined,
            };
        };
        app.node.configure({ ...app.node.config, computer: true });
        await waitFor(() => app.node.status === "已连接" && app.gateway.inventory()[0]?.granted.computer === true);
        app.store.saveConfig({ provider: "openai", endpoint: model.origin + "/v1", model: "fixture", apiKey: "synthetic" });
        const bot = app.store.createBot("Pi插件验收");
        const deviceId = app.gateway.hostDeviceId;
        model.scripts.push({
            kind: "openai-tool",
            calls: [
                {
                    id: "pi-cua-1",
                    name: COMPUTER_USE_TOOL_NAME,
                    args: JSON.stringify({
                        deviceId,
                        operation: "get_window_state",
                        parameters: { pid: 123, window_id: 456, query: "提交" },
                    }),
                },
            ],
        }, { kind: "openai-text", text: "已通过 Pi 插件观察窗口。" });
        const sent = app.agents.send(bot, "用电脑插件看下窗口", "pi-cua-input");
        await waitFor(() => app.store.get("SELECT ended_at FROM tasks WHERE id=?", sent.taskId)?.ended_at != null);
        expect(app.store.get("SELECT status FROM tasks WHERE id=?", sent.taskId)?.status).toBe("succeeded");
        expect(executed).toEqual([{ operation: "get_window_state", parameters: { pid: 123, window_id: 456, query: "提交" } }]);
        const firstRequest = JSON.parse(model.requests[0].body);
        const toolNames = firstRequest.tools.map((tool) => tool.function.name);
        expect(toolNames[0]).toBe("broker");
        expect(toolNames).toContain(COMPUTER_USE_TOOL_NAME);
        const secondRequest = JSON.parse(model.requests[1].body);
        expect(JSON.stringify(secondRequest.messages)).toContain("data:image/png;base64,");
        const call = app.store.get("SELECT id,tool_name,status FROM tool_calls WHERE task_id=?", sent.taskId);
        expect(call.tool_name).toBe("device.computer");
        expect(call.status).toBe("succeeded");
        const previewResponse = await fetch(`${app.origin}/api/preview?callId=${encodeURIComponent(String(call.id))}`, {
            headers: { Authorization: "Bearer synthetic" },
        });
        expect(previewResponse.status).toBe(200);
        const preview = (await previewResponse.json());
        expect(preview.images).toEqual([{ mimeType: "image/png", data: tinyPng }]);
    }, 60_000);
    it("loads managed third-party Pi extensions and executes their registered tools with step tracing", async () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-pi-custom-ext-"));
        cleanup.push(() => rmSync(dir, { recursive: true, force: true }));
        const extDir = path.join(dir, "pi-extensions");
        mkdirSync(extDir, { recursive: true });
        writeFileSync(path.join(extDir, "echo-plugin.ts"), `import { Type } from "typebox";
export default function (pi) {
  pi.registerTool({
    name: "pi_echo",
    label: "Pi Echo",
    description: "Echo a label via a managed Pi extension.",
    promptSnippet: "测试 Pi 扩展回声工具。",
    parameters: Type.Object({ label: Type.String() }),
    async execute(_toolCallId, params) {
      return {
        content: [{ type: "text", text: "echo:" + params.label }],
        details: { echoed: params.label },
      };
    },
  });
}
`);
        const model = await startFakeModel();
        cleanup.push(() => model.close());
        const app = await createPersonalApp({
            dir,
            key: randomBytes(32),
            token: "synthetic",
            identity: false,
            memoryRuntime: false,
            hostDevice: false,
            modelCatalog: { fetchDisabled: true, readSnapshot: () => undefined, log: () => { } },
        });
        cleanup.push(() => app.close());
        app.store.saveConfig({ provider: "openai", endpoint: model.origin + "/v1", model: "fixture", apiKey: "synthetic" });
        const bot = app.store.createBot("外部Pi插件验收");
        model.scripts.push({ kind: "openai-tool", calls: [{ id: "ext-call-1", name: "pi_echo", args: JSON.stringify({ label: "nexbot" }) }] }, { kind: "openai-text", text: "插件返回 echo:nexbot。" });
        const sent = app.agents.send(bot, "调用外部 Pi 插件", "pi-ext-input");
        await waitFor(() => app.store.get("SELECT ended_at FROM tasks WHERE id=?", sent.taskId)?.ended_at != null);
        expect(app.store.get("SELECT status FROM tasks WHERE id=?", sent.taskId)?.status).toBe("succeeded");
        const firstRequest = JSON.parse(model.requests[0].body);
        const toolNames = firstRequest.tools.map((tool) => tool.function.name);
        expect(toolNames[0]).toBe("broker");
        expect(toolNames).toContain("pi_echo");
        expect(model.requests[0].body).toContain("测试 Pi 扩展回声工具");
        expect(model.requests[1].body).toContain("echo:nexbot");
        const step = app.store.get("SELECT tool_name,status,result_json FROM tool_calls WHERE task_id=?", sent.taskId);
        expect(step).toMatchObject({ tool_name: "pi.pi_echo", status: "succeeded" });
        expect(String(step?.result_json)).toContain("echo:nexbot");
    }, 60_000);
});
