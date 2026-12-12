import { describe, expect, it } from "vitest";
import { downloadPlatform, latestClientRelease } from "./HomePage";

const windows = { version: "0.9.77", tag: "four-platform-preview", publishedAt: "2026-12-03T17:03:33Z", url: "/windows" };
const android = { version: "0.2.76", tag: "android-preview", publishedAt: "2026-12-03T17:38:26Z", url: "/android" };

describe("homepage device recommendation", () => {
  it.each([
    ["Windows NT 10.0; Win64; x64", "Win32", 10, "windows"],
    ["Macintosh; Intel Mac OS X", "MacIntel", 0, "mac"],
    ["Macintosh; Intel Mac OS X", "MacIntel", 5, "ios"],
    ["iPhone; CPU iPhone OS 17_0 like Mac OS X", "iPhone", 5, "ios"],
    ["Linux; Android 14", "Linux armv8l", 5, "android"],
    ["Linux x86_64", "Linux x86_64", 0, undefined],
  ] as const)("detects %s (%s, %i touch points)", (userAgent, platform, maxTouchPoints, expected) => {
    expect(downloadPlatform({ userAgent, platform, maxTouchPoints })).toBe(expected);
  });
});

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
