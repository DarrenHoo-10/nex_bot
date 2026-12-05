import { expect, it } from "vitest";
import { HOUR_MS as H } from "../../../../shared/cli-timeline";
import { buildScale, candidates, cardContent, cardWidth, fitText, scaleTicks, toggleAll } from "./timeline-model";

it("starts at first activity and folds idle time across all rows", () => {
  const scale = buildScale([{s:H,e:2*H},{s:2.5*H,e:3*H},{s:20*H,e:21*H}],0,24*H);
  expect(scale.parts.map(p => [p.s/H,p.e/H,p.gap])).toEqual([[1,3,false],[3,20,true],[20,21,false]]);
  expect(scale.parts[1].width).toBe(44);
  expect(scaleTicks(scale).some(t => t.ts === 20*H)).toBe(false);
  expect(scaleTicks(scale).find(t => t.ts === 21*H)?.label).toBe("01-02 05:00");
  expect(scaleTicks(buildScale([{s:15*H,e:17*H}],0,24*H)).find(t=>t.ts===16*H)?.label).toBe("01-02");
  expect(cardWidth(scale,H)).toBe(scale.x(3*H)-2);
  expect(cardWidth(scale,H,2*H)).toBe(scale.x(2*H)-2);
  expect(cardWidth(scale,20*H)).toBe(scale.width-scale.x(20*H)-2);
});
it("merges a sub-hour gap and maps time monotonically through compressed stretches", () => {
  const scale = buildScale([{s:H,e:2*H},{s:2.75*H,e:3*H},{s:12*H,e:13*H}],0,24*H);
  expect(scale.parts.map(p => p.gap)).toEqual([false,true,false]);
  let previous = -1;
  for (let ts=H; ts<=13*H; ts+=H/4) {
    expect(scale.x(ts)).toBeGreaterThan(previous);
    previous=scale.x(ts);
  }
});

it.each([["修复 foo.ts 的类型错误。下一句","修复 foo.ts 的类型错误。"],["升级到 v0.9.74. Next","升级到 v0.9.74"],
  ["第一行\r\n第二行","第一行"]])("uses the first sentence of %s", (prompt,title) => {
  expect(candidates({id:"a",s:0,e:1,kind:"run",outcome:"end",prompt})).toEqual([title]);
});

it("hides the list before the title as the card narrows", () => {
  const visible = (w: number) => cardContent(["title"],w,true,()=>20);
  expect(visible(100)).toEqual({title:"title",showList:true});
  expect(visible(50)).toEqual({title:"title",showList:false});
  expect(visible(20)).toEqual({title:"",showList:false});
});

it("chooses measured labels and toggles partial expansion", () => {
  const labels = candidates({ id:"a",s:0,e:1,kind:"run",outcome:"end",plan:{done:["some work","more work"],doing:null},prompt:"A? B!" });
  expect(fitText(labels,2,s=>s.length)).toBe("A?");
  expect(fitText(labels,0,s=>s.length)).toBe("");
  expect(toggleAll(["a","b"],new Set(["a"]))).toEqual(new Set(["a","b"]));
  expect(toggleAll(["a"],new Set(["a"]))).toEqual(new Set());
});
