import { existsSync, readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { cliRequestTimeoutMs } from "../shared/cli-request-timeouts.mjs";

const BUFFERED_BODY_MAX_BYTES = 4 * 1024 * 1024;
const REQUEST_HEADER = "x-nex-cli-request";
const inFlight = new Map();
const earlyCancellations = new Map();

function requestKey(token, origin) {
  return origin && typeof token === "string" && /^[0-9a-f-]{36}$/i.test(token) ? origin + "/" + token : undefined;
}

// IPC and protocol dispatch travel on different queues. A fast navigation may cancel
// before the request reaches the handler. Bound these short-lived tombstones.
export function cancelCliRequest(token, origin) {
  const key = requestKey(token, origin);
  if (!key) return;
  const controller = inFlight.get(key);
  if (controller) controller.abort();
  else {
    if (earlyCancellations.size >= 256) earlyCancellations.delete(earlyCancellations.keys().next().value);
    earlyCancellations.set(key, Date.now() + 10_000);
  }
}

function shouldBufferRequestBody(request) {
  if (!request.body || request.method === "GET" || request.method === "HEAD") return false;
  const length = request.headers.get("content-length");
  if (length && /^\d+$/.test(length)) return Number(length) <= BUFFERED_BODY_MAX_BYTES;
  const mime = request.headers.get("content-type")?.split(";")[0].trim().toLowerCase();
  return mime === "application/json" || mime === "application/x-www-form-urlencoded" || mime?.startsWith("text/");
}

// Count actual bytes even with a missing or incorrect Content-Length. If the upload
// crosses the cap, replay the prefix once and let network backpressure drive the rest.
async function boundedBody(body, signal) {
  const reader = body.getReader();
  const cancel = () => { void reader.cancel(signal.reason).catch(() => {}); };
  signal.addEventListener("abort", cancel, { once: true });
  let buffer = new Uint8Array(0);
  let size = 0;
  let streaming = false;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      signal.throwIfAborted();
      if (done) return buffer.subarray(0, size);
      const total = size + value.byteLength;
      if (total > BUFFERED_BODY_MAX_BYTES) {
        streaming = true;
        return new ReadableStream({
          start(stream) {
            if (size) stream.enqueue(buffer.subarray(0, size));
            stream.enqueue(value);
          },
          async pull(stream) {
            const chunk = await reader.read();
            if (chunk.done) {
              signal.removeEventListener("abort", cancel);
              stream.close();
            } else stream.enqueue(chunk.value);
          },
          cancel(reason) {
            signal.removeEventListener("abort", cancel);
            return reader.cancel(reason);
          },
        });
      }
      if (total > buffer.length) {
        const next = new Uint8Array(Math.min(BUFFERED_BODY_MAX_BYTES, Math.max(total, buffer.length * 2)));
        next.set(buffer);
        buffer = next;
      }
      buffer.set(value, size);
      size = total;
    }
  } finally {
    if (!streaming) signal.removeEventListener("abort", cancel);
  }
}

function referrerOrigin(request) {
  const value = request.referrer || request.headers.get("referer");
  if (!value || value === "about:client") return undefined;
  try {
    const parsed = new URL(value);
    return parsed.origin && parsed.origin !== "null" ? parsed.origin : undefined;
  } catch {
    return undefined;
  }
}

function forwardedCredentials(request, target, core) {
  if (request.credentials !== "same-origin") return request.credentials;
  const source = request.headers.get("origin");
  const ref = referrerOrigin(request);
  const site = request.headers.get("sec-fetch-site");
  if (
    target !== core
    || (source && source !== target)
    || (ref && ref !== target)
    || (site && site !== "same-origin" && site !== "none")
  ) return "omit";
  if (source || ref) return "same-origin";
  // Electron's protocol.handle omits Origin and Sec-Fetch-Site headers from Request
  // while exposing request.referrer for same-origin app requests. Never promote a write
  // from an unknown or opaque initiator (such as a sandboxed iframe) just because it targets Core.
  if (site === "same-origin" || request.method === "GET" || request.method === "HEAD") return "same-origin";
  return "omit";
}

