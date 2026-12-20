import { describe, expect, it } from "vitest";
import { messagePreviewText, publicTaskFailure } from "../../shared/public-errors";
import { httpErrorText, readJson, responseErrorText, userErrorText } from "../lib/http-errors";

describe("errors people see", () => {
  it("handles compact cached reports without treating a successful response as a failure", () => {
    const legacy = '定时任务「天气」\n{"type":"error","error":{"type":"service_unavailable_error","message":"partial';
    const safe = "定时任务「天气」\n模型服务暂时繁忙，请稍后再试。";
    expect(messagePreviewText(legacy)).toBe(safe);
    expect(messagePreviewText(legacy, "message")).toBe(legacy);
    expect(publicTaskFailure(safe)).toBe(safe);
    expect(publicTaskFailure("定时任务「天气」\n已取消")).toBe("定时任务「天气」\n已取消");
  });
  it("never shows a parser's or browser's wording", () => {
    expect(userErrorText(new SyntaxError("Failed to execute 'json' on 'Response': Unexpected token '<', \"<html>\n<h\"... is not valid JSON"), "读取失败")).toBe("读取失败");
    expect(userErrorText(new TypeError("Failed to fetch"))).toBe("网络连接失败，请检查网络后重试");
    expect(userErrorText(new Error("请先停止并核对该 Agent 的未结束工作"))).toBe("请先停止并核对该 Agent 的未结束工作");
  });

  it("classifies nested service errors and hides unfamiliar backend details", () => {
    const error = { type: "service_unavailable_error", message: "private upstream detail" };
    expect(responseErrorText(503, { error })).toBe("模型服务暂时繁忙，请稍后再试。");
    expect(userErrorText(new Error(JSON.stringify({ error })))).toBe("模型服务暂时繁忙，请稍后再试。");
    for (const detail of ['{"error":{"message":"private"}}', "出错了 token: private", "异常 https://example.invalid/private", "TypeError: 私有详情\n at worker:2:3", "unhandled provider failure"]) {
      expect(responseErrorText(500, { error: detail })).toBe(httpErrorText(500));
      expect(userErrorText(detail, "请重试")).toBe("请重试");
    }
  });

  it("reads a proxy's HTML page as no JSON and words the status", async () => {
    expect(await readJson(new Response("<html><h1>502 Bad Gateway</h1></html>", { status: 502 }))).toBeNull();
    expect(responseErrorText(502, null)).toBe("服务暂时不可用，可能正在更新，请稍后重试");
    expect(responseErrorText(400, { error: "名称不能为空" })).toBe("名称不能为空");
    expect(httpErrorText(504)).toBe("服务响应超时，请稍后重试");
  });
});
