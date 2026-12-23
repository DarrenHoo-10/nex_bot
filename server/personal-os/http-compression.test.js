import { brotliDecompressSync, gunzipSync } from "node:zlib";
import { describe, expect, it } from "vitest";
import { acceptedCodings, AssetEncodings, encodeJson, isCompressibleAsset } from "./http-compression.ts";
describe("response compression", () => {
    it("reads Accept-Encoding with quality values", () => {
        expect([...acceptedCodings("gzip, deflate, br")]).toEqual(["gzip", "br"]);
        expect([...acceptedCodings("br;q=0, gzip;q=0.5")]).toEqual(["gzip"]);
        expect([...acceptedCodings("identity")]).toEqual([]);
        expect([...acceptedCodings(undefined)]).toEqual([]);
    });
    it("compresses text assets only when it pays", () => {
        expect(isCompressibleAsset("/ui/assets/index.js", 50_000)).toBe(true);
        expect(isCompressibleAsset("/ui/assets/index.css", 200)).toBe(false);
        expect(isCompressibleAsset("/ui/companions/plush/blue.webp", 80_000)).toBe(false);
    });
    it("shares one encoded copy per file version and coding", async () => {
        const encodings = new AssetEncodings(), body = Buffer.from("const greeting = '你好';\n".repeat(400));
        const [first, second] = await Promise.all([encodings.encode("/a.js", "1:2", "br", body), encodings.encode("/a.js", "1:2", "br", body)]);
        expect(second).toBe(first);
        expect(brotliDecompressSync(first).equals(body)).toBe(true);
        const zipped = await encodings.encode("/a.js", "1:2", "gzip", body);
        expect(gunzipSync(zipped).equals(body)).toBe(true);
        const next = Buffer.from("const greeting = 'hi';\n".repeat(400));
        expect(brotliDecompressSync(await encodings.encode("/a.js", "2:2", "br", next)).equals(next)).toBe(true);
    });
    it("sends JSON as is unless the client accepts gzip and the body is worth it", () => {
        const text = JSON.stringify(Array.from({ length: 200 }, (_, id) => ({ id, title: "会话" })));
        const zipped = encodeJson(text, "gzip, br");
        expect(zipped.headers).toEqual({ "Content-Length": zipped.body.length, "Content-Encoding": "gzip" });
        expect(gunzipSync(zipped.body).toString()).toBe(text);
        expect(encodeJson(text, undefined)).toEqual({ body: text, headers: { "Content-Length": Buffer.byteLength(text) } });
        expect(encodeJson(text, "br").headers["Content-Encoding"]).toBeUndefined();
        expect(encodeJson('{"ok":true}', "gzip").body).toBe('{"ok":true}');
    });
});
