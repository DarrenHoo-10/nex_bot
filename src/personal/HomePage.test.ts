import { describe, expect, it } from "vitest";
import { latestClientRelease } from "./HomePage";

const windows = { version: "0.9.77", tag: "four-platform-preview", publishedAt: "2026-12-03T17:03:33Z", url: "/windows" };
const android = { version: "0.2.76", tag: "android-preview", publishedAt: "2026-12-03T17:38:26Z", url: "/android" };

describe("homepage release notes", () => {
  it("links to the single-platform update even when its version number is lower", () => {
    expect(latestClientRelease({ windows, android })).toBe(android);
  });

  it("uses Windows for a simultaneous four-platform release", () => {
    expect(latestClientRelease({ windows, android: { ...android, publishedAt: windows.publishedAt } })).toBe(windows);
  });

  it("uses the release list when no downloads are available", () => {
    expect(latestClientRelease({})).toBeUndefined();
  });
});
