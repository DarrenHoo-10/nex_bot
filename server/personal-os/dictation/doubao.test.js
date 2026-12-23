import { gzipSync, gunzipSync } from "node:zlib";
import { expect, it } from "vitest";
import { decodeDoubaoFrame, encodeDoubaoFrame } from "./doubao.ts";
it("numbers requests and sends the last PCM bytes with a negative audio sequence", () => {
    const request = encodeDoubaoFrame("request", 1, Buffer.from("{}"));
    expect([...request.subarray(0, 4)]).toEqual([0x11, 0x11, 0x11, 0]);
    const tail = Buffer.from([7, 0, 8, 0]);
    const packet = encodeDoubaoFrame("audio", -3, tail);
    expect([...packet.subarray(0, 4)]).toEqual([0x11, 0x23, 0x01, 0]);
    expect(packet.readInt32BE(4)).toBe(-3);
    expect(packet.readUInt32BE(8)).toBe(packet.length - 12);
    expect(gunzipSync(packet.subarray(12))).toEqual(tail);
});
it("normalizes a compressed final response and rejects a fragmented or upstream error frame", () => {
    const body = gzipSync(Buffer.from(JSON.stringify({ result: { text: "完成。" } })));
    const header = Buffer.from([0x11, 0x93, 0x11, 0, 0xff, 0xff, 0xff, 0xfd, 0, 0, 0, 0]);
    header.writeUInt32BE(body.length, 8);
    const packet = Buffer.concat([header, body]);
    expect(decodeDoubaoFrame(packet)).toEqual({ text: "完成。", last: true });
    expect(() => decodeDoubaoFrame(packet.subarray(0, -1))).toThrow();
    packet[1] = 0xf0;
    expect(() => decodeDoubaoFrame(packet)).toThrow();
});
