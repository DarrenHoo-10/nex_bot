import { describe, expect, it } from "vitest";
import { parseComputerPointer } from "./computer-preview.ts";

describe("parseComputerPointer", () => {
  it("accepts fractions of the window, edges included", () => {
    expect(parseComputerPointer({ x: 0, y: 1 })).toEqual({ x: 0, y: 1 });
    expect(parseComputerPointer({ x: 0.25, y: 0.5, extra: true })).toEqual({ x: 0.25, y: 0.5 });
  });

  it("rejects anything that is not a finite fraction pair", () => {
    for (const value of [undefined, null, 3, "0.5", [0.5, 0.5], {}, { x: 0.5 }, { x: "0.5", y: 0.5 },
      { x: -0.01, y: 0.5 }, { x: 0.5, y: 1.01 }, { x: Number.NaN, y: 0.5 }, { x: 0.5, y: Number.POSITIVE_INFINITY }]) {
      expect(parseComputerPointer(value)).toBeUndefined();
    }
  });
});
