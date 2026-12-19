import { existsSync, readFileSync, readdirSync } from "node:fs";
import path from "node:path";

const BUFFERED_BODY_MAX_BYTES = 4 * 1024 * 1024;
const HOP_BY_HOP_HEADERS = ["host", "connection", "keep-alive", "transfer-encoding", "upgrade"];

function shouldBufferRequestBody(request) {
  if (request.method === "GET" || request.method === "HEAD" || request.body === null) return false;
  const contentType = (request.headers.get("content-type") || "").toLowerCase();
  const rawLength = request.headers.get("content-length");
  const declaredLength = rawLength !== null && rawLength.trim() !== "" ? Number(rawLength) : NaN;
  if (Number.isFinite(declaredLength)) return declaredLength >= 0 && declaredLength <= BUFFERED_BODY_MAX_BYTES;
  return contentType.includes("application/json")
    || contentType.includes("application/x-www-form-urlencoded")
    || contentType.startsWith("text/");
}

function forwardedCredentials(request, sameOrigin) {
  if (request.credentials === "omit") return "omit";
  if (sameOrigin) return "include";
  return request.credentials === "include" ? "include" : "omit";
}

function wrapEventStreamResponse(upstream, controller, cleanup) {
  const reader = upstream.body.getReader();
  let closed = false;
  const finish = () => {
    if (closed) return;
    closed = true;
    cleanup();
  };
  const stream = new ReadableStream({
    async pull(streamController) {
      try {
        const { done, value } = await reader.read();
        if (done) {
          finish();
          streamController.close();
          return;
        }
        streamController.enqueue(value);
      } catch (error) {
        finish();
        if (controller.signal.aborted) {
          try { streamController.close(); } catch { /* stream already closed */ }
          return;
        }
        streamController.error(error);
      }
    },
    cancel(reason) {
      finish();
      controller.abort(reason);
      return reader.cancel(reason).catch(() => {});
    },
  });
  const headers = new Headers(upstream.headers);
  headers.delete("content-encoding");
  headers.delete("content-length");
  return new Response(stream, {
    status: upstream.status,
    statusText: upstream.statusText,
    headers,
  });
}

/**
 * Forwards an intercepted HTTP(S) request through Chromium's native network stack
 * (`bypassCustomProtocolHandlers: true`) without Electron's two protocol-bridge traps:
 * 1. Small/JSON bodies are materialized into a fixed-length Uint8Array so POST/PUT/PATCH
 *    requests send a concrete Content-Length instead of a chunked ReadableStream upload.
 * 2. Incoming AbortSignal and SSE (`text/event-stream`) stream cancellation explicitly abort
 *    the upstream fetch so closed EventSource / timed-out requests free sockets immediately.
 */
export async function forwardSessionRequest(session, request, getOrigin) {
  const controller = new AbortController();
  const incomingSignal = request.signal;
  const onAbort = () => controller.abort(incomingSignal?.reason);
  let cleaned = false;
  const cleanup = () => {
    if (cleaned) return;
    cleaned = true;
    incomingSignal?.removeEventListener("abort", onAbort);
  };
  if (incomingSignal) {
    if (incomingSignal.aborted) controller.abort(incomingSignal.reason);
    else incomingSignal.addEventListener("abort", onAbort, { once: true });
  }
  try {
    let upstream;
    if (shouldBufferRequestBody(request)) {
      let sameOrigin = false;
      try {
        const origin = getOrigin?.();
        sameOrigin = Boolean(origin && new URL(request.url).origin === origin);
      } catch { /* fall through with sameOrigin = false */ }
      const body = new Uint8Array(await request.arrayBuffer());
      const headers = new Headers(request.headers);
      for (const name of HOP_BY_HOP_HEADERS) headers.delete(name);
      headers.delete("content-length");
      upstream = await session.fetch(request.url, {
        method: request.method,
        headers,
        body,
        credentials: forwardedCredentials(request, sameOrigin),
        ...(request.redirect ? { redirect: request.redirect } : {}),
        signal: controller.signal,
        bypassCustomProtocolHandlers: true,
      });
    } else {
      upstream = await session.fetch(request, {
        signal: controller.signal,
        bypassCustomProtocolHandlers: true,
      });
    }
    const contentType = upstream.headers.get("content-type")?.toLowerCase() ?? "";
    const isEventStream = contentType.includes("text/event-stream");
    const nullBody = upstream.status === 204 || upstream.status === 205 || upstream.status === 304;
    if (isEventStream && upstream.body && !nullBody) {
      return wrapEventStreamResponse(upstream, controller, cleanup);
    }
    return upstream;
  } catch (error) {
    cleanup();
    throw error;
  }
}

// Optional local-only UI package. Normal thin-client releases omit this folder.
// Keep the original Core origin and session: only static assets are overridden.
export function installLocalUi(session, directory, getOrigin, onExtraRequest) {
  if (!existsSync(path.join(directory, "index.html"))) return false;
  const types = { ".html": "text/html; charset=utf-8", ".js": "text/javascript; charset=utf-8", ".mjs": "text/javascript; charset=utf-8", ".css": "text/css; charset=utf-8", ".svg": "image/svg+xml", ".png": "image/png", ".webp": "image/webp", ".txt": "text/plain; charset=utf-8" };
  const files = new Map();
  function collect(folder, prefix = "") {
    for (const item of readdirSync(folder, { withFileTypes: true })) {
      const relative = prefix + item.name;
      if (item.isDirectory() && ["assets", "companions", "companions/plush"].includes(relative)) collect(path.join(folder, item.name), relative + "/");
      else if (item.isFile() && (relative.startsWith("assets/") || relative.startsWith("companions/plush/") || ["index.html", "personal.html", "html-preview.html"].includes(relative))) {
        const type = types[path.extname(item.name)];
        if (!type) continue;
        let body = readFileSync(path.join(folder, item.name));
        const preview = relative === "html-preview.html";
        if (item.name.endsWith(".html") && !preview) body = Buffer.from(body.toString("utf8").replace("</head>", '<meta name="nexbot-ui-source" content="local"></head>'));
        files.set("/" + relative, { body, type, preview });
      }
    }
  }
  collect(directory);
  files.set("/", files.get("/index.html"));
  const handler = (request) => {
    const extra = onExtraRequest?.(request);
    if (extra) return extra;
    let url;
    try { url = new URL(request.url); } catch { return forwardSessionRequest(session, request, getOrigin); }
    const file = (request.method === "GET" || request.method === "HEAD") && url.origin === getOrigin() ? files.get(url.pathname) : undefined;
    if (file) {
      return new Response(request.method === "HEAD" ? null : file.body, {
        headers: {
          "Content-Type": file.type,
          "Content-Length": String(file.body.byteLength),
          "Cache-Control": "no-store",
          "X-Content-Type-Options": "nosniff",
          ...(file.preview ? { "Content-Security-Policy": "sandbox allow-scripts; frame-ancestors 'self'" } : {}),
        },
      });
    }
    return forwardSessionRequest(session, request, getOrigin);
  };
  session.protocol.handle("https", handler);
  session.protocol.handle("http", handler);
  return true;
}
