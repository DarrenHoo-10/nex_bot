import { build } from "esbuild";
import { build as viteBuild } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, copyFileSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { htmlPreviewShell } from "../shared/html-preview-shell.mjs";
import { prepareHerdrCore } from "./prepare-herdr-core.mjs";
import { prepareTokenDanceCollector } from "./prepare-tokendance-collector.mjs";
import { stagePersonalComputerRuntime } from "./build-personal-computer.mjs";
import { stagePdfRuntime } from "./stage-pdf-runtime.mjs";
import { buildWindowsComputerPreview, sha256File } from "./build-windows-computer-preview.mjs";
import { buildRuntimeManifest, writeRuntimeManifestFile } from "../server/personal-os/runtime-manifest.ts";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const output = path.join(root, "dist-personal/client-executor");
// Clean output directory before staging so stale or unlisted files never slip into the runtime manifest (S2.25).
rmSync(output, { recursive: true, force: true });
mkdirSync(path.join(output, "client-node"), { recursive: true });

const skipUi = process.argv.includes("--no-ui") || process.env.NEXBOT_SKIP_CLIENT_UI === "1";
const reuseUiArg = process.argv.find((arg) => arg === "--reuse-ui" || arg.startsWith("--reuse-ui="));
const reuseUiDir = reuseUiArg?.includes("=")
  ? path.resolve(reuseUiArg.slice("--reuse-ui=".length))
  : reuseUiArg || process.env.NEXBOT_REUSE_UI === "1"
    ? path.join(root, "dist-personal/server/ui")
    : undefined;

const uiTask = skipUi
  ? Promise.resolve()
  : (async () => {
    // A complete client uses the matching UI instead of waiting for a server rollout.
    const ui = path.join(root, "dist-personal/client-ui");
    if (reuseUiDir && existsSync(path.join(reuseUiDir, "index.html"))) {
      rmSync(ui, { recursive: true, force: true });
      cpSync(reuseUiDir, ui, {
        recursive: true,
        filter: (src) => {
          const base = path.basename(src);
          return base !== "feishu-avatars" && base !== "personal.html";
        },
      });
      const rawHtml = readFileSync(path.join(ui, "index.html"), "utf8")
        .replace(/<meta name="nexbot-web-(?:version|revision)"[^>]*>/g, "");
      writeFileSync(path.join(ui, "index.html"), rawHtml);
      writeFileSync(path.join(ui, "personal.html"), rawHtml);
      writeFileSync(path.join(ui, "html-preview.html"), htmlPreviewShell());
      console.log("Client UI reused from:", reuseUiDir);
      return;
    }
    await viteBuild({ configFile: false, root, plugins: [react(), tailwindcss()], build: { outDir: ui, emptyOutDir: true } });
    copyFileSync(path.join(ui, "index.html"), path.join(ui, "personal.html"));
    writeFileSync(path.join(ui, "html-preview.html"), htmlPreviewShell());
  })();

