// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MAX_SEND_TEXT, type CliSessionKey } from "../../../shared/cli-agents";
import type { LaunchRequest } from "./use-launches";

const startSession = vi.hoisted(() => vi.fn(async () => ({ key: "dev1:claude:started-1" as CliSessionKey })));
const uploadAttachment = vi.hoisted(() =>
  vi.fn(async () => ({ path: "/api/cli-agents/images/12345678-0000-4000-8000-000000000000" })),
);
vi.mock("./api", async (original) => ({ ...(await original<typeof import("./api")>()), startSession, uploadAttachment }));

import { useLaunches } from "./use-launches";

let root: Root;
let container: HTMLDivElement;
let latest!: ReturnType<typeof useLaunches>;
const fetchMock = vi.fn<typeof fetch>();

function Harness() {
  latest = useLaunches([]);
  return null;
}

const flush = () =>
  act(async () => {
    for (let i = 0; i < 3; i += 1) await new Promise((resolve) => setTimeout(resolve, 0));
  });

const baseRequest = (overrides: Partial<LaunchRequest>): LaunchRequest => ({
  deviceId: "dev1",
  engine: "claude",
  cwd: "D:\\work\\alpha",
  message: "",
  choice: { model: "", effort: "" },
  ...overrides,
});

const sentPayloads = () =>
  fetchMock.mock.calls
    .filter(([url]) => url === "/api/cli-agents/send")
    .map(([, init]) => {
      const { key, text } = JSON.parse(String(init?.body)) as { key: string; text: string };
      return { key, text };
    });

beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  startSession.mockClear();
  uploadAttachment.mockClear();
  fetchMock.mockReset();
  fetchMock.mockImplementation(
    async () => new Response('{"turn":1,"delivery":"confirmed"}', { status: 200, headers: { "Content-Type": "application/json" } }),
  );
  vi.stubGlobal("fetch", fetchMock);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  await act(async () => root.render(createElement(Harness)));
});

afterEach(async () => {
  await act(async () => root.unmount());
  localStorage.clear();
  container.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("useLaunches first-message whitespace and byte limits", () => {
  it("preserves outer whitespace, indentation, and newlines up to /api/cli-agents/send when preserveWhitespace is set", async () => {
    const singleCard = "  \n    const x = 1;\n\n\treturn x;\n" + "a".repeat(200) + "\n  ";
    let entry!: ReturnType<typeof latest.launch>;
    await act(async () => {
      entry = latest.launch(baseRequest({ message: singleCard, preserveWhitespace: true }));
    });
    expect(latest.echo(entry.key)?.text).toBe(singleCard);
    await flush();
    expect(sentPayloads()).toEqual([{ key: "dev1:claude:started-1", text: singleCard }]);

    const withPrefix = "请看\n\n  body\n  ";
    startSession.mockResolvedValueOnce({ key: "dev1:claude:started-2" as CliSessionKey });
    await act(async () => {
      latest.launch(baseRequest({ message: withPrefix, preserveWhitespace: true }));
    });
    await flush();
    expect(sentPayloads()[1]).toEqual({ key: "dev1:claude:started-2", text: withPrefix });

    const whitespaceOnlyCard = " ".repeat(201);
    startSession.mockResolvedValueOnce({ key: "dev1:claude:started-3" as CliSessionKey });
    await act(async () => {
      latest.launch(baseRequest({ message: whitespaceOnlyCard, preserveWhitespace: true }));
    });
    await flush();
    expect(sentPayloads()[2]).toEqual({ key: "dev1:claude:started-3", text: whitespaceOnlyCard });
  });

  it("keeps trimming ordinary messages and skips sending whitespace-only ordinary messages", async () => {
    await act(async () => {
      latest.launch(baseRequest({ message: "  继续  " }));
    });
    await flush();
    expect(sentPayloads()).toEqual([{ key: "dev1:claude:started-1", text: "继续" }]);

    startSession.mockResolvedValueOnce({ key: "dev1:claude:started-blank" as CliSessionKey });
    let blank!: ReturnType<typeof latest.launch>;
    await act(async () => {
      blank = latest.launch(baseRequest({ message: "   \n\t  " }));
    });
    expect(latest.echo(blank.key)).toBeUndefined();
    await flush();
    expect(sentPayloads()).toHaveLength(1);
    expect(latest.launches.find((item) => item.id === blank.id)?.phase).toBe("sent");
  });

  it("enforces MAX_SEND_TEXT before starting/sending and after appending attachment references", async () => {
    const exact = "  " + "x".repeat(MAX_SEND_TEXT - 4) + "  ";
    await act(async () => {
      latest.launch(baseRequest({ message: exact, preserveWhitespace: true }));
    });
    await flush();
    expect(sentPayloads()).toEqual([{ key: "dev1:claude:started-1", text: exact }]);

    startSession.mockClear();
    fetchMock.mockClear();
    let overMessage!: ReturnType<typeof latest.launch>;
    await act(async () => {
      overMessage = latest.launch(baseRequest({ message: "x".repeat(MAX_SEND_TEXT + 1), preserveWhitespace: true }));
    });
    await flush();
    expect(startSession).not.toHaveBeenCalled();
    expect(sentPayloads()).toHaveLength(0);
    expect(latest.echo(overMessage.key)).toBeUndefined();
    expect(latest.launches.find((item) => item.id === overMessage.id)?.phase).toBe("failed");

    const png = new File([new Uint8Array([137, 80, 78, 71])], "shot.png", { type: "image/png" });
    startSession.mockResolvedValueOnce({ key: "dev1:claude:started-over-ref" as CliSessionKey });
    let overWithFile!: ReturnType<typeof latest.launch>;
    await act(async () => {
      overWithFile = latest.launch(
        baseRequest({ message: "  " + "x".repeat(MAX_SEND_TEXT - 10) + "  ", preserveWhitespace: true, files: [png] }),
      );
    });
    await flush();
    expect(uploadAttachment).toHaveBeenCalledTimes(1);
    expect(sentPayloads()).toHaveLength(0);
    expect(latest.launches.find((item) => item.id === overWithFile.id)).toMatchObject({
      phase: "failed",
      error: "消息和附件内容超过可发送长度",
    });
  });

  it("keeps preserveWhitespace across retry", async () => {
    const card = "\n  retry payload  \n" + "r".repeat(200);
    fetchMock.mockImplementationOnce(
      async () => new Response('{"error":"发送失败","code":"invalid"}', { status: 500, headers: { "Content-Type": "application/json" } }),
    );
    let entry!: ReturnType<typeof latest.launch>;
    await act(async () => {
      entry = latest.launch(baseRequest({ message: card, preserveWhitespace: true }));
    });
    await flush();
    expect(latest.launches.find((item) => item.id === entry.id)?.phase).toBe("failed");

    await act(async () => {
      latest.retry(entry.id);
    });
    await flush();
    expect(latest.launches.find((item) => item.id === entry.id)?.phase).toBe("sent");
    expect(sentPayloads().map((row) => row.text)).toEqual([card, card]);
  });
});
