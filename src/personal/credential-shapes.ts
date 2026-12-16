// Credential forms (docs/plans/2026-12-16-tone-ui-redesign.md §11.7) recognise a value by its shape,
// so one pasted into the wrong field moves to its own, and say what is wrong beside the field.

/** Feishu / Lark app credentials from 开发者后台 → 凭证与基础信息. */
export type FeishuField = "appId" | "appSecret";

export function feishuKind(raw: string): FeishuField | null {
  const value = raw.trim();
  if (/^cli_[A-Za-z0-9]{8,}$/.test(value)) return "appId";
  if (/^[A-Za-z0-9]{24,64}$/.test(value)) return "appSecret";
  return null;
}

export function feishuProblem(field: FeishuField, raw: string): string | undefined {
  const value = raw.trim();
  if (field === "appId") {
    if (!value) return "请粘贴 App ID";
    if (!value.startsWith("cli_")) return feishuKind(value) === "appSecret" ? "这像是 App Secret；App ID 以 cli_ 开头" : "App ID 以 cli_ 开头";
    if (/\s/.test(value) || value.length < 12) return "App ID 不完整，请完整复制";
    return undefined;
  }
  if (!value) return "请粘贴 App Secret";
  if (value.startsWith("cli_")) return "这是 App ID，请粘贴它下方的 App Secret";
  if (/\s/.test(value) || value.length < 16) return "App Secret 不完整，请完整复制";
  return undefined;
}

/** A model provider's address and API key. */
export type ProviderField = "endpoint" | "apiKey";

// A bare host such as api.example.com: dot-separated labels ending in a short alphabetic TLD.
const HOST = /^(?:[a-z0-9-]+\.)+[a-z]{2,6}(?::\d+)?(?:\/\S*)?$/i;

export function providerKind(raw: string): ProviderField | null {
  const value = raw.trim();
  if (/^https?:\/\/\S+$/i.test(value) || HOST.test(value)) return "endpoint";
  if (/^[A-Za-z0-9][\w.:-]{19,}$/.test(value)) return "apiKey";
  return null;
}

const FORMAT: Record<string, string> = { openai: "OpenAI 兼容", anthropic: "Anthropic" };

/** A pasted address made into the base URL the server joins paths onto: a missing scheme is added,
 * and a copied request path is dropped (switching the API format when the path names the other one).
 * NexBot appends /chat/completions (OpenAI) or /messages after /v1 (Anthropic) itself. */
export function tidyEndpoint(raw: string, provider: string): { endpoint: string; provider: string; note?: string } {
  let endpoint = raw.trim(), format = provider;
  const notes: string[] = [];
  if (endpoint && !/^[a-z][a-z0-9+.-]*:\/\//i.test(endpoint) && HOST.test(endpoint)) {
    endpoint = `https://${endpoint}`;
    notes.push("已补上 https://");
  }
  const path = /\/(chat\/completions|messages|models)\/?$/i.exec(endpoint);
  if (path && /^https?:\/\/[^/]+\/./i.test(endpoint)) {
    const dropped = `/${path[1]!.toLowerCase()}`;
    endpoint = endpoint.slice(0, path.index);
    const wanted = dropped === "/chat/completions" ? "openai" : dropped === "/messages" ? "anthropic" : format;
    notes.push(`已去掉末尾的 ${dropped}`);
    if (wanted !== format) { format = wanted; notes.push(`API 格式改为 ${FORMAT[wanted]}`); }
  }
  return { endpoint, provider: format, ...(notes.length ? { note: notes.join("，") } : {}) };
}

export function providerProblem(field: ProviderField | "name", raw: string, keySaved = false): string | undefined {
  const value = raw.trim();
  if (field === "name") return value ? undefined : "请填写名称";
  if (field === "apiKey") {
    if (!value) return keySaved ? undefined : "请粘贴 API Key";
    if (/^https?:\/\//i.test(value)) return "这是地址，请填到 Base URL";
    if (/\s/.test(value)) return "API Key 不应包含空格，请重新复制";
    return undefined;
  }
  if (!value) return "请填写 Base URL，例如 https://api.example.com/v1";
  let url: URL;
  try { url = new URL(value); } catch { return "地址不完整，应以 https:// 开头"; }
  if (url.protocol !== "https:" && !(url.protocol === "http:" && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname))) return "须为 HTTPS；本地模型可用 http://localhost";
  if (url.username || url.password || url.search || url.hash) return "地址里不能带账号、? 参数或 #";
  return undefined;
}

/** Which field a server error is about, so it shows beside that field. */
export function providerErrorField(message: string): ProviderField | "name" | undefined {
  if (/名称/.test(message)) return "name";
  if (/API Key/i.test(message)) return "apiKey";
  if (/地址|URL|HTTPS|localhost/i.test(message)) return "endpoint";
  return undefined;
}
