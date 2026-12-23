import { describe, expect, it } from "vitest";
import { QUIET_PORT_MIN, parsePortPair, parseWindowsDynamicPorts, parseWindowsExcludedPorts, quietPortCandidates, systemPortRanges, } from "./quiet-port.ts";
// as a Chinese and an English Windows print them
const DYNAMIC_ZH = "\r\n协议 tcp 动态端口范围\r\n---------------------------------\r\n启动端口        : 1024\r\n端口数          : 13977\r\n";
const DYNAMIC_EN = "\r\nProtocol tcp Dynamic Port Range\r\n---------------------------------\r\nStart Port      : 49152\r\nNumber of Ports : 16384\r\n";
const EXCLUDED = [
    "",
    "协议 tcp 端口排除范围",
    "",
    "开始端口    结束端口      ",
    "----------    --------      ",
    "      3080        3080     *",
    "     11790       11889      ",
    "     50000       50059     *",
    "",
    "* - 管理的端口排除。",
    "",
].join("\r\n");
describe("reading the system's port ranges", () => {
    it("reads Windows' dynamic range in any language and its excluded blocks", () => {
        expect(parseWindowsDynamicPorts(DYNAMIC_ZH)).toEqual({ start: 1024, end: 15_000 });
        expect(parseWindowsDynamicPorts(DYNAMIC_EN)).toEqual({ start: 49_152, end: 65_535 });
        expect(parseWindowsDynamicPorts("no numbers here")).toBeNull();
        expect(parseWindowsExcludedPorts(EXCLUDED)).toEqual([
            { start: 3080, end: 3080 },
            { start: 11_790, end: 11_889 },
            { start: 50_000, end: 50_059 },
        ]);
    });
    it("reads the two numbers Linux and macOS print", () => {
        expect(parsePortPair("32768\t60999\n")).toEqual({ start: 32_768, end: 60_999 });
        expect(parsePortPair("49152\n65535\n")).toEqual({ start: 49_152, end: 65_535 });
        expect(parsePortPair("")).toBeNull();
    });
    it("asks netsh on Windows and falls back to the platform default when a command fails", async () => {
        const asked = [];
        const ranges = await systemPortRanges("win32", async (_file, args) => {
            asked.push(args);
            return args.includes("dynamicport") ? DYNAMIC_ZH : EXCLUDED;
        });
        expect(ranges.dynamic).toEqual({ start: 1024, end: 15_000 });
        expect(ranges.excluded).toHaveLength(3);
        expect(asked).toHaveLength(2);
        const failed = await systemPortRanges("darwin", async () => {
            throw new Error("no sysctl");
        });
        expect(failed).toEqual({ dynamic: { start: 49_152, end: 65_535 }, excluded: [] });
    });
});
describe("choosing a quiet port", () => {
    it("never picks from the dynamic range, a reserved block or below the quiet floor", () => {
        const ranges = { dynamic: { start: 1024, end: 15_000 }, excluded: [{ start: 20_000, end: 40_000 }, { start: 50_000, end: 50_059 }] };
        const ports = quietPortCandidates(ranges, 200);
        expect(ports.length).toBeGreaterThan(100);
        expect(new Set(ports).size).toBe(ports.length);
        for (const port of ports) {
            expect(port).toBeGreaterThanOrEqual(QUIET_PORT_MIN);
            expect(port).toBeLessThanOrEqual(65_535);
            expect(port > 40_000 && !(port >= 50_000 && port <= 50_059)).toBe(true);
        }
    });
    it("covers every allowed stretch, including the edges", () => {
        const ranges = { dynamic: { start: 30_000, end: 65_535 }, excluded: [] };
        expect(quietPortCandidates(ranges, 1, () => 0)).toEqual([QUIET_PORT_MIN]);
        expect(quietPortCandidates(ranges, 1, () => 0.999_999_9)).toEqual([29_999]);
    });
    it("returns nothing when every quiet port is taken by a range", () => {
        expect(quietPortCandidates({ dynamic: { start: 1024, end: 65_535 }, excluded: [] }, 5)).toEqual([]);
    });
});
