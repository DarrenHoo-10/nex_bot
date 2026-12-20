import { createPrivateKey, sign, type KeyObject } from "node:crypto";
import { readFileSync } from "node:fs";
import { connect, type ClientHttp2Session } from "node:http2";

type Environment = "sandbox" | "production";
export interface ApnsRequest {
  environment: Environment;
  token: string;
  collapseId: string;
  payload: string;
  activity?: boolean;
}
export interface ApnsProvider {
  topic: string;
  send(request: ApnsRequest): Promise<{ status: number; reason?: string }>;
}

export function providerToken(key: KeyObject, keyId: string, teamId: string) {
  const encode = (value: object) => Buffer.from(JSON.stringify(value)).toString("base64url");
  const header = encode({ alg: "ES256", kid: keyId });
  let issued = 0, jwt = "";
  return (seconds = Math.floor(Date.now() / 1000)) => {
    if (jwt && seconds >= issued && seconds - issued < 50 * 60) return jwt;
    const input = header + "." + encode({ iss: teamId, iat: seconds });
    const signature = sign("sha256", Buffer.from(input), { key, dsaEncoding: "ieee-p1363" });
    jwt = input + "." + signature.toString("base64url");
    issued = seconds;
    return jwt;
  };
}

export function apnsFromEnvironment(env = process.env) {
  const file = env.NEXBOT_APNS_KEY_FILE?.trim(), kid = env.NEXBOT_APNS_KEY_ID?.trim();
  const team = env.NEXBOT_APNS_TEAM_ID?.trim(), topic = env.NEXBOT_APNS_TOPIC?.trim();
  if (!file || !kid || !team || !topic) return undefined;
  try {
    const key = createPrivateKey(readFileSync(file));
    if (key.asymmetricKeyDetails?.namedCurve !== "prime256v1" || !/^[A-Za-z0-9.-]+$/.test(topic)) return undefined;
    return new Apns(topic, providerToken(key, kid, team));
  } catch { return undefined; }
}

// The service shares the signing key, JWT and connections across account workspaces.
class Apns implements ApnsProvider {
  private sessions = new Map<Environment, ClientHttp2Session>();
  constructor(readonly topic: string, private readonly jwt: () => string) {}

  private connection(environment: Environment) {
    const current = this.sessions.get(environment);
    if (current && !current.closed && !current.destroyed) return current;
    const session = connect(environment === "sandbox" ? "https://api.sandbox.push.apple.com" : "https://api.push.apple.com");
    this.sessions.set(environment, session);
    const forget = () => {
      if (this.sessions.get(environment) === session) this.sessions.delete(environment);
    };
    session.on("goaway", forget);
    session.on("error", forget);
    session.on("close", forget);
    session.setTimeout(60_000, () => session.close());
    return session;
  }

  send({ environment, token, collapseId, payload, activity }: ApnsRequest) {
    return new Promise<{ status: number; reason?: string }>((resolve, reject) => {
      const session = this.connection(environment);
      const stream = session.request({
        ":method": "POST", ":path": "/3/device/" + token, authorization: "bearer " + this.jwt(),
        "apns-topic": activity ? this.topic + ".push-type.liveactivity" : this.topic,
        "apns-push-type": activity ? "liveactivity" : "alert", "apns-priority": activity ? "5" : "10",
        "apns-collapse-id": collapseId, "apns-expiration": String(Math.floor(Date.now() / 1000) + (activity ? 120 : 3600)),
        "content-type": "application/json",
      });
      let status = 0, body = "";
      const timer = setTimeout(() => stream.destroy(new Error("APNs timeout")), 10_000);
      stream.on("response", headers => { status = Number(headers[":status"]); });
      stream.setEncoding("utf8");
      stream.on("data", chunk => { body += chunk; });
      stream.on("error", reject);
      stream.on("close", () => { clearTimeout(timer); reject(new Error("APNs closed")); });
      stream.on("end", () => {
        let reason: string | undefined;
        try { if (body) reason = JSON.parse(body).reason; } catch { /* keep the HTTP status */ }
        resolve({ status, reason });
      });
      stream.end(payload);
    });
  }

  close() {
    for (const session of this.sessions.values()) session.destroy();
    this.sessions.clear();
  }
}
