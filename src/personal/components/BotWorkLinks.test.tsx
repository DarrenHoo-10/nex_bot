// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { openSelect } from "../ui/select-test-utils";
import { isAbsoluteCwd } from "../../../shared/cli-agents";
import type { BotLinkedSession, BotLinks } from "./BotWorkLinks";

const { apiMock } = vi.hoisted(() => ({ apiMock: vi.fn() }));
vi.mock("../api", () => ({ api: apiMock }));

import { BotWorkLinks, MainAgentField, sessionBadge } from "./BotWorkLinks";

function session(key: string, patch: Partial<BotLinkedSession> = {}): BotLinkedSession {
  return { key, deviceId: "mac", engine: "claude", title: key, cwd: "/Users/me/app", state: "idle", online: true, lastActivityAt: 1, origin: "linked", dispatch: null, ...patch };
}

function links(): BotLinks {
  return {
    projects: [
      { id: "p1", deviceId: "mac", cwd: "/Users/me/app", label: "主站" },
      { id: "p2", deviceId: "win", cwd: "D:\\work\\tools\\", label: "" },
    ],
    sessions: [
      session("s-run", { title: "修登录", dispatch: { id: "d1", title: "登录", status: "running", reworkCount: 0 } }),
      session("s-rework", { title: "补测试", dispatch: { id: "d2", title: "测试", status: "running", reworkCount: 1 } }),
      session("s-review", { title: "改文案", dispatch: { id: "d3", title: "文案", status: "reviewing", reworkCount: 0 } }),
      session("s-ask", { title: "迁移", dispatch: { id: "d4", title: "迁移", status: "needs_user", reworkCount: 2, question: "要不要删旧表？" } }),
      session("s-done", { title: "已验收", state: "waiting", dispatch: { id: "d5", title: "x", status: "accepted", reworkCount: 0 } }),
      session("s-off", { title: "离线会话", state: "running", online: false }),
      session("s-project", { title: "目录会话", origin: "project", engine: "codex", cwd: "/Users/me/app/web" }),
    ],
    candidates: [
      { key: "c1", deviceId: "mac", engine: "claude", title: "无主会话", cwd: "/Users/me/other", state: "idle", online: true, lastActivityAt: 1 },
      { key: "c2", deviceId: "win", engine: "codex", title: "", cwd: "D:\\repo\\api", state: "idle", online: true, lastActivityAt: 1 },
    ],
    devices: [{ id: "mac", name: "MacBook", online: true }],
  };
}

