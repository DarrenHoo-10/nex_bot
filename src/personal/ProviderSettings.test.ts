// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Connection, State } from "./api";
const fixture = vi.hoisted(() => ({ api: vi.fn(), listConnectionModels: vi.fn() }));
vi.mock("./api", async (original) => ({ ...await original<typeof import("./api")>(), api: fixture.api, listConnectionModels: fixture.listConnectionModels }));
import { ProviderSettings } from "./ProviderSettings";
import { LibraryPreferences } from "./LibraryPreferences";
import { ModelSettingsPanels } from "./ModelSettings";
import { ModelMenu, type ModelChoice } from "./components/ModelMenu";
import { ImageModelSettings } from "./ImageModelSettings";

const connection = (patch: Partial<Connection> = {}): Connection => ({ id: "default", name: "CPA", provider: "anthropic", endpoint: "https://api.example.test/cpa", defaultModel: "claude-opus-5-5", enabled: true, isDefault: true, configured: true, version: 3, models: null, modelsVersion: 2, options: {}, ...patch });
const second = connection({ id: "zhipu", name: "智谱", provider: "openai", endpoint: "https://api.example.test/zhipu/v1", defaultModel: "glm-5.3", isDefault: false, version: 1, models: ["glm-5.3", "glm-5.3-air"], modelsVersion: 4, options: { "glm-5.3": { imageInput: true, reasoning: ["low", "high"], version: 1 } } });
let root: Root, container: HTMLDivElement;
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  fixture.api.mockReset(); fixture.listConnectionModels.mockReset();
  fixture.listConnectionModels.mockResolvedValue({ models: ["claude-opus-5-5", "claude-sonnet-5-5", "grok-4.7-build-fast"], hasMore: false });
  fixture.api.mockImplementation(async (route: string, body: Record<string, unknown>) => route === "models/visibility" ? { models: body.models, version: 3 } : route === "connections/save" ? { id: "new-one" } : route === "models/limits" ? { manual: { contextWindow: null, maxOutputTokens: null }, automatic: { contextWindow: 200000, maxOutputTokens: 32000 }, capabilities: { reasoning: true, imageInput: true } } : {});
  HTMLElement.prototype.showPopover ??= function () {}; HTMLElement.prototype.hidePopover ??= function () {};
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  container = document.createElement("div"); document.body.append(container); root = createRoot(container);
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.unstubAllGlobals(); });

const refresh = vi.fn(async () => {});
const mount = (connections: Connection[]) => act(async () => root.render(createElement(ProviderSettings, { state: { connections } as unknown as State, refresh, active: true })));
const button = (label: string) => [...container.querySelectorAll<HTMLButtonElement>("button")].find(item => item.textContent?.trim() === label || item.getAttribute("aria-label") === label)!;
const type = async (input: HTMLInputElement, value: string) => act(async () => { Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value); input.dispatchEvent(new Event("input", { bubbles: true })); });

async function pickOption(name: string) {
  const option = [...container.querySelectorAll<HTMLButtonElement>(".model-menu [role=option]")]
    .find(row => row.querySelector(".model-menu-name")?.textContent === name);
  expect(option).toBeDefined();
  await act(async () => option!.click());
}

