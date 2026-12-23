import { describe, expect, it } from "vitest";
import { compactionFailureReason, modelConnectionError, publicCliItem, publicDelegation, publicMessage, publicTask, publicToolFailure } from "./model-errors.ts";
describe("model transport errors", () => {
    it("projects the same safe explanation for all failure surfaces, without touching user data", () => {
        const envelope = { type: "error", error: { type: "service_unavailable_error", message: "upstream private detail" } };
        const raw = JSON.stringify(envelope);
        const safe = "模型服务暂时繁忙，请稍后再试。";
        expect(publicMessage({ role: "system", kind: "error", content: raw }).content).toBe(safe);
        expect(publicMessage({ role: "system", source_key: "error:one", content: raw }).content).toBe(safe);
        expect(publicTask({ status: "failed", result_summary: raw }).result_summary).toBe(safe);
        expect(publicCliItem({ id: "one", ts: 1, kind: "notice", level: "error", text: raw })).toMatchObject({ text: safe });
        expect(publicToolFailure(JSON.stringify({ error: raw, debug: "private" }))).toBe(safe);
        const link = publicDelegation({ status: "failed", receiver_bot_id: "peer", result: JSON.stringify({ result: raw }) });
        expect(JSON.parse(String(link.result))).toMatchObject({ agentId: "peer", result: safe });
        for (const role of ["user", "assistant"]) {
            expect(publicMessage({ role, kind: "message", content: raw }).content).toBe(raw);
        }
        expect(publicTask({ status: "succeeded", result_summary: raw }).result_summary).toBe(raw);
        expect(publicMessage({ role: "system", kind: "error", content: "[已遗忘]" }).content).toBe("[已遗忘]");
    });
    it("reports only distinct compression status codes and known causes", () => {
        const error = new Error("模型服务返回 503；备用模型 private：模型服务返回 503；对话模型 private：模型服务返回 429");
        expect(compactionFailureReason(error)).toBe("模型服务返回 HTTP 503、429");
        expect(compactionFailureReason(new Error("private https://example.invalid/secret"))).toBe("");
        expect(compactionFailureReason(new Error("fetch failed private"))).toBe("模型连接异常");
    });
    it("reports transport causes without copying secrets or arbitrary exception text", () => {
        for (const [code, detail] of [["ENOTFOUND", "域名解析"], ["CERT_HAS_EXPIRED", "TLS"], ["ECONNREFUSED", "拒绝连接"], ["UND_ERR_SOCKET", "中断"], ["UND_ERR_CONNECT_TIMEOUT", "超时"]]) {
            const error = new Error("synthetic-private-payload", { cause: Object.assign(new Error("synthetic-private-key"), { code }) });
            const message = modelConnectionError(error, new URL("https://user:secret@model.example/v1/chat/completions?key=synthetic-private-key#private")).message;
            expect(message).toContain(detail);
            expect(message).toContain(code);
            expect(message).toContain("https://model.example/v1/chat/completions");
            expect(message).not.toMatch(/secret|private|user:/);
        }
    });
    it("recognizes blocked fetch ports and timeouts with a bounded fallback", () => {
        const url = new URL("http://127.0.0.1:6000/v1/chat/completions");
        expect(modelConnectionError(new Error("fetch failed", { cause: new Error("bad port") }), url).message).toContain("FETCH_BAD_PORT");
        expect(modelConnectionError(new DOMException("private", "TimeoutError"), url).message).toContain("超时");
        expect(modelConnectionError("private", url).message).not.toContain("private");
    });
    it("classifies bare transport and server CLI errors into readable causes instead of generic fallback", () => {
        expect(publicCliItem({ id: "c1", ts: 1, kind: "notice", level: "error", text: "Connection error." })).toMatchObject({ text: "模型调用失败：连接不上模型服务" });
        expect(publicCliItem({ id: "c2", ts: 2, kind: "notice", level: "error", text: "HTTP 500: boom" })).toMatchObject({ text: "模型调用失败：模型服务暂时不可用" });
        expect(publicCliItem({ id: "c3", ts: 3, kind: "notice", level: "error", text: "Request timed out" })).toMatchObject({ text: "模型调用失败：模型服务响应超时" });
        expect(publicCliItem({ id: "c4", ts: 4, kind: "notice", level: "error", text: "Premature close" })).toMatchObject({ text: "模型调用失败：连接不上模型服务" });
    });
});
