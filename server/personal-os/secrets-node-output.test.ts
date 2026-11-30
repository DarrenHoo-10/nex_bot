import { describe, expect, it } from "vitest";
import { BoundedOutputCollector } from "./node.ts";

// GB18030 bytes for 中 (2-byte), 啊 (2-byte, lead byte 0xB0 looks like a UTF-8
// continuation byte) and U+20000 (4-byte, second byte is ASCII-shaped).
const ZHONG = [0xd6, 0xd0];
const A = [0xb0, 0xa1];
const EXT_B = [0x95, 0x32, 0x82, 0x36];
const gb = (...parts: (number[] | string)[]) => Buffer.from(parts.flatMap((part) => typeof part === "string" ? [...Buffer.from(part, "latin1")] : part));
const repeat = (bytes: number[], count: number) => Array.from({ length: count }, () => bytes).flat();

function collect(chunks: Buffer[], options: { maxBytes?: number; maxChars?: number; secret?: string } = {}) {
  const entries = options.secret ? [{ value: options.secret, label: "token" }] : [];
  const collector = new BoundedOutputCollector(options.maxBytes ?? 200_000, options.maxChars ?? 50_000, entries, true);
  for (const chunk of chunks) collector.push(chunk);
  return collector.finish();
}

describe("Windows command output without newlines", () => {
  it("joins a 2-byte GB18030 character split across chunks of a long line", () => {
    const { text } = collect([gb(repeat(ZHONG, 2048), [A[0]!]), gb([A[1]!], ZHONG)]);
    expect(text).toBe("中".repeat(2048) + "啊中");
    expect(text).not.toContain("�");
  });

  it("joins a 4-byte GB18030 character split across chunks and resumes per-line detection", () => {
    const { text } = collect([
      gb(repeat(ZHONG, 2048), EXT_B.slice(0, 2)),
      gb(EXT_B.slice(2), A, "\n"),
      Buffer.from("下一行\n", "utf8"),
    ]);
    expect(text).toBe("中".repeat(2048) + "\u{20000}啊\n下一行\n");
  });

  it("still commits complete UTF-8 characters when a long line splits one", () => {
    const bytes = Buffer.from("a".repeat(4095) + "中尾", "utf8");
    const { text } = collect([bytes.subarray(0, 4096), bytes.subarray(4096)]);
    expect(text).toBe("a".repeat(4095) + "中尾");
  });

  it("masks a secret split across GB18030 chunks before the length cap", () => {
    const secret = "NEXBOT-GB-SECRET-0123456789";
    const masked = collect([gb(repeat(ZHONG, 2048), secret.slice(0, 10)), gb(secret.slice(10), ZHONG)], { secret });
    expect(masked.text).toBe("中".repeat(2048) + "[密钥:token]中");
    expect(masked.masked).toBe(1);

    // The secret straddles the 2,060-character cap: no plaintext prefix survives.
    const capped = collect([gb(repeat(ZHONG, 2048), secret.slice(0, 10)), gb(secret.slice(10), repeat(ZHONG, 40))], { secret, maxChars: 2_060 });
    expect(capped.text).not.toContain(secret.slice(0, 4));
    expect(capped.text.length).toBeLessThanOrEqual(2_060);
  });
});