describe("Model and long-term memory settings", () => {
  const primary = connection({ models: ["chat", "memory-id", "backup"], names: { "memory-id": "合成记忆模型" } });
  const render = (category: string, connections = [primary]) => act(async () => {
    const state = { connections, sync: { privacyEpoch: 1 }, bots: [] } as unknown as State;
    if (category === "library") return root.render(createElement(LibraryPreferences, { state, openMemories: vi.fn() }));
    root.render(createElement(ModelSettingsPanels, { state, category, sectionId: "settings", refresh }));
  });
  function mockMemory(initial: Record<string, unknown> = {}) {
    let record = { enabled: 0, model: "", fallbackModel: "", version: 1, totalTokens: 123, incomplete: false, ...initial };
    fixture.api.mockImplementation(async (route: string, change: Partial<typeof record>) => {
      if (route === "memory/settings") record = { ...record, ...change, enabled: Number(change.enabled), version: record.version + 1 };
      if (route === "memory/settings" || route === "memory/summary") return record;
      if (route === "memory/library/reminders") return { enabled: false, bots: [], items: [] };
      if (route === "memory/library/collected") return { total: 0, items: [] };
      if (route === "memory/retrieval") return { embedding: { source: "disabled" }, rerank: { source: "disabled" } };
      return { selection: null, available: false, version: 0 };
    });
  }
  beforeEach(() => mockMemory());
  async function selectMemory(label: string, name: string) {
    await act(async () => button(label).click());
    const option = [...container.querySelectorAll<HTMLElement>('.nb-select-list [role="option"]')]
      .find(row => row.textContent === name);
    expect(option).toBeDefined();
    await act(async () => option!.click());
  }
  const memoryWrites = () => fixture.api.mock.calls.filter(([route]) => route === "memory/settings").map(([, body]) => body);
  it("chooses a workspace approval provider, saves replacement rules and restores the defaults", async () => {
    let config = { version: 0, enabled: false, selection: null, script: "", defaultScript: "默认规则", available: true };
    vi.stubGlobal("fetch", async (url: string, options: RequestInit) => {
      if (url !== "/api/cli-agents/auto-approval") return Response.json({});
      if (options.method === "PUT") config = { ...config, ...JSON.parse(String(options.body)), version: config.version + 1 };
      return Response.json(config);
    });
    await render("model", [primary, second]);
    await act(async () => button("自动审批").click());
    const rules = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="审批规则"]')!;
    expect(rules.value).toBe("默认规则");
    expect(button("选择审批模型").classList.contains("ms-row")).toBe(true);
    await act(async () => button("选择审批模型").click());
    expect(button("跟随默认模型").matches('.model-menu-row[role="option"][aria-selected="true"]')).toBe(true);
    expect(button("跟随默认模型").querySelector(".model-menu-check")).not.toBeNull();
    await act(async () => button("切换供应商，当前：CPA").click());
    await pickOption("智谱");
    expect(config.version).toBe(0);
    await pickOption("glm-5.3");
    expect(config.selection).toEqual({ connectionId: second.id, model: "glm-5.3" });
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(rules, "仅允许读取");
      rules.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => button("保存规则").click());
    expect(config.script).toBe("仅允许读取");
    await act(async () => container.querySelector<HTMLInputElement>('[data-approval-settings] [role="switch"]')!.click());
    expect(config.enabled).toBe(true);
    await act(async () => button("恢复默认").click());
    await act(async () => button("保存规则").click());
    expect(config.script).toBe("默认规则");
    expect(button("选择审批模型").querySelector(".ms-row-val")?.textContent).toBe("glm-5.3 · 智谱");
    await act(async () => button("选择审批模型").click());
    expect(button("跟随默认模型").getAttribute("aria-selected")).toBe("false");
    expect(container.querySelector('.model-menu-row[aria-selected="true"] .model-menu-name')?.textContent).toBe("glm-5.3");
    await pickOption("跟随默认模型");
    expect(config.selection).toBeNull();
  });
  it("lists 供应商设置 before 默认模型, omits 翻译模型, and keeps memory in library settings", async () => {
    await render("model");
    const entries = [...container.querySelectorAll<HTMLButtonElement>(".ms-root .ms-row")].map(el => el.querySelector(".ms-row-title")?.textContent);
    expect(entries).toEqual(["供应商设置", "默认模型", "助手派发 NexAgent", "自动审批", "生图模型"]);
    expect(container.textContent).not.toContain("翻译");
    expect(container.querySelector(".model-settings-tabs")).toBeNull();
    expect(fixture.listConnectionModels).not.toHaveBeenCalled();

    expect(container.querySelector("[name=personalMemoryEnabled]")).toBeNull();
    await render("library");
    expect(button("高级").getAttribute("aria-expanded")).toBe("false");
    await act(async () => container.querySelector<HTMLInputElement>("[name=personalMemoryEnabled]")!.click());
    await act(async () => button("高级").click());
    expect(container.querySelectorAll(".model-menu-root")).toHaveLength(2);
    expect(fixture.api).toHaveBeenCalledWith("memory/settings", { enabled: true, version: 1 });
    const choose = async (field: string, name: string) => {
      await act(async () => button(field).click());
      await pickOption(name);
    };
    await choose("选择记忆模型", "合成记忆模型");
    expect(button("选择记忆模型").textContent).toContain("合成记忆模型 · CPA");
    expect(fixture.api).toHaveBeenCalledWith("memory/settings", { enabled: true, model: "memory-id", modelConnectionId: primary.id, version: 2 });
    await choose("选择备用模型", "backup");
    expect(button("选择备用模型").textContent).toContain("backup · CPA");
    expect(fixture.api).toHaveBeenCalledWith("memory/settings", { enabled: true, fallbackModel: "backup", fallbackConnectionId: primary.id, version: 3 });
    await act(async () => button("选择备用模型").click());
    await act(async () => button("不使用备用模型").click());
    expect(fixture.api).toHaveBeenCalledWith("memory/settings", { enabled: true, fallbackModel: "", fallbackConnectionId: null, version: 4 });
  });
  it("uses the existing model as the organizer's fallback without replacing the separate backup", async () => {
    mockMemory({
      enabled: 1, model: "memory-id", modelConnectionId: primary.id, fallbackModel: "backup", fallbackConnectionId: primary.id,
      organizers: [{ id: "first", name: "示例助手 A" }, { id: "custom", name: "示例助手 B" }],
      platformMemory: { available: true, label: "平台 A" },
    });
    await render("library");
    expect(button("记忆处理").textContent).toBe("自定义模型");
    await selectMemory("记忆处理", "外部助手 · 示例助手 B");
    expect(button("选择兜底模型").textContent).toContain("合成记忆模型 · CPA");
    await act(async () => button("高级").click());
    expect(button("选择整理助手")).toBeUndefined();
    expect(button("选择备用模型").textContent).toContain("backup · CPA");
    await act(async () => button("选择兜底模型").click());
    await pickOption("chat");
    await selectMemory("兜底来源", "平台模型");
    expect(button("记忆处理").textContent).toBe("外部助手 · 示例助手 B");
    expect(container.textContent).toContain("平台 A");
    expect(button("选择备用模型")).toBeUndefined();
    await selectMemory("记忆处理", "自定义模型");
    expect(button("兜底来源")).toBeUndefined();
    expect(button("选择记忆模型").textContent).toContain("chat · CPA");
    expect(button("选择备用模型").textContent).toContain("backup · CPA");
    expect(memoryWrites()).toEqual([
      { enabled: true, organizerBotId: "custom", version: 1 },
      { enabled: true, model: "chat", modelConnectionId: primary.id, version: 2 },
      { enabled: true, memoryModelSource: "platform", version: 3 },
      { enabled: true, memoryModelSource: "custom", organizerBotId: null, version: 4 },
    ]);
  });
  it("keeps a saved external assistant selected even when the fallback is a platform model", async () => {
    mockMemory({
      enabled: 1, organizerBotId: "a", organizers: [{ id: "a", name: "示例助手 A" }],
      memoryModelSource: "platform", platformMemory: { available: true, label: "平台 A" },
    });
    await render("library");
    expect(button("记忆处理").textContent).toBe("外部助手 · 示例助手 A");
    expect(button("兜底来源").textContent).toBe("平台模型");
    expect(memoryWrites()).toEqual([]);
    await selectMemory("记忆处理", "平台模型");
    expect(button("兜底来源")).toBeUndefined();
    expect(memoryWrites()).toEqual([{ enabled: true, organizerBotId: null, memoryModelSource: "platform", version: 1 }]);
  });
  it("lets users leave an unavailable assistant without automatically picking a replacement", async () => {
    mockMemory({ enabled: 1, organizerBotId: "removed", organizers: [], memoryModelSource: "platform" });
    await render("library");
    expect(button("记忆处理").textContent).toContain("外部助手不可用");
    expect(container.textContent).toContain("平台模型暂不可用");
    expect(memoryWrites()).toEqual([]);
    await selectMemory("记忆处理", "自定义模型");
    expect(button("选择记忆模型")).toBeDefined();
    expect(button("记忆处理")).toBeUndefined();
    expect(memoryWrites()).toEqual([{ enabled: true, organizerBotId: null, memoryModelSource: "custom", version: 1 }]);
  });
  it("asks before stopping automatic collection without changing reminder settings", async () => {
    await render("library");
    const toggle = container.querySelector<HTMLInputElement>("[name=personalMemoryEnabled]")!;
    await act(async () => toggle.click());
    await act(async () => toggle.click());
    expect(container.querySelector("dialog[open] h2")?.textContent).toBe("关闭自动收集？");
    expect(toggle.checked).toBe(true);
    await act(async () => button("取消").click());
    expect(toggle.checked).toBe(true);
    await act(async () => toggle.click());
    await act(async () => button("关闭").click());
    expect(fixture.api).toHaveBeenCalledWith("memory/settings", { enabled: false, version: 2 });
    expect(toggle.checked).toBe(false);
    expect(container.querySelector(".library-recent")).toBeNull();
  });
  it("saves independent provider IDs even for identical model names, and clears the primary binding", async () => {
    await render("library", [primary, { ...second, models: ["backup"] }]);
    await act(async () => button("高级").click());
    await act(async () => container.querySelector<HTMLInputElement>("[name=personalMemoryEnabled]")!.click());
    await act(async () => button("选择记忆模型").click());
    await act(async () => button("切换供应商，当前：CPA").click());
    await pickOption("智谱");
    await pickOption("backup");
    expect(button("选择记忆模型").textContent).toContain("backup · 智谱");
    expect(fixture.api).toHaveBeenCalledWith("memory/settings", { enabled: true, model: "backup", modelConnectionId: second.id, version: 2 });
    await act(async () => button("选择备用模型").click());
    await pickOption("backup");
    expect(button("选择备用模型").textContent).toContain("backup · CPA");
    await act(async () => button("选择记忆模型").click());
    await act(async () => button("恢复默认记忆模型").click());
    expect(fixture.api).toHaveBeenCalledWith("memory/settings", { enabled: true, model: "", modelConnectionId: null, version: 4 });
    expect(button("选择备用模型").textContent).toContain("backup · CPA");
  });

  it("chooses the default provider and model together when that provider has no default yet", async () => {
    await render("model", [primary, { ...second, defaultModel: "" }]);
    await act(async () => button("选择默认供应商与模型").click());
    await act(async () => button("切换供应商，当前：CPA").click());
    await pickOption("智谱");
    await pickOption("glm-5.3");
    expect(fixture.api).toHaveBeenCalledWith("connections/default", { id: second.id, model: "glm-5.3", version: second.version });
  });

  it("prompts to add a provider on an empty workspace and retains a provider draft when returning to root", async () => {
    await render("model", []);
    const providersEntry = container.querySelector<HTMLButtonElement>('[data-model-entry="providers"]')!;
    expect(providersEntry.textContent).toContain("去添加");
    expect(button("选择默认供应商与模型").disabled).toBe(true);
    await act(async () => providersEntry.click());
    const name = container.querySelector<HTMLInputElement>(".provider-form input")!;
    await type(name, "未保存");
    await act(async () => button("返回模型").click());
    expect(container.querySelector(".ms-root")).not.toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>('[data-model-entry="providers"]')!.click());
    expect(container.querySelector<HTMLInputElement>(".provider-form input")!.value).toBe("未保存");
  });
});

