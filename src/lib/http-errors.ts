import { httpErrorText, publicFailureText } from "../../shared/public-errors";
export { httpErrorText };

/** A thrown error as one line for the page: NexBot's own wording stays, technical wording becomes `fallback`. */
export function userErrorText(error: unknown, fallback = "操作失败，请稍后重试"): string {
  if (error instanceof DOMException && error.name === "AbortError") return "已取消";
  return publicFailureText(error, fallback);
}

/** The response body as JSON, or null when it is empty or not JSON (a proxy's HTML error page). */
export async function readJson<T = Record<string, unknown>>(response: Response): Promise<T | null> {
  const text = await response.text().catch(() => "");
  if (!text.trim()) return null;
  try { return JSON.parse(text) as T; } catch { return null; }
}

/** The server's own `error` wording when it sent JSON with one, else the status line. */
export function responseErrorText(status: number, body: unknown): string {
  const error = body && typeof body === "object" ? (body as { error?: unknown }).error : undefined;
  return publicFailureText(error, httpErrorText(status));
}

/** fetch that turns a network failure into an Error a person can read. */
export async function safeFetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
  try {
    return await fetch(input, init);
  } catch (error) {
    if (init?.signal?.aborted) throw error;
    throw new Error(httpErrorText(0));
  }
}
