// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { GroupBoardPanel } from "./GroupBoardPanel";
import { GroupChat } from "./GroupChat";
import type { GroupBoardWork } from "./group-board";
import { chooseOption } from "./ui/select-test-utils";

const request = vi.hoisted(() => vi.fn());
vi.mock("./api", async (original) => ({ ...await original<typeof import("./api")>(), api: request }));
vi.mock("./AgentDesktop", () => ({ RichText: ({ value }: { value: string }) => value }));

let host: HTMLElement, root: Root;
const send = vi.fn();
const choose = { current: (_work: GroupBoardWork) => {} };
const work: GroupBoardWork = { id: "w", title: "Release checklist", status: "idle" };

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  const group = { id: "g", name: "Test", memberIds: ["bot"], leadId: "bot", archived: false };
  const current = { ...work };
  send.mockResolvedValue({ id: "sent" });
  request.mockImplementation(async (path, body) => {
    if (path === "groups/history") return { group, messages: [], deliveries: [] };
    if (path === "groups/send") return send(body);
    if (path === "groups/board/list") return {
      boardSeq: 0, entries: [], ...(body.scope === "group" ? { works: [current, { id: "root", title: "Legacy" }] } : {}),
    };
    if (path === "groups/work") {
      current.status = body.status;
      return { ok: true, workId: body.workId };
    }
    throw new Error(path);
  });
  await act(async () => root.render(<>
    <GroupChat id="g" initial="Me" bots={[{ id: "bot", name: "Lead" }]} work={[]} reply={{ current: vi.fn() }}
      edit={vi.fn()} menu={vi.fn()} continueWork={choose}/>
    <GroupBoardPanel groupId="g" initial="Me" bots={[]} archived={false} revision="1" close={vi.fn()}
      onContinueWork={(item) => choose.current(item)}/>
  </>));
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const click = (selector: string) => act(async () => host.querySelector<HTMLButtonElement>(selector)!.click());
const submit = async (text: string) => {
  const field = host.querySelector<HTMLTextAreaElement>(".composer textarea")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, text);
    field.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await click(".composer .send");
};

it("keeps legacy work browsable and lets the owner restore idle work before continuing once", async () => {
  await chooseOption(host, "root");
  expect(host.querySelectorAll(".group-board-controls")).toHaveLength(1);
  await chooseOption(host, "w");
  const controls = host.querySelectorAll(".group-board-controls")[1];
  await act(async () => controls.querySelector<HTMLButtonElement>('[role="combobox"]')!.click());
  expect(controls.querySelector('[data-value="idle"]')?.getAttribute("aria-disabled")).toBe("true");
  await click('[data-value="active"]');
  expect(request).toHaveBeenCalledWith("groups/work", {
    groupId: "g", workId: "w", clientId: expect.any(String), action: "update", status: "active",
  });
  await click(".group-board-controls .group-board-btn");
  expect(host.querySelector(".group-work-choice")?.textContent).toContain(work.title);
  await click(".group-work-choice button");
  await submit("Automatic");
  expect(send.mock.calls[0][0]).not.toHaveProperty("workId");
  await click(".group-board-controls .group-board-btn");
  await submit("Continue");
  expect(send.mock.calls[1][0]).toMatchObject({ groupId: "g", workId: "w", content: "Continue" });
  expect(host.querySelector(".group-work-choice")).toBeNull();
  await submit("Automatic again");
  expect(send.mock.calls[2][0]).not.toHaveProperty("workId");
});

it("retries the original work and client ID without clearing a new selection", async () => {
  send.mockRejectedValueOnce(new Error("发送失败"));
  await act(async () => choose.current(work));
  await submit("Continue");
  expect(host.querySelector(".group-work-choice")?.textContent).toContain(work.title);
  await act(async () => choose.current({ ...work, id: "other", title: "Other work" }));
  await click(".group-line.is-error button");
  expect(send.mock.calls[1][0]).toEqual(send.mock.calls[0][0]);
  expect(host.querySelector(".group-work-choice")?.textContent).toContain("Other work");
});

it("reserves a work for just one message even when another is queued before acknowledgement", async () => {
  let accept!: (result: { id: string }) => void;
  send.mockReturnValueOnce(new Promise((resolve) => { accept = resolve; }));
  await act(async () => choose.current(work));
  await submit("First");
  await submit("Second");
  expect(send).toHaveBeenCalledTimes(1);
  await act(async () => accept({ id: "first" }));
  expect(send.mock.calls[0][0]).toMatchObject({ workId: "w", content: "First" });
  expect(send.mock.calls[1][0]).not.toHaveProperty("workId");
});