describe("设置 → 模型: providers", () => {
  it("remasks a draft when leaving providers and drops it before switching endpoints", async () => {
    const providers = [connection()];
    await mount(providers);
    await act(async () => container.querySelector<HTMLButtonElement>(".provider-form .cred-edit")!.click());
    const key = container.querySelector<HTMLInputElement>(".provider-form .preferences-secret-input input")!;
    await type(key, "synthetic-draft");
    await act(async () => button("显示 API Key").click());
    expect(key.type).toBe("text");
    await act(async () => root.render(createElement(ProviderSettings, { state: { connections: providers } as unknown as State, refresh, active: false })));
    await mount(providers);
    expect(key.type).toBe("password");
    expect(key.value).toBe("synthetic-draft");
    await type(container.querySelector<HTMLInputElement>(".provider-form input[type=url]")!, "https://other.example.test/v1");
    expect(key.value).toBe("");
    expect(key.required).toBe(true);
  });

  it("lists providers, shows the chosen one and adds a new one", async () => {
    await mount([connection(), second]);
    expect([...container.querySelectorAll(".provider-list button")].map(item => item.textContent)).toEqual(["CPA默认", "智谱", "添加供应商"]);
    expect(container.querySelector(".provider-heading h3")?.textContent).toBe("CPA");
    await act(async () => button("智谱").click());
    expect(container.querySelector(".provider-heading h3")?.textContent).toBe("智谱");
    await act(async () => button("添加供应商").click());
    const [name, endpoint] = [...container.querySelectorAll<HTMLInputElement>(".provider-form input:not([type=password])")];
    await type(name, "新供应商"); await type(endpoint, "https://api.example.test/new/v1");
    await type(container.querySelector<HTMLInputElement>(".provider-form input[type=password]")!, "synthetic-key");
    await act(async () => button("Anthropic").click());
    expect(button("Anthropic").getAttribute("aria-pressed")).toBe("true");
    await act(async () => button("OpenAI 兼容").click());
    await act(async () => container.querySelector<HTMLFormElement>(".provider-form")!.requestSubmit());
    expect(fixture.api).toHaveBeenCalledWith("connections/save", { name: "新供应商", provider: "openai", endpoint: "https://api.example.test/new/v1", apiKey: "synthetic-key" });
  });

  it("exposes a provider's default above its credentials without requiring the star or overflow menu", async () => {
    await mount([connection(), { ...second, defaultModel: "" }]);
    await act(async () => button("智谱").click());
    expect(button("设为默认供应商").disabled).toBe(true);
    await act(async () => button("选择此供应商的默认模型").click());
    await pickOption("glm-5.3-air");
    expect(fixture.api).toHaveBeenCalledWith("connections/save", expect.objectContaining({ id: second.id, defaultModel: "glm-5.3-air" }));
    await mount([connection(), second]);
    await act(async () => button("设为默认供应商").click());
    expect(fixture.api).toHaveBeenCalledWith("connections/default", { id: second.id, version: second.version });
  });

  it("enables models per provider with 全选 / 全不选 and sets the default model", async () => {
    await mount([connection(), second]);
    expect(fixture.listConnectionModels).toHaveBeenCalledWith("default");
    expect(container.querySelector(".provider-models-bar")?.textContent).toContain("3 个模型 · 已启用 3");
    await act(async () => button("全不选").click());
    expect(fixture.api).toHaveBeenLastCalledWith("models/visibility", { connectionId: "default", models: [], version: 2 });
    await act(async () => button("全选").click());
    expect(fixture.api).toHaveBeenLastCalledWith("models/visibility", expect.objectContaining({ connectionId: "default", models: null }));
    await act(async () => button("设为默认模型：grok-4.7-build-fast").click());
    expect(fixture.api).toHaveBeenLastCalledWith("connections/save", expect.objectContaining({ id: "default", version: 3, defaultModel: "grok-4.7-build-fast" }));
  });

  it("edits a model's image input and limits", async () => {
    await mount([connection()]);
    await act(async () => button("编辑 claude-sonnet-5-5").click());
    const checks = () => Object.fromEntries([...container.querySelectorAll<HTMLLabelElement>(".provider-model-checks label")].map(label => [label.textContent, label.querySelector("input")!.checked]));
    expect(checks()).toEqual({ "支持图片输入": true });
    await type(container.querySelector<HTMLInputElement>(".provider-model-limits input")!, "500000");
    await act(async () => container.querySelector<HTMLFormElement>(".provider-model-editor")!.requestSubmit());
    expect(fixture.api).toHaveBeenCalledWith("connections/model", { connectionId: "default", model: "claude-sonnet-5-5", version: 0, imageInput: true, contextWindow: "500000", maxOutputTokens: null });
  });

  it("keeps the default provider enabled and undeletable", async () => {
    await mount([connection(), second]);
    expect(container.querySelector<HTMLInputElement>('input[aria-label="启用供应商"]')!.disabled).toBe(true);
    await act(async () => button("更多操作").click());
    expect(button("删除供应商").disabled).toBe(true);
  });

  it("confirms deletion of a non-default provider with an in-app dialog instead of window.confirm", async () => {
    const nativeConfirm = vi.fn(() => true);
    vi.stubGlobal("confirm", nativeConfirm);
    await mount([connection(), second]);
    await act(async () => button("智谱").click());
    await act(async () => button("更多操作").click());
    await act(async () => button("删除供应商").click());
    expect(nativeConfirm).not.toHaveBeenCalled();
    const dialog = container.querySelector<HTMLDialogElement>("dialog");
    expect(dialog).not.toBeNull();
    expect(dialog?.textContent).toContain("删除供应商「智谱」？");
    const confirmBtn = [...dialog!.querySelectorAll<HTMLButtonElement>("button")].find(item => item.textContent?.trim() === "删除供应商")!;
    await act(async () => confirmBtn.click());
    expect(fixture.api).toHaveBeenCalledWith("connections/remove", { id: "zhipu", version: 1 });
  });
});

