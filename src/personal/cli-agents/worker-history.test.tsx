// @vitest-environment happy-dom
// Regression tests for historical worker session organization (API contract, 50-item batching,
// partial-failure reconciliation, i18n copy, TeamSettings entry, and WorkerHistoryDialog flows).
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { applyWorkerHistory, CliApiError, mutateWorkerHistory, previewWorkerHistory } from "./api";
import {
  CLI_SESSIONS_REFRESH_EVENT,
  reconcileWorkerHistorySelection,
  WORKER_HISTORY_BATCH_LIMIT,
  type WorkerHistoryItem,
} from "./worker-history";
import { WorkerHistoryDialog } from "./WorkerHistoryDialog";
import { TeamSettings } from "./TeamSettings";

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
}

function item(
  key: string,
  overrides: Partial<WorkerHistoryItem> = {},
): WorkerHistoryItem {
  return {
    key,
    title: overrides.title ?? `Worker ${key}`,
    engine: overrides.engine ?? "codex",
    lastActivityAt: overrides.lastActivityAt ?? 1_760_000_000_000,
    archived: overrides.archived ?? false,
  };
}

let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  document.documentElement.lang = "zh-CN";
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  document.body.querySelectorAll(".modal-backdrop").forEach((el) => el.remove());
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("worker history API & batching", () => {
  it("requests preview with exact POST contract, deduplicates keys, and sorts newest first", async () => {
    const fetchMock = vi.fn(async (_url: string, _init?: RequestInit) => jsonResponse({
      items: [
        { key: "d1:codex:old", title: "Old", engine: "codex", lastActivityAt: 100, archived: false },
        { key: "d1:claude:new", title: "New", engine: "claude", lastActivityAt: 300, archived: true },
        { key: "d1:codex:old", title: "Duplicate", engine: "codex", lastActivityAt: 50, archived: true },
        { key: "", title: "Invalid", engine: "codex", lastActivityAt: 200, archived: false },
        { key: "d1:custom:x", title: "Future engine", engine: "custom-cli", lastActivityAt: 200, archived: false },
      ],
    }));
    vi.stubGlobal("fetch", fetchMock);

    const rows = await previewWorkerHistory();
    expect(rows.map((row) => row.key)).toEqual(["d1:claude:new", "d1:custom:x", "d1:codex:old"]);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe("/api/cli-agents/sessions/worker-history");
    expect(init?.method).toBe("POST");
    expect(JSON.parse(String(init?.body))).toEqual({ action: "preview" });
  });

  it("rejects malformed preview payloads", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => jsonResponse({ items: "not-an-array" })));
    await expect(previewWorkerHistory()).rejects.toBeInstanceOf(CliApiError);
  });

  it("enforces max 50 items per batch and aggregates multi-batch succeeded/failed results", async () => {
    const targets = Array.from({ length: 120 }, (_, i) => ({
      key: `d1:codex:w${i}`,
      lastActivityAt: 10_000 + i,
    }));
    const batchSizes: number[] = [];
    const fetchMock = vi.fn(async (_url: string, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as { action: string; items: Array<{ key: string; lastActivityAt: number }> };
      expect(body.action).toBe("archive");
      batchSizes.push(body.items.length);
      expect(body.items.length).toBeLessThanOrEqual(WORKER_HISTORY_BATCH_LIMIT);
      const keys = body.items.map((entry) => entry.key);
      // Fail the last key of the second batch to verify partial aggregation.
      if (batchSizes.length === 2) {
        return jsonResponse({ succeeded: keys.slice(0, -1), failed: keys.slice(-1) });
      }
      return jsonResponse({ succeeded: keys, failed: [] });
    });
    vi.stubGlobal("fetch", fetchMock);

    const outcome = await applyWorkerHistory("archive", targets);
    expect(batchSizes).toEqual([50, 50, 20]);
    expect(outcome.succeeded).toHaveLength(119);
    expect(outcome.failed).toEqual(["d1:codex:w99"]);
    expect(outcome.error).toBeUndefined();
  });

  it("preserves earlier succeeded chunks when a later chunk fails over the network", async () => {
    const targets = Array.from({ length: 70 }, (_, i) => ({
      key: `d1:claude:w${i}`,
      lastActivityAt: 20_000 + i,
    }));
    let attempt = 0;
    vi.stubGlobal("fetch", vi.fn(async (_url: string, init?: RequestInit) => {
      attempt += 1;
      const body = JSON.parse(String(init?.body)) as { items: Array<{ key: string }> };
      if (attempt === 1) {
        return jsonResponse({ succeeded: body.items.map((entry) => entry.key), failed: [] });
      }
      return jsonResponse({ error: "上游不可用" }, 502);
    }));

    const outcome = await applyWorkerHistory("restore", targets);
    expect(outcome.succeeded).toHaveLength(50);
    expect(outcome.failed).toHaveLength(20);
    expect(outcome.error).toBeInstanceOf(CliApiError);
  });

  it("rejects single-batch mutation calls exceeding 50 items", async () => {
    const tooMany = Array.from({ length: 51 }, (_, i) => ({ key: `d1:codex:k${i}`, lastActivityAt: 1 }));
    await expect(mutateWorkerHistory("archive", tooMany)).rejects.toBeInstanceOf(CliApiError);
  });

  it("reconciles selection by dropping succeeded/removed keys and keeping failed/untouched keys", () => {
    const refreshed = [
      item("d1:codex:ok", { archived: true }),
      item("d1:codex:fail", { archived: false }),
      item("d1:codex:other", { archived: true }),
    ];
    const next = reconcileWorkerHistorySelection(
      new Set(["d1:codex:ok", "d1:codex:fail", "d1:codex:other", "d1:codex:gone"]),
      ["d1:codex:ok"],
      ["d1:codex:fail"],
      refreshed,
    );
    expect([...next].sort()).toEqual(["d1:codex:fail", "d1:codex:other"]);
  });
});

