// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import type { ComposerTelemetryData } from "./composer-telemetry";
import { ContextTelemetryPopover } from "./ComposerTelemetry";

afterEach(() => {
  vi.unstubAllGlobals();
});

it("keeps quota bar values free of inline reset times and shows reset countdown only on hover", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const telemetry: ComposerTelemetryData = {
    providers: [{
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
    preferredProviderId: "gemini",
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
