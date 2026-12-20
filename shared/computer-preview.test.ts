import { describe, expect, it } from "vitest";
import {
  PREVIEW_MAX_FRAME_EDGE,
  PREVIEW_MAX_JPEG_BYTES,
  PREVIEW_MAX_SEQ,
  VIEWER_FRAME_HEADER_BYTES,
  VIEWER_FRAME_KIND,
  decodeViewerFrame,
  encodeViewerFrame,
  normalizeComputerDevicePlatform,
  parseComputerPointer,
  parseJpegDimensions,
} from "./computer-preview.ts";

function makeJpeg(width: number, height: number): Uint8Array {
  return new Uint8Array([
    0xff, 0xd8, // SOI
    0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, // minimal APP0
    0xff, 0xc0, 0x00, 0x0b, 0x08,
    (height >> 8) & 0xff, height & 0xff,
    (width >> 8) & 0xff, width & 0xff,
    0x01, 0x01, 0x11, 0x00,
    0xff, 0xd9, // EOI
  ]);
}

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

describe("normalizeComputerDevicePlatform", () => {
  it("normalizes supported target computer platforms and rejects viewer host tags", () => {
    expect(normalizeComputerDevicePlatform("Windows")).toBe("windows");
    expect(normalizeComputerDevicePlatform(" macOS ")).toBe("macos");
    expect(normalizeComputerDevicePlatform("linux")).toBe("linux");
    expect(normalizeComputerDevicePlatform("win32")).toBeUndefined();
    expect(normalizeComputerDevicePlatform("darwin")).toBeUndefined();
    expect(normalizeComputerDevicePlatform("android")).toBeUndefined();
    expect(normalizeComputerDevicePlatform(null)).toBeUndefined();
  });
});

describe("JPEG dimensions and viewer frame codec", () => {
  it("parses SOF dimensions and rejects malformed payloads", () => {
    expect(parseJpegDimensions(makeJpeg(960, 540))).toEqual({ width: 960, height: 540 });
    expect(parseJpegDimensions(new Uint8Array([0xff, 0xd8, 0xff, 0xd9]))).toBeNull();
    expect(parseJpegDimensions(new Uint8Array([0x00, 0x01, 0x02, 0x03]))).toBeNull();
    expect(parseJpegDimensions(makeJpeg(0, 100))).toBeNull();
  });

  it("round-trips valid frames and rejects overflows, fractional dims, pixel bombs and SOF mismatches", () => {
    const jpeg = makeJpeg(640, 480);
    const encoded = encodeViewerFrame({ seq: PREVIEW_MAX_SEQ, width: 640, height: 480, capturedAt: 1700000000000, jpeg });
    const decoded = decodeViewerFrame(encoded);
    expect(decoded).not.toBeNull();
    expect(decoded!.seq).toBe(PREVIEW_MAX_SEQ);
    expect(decoded!.width).toBe(640);
    expect(decoded!.height).toBe(480);
    expect(Buffer.from(decoded!.jpeg).equals(Buffer.from(jpeg))).toBe(true);

    expect(() => encodeViewerFrame({ seq: PREVIEW_MAX_SEQ + 1, width: 640, height: 480, capturedAt: 1, jpeg })).toThrow(RangeError);
    expect(() => encodeViewerFrame({ seq: -1, width: 640, height: 480, capturedAt: 1, jpeg })).toThrow(RangeError);
    expect(() => encodeViewerFrame({ seq: 1, width: 640.5, height: 480, capturedAt: 1, jpeg })).toThrow(RangeError);
    expect(() => encodeViewerFrame({ seq: 1, width: 0, height: 480, capturedAt: 1, jpeg })).toThrow(RangeError);
    expect(() => encodeViewerFrame({ seq: 1, width: 640, height: 480, capturedAt: Number.NaN, jpeg })).toThrow(RangeError);
    expect(() => encodeViewerFrame({ seq: 1, width: 320, height: 240, capturedAt: 1, jpeg })).toThrow(RangeError);
    expect(() => encodeViewerFrame({ seq: 1, width: PREVIEW_MAX_FRAME_EDGE, height: PREVIEW_MAX_FRAME_EDGE, capturedAt: 1, jpeg: makeJpeg(PREVIEW_MAX_FRAME_EDGE, PREVIEW_MAX_FRAME_EDGE) })).toThrow(RangeError);
    expect(() => encodeViewerFrame({ seq: 1, width: 1, height: 1, capturedAt: 1, jpeg: new Uint8Array(PREVIEW_MAX_JPEG_BYTES + 1) })).toThrow(RangeError);

    // Tampered header width -> decode returns null
    const tampered = encoded.slice();
    new DataView(tampered.buffer).setUint16(5, 320, true);
    expect(decodeViewerFrame(tampered)).toBeNull();

    // Zero header dimensions -> decode returns null
    const rawZero = new Uint8Array(VIEWER_FRAME_HEADER_BYTES + jpeg.byteLength);
    rawZero[0] = VIEWER_FRAME_KIND;
    rawZero.set(jpeg, VIEWER_FRAME_HEADER_BYTES);
    expect(decodeViewerFrame(rawZero)).toBeNull();
  });
});
