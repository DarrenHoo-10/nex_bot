import path from "node:path";
import { mkdirSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { createHash } from "node:crypto";
import { c as archive } from "tar";

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const headless = process.argv.includes("--headless");
const source = path.join(repo, headless ? "dist-personal-headless/server" : "dist-personal/server");
if (!existsSync(path.join(source, "core/service.js"))) {
  throw new Error(headless ? "Run build:core:headless before packaging" : "Run build:core before packaging");
}
if (headless) {
  for (const forbidden of ["ui", "computer-runtime"]) {
    if (existsSync(path.join(source, forbidden))) {
      throw new Error(`Headless Core build must not include ${forbidden}: ${path.join(source, forbidden)}`);
    }
  }
}
const output = path.join(repo, "release/core"); mkdirSync(output, { recursive: true });
const filename = headless
  ? `NexBot-Core-Headless-0.9.0-${process.platform}-${process.arch}.tar.gz`
  : `NexBot-Core-0.9.0-${process.platform}-${process.arch}.tar.gz`;
const file = path.join(output, filename);
const entries = headless
  ? ["core", "node_modules", "package.json", "licenses", "LICENSE-OpenMausBot.txt", "NOTICE", "README.md"]
  : ["core", "ui", "node_modules", "package.json", "licenses", "LICENSE-OpenMausBot.txt", "NOTICE", "README.md"];
if (!headless && existsSync(path.join(source, "computer-runtime"))) entries.push("computer-runtime");
await archive({ cwd: source, file, gzip: true, portable: true, filter: (entry) => !entry.split("/").some((part) => ["electron", "memory-runtime", "vault-key.bin", "core.db", "service.lock", "service.json"].includes(part) || part.startsWith(".env")) }, entries);
const digest = createHash("sha256").update(readFileSync(file)).digest("hex");
writeFileSync(path.join(output, headless ? "SHA256SUMS.headless.txt" : "SHA256SUMS.txt"), `${digest}  ${filename}\n`);
console.log(headless ? "Headless backend service archive:" : "Backend service archive:", file);
