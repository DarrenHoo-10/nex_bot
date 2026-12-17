import { build } from "esbuild";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";
import { existsSync, mkdirSync, readFileSync, writeFileSync, copyFileSync, realpathSync, rmSync } from "node:fs";
import path from "node:path";

const EXPECTED_CUA_VERSION = "0.68.0";

const TARGETS = {
  "win32-x64": { pkg: "@trycua/cua-driver-win32-x64-msvc", lib: "cua_driver_sdk.dll" },
  "win32-arm64": { pkg: "@trycua/cua-driver-win32-arm64-msvc", lib: "cua_driver_sdk.dll" },
  "darwin-arm64": { pkg: "@trycua/cua-driver-darwin-arm64", lib: "libcua_driver_sdk.dylib" },
  "darwin-x64": { pkg: "@trycua/cua-driver-darwin-x64", lib: "libcua_driver_sdk.dylib" },
  "linux-x64": { pkg: "@trycua/cua-driver-linux-x64-gnu", lib: "libcua_driver_sdk.so" },
  "linux-arm64": { pkg: "@trycua/cua-driver-linux-arm64-gnu", lib: "libcua_driver_sdk.so" },
};

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export async function stagePersonalComputerRuntime({
  platform = process.platform,
  arch = process.arch,
  output = path.join(repo, "dist-personal/server/computer-runtime"),
} = {}) {
  const key = `${platform}-${arch}`;
  const target = TARGETS[key];
  if (!target) throw new Error(`Unsupported computer use runtime target: ${key}`);

  const sdkPackage = realpathSync(path.join(repo, "node_modules/@trycua/cua-driver/package.json"));
  const require = createRequire(sdkPackage);
  const version = JSON.parse(readFileSync(sdkPackage, "utf8")).version;
  if (version !== EXPECTED_CUA_VERSION) {
    throw new Error(`Requalify computer runtime for CUA SDK ${version} (expected ${EXPECTED_CUA_VERSION})`);
  }

  const native = path.dirname(require.resolve(`${target.pkg}/package.json`));
  const nativeVersion = JSON.parse(readFileSync(path.join(native, "package.json"), "utf8")).version;
  const scriptHash = createHash("sha256").update(readFileSync(fileURLToPath(import.meta.url))).digest("hex").slice(0, 16);
  const marker = `${version}|${nativeVersion}|${key}|${scriptHash}`;
  const markerPath = path.join(output, ".staged-version");
  const bundle = path.join(output, "sdk.mjs");
  if (
    existsSync(markerPath) &&
    readFileSync(markerPath, "utf8").trim() === marker &&
    existsSync(bundle) &&
    existsSync(path.join(output, "native", target.lib)) &&
    existsSync(path.join(output, "native", "cua_driver_node_runtime.node"))
  ) {
    console.log("Personal computer runtime up to date", version, key);
    return output;
  }

  rmSync(output, { recursive: true, force: true });
  mkdirSync(path.join(output, "native"), { recursive: true });
  for (const name of [target.lib, "cua_driver_node_runtime.node", "node-runtime-NOTICE.md"]) {
    copyFileSync(path.join(native, name), path.join(output, "native", name));
  }
  await build({
    stdin: {
      contents: 'export { CuaDriver } from "@trycua/cua-driver";',
      resolveDir: repo,
      loader: "js",
    },
    bundle: true,
    platform: "node",
    target: "node22",
    format: "esm",
    outfile: bundle,
    banner: {
      js: "import { createRequire as nexNativeRequire } from 'node:module'; const require = nexNativeRequire(import.meta.url);",
    },
  });

  const source = readFileSync(bundle, "utf8");
  const pattern = /function resolveLibPath\d*\(opts\) \{/g;
  const matches = source.match(pattern) ?? [];
  if (matches.length !== 1) throw new Error("CUA SDK native resolver changed");
  writeFileSync(
    bundle,
    source.replace(
      pattern,
      matches[0] +
        "\n if (process.env.OPENMAUSBOT_CUA_SDK_LIBRARY) return resolveOverride(opts.crateName, process.env.OPENMAUSBOT_CUA_SDK_LIBRARY);",
    ),
  );
  writeFileSync(
    path.join(output, "NOTICE.txt"),
    `CUA Driver SDK ${version} (${key}), MIT license. https://github.com/trycua/cua\nNative Node runtime notice in native/node-runtime-NOTICE.md.\n`,
  );
  writeFileSync(markerPath, `${marker}\n`, "utf8");
  console.log("Personal computer runtime staged", version, key);
  return output;
}

if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  await stagePersonalComputerRuntime();
}
