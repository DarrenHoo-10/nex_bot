// Temporary public preview of the web UI, for checking styles on a phone or another computer.
// Runs the design preview (`pnpm dev:ui`: disposable Core, fake model, simulated Agent sessions,
// Vite hot updates) on a random loopback port, puts an access gate in front of it and publishes
// only the gate through a Cloudflare quick tunnel. Requests without the cookie set by the printed
// link get 401, so neither the dev server nor the fixture APIs are reachable without it.
// Quick tunnels buffer Server-Sent Events, so pages get preview-remote-events.js, which carries
// /api/ event streams over a WebSocket instead. WebSockets are relayed with keep-alive pings,
// because Vite reloads the page whenever its hot-update socket drops.
// Every run gets a new link key, and with a quick tunnel a new address. Ctrl+C stops everything and
// removes the fixture data.
// Usage: pnpm dev:remote
// Relay mode, for a closer edge than the quick tunnel's: an HTTPS site on a server you run proxies to
// 127.0.0.1:<remote-port> there, which an SSH reverse tunnel from this machine connects to the gate.
//   pnpm dev:remote --host=preview.example.com --ssh=user@server [--ssh-key=~/.ssh/key] [--remote-port=18599]
import { spawn } from "node:child_process";
import { createHash, randomBytes, timingSafeEqual } from "node:crypto";
import fs, { readFileSync } from "node:fs";
import { Agent, STATUS_CODES, createServer, request as forward } from "node:http";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import { WebSocket, WebSocketServer } from "ws";
import { prepareCloudflared, targetForCurrentHost } from "./prepare-cloudflared.mjs";

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const ACCESS_COOKIE = "nex-preview-access";
const EVENTS_PATH = "/__preview/events";
const eventsScript = readFileSync(path.join(repo, "scripts", "preview-remote-events.js"));
const linkKey = randomBytes(24).toString("base64url");
const accessToken = randomBytes(32).toString("base64url");
const digest = (value) => createHash("sha256").update(value).digest();
const matches = (value, secret) => timingSafeEqual(digest(value), digest(secret));
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const plain = { "Cache-Control": "no-store", "X-Robots-Tag": "noindex, nofollow", "Referrer-Policy": "no-referrer" };
const option = (name) => process.argv.find((arg) => arg.startsWith(`--${name}=`))?.slice(name.length + 3);
const relay = option("host") || option("ssh") ? {
  host: option("host") ?? "", ssh: option("ssh") ?? "",
  key: option("ssh-key")?.replace(/^~(?=$|[\\/])/, os.homedir()), port: Number(option("remote-port") ?? 18599),
} : undefined;
if (relay && (!/^[a-z0-9.-]+$/i.test(relay.host) || !/^[\w.-]+@[\w.-]+$/.test(relay.ssh) || !Number.isInteger(relay.port) || relay.port < 1024 || relay.port > 65535)) {
  console.error("Relay mode needs --host=<hostname> and --ssh=<user@server>; --remote-port must be 1024–65535.");
  process.exit(2);
}

let fixture, tunnel, gate, stopping = false;
async function stop(code) {
  if (stopping) return;
  stopping = true;
  tunnel?.kill();
  if (fixture && fixture.exitCode === null) {
    // The fixture removes its own temporary directory on `quit`.
    fixture.stdin.write("quit\n");
    await Promise.race([new Promise((resolve) => fixture.once("exit", resolve)), sleep(8_000)]);
    if (fixture.exitCode === null) fixture.kill();
  }
  gate?.close();
  process.exit(code);
}
process.on("SIGINT", () => void stop(0));
process.on("SIGTERM", () => void stop(0));
// Startup failures stop everything; the pending startup step never resumes.
const halt = async (error) => {
  console.error(error instanceof Error ? error.message : error);
  await stop(1);
  return new Promise(() => {});
};

