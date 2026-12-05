import { expect, it } from "vitest";
import { HOUR_MS as H } from "../../../../shared/cli-timeline";
import { buildScale, candidates, cardWidth, fitText, scaleTicks, toggleAll } from "./timeline-model";

it("starts at first activity and folds idle time across all rows", () => {
  const scale = buildScale([{s:H,e:2*H},{s:2.5*H,e:3*H},{s:20*H,e:21*H}],0,24*H);
  expect(scale.parts.map(p => [p.s/H,p.e/H,p.gap])).toEqual([[1,3,false],[3,20,true],[20,21,false]]);
  expect(scale.parts[1].width).toBe(44);
  expect(scaleTicks(scale).find(t => t.ts === 20*H)?.label).toContain("01-02");
  expect(cardWidth(scale,H)).toBe(scale.x(3*H)-2);
  expect(cardWidth(scale,H,2*H)).toBe(scale.x(2*H)-2);
  expect(cardWidth(scale,20*H)).toBe(scale.width-scale.x(20*H)-2);
});
it("chooses measured labels and toggles partial expansion", () => {
  const labels = candidates({ id:"a",s:0,e:1,kind:"run",outcome:"end",plan:{done:["some work","more work"],doing:null},prompt:"A? B!" });
  expect(fitText(labels,2,s=>s.length)).toBe("A?");
  expect(fitText(labels,0,s=>s.length)).toBe("");
  expect(toggleAll(["a","b"],new Set(["a"]))).toEqual(new Set(["a","b"]));
  expect(toggleAll(["a"],new Set(["a"]))).toEqual(new Set());
});
