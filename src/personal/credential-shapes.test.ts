import { describe, expect, it } from "vitest";
import { feishuKind, feishuProblem, providerErrorField, providerKind, providerProblem, tidyEndpoint } from "./credential-shapes";

const APP_ID = "cli_testonlyapp1";
const SECRET = "TestOnlyNotARealAppSecret0000000";

describe("Feishu credentials", () => {
  it("tells an App ID from an App Secret by shape", () => {
    expect(feishuKind(` ${APP_ID} `)).toBe("appId");
    expect(feishuKind(SECRET)).toBe("appSecret");
    expect(feishuKind("我的应用")).toBeNull();
    expect(feishuKind("short")).toBeNull();
  });

  it("says what is wrong with each field", () => {
    expect(feishuProblem("appId", "")).toBe("请粘贴 App ID");
    expect(feishuProblem("appId", SECRET)).toBe("这像是 App Secret；App ID 以 cli_ 开头");
    expect(feishuProblem("appId", "abc")).toBe("App ID 以 cli_ 开头");
    expect(feishuProblem("appId", "cli_a1")).toBe("App ID 不完整，请完整复制");
    expect(feishuProblem("appId", APP_ID)).toBeUndefined();
    expect(feishuProblem("appSecret", "")).toBe("请粘贴 App Secret");
    expect(feishuProblem("appSecret", APP_ID)).toBe("这是 App ID，请粘贴它下方的 App Secret");
    expect(feishuProblem("appSecret", "Q8wErTy0")).toBe("App Secret 不完整，请完整复制");
    expect(feishuProblem("appSecret", SECRET)).toBeUndefined();
  });
});

describe("Provider credentials", () => {
  it("tells an address from a key", () => {
    expect(providerKind("https://api.example.test/v1")).toBe("endpoint");
    expect(providerKind("api.example.test/v1")).toBe("endpoint");
    expect(providerKind("sk-synthetic-0123456789abcdef")).toBe("apiKey");
    expect(providerKind("0123456789abcdef0123456789abcdef.AbCdEfGhIjKlMnOp")).toBe("apiKey");
    expect(providerKind("公司 API")).toBeNull();
  });

  it("drops a copied request path and follows the format it names", () => {
    expect(tidyEndpoint("https://api.example.test/v1", "openai")).toEqual({ endpoint: "https://api.example.test/v1", provider: "openai" });
    expect(tidyEndpoint("https://api.example.test/v1/chat/completions/", "openai")).toEqual({ endpoint: "https://api.example.test/v1", provider: "openai", note: "已去掉末尾的 /chat/completions" });
    expect(tidyEndpoint("https://api.example.test/v1/messages", "openai")).toEqual({ endpoint: "https://api.example.test/v1", provider: "anthropic", note: "已去掉末尾的 /messages，API 格式改为 Anthropic" });
    expect(tidyEndpoint("https://api.example.test/v1/chat/completions", "anthropic")).toEqual({ endpoint: "https://api.example.test/v1", provider: "openai", note: "已去掉末尾的 /chat/completions，API 格式改为 OpenAI 兼容" });
    expect(tidyEndpoint("api.example.test/v1/models", "anthropic")).toEqual({ endpoint: "https://api.example.test/v1", provider: "anthropic", note: "已补上 https://，已去掉末尾的 /models" });
    // A host that happens to be called "messages" is not a path.
    expect(tidyEndpoint("https://messages", "openai")).toEqual({ endpoint: "https://messages", provider: "openai" });
  });

  it("checks fields before saving and places server errors beside them", () => {
    expect(providerProblem("name", " ")).toBe("请填写名称");
    expect(providerProblem("endpoint", "api")).toBe("地址不完整，应以 https:// 开头");
    expect(providerProblem("endpoint", "http://api.example.test")).toBe("须为 HTTPS；本地模型可用 http://localhost");
    expect(providerProblem("endpoint", "http://localhost:11434/v1")).toBeUndefined();
    expect(providerProblem("endpoint", "https://api.example.test/v1?key=1")).toBe("地址里不能带账号、? 参数或 #");
    expect(providerProblem("apiKey", "")).toBe("请粘贴 API Key");
    expect(providerProblem("apiKey", "", true)).toBeUndefined();
    expect(providerProblem("apiKey", "https://api.example.test")).toBe("这是地址，请填到 Base URL");
    expect(providerErrorField("请填写供应商名称")).toBe("name");
    expect(providerErrorField("API 地址须为 HTTPS；本地模型可使用 HTTP localhost")).toBe("endpoint");
    expect(providerErrorField("「智谱」已使用相同的 API 格式和地址")).toBe("endpoint");
    expect(providerErrorField("请配置 API Key")).toBe("apiKey");
    expect(providerErrorField("供应商已在其他设备修改，请刷新后再试")).toBeUndefined();
  });
});
