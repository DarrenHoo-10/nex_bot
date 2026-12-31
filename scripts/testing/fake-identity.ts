import { createServer } from "node:http";
import { createHash, createHmac, randomBytes, randomInt } from "node:crypto";

// Strict synthetic nex_user contract. Never opens a real account or service.
export async function startFakeIdentity({ displayName = "合成用户", hexCookies = false, includeRole = false } = {}) {
  const sessions = new Map<string, { subject: string; csrf: string; active: boolean }>();
  const choices = new Map<string, string>();
  const bindings = new Map<string, { cookie: string; phone: string }>();
  const state = {
    status: 200, loginCount: 0, logoutCount: 0, maxAge: 30 * 86400, logoutStatus: 204, nexbotSessions: false,
    /** Phone login, as in nex_user: enabled only with the secret Core signs client addresses with. */
    coreSecret: undefined as Buffer | undefined,
    codes: new Map<string, string>(), phoneSubjects: new Map<string, string>(), smsLoginCount: 0,
    attestations: [] as Array<{ route: string; ip: string }>,
    /** Browser and native Apple sign-in, simulated: the authorize page consents at once as `browserSubject`. */
    google: false, apple: false, appleNative: false, browserSubject: "synthetic-owner-uid", browserDeny: false,
    codes2: new Map<string, { subject: string; challenge: string; redirectUri: string }>(),
    deletedSubjects: new Set<string>(), deleteCount: 0,
    registerCodes: new Map<string, string>(),
    registeredUsers: new Map<string, { subject: string; displayName: string; password: string }>(),
    emailContinueCount: 0,
    seenEmailContinueNonces: new Set<string>(),
    registerCodeCount: 0,
    registerCount: 0,
    registerRequests: [] as Array<{ route: string; body: Record<string, unknown>; cookie?: string; csrf?: string; origin?: string }>,
    emailContinueError: undefined as { status: number; error: string } | undefined,
    emailContinueResponse: undefined as { status: number; body: Record<string, unknown> } | undefined,
    registerError: undefined as { status: number; error: string } | undefined,
    requiredInvite: undefined as string | undefined,
    failNextLogin: false,
  };
  const server = createServer((request, response) => {
    void (async () => {
      const send = (status: number, value: unknown = {}) => { response.writeHead(status, { "Content-Type": "application/json" }); response.end(status === 204 ? undefined : JSON.stringify(value)); };
      const readRawBody = async () => { let body = ""; for await (const chunk of request) body += chunk; return body; };
      const readBody = async () => JSON.parse(await readRawBody()) as Record<string, string>;
      const scoped = request.url?.startsWith("/v1/nexbot/") ?? false;
      if (scoped && !state.nexbotSessions) { send(404); return; }
      const route = scoped ? request.url!.replace("/v1/nexbot/", "/v1/") : request.url;
      const cookieName = scoped ? "nexbot_session" : "user_session";
      const cookie = request.headers.cookie?.split(/;\s*/).find(value => value.startsWith(cookieName + "="))?.slice(cookieName.length + 1);
      // nex_user docs/nexbot-registration.md: the signature binds method, path, address and time.
      const header = (name: string) => String(request.headers[name] ?? "");
      const ip = header("x-nexbot-client-ip"), stamp = header("x-nexbot-client-timestamp"), signature = header("x-nexbot-client-signature");
      const attested = !!state.coreSecret && !!ip && Math.abs(Date.now() / 1000 - Number(stamp)) <= 300 &&
        signature === createHmac("sha256", state.coreSecret).update(`nexbot-client-v1\n${request.method}\n${request.url}\n${ip}\n${stamp}`).digest("base64url");
      if (attested) state.attestations.push({ route: request.url!, ip });
      const issue = (subject: string) => {
        const token = scoped ? "nexbot_" + randomBytes(32).toString("hex") : randomBytes(32).toString(hexCookies ? "hex" : "base64url");
        const csrf = randomBytes(24).toString("base64url");
        sessions.set(token, { subject, csrf, active: true });
        response.setHeader("Set-Cookie", scoped ? `${cookieName}=${token}; HttpOnly; SameSite=Strict; Path=/v1/nexbot; Max-Age=${state.maxAge}` :
          [`user_session=; HttpOnly; Max-Age=-1; Path=/`, `user_session=${token}; HttpOnly; SameSite=Lax; Domain=example.test; Path=/; Max-Age=${state.maxAge}`]);
        return csrf;
      };
      if (request.method === "GET" && request.url?.startsWith("/nexbot/authorize?")) {
        const query = new URL(request.url, "http://fixture.invalid").searchParams;
        const redirect = new URL(query.get("redirect_uri") ?? "");
        redirect.searchParams.set("state", query.get("state") ?? "");
        if (state.browserDeny) redirect.searchParams.set("error", "access_denied");
        else {
          const code = randomBytes(32).toString("base64url");
          state.codes2.set(code, { subject: state.browserSubject, challenge: query.get("code_challenge") ?? "", redirectUri: query.get("redirect_uri") ?? "" });
          redirect.searchParams.set("code", code);
        }
        response.writeHead(302, { Location: redirect.toString() }); response.end(); return;
      }
      if (scoped && route === "/v1/providers" && request.method === "GET") {
        send(200, { phone: !!state.coreSecret, google: state.google, apple: state.apple, appleNative: state.appleNative }); return;
      }
      if (scoped && (route === "/v1/token" || route === "/v1/login/apple") && request.method === "POST") {
        if (!attested) { send(403, { error: "client_attestation_required" }); return; }
        const data = await readBody();
        let subject: string | undefined;
        if (route === "/v1/token") {
          const grant = state.codes2.get(data.code);
          state.codes2.delete(data.code);
          if (grant && grant.redirectUri === data.redirectUri && grant.challenge === createHash("sha256").update(data.codeVerifier ?? "").digest("base64url")) subject = grant.subject;
        } else {
          // Stand-in for Apple's signed token: the middle part carries the subject and the nonce hash.
          try {
            const claims = JSON.parse(Buffer.from(String(data.identityToken).split(".")[1], "base64url").toString("utf8")) as { sub?: string; nonce?: string };
            if (claims.nonce === createHash("sha256").update(data.nonce ?? "").digest("hex")) subject = claims.sub;
          } catch { /* invalid token */ }
        }
        if (!subject || state.deletedSubjects.has(subject)) { send(route === "/v1/token" ? 400 : 401, { error: route === "/v1/token" ? "invalid_grant" : "invalid_credentials" }); return; }
        const csrf = issue(subject);
        send(200, { user: { userId: subject, displayName }, csrfToken: csrf, created: false }); return;
      }
      if (route === "/v1/login" && request.method === "POST") {
        const data = await readBody(); state.loginCount++;
        if (state.failNextLogin) { state.failNextLogin = false; send(503); return; }
        const normalizedEmail = typeof data.email === "string" ? data.email.trim().toLowerCase() : "";
        const registered = state.registeredUsers.get(normalizedEmail);
        if (registered && data.password === registered.password) {
          const csrf = issue(registered.subject);
          send(200, { user: { userId: registered.subject, displayName: registered.displayName, email: normalizedEmail, ...(includeRole ? { role: "user", handle: registered.subject } : {}) }, csrfToken: csrf }); return;
        }
        if (!["owner@example.test", "other@example.test"].includes(data.email) || data.password !== " synthetic password ") { send(401); return; }
        const subject = data.email === "owner@example.test" ? "synthetic-owner-uid" : "synthetic-other-uid";
        const csrf = issue(subject);
        send(200, { user: { userId: subject, displayName, ...(includeRole ? {role:"user",handle:subject} : {}) }, csrfToken: csrf }); return;
      }
      if (scoped && route === "/v1/email/continue" && request.method === "POST") {
        const rawBody = await readRawBody();
        const data = JSON.parse(rawBody) as Record<string, string>;
        state.emailContinueCount++;
        state.registerRequests.push({
          route: request.url!,
          body: data,
          cookie: request.headers.cookie,
          csrf: header("x-csrf-token") || undefined,
          origin: header("origin") || undefined,
        });
        const nonce = header("x-nexbot-client-nonce");
        const bodySig = header("x-nexbot-client-body-signature");
        const bodyHash = createHash("sha256").update(rawBody, "utf8").digest("hex");
        const validBodySig =
          attested &&
          !!state.coreSecret &&
          /^[A-Za-z0-9_-]{16,64}$/.test(nonce) &&
          bodySig === createHmac("sha256", state.coreSecret)
            .update(`nexbot-body-v1\n${request.method}\n${request.url}\n${ip}\n${stamp}\n${nonce}\n${bodyHash}`)
            .digest("base64url") &&
          !state.seenEmailContinueNonces.has(nonce);
        if (!validBodySig) { send(403, { error: "client_attestation_required" }); return; }
        state.seenEmailContinueNonces.add(nonce);
        if (state.emailContinueResponse) { send(state.emailContinueResponse.status, state.emailContinueResponse.body); return; }
        const err = state.emailContinueError ?? state.registerError;
        if (err) { send(err.status, { error: err.error }); return; }
        if (state.requiredInvite) { send(403, { error: "invalid_invite" }); return; }
        const email = typeof data.email === "string" ? data.email.trim().toLowerCase() : "";
        if (Object.keys(data).some((key) => key !== "email") || !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) {
          send(400, { error: "invalid_request" }); return;
        }
        if (["owner@example.test", "other@example.test"].includes(email) || state.registeredUsers.has(email)) {
          send(200, { status: "login" }); return;
        }
        state.registerCodes.set(email, String(randomInt(0, 1_000_000)).padStart(6, "0"));
        send(202, { status: "register", resendAfterSeconds: 60 }); return;
      }
      if (scoped && route === "/v1/register/code" && request.method === "POST") {
        const data = await readBody();
        state.registerCodeCount++;
        state.registerRequests.push({
          route: request.url!,
          body: data,
          cookie: request.headers.cookie,
          csrf: header("x-csrf-token") || undefined,
          origin: header("origin") || undefined,
        });
        if (state.registerError) { send(state.registerError.status, { error: state.registerError.error }); return; }
        if (state.requiredInvite && data.invite !== state.requiredInvite) { send(403, { error: "invalid_invite" }); return; }
        const email = typeof data.email === "string" ? data.email.trim().toLowerCase() : "";
        if (Object.keys(data).some((key) => key !== "email" && !(state.requiredInvite && key === "invite")) || !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) {
          send(400, { error: "invalid_request" }); return;
        }
        // Matches real nex_user anti-enumeration: existing emails silently skip sending and still answer 202 accepted.
        if (["owner@example.test", "other@example.test"].includes(email) || state.registeredUsers.has(email)) {
          send(202, { status: "accepted" }); return;
        }
        state.registerCodes.set(email, String(randomInt(0, 1_000_000)).padStart(6, "0"));
        send(202, { status: "accepted" }); return;
      }
      if (scoped && route === "/v1/register" && request.method === "POST") {
        const data = await readBody();
        state.registerCount++;
        state.registerRequests.push({
          route: request.url!,
          body: data,
          cookie: request.headers.cookie,
          csrf: header("x-csrf-token") || undefined,
          origin: header("origin") || undefined,
        });
        if (state.registerError) { send(state.registerError.status, { error: state.registerError.error }); return; }
        const allowedKeys = new Set(["email", "displayName", "code", "password"]);
        if (state.requiredInvite && data.invite !== state.requiredInvite) { send(403, { error: "invalid_invite" }); return; }
        if (state.requiredInvite) allowedKeys.add("invite");
        const email = typeof data.email === "string" ? data.email.trim().toLowerCase() : "";
        const regName = typeof data.displayName === "string" ? data.displayName.trim() : "";
        const regCode = typeof data.code === "string" ? data.code.trim() : "";
        const regPassword = typeof data.password === "string" ? data.password : "";
        if (
          Object.keys(data).some((key) => !allowedKeys.has(key)) ||
          !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email) ||
          !regName || Array.from(regName).length > 80 ||
          Buffer.byteLength(regPassword, "utf8") < 8 || Buffer.byteLength(regPassword, "utf8") > 128
        ) {
          send(400, { error: "invalid_request" }); return;
        }
        if (!state.registerCodes.has(email) || state.registerCodes.get(email) !== regCode) {
          send(401, { error: "invalid_credentials" }); return;
        }
        state.registerCodes.delete(email);
        if (["owner@example.test", "other@example.test"].includes(email) || state.registeredUsers.has(email)) {
          send(409, { error: "conflict" }); return;
        }
        const subject = "synthetic-reg-" + randomBytes(4).toString("hex");
        state.registeredUsers.set(email, { subject, displayName: regName, password: regPassword });
        // Mirrors nex_user nexbotRegister: issues a browser user_session cookie and csrfToken that Core must NOT forward.
        const browserToken = randomBytes(32).toString(hexCookies ? "hex" : "base64url");
        const csrf = randomBytes(24).toString("base64url");
        sessions.set(browserToken, { subject, csrf, active: true });
        response.setHeader("Set-Cookie", `user_session=${browserToken}; HttpOnly; SameSite=Lax; Path=/; Max-Age=${state.maxAge}`);
        send(201, { status: "registered", csrfToken: csrf }); return;
      }
      if (scoped && (route === "/v1/sms/code" || route === "/v1/login/sms") && request.method === "POST") {
        if (!state.coreSecret) { send(503, { error: "phone_login_unavailable" }); return; }
        if (!attested) { send(403, { error: "client_attestation_required" }); return; }
        const data = await readBody();
        const raw = String(data.phone ?? "").replace(/[\s()-]/g, "");
        if (/^(?:\+|00)(?!86)/.test(raw)) { send(400, { error: "unsupported_phone_region" }); return; }
        const local = raw.match(/^(?:\+86|0086|86)?(1[3-9][0-9]{9})$/)?.[1];
        if (!local) { send(400, { error: "invalid_request" }); return; }
        const phone = "+86" + local;
        if (route === "/v1/sms/code") {
          state.codes.set(phone, String(randomInt(0, 1_000_000)).padStart(6, "0"));
          send(202, { status: "accepted", resendAfterSeconds: 60, expiresInSeconds: 600 }); return;
        }
        state.smsLoginCount++;
        if (!state.codes.has(phone) || state.codes.get(phone) !== data.code) { send(401, { error: "invalid_credentials" }); return; }
        state.codes.delete(phone);
        const subject = state.phoneSubjects.get(phone);
        if (!subject) {
          const ticket = randomBytes(32).toString("base64url");
          choices.set(ticket, phone);
          send(202, { status: "choose_account", provider: "phone", ticket, expiresAt: Date.now() + 600_000 }); return;
        }
        send(200, { user: { userId: subject, displayName }, csrfToken: issue(subject), created: false }); return;
      }
      if (scoped && route === "/v1/login/choice" && request.method === "POST") {
        if (!attested) { send(403); return; }
        const data = await readBody(), phone = choices.get(data.ticket);
        if (!phone) { send(410); return; }
        const created = data.choice === "register";
        if (!created && (data.choice !== "link" || data.email !== "owner@example.test" || data.password !== " synthetic password ")) { send(401); return; }
        choices.delete(data.ticket);
        let subject = created ? "synthetic-phone-" + phone.slice(-4) : "synthetic-owner-uid";
        for (let n = 2; state.deletedSubjects.has(subject); n++) subject = `synthetic-phone-${phone.slice(-4)}-${n}`;
        if (state.phoneSubjects.has(phone) || [...state.phoneSubjects.values()].includes(subject)) { send(409); return; }
        state.phoneSubjects.set(phone, subject);
        send(200, { user: { userId: subject, displayName }, csrfToken: issue(subject), created }); return;
      }
      const session = cookie && cookie.startsWith("nexbot_") === scoped ? sessions.get(cookie) : undefined;
      if (scoped && route?.startsWith("/v1/account/") && route !== "/v1/account/delete" && request.method === "POST") {
        if (!attested || !session?.active || !cookie || header("x-csrf-token") !== session.csrf) { send(401); return; }
        const data = await readBody(), current = [...state.phoneSubjects].find(([,sub]) => sub === session.subject)?.[0];
        if (route === "/v1/account/methods") {
          send(200, { email: "owner@example.test", phone: current ? "**** " + current.slice(-4) : "", available: ["phone"], canBind: true }); return;
        }
        if (route === "/v1/account/link/start" && data.provider === "phone") {
          if (data.password !== " synthetic password ") { send(400, { error: "wrong_password" }); return; }
          const ticket = randomBytes(32).toString("base64url");
          bindings.set(ticket, { cookie, phone: data.phone }); state.codes.set(data.phone, "264810");
          send(200, { ticket, expiresAt: Date.now() + 600_000 }); return;
        }
        if (route === "/v1/account/link/confirm") {
          const grant = bindings.get(data.ticket);
          if (grant?.cookie !== cookie) { send(410); return; }
          if (state.codes.get(grant.phone) !== data.code || !data.code) { send(400, { error: "wrong_code" }); return; }
          bindings.delete(data.ticket); state.codes.delete(grant.phone);
          if (current || state.phoneSubjects.has(grant.phone)) { send(409); return; }
          state.phoneSubjects.set(grant.phone, session.subject); send(200, { status: "linked" }); return;
        }
      }
      if (route === "/v1/session") {
        if (state.status !== 200) { send(state.status); return; }
        if (!session?.active) { send(401); return; }
        const registeredEntry = [...state.registeredUsers.entries()].find(([, entry]) => entry.subject === session.subject);
        send(200, { user: { userId: session.subject, displayName: registeredEntry?.[1].displayName ?? displayName, ...(registeredEntry ? { email: registeredEntry[0] } : {}), ...(includeRole ? {role:"user",handle:session.subject} : {}) }, csrfToken: session.csrf }); return;
      }
      if (scoped && route === "/v1/account/delete" && request.method === "POST") {
        if (!attested) { send(403, { error: "client_attestation_required" }); return; }
        if (!session?.active || request.headers["x-csrf-token"] !== session.csrf) { send(401); return; }
        state.deleteCount++;
        state.deletedSubjects.add(session.subject);
        for (const other of sessions.values()) if (other.subject === session.subject) other.active = false;
        for (const [phone, subject] of state.phoneSubjects) if (subject === session.subject) state.phoneSubjects.delete(phone);
        send(202, { status: "deleting" }); return;
      }
      if (route === "/v1/logout" && request.method === "POST") {
        state.logoutCount++;
        if (state.logoutStatus !== 204) { send(state.logoutStatus); return; }
        if (!session || request.headers["x-csrf-token"] !== session.csrf) { send(403); return; }
        session.active = false; send(204); return;
      }
      send(404);
    })().catch(() => { response.writeHead(500); response.end(); });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { origin: `http://127.0.0.1:${(server.address() as { port: number }).port}`, state, sessions, async close() { await new Promise<void>((resolve) => { server.close(() => resolve()); server.closeAllConnections(); }); } };
}
