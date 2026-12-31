import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { defaultAppearance, firstCreatedBotId, plushIds, storedUserAppearance } from "./personal-appearance";
import { plushArt, plushEyes } from "./plush-art";
import { imageDimensions } from "./provider-icon";

it("adds selectable companions without remapping the original six default slots", () => {
  const original = ["blue", "green", "apricot", "iris", "petal", "slate"];
  expect(plushIds).toEqual([...original, "gold", "lagoon", "berry"]);
  expect(defaultAppearance("a", "a").id).toBe("blue");
  // UTF-16 codes 96 through 101 cover the six original slots and differ modulo nine.
  expect(original.map((_, index) => defaultAppearance(String.fromCharCode(96 + index)).id)).toEqual(original);
  for (const id of plushIds) {
    const body = readFileSync(new URL(`../public/companions/plush/${id}.webp`, import.meta.url));
    expect(imageDimensions(body, "image/webp")).toEqual({ width: 448, height: id === "green" ? 424 : 448 });
    expect(plushEyes(id)).toBe(id === "green" ? "green-eyes" : "blue-eyes");
    expect(plushArt[id].name).toBeTruthy();
    if (!original.includes(id)) expect(() => storedUserAppearance({ kind: "plush", id })).toThrow();
  }
});

describe("firstCreatedBotId", () => {
  it("picks the earliest created bot regardless of list order", () => {
    const first = { id: "bot-first", created_at: 1000 };
    const second = { id: "bot-second", created_at: 2000 };
    expect(firstCreatedBotId([first, second])).toBe("bot-first");
    expect(firstCreatedBotId([second, first])).toBe("bot-first");
  });

  it("breaks equal created_at ties by lexicographically smaller id regardless of order", () => {
    const a = { id: "bot-a", created_at: 1000 };
    const b = { id: "bot-b", created_at: 1000 };
    const c = { id: "bot-c", created_at: "1000" };
    const anchorForward = firstCreatedBotId([a, b]);
    const anchorReversed = firstCreatedBotId([b, a]);
    expect(anchorForward).toBe("bot-a");
    expect(anchorReversed).toBe("bot-a");
    expect(firstCreatedBotId([c, b, a])).toBe("bot-a");
    expect(defaultAppearance(a.id, anchorForward)).toEqual(defaultAppearance(a.id, anchorReversed));
    expect(defaultAppearance(b.id, anchorForward)).toEqual(defaultAppearance(b.id, anchorReversed));
  });

  it("falls back to the first bot id when no valid timestamp exists and returns empty for empty input", () => {
    expect(firstCreatedBotId()).toBe("");
    expect(firstCreatedBotId([])).toBe("");
    expect(firstCreatedBotId([{ id: "bot-x" }, { id: "bot-y", created_at: "" }])).toBe("bot-x");
  });
});