function forwardResponse(upstream, controller, cleanup, isEventStream) {
  const reader = upstream.body.getReader();
  const abort = () => { void reader.cancel(controller.signal.reason).catch(() => {}); };
  controller.signal.addEventListener("abort", abort, { once: true });
  const finish = () => {
    controller.signal.removeEventListener("abort", abort);
    cleanup();
  };
  const stream = new ReadableStream({
    async pull(output) {
      try {
        const { done, value } = await reader.read();
        controller.signal.throwIfAborted();
        if (done) {
          finish();
          output.close();
        } else output.enqueue(value);
      } catch (error) {
        finish();
        output.error(error);
      }
    },
    cancel(reason) {
      finish();
      controller.abort(reason);
      return reader.cancel(reason).catch(() => {});
    },
  });
  const headers = new Headers(upstream.headers);
  if (isEventStream) {
    headers.delete("content-encoding");
    headers.delete("content-length");
  }
  return new Response(stream, { status: upstream.status, statusText: upstream.statusText, headers });
}

export async function forwardSessionRequest(session, request, getOrigin) {
  const url = new URL(request.url);
  const core = getOrigin?.();
  const cli = url.origin === core && /^\/api\/cli-agents(?:\/|$)/.test(url.pathname);
  const headers = new Headers(request.headers);
  const key = cli && requestKey(headers.get(REQUEST_HEADER), core);
  headers.delete(REQUEST_HEADER);
  const controller = new AbortController();
  const { signal } = controller;
  const onAbort = () => controller.abort(request.signal.reason);
  request.signal.throwIfAborted();
  if (key) {
    if (inFlight.has(key)) throw new Error("Duplicate request token");
    const expiry = earlyCancellations.get(key);
    earlyCancellations.delete(key);
    if (expiry > Date.now()) throw new DOMException("Cancelled", "AbortError");
    inFlight.set(key, controller);
  }
  request.signal.addEventListener("abort", onAbort, { once: true });
  const route = url.pathname.slice("/api/cli-agents".length);
  const timeout = cli ? (route.startsWith("/images/") ? 120_000 : cliRequestTimeoutMs(route)) + 5_000 : 330_000;
  const timer = setTimeout(() => controller.abort(), timeout);
  const cleanup = () => {
    clearTimeout(timer);
    if (key) inFlight.delete(key);
    request.signal.removeEventListener("abort", onAbort);
  };
  signal.addEventListener("abort", cleanup, { once: true });
  try {
    const credentials = forwardedCredentials(request, url.origin, core);
    if (credentials === "omit") headers.delete("cookie");
    const init = { headers, credentials, signal, bypassCustomProtocolHandlers: true };
    let input = request;
    if (shouldBufferRequestBody(request)) {
      const body = await boundedBody(request.body, signal);
      for (const name of ["host", "connection", "keep-alive", "transfer-encoding", "upgrade", "content-length"]) headers.delete(name);
      input = request.url;
      Object.assign(init, { method: request.method, body, redirect: request.redirect, duplex: "half" });
    }
    signal.throwIfAborted();
    const upstream = await session.fetch(input, init);
    signal.throwIfAborted();
    const events = upstream.headers.get("content-type")?.toLowerCase().includes("text/event-stream");
    // Bound the handshake but never put a fixed lifetime on an established EventSource.
    if (events) clearTimeout(timer);
    if (upstream.body && (events || (cli && (key || upstream.headers.get("content-type")?.includes("application/json"))))) return forwardResponse(upstream, controller, cleanup, events);
    cleanup();
    return upstream;
  } catch (error) {
    controller.abort();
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
      if (item.isDirectory() && ["assets", "brand", "companions", "companions/plush"].includes(relative)) collect(path.join(folder, item.name), relative + "/");
      else if (item.isFile() && (relative.startsWith("assets/") || relative.startsWith("brand/") || relative.startsWith("companions/plush/") || ["index.html", "personal.html", "html-preview.html"].includes(relative))) {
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
    const url = new URL(request.url);
    const file = (request.method === "GET" || request.method === "HEAD") && url.origin === getOrigin() ? files.get(url.pathname) : undefined;
    if (file) {
      return new Response(request.method === "HEAD" ? null : file.body, {
        headers: {
          "Content-Type": file.type,
          "Content-Length": String(file.body.byteLength),
          "Cache-Control": "no-store",
          "X-Content-Type-Options": "nosniff",
          "Referrer-Policy": file.preview ? "no-referrer" : "same-origin",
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
