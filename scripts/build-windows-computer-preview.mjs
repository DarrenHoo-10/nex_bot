import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const LINK_LIBS = [
  "d3d11.lib",
  "dxgi.lib",
  "dwmapi.lib",
  "wtsapi32.lib",
  "windowscodecs.lib",
  "ole32.lib",
  "bcrypt.lib",
  "crypt32.lib",
  "user32.lib",
  "advapi32.lib",
  "windowsapp.lib",
];

function locateVsVars64() {
  const vcInstall = process.env.VCINSTALLDIR;
  if (vcInstall) {
    const candidate = path.join(vcInstall, "Auxiliary", "Build", "vcvars64.bat");
    if (existsSync(candidate)) return candidate;
  }
  const programFilesX86 = process.env["ProgramFiles(x86)"] || "C:\\Program Files (x86)";
  const vswhere = path.join(programFilesX86, "Microsoft Visual Studio", "Installer", "vswhere.exe");
  if (!existsSync(vswhere)) return undefined;
  try {
    const installPath = execFileSync(
      vswhere,
      [
        "-latest",
        "-products",
        "*",
        "-requires",
        "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
        "-property",
        "installationPath",
      ],
      { encoding: "utf8", windowsHide: true },
    ).trim();
    if (!installPath) return undefined;
    const candidate = path.join(installPath, "VC", "Auxiliary", "Build", "vcvars64.bat");
    return existsSync(candidate) ? candidate : undefined;
  } catch {
    return undefined;
  }
}

function resolveExecutable(name, env) {
  const probe = spawnSync("where.exe", [name], { encoding: "utf8", env, windowsHide: true });
  if (probe.status !== 0) return undefined;
  const first = probe.stdout.split(/\r?\n/).map((line) => line.trim()).find(Boolean);
  return first && existsSync(first) ? first : undefined;
}

/**
 * Runs `vcvars64.bat` inside `cmd.exe` with `windowsVerbatimArguments: true` so libuv does not
 * double-escape quotes, then returns the captured environment dictionary for direct `cl.exe` invocation.
 */