let root: Root, container: HTMLDivElement, current: BotLinks;
const onChanged = vi.fn(async () => undefined);
const onOpenSession = vi.fn();

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  current = links();
  apiMock.mockReset().mockImplementation(async (route: string) => route.startsWith("bots/links?") ? current : {});
  onChanged.mockClear();
  onOpenSession.mockClear();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function render(props: Partial<Parameters<typeof BotWorkLinks>[0]> = {}) {
  await act(async () => { root.render(createElement(BotWorkLinks, { botId: "bot-1", onChanged, onOpenSession, ...props })); });
}
const rows = (block: "projects" | "sessions") => [...container.querySelectorAll(`.bot-link-block.is-${block} .bot-link-row`)];
const button = (label: string) => [...container.querySelectorAll("button")].find((item) => item.textContent === label || item.getAttribute("aria-label") === label);
async function click(target: Element | undefined) {
  expect(target).toBeTruthy();
  await act(async () => { (target as HTMLElement).click(); });
}
async function type(input: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}
async function submit() {
  await act(async () => { container.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
}

describe("sessionBadge", () => {
  it("shows the open dispatch first, then the session state", () => {
    const base = session("k");
    expect(sessionBadge({ ...base, dispatch: { id: "d", title: "t", status: "running", reworkCount: 0 } })).toEqual({ label: "派活中", tone: "running" });
    expect(sessionBadge({ ...base, dispatch: { id: "d", title: "t", status: "running", reworkCount: 2 } }).label).toBe("返工 2/2");
    expect(sessionBadge({ ...base, dispatch: { id: "d", title: "t", status: "reviewing", reworkCount: 0 } }).label).toBe("待验收");
    expect(sessionBadge({ ...base, dispatch: { id: "d", title: "t", status: "needs_user", reworkCount: 0 } })).toEqual({ label: "待你决定", tone: "attention" });
    expect(sessionBadge({ ...base, state: "running", dispatch: { id: "d", title: "t", status: "cancelled", reworkCount: 0 } })).toEqual({ label: "运行中", tone: "running" });
    expect(sessionBadge({ ...base, state: "waiting", dispatch: { id: "d", title: "t", status: "accepted", reworkCount: 1 } }).label).toBe("等你处理");
    expect(sessionBadge({ ...base, state: "idle" }).label).toBe("空闲");
    expect(sessionBadge({ ...base, state: "stopped" }).label).toBe("已停止");
    expect(sessionBadge({ ...base, state: "running", online: false })).toEqual({ label: "电脑离线", tone: "muted" });
  });
});

it("accepts POSIX, Windows drive and UNC paths with isAbsoluteCwd", () => {
  expect(isAbsoluteCwd("/srv/app")).toBe(true);
  expect(isAbsoluteCwd("D:\\work")).toBe(true);
  expect(isAbsoluteCwd("c:/work")).toBe(true);
  expect(isAbsoluteCwd("\\\\host\\share\\app")).toBe(true);
  expect(isAbsoluteCwd("work/app")).toBe(false);
  expect(isAbsoluteCwd("~/app")).toBe(false);
  expect(isAbsoluteCwd("D:work")).toBe(false);
  expect(isAbsoluteCwd("//host")).toBe(false);
});

describe("BotWorkLinks", () => {
  it("lists projects and sessions with their device, folder and status", async () => {
    await render();
    expect(apiMock).toHaveBeenCalledWith("bots/links?botId=bot-1");
    const projects = rows("projects");
    expect(projects.map((row) => row.querySelector(".bot-link-title")?.textContent)).toEqual(["主站", "tools"]);
    expect(projects[0].querySelector(".bot-link-sub")?.textContent).toBe("MacBook · /Users/me/app");
    expect(projects[0].querySelector(".bot-link-sub")?.getAttribute("title")).toBe("/Users/me/app");
    // no device list entry: the device id stands in
    expect(projects[1].querySelector(".bot-link-sub")?.textContent).toBe("win · D:\\work\\tools\\");
    expect(projects[0].querySelector('button[aria-label="移除项目 主站"]')).not.toBeNull();

    const sessions = rows("sessions");
    const stage = (title: string) => sessions.find((row) => row.querySelector(".bot-link-title")?.textContent === title)?.querySelector(".bot-link-stage")?.textContent;
    expect(stage("修登录")).toBe("派活中");
    expect(stage("补测试")).toBe("返工 1/2");
    expect(stage("改文案")).toBe("待验收");
    expect(stage("迁移")).toBe("待你决定");
    expect(stage("已验收")).toBe("等你处理");
    expect(stage("离线会话")).toBe("电脑离线");
    expect(stage("目录会话")).toBe("空闲");
    expect(container.querySelectorAll(".bot-link-question")).toHaveLength(1);
    expect(container.querySelector(".bot-link-question")?.textContent).toBe("要不要删旧表？");
    expect(sessions.find((row) => row.textContent?.includes("目录会话"))?.querySelector(".bot-link-sub")?.textContent).toBe("Codex · /Users/me/app/web");
  });

  it("offers unlinking only for sessions not owned through a project, and confirms when an open dispatch exists (#16)", async () => {
    await render();
    expect(button("解除关联 修登录")).toBeTruthy();
    expect(button("解除关联 目录会话")).toBeUndefined();
    // Session with an open dispatch requires confirmation before unlinking.
    await click(button("解除关联 修登录"));
    const dialog = container.querySelector("dialog");
    expect(dialog?.textContent).toContain("当前派活会被取消，确认取消关联？");
    expect(apiMock).not.toHaveBeenCalledWith("bots/sessions/unlink", expect.anything());
    await click([...dialog!.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "确认"));
    expect(apiMock).toHaveBeenCalledWith("bots/sessions/unlink", { key: "s-run" });
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(apiMock.mock.calls.filter(([route]) => String(route).startsWith("bots/links?"))).toHaveLength(2);
    // Session without an open dispatch (accepted) unlinks directly without confirmation.
    await click(button("解除关联 已验收"));
    expect(container.querySelector("dialog")).toBeNull();
    expect(apiMock).toHaveBeenCalledWith("bots/sessions/unlink", { key: "s-done" });
  });

  it("opens a session row, and leaves rows inert without the Agent area", async () => {
    await render();
    await click(rows("sessions")[0].querySelector(".bot-link-open")!);
    expect(onOpenSession).toHaveBeenCalledWith("s-run");
    await render({ onOpenSession: undefined });
    expect(container.querySelector(".bot-link-open")).toBeNull();
    expect(rows("sessions")).toHaveLength(7);
  });

  it("marks gone sessions as unavailable and allows only unlinking", async () => {
    current.sessions = [
      session("mac:codex:lost", { gone: true, title: "", online: false }),
      session("mac:claude:old", { gone: true, title: "旧标题" }),
    ];
    await render();
    const sessions = rows("sessions");
    expect(sessions.map((row) => row.querySelector(".bot-link-title")?.textContent)).toEqual(["Codex", "旧标题"]);
    for (const row of sessions) {
      expect(row.querySelector(".bot-link-stage.is-muted")?.textContent).toBe("已失效");
      expect(row.querySelector("button.bot-link-body")).toBeNull();
      await click(row.querySelector(".bot-link-body")!);
    }
    expect(onOpenSession).not.toHaveBeenCalled();
    await click(button("解除关联 Codex"));
    expect(apiMock).toHaveBeenCalledWith("bots/sessions/unlink", { key: "mac:codex:lost" });
  });

  it("confirms before unlinking a gone session that still carries an open dispatch", async () => {
    current.sessions = [
      session("mac:claude:grace", {
        gone: true,
        title: "离线派活",
        online: false,
        dispatch: { id: "d-grace", title: "宽限期派活", status: "running", reworkCount: 0 },
      }),
      session("mac:claude:finished", {
        gone: true,
        title: "已结束派活",
        online: false,
        dispatch: { id: "d-done", title: "已验收", status: "accepted", reworkCount: 0 },
      }),
    ];
    await render();
    await click(button("解除关联 离线派活"));
    const dialog = container.querySelector("dialog");
    expect(dialog?.textContent).toContain("当前派活会被取消，确认取消关联？");
    expect(apiMock).not.toHaveBeenCalledWith("bots/sessions/unlink", expect.anything());
    await click([...dialog!.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "确认"));
    expect(apiMock).toHaveBeenCalledWith("bots/sessions/unlink", { key: "mac:claude:grace" });

    // A gone session whose dispatch already ended still unlinks directly without confirmation.
    await click(button("解除关联 已结束派活"));
    expect(container.querySelector("dialog")).toBeNull();
    expect(apiMock).toHaveBeenCalledWith("bots/sessions/unlink", { key: "mac:claude:finished" });
  });

  it("requires an absolute folder before adding a project", async () => {
    await render();
    await click(button("添加"));
    const list = await openSelect(container);
    expect([...list.querySelectorAll<HTMLElement>('[role="option"]')].map(option => option.dataset.value)).toEqual(["mac"]);
    await click(button("设备"));
    expect([...container.querySelectorAll("datalist option")].map((option) => option.getAttribute("value"))).toEqual(["/Users/me/app", "/Users/me/app/web", "/Users/me/other"]);
    const folder = container.querySelector<HTMLInputElement>('input[aria-label="目录"]')!;
    await type(folder, "work/app");
    await submit();
    expect(container.querySelector(".bot-link-form [role=alert]")?.textContent).toBe("请填写绝对路径");
    expect(apiMock.mock.calls.some(([route]) => route === "bots/projects/add")).toBe(false);

    await type(folder, "  /Users/me/new  ");
    await type(container.querySelector<HTMLInputElement>('input[aria-label="名称"]')!, "新项目");
    current = { ...current, projects: [...current.projects, { id: "p3", deviceId: "mac", cwd: "/Users/me/new", label: "新项目" }] };
    await submit();
    expect(apiMock).toHaveBeenCalledWith("bots/projects/add", { botId: "bot-1", deviceId: "mac", cwd: "/Users/me/new", label: "新项目" });
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(container.querySelector(".bot-link-form")).toBeNull();
    expect(rows("projects").map((row) => row.querySelector(".bot-link-title")?.textContent)).toContain("新项目");
  });

  it("rejects dot segments before submitting and accepts a UNC folder with dots in its name", async () => {
    await render();
    await click(button("添加"));
    const folder = container.querySelector<HTMLInputElement>('input[aria-label="目录"]')!;
    for (const cwd of ["/srv/./app", "/srv/app/..", "D:\\work\\.\\app", "D:\\work\\..\\app"]) {
      await type(folder, cwd);
      await submit();
      expect(container.querySelector(".bot-link-form [role=alert]")?.textContent).toBe("目录不能包含 . 或 .. 段");
    }
    expect(apiMock.mock.calls.some(([route]) => route === "bots/projects/add")).toBe(false);
    const cwd = "\\\\host\\share\\.config\\app.v2";
    await type(folder, cwd);
    await submit();
    expect(apiMock).toHaveBeenCalledWith("bots/projects/add", { botId: "bot-1", deviceId: "mac", cwd });
  });

  it.each(["empty", "removed"])("submits with the first available device after a poll (%s)", async (initial) => {
    vi.useFakeTimers();
    current = { projects: [], sessions: [], candidates: [], devices: initial === "empty" ? [] : current.devices };
    await render();
    await click(button("添加"));
    const select = container.querySelector<HTMLButtonElement>('[role="combobox"][aria-label="设备"]')!;
    const add = container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
    expect(add.disabled).toBe(initial === "empty");
    await type(container.querySelector<HTMLInputElement>('input[aria-label="目录"]')!, "/srv/app");
    current = { ...current, devices: [{ id: "linux", name: "Linux", online: true }] };
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(select.textContent).toBe("Linux");
    expect(add.disabled).toBe(false);
    await submit();
    expect(apiMock).toHaveBeenCalledWith("bots/projects/add", { botId: "bot-1", deviceId: "linux", cwd: "/srv/app" });
  });

  it("derives devices from sessions when the reply has none, and shows write errors in place", async () => {
    current = { ...links(), devices: undefined };
    await render();
    await click(button("添加"));
    const list = await openSelect(container);
    expect([...list.querySelectorAll<HTMLElement>('[role="option"]')].map(option => option.dataset.value)).toEqual(["mac", "win"]);
    await click(button("设备"));
    apiMock.mockImplementation(async (route: string) => {
      if (route === "bots/projects/add") throw new Error("该目录已归属其他 Agent");
      return route.startsWith("bots/links?") ? current : {};
    });
    await type(container.querySelector<HTMLInputElement>('input[aria-label="目录"]')!, "/Users/me/app");
    await submit();
    expect(container.querySelector(".bot-link-block.is-projects > .bot-link-error")?.textContent).toBe("该目录已归属其他 Agent");
    expect(container.querySelector(".bot-link-form")).not.toBeNull();
    expect(onChanged).not.toHaveBeenCalled();
  });

  it("links an unowned session from the candidate list", async () => {
    await render();
    await click(button("关联"));
    const options = [...container.querySelectorAll(".bot-link-candidate")];
    expect(options.map((option) => option.textContent)).toEqual(["无主会话 · /Users/me/other", "api · D:\\repo\\api"]);
    current = { ...current, candidates: [] };
    await click(options[0]);
    expect(apiMock).toHaveBeenCalledWith("bots/sessions/link", { botId: "bot-1", key: "c1" });
    expect(onChanged).toHaveBeenCalledTimes(1);
    expect(container.querySelector(".bot-link-candidate")).toBeNull();

    await click(button("关联"));
    expect(container.querySelector(".bot-link-block.is-sessions")?.textContent).toContain("没有可关联的会话");
  });

  it("shows empty states and drops a reply that arrives after switching Agents", async () => {
    let finish: (value: BotLinks) => void = () => {};
    apiMock.mockImplementationOnce(() => new Promise<BotLinks>((resolve) => { finish = resolve; }));
    await render({ botId: "slow" });
    current = { projects: [], sessions: [], candidates: [] };
    await render({ botId: "bot-2" });
    expect(container.querySelector(".bot-link-block.is-projects")?.textContent).toBe("还没有项目");
    expect(container.querySelector(".bot-link-block.is-sessions")?.textContent).toBe("还没有 Agent 会话");
    await act(async () => { finish(links()); });
    expect(rows("projects")).toHaveLength(0);
  });

  it.each(["unmount", "switch"])("does not refresh after a pending write outlives its Agent (%s)", async (action) => {
    await render();
    let finish!: () => void;
    apiMock.mockImplementationOnce(() => new Promise<void>((resolve) => { finish = resolve; }));
    await click(button("解除关联 已验收"));
    expect(apiMock).toHaveBeenCalledWith("bots/sessions/unlink", { key: "s-done" });
    if (action === "unmount") await act(async () => { root.render(null); });
    else await render({ botId: "bot-2" });
    apiMock.mockClear();
    await act(async () => { finish(); });
    expect(apiMock).not.toHaveBeenCalled();
    expect(onChanged).not.toHaveBeenCalled();
  });

  it("hides both blocks and stops polling after a 404 until the Agent changes", async () => {
    vi.useFakeTimers();
    apiMock.mockRejectedValueOnce(Object.assign(new Error("Not found"), { status: 404 }));
    await render();
    expect(container.textContent).toBe("");
    await act(async () => { await vi.advanceTimersByTimeAsync(20_000); });
    expect(apiMock).toHaveBeenCalledTimes(1);
    await render({ botId: "bot-2" });
    expect(rows("projects")).toHaveLength(2);
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(apiMock.mock.calls.map(([route]) => route)).toEqual(["bots/links?botId=bot-1", "bots/links?botId=bot-2", "bots/links?botId=bot-2"]);
  });
});

describe("MainAgentField", () => {
  it("marks the main Agent and promotes another one", async () => {
    await act(async () => { root.render(createElement(MainAgentField, { botId: "bot-1", isMain: true, onChanged })); });
    expect(container.querySelector(".bot-link-muted")?.textContent).toBe("当前为主 Bot");
    expect(button("设为主 Bot")).toBeUndefined();

    await act(async () => { root.render(createElement(MainAgentField, { botId: "bot-2", isMain: false, onChanged })); });
    await click(button("设为主 Bot"));
    expect(apiMock).toHaveBeenCalledWith("bots/main", { botId: "bot-2" });
    expect(onChanged).toHaveBeenCalledTimes(1);

    apiMock.mockRejectedValueOnce(new Error("Agent 已归档"));
    await click(button("设为主 Bot"));
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("Agent 已归档");
  });
});