function waitForLine(child, stream, pattern, label, timeoutMs, other) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${label} did not start within ${timeoutMs / 1000}s`)), timeoutMs);
    child.once("exit", (code) => { clearTimeout(timer); reject(new Error(`${label} exited (${code})`)); });
    readline.createInterface({ input: stream }).on("line", (line) => {
      const match = pattern.exec(line);
      if (match) { clearTimeout(timer); resolve(match); } else other?.(line);
    });
  });
}

let cloudflared = "";
if (!relay) {
  try {
    // Pinned and SHA-256 verified; reused once staged in dist-native/.
    await prepareCloudflared({ current: true });
  } catch (error) {
    console.error(`Could not stage cloudflared: ${error instanceof Error ? error.message : error}`);
    console.error("If GitHub is blocked, retry with NODE_USE_ENV_PROXY=1 and HTTPS_PROXY set for this command.");
    process.exit(1);
  }
  const target = targetForCurrentHost();
  cloudflared = path.join(repo, "dist-native", "cloudflared", target, target.startsWith("win32-") ? "cloudflared.exe" : "cloudflared");
}

// The fixture (Core, Vite and the simulated Agent API) restarts on server-side edits; the gate and
// tunnel stay, so the address and link do not change. The gate signs requests in with the current
// fixture's synthetic session, and open pages reload through Vite's reconnect.
let upstream, designCookie = "", ready = false, restarting = null;
async function startFixture() {
  const child = spawn(process.execPath, ["--experimental-transform-types", "scripts/fixture-native-client.mjs", "--web-dev", "--design", "--port=0"],
    { cwd: repo, stdio: ["pipe", "pipe", "inherit"], windowsHide: true, env: { ...process.env, NEXBOT_PREVIEW_GATE: "1" } });
  fixture = child;
  const [, origin] = await waitForLine(child, child.stdout, /^NexBot · (http:\/\/127\.0\.0\.1:\d+)\/preview$/, "Design preview", 120_000,
    (line) => { if (line.startsWith("DESIGN_COOKIE ")) designCookie = line.slice("DESIGN_COOKIE ".length).trim(); });
  child.on("exit", (code, signal) => {
    if (stopping || restarting || child !== fixture) return;
    console.error(`Design preview stopped (${signal ?? code}).`);
    void stop(1);
  });
  upstream = new URL(origin);
  ready = true;
}
// A change made while a restart is under way needs one more, or the fixture runs half-edited code.
let restartAgain = false;
function restartFixture() {
  if (restarting) { restartAgain = true; return restarting; }
  restarting = (async () => {
    ready = false;
    const old = fixture;
    if (old.exitCode === null) {
      old.stdin.write("quit\n");
      await Promise.race([new Promise((resolve) => old.once("exit", resolve)), sleep(8_000)]);
      if (old.exitCode === null) old.kill();
    }
    await startFixture();
    console.log("Design preview restarted after a server-side change.");
  })().catch(halt).finally(() => {
    restarting = null;
    if (restartAgain) { restartAgain = false; void restartFixture(); }
  });
  return restarting;
}
await startFixture().catch(halt);

let pendingRestart;
const serverSide = (file) => file && /\.(ts|mjs|sql)$/.test(file) && !file.endsWith(".test.ts");
for (const dir of ["server", "shared", "scripts"]) {
  fs.watch(path.join(repo, dir), { recursive: true }, (_event, file) => {
    if (!serverSide(file) || (dir === "scripts" && !/^(fixture-native-client|nexbot-dev-ui|preview-nexagent-team)\.mjs$/.test(file))) return;
    clearTimeout(pendingRestart);
    pendingRestart = setTimeout(() => void restartFixture(), 800);
  });
}

let publicHost = "";
const cookies = (header = "") => header.split(/;\s*/).filter(Boolean);
function authorized(req) {
  const value = cookies(req.headers.cookie).find((item) => item.startsWith(ACCESS_COOKIE + "="));
  return value !== undefined && matches(value.slice(ACCESS_COOKIE.length + 1), accessToken);
}
// 0 when the request may pass. The Origin check keeps cross-site writes out, as Core would.
function refusal(req) {
  if (!publicHost || req.headers.host !== publicHost) return 421;
  if (!authorized(req)) return 401;
  if (req.headers.origin && req.headers.origin !== `https://${publicHost}`) return 403;
  return 0;
}
// Core and the dev server only answer their own loopback address.
function upstreamHeaders(req) {
  const headers = { ...req.headers, host: upstream.host };
  if (headers.origin) headers.origin = upstream.origin;
  const rest = cookies(req.headers.cookie).filter((item) => !item.startsWith(ACCESS_COOKIE + "=") && !item.startsWith("nex-design-"));
  if (designCookie) rest.push(designCookie);
  if (rest.length) headers.cookie = rest.join("; ");
  else delete headers.cookie;
  return headers;
}