describe("Provider-reported model names", () => {
  const proxy = connection({ names: { "claude-fable-5-dd-6.4-korg": "Grok 4.6" } });
  it("shows the name with the id under it in settings, and searches both", async () => {
    fixture.listConnectionModels.mockResolvedValue({ models: ["claude-fable-5-dd-6.4-korg", "claude-opus-5-5"], hasMore: false, names: { "claude-opus-5-5": "Claude Opus 5.5" } });
    await mount([proxy]);
    const labels = () => [...container.querySelectorAll(".provider-model-label")].map(label => [label.querySelector(".provider-model-name")!.textContent, label.querySelector(".provider-model-id")?.textContent ?? null]);
    expect(labels()).toEqual([["Grok 4.6", "claude-fable-5-dd-6.4-korg"], ["Claude Opus 5.5", "claude-opus-5-5"]]);
  });
  it("shows the name in the chat menu and still saves the id", async () => {
    const onChange = vi.fn();
    await act(async () => root.render(createElement(ModelMenu, { connections: [{ ...proxy, models: ["claude-fable-5-dd-6.4-korg"] }], choice: { connectionId: "default", model: "", reasoning: null }, onChange, label: "驱动模型" })));
    await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="驱动模型"]')!.click());
    const row = [...document.querySelectorAll<HTMLButtonElement>(".model-menu-list .model-menu-row")].find(item => item.title === "claude-fable-5-dd-6.4-korg")!;
    expect(row.textContent).toBe("Grok 4.6");
    await act(async () => row.click());
    expect(onChange).toHaveBeenCalledWith({ connectionId: "default", model: "claude-fable-5-dd-6.4-korg", reasoning: null });
  });
});

