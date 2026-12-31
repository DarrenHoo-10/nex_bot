// Lightweight local mock Core for frontend dev (`pnpm dev` / `pnpm dev:ui`),
// preview (`pnpm preview`), and packaged Electron shell smoke checks (`scripts/smoke-shell-login.mjs`).
// Uses only Node built-ins + `ws`; never touches production data or legacy Node Core.
import { createHash, createHmac, randomBytes, randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import path from "node:path";
import { WebSocket, WebSocketServer } from "ws";

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".mjs": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".webp": "image/webp",
  ".woff2": "font/woff2",
  ".ico": "image/x-icon",
};

const hash = (value) => createHash("sha256").update(value).digest("hex");

function readBody(req, maxBytes = 2_000_000) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    req.on("data", (chunk) => {
      size += chunk.length;
      if (size > maxBytes) {
        reject(Object.assign(new Error("Payload too large"), { status: 413 }));
        req.destroy();
        return;
      }
      chunks.push(chunk);
    });
    req.on("end", () => {
      const raw = Buffer.concat(chunks).toString("utf8");
      if (!raw.trim()) { resolve({}); return; }
      try { resolve(JSON.parse(raw)); } catch { reject(Object.assign(new Error("Invalid JSON"), { status: 400 })); }
    });
    req.on("error", reject);
  });
}

