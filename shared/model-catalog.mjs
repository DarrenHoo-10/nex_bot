/** The base an OpenAI-format request path goes under. Such a base normally ends in /v1 (as with the
 * OpenAI SDK); an address saved as a bare host (https://api.example.com) gets it added, the way the
 * Anthropic paths already add a missing /v1. An address with any path stays as it is. */
export function openAiBase(endpoint) {
  const trimmed = String(endpoint).replace(/\/+$/, "");
  try { return new URL(trimmed).pathname.replace(/\/+$/, "") === "" ? trimmed + "/v1" : trimmed; } catch { return trimmed; }
}

function isPrivateIpv4Octets(a, b, c) {
  if (a === 0 || a === 10 || a === 127 || a >= 224) return true;
  if (a === 100 && b >= 64 && b <= 127) return true;
  if (a === 169 && b === 254) return true;
  if (a === 172 && b >= 16 && b <= 31) return true;
  if (a === 192 && b === 168) return true;
  if (a === 192 && b === 0 && (c === 0 || c === 2)) return true;
  if (a === 192 && b === 88 && c === 99) return true;
  if (a === 198 && (b === 18 || b === 19)) return true;
  if (a === 198 && b === 51 && c === 100) return true;
  if (a === 203 && b === 0 && c === 113) return true;
  return false;
}

function isPrivateHostLiteral(hostname) {
  const bare = String(hostname ?? "").trim().replace(/^\[|\]$/g, "").toLowerCase();
  if (!bare || bare.includes("%")) return true;
  const ipv4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(bare);
  if (ipv4) {
    const octets = [Number(ipv4[1]), Number(ipv4[2]), Number(ipv4[3]), Number(ipv4[4])];
    if (octets.some((n) => n > 255)) return true;
    return isPrivateIpv4Octets(octets[0], octets[1], octets[2]);
  }
  if (bare.includes(":")) {
    const dc = bare.indexOf("::");
    const parseSide = (s) => {
      if (!s) return [];
      const parts = s.split(":");
      const out = [];
      for (const p of parts) {
        if (p.includes(".")) {
          const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(p);
          if (!m) return null;
          const o = [Number(m[1]), Number(m[2]), Number(m[3]), Number(m[4])];
          if (o.some((n) => n > 255)) return null;
          out.push((o[0] << 8) | o[1], (o[2] << 8) | o[3]);
        } else {
          if (!/^[0-9a-f]{1,4}$/.test(p)) return null;
          out.push(Number.parseInt(p, 16));
        }
      }
      return out;
    };
    let words;
    if (dc === -1) {
      words = parseSide(bare);
      if (!words || words.length !== 8) return true;
    } else {
      const left = parseSide(bare.slice(0, dc));
      const right = parseSide(bare.slice(dc + 2));
      if (!left || !right || left.length + right.length >= 8) return true;
      words = [...left, ...Array.from({ length: 8 - left.length - right.length }, () => 0), ...right];
    }
    if (words[0] === 0 && words[1] === 0 && words[2] === 0 && words[3] === 0 && words[4] === 0 && words[5] === 0xffff) {
      return isPrivateIpv4Octets(words[6] >> 8, words[6] & 0xff, words[7] >> 8);
    }
    if ((words[0] & 0xe000) !== 0x2000) return true;
    if (words[0] === 0x2001 && (words[1] === 0x0db8 || words[1] === 0x0000 || (words[1] === 0x0002 && words[2] === 0) || (words[1] & 0xfff0) === 0x0010 || (words[1] & 0xfff0) === 0x0020)) return true;
    if (words[0] === 0x2002 || (words[0] === 0x3fff && (words[1] & 0xf000) === 0)) return true;
    return false;
  }
  const host = bare.replace(/\.+$/, "");
  if (!host || !host.includes(".")) return true;
  if (host === "localhost" || host.endsWith(".localhost") || host.endsWith(".local") || host.endsWith(".internal") || host.endsWith(".home.arpa") || host.endsWith(".localdomain")) return true;
  return false;
}

