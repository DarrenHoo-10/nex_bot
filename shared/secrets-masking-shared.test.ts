import { randomBytes } from "node:crypto";
import { describe, expect, it } from "vitest";
import { MASK_DEPTH_PLACEHOLDER, MASK_MAX_DEPTH, StreamMasker, maskDeep, maskText, type MaskEntry } from "./secrets.ts";

const hidden = (value: string): MaskEntry => ({ value, label: "测试", replacement: "[已隐藏]" });

function privateKey(bytes = 3000): string {
  return `-----BEGIN PRIVATE KEY-----\n${randomBytes(bytes).toString("base64").replace(/(.{64})/g, "$1\n")}\n-----END PRIVATE KEY-----`;
}

function nest(depth: number, leaf: unknown): unknown {
  let node = leaf;
  for (let i = 0; i < depth; i++) node = { level: node };
  return node;
}

describe("maskDeep keys, depth and protocol tokens", () => {
  it("masks dynamic object keys, including encoded variants and colliding keys", () => {
    const canary = "NEXBOT-KEY-CANARY-7731";
    const input = { [canary]: 1, [`x-${canary}`]: 2, [Buffer.from(canary).toString("base64")]: { inner: canary }, plain: "ok" };
    const { value, count } = maskDeep(input, [hidden(canary)]);
    const json = JSON.stringify(value);
    expect(json).not.toContain(canary);
    expect(json).not.toContain(Buffer.from(canary).toString("base64"));
    expect(count).toBe(4);
    expect(Object.keys(value)).toEqual(["[已隐藏]", "x-[已隐藏]", "[已隐藏]#2", "plain"]);
    expect(value.plain).toBe("ok");
  });

  it("replaces a subtree nested deeper than the limit as a whole", () => {
    const canary = "NEXBOT-DEEP-CANARY-1902";
    const input = { ok: "visible", deep: nest(MASK_MAX_DEPTH + 10, { secret: canary }), list: [nest(MASK_MAX_DEPTH + 10, [canary])] };
    const { value, count } = maskDeep(input, [hidden(canary)]);
    const json = JSON.stringify(value);
    expect(json).not.toContain(canary);
    expect(json).toContain(MASK_DEPTH_PLACEHOLDER);
    expect(count).toBe(2);
    expect((value as { ok: string }).ok).toBe("visible");
    // A structure within the limit is still inspected, not replaced.
    const shallow = maskDeep(nest(MASK_MAX_DEPTH - 2, canary), [hidden(canary)]);
    expect(JSON.stringify(shallow.value)).not.toContain(MASK_DEPTH_PLACEHOLDER);
    expect(JSON.stringify(shallow.value)).toContain("[已隐藏]");
  });

  it("keeps listed protocol keys and enum values verbatim and masks the rest", () => {
    const keep = { keys: new Set(["type", "text"]), values: new Map([["type", new Set(["text", "password"])]]) };
    const input = { type: "text", text: "a text value", note: "text", fields: [{ key: "k", type: "password" }], other: { type: "texty" } };
    const { value } = maskDeep(input, [hidden("text")], { keep });
    expect(value.type).toBe("text");
    expect(value.text).toBe("a [已隐藏] value");
    expect(value.note).toBe("[已隐藏]");
    expect(value.fields[0]!.type).toBe("password");
    expect(value.other.type).toBe("[已隐藏]y");
    // Without the option every occurrence, including keys, is masked.
    expect(Object.keys(maskDeep(input, [hidden("text")]).value)).toContain("[已隐藏]");
  });

  it("copies a __proto__ key as data instead of changing the prototype", () => {
    const input = JSON.parse('{"__proto__":{"polluted":"NEXBOT-PROTO-CANARY"},"a":"b"}') as Record<string, unknown>;
    const { value } = maskDeep(input, [hidden("NEXBOT-PROTO-CANARY")]);
    expect(Object.getPrototypeOf(value)).toBe(Object.prototype);
    expect(JSON.stringify(value)).toBe('{"__proto__":{"polluted":"[已隐藏]"},"a":"b"}');
  });
});

