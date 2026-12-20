import { cpSync, existsSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";

const PRUNED_DIRS = new Set(["build", "web", "types", "image_decoders", "legacy/web", "legacy/image_decoders"]);
const PRUNED_LEGACY_BUILD_FILE = /\.map$|\.min\.mjs$|sandbox|\.d\.mts$/;

/**
 * Stages `pdfjs-dist` (pruned to the `legacy/build/pdf.mjs` Node runtime) and
 * `@napi-rs/canvas` + its platform native binary into `nodeModulesDir`.
 * Skips copying when the recorded package versions and target already match.
 */
export function stagePdfRuntime(root, nodeModulesDir, { platform = process.platform, arch = process.arch } = {}) {
  const pdfRoot = realpathSync(path.join(root, "node_modules/pdfjs-dist"));
  const pdfRequire = createRequire(path.join(pdfRoot, "package.json"));
  const pdfVersion = JSON.parse(readFileSync(path.join(pdfRoot, "package.json"), "utf8")).version;
  const canvasPkgPath = pdfRequire.resolve("@napi-rs/canvas/package.json");
  const canvasRequire = createRequire(canvasPkgPath);
  const canvasVersion = JSON.parse(readFileSync(canvasPkgPath, "utf8")).version;
  const nativePkg = platform === "darwin"
    ? `@napi-rs/canvas-darwin-${arch}`
    : platform === "win32"
      ? `@napi-rs/canvas-win32-${arch}-msvc`
      : `@napi-rs/canvas-linux-${arch}-gnu`;
  const nativePkgPath = canvasRequire.resolve(`${nativePkg}/package.json`);
  const nativeVersion = JSON.parse(readFileSync(nativePkgPath, "utf8")).version;

  const marker = `${pdfVersion}|${canvasVersion}|${nativePkg}@${nativeVersion}|v1`;
  const markerPath = path.join(nodeModulesDir, ".staged-pdf-runtime");
  const pdfDest = path.join(nodeModulesDir, "pdfjs-dist");
  const canvasDest = path.join(nodeModulesDir, "@napi-rs/canvas");
  const nativeDest = path.join(nodeModulesDir, nativePkg);

  if (
    existsSync(markerPath) &&
    readFileSync(markerPath, "utf8").trim() === marker &&
    existsSync(path.join(pdfDest, "legacy/build/pdf.mjs")) &&
    existsSync(canvasDest) &&
    existsSync(nativeDest)
  ) {
    return { pdfRequire, cached: true };
  }

  mkdirSync(nodeModulesDir, { recursive: true });
  rmSync(pdfDest, { recursive: true, force: true });
  cpSync(pdfRoot, pdfDest, {
    recursive: true,
    dereference: true,
    filter: (src) => {
      if (src === pdfRoot) return true;
      const rel = path.relative(pdfRoot, src).replace(/\\/g, "/");
      if (PRUNED_DIRS.has(rel)) return false;
      if (rel.startsWith("legacy/build/")) {
        return !PRUNED_LEGACY_BUILD_FILE.test(path.basename(rel));
      }
      return true;
    },
  });

  for (const [pkgPath, dest] of [[canvasPkgPath, canvasDest], [nativePkgPath, nativeDest]]) {
    rmSync(dest, { recursive: true, force: true });
    cpSync(path.dirname(pkgPath), dest, { recursive: true, dereference: true });
  }
  writeFileSync(markerPath, `${marker}\n`, "utf8");
  return { pdfRequire, cached: false };
}
