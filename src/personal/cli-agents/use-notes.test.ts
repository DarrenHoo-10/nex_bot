// @vitest-environment happy-dom
// Pending annotations stay local to this client in sessionStorage and never reach Core.
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliSessionKey } from "../../../shared/cli-agents";

const api = vi.hoisted(() => ({
  fetchNotes: vi.fn(),
  createNote: vi.fn(),
  updateNote: vi.fn(),
  deleteNote: vi.fn(),
}));
vi.mock("./api", async (importOriginal) => ({ ...(await importOriginal<typeof import("./api")>()), ...api }));

import { useNotes } from "./use-notes";
import type { Note } from "./WorkbenchReview";

const KEY: CliSessionKey = "dev1:claude:s1";
const OTHER_KEY: CliSessionKey = "dev1:claude:s2";
let latest: ReturnType<typeof useNotes>;
let root: Root;
let container: HTMLDivElement;

function Harness({ sessionKey = KEY }: { sessionKey?: CliSessionKey }) {
  latest = useNotes(sessionKey);
  return null;
}

const mount = async (sessionKey: CliSessionKey = KEY) => {
  await act(async () => { root.render(createElement(Harness, { sessionKey })); });
};

const note = (id: string, body = "注释", extra: Partial<Note> = {}): Note => ({
  id, message: "m1", start: 2, end: 6, quote: "竞态条件", body, num: 1, ...extra,
});

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  sessionStorage.clear();
  for (const mock of Object.values(api)) mock.mockReset();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("local pending notes", () => {
  it("creates, edits, deletes and restores notes in sessionStorage without calling Core", async () => {
    await mount();
    await act(async () => { latest.update([note("a", "第一版")]); });
    expect(latest.notes.map((entry) => entry.body)).toEqual(["第一版"]);
    expect(JSON.parse(sessionStorage.getItem("nexagent.notes." + KEY) || "[]")).toHaveLength(1);

    await act(async () => { latest.update([note("a", "第二版")]); });
    expect(latest.notes.map((entry) => entry.body)).toEqual(["第二版"]);

    await act(async () => { root.unmount(); });
    root = createRoot(container);
    await mount();
    expect(latest.notes.map((entry) => entry.body)).toEqual(["第二版"]);

    await act(async () => { latest.update([]); });
    expect(latest.notes).toEqual([]);
    expect(sessionStorage.getItem("nexagent.notes." + KEY)).toBeNull();

    expect(api.fetchNotes).not.toHaveBeenCalled();
    expect(api.createNote).not.toHaveBeenCalled();
    expect(api.updateNote).not.toHaveBeenCalled();
    expect(api.deleteNote).not.toHaveBeenCalled();
  });

  it("reloads notes when the session key changes without leaking across sessions", async () => {
    sessionStorage.setItem("nexagent.notes." + KEY, JSON.stringify([note("a", "会话一")]));
    sessionStorage.setItem("nexagent.notes." + OTHER_KEY, JSON.stringify([note("b", "会话二")]));

    await mount(KEY);
    expect(latest.notes.map((entry) => entry.body)).toEqual(["会话一"]);

    await mount(OTHER_KEY);
    expect(latest.notes.map((entry) => entry.body)).toEqual(["会话二"]);

    expect(api.fetchNotes).not.toHaveBeenCalled();
  });
});