describe("StreamMasker hold-back", () => {
  it("releases a short reply at once even with a 4 KB private key in the vocabulary", () => {
    const entries = [hidden(privateKey()), hidden("sk-" + randomBytes(24).toString("hex")), hidden("NEXBOT-CANARY")];
    expect(entries[0]!.value.length).toBeGreaterThan(4000);
    const masker = new StreamMasker(entries);
    expect(masker.push("好的，已完成。")).toBe("好的，已完成。");
    expect(masker.push(" Done.\n")).toBe(" Done.\n");
    // Only a tail that can still become a protected value is held back.
    expect(masker.push("见 NEXBOT-CAN")).toBe("见 ");
    expect(masker.push("ARY 了")).toBe("[已隐藏] 了");
    expect(masker.flush()).toBe("");
  });

  it("holds a long key prefix until it is decided and still masks it", () => {
    const key = privateKey();
    const masker = new StreamMasker([hidden(key)]);
    let out = masker.push("前文 ");
    expect(out).toBe("前文 ");
    const last = key.length - 5;
    for (let i = 0; i < last; i += 97) out += masker.push(key.slice(i, Math.min(i + 97, last)));
    expect(out).toBe("前文 ");
    // The complete value has no longer variant to wait for, so it is replaced as soon as it is complete.
    out += masker.push(key.slice(last));
    expect(out).toBe("前文 [已隐藏]");
    out += masker.push(" 后文");
    out += masker.flush();
    expect(out).toBe("前文 [已隐藏] 后文");
  });

  it("matches maskText for random text and chunking with overlapping variants", () => {
    const values = ["abcd", "abcdef", "bcdexyz", "cdefgh", "NEXBOT-CANARY", "NEXBOT-CANARY-STREAM-001", "xyzw"];
    const entries = values.map((value, index) => ({ value, label: `L${index}` }));
    const pieces = [...values, ...values.map((value) => value.slice(0, 3)), ...values.map((value) => Buffer.from(value).toString("base64")), "a", "b", "c", "d", "e", "-", " ", "中"];
    let seed = 7;
    const random = (n: number) => {
      seed = (seed * 1103515245 + 12345) % 2147483648;
      return seed % n;
    };
    for (let round = 0; round < 300; round++) {
      let text = "";
      for (let i = 0; i < 40; i++) text += pieces[random(pieces.length)];
      const expected = maskText(text, entries);
      const masker = new StreamMasker(entries);
      let out = "";
      for (let i = 0; i < text.length;) {
        const size = 1 + random(9);
        out += masker.push(text.slice(i, i + size));
        i += size;
      }
      out += masker.flush();
      expect(out).toBe(expected.text);
      expect(masker.count).toBe(expected.count);
    }
  });
});

describe("compiled matcher reuse", () => {
  it("masks a long history against a large vault without recompiling per string", () => {
    const entries = [hidden(privateKey())];
    for (let i = 0; i < 60; i++) entries.push(hidden(`sk-${randomBytes(24).toString("hex")}`));
    const history = Array.from({ length: 2000 }, (_, i) => `第 ${i} 条：${"普通的助手回复 words and numbers 12345。".repeat(40)}`);
    history[1234] += ` ${entries[7]!.value}`;
    maskText("warm", entries);
    const started = performance.now();
    let count = 0;
    for (const text of history) count += maskText(text, entries).count;
    const elapsed = performance.now() - started;
    expect(count).toBe(1);
    // Compiling the vocabulary for each string took ~0.3 ms per call (600+ ms here); a reused matcher takes a few ms.
    expect(elapsed).toBeLessThan(300);
  });

  it("recompiles when a caller changes the contents of the same array", () => {
    const entries: MaskEntry[] = [hidden("FIRST-VALUE-0001")];
    expect(maskText("FIRST-VALUE-0001 SECOND-VALUE-0002", entries).text).toBe("[已隐藏] SECOND-VALUE-0002");
    entries.push(hidden("SECOND-VALUE-0002"));
    expect(maskText("FIRST-VALUE-0001 SECOND-VALUE-0002", entries).text).toBe("[已隐藏] [已隐藏]");
    entries[0] = hidden("OTHER-VALUE-0003");
    expect(maskText("FIRST-VALUE-0001 OTHER-VALUE-0003", entries).text).toBe("FIRST-VALUE-0001 [已隐藏]");
  });
});
