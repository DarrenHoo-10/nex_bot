import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { copyFile, mkdir, mkdtemp, readdir, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";
import { reason } from "../failure.ts";
import { assertPublicUrlSync, parseAllowedPrivateHosts, publicFetch, PublicNetGuardError } from "../net-guard.ts";
import type { Frame } from "../protocol.ts";

const runnerRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(runnerRoot, "../../..");

async function listRuntimeFiles(dir: string): Promise<string[]> {
  const entries = await readdir(dir, { withFileTypes: true });
  const files: string[] = [];
  for (const entry of entries) {
    if (entry.name === "test" || entry.name === "node_modules") continue;
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...await listRuntimeFiles(full));
    } else if (entry.isFile() && /\.(?:ts|mjs|js|cjs)$/.test(entry.name)) {
      files.push(full);
    }
  }
  return files;
}

function encodeFrame(frame: Record<string, unknown>): Buffer {
  const body = Buffer.from(JSON.stringify(frame));
  const prefix = Buffer.alloc(4);
  prefix.writeUInt32BE(body.length);
  return Buffer.concat([prefix, body]);
}

async function runIsolatedHandshake(runnerDir: string): Promise<{ frames: Frame[]; stderr: string; exitCode: number | null }> {
  const child = spawn(process.execPath, [join(runnerDir, "index.ts")], {
    cwd: runnerDir,
    env: {
      ...(process.env.SystemRoot ? { SystemRoot: process.env.SystemRoot } : {}),
      HOME: runnerDir,
      TEMP: runnerDir,
      TMP: runnerDir,
      USERPROFILE: runnerDir,
    },
    stdio: ["pipe", "pipe", "pipe"],
  });

  const stderrChunks: Buffer[] = [];
  child.stderr.on("data", (chunk: Buffer) => stderrChunks.push(chunk));
  const closed = new Promise<number | null>((resolveClose) => child.once("close", resolveClose));
  const timer = setTimeout(() => child.kill(), 15_000);

  const run = "00000000-0000-4000-8000-000000000001";
  let seq = 0;
  const send = (type: string, payload: Record<string, unknown>) => {
    child.stdin.write(encodeFrame({ v: 1, run, generation: 1, seq: ++seq, type, payload }));
  };

  const frames: Frame[] = [];
  let buffer = Buffer.alloc(0);

  try {
    send("Hello", {
      major: 1,
      minor: 0,
      sessionVersions: [1],
      engine: "core",
      required: [],
      extensions: [],
      contentTypes: ["text", "media", "tool_request", "tool_result"],
      tools: ["broker"],
      contextTokens: 128_000,
      maxFrameBytes: 1_048_576,
      compression: true,
      streaming: true,
    });

    for await (const chunk of child.stdout) {
      buffer = Buffer.concat([buffer, chunk as Buffer]);
      while (buffer.length >= 4) {
        const size = buffer.readUInt32BE(0);
        if (buffer.length < 4 + size) break;
        const frame = JSON.parse(buffer.subarray(4, 4 + size).toString("utf8")) as Frame;
        buffer = buffer.subarray(4 + size);
        frames.push(frame);
        if (frame.type === "Ready") {
          send("Ping", { nonce: "isolated-handshake-check" });
        } else if (frame.type === "Pong") {
          send("Cancel", { reason: "done" });
          child.stdin.end();
        }
      }
    }

    const exitCode = await closed;
    return { frames, stderr: Buffer.concat(stderrChunks).toString("utf8"), exitCode };
  } finally {
    clearTimeout(timer);
    child.kill();
    await closed;
  }
}

test("pi-runner runtime modules have zero relative imports outside pi-runner and no static undici import", async () => {
  const files = await listRuntimeFiles(runnerRoot);
  assert(files.length >= 8, `expected pi-runner runtime modules, found ${files.length}`);

  const specifierRe = /(?:import|export)\s+(?:type\s+)?(?:[\s\S]*?\s+from\s+)?["']([^"']+)["']|import\(\s*["']([^"']+)["']\s*\)/g;
  const staticImportRe = /^\s*(?:import|export)\s+(?!type\b)[^;\n]*\bfrom\s+["']([^"']+)["']/gm;

  for (const file of files) {
    const source = await readFile(file, "utf8");
    for (const match of source.matchAll(specifierRe)) {
      const spec = match[1] ?? match[2];
      if (!spec || !spec.startsWith(".")) continue;
      const resolved = resolve(dirname(file), spec);
      const rel = relative(runnerRoot, resolved);
      assert(
        rel !== "" && !rel.startsWith("..") && !isAbsolute(rel),
        `${relative(runnerRoot, file)} imports outside pi-runner: ${spec}`,
      );
    }
    for (const match of source.matchAll(staticImportRe)) {
      const spec = match[1];
      assert.notEqual(
        spec,
        "undici",
        `${relative(runnerRoot, file)} must not statically import optional package "undici"`,
      );
    }
  }
});