describe("生图模型", () => {
  it("uses an OpenAI-compatible provider that is not the default one", async () => {
    const openai = connection({ id: "cpa", name: "cpa", provider: "openai", isDefault: false, imageModels: { models: [], version: 0 } });
    fixture.listConnectionModels.mockResolvedValue({ models: ["gpt-image-2", "glm-5.3"], hasMore: false });
    fixture.api.mockImplementation(async (_route: string, body: { models: string[] }) => ({ models: body.models, version: 1 }));
    await act(async () => root.render(createElement(ImageModelSettings, { state: { connections: [connection(), openai] } as unknown as State, refresh, active: true })));
    expect(container.querySelector(".preferences-status")?.textContent).toBe("已选 0 个");
    expect(fixture.listConnectionModels).toHaveBeenCalledWith("cpa");
    await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="选择生图模型"]')!.click());
    await act(async () => [...document.querySelectorAll<HTMLElement>(".model-option")].find(option => option.textContent === "gpt-image-2")!.click());
    expect(fixture.api).toHaveBeenCalledWith("models/images", { connectionId: "cpa", models: ["gpt-image-2"], version: 0 });
  });
  it("asks for an OpenAI-compatible provider when there is none", async () => {
    await act(async () => root.render(createElement(ImageModelSettings, { state: { connections: [connection()] } as unknown as State, refresh, active: true })));
    expect(container.querySelector(".preferences-status")?.textContent).toBe("需要 OpenAI 兼容的供应商");
  });
});

