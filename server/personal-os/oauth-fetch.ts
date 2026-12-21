import type { Dispatcher, RequestInit as UndiciRequestInit } from "undici";

const agents = new Map<string, Dispatcher>();

/**
 * Fetches OAuth/connector endpoints through HTTP(S)_PROXY + NO_PROXY via undici's
 * EnvHttpProxyAgent directly, because bundled undici@8 replaces Node 24's global
 * dispatcher symbol and drops NODE_USE_ENV_PROXY=1 for globalThis.fetch.
 */
export async function oauthFetch(
  input: string,
  init: RequestInit,
  options?: { direct?: boolean },
): Promise<Response> {
  if (options?.direct) return fetch(input, init);
  const httpProxy = process.env.HTTP_PROXY?.trim() || process.env.http_proxy?.trim() || undefined;
  const httpsProxy = process.env.HTTPS_PROXY?.trim() || process.env.https_proxy?.trim() || undefined;
  if (!httpProxy && !httpsProxy) return fetch(input, init);
  const noProxy = process.env.NO_PROXY?.trim() || process.env.no_proxy?.trim() || undefined;
  const key = `${httpProxy ?? ""}\0${httpsProxy ?? ""}\0${noProxy ?? ""}`;
  const { EnvHttpProxyAgent, fetch: undiciFetch } = await import("undici");
  let dispatcher = agents.get(key);
  if (!dispatcher) {
    dispatcher = new EnvHttpProxyAgent({ httpProxy, httpsProxy, noProxy });
    if (agents.size >= 4) {
      const [oldKey, old] = agents.entries().next().value!;
      agents.delete(oldKey);
      void old.close().catch(() => {});
    }
    agents.set(key, dispatcher);
  }
  return await undiciFetch(input, { ...(init as UndiciRequestInit), dispatcher }) as unknown as Response;
}