export function catalogSettings(input, saved, options) {
  const allowPrivate = options?.allowPrivate !== false;
  if (!input || !["openai", "anthropic"].includes(input.provider)) throw new Error("请选择 API 协议");
  let url;
  try { url = new URL(input.endpoint); } catch { throw new Error("请输入有效的 API 基础地址"); }
  if (!allowPrivate) {
    if (url.username || url.password || url.search || url.hash || url.protocol !== "https:") throw new Error("请使用公网 HTTPS 地址");
    if (isPrivateHostLiteral(url.hostname)) throw new Error("不允许访问本机或私有网络地址");
  } else if (url.username || url.password || url.search || url.hash || (url.protocol !== "https:" && !(url.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)))) {
    throw new Error("请使用 HTTPS 地址，本机服务可使用 HTTP");
  }
  const endpoint = url.toString().replace(/\/+$/, "");
  const apiKey = typeof input.apiKey === "string" ? input.apiKey.trim() : "";
  const retained = saved && saved.provider === input.provider && saved.endpoint.replace(/\/+$/, "") === endpoint ? saved.apiKey : "";
  if (!apiKey && !retained) throw new Error("请填写 API Key 后获取模型列表");
  if ((apiKey || retained).length > 8192) throw new Error("API Key 过长");
  return { provider: input.provider, endpoint, apiKey: apiKey || retained };
}

export async function fetchModelCatalog(input, fetcher = fetch, options) {
  const { provider, endpoint, apiKey } = catalogSettings(input, undefined, options);
  const address = provider === "anthropic" ? endpoint + (endpoint.endsWith("/v1") ? "/models" : "/v1/models") : openAiBase(endpoint) + "/models";
  const headers = provider === "anthropic" ? { "x-api-key": apiKey, "anthropic-version": "2023-06-01" } : { Authorization: `Bearer ${apiKey}` };
  // Anthropic-style lists give each model a display_name; some proxies rewrite the id and keep the real name there.
  const models = new Set(), seen = new Set(), names = {};
  const signal = AbortSignal.timeout(30000);
  let next = address, totalSize = 0;
  for (let page = 0; page < 100; page++) {
    let response;
    try { response = await fetcher(next, { headers, redirect: "error", signal }); }
    catch (error) {
      if (error && typeof error === "object" && "name" in error && error.name === "PublicNetGuardError") throw error;
      throw new Error("无法获取模型列表，请检查服务地址或网络连接");
    }
    if (!response.ok) {
      await response.body?.cancel();
      if ([401, 403].includes(response.status)) throw new Error("API Key 无效或没有读取模型列表的权限");
      if (response.status === 404) throw new Error("此地址未提供模型列表，可手动填写模型 ID");
      throw new Error(`获取模型列表失败（${response.status}），请稍后重试`);
    }
    const reader = response.body?.getReader();
    if (!reader) throw new Error("服务未返回模型列表");
    const chunks = []; let size = 0;
    try {
      while (true) {
        const { done, value } = await reader.read(); if (done) break;
        size += value.length; totalSize += value.length;
        if (size > 2 * 1024 * 1024 || totalSize > 8 * 1024 * 1024) { await reader.cancel(); throw new Error("模型列表响应过大，请手动填写模型 ID"); }
        chunks.push(value);
      }
    } catch (error) { if (size > 2 * 1024 * 1024 || totalSize > 8 * 1024 * 1024) throw error; throw new Error("读取模型列表失败，请重试"); }
    let body;
    try { body = JSON.parse(Buffer.concat(chunks).toString("utf8")); } catch { throw new Error("服务返回的模型列表格式无效"); }
    if (!Array.isArray(body.data)) throw new Error("服务返回的模型列表格式无效");
    for (const item of body.data) {
      if (typeof item?.id !== "string" || !item.id.trim() || item.id.length > 200) continue;
      const id = item.id.trim(), name = typeof item.display_name === "string" ? item.display_name.trim() : "";
      models.add(id);
      if (name && name.length <= 200 && name !== id) names[id] = name;
    }
    const result = (hasMore) => ({ models: [...models].sort(), hasMore, names });
    if (body.has_more !== true) return result(false);
    // Never follow provider-supplied URLs with credentials. Only cursors on the original endpoint.
    const cursor = typeof body.next_cursor === "string" ? body.next_cursor : body.last_id;
    if (typeof cursor !== "string" || !cursor || cursor.length > 1000 || seen.has(cursor) || models.size >= 10000) return result(true);
    seen.add(cursor);
    const url = new URL(address);
    url.searchParams.set(typeof body.next_cursor === "string" ? "cursor" : "after_id", cursor);
    next = url.toString();
  }
  return { models: [...models].sort(), hasMore: true, names };
}
