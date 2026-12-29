// Run on the target platform after staging the Pi runner. Fill only a
// fresh set of PDF paths, keeping the rest of the runner's dependencies.
import { constants, copyFileSync, lstatSync, readdirSync, realpathSync } from "node:fs";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { stagePdfRuntime } from "../../../../scripts/stage-pdf-runtime.mjs";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../../..");
const [release, ...extra] = process.argv.slice(2);
if (!release || !isAbsolute(release) || extra.length) throw Error("expected absolute release staging directory");
const source = join(root, "server/core-rust/pi-runner");
const target = join(release, "server/core-rust/pi-runner");
const deps = join(target, "node_modules");
const stat = (path) => lstatSync(path, { throwIfNoEntry: false });
if (realpathSync(target) === realpathSync(source) || realpathSync(target) !== resolve(target) ||
    !stat(join(target, "index.ts"))?.isFile() || !stat(join(source, "pdf.mjs"))?.isFile()) {
  throw Error("expected a separate staged runner and the PDF worker source");
}
const canvas = join(deps, "@napi-rs");
for (const path of [deps, canvas]) {
  const entry = stat(path);
  if (entry && !entry.isDirectory()) throw Error("linked runner dependencies");
}
if (stat(join(target, "pdf.mjs")) || stat(join(deps, "pdfjs-dist")) || stat(join(deps, ".staged-pdf-runtime")) ||
    (stat(canvas) && readdirSync(canvas).some((name) => name === "canvas" || name.startsWith("canvas-")))) {
  throw Error("expected fresh PDF staging paths");
}
stagePdfRuntime(root, deps);
copyFileSync(join(source, "pdf.mjs"), join(target, "pdf.mjs"), constants.COPYFILE_EXCL);
