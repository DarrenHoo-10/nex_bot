// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import type { ComposerTelemetryData } from "./composer-telemetry";
import { ComposerTelemetryPills, ContextTelemetryPopover } from "./ComposerTelemetry";
import { composeTelemetry } from "./composer-telemetry";
import { quotaAliasKey } from "./quota-display";

afterEach(() => {
  vi.unstubAllGlobals();
});

it("shows sample time in the heading, keeps the selected account on refresh failure and hides empty quotas", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const refreshQuotas = vi.fn();
  const session = { engine: "codex", deviceId: "win", state: "idle", online: true } as const;
  const devices = ["mac", "win"].map((id, index) => ({
    installationId: id, deviceId: id, deviceName: "Device-" + id, osType: id, agents: [{
      accountId: id + "-account", harnessId: "codex", status: index ? "ready" : "stale",
      observedAt: new Date(Date.now() - (index ? 0 : 3600000)).toISOString(),
      windows: [{ label: "weekly", windowMinutes: 10080, usedPercent: index ? 20 : 60, pace: "ok" as const, resetsAt: Date.now() + 3600000 }],
    }],
  }));
  const render = async (rows = devices, failed = false, refreshing = false) => {
    const telemetry = composeTelemetry({ overview: null, quotas: { configured: true, devices: rows },
      quotaError: failed, quotaLoading: refreshing, refreshQuotas, refresh() {} }, undefined, session);
    await act(async () => root.render(<>
      <ComposerTelemetryPills panelOpen onTogglePanel={() => {}} telemetry={telemetry}/>
      <ContextTelemetryPopover usage={undefined} telemetry={telemetry}/>
    </>));
  };
  const picker = () => host.querySelector<HTMLButtonElement>('[role="combobox"]')!;
  const press = async (key: string) => {
    await act(async () => { picker().dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })); });
  };
  const storageKey = quotaAliasKey("mac-account");
  localStorage.setItem(storageKey, "设计组");
  try {
    await render();
    expect(host.querySelector('[role="tablist"]')).toBeNull();
    expect(host.querySelector('[role="listbox"]')).toBeNull();
    expect(picker().textContent).toContain("Device-win");
    expect(host.querySelector(".na-ctx-qbar-val")?.textContent).toContain("80%");
    const time = () => host.querySelector(".na-ctx-quota-head time")?.getAttribute("datetime");
    expect(time()).toBe(devices[1]!.agents[0]!.observedAt);
    expect(host.querySelector(".na-tel-quota")).not.toBeNull();
    await act(async () => host.querySelector<HTMLButtonElement>("button.na-ctx-qbar-row")!.click());
    expect(host.querySelector(".na-ctx-qbar-reset")?.textContent).toContain("后重置");
    await act(async () => picker().click());
    const options = [...host.querySelectorAll<HTMLButtonElement>('[role="option"]')];
    expect(options).toHaveLength(2);
    expect(options[0]!.textContent).toContain("设计组");
    expect(options[1]!.getAttribute("aria-selected")).toBe("true");
    await act(async () => options[0]!.click());
    expect(picker().getAttribute("aria-expanded")).toBe("false");
    expect(host.querySelector(".na-ctx-qbar-val")?.textContent).toContain("40%");
    expect(time()).toBe(devices[0]!.agents[0]!.observedAt);
    expect(host.querySelector(".na-ctx-qbar-reset")).toBeNull();
    expect(host.querySelector(".na-ctx-quota-head")?.textContent).toContain("充裕");
    expect(host.textContent).not.toContain("历史读数");
    await render(devices, false, true);
    expect(host.querySelector(".na-ctx-quota-head")?.textContent).toContain("正在刷新");
    expect(host.querySelector<HTMLButtonElement>(".na-quota-refresh")?.disabled).toBe(true);
    expect(host.querySelector(".na-ctx-qbar-val")?.textContent).toBe("剩余 40%");
    expect(time()).toBe(devices[0]!.agents[0]!.observedAt);
    await render([...devices].reverse(), true);
    expect(picker().textContent).toContain("设计组");
    expect(host.querySelector(".na-ctx-quota-head")?.textContent).toContain("刷新失败");
    expect(time()).toBe(devices[0]!.agents[0]!.observedAt);
    expect(host.querySelector(".na-ctx-qbar-val")?.textContent).toBe("剩余 40%");
    expect(host.querySelector(".na-ctx-quota-note")).toBeNull();
    await press("ArrowDown");
    await press("Escape");
    expect(picker().getAttribute("aria-expanded")).toBe("false");
    await press("Enter");
    await press("End");
    await press("Enter");
    expect(picker().textContent).toContain("Device-win");
    await render([devices[0]!]);
    expect(picker()).toBeNull();
    expect(host.querySelector(".na-ctx-qbar-val")?.textContent).toContain("40%");
    await act(async () => host.querySelector<HTMLButtonElement>('[aria-label="刷新额度"]')!.click());
    expect(refreshQuotas).toHaveBeenCalledOnce();
    await render([]);
    expect(host.querySelector(".na-ctx-quota-box")).toBeNull();
    expect(host.querySelector(".na-tel-quota")).toBeNull();
    expect(host.querySelector(".na-ctx-top")).not.toBeNull();
    await render([], true);
    expect(host.querySelector(".na-ctx-quota-head")?.textContent).toContain("额度读取失败");
  } finally {
    localStorage.removeItem(storageKey);
    await act(async () => root.unmount());
    host.remove();
  }
});

