// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ClientUpdateState } from "./api";

const f = vi.hoisted(() => ({ desktop: undefined as undefined | {
  updateState: ReturnType<typeof vi.fn>; checkUpdate: ReturnType<typeof vi.fn>; installUpdate: ReturnType<typeof vi.fn>;
  onUpdateState: (callback: (state: ClientUpdateState) => void) => () => void;
  coreOrigin?: ReturnType<typeof vi.fn>;
} }));
vi.mock("./api", () => ({ get desktop() { return f.desktop; } }));
import { AboutSettings } from "./AboutSettings";
let root: Root, host: HTMLDivElement, emit: (state: ClientUpdateState) => void;
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  f.desktop = {
    updateState: vi.fn().mockResolvedValue({ status: "idle", current: "0.9.14" }),
    checkUpdate: vi.fn().mockResolvedValue({ status: "current", current: "0.9.14" }),
    installUpdate: vi.fn().mockResolvedValue(undefined),
    onUpdateState: callback => { emit = callback; return () => {}; },
  };
  host = document.createElement("div"); document.body.append(host); root = createRoot(host);
});
afterEach(async () => { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); });
const render = () => act(async () => root.render(createElement(AboutSettings)));
const click = () => act(async () => host.querySelector("button")!.click());

it("shows the installed version and reports current only after a successful check", async () => {
  await render();
  expect(host.textContent).toContain("0.9.14");
  expect(host.textContent).not.toContain("已是最新版");
  await click();
  expect(f.desktop!.checkUpdate).toHaveBeenCalledTimes(1);
  expect(host.textContent).toContain("已是最新版");
});
it("disables duplicate checks, follows download progress and requires a separate install click", async () => {
  let resolve!: (state: ClientUpdateState) => void;
  f.desktop!.checkUpdate.mockImplementation(() => new Promise(r => { resolve = r; }));
  await render(); await click();
  expect(host.querySelector("button")!.disabled).toBe(true);
  await act(async () => emit({ status: "downloading", current: "0.9.14", version: "0.9.15", progress: .5 }));
  expect(host.textContent).toContain("50%");
  await act(async () => resolve({ status: "ready", current: "0.9.14", version: "0.9.15" }));
  expect(host.textContent).toContain("新版本 0.9.15 已就绪");
  expect(f.desktop!.installUpdate).not.toHaveBeenCalled();
  await click(); expect(f.desktop!.installUpdate).toHaveBeenCalledTimes(1);
});
it("shows an error and allows retry instead of claiming up to date", async () => {
  f.desktop!.checkUpdate.mockRejectedValueOnce(new Error("离线"));
  await render(); await click();
  expect(host.textContent).toContain("离线");
  expect(host.textContent).not.toContain("已是最新版");
  expect(host.querySelector("button")!.disabled).toBe(false);
  await click(); expect(host.textContent).toContain("已是最新版");
  expect(host.textContent).not.toContain("离线");
});
it("does not overwrite a newer event with a stale initial state", async () => {
  let resolve!: (state: ClientUpdateState) => void;
  f.desktop!.updateState.mockImplementation(() => new Promise(r => { resolve = r; }));
  await render();
  await act(async () => emit({ status: "ready", current: "0.9.14", version: "0.9.15" }));
  await act(async () => resolve({ status: "idle", current: "0.9.14" }));
  expect(host.textContent).toContain("立即更新");
});
it("shows the loaded web version and checks the deployed build even within the same release version", async () => {
  f.desktop = undefined;
  const metadata = (revision: string) => `<meta name="nexbot-web-version" content="0.9.46"><meta name="nexbot-web-revision" content="${revision}">`;
  document.head.insertAdjacentHTML("beforeend", metadata("0123456789abcdef"));
  const fetch = vi.fn()
    .mockResolvedValueOnce(new Response("<!doctype html>"))
    .mockResolvedValueOnce(new Response(metadata("0123456789abcdef")))
    .mockResolvedValueOnce(new Response(metadata("fedcba9876543210")));
  vi.stubGlobal("fetch", fetch);
  try {
    await render();
    expect(host.textContent).toContain("当前版本0.9.46");
    expect(host.textContent).not.toContain("使用方式");
    expect(host.querySelector("button")?.textContent).toBe("检查更新");
    await click();
    expect(host.textContent).toContain("网页版本信息无效");
    await click();
    expect(host.textContent).toContain("已是最新版");
    await click();
    expect(host.textContent).toContain("网页有新版本");
    expect(host.querySelector("button")?.textContent).toBe("刷新页面");
    expect(fetch).toHaveBeenLastCalledWith("/", expect.objectContaining({ cache: "no-store" }));
  } finally {
    document.head.querySelectorAll('meta[name^="nexbot-web-"]').forEach(node => node.remove());
  }
});
it("shows the version of an unsupported installation without offering a broken check", async () => {
  f.desktop!.updateState.mockResolvedValue({ status: "unsupported", current: "0.9.14-local" });
  await render();
  expect(host.textContent).toContain("0.9.14-local");
  expect(host.querySelector("button")).toBeNull();
});
it("keeps checkUpdate available while a desktop update is ready so newer releases can replace it", async () => {
  f.desktop!.updateState.mockResolvedValue({ status: "ready", current: "0.9.14", version: "0.9.15", progress: 1 });
  f.desktop!.checkUpdate.mockImplementation(async () => {
    emit({ status: "downloading", current: "0.9.14", version: "0.9.16", progress: .4 });
    return { status: "ready", current: "0.9.14", version: "0.9.16", progress: 1 };
  });
  await render();
  const buttons = [...host.querySelectorAll("button")];
  expect(buttons.map(b => b.textContent)).toEqual(["立即更新", "检查更新"]);
  await act(async () => buttons[1]!.click());
  expect(f.desktop!.checkUpdate).toHaveBeenCalledTimes(1);
  expect(host.textContent).toContain("新版本 0.9.16 已就绪");
});
it("shows a re-check failure alongside a ready desktop update without losing install", async () => {
  f.desktop!.updateState.mockResolvedValue({ status: "ready", current: "0.9.14", version: "0.9.15", error: "HTTP 503" });
  await render();
  expect(host.textContent).toContain("新版本 0.9.15 已就绪");
  expect(host.textContent).toContain("检查更新失败：HTTP 503");
  await click();
  expect(f.desktop!.installUpdate).toHaveBeenCalledTimes(1);
});

