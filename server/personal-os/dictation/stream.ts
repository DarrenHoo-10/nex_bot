import type { IncomingMessage } from "node:http";
import type { Duplex } from "node:stream";
import { WebSocket, WebSocketServer } from "ws";
import { DICTATION_MAX_MS, DICTATION_SAMPLE_RATE, DICTATION_VERSION, type DictationErrorCode, type DictationEvent } from "../../../shared/dictation.ts";
import { refuseUpgrade, socketCredentials, type OwnerSocketAccess } from "../owner-socket.ts";
import type { DictationProvider, RecognitionSession } from "./provider.ts";

const FRAME_LIMIT = 32 * 1024;
const AUDIO_LIMIT = DICTATION_SAMPLE_RATE * 2 * DICTATION_MAX_MS / 1000;
const IDLE_TIMEOUT = 15_000;
const FINAL_TIMEOUT = 8_000;

export interface DictationConcurrencyLimit {
  active: number;
  max: number;
}

export interface DictationStreamLimits {
  maxPerWorkspace?: number;
  globalLimit?: DictationConcurrencyLimit;
}

interface DictationAccess extends Pick<OwnerSocketAccess, "hostAllowed" | "originFor"> {
  session(token: string): { ok: true; sessionId: string; expiresAt: number } | { ok: false; status: 401 | 403 };
}

export class DictationStream {
  private readonly server = new WebSocketServer({ noServer: true, maxPayload: FRAME_LIMIT, perMessageDeflate: false });
  private readonly sessions = new Map<WebSocket, { id: string; end: (code?: DictationErrorCode) => void }>();
  private pendingUpgrades = 0;
  private closed = false;
  constructor(
    private readonly access: DictationAccess,
    readonly provider?: DictationProvider,
    private readonly limits?: DictationStreamLimits,
  ) {}

  readonly handleUpgrade = (request: IncomingMessage, socket: Duplex, head: Buffer) => {
    socket.on("error", () => socket.destroy());
    try {
      if (this.closed || socket.destroyed) return refuseUpgrade(socket, 503);
      const credentials = socketCredentials(request, this.access);
      if (!credentials.ok) return refuseUpgrade(socket, credentials.status);
      const session = this.access.session(credentials.token);
      if (!session.ok) return refuseUpgrade(socket, session.status);
      const maxPerWorkspace = this.limits?.maxPerWorkspace ?? 4;
      const globalLimit = this.limits?.globalLimit;
      if (this.sessions.size + this.pendingUpgrades >= maxPerWorkspace) return refuseUpgrade(socket, 429);
      if (globalLimit && globalLimit.active >= globalLimit.max) return refuseUpgrade(socket, 429);
      this.pendingUpgrades++;
      if (globalLimit) globalLimit.active++;
      let handedOff = false;
      try {
        this.server.handleUpgrade(request, socket, head, ws => {
          handedOff = true;
          this.pendingUpgrades--;
          this.attach(ws, session.sessionId, session.expiresAt, Boolean(globalLimit));
        });
      } catch (error) {
        if (!handedOff) {
          this.pendingUpgrades--;
          if (globalLimit) globalLimit.active = Math.max(0, globalLimit.active - 1);
        }
        throw error;
      }
    } catch { refuseUpgrade(socket, 503); }
  };

  private attach(ws: WebSocket, id: string, expiresAt: number, countedGlobal: boolean) {
    let phase: "new" | "starting" | "listening" | "finishing" | "closed" = "new";
    let upstream: RecognitionSession | undefined;
    let received = 0;
    let reachedLimit = false;
    let deadline: NodeJS.Timeout | undefined;
    const send = (event: DictationEvent) => {
      if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(event));
    };
    const end = (code?: DictationErrorCode) => {
      if (phase === "closed") return;
      phase = "closed";
      if (countedGlobal && this.limits?.globalLimit) {
        this.limits.globalLimit.active = Math.max(0, this.limits.globalLimit.active - 1);
      }
      clearTimeout(deadline);
      clearTimeout(idle);
      clearTimeout(expiry);
      this.sessions.delete(ws);
      try { upstream?.close(); } catch { /* Still release the client if the provider failed during teardown. */ }
      if (code) send({ type: "error", code });
      ws.close();
    };
    let idle = setTimeout(() => end("timeout"), IDLE_TIMEOUT).unref();
    // Logout/revocation closes the stream by session ID. Only a session that could expire during
    // this utterance needs a timer, even when the workspace login is good for several months.
    const remaining = expiresAt - Date.now();
    const expiry = remaining <= IDLE_TIMEOUT + DICTATION_MAX_MS + FINAL_TIMEOUT
      ? setTimeout(() => end("unauthorized"), remaining).unref() : undefined;
    const finish = () => {
      phase = "finishing";
      clearTimeout(deadline);
      clearTimeout(idle);
      if (!received) {
        send({ type: "transcript", text: "", final: true });
        return end();
      }
      idle = setTimeout(() => end("timeout"), FINAL_TIMEOUT).unref();
      upstream!.finish();
    };
    const finishAtLimit = () => {
      if (phase !== "listening") return;
      reachedLimit = true;
      try { finish(); } catch { end("failed"); }
    };
    this.sessions.set(ws, { id, end });
    ws.on("close", () => end());
    ws.on("error", () => end());
    ws.on("message", (data, binary) => {
      if (phase === "closed") return;
      try {
        if (binary) {
          // Frames already in flight at the five-minute cutoff must not discard the final result.
          if (reachedLimit && phase === "finishing") return;
          if (!Buffer.isBuffer(data) || phase !== "listening" || !data.length || data.length % 2) return end("invalid");
          const accepted = data.subarray(0, AUDIO_LIMIT - received);
          received += accepted.length;
          idle.refresh();
          upstream!.write(accepted);
          if (received === AUDIO_LIMIT) finishAtLimit();
          return;
        }
        if (!Buffer.isBuffer(data) || data.length > 256) return end("invalid");
        let message;
        try { message = JSON.parse(data.toString()); } catch { return end("invalid"); }
        if (message?.type === "cancel") return end();
        if (message?.type === "start" && message.version === DICTATION_VERSION && phase === "new") {
          if (!this.provider) return end("unavailable");
          phase = "starting";
          const opened = this.provider.open({
            ready: () => {
              if (phase !== "starting") return;
              phase = "listening";
              idle.refresh();
              deadline = setTimeout(finishAtLimit, DICTATION_MAX_MS).unref();
              send({ type: "ready" });
            },
            transcript: (text, final) => {
              if (phase !== "listening" && phase !== "finishing") return;
              send({ type: "transcript", text, final });
              if (final) end();
            },
            failed: () => end("failed"),
          });
          upstream = opened;
          if (!this.sessions.has(ws)) opened.close();
          return;
        }
        if (message?.type === "stop") {
          if (phase === "listening") return finish();
          if (reachedLimit && phase === "finishing") return;
        }
        end("invalid");
      } catch { end("failed"); }
    });
  }

  closeSession(id: string) {
    for (const session of this.sessions.values()) if (session.id === id) session.end("unauthorized");
  }
  close() {
    this.closed = true;
    for (const session of this.sessions.values()) session.end();
    this.server.close();
  }
}