// Stage Windows WGC preview helper BEFORE signing and bundling client-node.js / desktop-daemon.js so the exact
// post-sign SHA-256 is embedded into both bundles and recorded in preview-helper-manifest.json and runtime-manifest.json.
let winPreviewStagedBinary = "";
let winPreviewStagedShaPath = "";
const previewManifestPath = path.join(output, "preview-helper-manifest.json");
rmSync(previewManifestPath, { force: true });
if (process.platform === "win32") {
  const computerNativeDir = path.join(output, "computer-native");
  rmSync(computerNativeDir, { recursive: true, force: true });
  if (process.env.NEXBOT_SKIP_WIN_PREVIEW_HELPER !== "1") {
    const previewStageDir = path.join(root, "dist-native/computer-preview/win32-x64");
    const prebuiltBinary = path.join(previewStageDir, "nex-computer-preview.exe");
    const prebuiltSha = path.join(previewStageDir, "nex-computer-preview.sha256");
    let staged;
    if (process.argv.includes("--reuse-preview-helper") && existsSync(prebuiltBinary) && existsSync(prebuiltSha)) {
      const expected = readFileSync(prebuiltSha, "utf8").trim().split(/\s+/)[0]?.toLowerCase();
      const actual = sha256File(prebuiltBinary).toLowerCase();
      if (!expected || !/^[0-9a-f]{64}$/.test(expected) || expected !== actual) {
        throw new Error(`Staged nex-computer-preview.exe SHA-256 mismatch at ${prebuiltBinary}`);
      }
      staged = { binaryPath: prebuiltBinary, sha256: actual, sha256Path: prebuiltSha };
    } else {
      staged = buildWindowsComputerPreview({ root, outDir: previewStageDir });
    }
    winPreviewStagedBinary = path.join(computerNativeDir, "nex-computer-preview.exe");
    winPreviewStagedShaPath = path.join(computerNativeDir, "nex-computer-preview.sha256");
    mkdirSync(computerNativeDir, { recursive: true });
    copyFileSync(staged.binaryPath, winPreviewStagedBinary);
    copyFileSync(staged.sha256Path, winPreviewStagedShaPath);
    const copiedSha = sha256File(winPreviewStagedBinary).toLowerCase();
    if (copiedSha !== staged.sha256.toLowerCase()) {
      throw new Error(`Copied nex-computer-preview.exe SHA-256 mismatch at ${winPreviewStagedBinary}`);
    }
  }
}

const { pdfRequire } = stagePdfRuntime(root, path.join(output, "node_modules"));
copyFileSync(path.join(root, "server/personal-os/node-schema.sql"), path.join(output, "client-node/node-schema.sql"));
copyFileSync(path.join(root, "electron/nex-client-device.mjs"), path.join(output, "nex-client-device.mjs"));
copyFileSync(path.join(root, "electron/fixture-isolation.mjs"), path.join(output, "fixture-isolation.mjs"));
writeFileSync(path.join(output, "package.json"), JSON.stringify({ type: "module", private: true }));
// nex_bot's Claude Code plugin (hooks for approval cards and turn ends). The executor finds it at
// ../cli-agents-plugin relative to client-node/, see locateHookPlugin in cli-agents-node/hooks.ts.
cpSync(path.join(root, "server/personal-os/cli-agents-node/plugin"), path.join(output, "cli-agents-plugin"), { recursive: true });
copyFileSync(path.join(root, "LICENSE"), path.join(output, "LICENSE.txt"));
copyFileSync(pdfRequire.resolve("@napi-rs/canvas/LICENSE"), path.join(output, "canvas-LICENSE.txt"));

const computerRuntimeTask = ["win32", "darwin", "linux"].includes(process.platform)
  ? stagePersonalComputerRuntime({ platform: process.platform, arch: process.arch, output: path.join(output, "computer-runtime") })
  : Promise.resolve();