const agent = new Agent({ keepAlive: true, maxSockets: 128 });
gate = createServer((req, res) => {
  const url = new URL(req.url ?? "/", "http://gate");
  if (url.pathname === "/__preview/health") { res.writeHead(204, plain).end(); return; }
  const entry = req.method === "GET" && /^\/k\/([\w-]+)(\/agent)?\/?$/.exec(url.pathname);
  if (entry && publicHost && req.headers.host === publicHost && matches(entry[1], linkKey)) {
    res.writeHead(302, { ...plain, Location: entry[2] ? "/preview/agent" : "/preview",
      "Set-Cookie": `${ACCESS_COOKIE}=${accessToken}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=2592000` }).end();
    return;
  }
  const status = refusal(req);
  if (status) {
    res.writeHead(status, { ...plain, "Content-Type": "text/plain; charset=utf-8" }).end(status === 401 ? "预览链接无效或已过期。\n" : "");
    return;
  }
  if (!ready) {
    res.writeHead(503, { ...plain, "Retry-After": "2", "Content-Type": "text/plain; charset=utf-8" }).end("预览正在重启，几秒后自动恢复。\n");
    return;
  }
  if (url.pathname === `${EVENTS_PATH}.js`) {
    res.writeHead(200, { ...plain, "Content-Type": "text/javascript; charset=utf-8" }).end(eventsScript);
    return;
  }
  const proxied = forward({ host: upstream.hostname, port: upstream.port, method: req.method, path: req.url, headers: upstreamHeaders(req), agent }, (up) => {
    // Never let Cloudflare's edge cache a response, so every request passes the gate.
    const headers = { ...up.headers, "cdn-cache-control": "no-store", "x-robots-tag": "noindex, nofollow" };
    delete headers.connection;
    delete headers["keep-alive"];
    if (typeof headers.location === "string" && headers.location.startsWith(upstream.origin)) {
      headers.location = headers.location.slice(upstream.origin.length) || "/";
    }
    const page = req.method === "GET" && String(up.headers["content-type"] ?? "").startsWith("text/html")
      && !up.headers["content-security-policy"] && !up.headers["content-encoding"];
    if (!page) {
      res.writeHead(up.statusCode ?? 502, headers);
      res.flushHeaders();
      up.pipe(res);
      return;
    }
    // The bridge must replace EventSource before any app module runs.
    const chunks = [];
    up.on("data", (chunk) => chunks.push(chunk));
    up.on("end", () => {
      const tag = `<script src="${EVENTS_PATH}.js"></script>`;
      const html = Buffer.concat(chunks).toString("utf8");
      const body = Buffer.from(/<head[^>]*>/i.test(html) ? html.replace(/<head[^>]*>/i, (head) => head + tag) : tag + html);
      for (const name of ["content-length", "transfer-encoding", "etag", "last-modified"]) delete headers[name];
      res.writeHead(up.statusCode ?? 502, { ...headers, "content-length": body.length }).end(body);
    });
  });
  proxied.on("error", () => { if (!res.headersSent) res.writeHead(502, plain); res.end(); });
  res.on("close", () => { if (!res.writableFinished) proxied.destroy(); });
  req.pipe(proxied);
});

const sockets = new WebSocketServer({ noServer: true, perMessageDeflate: false,
  handleProtocols: (protocols) => protocols.values().next().value ?? false });