function loadVsVarsEnv(vcvarsPath) {
  if (/["\r\n]/.test(vcvarsPath)) {
    throw new Error(`Unsupported character in vcvars64.bat path: ${vcvarsPath}`);
  }
  const comSpec = process.env.ComSpec || "cmd.exe";
  const marker = "__NEXBOT_VCVARS_ENV_START__";
  const command = `"call "${vcvarsPath}" >nul && echo ${marker} && set"`;
  const result = spawnSync(comSpec, ["/d", "/s", "/c", command], {
    encoding: "utf8",
    windowsHide: true,
    windowsVerbatimArguments: true,
  });
  if (result.status !== 0) {
    const detail = (result.stderr || result.stdout || "").trim();
    throw new Error(`Failed to initialize MSVC x64 environment from ${vcvarsPath}: ${detail || `exit ${result.status}`}`);
  }
  const lines = result.stdout.split(/\r?\n/);
  const startIdx = lines.findIndex((line) => line.trim() === marker);
  if (startIdx < 0) {
    throw new Error(`Failed to capture MSVC environment marker from ${vcvarsPath}`);
  }
  const env = {};
  for (const line of lines.slice(startIdx + 1)) {
    const eq = line.indexOf("=");
    if (eq <= 0) continue; // Skip blank lines and cmd.exe pseudo-vars like `=C:=...`.
    env[line.slice(0, eq)] = line.slice(eq + 1);
  }
  return env;
}

export function sha256File(filePath) {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function computePreviewSourceHash(srcDir, scriptPath) {
  const hash = createHash("sha256");
  hash.update(readFileSync(scriptPath));
  const entries = readdirSync(srcDir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    if (!entry.isFile()) continue;
    hash.update(`\0${entry.name}\0`);
    hash.update(readFileSync(path.join(srcDir, entry.name)));
  }
  return hash.digest("hex");
}

/**
 * Compiles the x64 C++/WinRT WGC preview helper (`apps/windows-computer-preview/main.cpp`)
 * into `<outDir>/nex-computer-preview.exe` and writes its SHA-256 digest file.
 * Reuses an existing staged binary automatically when its sources and digest are unchanged.
 */
export function buildWindowsComputerPreview({
  root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), ".."),
  outDir = path.join(root, "dist-native", "computer-preview", "win32-x64"),
  force = false,
} = {}) {
  if (process.platform !== "win32") {
    throw new Error("nex-computer-preview.exe can only be built on Windows");
  }
  const srcDir = path.join(root, "apps", "windows-computer-preview");
  const sourceFile = path.join(srcDir, "main.cpp");
  const manifestFile = path.join(srcDir, "app.manifest");
  if (!existsSync(sourceFile) || !existsSync(manifestFile)) {
    throw new Error(`Windows preview helper sources are missing under ${srcDir}`);
  }

  mkdirSync(outDir, { recursive: true });
  const binaryPath = path.join(outDir, "nex-computer-preview.exe");
  const sha256Path = path.join(outDir, "nex-computer-preview.sha256");
  const sourceHashPath = path.join(outDir, ".source-sha256");
  const sourceHash = computePreviewSourceHash(srcDir, fileURLToPath(import.meta.url));
  if (!force && existsSync(binaryPath) && existsSync(sha256Path) && existsSync(sourceHashPath)) {
    const savedSource = readFileSync(sourceHashPath, "utf8").trim();
    const expected = readFileSync(sha256Path, "utf8").trim().split(/\s+/)[0]?.toLowerCase();
    if (savedSource === sourceHash && expected && sha256File(binaryPath).toLowerCase() === expected) {
      console.log("Windows preview helper up to date:", binaryPath);
      return { binaryPath, sha256: expected, sha256Path };
    }
  }
  const objPath = path.join(outDir, "main.obj");
  const pdbPath = path.join(outDir, "nex-computer-preview.pdb");
  rmSync(binaryPath, { force: true });
  rmSync(sha256Path, { force: true });
  rmSync(sourceHashPath, { force: true });
  rmSync(objPath, { force: true });

  let buildEnv = process.env;
  let clExe = resolveExecutable("cl.exe", buildEnv);
  if (!clExe) {
    const vcvars = locateVsVars64();
    if (!vcvars) {
      throw new Error(
        "MSVC x64 compiler (cl.exe) not found. Install Visual Studio Build Tools with C++ x64 workload and Windows 10/11 SDK, or run from an x64 Native Tools prompt.",
      );
    }
    buildEnv = loadVsVarsEnv(vcvars);
    clExe = resolveExecutable("cl.exe", buildEnv);
    if (!clExe) {
      throw new Error(`cl.exe was not found on PATH after running ${vcvars}`);
    }
  }

  // Pass raw unquoted arguments directly to cl.exe; libuv quotes spaces per argv entry safely without cmd.exe.
  const clArgs = [
    "/nologo",
    "/std:c++20",
    "/EHsc",
    "/O2",
    "/W4",
    "/DUNICODE",
    "/D_UNICODE",
    "/DNDEBUG",
    "/utf-8",
    "/MD",
    `/Fo:${objPath}`,
    `/Fe:${binaryPath}`,
    sourceFile,
    "/link",
    "/SUBSYSTEM:CONSOLE",
    "/MACHINE:X64",
    "/OPT:REF",
    "/OPT:ICF",
    "/MANIFEST:EMBED",
    `/MANIFESTINPUT:${manifestFile}`,
    ...LINK_LIBS,
  ];

  const result = spawnSync(clExe, clArgs, {
    cwd: srcDir,
    env: buildEnv,
    stdio: "inherit",
    windowsHide: true,
  });
  rmSync(objPath, { force: true });
  rmSync(pdbPath, { force: true });

  if (result.error) {
    rmSync(binaryPath, { force: true });
    throw result.error;
  }
  if (result.status !== 0 || !existsSync(binaryPath)) {
    rmSync(binaryPath, { force: true });
    throw new Error(`Failed to build nex-computer-preview.exe (exit ${result.status ?? "unknown"})`);
  }

  const sha256 = sha256File(binaryPath);
  writeFileSync(sha256Path, `${sha256}  nex-computer-preview.exe\n`, "utf8");
  writeFileSync(sourceHashPath, `${sourceHash}\n`, "utf8");
  return { binaryPath, sha256, sha256Path };
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const outIdx = process.argv.indexOf("--out-dir");
  const outDir = outIdx >= 0 && process.argv[outIdx + 1] ? path.resolve(process.argv[outIdx + 1]) : undefined;
  const built = buildWindowsComputerPreview(outDir ? { outDir } : {});
  console.log(JSON.stringify(built));
}
