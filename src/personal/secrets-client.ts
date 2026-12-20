import { httpErrorText, readJson, responseErrorText, safeFetch } from "../lib/http-errors";
import { getSessionAuthVersion, reportSuspectedAuthFailure } from "./api";
import { desktop } from "./api";
import type { SecretCardView, SecretEventView, SecretForm, SecretItemSummary } from "../../shared/secrets";

export interface SecretListResponse {
  items: SecretItemSummary[];
  deleted: SecretItemSummary[];
}

export type SecretDetailResponse = SecretItemSummary & { events: SecretEventView[] };

export interface SecretRevealResponse {
  itemId: string;
  scene: string;
  form: SecretForm;
  values: Record<string, string>;
  revealedAt: number;
  ttlMs: number;
}

export interface SecretSubmitResponse {
  ok: true;
  requestId: string;
  itemId: string;
  scene: string;
  version: number;
}

export interface SecretTicketResponse {
  requestId: string;
  card: SecretCardView;
}

export class SecretApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
    readonly code?: string,
  ) {
    super(message);
    this.name = "SecretApiError";
  }
}

async function secretFetch<T>(
  path: string,
  init: { method?: "GET" | "POST" | "PATCH" | "DELETE"; body?: unknown; signal?: AbortSignal } = {},
): Promise<T> {
  const method = init.method ?? "GET";
  const hasBody = init.body !== undefined;
  const reqVersion = getSessionAuthVersion();
  const response = await safeFetch(`/api/${path}`, {
    method,
    ...(hasBody ? { headers: { "Content-Type": "application/json" }, body: JSON.stringify(init.body) } : {}),
    ...(init.signal ? { signal: init.signal } : {}),
  });
  const result = await readJson<T & { error?: string; code?: string }>(response);
  if (!response.ok) {
    if (response.status === 401 && typeof window !== "undefined") {
      reportSuspectedAuthFailure(reqVersion);
    }
    const message = result?.error || responseErrorText(response.status, result);
    throw new SecretApiError(response.status, message, result?.code);
  }
  if (result === null) throw new SecretApiError(502, httpErrorText(502));
  return result;
}

export function listSecrets(query?: string, signal?: AbortSignal): Promise<SecretListResponse> {
  const qs = query?.trim() ? `?q=${encodeURIComponent(query.trim())}` : "";
  return secretFetch<SecretListResponse>(`secrets${qs}`, { signal });
}

export function getSecret(id: string, signal?: AbortSignal): Promise<SecretDetailResponse> {
  return secretFetch<SecretDetailResponse>(`secrets/${encodeURIComponent(id)}`, { signal });
}

export function patchSecret(
  id: string,
  body: { expectedVersion: number; scene?: string; form?: SecretForm; values?: Record<string, string> },
): Promise<SecretItemSummary> {
  return secretFetch<SecretItemSummary>(`secrets/${encodeURIComponent(id)}`, { method: "PATCH", body });
}

export function deleteSecret(id: string, expectedVersion: number): Promise<SecretItemSummary> {
  return secretFetch<SecretItemSummary>(
    `secrets/${encodeURIComponent(id)}?expectedVersion=${encodeURIComponent(String(expectedVersion))}`,
    { method: "DELETE", body: { expectedVersion } },
  );
}

export function restoreSecret(id: string, expectedVersion: number): Promise<SecretItemSummary> {
  return secretFetch<SecretItemSummary>(`secrets/${encodeURIComponent(id)}/restore`, {
    method: "POST",
    body: { expectedVersion },
  });
}

export function createRevealTicket(id: string): Promise<SecretTicketResponse> {
  return secretFetch<SecretTicketResponse>(`secrets/${encodeURIComponent(id)}/reveal-ticket`, { method: "POST", body: {} });
}

export function submitSecretRequest(
  requestId: string,
  values: Record<string, string>,
): Promise<SecretSubmitResponse> {
  return secretFetch<SecretSubmitResponse>(`secret-requests/${encodeURIComponent(requestId)}/submit`, {
    method: "POST",
    body: { values },
  });
}

export function dismissSecretRequest(requestId: string): Promise<{ ok: true; requestId: string }> {
  return secretFetch<{ ok: true; requestId: string }>(`secret-requests/${encodeURIComponent(requestId)}/dismiss`, {
    method: "POST",
    body: {},
  });
}

export function revealSecretRequest(requestId: string): Promise<SecretRevealResponse> {
  return secretFetch<SecretRevealResponse>(`secret-requests/${encodeURIComponent(requestId)}/reveal`, {
    method: "POST",
    body: {},
  });
}

let webClipboardTimer: ReturnType<typeof setTimeout> | undefined;

/** Copies sensitive text using platform protection when available, clearing after 30s best-effort. */
export async function copySensitive(text: string): Promise<void> {
  if (desktop?.copySensitive) {
    await desktop.copySensitive(text);
    return;
  }
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text);
    if (webClipboardTimer) clearTimeout(webClipboardTimer);
    webClipboardTimer = setTimeout(() => {
      webClipboardTimer = undefined;
      void navigator.clipboard?.readText?.().then((current) => {
        if (current === text) return navigator.clipboard.writeText("");
      }).catch(() => { /* Clipboard read permission may be unavailable in web browsers. */ });
    }, 30_000);
  }
}

let revealProtectionCount = 0;

/** Reference-counted screenshot/recording protection while any reveal card is showing plaintext. */
export function setRevealProtection(on: boolean): void {
  if (on) {
    revealProtectionCount++;
    if (revealProtectionCount === 1) {
      void desktop?.setContentProtection?.(true)?.catch?.(() => {});
    }
    return;
  }
  if (revealProtectionCount > 0) {
    revealProtectionCount--;
    if (revealProtectionCount === 0) {
      void desktop?.setContentProtection?.(false)?.catch?.(() => {});
    }
  }
}

export function resetRevealProtectionForTests(): void {
  revealProtectionCount = 0;
}