function sendJson(res, status, value) {
  const body = JSON.stringify(value);
  res.writeHead(status, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" });
  res.end(body);
}

function bearerToken(req) {
  const auth = req.headers.authorization;
  if (typeof auth === "string" && auth.startsWith("Bearer ")) return auth.slice(7).trim();
  const cookie = req.headers.cookie;
  if (typeof cookie === "string") {
    for (const part of cookie.split(/;\s*/)) {
      if (part.startsWith("nex=")) return decodeURIComponent(part.slice(4));
    }
  }
  return "";
}

function signedIdentityHeaders(secret, method, routePath, rawBody) {
  if (!secret) return {};
  const ip = "127.0.0.1";
  const stamp = String(Math.floor(Date.now() / 1000));
  const sig = createHmac("sha256", secret)
    .update(`nexbot-client-v1\n${method}\n${routePath}\n${ip}\n${stamp}`)
    .digest("base64url");
  const headers = {
    "x-nexbot-client-ip": ip,
    "x-nexbot-client-timestamp": stamp,
    "x-nexbot-client-signature": sig,
  };
  if (rawBody !== undefined) {
    const nonce = randomBytes(24).toString("base64url");
    const bodyHash = hash(rawBody);
    headers["x-nexbot-client-nonce"] = nonce;
    headers["x-nexbot-client-body-signature"] = createHmac("sha256", secret)
      .update(`nexbot-body-v1\n${method}\n${routePath}\n${ip}\n${stamp}\n${nonce}\n${bodyHash}`)
      .digest("base64url");
  }
  return headers;
}

function extractSetCookie(headers, name) {
  const raw = typeof headers.getSetCookie === "function"
    ? headers.getSetCookie()
    : [headers.get("set-cookie")].filter(Boolean);
  for (const line of raw) {
    const first = String(line).split(";", 1)[0];
    if (first.startsWith(`${name}=`)) return first.slice(name.length + 1);
  }
  return "";
}

function createEmptyWorkspace(coreId, ownerId, displayName, email, nicknameRequired = false) {
  return {
    coreId,
    ownerId,
    userProfile: {
      userId: ownerId,
      nickname: displayName || (email ? email.split("@")[0] : "用户"),
      email: email || "",
      nicknameRequired,
      version: 1,
      needsNickname: nicknameRequired,
      quota: { used: 0, limit: 3, remaining: 3 },
      nicknameRemainingThisMonth: 3,
      nicknameResetAt: Date.now() + 30 * 86_400_000,
    },
    bots: [],
    messages: [],
    memories: [],
    routines: [],
    approvals: [],
    tasks: [],
    plans: [],
    connections: [],
    connectionSecrets: {},
    devices: [],
    deviceSecrets: {},
    memorySettings: {
      enabled: 1, memoryModelSource: "custom", organizerBotId: null, organizers: [],
      model: "", modelConnectionId: null, fallbackModel: "", fallbackConnectionId: null,
      version: 1, totalTokens: 0, incomplete: false,
    },
    shelfComposeEnabled: false,
  };
}

export async function createMockCore(options = {}) {
  const dir = options.dir ? path.resolve(options.dir) : undefined;
  const uiDir = options.uiDir ? path.resolve(options.uiDir) : undefined;
  const host = options.host ?? "127.0.0.1";
  const requestedPort = Number(options.port ?? 0);
  const bootstrapToken = options.token ?? "synthetic-bootstrap";
  const fixtureOrigin = options.identity?.fixtureOrigin ?? "";
  const userServiceSecret = options.userServiceSecret;
  const accountWorkspaces = Boolean(options.accountWorkspaces);
  const statePath = dir ? path.join(dir, "mock-core-state.json") : undefined;

  if (dir) mkdirSync(dir, { recursive: true });

  let persisted = {
    coreId: "mock-core-" + randomBytes(6).toString("hex"),
    ownerSubject: null,
    workspaces: {},
    sessions: {},
  };
  if (statePath && existsSync(statePath)) {
    try { persisted = JSON.parse(readFileSync(statePath, "utf8")); } catch { /* fresh state */ }
  }

  const saveState = () => {
    if (!statePath) return;
    writeFileSync(statePath, JSON.stringify(persisted));
  };

  let cursor = 1;
  const bootId = randomUUID();
  const transactions = new Map();
  const sseClients = new Set();
  const cliStreamClients = new Set();
  const dcpSockets = new Map(); // deviceId -> { ws, workspaceId, capabilities }
  const dcpWss = new WebSocketServer({ noServer: true });
  const cliWss = new WebSocketServer({ noServer: true });
  let customRouter = null;

  const ensureWorkspace = (subject, displayName = "合成用户", email = "", nicknameRequired = false) => {
    const key = accountWorkspaces ? subject : "default";
    if (!persisted.workspaces[key]) {
      const wsCoreId = accountWorkspaces ? `ws-${hash(subject).slice(0, 12)}` : persisted.coreId;
      persisted.workspaces[key] = createEmptyWorkspace(wsCoreId, subject, displayName, email, nicknameRequired);
      saveState();
    }
    return { key, ws: persisted.workspaces[key] };
  };

  const defaultWorkspace = () => {
    const first = Object.values(persisted.workspaces)[0];
    if (first) return first;
    return ensureWorkspace(persisted.ownerSubject ?? "synthetic-owner-uid").ws;
  };

  const identityScoped = () => Boolean(userServiceSecret);
  const identityPrefix = () => (identityScoped() ? "/v1/nexbot" : "/v1");
  const identityCookieName = () => (identityScoped() ? "nexbot_session" : "user_session");

  async function callIdentity(method, subPath, bodyObj, extraHeaders = {}, { bodySign = false } = {}) {
    if (!fixtureOrigin) throw Object.assign(new Error("Identity provider not configured"), { status: 503 });
    const routePath = `${identityPrefix()}${subPath}`;
    const rawBody = bodyObj !== undefined ? JSON.stringify(bodyObj) : undefined;
    const headers = {
      ...(rawBody !== undefined ? { "Content-Type": "application/json" } : {}),
      ...signedIdentityHeaders(userServiceSecret, method, routePath, bodySign ? rawBody : undefined),
      ...extraHeaders,
    };
    const res = await fetch(`${fixtureOrigin}${routePath}`, { method, headers, ...(rawBody !== undefined ? { body: rawBody } : {}) });
    const json = await res.json().catch(() => ({}));
    return { status: res.status, ok: res.ok, headers: res.headers, json };
  }

  async function validateSession(token) {
    if (!token) return null;
    if (token === bootstrapToken) {
      const ws = defaultWorkspace();
      return {
        sessionId: "bootstrap-session",
        token,
        subject: ws.ownerId,
        workspaceKey: accountWorkspaces ? ws.ownerId : "default",
        name: "bootstrap",
        createdAt: Date.now(),
        lastSeenAt: Date.now(),
        expiresAt: Date.now() + 86_400_000,
        revokedAt: null,
        isBootstrap: true,
      };
    }
    const rec = persisted.sessions[token];
    if (!rec || rec.revokedAt || rec.expiresAt <= Date.now()) return null;
    if (fixtureOrigin && rec.upstreamCookie) {
      const check = await callIdentity("GET", "/session", undefined, { Cookie: `${rec.upstreamCookieName}=${rec.upstreamCookie}` });
      if (!check.ok) {
        rec.revokedAt = Date.now();
        saveState();
        return null;
      }
    }
    rec.lastSeenAt = Date.now();
    return rec;
  }

  function managedDevicesFor(ws, currentSessionId, sessions) {
    const nowMs = Date.now();
    const out = [];
    for (const dev of ws.devices) {
      if (dev.status !== "bound") continue;
      const online = dcpSockets.has(dev.id);
      out.push({
        id: `device:${dev.id}`,
        kind: "computer",
        activeSessions: 0,
        engines: [],
        deviceId: dev.id,
        sessionId: dev.session_id,
        name: dev.name,
        platform: dev.platform || "windows",
        online,
        isCurrent: dev.session_id === currentSessionId,
        isLocal: dev.session_id === currentSessionId,
        status: dev.status,
        lastSeenAt: online ? nowMs : dev.last_seen_at,
        capabilities: JSON.parse(dev.capabilities_json || "[]"),
      });
    }
    const bound = new Set(out.map((d) => d.sessionId));
    for (const session of sessions) {
      if (bound.has(session.session_id)) continue;
      out.push({
        id: `session:${session.session_id}`,
        kind: "client",
        sessionId: session.session_id,
        name: session.name,
        platform: "web",
        online: nowMs - session.last_seen_at < 90_000,
        isCurrent: session.session_id === currentSessionId,
        lastSeenAt: session.last_seen_at,
        activeSessions: 0,
        engines: [],
      });
    }
    return out;
  }

  function cliDeviceViewsFor(ws) {
    const out = [];
    for (const dev of ws.devices) {
      if (dev.status !== "bound") continue;
      const online = dcpSockets.has(dev.id);
      if (!online) continue;
      out.push({
        id: dev.id,
        name: dev.name,
        platform: dev.platform || "windows",
        online: true,
        engines: ["claude", "codex", "agy", "pi"],
        defaultCwd: process.cwd(),
      });
    }
    return out;
  }

  function broadcastState() {
    cursor += 1;
    const payload = `event: state\ndata: ${JSON.stringify({ cursor, at: Date.now() })}\n\n`;
    for (const res of sseClients) {
      try { res.write(payload); } catch { sseClients.delete(res); }
    }
    for (const client of cliStreamClients) {
      const ws = persisted.workspaces[client.workspaceKey];
      if (!ws || client.socket.readyState !== WebSocket.OPEN) continue;
      client.socket.send(JSON.stringify({ type: "list", devices: cliDeviceViewsFor(ws), sessions: [] }));
      client.socket.send(JSON.stringify({ type: "summary", waiting: 0, running: 0, needsYou: 0 }));
    }
  }

  function statePayloadFor(ws, reqOrigin, botIdParam) {
    const connections = ws.connections.map((c) => ({
      id: c.id,
      name: c.name,
      provider: c.provider,
      endpoint: c.endpoint,
      defaultModel: c.defaultModel,
      enabled: c.enabled !== false,
      isDefault: Boolean(c.isDefault),
      configured: Boolean(ws.connectionSecrets[c.id]?.apiKey),
      version: c.version ?? 1,
      models: c.models ?? null,
      modelsVersion: c.modelsVersion ?? 1,
      options: c.options ?? {},
      names: c.names ?? {},
    }));
    const def = connections.find((c) => c.isDefault) ?? connections[0];
    const onlineDevices = ws.devices.filter((d) => d.status === "bound" && dcpSockets.has(d.id)).map((d) => d.id);
    const messages = botIdParam ? ws.messages.filter((m) => m.bot_id === botIdParam) : ws.messages;
    const modelReady = Boolean(def && def.configured && def.defaultModel);
    return {
      sync: { cursor, privacyEpoch: 1, coreId: persisted.coreId, workspaceCoreId: ws.coreId, bootId, revision: cursor, at: Date.now() },
      config: def ? { provider: def.provider, endpoint: def.endpoint, model: def.defaultModel, configured: def.configured ? 1 : 0 } : undefined,
      connections,
      modelStatusDefault: modelReady ? { ready: true } : { ready: false, reason: def ? (def.configured ? "no_model" : "no_key") : "no_provider", provider: def?.name },
      modelVisibility: def ? { models: def.models, version: def.modelsVersion } : { models: null, version: 0 },
      bots: ws.bots.map((b) => ({
        ...b,
        approval_setting: b.approval_setting ?? "full",
        approval_setting_version: b.approval_setting_version ?? 0,
      })),
      conversations: messages,
      memories: ws.memories,
      delegations: [],
      devices: ws.devices.filter((d) => d.status === "bound"),
      onlineDevices,
      approvals: ws.approvals.filter((a) => a.status === "pending"),
      approvalRules: [],
      tasks: ws.tasks,
      plans: ws.plans,
      routines: ws.routines,
      occurrences: [],
      jobs: [],
      jobHistoryBotIds: [],
      journal: [],
      connectors: [],
      connectorCatalog: [],
      connectorMonitors: [],
      feishu: { apps: [] },
      wecom: { apps: [] },
      cliAgents: { waiting: 0, running: 0, needsYou: 0 },
      workspaceAdmin: true,
      userProfile: ws.userProfile,
      node: { connected: false, hosted: true, computer: false, computerSupported: false, unknownCalls: [] },
      runtime: "mock-core",
      address: reqOrigin,
    };
  }

  function startLoginTransaction(account, name = "Client", clientInstanceId = "") {
    const transactionId = randomUUID();
    const bindingToken = randomBytes(16).toString("hex");
    const stepId = "password";
    transactions.set(transactionId, {
      transactionId,
      bindingToken,
      stepId,
      account: String(account ?? "").trim().toLowerCase(),
      name: String(name || "Client").slice(0, 80),
      clientInstanceId: String(clientInstanceId || ""),
      createdAt: Date.now(),
    });
    return { transactionId, bindingToken, stepId, prompt: { kind: "password" } };
  }

  async function respondLoginTransaction(data) {
    const txn = transactions.get(data.transactionId);
    if (!txn || txn.bindingToken !== data.bindingToken) {
      throw Object.assign(new Error("登录会话已失效，请重试"), { status: 400 });
    }
    const email = txn.account;
    const password = String(data.password ?? "");
    let subject = "synthetic-owner-uid";
    let displayName = "合成用户";
    let upstreamCookie = "";
    let upstreamCsrf = "";
    const upstreamCookieName = identityCookieName();

    if (fixtureOrigin) {
      const res = await callIdentity("POST", "/login", { email, password });
      if (!res.ok) throw Object.assign(new Error("邮箱或密码错误"), { status: 401 });
      subject = String(res.json?.user?.userId || subject);
      displayName = String(res.json?.user?.displayName || displayName);
      upstreamCookie = extractSetCookie(res.headers, upstreamCookieName);
      upstreamCsrf = String(res.json?.csrfToken || "");
    } else if (password !== " synthetic password ") {
      throw Object.assign(new Error("邮箱或密码错误"), { status: 401 });
    }

    if (!accountWorkspaces) {
      if (!persisted.ownerSubject) persisted.ownerSubject = subject;
      else if (persisted.ownerSubject !== subject) {
        throw Object.assign(new Error("此 Core 已绑定其他账号"), { status: 403 });
      }
    }

    transactions.delete(txn.transactionId);
    const { key: workspaceKey, ws } = ensureWorkspace(subject, displayName, email, false);
    const sessionToken = "nex_mock_" + randomBytes(24).toString("hex");
    const sessionId = randomUUID();
    const expiresAt = Date.now() + 30 * 86_400_000;
    persisted.sessions[sessionToken] = {
      sessionId,
      token: sessionToken,
      subject,
      email,
      workspaceKey,
      name: txn.name,
      clientInstanceHash: txn.clientInstanceId ? hash(txn.clientInstanceId) : "",
      createdAt: Date.now(),
      lastSeenAt: Date.now(),
      expiresAt,
      revokedAt: null,
      upstreamCookie,
      upstreamCookieName,
      upstreamCsrf,
    };
    saveState();
    return {
      authenticated: true,
      token: sessionToken,
      sessionId,
      coreId: persisted.coreId,
      workspaceCoreId: ws.coreId,
      expiresAt,
      user: ws.userProfile,
    };
  }

  async function logoutToken(token) {
    const rec = persisted.sessions[token];
    if (!rec) return;
    rec.revokedAt = Date.now();
    if (fixtureOrigin && rec.upstreamCookie && rec.upstreamCsrf) {
      await callIdentity("POST", "/logout", {}, {
        Cookie: `${rec.upstreamCookieName}=${rec.upstreamCookie}`,
        "x-csrf-token": rec.upstreamCsrf,
      }).catch(() => {});
    }
    saveState();
  }

  async function fetchModelsFromEndpoint(endpoint, apiKey) {
    const base = String(endpoint || "").replace(/\/+$/, "");
    const res = await fetch(`${base}/models`, {
      headers: apiKey ? { Authorization: `Bearer ${apiKey}` } : {},
    });
    if (!res.ok) throw Object.assign(new Error(`获取模型列表失败 (${res.status})`), { status: 502 });
    const data = await res.json().catch(() => ({}));
    const list = Array.isArray(data.data) ? data.data : Array.isArray(data.models) ? data.models : [];
    const models = [];
    const names = {};
    for (const item of list) {
      const id = typeof item === "string" ? item : String(item?.id ?? "");
      if (!id) continue;
      models.push(id);
      if (typeof item === "object" && item?.name && item.name !== id) names[id] = String(item.name);
    }
    return { models, hasMore: false, names };
  }

  function serveStaticUi(pathname, res) {
    if (!uiDir || !existsSync(uiDir)) {
      res.writeHead(404).end("UI not built");
      return;
    }
    const clean = pathname === "/" || pathname === "/personal.html" ? "/index.html" : pathname;
    const candidate = path.resolve(uiDir, clean.replace(/^\/+/, ""));
    if (!candidate.startsWith(uiDir) || !existsSync(candidate) || !statSync(candidate).isFile()) {
      const fallback = path.join(uiDir, "index.html");
      if (existsSync(fallback)) {
        res.writeHead(200, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-cache" });
        res.end(readFileSync(fallback));
        return;
      }
      res.writeHead(404).end("Not found");
      return;
    }
    const ext = path.extname(candidate).toLowerCase();
    res.writeHead(200, { "Content-Type": MIME[ext] || "application/octet-stream", "Cache-Control": ext === ".html" ? "no-cache" : "public, max-age=3600" });
    res.end(readFileSync(candidate));
  }

  let origin = "";

  async function handleRequest(req, res) {
    if (customRouter && (await customRouter(req, res))) return;
    const url = new URL(req.url || "/", origin);
    const method = req.method || "GET";

    if (url.pathname === "/health" && method === "GET") {
      sendJson(res, 200, { app: "NexBot", backend: "personal-os", runtime: "mock-core", accountWorkspaces });
      return;
    }

    if (url.pathname === "/api/client/identity" && method === "GET") {
      sendJson(res, 200, {
        version: 1,
        coreId: persisted.coreId,
        mode: "connected",
        loginRequired: true,
        initialized: Boolean(persisted.ownerSubject || accountWorkspaces),
        loginMethods: ["password"],
        provider: { type: "nex-user", name: "Fixture Identity", baseUrl: fixtureOrigin || origin },
      });
      return;
    }

    if (url.pathname === "/api/client/downloads" && method === "GET") {
      sendJson(res, 200, { releasesPage: "https://github.com/DarrenHoo-10/nex_bot/releases" });
      return;
    }

    if (url.pathname === "/api/client/update" && method === "GET") {
      sendJson(res, 200, { available: false, current: url.searchParams.get("version") || "0.0.0", platform: url.searchParams.get("platform") || "windows" });
      return;
    }

    if (url.pathname === "/api/auth/email/continue" && method === "POST") {
      const data = await readBody(req);
      const email = String(data.email ?? "").trim().toLowerCase();
      if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) {
        sendJson(res, 400, { error: "请输入有效的邮箱地址" });
        return;
      }
      if (fixtureOrigin && identityScoped()) {
        const result = await callIdentity("POST", "/email/continue", { email }, {}, { bodySign: true });
        if (!result.ok) { sendJson(res, result.status, result.json); return; }
        sendJson(res, 200, { ...result.json, email });
        return;
      }
      sendJson(res, 200, { status: "login", email });
      return;
    }

    if (url.pathname === "/api/auth/register/code" && method === "POST") {
      const data = await readBody(req);
      const email = String(data.email ?? "").trim().toLowerCase();
      if (fixtureOrigin && identityScoped()) {
        const result = await callIdentity("POST", "/register/code", { email });
        sendJson(res, result.ok ? 202 : result.status, result.json);
        return;
      }
      sendJson(res, 202, { status: "accepted" });
      return;
    }

    if (url.pathname === "/api/auth/register" && method === "POST") {
      const data = await readBody(req);
      const email = String(data.email ?? "").trim().toLowerCase();
      const password = String(data.password ?? "");
      const code = String(data.code ?? "").trim();
      const displayName = typeof data.displayName === "string" && data.displayName.trim() ? data.displayName.trim() : email.split("@")[0];
      if (fixtureOrigin && identityScoped()) {
        const reg = await callIdentity("POST", "/register", { email, displayName, code, password });
        if (!reg.ok) { sendJson(res, reg.status, { error: reg.json?.error || "注册失败" }); return; }
      }
      if (accountWorkspaces) {
        const txn = startLoginTransaction(email, data.name || "Client", data.clientInstanceId || "");
        const session = await respondLoginTransaction({ ...txn, password });
        const ws = persisted.workspaces[session.user.userId];
        if (ws) {
          ws.userProfile.needsNickname = true;
          ws.userProfile.nicknameRequired = true;
          saveState();
        }
        res.setHeader("Set-Cookie", `nex=${encodeURIComponent(session.token)}; HttpOnly; SameSite=Strict; Path=/`);
        sendJson(res, 200, { ...session, status: "registered", autoLoggedIn: true });
        return;
      }
      sendJson(res, 201, { status: "registered", autoLoggedIn: false, email });
      return;
    }

    if (url.pathname === "/api/auth/start" && method === "POST") {
      const data = await readBody(req);
      sendJson(res, 200, startLoginTransaction(data.account, data.name, data.clientInstanceId));
      return;
    }

    if (url.pathname === "/api/auth/respond" && method === "POST") {
      const data = await readBody(req);
      const session = await respondLoginTransaction(data);
      res.setHeader("Set-Cookie", `nex=${encodeURIComponent(session.token)}; HttpOnly; SameSite=Strict; Path=/`);
      sendJson(res, 200, session);
      return;
    }

    if (url.pathname === "/api/session" && method === "POST") {
      const data = await readBody(req);
      const tok = typeof data.token === "string" ? data.token : bearerToken(req);
      const session = await validateSession(tok);
      if (!session) { sendJson(res, 401, { authenticated: false, error: "登录已失效，请重新登录" }); return; }
      const ws = persisted.workspaces[session.workspaceKey] ?? defaultWorkspace();
      res.setHeader("Set-Cookie", `nex=${encodeURIComponent(session.token)}; HttpOnly; SameSite=Strict; Path=/`);
      sendJson(res, 200, {
        authenticated: true,
        sessionId: session.sessionId,
        coreId: persisted.coreId,
        workspaceCoreId: ws.coreId,
        expiresAt: session.expiresAt,
        user: ws.userProfile,
      });
      return;
    }

    if (url.pathname === "/api/auth/status" && method === "GET") {
      const session = await validateSession(bearerToken(req));
      const ws = session ? (persisted.workspaces[session.workspaceKey] ?? defaultWorkspace()) : null;
      sendJson(res, 200, {
        version: 1,
        coreId: persisted.coreId,
        mode: "connected",
        loginRequired: true,
        initialized: Boolean(persisted.ownerSubject || accountWorkspaces),
        authenticated: Boolean(session),
        ...(session && ws ? { sessionId: session.sessionId, expiresAt: session.expiresAt, user: ws.userProfile } : {}),
      });
      return;
    }

    if (url.pathname === "/api/auth/logout" && method === "POST") {
      await logoutToken(bearerToken(req));
      res.setHeader("Set-Cookie", "nex=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0");
      broadcastState();
      sendJson(res, 200, { ok: true });
      return;
    }

    if (!url.pathname.startsWith("/api/")) {
      serveStaticUi(url.pathname, res);
      return;
    }

    const session = await validateSession(bearerToken(req));
    if (!session) {
      sendJson(res, 401, { error: "登录已失效，请重新登录" });
      return;
    }
    const ws = persisted.workspaces[session.workspaceKey] ?? defaultWorkspace();

    if (url.pathname === "/api/auth/refresh" && method === "POST") {
      session.expiresAt = Date.now() + 30 * 86_400_000;
      saveState();
      sendJson(res, 200, { token: session.token, sessionId: session.sessionId, coreId: persisted.coreId, expiresAt: session.expiresAt });
      return;
    }

    if (url.pathname === "/api/events" && method === "GET") {
      res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-cache", Connection: "keep-alive" });
      res.write(`event: state\ndata: ${JSON.stringify({ cursor, at: Date.now() })}\n\n`);
      sseClients.add(res);
      req.on("close", () => sseClients.delete(res));
      return;
    }

    if (url.pathname === "/api/state" && method === "GET") {
      const botId = url.searchParams.get("botId") || url.searchParams.get("bot") || undefined;
      sendJson(res, 200, statePayloadFor(ws, origin, botId));
      return;
    }

    if (url.pathname === "/api/user/profile" && method === "GET") {
      sendJson(res, 200, ws.userProfile);
      return;
    }

    if (url.pathname === "/api/user/nickname" && method === "POST") {
      const data = await readBody(req);
      const nick = String(data.nickname ?? "").trim();
      if (!nick) { sendJson(res, 400, { error: "请输入昵称" }); return; }
      ws.userProfile.nickname = nick;
      ws.userProfile.needsNickname = false;
      ws.userProfile.version++;
      ws.userProfile.nicknameRequired = false;
      saveState();
      broadcastState();
      sendJson(res, 200, ws.userProfile);
      return;
    }

    if (url.pathname === "/api/bots" && method === "POST") {
      const data = await readBody(req);
      const id = "bot-" + randomBytes(6).toString("hex");
      ws.bots.push({
        id,
        name: String(data.name || "助手").trim(),
        instructions: String(data.instructions || ""),
        status: "active",
        created_at: Date.now(),
        approval_setting: "full",
        approval_setting_version: 0,
      });
      saveState();
      broadcastState();
      sendJson(res, 200, { id });
      return;
    }

    if (url.pathname === "/api/bots/approval-mode" && method === "POST") {
      const data = await readBody(req);
      const bot = ws.bots.find((b) => b.id === data.id);
      if (bot) {
        bot.approval_setting = String(data.mode || "standard");
        bot.approval_setting_version = Number(bot.approval_setting_version ?? 0) + 1;
        saveState();
        broadcastState();
      }
      sendJson(res, 200, { ok: true });
      return;
    }

    if (url.pathname === "/api/agents/messages" && method === "GET") {
      const botId = url.searchParams.get("botId") || url.searchParams.get("bot");
      const items = botId ? ws.messages.filter((m) => m.bot_id === botId) : ws.messages;
      sendJson(res, 200, { messages: items, hasMore: false });
      return;
    }

    if (url.pathname === "/api/agents/input" && method === "POST") {
      const data = await readBody(req);
      const botId = String(data.botId || ws.bots[0]?.id || "");
      const content = String(data.text || "");
      const nowMs = Date.now();
      ws.messages.push({ id: randomUUID(), bot_id: botId, role: "user", kind: "message", content, created_at: nowMs });
      let replyText = "收到。这是本地开发夹具的模拟回复。";
      const def = ws.connections.find((c) => c.isDefault) ?? ws.connections[0];
      const secret = def ? ws.connectionSecrets[def.id] : undefined;
      if (def?.endpoint) {
        try {
          const upstream = await fetch(`${def.endpoint.replace(/\/+$/, "")}/chat/completions`, {
            method: "POST",
            headers: { "Content-Type": "application/json", ...(secret?.apiKey ? { Authorization: `Bearer ${secret.apiKey}` } : {}) },
            body: JSON.stringify({ model: def.defaultModel || "fixture-model", messages: [{ role: "user", content }], stream: false }),
          });
          if (upstream.ok) {
            const payload = await upstream.json().catch(() => null);
            const textReply = payload?.choices?.[0]?.message?.content;
            if (typeof textReply === "string" && textReply.trim()) replyText = textReply;
          }
        } catch { /* fallback to default mock reply */ }
      }
      ws.messages.push({ id: randomUUID(), bot_id: botId, role: "assistant", kind: "message", content: replyText, created_at: Date.now() + 1 });
      saveState();
      broadcastState();
      sendJson(res, 200, { ok: true, id: randomUUID() });
      return;
    }

    if (url.pathname === "/api/approvals" && method === "POST") {
      const data = await readBody(req);
      const item = ws.approvals.find((a) => a.id === data.id);
      if (item) item.status = data.allow ? "approved" : "rejected";
      saveState();
      broadcastState();
      sendJson(res, 200, { ok: true });
      return;
    }

    if (url.pathname === "/api/config" && method === "POST") {
      const data = await readBody(req);
      const existing = ws.connections.find((c) => c.isDefault) ?? ws.connections[0];
      const id = existing?.id ?? ("conn-" + randomBytes(6).toString("hex"));
      const entry = {
        id,
        name: String(data.name || data.provider || "Default"),
        provider: String(data.provider || "openai"),
        endpoint: String(data.endpoint || ""),
        defaultModel: String(data.model || data.defaultModel || ""),
        enabled: true,
        isDefault: true,
        version: (existing?.version ?? 0) + 1,
        models: existing?.models ?? null,
        modelsVersion: existing?.modelsVersion ?? 1,
        options: existing?.options ?? {},
        names: existing?.names ?? {},
      };
      if (existing) Object.assign(existing, entry);
      else ws.connections.push(entry);
      ws.connectionSecrets[id] = { apiKey: String(data.apiKey ?? ws.connectionSecrets[id]?.apiKey ?? ""), endpoint: entry.endpoint };
      saveState();
      broadcastState();
      sendJson(res, 200, { id });
      return;
    }

    if (url.pathname === "/api/connections/save" && method === "POST") {
      const data = await readBody(req);
      const existing = data.id ? ws.connections.find((c) => c.id === data.id) : undefined;
      const id = existing?.id ?? ("conn-" + randomBytes(6).toString("hex"));
      const endpoint = String(data.endpoint ?? existing?.endpoint ?? "");
      const apiKey = typeof data.apiKey === "string" && data.apiKey.trim()
        ? data.apiKey.trim()
        : (ws.connectionSecrets[id]?.apiKey ?? "");
      let defaultModel = String(data.defaultModel ?? data.model ?? existing?.defaultModel ?? "");
      let names = existing?.names ?? {};
      let discovered = null;
      if (endpoint && apiKey) {
        try {
          const catalog = await fetchModelsFromEndpoint(endpoint, apiKey);
          discovered = catalog.models;
          names = { ...names, ...catalog.names };
          if (!defaultModel && catalog.models.length) defaultModel = catalog.models[0];
        } catch { /* endpoint may be unreachable during draft save */ }
      }
      const isDefault = existing ? Boolean(existing.isDefault) : ws.connections.length === 0;
      const entry = {
        id,
        name: String(data.name ?? existing?.name ?? "Provider"),
        provider: String(data.provider ?? existing?.provider ?? "openai"),
        endpoint,
        defaultModel,
        enabled: true,
        isDefault,
        version: (existing?.version ?? 0) + 1,
        models: existing ? existing.models : discovered,
        modelsVersion: (existing?.modelsVersion ?? 0) + 1,
        options: existing?.options ?? {},
        names,
      };
      if (existing) Object.assign(existing, entry);
      else ws.connections.push(entry);
      ws.connectionSecrets[id] = { apiKey, endpoint };
      saveState();
      broadcastState();
      sendJson(res, 200, { id });
      return;
    }

    if (url.pathname === "/api/connections/default" && method === "POST") {
      const data = await readBody(req);
      for (const c of ws.connections) {
        c.isDefault = c.id === data.id || c.id === data.connectionId;
        if (c.isDefault && typeof data.model === "string" && data.model.trim()) c.defaultModel = data.model.trim();
      }
      saveState();
      broadcastState();
      sendJson(res, 200, { ok: true });
      return;
    }

    if (url.pathname === "/api/connections/remove" && method === "POST") {
      const data = await readBody(req);
      ws.connections = ws.connections.filter((c) => c.id !== data.id);
      delete ws.connectionSecrets[data.id];
      saveState();
      broadcastState();
      sendJson(res, 200, { ok: true });
      return;
    }

    if (url.pathname === "/api/models/list" && method === "POST") {
      const data = await readBody(req);
      const conn = data.connectionId ? ws.connections.find((c) => c.id === data.connectionId) : (ws.connections.find((c) => c.isDefault) ?? ws.connections[0]);
      const saved = conn ? ws.connectionSecrets[conn.id] : undefined;
      const endpoint = data.endpoint || conn?.endpoint || saved?.endpoint || "";
      const apiKey = (typeof data.apiKey === "string" && data.apiKey.trim()) ? data.apiKey.trim() : (saved?.apiKey || "");
      if (!endpoint || !apiKey) { sendJson(res, 400, { error: "请先填写接口地址和 API Key" }); return; }
      const result = await fetchModelsFromEndpoint(endpoint, apiKey);
      if (conn) {
        conn.names = { ...conn.names, ...result.names };
        saveState();
      }
      sendJson(res, 200, result);
      return;
    }

    if (url.pathname === "/api/models/visibility" && method === "POST") {
      const data = await readBody(req);
      const conn = ws.connections.find((c) => c.id === data.connectionId) ?? ws.connections[0];
      if (conn) {
        conn.models = Array.isArray(data.models) ? data.models : null;
        conn.modelsVersion = Number(conn.modelsVersion ?? 0) + 1;
        saveState();
        broadcastState();
        sendJson(res, 200, { models: conn.models, version: conn.modelsVersion });
        return;
      }
      sendJson(res, 200, { models: null, version: 0 });
      return;
    }

    if (url.pathname === "/api/devices" && method === "POST") {
      const data = await readBody(req);
      const name = String(data.name || "本机").slice(0, 80);
      const platform = ["windows", "macos", "linux"].includes(data.platform) ? data.platform : "windows";
      const machineKey = String(data.machineId || session.clientInstanceHash || session.sessionId);
      let dev = ws.devices.find((d) => d.machine_key === machineKey && d.status === "bound");
      const token = "dev_" + randomBytes(24).toString("hex");
      const credentialId = "cred_" + randomBytes(12).toString("hex");
      if (!dev) {
        dev = {
          id: "dev-" + randomBytes(6).toString("hex"),
          name,
          platform,
          status: "bound",
          machine_key: machineKey,
          session_id: session.sessionId,
          credential_id: credentialId,
          capabilities_json: JSON.stringify(["device.read", "device.exec"]),
          created_at: Date.now(),
          last_seen_at: Date.now(),
        };
        ws.devices.push(dev);
      } else {
        dev.name = name;
        dev.session_id = session.sessionId;
        dev.credential_id = credentialId;
        dev.last_seen_at = Date.now();
      }
      ws.deviceSecrets[dev.id] = { tokenHash: hash(token), credentialId };
      saveState();
      broadcastState();
      sendJson(res, 200, { deviceId: dev.id, token, credentialId, coreId: persisted.coreId, workspaceCoreId: ws.coreId });
      return;
    }

    if (url.pathname === "/api/devices/binding") {
      const id = method === "GET" ? url.searchParams.get("id") : (await readBody(req)).id;
      const dev = ws.devices.find((d) => d.id === id);
      if (!dev) {
        sendJson(res, 200, { deviceId: id, status: "not_found", credentialId: null, sessionId: null });
        return;
      }
      sendJson(res, 200, {
        deviceId: dev.id,
        status: dev.status,
        credentialId: dev.status === "bound" ? dev.credential_id : null,
        sessionId: dev.session_id,
        tokenMatchesActive: true,
      });
      return;
    }

    if (url.pathname === "/api/devices/revoke" && method === "POST") {
      const data = await readBody(req);
      const dev = ws.devices.find((d) => d.id === data.id);
      if (dev) {
        dev.status = "revoked";
        dev.credential_id = null;
        const conn = dcpSockets.get(dev.id);
        if (conn) { conn.ws.close(); dcpSockets.delete(dev.id); }
        saveState();
        broadcastState();
      }
      sendJson(res, 200, { revoked: Boolean(dev) });
      return;
    }

    if (url.pathname === "/api/clients" && method === "GET") {
      const nowMs = Date.now();
      const wsSessions = Object.values(persisted.sessions)
        .filter((s) => s.workspaceKey === session.workspaceKey && !s.revokedAt && s.expiresAt > nowMs)
        .map((s) => ({
          session_id: s.sessionId,
          name: s.name,
          created_at: s.createdAt,
          last_seen_at: s.lastSeenAt,
          expires_at: s.expiresAt,
          revoked_at: s.revokedAt,
        }));
      sendJson(res, 200, {
        sessions: wsSessions,
        currentSessionId: session.sessionId,
        maxSessions: 20,
        devices: managedDevicesFor(ws, session.sessionId, wsSessions),
      });
      return;
    }

    if (url.pathname === "/api/clients/revoke" && method === "POST") {
      const data = await readBody(req);
      for (const s of Object.values(persisted.sessions)) {
        if (s.sessionId === data.sessionId) s.revokedAt = Date.now();
      }
      saveState();
      broadcastState();
      sendJson(res, 200, { ok: true });
      return;
    }

    if (url.pathname === "/api/memory/library/reminders" && method === "GET") {
      sendJson(res, 200, {
        enabled: false, botId: "", bots: ws.bots.map(({ id, name }) => ({ id, name })),
        days: [], hour: 9, timeZone: "Asia/Shanghai", version: 1, mutedKinds: [], items: [],
      });
      return;
    }

    if (url.pathname === "/api/memory/summary") {
      sendJson(res, 200, ws.memorySettings);
      return;
    }

    if (url.pathname === "/api/memory/settings" && method === "POST") {
      const data = await readBody(req);
      const next = { ...ws.memorySettings, version: ws.memorySettings.version + 1 };
      if (data.enabled !== undefined) next.enabled = data.enabled ? 1 : 0;
      if (data.organizerBotId !== undefined) next.organizerBotId = data.organizerBotId || null;
      if (data.memoryModelSource !== undefined) next.memoryModelSource = data.memoryModelSource;
      if (next.memoryModelSource !== "platform") {
        for (const [model, connection] of [["model", "modelConnectionId"], ["fallbackModel", "fallbackConnectionId"]]) {
          if (data[model] === undefined) continue;
          next[model] = String(data[model]);
          next[connection] = next[model] ? data[connection] ?? null : null;
        }
      }
      ws.memorySettings = next;
      saveState();
      sendJson(res, 200, ws.memorySettings);
      return;
    }

    if (url.pathname === "/api/memory/library/shelf") {
      sendJson(res, 200, { composeEnabled: ws.shelfComposeEnabled, books: [], counts: { total: 0 } });
      return;
    }

    if (url.pathname === "/api/memory/library/collected") {
      sendJson(res, 200, { items: [], total: 0 });
      return;
    }

    if (url.pathname === "/api/memory" && method === "POST") {
      const data = await readBody(req);
      const item = { id: randomUUID(), bot_id: data.botId, title: String(data.title || ""), content: String(data.content || ""), scope: String(data.scope || "bot"), version: 1, updated_at: Date.now() };
      ws.memories.push(item);
      saveState();
      broadcastState();
      sendJson(res, 200, item);
      return;
    }

    if (url.pathname === "/api/routines" && method === "POST") {
      const data = await readBody(req);
      const item = { id: randomUUID(), bot_id: data.botId, name: String(data.name || ""), prompt: String(data.prompt || ""), enabled: 1, created_at: Date.now() };
      ws.routines.push(item);
      saveState();
      broadcastState();
      sendJson(res, 200, item);
      return;
    }

    if (url.pathname === "/api/cli-agents" && method === "GET") {
      sendJson(res, 200, { devices: cliDeviceViewsFor(ws), sessions: [] });
      return;
    }

    if (url.pathname === "/api/cli-agents/accounts" && method === "GET") {
      sendJson(res, 200, { accounts: [] });
      return;
    }

    if (url.pathname === "/api/cli-agents/auto-approval" && method === "GET") {
      sendJson(res, 200, { enabled: false, version: 0 });
      return;
    }

    if (url.pathname === "/api/groups/list") {
      sendJson(res, 200, { groups: [] });
      return;
    }

    if (url.pathname === "/api/bots/collaborations") {
      sendJson(res, 200, { collaborations: [] });
      return;
    }

    sendJson(res, 200, { ok: true });
  }

  const server = createServer((req, res) => {
    void handleRequest(req, res).catch((err) => {
      if (!res.headersSent) {
        sendJson(res, err?.status || 500, { error: err instanceof Error ? err.message : String(err) });
      }
    });
  });

  function findDeviceByToken(rawToken) {
    const hashed = hash(rawToken);
    for (const [workspaceKey, ws] of Object.entries(persisted.workspaces)) {
      for (const dev of ws.devices) {
        if (dev.status !== "bound") continue;
        if (ws.deviceSecrets[dev.id]?.tokenHash === hashed) return { workspaceKey, ws, dev };
      }
    }
    return null;
  }

  const handleUpgrade = (req, socket, head) => {
    const url = new URL(req.url || "/", origin);
    if (url.pathname === "/dcp/v1/connect") {
      const tok = bearerToken(req);
      const found = findDeviceByToken(tok);
      if (!found) { socket.destroy(); return; }
      dcpWss.handleUpgrade(req, socket, head, (wsConn) => {
        const { workspaceKey, ws, dev } = found;
        const prev = dcpSockets.get(dev.id);
        if (prev && prev.ws !== wsConn) prev.ws.close();
        dcpSockets.set(dev.id, { ws: wsConn, workspaceKey });
        dev.last_seen_at = Date.now();
        // Match the v2 device handshake with one empty page on each lane.
        const syncRoundId = randomUUID(), batchId = randomUUID(), cliBatch = randomUUID();
        let bound = false, deviceDone = false, cliDone = false, synced = false;
        wsConn.on("message", (raw) => {
          try {
            const msg = JSON.parse(raw.toString());
            if (msg.type === "hello" && !bound) {
              bound = true;
              wsConn.send(JSON.stringify({
                type: "bound",
                coreId: persisted.coreId,
                deviceId: dev.id,
                ownerId: ws.ownerId,
                syncProtocol: 2,
                syncRoundId,
              }));
              wsConn.send(JSON.stringify({ type: "reconcile", syncRoundId, batchId, calls: [], hasMore: false }));
              wsConn.send(JSON.stringify({ type: "cli.resync", syncRoundId, batchId: cliBatch, reconcileOps: [], hasMore: false }));
              broadcastState();
            } else if (bound && !synced && msg.syncRoundId === syncRoundId && dcpSockets.get(dev.id)?.ws === wsConn) {
              if (msg.type === "dcp.sync.done" && msg.batchId === batchId) deviceDone = true;
              if (msg.type === "cli.sync.done") cliDone = true;
              if (deviceDone && cliDone) {
                synced = true;
                wsConn.send(JSON.stringify({ type: "synced", syncRoundId }));
              }
            } else if (msg.type === "ping") {
              wsConn.send(JSON.stringify({ type: "pong", ts: msg.ts ?? Date.now() }));
            }
          } catch { /* ignore non-JSON frames */ }
        });
        wsConn.on("close", () => {
          if (dcpSockets.get(dev.id)?.ws === wsConn) {
            dcpSockets.delete(dev.id);
            broadcastState();
          }
        });
      });
      return;
    }

    if (url.pathname === "/api/cli-agents/stream") {
      void validateSession(bearerToken(req)).then((session) => {
        if (!session) { socket.destroy(); return; }
        cliWss.handleUpgrade(req, socket, head, (wsConn) => {
          const entry = { socket: wsConn, workspaceKey: session.workspaceKey };
          cliStreamClients.add(entry);
          const ws = persisted.workspaces[session.workspaceKey] ?? defaultWorkspace();
          wsConn.send(JSON.stringify({ type: "list", devices: cliDeviceViewsFor(ws), sessions: [] }));
          wsConn.send(JSON.stringify({ type: "summary", waiting: 0, running: 0, needsYou: 0 }));
          wsConn.on("message", (raw) => {
            try {
              const msg = JSON.parse(raw.toString());
              if (msg.type === "ping") wsConn.send(JSON.stringify({ type: "pong" }));
            } catch { /* ignore */ }
          });
          wsConn.on("close", () => cliStreamClients.delete(entry));
        });
      }).catch(() => socket.destroy());
      return;
    }

    socket.destroy();
  };

  server.on("upgrade", handleUpgrade);

  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(requestedPort, host, () => {
      server.off("error", reject);
      resolve();
    });
  });
  const addr = server.address();
  origin = `http://${host}:${addr.port}`;

  return {
    origin,
    server,
    handleUpgrade,
    setRequestRouter(fn) { customRouter = fn; },
    changed: broadcastState,
    identity: {
      start: (data) => startLoginTransaction(data.account, data.name, data.clientInstanceId),
      respond: (data) => respondLoginTransaction(data),
      logout: (tok) => logoutToken(tok),
    },
    store: {
      defaultConnection() {
        const ws = defaultWorkspace();
        return ws.connections.find((c) => c.isDefault) ?? ws.connections[0];
      },
      connectionSecret(id) {
        return defaultWorkspace().connectionSecrets[id];
      },
      modelVisibility(id) {
        const conn = defaultWorkspace().connections.find((c) => c.id === id);
        return { models: conn?.models ?? null, version: conn?.modelsVersion ?? 0 };
      },
      saveModelVisibility({ connectionId, models }) {
        const ws = defaultWorkspace();
        const conn = ws.connections.find((c) => c.id === connectionId);
        if (!conn) return { models: null, version: 0 };
        conn.models = Array.isArray(models) ? models : null;
        conn.modelsVersion = Number(conn.modelsVersion ?? 0) + 1;
        saveState();
        return { models: conn.models, version: conn.modelsVersion };
      },
      touchClientSession(sessionId, lastSeenAt) {
        for (const s of Object.values(persisted.sessions)) {
          if (s.sessionId === sessionId) s.lastSeenAt = lastSeenAt;
        }
        saveState();
      },
      seedMessage(botId, role, content) {
        const ws = defaultWorkspace();
        ws.messages.push({ id: randomUUID(), bot_id: botId, role, kind: "message", content, created_at: Date.now() });
        saveState();
      },
      seedMemory(botId, title, content, scope = "bot") {
        const ws = defaultWorkspace();
        ws.memories.push({ id: randomUUID(), bot_id: botId, title, content, scope, version: 1, updated_at: Date.now() });
        saveState();
      },
    },
    async close() {
      for (const res of sseClients) { try { res.end(); } catch { /* ignore */ } }
      sseClients.clear();
      for (const c of cliStreamClients) { try { c.socket.close(); } catch { /* ignore */ } }
      cliStreamClients.clear();
      for (const c of dcpSockets.values()) { try { c.ws.close(); } catch { /* ignore */ } }
      dcpSockets.clear();
      await new Promise((resolve) => { server.close(() => resolve()); server.closeAllConnections(); });
    },
  };
}
