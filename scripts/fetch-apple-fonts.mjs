// Fetches the two typefaces the Apple apps bundle (docs/plans/2026-12-16-tone-ui-redesign.md §1, §6) into
// apps/apple/Shared/Fonts/, which git ignores: the repository is public and the MiSans licence does not allow
// distributing the font file on its own, so it is downloaded from Xiaomi at build time, like the app icons are
// generated. Run before `xcodegen` on the Mac: `node scripts/fetch-apple-fonts.mjs`.
//
// - MiSans VF, unmodified, from the official download page https://hyperos.mi.com/font/en/download/
//   (MiSans Font Intellectual Property License Agreement; credited in NOTICE and the About page).
// - Inter Variable 4.1 from https://github.com/rsms/inter (SIL Open Font License 1.1, copied alongside).
//
// Each file is checked against a pinned SHA-256; a mismatch stops the build. Existing verified files are kept.
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync, copyFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

const target = path.resolve("apps/apple/Shared/Fonts");
const cacheDir = process.env.NEXBOT_FONT_CACHE_DIR ? path.resolve(process.env.NEXBOT_FONT_CACHE_DIR) : "";
const fonts = [
  {
    file: "MiSansVF.ttf",
    sha256: "0ddef90648998900175cfdca9a6f087a2544c182f130b0ad4f7e94a03a115e79",
    archive: "https://hyperos.mi.com/font-download/MiSans.zip",
    member: "MiSans/可变字体/MiSansVF.ttf",
  },
  {
    file: "InterVariable.ttf",
    sha256: "4989b125924991b90d05b2d16e0e388c48f7d5bb8b30539bbf9c755278d0ccaf",
    archive: "https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip",
    member: "InterVariable.ttf",
    licence: { member: "LICENSE.txt", file: "Inter-OFL.txt" },
  },
];

const sha = (file) => createHash("sha256").update(readFileSync(file)).digest("hex");
mkdirSync(target, { recursive: true });
if (cacheDir) mkdirSync(cacheDir, { recursive: true });
const work = mkdtempSync(path.join(os.tmpdir(), "nexbot-fonts-"));
try {
  for (const font of fonts) {
    const out = path.join(target, font.file);
    if (existsSync(out) && sha(out) === font.sha256 && (!font.licence || existsSync(path.join(target, font.licence.file)))) {
      console.log(`${font.file}: already present`);
      continue;
    }
    if (cacheDir) {
      const cached = path.join(cacheDir, font.file);
      const cachedLicence = font.licence ? path.join(cacheDir, font.licence.file) : "";
      if (existsSync(cached) && sha(cached) === font.sha256 && (!font.licence || existsSync(cachedLicence))) {
        copyFileSync(cached, out);
        if (font.licence) copyFileSync(cachedLicence, path.join(target, font.licence.file));
        console.log(`${font.file}: copied from cache`);
        continue;
      }
    }
    const zip = path.join(work, path.basename(new URL(font.archive).pathname));
    console.log(`${font.file}: downloading ${font.archive}`);
    const response = await fetch(font.archive, { redirect: "follow" });
    if (!response.ok) throw new Error(`${font.archive}: HTTP ${response.status}`);
    writeFileSync(zip, Buffer.from(await response.arrayBuffer()));
    const unpacked = path.join(work, font.file + ".d");
    mkdirSync(unpacked);
    execFileSync("unzip", ["-q", "-o", "-j", zip, font.member, ...(font.licence ? [font.licence.member] : []), "-d", unpacked]);
    const extracted = path.join(unpacked, path.basename(font.member));
    const digest = sha(extracted);
    if (digest !== font.sha256) throw new Error(`${font.file}: SHA-256 ${digest} does not match the pinned ${font.sha256}`);
    copyFileSync(extracted, out);
    if (font.licence) copyFileSync(path.join(unpacked, path.basename(font.licence.member)), path.join(target, font.licence.file));
    if (cacheDir) {
      copyFileSync(extracted, path.join(cacheDir, font.file));
      if (font.licence) copyFileSync(path.join(unpacked, path.basename(font.licence.member)), path.join(cacheDir, font.licence.file));
    }
    console.log(`${font.file}: verified`);
  }
} finally {
  rmSync(work, { recursive: true, force: true });
}
