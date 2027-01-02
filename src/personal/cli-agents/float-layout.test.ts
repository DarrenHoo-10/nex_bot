import { describe, expect, it } from "vitest";
import { anchorForBody, floatLayout, resizeFloat } from "../../../electron/nex-client-float-layout.mjs";

const chat = { width: 408, height: 494 };
const areas = [
  { x: 0, y: 28, width: 1440, height: 840 },
  { x: -1920, y: -440, width: 1920, height: 1040 },
  { x: 1280, y: 140, width: 768, height: 560 },
];

describe("Windows float screen DIPs", () => {
  it("keeps the orb stationary across hover, previews and screen edges", () => {
    for (const area of areas) {
      const { x, y, width, height } = area;
      for (const ax of [x - 80, x + 32, x + width / 2, x + width - 32, x + width + 80]) {
        for (const ay of [y, y + height / 2, y + height]) {
          const anchor = { x: ax, y: ay };
          const collapsed = floatLayout(area, anchor, chat, { mode: "orb" });
          for (const cardHeight of [0, 60, 61, 241, 242, 407, 408]) {
            const { bounds, body, preview, card, right } = floatLayout(area, anchor, chat, { mode: "orb", cardHeight, preview: true });
            for (const rect of [bounds, body, card, preview]) {
              if (rect) expect(Object.values(rect).every(Number.isInteger)).toBe(true);
            }
            expect(bounds.x + body.x).toBe(collapsed.bounds.x);
            expect(bounds.y + body.y).toBe(collapsed.bounds.y);
            expect(bounds.x).toBeGreaterThanOrEqual(x);
            expect(bounds.y).toBeGreaterThanOrEqual(y);
            expect(bounds.x + bounds.width).toBeLessThanOrEqual(x + width);
            expect(bounds.y + bounds.height).toBeLessThanOrEqual(y + height);
            if (cardHeight) {
              expect(preview).toBeUndefined();
              expect(card?.width).toBe(292);
              expect(right ? card!.x + card!.width === body.x : body.x + body.width === card!.x).toBe(true);
            } else expect(preview).toBeDefined();
          }
        }
      }
    }
  });

  it("respects the snap switch and keeps list, chat, resize and wide chat within the display", () => {
    for (const area of areas) {
      const body = { x: area.x + 15, y: area.y + 90, width: 64, height: 64 };
      expect(anchorForBody(area, body, true).x).toBe(area.x + 32);
      expect(anchorForBody(area, body, false).x).toBe(area.x + 47);
      for (const mode of ["chat", "list"] as const) {
        const { bounds, card } = floatLayout(area, anchorForBody(area, body, true), chat, { mode, wide: true, cardHeight: 200 });
        expect(card).toBeUndefined();
        expect(bounds.height).toBeLessThanOrEqual(area.height);
        const resized = resizeFloat(area, bounds, "se", area.width, area.height);
        expect(resized.x + resized.width).toBe(area.x + area.width);
        expect(resized.y + resized.height).toBe(area.y + area.height);
      }
    }
  });
});