test("self-contained net-guard and failure classification preserve SSRF policy without undici", async (t) => {
  assert.equal(reason(new PublicNetGuardError("blocked")), "network_blocked");
  assert.throws(() => assertPublicUrlSync("http://api.example.com/v1"), PublicNetGuardError);
  assert.throws(() => assertPublicUrlSync("https://localhost/v1"), PublicNetGuardError);
  assert.throws(() => assertPublicUrlSync("https://127.0.0.1/v1"), PublicNetGuardError);
  assert.throws(() => assertPublicUrlSync("https://10.0.0.8/v1"), PublicNetGuardError);
  assert.throws(() => assertPublicUrlSync("https://169.254.169.254/latest"), PublicNetGuardError);
  assert.throws(() => assertPublicUrlSync("https://[::1]/v1"), PublicNetGuardError);
  assert.throws(() => assertPublicUrlSync("https://[::ffff:127.0.0.1]/v1"), PublicNetGuardError);
  assert.throws(() => assertPublicUrlSync("https://service.internal/v1"), PublicNetGuardError);
  assert.throws(() => assertPublicUrlSync("https://user:pass@api.example.com/v1"), PublicNetGuardError);
  assert.equal(assertPublicUrlSync("https://api.example.com/v1").hostname, "api.example.com");
  assert.deepEqual(
    parseAllowedPrivateHosts(["relay.example.com.", "127.0.0.1", "localhost", "API.Example.COM"]),
    ["api.example.com", "relay.example.com"],
  );

  await assert.rejects(
    () => publicFetch("https://api.example.com/v1", { redirect: "follow" }, { preferBuiltin: true }),
    PublicNetGuardError,
  );
  await assert.rejects(
    () => publicFetch(
      "https://rebind.example.com/v1",
      { redirect: "error" },
      { preferBuiltin: true, lookup: async () => [{ address: "127.0.0.1", family: 4 }] },
    ),
    PublicNetGuardError,
  );

  const server = createServer((req, res) => {
    if (req.url === "/redirect") {
      res.writeHead(302, { Location: "https://example.com/next" });
      res.end();
      return;
    }
    const payload = gzipSync(Buffer.from(JSON.stringify({ ok: true, method: req.method })));
    res.writeHead(200, { "Content-Type": "application/json", "Content-Encoding": "gzip" });
    res.end(payload);
  });
  await new Promise<void>((resolveListen) => server.listen(0, "127.0.0.1", resolveListen));
  t.after(() => server.close());
  const addr = server.address();
  assert(addr && typeof addr !== "string");

  const okResp = await publicFetch(
    `http://relay.example.com:${addr.port}/v1/chat`,
    { method: "POST", headers: { "content-type": "application/json" }, body: "{\"ping\":1}", redirect: "error" },
    {
      allowHttp: true,
      preferBuiltin: true,
      allowPrivateHosts: ["relay.example.com"],
      lookup: async () => [{ address: "127.0.0.1", family: 4 }],
    },
  );
  assert.equal(okResp.status, 200);
  assert.deepEqual(await okResp.json(), { ok: true, method: "POST" });

  await assert.rejects(
    () => publicFetch(
      `http://relay.example.com:${addr.port}/redirect`,
      { redirect: "error" },
      {
        allowHttp: true,
        preferBuiltin: true,
        allowPrivateHosts: ["relay.example.com"],
        lookup: async () => [{ address: "127.0.0.1", family: 4 }],
      },
    ),
    TypeError,
  );

  // Even when Node 24's built-in env proxy is enabled, builtinPublicFetch must bypass
  // globalAgent so HTTP_PROXY/HTTPS_PROXY cannot route around the connect-time lookup guard.
  const guardModuleUrl = new URL("../net-guard.ts", import.meta.url).href;
  const proxyProbe = spawn(
    process.execPath,
    [
      "--input-type=module",
      "-e",
      `import { publicFetch, PublicNetGuardError } from ${JSON.stringify(guardModuleUrl)};
       for (const url of ["https://rebind.example.com/v1", "http://rebind.example.com/v1"]) {
         try {
           await publicFetch(url, { redirect: "error" }, {
             allowHttp: true,
             preferBuiltin: true,
             lookup: async () => [{ address: "127.0.0.1", family: 4 }],
           });
           process.exit(2);
         } catch (err) {
           if (!(err instanceof PublicNetGuardError)) {
             console.error(err);
             process.exit(3);
           }
         }
       }`,
    ],
    {
      env: {
        ...process.env,
        NODE_USE_ENV_PROXY: "1",
        HTTP_PROXY: "http://127.0.0.1:1",
        HTTPS_PROXY: "http://127.0.0.1:1",
        NO_PROXY: "",
      },
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  const proxyExit = await new Promise<{ code: number | null; stderr: string }>((resolveExit, rejectExit) => {
    let stderr = "";
    proxyProbe.stderr.on("data", (chunk) => { stderr += chunk.toString("utf8"); });
    proxyProbe.once("error", rejectExit);
    proxyProbe.once("exit", (code) => resolveExit({ code, stderr }));
  });
  assert.equal(proxyExit.code, 0, `expected PublicNetGuardError under NODE_USE_ENV_PROXY=1, stderr=${proxyExit.stderr}`);
});

test("copied into an isolated temp directory without server/personal-os, index.ts boots and completes Hello/Ready handshake", async (t) => {
  const isolated = await mkdtemp(join(tmpdir(), "pi-runner-isolated-"));
  t.after(() => rm(isolated, { recursive: true, force: true }));

  const files = await listRuntimeFiles(runnerRoot);
  for (const file of files) {
    const dest = join(isolated, relative(runnerRoot, file));
    await mkdir(dirname(dest), { recursive: true });
    await copyFile(file, dest);
  }

  // Provide only a minimal stub for the required Pi SDK package (no undici, no typebox, no personal-os).
  const sdkDir = join(isolated, "node_modules", "@earendil-works", "pi-coding-agent");
  await mkdir(sdkDir, { recursive: true });
  await writeFile(join(sdkDir, "package.json"), JSON.stringify({
    name: "@earendil-works/pi-coding-agent",
    type: "module",
    exports: "./index.mjs",
  }));
  await writeFile(join(sdkDir, "index.mjs"), [
    "export const convertToLlm = () => [];",
    "export const createAgentSession = async () => ({ session: null });",
    "export class DefaultResourceLoader {}",
    "export const defineTool = (t) => t;",
    "export const ModelRuntime = { create: async () => ({}) };",
    "export const SessionManager = { inMemory: () => ({}) };",
    "export const SettingsManager = { inMemory: () => ({}) };",
  ].join("\n"));

  const result = await runIsolatedHandshake(isolated);
  assert.equal(result.stderr, "", `unexpected stderr on isolated boot: ${result.stderr}`);
  assert.equal(result.exitCode, 0);
  assert.equal(result.frames[0]?.type, "Ready");
  assert.equal(result.frames[0]?.payload.engine, "pi");
  assert.equal(result.frames[0]?.payload.major, 1);
  assert.deepEqual(result.frames[0]?.payload.tools, ["broker"]);
  assert.equal(result.frames[1]?.type, "Pong");
  assert.equal(result.frames[1]?.payload.nonce, "isolated-handshake-check");
});

test("isolated temp directory handshake also succeeds against repo node_modules when present", async (t) => {
  const repoNodeModules = join(repoRoot, "node_modules");
  let hasSdk = false;
  try {
    await readdir(join(repoNodeModules, "@earendil-works", "pi-coding-agent"));
    hasSdk = true;
  } catch {
    hasSdk = false;
  }
  if (!hasSdk) {
    t.skip("repo worktree has no local node_modules/@earendil-works/pi-coding-agent");
    return;
  }

  const isolated = await mkdtemp(join(tmpdir(), "pi-runner-isolated-real-"));
  t.after(() => rm(isolated, { recursive: true, force: true }));

  const files = await listRuntimeFiles(runnerRoot);
  for (const file of files) {
    const dest = join(isolated, relative(runnerRoot, file));
    await mkdir(dirname(dest), { recursive: true });
    await copyFile(file, dest);
  }
  await symlink(repoNodeModules, join(isolated, "node_modules"), process.platform === "win32" ? "junction" : "dir");

  const result = await runIsolatedHandshake(isolated);
  assert.equal(result.stderr, "", `unexpected stderr on isolated boot: ${result.stderr}`);
  assert.equal(result.exitCode, 0);
  assert.equal(result.frames[0]?.type, "Ready");
  assert.equal(result.frames[0]?.payload.engine, "pi");
  assert.equal(result.frames[1]?.type, "Pong");
});