describe("WorkerHistoryDialog & TeamSettings entry", () => {
  it("opens from TeamSettings and previews without auto-selecting or auto-mutating", async () => {
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith("/team-settings")) {
        return jsonResponse({ settings: { dispatchMode: "prompt", maxWorkers: 4 } });
      }
      if (url.endsWith("/sessions/worker-history")) {
        expect(JSON.parse(String(init?.body))).toEqual({ action: "preview" });
        return jsonResponse({ items: [] });
      }
      return jsonResponse({});
    });
    vi.stubGlobal("fetch", fetchMock);

    await act(async () => {
      root.render(createElement(TeamSettings, { active: true }));
    });
    const entryBtn = container.querySelector<HTMLButtonElement>(".team-history-row");
    expect(entryBtn?.textContent).toContain("整理历史工人会话");

    await act(async () => {
      entryBtn!.click();
    });

    const dialog = document.body.querySelector<HTMLElement>('.na-wh-dialog[role="dialog"]');
    expect(dialog).toBeTruthy();
    expect(dialog?.textContent).toContain("暂无可整理的历史工人会话");
    const historyCalls = fetchMock.mock.calls.filter(([url]) => String(url).endsWith("/sessions/worker-history"));
    expect(historyCalls).toHaveLength(1);
  });

  it("handles mixed selection, partial archive success, list refresh, and keeps failed rows checked", async () => {
    const initialItems = [
      item("d1:codex:u1", { title: "旧工人 1", lastActivityAt: 300, archived: false }),
      item("d1:claude:u2", { title: "旧工人 2", lastActivityAt: 200, archived: false }),
      item("d1:agy:a1", { title: "已归档工人", lastActivityAt: 100, archived: true }),
    ];
    const refreshedItems = [
      item("d1:codex:u1", { title: "旧工人 1", lastActivityAt: 300, archived: true }),
      item("d1:claude:u2", { title: "旧工人 2", lastActivityAt: 200, archived: false }),
      item("d1:agy:a1", { title: "已归档工人", lastActivityAt: 100, archived: true }),
    ];
    let previewCount = 0;
    const mutationBodies: unknown[] = [];
    vi.stubGlobal("fetch", vi.fn(async (_url: string, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as { action: string };
      if (body.action === "preview") {
        previewCount += 1;
        return jsonResponse({ items: previewCount === 1 ? initialItems : refreshedItems });
      }
      mutationBodies.push(body);
      return jsonResponse({ succeeded: ["d1:codex:u1"], failed: ["d1:claude:u2"] });
    }));

    const onSessionsChanged = vi.fn();
    const refreshEventListener = vi.fn();
    window.addEventListener(CLI_SESSIONS_REFRESH_EVENT, refreshEventListener);

    try {
      await act(async () => {
        root.render(createElement(WorkerHistoryDialog, {
          open: true,
          onClose: () => {},
          onSessionsChanged,
        }));
      });

      const dialog = document.body.querySelector<HTMLElement>(".na-wh-dialog")!;
      // Select all three rows (2 unarchived + 1 archived).
      const selectAll = dialog.querySelector<HTMLInputElement>(".na-pm-select-all input")!;
      await act(async () => { selectAll.click(); });

      const buttons = [...dialog.querySelectorAll<HTMLButtonElement>(".na-pm-actions button")];
      const archiveBtn = buttons[0]!;
      const restoreBtn = buttons[1]!;
      expect(archiveBtn.textContent).toContain("归档 (2)");
      expect(restoreBtn.textContent).toContain("恢复 (1)");

      await act(async () => { archiveBtn.click(); });

      // Only the 2 unarchived rows were sent to archive.
      expect(mutationBodies).toEqual([{
        action: "archive",
        items: [
          { key: "d1:codex:u1", lastActivityAt: 300 },
          { key: "d1:claude:u2", lastActivityAt: 200 },
        ],
      }]);
      expect(previewCount).toBe(2);
      expect(onSessionsChanged).toHaveBeenCalledTimes(1);
      expect(refreshEventListener).toHaveBeenCalledTimes(1);

      const banner = dialog.querySelector<HTMLElement>(".na-wh-banner");
      expect(banner?.dataset.tone).toBe("partial");
      expect(banner?.textContent).toContain("已归档 1 项，1 项失败");

      const failedRow = dialog.querySelector<HTMLElement>('[data-wh-key="d1:claude:u2"]');
      expect(failedRow?.dataset.failed).toBe("1");
      expect(failedRow?.dataset.picked).toBe("1");

      const succeededRow = dialog.querySelector<HTMLElement>('[data-wh-key="d1:codex:u1"]');
      expect(succeededRow?.dataset.picked).toBeUndefined();
      expect(succeededRow?.dataset.archived).toBe("1");
    } finally {
      window.removeEventListener(CLI_SESSIONS_REFRESH_EVENT, refreshEventListener);
    }
  });

  it("shows localized English copy and supports retrying after a preview error", async () => {
    document.documentElement.lang = "en";
    let calls = 0;
    vi.stubGlobal("fetch", vi.fn(async () => {
      calls += 1;
      if (calls === 1) return jsonResponse({ error: "Not Found" }, 404);
      return jsonResponse({ items: [] });
    }));

    await act(async () => {
      root.render(createElement(WorkerHistoryDialog, { open: true, onClose: () => {} }));
    });

    const dialog = document.body.querySelector<HTMLElement>(".na-wh-dialog")!;
    expect(dialog.textContent).toContain("Organize historical worker sessions");
    expect(dialog.textContent).toContain("This Core version does not support organizing historical worker sessions yet");

    const retryBtn = dialog.querySelector<HTMLButtonElement>(".na-wh-banner-btn")!;
    expect(retryBtn.textContent).toBe("Retry");
    await act(async () => { retryBtn.click(); });
    expect(dialog.textContent).toContain("No historical worker sessions to organize");
  });
});