const winStagingTask = process.platform === "win32"
  ? (async () => {
    // Pin & SHA-256 verify standalone Windows node.exe (win32-x64) EVEN ON CACHE HIT, including PE x64 header & LICENSE (S2.25 / R02 / §4.1).
    const nodeVersion = process.version;
    const nodeCacheDir = process.env.NEX_NODE_ARCHIVE_DIR
      ? path.resolve(process.env.NEX_NODE_ARCHIVE_DIR)
      : path.join(root, "dist-native", "node-cache");
    const cachedWinNodeDir = path.join(nodeCacheDir, `node-${nodeVersion}-win-x64`);
    const cachedWinNodeExe = path.join(cachedWinNodeDir, "node.exe");
    const cachedShaSumsPath = path.join(cachedWinNodeDir, "SHASUMS256.txt");
    const cachedNodeLicensePath = path.join(cachedWinNodeDir, "LICENSE");
    const base = `https://nodejs.org/dist/${nodeVersion}`;
    const targetName = "win-x64/node.exe";
    const get = async (url) => {
      const r = await fetch(url, { redirect: "follow", signal: AbortSignal.timeout(300_000) });
      if (!r.ok) throw new Error(`${url}: ${r.status}`);
      return Buffer.from(await r.arrayBuffer());
    };
    const parseExpectedNodeSha256 = (sumsText) => {
      const match = sumsText
        .split("\n")
        .map((l) => l.trim().split(/\s+/))
        .find(([, name]) => name === targetName)?.[0];
      if (!match || !/^[a-f0-9]{64}$/i.test(match)) {
        throw new Error(`${targetName} is not listed in ${base}/SHASUMS256.txt`);
      }
      return match.toLowerCase();
    };
    const assertWinX64Pe = (buf, label) => {
      if (buf.length < 0x100 || buf[0] !== 0x4d || buf[1] !== 0x5a) {
        throw new Error(`${label} is not a valid Windows PE executable (missing MZ header)`);
      }
      const peOffset = buf.readUInt32LE(0x3c);
      if (peOffset + 6 > buf.length || buf.subarray(peOffset, peOffset + 4).toString("ascii") !== "PE\0\0") {
        throw new Error(`${label} is missing PE signature`);
      }
      const machine = buf.readUInt16LE(peOffset + 4);
      if (machine !== 0x8664) {
        throw new Error(`${label} arch mismatch: expected x64 (0x8664), got 0x${machine.toString(16)}`);
      }
    };

    mkdirSync(cachedWinNodeDir, { recursive: true });
    const pinnedEnvSha = process.env.NEX_WIN_NODE_SHA256?.trim().toLowerCase() || "";
    if (pinnedEnvSha && !/^[a-f0-9]{64}$/.test(pinnedEnvSha)) {
      throw new Error(`Invalid NEX_WIN_NODE_SHA256: ${pinnedEnvSha}`);
    }
    let expectedSha = pinnedEnvSha;
    if (!expectedSha) {
      if (!existsSync(cachedShaSumsPath)) {
        const sumsBuf = await get(`${base}/SHASUMS256.txt`);
        writeFileSync(cachedShaSumsPath, sumsBuf);
      }
      expectedSha = parseExpectedNodeSha256(readFileSync(cachedShaSumsPath, "utf8"));
    }
    let needsDownload = !existsSync(cachedWinNodeExe);
    if (!needsDownload) {
      const cachedBytes = readFileSync(cachedWinNodeExe);
      const cachedActual = createHash("sha256").update(cachedBytes).digest("hex");
      if (cachedActual !== expectedSha) {
        console.warn(`Cached ${targetName} SHA-256 mismatch (${cachedActual} !== ${expectedSha}); re-downloading`);
        rmSync(cachedWinNodeExe, { force: true });
        needsDownload = true;
      } else {
        assertWinX64Pe(cachedBytes, cachedWinNodeExe);
      }
    }
    if (needsDownload) {
      const sumsBuf = await get(`${base}/SHASUMS256.txt`);
      writeFileSync(cachedShaSumsPath, sumsBuf);
      expectedSha = pinnedEnvSha || parseExpectedNodeSha256(sumsBuf.toString("utf8"));
      const data = await get(`${base}/${targetName}`);
      const actual = createHash("sha256").update(data).digest("hex");
      if (actual !== expectedSha) throw new Error(`SHA256 mismatch for ${targetName}: expected ${expectedSha}, got ${actual}`);
      assertWinX64Pe(data, targetName);
      const partial = path.join(cachedWinNodeDir, "node.exe.partial");
      writeFileSync(partial, data);
      renameSync(partial, cachedWinNodeExe);
      console.log(`Downloaded and verified ${targetName} (${nodeVersion}, sha256 ${actual})`);
    }
    const isCompleteNodeLicense = (text) =>
      typeof text === "string" && text.length >= 500 && /Copyright/i.test(text) && /Permission is hereby granted/i.test(text);
    let licenseValid = false;
    if (existsSync(cachedNodeLicensePath)) {
      try {
        licenseValid = isCompleteNodeLicense(readFileSync(cachedNodeLicensePath, "utf8"));
      } catch {
        licenseValid = false;
      }
    }
    if (!licenseValid) {
      let licBuf = null;
      for (const url of [
        `https://raw.githubusercontent.com/nodejs/node/${nodeVersion}/LICENSE`,
        `https://nodejs.org/dist/${nodeVersion}/docs/LICENSE`,
      ]) {
        try {
          const candidate = await get(url);
          if (isCompleteNodeLicense(candidate.toString("utf8"))) {
            licBuf = candidate;
            break;
          }
        } catch { /* try next mirror */ }
      }
      if (!licBuf) {
        const localNodeLicense = path.join(path.dirname(process.execPath), "LICENSE");
        if (existsSync(localNodeLicense)) {
          const candidate = readFileSync(localNodeLicense);
          if (isCompleteNodeLicense(candidate.toString("utf8"))) {
            licBuf = candidate;
          }
        }
      }
      if (!licBuf) {
        // Fail closed: NEVER write a 1-line placeholder in place of the full Node.js LICENSE (S2.25).
        throw new Error(`Unable to obtain full Node.js ${nodeVersion} LICENSE text; build aborted`);
      }
      writeFileSync(cachedNodeLicensePath, licBuf);
    }
    copyFileSync(cachedWinNodeExe, path.join(output, "node.exe"));
    copyFileSync(cachedNodeLicensePath, path.join(output, "node-LICENSE.txt"));

    // Agent mode terminals live in herdr-core so they outlive the client process.
    // Staging verifies the pinned digests and downloads only when it is missing.
    const [, tdCollector] = await Promise.all([
      prepareHerdrCore({ root }),
      prepareTokenDanceCollector({ root, platform: "win32", arch: "x64" }),
    ]);
    const herdrCore = path.join(root, "dist-native/herdr-core/win32-x64");
    if (!existsSync(path.join(herdrCore, "herdr-core.exe"))) throw new Error(`herdr-core is not staged at ${herdrCore}`);
    cpSync(herdrCore, path.join(output, "herdr-core"), { recursive: true });
    // Bundled TokenDance headless collector sidecar (Windows desktop only; yields cleanly if standalone TokenDance runs).
    const collectorDir = path.join(output, "tokendance-collector");
    if (tdCollector.staged && tdCollector.binaryPath) {
      mkdirSync(collectorDir, { recursive: true });
      copyFileSync(tdCollector.binaryPath, path.join(collectorDir, "tokendance-collector.exe"));
      copyFileSync(tdCollector.versionFile, path.join(collectorDir, ".version"));
    } else {
      rmSync(path.join(collectorDir, "tokendance-collector.exe"), { force: true });
      rmSync(path.join(collectorDir, ".version"), { force: true });
    }
    // Build gate: compile native Windows keep-awake / wake / lock-state helper with pinned .NET Framework 4.x csc.exe.
    // Never compile on user machines; missing csc.exe or reference assemblies fails the build immediately.
    const windir = process.env.WINDIR || process.env.SystemRoot || "C:\\Windows";
    const fwDir = path.join(windir, "Microsoft.NET", "Framework64", "v4.0.30319");
    const cscPath = path.join(fwDir, "csc.exe");
    const requiredRefs = ["mscorlib.dll", "System.dll", "System.Core.dll", "System.Drawing.dll", "System.Windows.Forms.dll", "System.Web.Extensions.dll"];
    if (!existsSync(cscPath)) {
      throw new Error(`Pinned .NET Framework 4.x compiler missing at ${cscPath}`);
    }
    for (const dll of requiredRefs) {
      const dllPath = path.join(fwDir, dll);
      if (!existsSync(dllPath)) {
        throw new Error(`Pinned .NET Framework 4.x reference assembly missing at ${dllPath}`);
      }
    }
    const helperSrc = path.join(root, "native", "win-helper", "NexBotWinHelper.cs");
    if (!existsSync(helperSrc)) {
      throw new Error(`Windows power helper source missing at ${helperSrc}`);
    }
    const winHelperDir = path.join(output, "win-helper");
    mkdirSync(winHelperDir, { recursive: true });
    const winHelperOut = path.join(winHelperDir, "nexbot-win-helper.exe");
    const cscResult = spawnSync(
      cscPath,
      [
        "/nologo",
        "/noconfig",
        "/nostdlib+",
        "/target:winexe",
        "/platform:x64",
        "/optimize+",
        "/utf8output",
        ...requiredRefs.map((dll) => `/reference:${path.join(fwDir, dll)}`),
        `/out:${winHelperOut}`,
        helperSrc,
      ],
      { cwd: root, stdio: "inherit", windowsHide: true },
    );
    if (cscResult.status !== 0 || !existsSync(winHelperOut)) {
      throw new Error(`Failed to compile nexbot-win-helper.exe (exit ${String(cscResult.status)})`);
    }
    // Build gate: compile native Windows Named Pipe OS-auth + DPAPI helper (`nexbot-win-ipc.exe`, R11 / P1-02).
    const ipcSrc = path.join(root, "native", "win-helper", "NexBotWinIpc.cs");
    if (!existsSync(ipcSrc)) {
      throw new Error(`Windows IPC/DPAPI helper source missing at ${ipcSrc}`);
    }
    const ipcRefs = ["mscorlib.dll", "System.dll", "System.Core.dll", "System.Security.dll", "System.Web.Extensions.dll"];
    for (const dll of ipcRefs) {
      const dllPath = path.join(fwDir, dll);
      if (!existsSync(dllPath)) {
        throw new Error(`Pinned .NET Framework 4.x reference assembly missing at ${dllPath}`);
      }
    }
    const winIpcOut = path.join(winHelperDir, "nexbot-win-ipc.exe");
    const cscIpcResult = spawnSync(
      cscPath,
      [
        "/nologo",
        "/noconfig",
        "/nostdlib+",
        "/target:exe",
        "/platform:x64",
        "/optimize+",
        "/utf8output",
        ...ipcRefs.map((dll) => `/reference:${path.join(fwDir, dll)}`),
        `/out:${winIpcOut}`,
        ipcSrc,
      ],
      { cwd: root, stdio: "inherit", windowsHide: true },
    );
    if (cscIpcResult.status !== 0 || !existsSync(winIpcOut)) {
      throw new Error(`Failed to compile nexbot-win-ipc.exe (exit ${String(cscIpcResult.status)})`);
    }
  })()
  : Promise.resolve();