it("previews resets on hover and toggles a persistent countdown on tap", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const telemetry: ComposerTelemetryData = {
    accounts: [{
      sources: "Desktop", onDevice: true, live: true, sampledAt: 0,
      id: "gemini",
      label: "Gemini",
      harnessId: "antigravity",
      statusLabel: "充裕",
      statusTone: "ok",
      windows: [
        { label: "5h窗口 · Gemini Models", windowMinutes: 300, usedPercent: 20.34, remainingPercent: 79.66, resetsIn: "4h42m", scope: "Gemini Models" },
        { label: "5h窗口 · Claude and GPT models", windowMinutes: 300, usedPercent: 0, remainingPercent: 100, resetsIn: null, scope: "Claude and GPT models" },
      ],
    }],
    preferredAccountId: "gemini",
    liveTps: null,
    ttftMs: null,
    cacheHitRate: null,
  };

  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  try {
    await act(async () => {
      root.render(<ContextTelemetryPopover usage={undefined} telemetry={telemetry} />);
    });

    const rows = [...host.querySelectorAll<HTMLElement>(".na-ctx-qbar-row")];
    expect(rows).toHaveLength(2);
    expect(rows[0].textContent).toContain("剩余 79.66%");
    expect(rows[0].textContent).not.toContain("4h42m");
    expect(rows[1].textContent).toContain("剩余 100%");
    expect(host.querySelector('[role="tooltip"]')).toBeNull();

    const fills = [...host.querySelectorAll<HTMLElement>(".na-ctx-qbar-fill")];
    expect(fills.map((el) => el.style.width)).toEqual(["79.66%", "100%"]);

    // Hovering a row with resetsIn reveals the reset countdown tooltip
    await act(async () => {
      rows[0].dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
    });
    expect(host.querySelector('[role="tooltip"]')?.textContent).toBe("4h42m 后重置");

    // Moving out hides the tooltip
    await act(async () => {
      rows[0].dispatchEvent(new MouseEvent("mouseout", { bubbles: true, relatedTarget: document.body }));
    });
    expect(host.querySelector('[role="tooltip"]')).toBeNull();

    const button = rows[0] as HTMLButtonElement;
    expect(button.type).toBe("button");
    await act(async () => button.click());
    expect(button.getAttribute("aria-expanded")).toBe("true");
    expect(button.querySelector(".na-ctx-qbar-reset")?.textContent).toBe("4h42m 后重置");
    await act(async () => button.click());
    expect(button.getAttribute("aria-expanded")).toBe("false");
    expect(button.textContent).not.toContain("后重置");
    expect(rows[1]?.hasAttribute("aria-expanded")).toBe(false);

    // Hovering a row without resetsIn does not show a tooltip
    await act(async () => {
      rows[1].dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
    });
    expect(host.querySelector('[role="tooltip"]')).toBeNull();
  } finally {
    await act(async () => root.unmount());
    host.remove();
  }
});
