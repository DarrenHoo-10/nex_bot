// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "../api";
import { AssistantActionDialog } from "./AssistantActions";

vi.mock("../api", () => ({ api: vi.fn() }));

const ticket = { previewId: "original", name: "Nova", blocked: false };
const previewPath = "bots/lifecycle/preview";
const lang = document.documentElement.lang;
let host: HTMLDivElement, root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  document.documentElement.lang = "zh-CN";
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  document.documentElement.lang = lang;
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function show(action: "delete" | "reset_memory") {
  await act(async () => root.render(
    <AssistantActionDialog botId="b" action={action} updated={async () => {}} close={vi.fn()}/>
  ));
}

it("shows the target and consequences without counts from an older Core", async () => {
  vi.mocked(api).mockResolvedValueOnce({
    ...ticket, counts: { conversations: 111, messages: 222, routines: 333, todos: 444 },
  });
  await show("delete");
  expect(host.querySelector("h2")?.textContent).toBe("永久删除『Nova』？");
  expect(host.querySelector("p")?.textContent).toBe("将删除该助手及其会话和定时规则，解除待办指派。此操作无法撤销。");
  expect(api).toHaveBeenCalledWith(previewPath,
    { botId: "b", action: "delete", includeCounts: false, locale: "zh" }, expect.any(AbortSignal));
});

it("shows late blockers, then confirms only the ticket returned after stopping", async () => {
  vi.mocked(api).mockResolvedValueOnce(ticket)
    .mockRejectedValueOnce(Object.assign(new Error("changed"), { status: 409 }))
    .mockResolvedValueOnce({ ...ticket, blocked: true, stoppable: true, blockers: ["排队中的话题消息"] })
    .mockResolvedValueOnce({})
    .mockResolvedValueOnce({ ...ticket, previewId: "fresh" })
    .mockResolvedValueOnce({ status: "cleaning" });
  await show("reset_memory");
  expect(host.querySelector("h2")?.textContent).toBe("重置『Nova』的记忆？");
  expect(host.querySelector("p")?.textContent).toBe("将清空聊天记录和私有记忆，共享记忆保留。");
  await act(async () => host.querySelector<HTMLButtonElement>(".danger")!.click());
  expect(host.querySelector("[role=alert]")?.textContent).toBe("排队中的话题消息");
  expect(host.querySelector(".danger")).toBeNull();
  await act(async () => host.querySelector<HTMLButtonElement>(".primary")!.click());
  expect(api).toHaveBeenCalledWith("agents/stop-all", { botId: "b" });
  const previews = vi.mocked(api).mock.calls.filter(([path]) => path === previewPath);
  expect(previews).toHaveLength(3);
  for (const [, body] of previews) expect(body).toMatchObject({ includeCounts: false });
  await act(async () => host.querySelector<HTMLButtonElement>(".danger")!.click());
  expect(api).toHaveBeenLastCalledWith("bots/lifecycle/execute", { previewId: "fresh", requestId: expect.any(String) });
});

it("keeps uploads non-stoppable and requests English blocker details on English pages", async () => {
  document.documentElement.lang = "en-US";
  vi.mocked(api).mockResolvedValueOnce({ ...ticket, blocked: true, blockers: ["Attachment uploads in progress"] });
  await show("delete");
  expect(vi.mocked(api).mock.calls[0]?.[1]).toMatchObject({ includeCounts: false, locale: "en" });
  expect(host.querySelector("h2")?.textContent).toBe("Permanently delete “Nova”?");
  expect(host.querySelector("[role=alert]")?.textContent).toBe("Attachment uploads in progress");
  expect(host.querySelectorAll("button")).toHaveLength(1);
});