await Promise.all([computerRuntimeTask, winStagingTask]);

// Sign & Authenticode-verify EVERY nested Windows executable & native `.node` module AFTER ALL binary files
// (including `nex-computer-preview.exe` and `@napi-rs/canvas` native `.node`) are copied and BEFORE embedding
// `winPreviewSha256` into JS bundles and generating `runtime-manifest.json` (S2.26)!
let winNestedBinariesSigned = false;
if (process.platform === "win32") {
  const winIpcOut = path.join(output, "win-helper", "nexbot-win-ipc.exe");
  const signCmd = process.env.NEX_WIN_SIGN_COMMAND?.trim() || "";
  const hasExplicitSignConfig = Boolean(signCmd || process.env.CSC_LINK?.trim() || process.env.WIN_CSC_LINK?.trim());
  const allowUnsignedDev = process.env.NEX_ALLOW_UNSIGNED_DEV === "1";
  const requireWinSign = process.env.NEX_REQUIRE_WIN_SIGN === "1" || hasExplicitSignConfig;
  if (requireWinSign && allowUnsignedDev) {
    throw new Error("Refusing contradictory NEX_ALLOW_UNSIGNED_DEV=1 when Windows code signing is enabled (S2.26)");
  }
  const signableTargets = [];
  const collectSignable = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) collectSignable(full);
      else if (entry.isFile() && /\.(exe|node)$/i.test(entry.name)) signableTargets.push(full);
    }
  };
  collectSignable(output);
  if (signCmd) {
    for (const bin of signableTargets) {
      // Do not re-sign Microsoft/Node.js-signed `node.exe` if already Authenticode-valid.
      if (path.basename(bin).toLowerCase() === "node.exe") {
        const pre = spawnSync(winIpcOut, ["--verify-file", bin], { encoding: "utf8", windowsHide: true });
        if (pre.status === 0) continue;
      }
      const res = spawnSync(signCmd, [bin], { cwd: root, shell: true, stdio: "inherit", windowsHide: true });
      if (res.status !== 0) {
        throw new Error(`Failed to Authenticode-sign nested binary ${bin} (exit ${String(res.status)})`);
      }
    }
  }
  if (requireWinSign) {
    for (const bin of signableTargets) {
      const verify = spawnSync(winIpcOut, ["--verify-file", bin], { encoding: "utf8", windowsHide: true });
      if (verify.status !== 0) {
        throw new Error(
          `Authenticode WinVerifyTrust failed for ${bin} before manifest generation (set NEX_WIN_SIGN_COMMAND for signed builds; do not re-sign extraResources after manifest generation): ${verify.stdout || verify.stderr}`,
        );
      }
    }
    winNestedBinariesSigned = true;
  } else {
    winNestedBinariesSigned = false;
  }
}