it("uses HTTPS coreOrigin for the privacy link on Android and falls back on HTTP", async () => {
  f.desktop!.coreOrigin = vi.fn().mockResolvedValue("https://self.example.com");
  await render();
  expect(host.querySelector<HTMLAnchorElement>('a[href*="privacy.html"]')?.href).toBe("https://self.example.com/privacy.html");
  f.desktop!.coreOrigin = vi.fn().mockResolvedValue("http://127.0.0.1:8799");
  await act(async () => root.render(createElement(AboutSettings, { key: "http-origin" })));
  expect(host.querySelector<HTMLAnchorElement>('a[href*="privacy.html"]')?.href).toBe("https://bot.nexorai.com.cn/privacy.html");
});

it("shows installing and waiting feedback while disabling repeated update clicks", async () => {
  f.desktop!.updateState.mockResolvedValue({ status: "ready", current: "0.9.118", version: "0.9.120", progress: 1 });
  await render();
  await act(async () => emit({ status: "installing", current: "0.9.118", version: "0.9.120", progress: 1 }));
  expect(host.textContent).toContain("正在准备更新至 0.9.120…");
  const buttons = [...host.querySelectorAll("button")];
  expect(buttons[0]?.textContent).toBe("正在更新…");
  expect(buttons[0]?.disabled).toBe(true);
  expect(buttons[1]?.disabled).toBe(true);

  await act(async () => emit({ status: "installing", current: "0.9.118", version: "0.9.120", progress: 1, waiting: true }));
  expect(host.textContent).toContain("正在等待后台任务完成后自动更新…");
  expect(host.querySelector("button")?.disabled).toBe(true);
});
