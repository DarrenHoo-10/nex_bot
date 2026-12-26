import { fileURLToPath } from "node:url";
import { expect, it, vi } from "vitest";
import { PiLines, PiRpcClient } from "./pi-rpc.ts";

it("preserves separators and split multibyte characters, strips CR and caps bytes per frame", () => {
  const seen: string[] = [];
  const lines = new PiLines(line => seen.push(line), 15);
  for (const b of Buffer.from("中\u2028文\u2029\r\nnext\n")) lines.push(Buffer.of(b));
  expect(seen).toEqual(["中\u2028文\u2029", "next"]);
  expect(() => lines.push(Buffer.from("六个汉字超限"))).toThrow();
});

it("routes out-of-order replies, times out individual calls and rejects outstanding calls on exit", async () => {
  const lost = vi.fn();
  const fixture = fileURLToPath(new URL("./testdata/pi-rpc-fixture.mjs", import.meta.url));
  const rpc = new PiRpcClient(process.execPath, [fixture], process.cwd(), {}, vi.fn(), lost);
  try {
    const slow = rpc.request("echo", { message: "a\u2028b\u2029", delay: 40 });
    expect(await rpc.request("echo", { message: "fast", delay: 1 })).toEqual({ message: "fast" });
    expect(await slow).toEqual({ message: "a\u2028b\u2029" });
    await expect(rpc.request("timeout", {}, 20)).rejects.toThrow("超时");
    await expect(rpc.request("exit")).rejects.toThrow("退出");
    expect(lost).toHaveBeenCalledOnce();
  } finally { await rpc.close(); }
});