const closeCode = (code) => (code >= 3000 && code <= 4999) || [1000, 1001, 1003, 1007, 1008, 1009, 1010, 1011, 1012, 1013, 1014].includes(code) ? code : 1011;
gate.on("upgrade", (req, socket, head) => {
  const status = refusal(req) || (ready ? 0 : 503);
  if (status) { socket.end(`HTTP/1.1 ${status} ${STATUS_CODES[status]}\r\nConnection: close\r\n\r\n`); return; }
  sockets.handleUpgrade(req, socket, head, (client) => {
    // Browsers answer pings, which keeps quiet sockets open through the tunnel.
    const ping = setInterval(() => client.ping(), 25_000);
    client.on("close", () => clearInterval(ping));
    if (req.url.split("?")[0] === EVENTS_PATH) relayEvents(client, req);
    else relaySocket(client, req);
  });
});
function relaySocket(client, req) {
  const { cookie } = upstreamHeaders(req);
  const target = new WebSocket(`ws://${upstream.host}${req.url}`, client.protocol ? [client.protocol] : [],
    { headers: { origin: upstream.origin, ...(cookie ? { cookie } : {}) }, perMessageDeflate: false });
  const queued = [];
  client.on("message", (data, isBinary) => {
    if (target.readyState === WebSocket.OPEN) target.send(data, { binary: isBinary });
    else queued.push([data, isBinary]);
  });
  target.on("open", () => { for (const [data, isBinary] of queued.splice(0)) target.send(data, { binary: isBinary }); });
  target.on("message", (data, isBinary) => { if (client.readyState === WebSocket.OPEN) client.send(data, { binary: isBinary }); });
  target.on("close", (code, reason) => client.close(closeCode(code), reason));
  target.on("error", () => client.close(1011));
  client.on("close", (code, reason) => {
    if (target.readyState === WebSocket.OPEN) target.close(closeCode(code), reason);
    else target.terminate();
  });
  client.on("error", () => target.terminate());
}
// Carries one /api/ event stream as JSON frames for preview-remote-events.js.
function relayEvents(client, req) {
  const query = new URL(req.url, "http://gate").searchParams;
  const target = query.get("path") ?? "";
  if (!target.startsWith("/api/")) { client.close(1008); return; }
  const { cookie } = upstreamHeaders(req);
  const lastEventId = query.get("lastEventId");
  const stream = forward({ host: upstream.hostname, port: upstream.port, path: target, agent: false, headers: {
    host: upstream.host, accept: "text/event-stream", ...(cookie ? { cookie } : {}), ...(lastEventId ? { "last-event-id": lastEventId } : {}),
  } }, (res) => {
    if (res.statusCode !== 200 || !String(res.headers["content-type"] ?? "").startsWith("text/event-stream")) {
      res.resume();
      client.send(JSON.stringify({ type: "fail", status: res.statusCode }));
      client.close(1000);
      return;
    }
    client.send(JSON.stringify({ type: "open" }));
    res.setEncoding("utf8");
    res.on("data", (chunk) => client.send(JSON.stringify({ type: "data", chunk })));
    res.on("end", () => client.close(1000));
  });
  stream.on("error", () => client.close(1011));
  stream.end();
  client.on("close", () => stream.destroy());
}
await new Promise((resolve) => gate.listen(0, "127.0.0.1", resolve));

if (relay) {
  // The relay's address is fixed, so a dropped SSH session just reconnects behind the same link.
  publicHost = relay.host;
  const connect = () => {
    if (stopping) return;
    const child = spawn("ssh", ["-N", "-T", "-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3",
      ...(relay.key ? ["-i", relay.key] : []), "-R", `127.0.0.1:${relay.port}:127.0.0.1:${gate.address().port}`, relay.ssh],
      { cwd: repo, stdio: ["ignore", "ignore", "pipe"], windowsHide: true });
    tunnel = child;
    readline.createInterface({ input: child.stderr }).on("line", (line) => console.error(`ssh: ${line}`));
    child.on("exit", (code, signal) => {
      if (stopping) return;
      console.error(`Relay tunnel dropped (${signal ?? code}); reconnecting in 3s.`);
      setTimeout(connect, 3_000);
    });
  };
  connect();
} else {
  tunnel = spawn(cloudflared, ["tunnel", "--no-autoupdate", "--url", `http://127.0.0.1:${gate.address().port}`],
    { cwd: repo, stdio: ["ignore", "ignore", "pipe"], windowsHide: true });
  const tunnelLog = [];
  const [, host] = await waitForLine(tunnel, tunnel.stderr, /https:\/\/([a-z0-9-]+\.trycloudflare\.com)/, "Cloudflare tunnel", 60_000, (line) => {
    tunnelLog.push(line);
    if (tunnelLog.length > 30) tunnelLog.shift();
    if (/\bERR\b/.test(line)) console.error(line);
  }).catch(halt);
  publicHost = host;
  tunnel.on("exit", (code, signal) => {
    if (!stopping) console.error(`Cloudflare tunnel stopped (${signal ?? code}). Last log lines:\n${tunnelLog.join("\n")}`);
    void stop(1);
  });
}

console.log(`
NexBot remote preview (synthetic data; code edits update the page in place)
  NexBot    https://${publicHost}/k/${linkKey}
  NexAgent  https://${publicHost}/k/${linkKey}/agent
The link grants access to this preview. Ctrl+C stops it.
`);
// A new quick-tunnel hostname can take minutes to resolve; asking too early only caches the miss.
let reachable = false;
for (let attempt = 0; attempt < 40 && !reachable; attempt++) {
  await sleep(attempt ? 5_000 : relay ? 2_000 : 15_000);
  try {
    reachable = (await fetch(`https://${publicHost}/__preview/health`, { signal: AbortSignal.timeout(5_000) })).status === 204;
  } catch { /* not resolvable yet */ }
}
console.log(reachable ? "Public address is reachable." : "Warning: this machine could not reach the public address within 4 minutes.");
