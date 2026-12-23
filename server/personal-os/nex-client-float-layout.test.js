import { describe, expect, it } from "vitest";
import { anchorForBody, floatLayout, resizeFloat } from "../../electron/nex-client-float-layout.mjs";
const area = { x: -1440, y: -100, width: 1440, height: 860 };
const chat = { width: 408, height: 494 };
describe("Windows floating window placement", () => {
    it("opens inward without moving the end under the cursor, on either edge", () => {
        for (const x of [-1408, -32]) {
            const anchor = { x, y: 245 };
            const orb = floatLayout(area, anchor, chat, { mode: "orb" });
            const bar = floatLayout(area, anchor, chat, { mode: "bar", barWidth: 244 });
            expect(orb.bounds.y).toBe(bar.bounds.y);
            expect(orb.bounds.x + 32).toBe(x);
            expect(bar.bounds.x + (bar.right ? bar.body.width - 32 : 32)).toBe(x);
            expect(bar.right).toBe(x === -32);
        }
    });
    it("keeps a preview below a high ball and above a low ball, with an empty corner", () => {
        for (const y of [-68, 728]) {
            const { bounds, body, preview } = floatLayout(area, { x: -32, y }, chat, { mode: "orb", preview: true });
            expect(bounds.y + body.y + 32).toBe(y);
            expect(bounds.x + body.x + 32).toBe(-32);
            expect(preview.y > body.y).toBe(y < 0);
            expect(preview.width).toBeGreaterThan(body.width);
            expect(bounds.y).toBeGreaterThanOrEqual(area.y);
            expect(bounds.y + bounds.height).toBeLessThanOrEqual(area.y + area.height);
        }
    });
    it("preserves a dragged chat when toggling, and clamps a lost display's position", () => {
        const body = { ...chat, x: -1240, y: 101 };
        const anchor = anchorForBody(area, body, true);
        expect(floatLayout(area, anchor, chat, { mode: "chat" }).bounds).toEqual(body);
        const small = { x: 0, y: 0, width: 400, height: 430 };
        expect(floatLayout(small, anchor, chat, { mode: "chat", wide: true }).bounds).toEqual(small);
        expect(anchorForBody(area, { ...body, x: -420 }, true).x).toBe(-32);
    });
    it("can grow a right-docked window to the left while keeping the opposite corner fixed", () => {
        const start = { x: -408, y: 60, ...chat };
        const larger = resizeFloat(area, start, "nw", -90, -300);
        expect(larger.x + larger.width).toBe(0);
        expect(larger.y + larger.height).toBe(start.y + start.height);
        expect(larger.y).toBe(area.y);
        expect(resizeFloat(area, start, "se", -800, -800)).toMatchObject({ width: 338, height: 380 });
    });
});
