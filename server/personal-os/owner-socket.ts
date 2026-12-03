import type { IncomingMessage } from "node:http";
import type { Duplex } from "node:stream";

export type StreamAuth = { ok: true; sessionId: string } | { ok: false; status: 401 | 403 | 503 };
export interface OwnerSocketAccess {
  hostAllowed(host: string | undefined): boolean;
  originFor(host: string): string;
  authorize(token: string): Promise<StreamAuth>;
}

/** Native clients provide a bearer; a browser cookie is accepted only from this Core's own origin. */
export async function ownerSocketLogin(request: IncomingMessage, access: OwnerSocketAccess) {
  const host = request.headers.host;
  if (!host || !access.hostAllowed(host)) return { ok: false, status: 403 } as const;
  const header = request.headers.authorization;
  const bearer = header?.startsWith("Bearer ") ? header.slice(7) : "";
  const origin = request.headers.origin;
  if (origin !== undefined ? origin !== access.originFor(host) : !bearer) return { ok: false, status: 403 } as const;
  const token = bearer || request.headers.cookie?.split(";").map(part => part.trim()).find(part => part.startsWith("nex="))?.slice(4);
  if (!token || token.length > 200) return { ok: false, status: 401 } as const;
  const auth = await access.authorize(token);
  return auth.ok ? { ...auth, token } : auth;
}

const statusText: Record<number, string> = { 401: "Unauthorized", 403: "Forbidden", 429: "Too Many Requests", 503: "Service Unavailable" };
export function refuseUpgrade(socket: Duplex, status: number) {
  if (!socket.destroyed) socket.end(`HTTP/1.1 ${status} ${statusText[status] ?? "Error"}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`);
}
