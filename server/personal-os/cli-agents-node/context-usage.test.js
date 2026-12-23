import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { parseCliSessionWire } from "../../../shared/cli-agents.ts";
import { parseTranscriptEdges } from "./claude.ts";
import { cacheHitRate, claudeCacheHitRate, claudeUsed, claudeWindow, codexContext, resetContextSettings } from "./context-usage.ts";
const dirs = [];
const temp = () => { const dir = mkdtempSync(path.join(os.tmpdir(), "cli-context-")); dirs.push(dir); return dir; };
afterEach(() => { for (const dir of dirs.splice(0))
    rmSync(dir, { recursive: true, force: true }); resetContextSettings(); });
describe("context usage", () => {
    it("adds up what a Claude request carried and what it wrote", () => {
        expect(claudeUsed({ input_tokens: 2, cache_creation_input_tokens: 1113, cache_read_input_tokens: 774788, output_tokens: 353 })).toBe(776256);
        expect(claudeUsed(undefined)).toBe(0);
        expect(claudeUsed({ input_tokens: "x" })).toBe(0);
    });
    it("counts only valid cached input and includes Claude cache writes in the denominator", () => {
        expect(cacheHitRate(0, 100)).toBe(0);
        expect(cacheHitRate(100, 100)).toBe(1);
        expect(cacheHitRate(0, 0)).toBeUndefined();
        expect(cacheHitRate(101, 100)).toBeUndefined();
        expect(claudeCacheHitRate({ input_tokens: 10, cache_creation_input_tokens: 30, cache_read_input_tokens: 60, output_tokens: 15 })).toBe(0.6);
        expect(claudeCacheHitRate({ input_tokens: 100 })).toBeUndefined();
    });
    it("reads Codex's last request and window from token_count", () => {
        expect(codexContext({ type: "token_count", info: { last_token_usage: { input_tokens: 144266, output_tokens: 450, total_tokens: 144716 }, model_context_window: 475000 } }))
            .toEqual({ used: 144716, window: 475000 });
        const last = { total_tokens: 500 };
        expect(codexContext({ info: { last_token_usage: last, total_token_usage: { total_tokens: 38_000 } } }))
            .toEqual({ used: 500, totalTokens: 38_000 });
        expect(codexContext({ info: { last_token_usage: last, total_token_usage: {
                    input_tokens: 35_000, cached_input_tokens: 31_000, output_tokens: 3000, reasoning_output_tokens: 2000,
                } } })).toEqual({ used: 500, totalTokens: 38_000, cacheHitRate: 31_000 / 35_000 });
        expect(codexContext({ type: "token_count", info: null })).toBeUndefined();
        expect(codexContext({ info: {
                total_token_usage: { input_tokens: 1000, cached_input_tokens: 800, total_tokens: 1500 },
                last_token_usage: { input_tokens: 100, cached_input_tokens: 99, output_tokens: 20 },
            } })).toEqual({ used: 120, totalTokens: 1500, cacheHitRate: 0.8 });
        expect(codexContext({ info: { last_token_usage: { input_tokens: 20, cached_input_tokens: 30 } } })).toEqual({ used: 20 });
    });
    it("takes Claude's window from the settings, the env cap or a 1M default model, else 200K", () => {
        const dir = temp();
        expect(claudeWindow(dir, "claude-opus-5-5", 50_000, {})).toBe(200_000);
        expect(claudeWindow(dir, "claude-opus-5-5", 300_000, {})).toBe(1_000_000);
        expect(claudeWindow(dir, "claude-opus-5-5", 50_000, { CLAUDE_CODE_MAX_CONTEXT_TOKENS: "400000" })).toBe(400_000);
        writeFileSync(path.join(dir, "settings.json"), JSON.stringify({ model: "sonnet[1m]" }));
        resetContextSettings();
        expect(claudeWindow(dir, "claude-sonnet-5-5", 50_000, {})).toBe(1_000_000);
        writeFileSync(path.join(dir, "settings.json"), JSON.stringify({ autoCompactWindow: 600000, modelSettings: { "claude-opus-5-5": { autoCompactWindow: 900000 } } }));
        resetContextSettings();
        expect(claudeWindow(dir, "claude-opus-5-5", 50_000, {})).toBe(900_000);
        expect(claudeWindow(dir, "claude-haiku-5-5", 50_000, {})).toBe(600_000);
    });
    it("gives a session the desktop app runs on a [1m] model 1M, whatever the general compaction window", () => {
        const dir = temp();
        writeFileSync(path.join(dir, "settings.json"), JSON.stringify({ autoCompactWindow: 272000, env: { CLAUDE_CODE_MAX_CONTEXT_TOKENS: "1050000" }, modelSettings: { "proxy/claude-opus-5-5": { autoCompactWindow: 262144 } } }));
        resetContextSettings();
        expect(claudeWindow(dir, "claude-opus-5-5", 240_400, {}, "magpie.claude-opus-5-5[1m]")).toBe(1_000_000);
        expect(claudeWindow(dir, "claude-opus-5-5", 240_400, {}, "claude-opus-5-5")).toBe(272_000);
        expect(claudeWindow(dir, "claude-opus-5-5", 240_400, {})).toBe(272_000);
        // a window set for the launched model itself still wins
        expect(claudeWindow(dir, "claude-opus-5-5", 50_000, {}, "proxy/claude-opus-5-5[1m]")).toBe(262_144);
    });
    it("uses postTokens until a new main request and never restores pre-compact usage from older chunks", async () => {
        const file = path.join(temp(), "c1.jsonl");
        const assistant = (input_tokens) => ({ type: "assistant", message: { model: "m", usage: { input_tokens } } });
        const usage = async (postTokens, next) => {
            const records = [assistant(526617), { type: "system", subtype: "compact_boundary", compactMetadata: { postTokens } },
                { type: "user", isCompactSummary: true, message: { content: "x".repeat(170000) } }, ...(next ? [assistant(next)] : [])];
            const text = records.map(r => JSON.stringify(r)).join("\n") + "\n";
            writeFileSync(file, text);
            return (await parseTranscriptEdges(file, "c1", Buffer.byteLength(text), Date.now()))?.contextUsed;
        };
        expect(await usage(38000)).toBe(38000);
        expect(await usage()).toBeUndefined();
        expect(await usage(38000, 40000)).toBe(40000);
    });
    it("keeps the last main-thread request of a transcript, not a subagent's", async () => {
        const file = path.join(temp(), "s1.jsonl");
        const lines = [
            { type: "user", message: { content: "hi" }, cwd: "/w", timestamp: "2026-11-22T01:00:00Z" },
            { type: "assistant", message: { model: "claude-opus-5-5", usage: { input_tokens: 10, cache_read_input_tokens: 5000, output_tokens: 90 } }, timestamp: "2026-11-22T01:00:05Z" },
            { type: "assistant", isSidechain: true, message: { model: "claude-haiku-5-5", usage: { input_tokens: 99999 } }, timestamp: "2026-11-22T01:00:06Z" },
        ];
        writeFileSync(file, lines.map((line) => JSON.stringify(line)).join("\n") + "\n");
        const entry = await parseTranscriptEdges(file, "s1", 4096, Date.now());
        expect(entry?.contextUsed).toBe(5100);
        expect(entry?.model).toBe("claude-opus-5-5");
        expect(entry?.cacheHitRate).toBe(5000 / 5010);
        const boundary = { type: "system", subtype: "compact_boundary", compactMetadata: { postTokens: 1500 } };
        const compacted = [...lines, boundary].map((line) => JSON.stringify(line)).join("\n") + "\n";
        writeFileSync(file, compacted);
        const next = await parseTranscriptEdges(file, "s1", Buffer.byteLength(compacted), Date.now());
        expect(next?.contextUsed).toBe(1500);
        expect(next?.cacheHitRate).toBeUndefined();
    });
    it("travels on the session row, and a usage the other side cannot read drops only itself", () => {
        const row = { engine: "claude", nativeId: "s1", configDir: "", cwd: "/w", title: "t", state: "idle", lastActivityAt: 1 };
        expect(parseCliSessionWire({ ...row, context: { used: 5100, window: 200000 } })?.context).toEqual({ used: 5100, window: 200000 });
        expect(parseCliSessionWire({ ...row, context: { used: 500, totalTokens: 38_000 } })?.context).toEqual({ used: 500, totalTokens: 38_000 });
        expect(parseCliSessionWire({ ...row, context: { used: 500, totalTokens: -1 } })?.context).toEqual({ used: 500 });
        const usage = { used: 5100, window: 200000, totalTokens: 38_000 };
        for (const cacheHitRate of [0, 0.5, 1]) {
            const context = { ...usage, cacheHitRate };
            expect(parseCliSessionWire({ ...row, context })?.context).toEqual(context);
        }
        for (const cacheHitRate of [-1, 1.1, "90%", NaN]) {
            const context = { ...usage, cacheHitRate };
            expect(parseCliSessionWire({ ...row, context })?.context).toEqual(usage);
        }
        const odd = parseCliSessionWire({ ...row, context: { used: -1 } });
        expect(odd).not.toBeNull();
        expect(odd?.context).toBeUndefined();
    });
});