// Compute final post-sign SHA-256 of nex-computer-preview.exe BEFORE bundling client-node.js / desktop-daemon.js
// so both embedded `__NEXBOT_WIN_PREVIEW_SHA256__` and `preview-helper-manifest.json` match the signed bytes.
let winPreviewSha256 = "";
if (winPreviewStagedBinary && existsSync(winPreviewStagedBinary)) {
  winPreviewSha256 = sha256File(winPreviewStagedBinary).toLowerCase();
  if (winPreviewStagedShaPath) {
    writeFileSync(winPreviewStagedShaPath, `${winPreviewSha256}  nex-computer-preview.exe\n`, "utf8");
  }
  writeFileSync(previewManifestPath, JSON.stringify({ file: "computer-native/nex-computer-preview.exe", sha256: winPreviewSha256 }, null, 2) + "\n", "utf8");
}

const esbuildCommon = {
  bundle: true,
  platform: "node",
  target: "node22",
  format: "esm",
  legalComments: "linked",
  external: ["pdfjs-dist/legacy/build/pdf.mjs"],
  define: { __NEXBOT_WIN_PREVIEW_SHA256__: JSON.stringify(winPreviewSha256) },
  banner: { js: "import { createRequire as nexRequire } from 'node:module'; const require = nexRequire(import.meta.url);" },
};
await Promise.all([
  build({ ...esbuildCommon, entryPoints: [path.join(root, "server/personal-os/client-node.ts")], outfile: path.join(output, "client-node/client-node.js") }),
  build({ ...esbuildCommon, entryPoints: [path.join(root, "server/personal-os/desktop-daemon.ts")], outfile: path.join(output, "client-node/desktop-daemon.js") }),
  build({ ...esbuildCommon, entryPoints: [path.join(root, "server/personal-os/cli-agents-node/stdio-proxy-host.ts")], outfile: path.join(output, "client-node/stdio-proxy-host.js") }),
]);

// Bundle-anchored integrity manifest shipped inside the signed main install (`$INSTDIR/resources/client-executor/runtime-manifest.json`, R11 / S2.25 / S2.26).
const clientPkg = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8"));
const appVersion = typeof clientPkg?.version === "string" ? clientPkg.version : "0.0.0";
const runtimeManifest = buildRuntimeManifest(output, {
  appVersion,
  platform: process.platform,
  arch: process.arch,
});
writeRuntimeManifestFile(output, runtimeManifest);
// Write the ASAR-embedded trusted anchor (`electron/runtime-manifest.anchor.json`) so the signed Electron ASAR
// independently verifies the external `resources/client-executor/runtime-manifest.json` rootDigest & signing policy (S2.25 / S2.26).
const anchorPath = path.join(root, "electron", "runtime-manifest.anchor.json");
writeFileSync(
  anchorPath,
  `${JSON.stringify(
    {
      version: 1,
      appVersion,
      platform: process.platform,
      arch: process.arch,
      rootDigest: runtimeManifest.rootDigest,
      signed: winNestedBinariesSigned,
    },
    null,
    2,
  )}\n`,
);

await uiTask;
console.log(skipUi ? "Client executor prepared (UI skipped):" : "Client executor and matching UI prepared:", output);