describe("Chat model menu", () => {
  const open = async (choice: ModelChoice, onChange = vi.fn()) => {
    await act(async () => root.render(createElement(ModelMenu, { connections: [connection(), second], choice, onChange, label: "驱动模型" })));
    await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="驱动模型"]')!.click());
    return onChange;
  };
  const rows = () => [...document.querySelectorAll(".model-menu-list .model-menu-row")].map(row => row.textContent);

  it("lists the provider's models, switches provider and picks a model", async () => {
    const onChange = await open({ connectionId: "default", model: "", reasoning: null });
    expect(document.querySelector(".model-menu-provider")?.textContent).toBe("CPAAnthropic");
    expect(rows()).toEqual(["claude-opus-5-5", "claude-sonnet-5-5", "grok-4.7-build-fast"]);
    expect(document.querySelector(".model-menu-stops [aria-pressed=true]")?.textContent).toBe("高");
    await act(async () => document.querySelector<HTMLButtonElement>(".model-menu-provider")!.click());
    await act(async () => [...document.querySelectorAll<HTMLButtonElement>(".model-menu-row")].find(row => row.textContent?.startsWith("智谱"))!.click());
    expect(rows()).toEqual(["glm-5.3视觉", "glm-5.3-air"]);
    await act(async () => [...document.querySelectorAll<HTMLButtonElement>(".model-menu-row")].find(row => row.textContent === "glm-5.3-air")!.click());
    expect(onChange).toHaveBeenCalledWith({ connectionId: "zhipu", model: "glm-5.3-air", reasoning: null });
  });

  it("shows the five levels for a model with legacy capability settings", async () => {
    const onChange = await open({ connectionId: "zhipu", model: "glm-5.3", reasoning: "max" });
    expect(document.querySelector<HTMLInputElement>('input[type="range"]')?.step).toBe("any");
    const levels = [...document.querySelectorAll<HTMLButtonElement>(".model-menu-stops button")];
    expect(levels.map(stop => stop.textContent)).toEqual(["低", "中", "高", "很高", "最高"]);
    expect(levels.find(stop => stop.getAttribute("aria-pressed") === "true")?.textContent).toBe("最高");
    await act(async () => { levels[0].click(); });
    expect(onChange).toHaveBeenCalledWith({ connectionId: "zhipu", model: "glm-5.3", reasoning: "low" });
  });
});
