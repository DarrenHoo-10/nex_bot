// Mirrors client installers to OSS and updates the release manifest that Core's
// /api/client/update serves. Run where the OSS_* variables are set (the Core host):
//   node scripts/publish-client-update.mjs --dir=<assets> --tag=<release tag> [--notes=<text>] [--published-at=<ISO time>] [--dry-run]
// Each platform entry records its own tag, notes and date, so a partial release leaves the others' intact.
// Only installers built from a pushed main commit may be published (see AGENTS.md).
import { createHash, createHmac } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import https from "node:https";
import path from "node:path";

const arg = (name) => process.argv.find((value) => value.startsWith(`--${name}=`))?.slice(name.length + 3);
const dir = arg("dir"), tag = arg("tag"), notes = arg("notes") ?? "", dryRun = process.argv.includes("--dry-run");
const testFlightUrl = arg("testflight-url");
if (testFlightUrl && !/^https:\/\/testflight\.apple\.com\/join\/[A-Za-z0-9]+$/.test(testFlightUrl)) throw new Error("TestFlight 邀请链接无效");
const appStoreUrl = arg("app-store-url");
if (appStoreUrl && !/^https:\/\/apps\.apple\.com\/(?:[a-z]{2}\/)?app\/(?:[^/?#]+\/)?id\d+$/.test(appStoreUrl)) throw new Error("App Store 链接无效");
const macNotarized = process.argv.includes("--mac-notarized");
const publishedAt = arg("published-at") ?? new Date().toISOString();
if (Number.isNaN(Date.parse(publishedAt))) throw new Error("--published-at 不是有效时间");
if (!dir || !tag || !/^[A-Za-z0-9._-]+$/.test(tag)) throw new Error("用法：--dir=<安装包目录> --tag=<发布标签> [--notes=<说明>] [--dry-run]");
const { OSS_ENDPOINT: endpoint, OSS_BUCKET: bucket, OSS_ACCESS_KEY_ID: keyId, OSS_ACCESS_KEY_SECRET: secret } = process.env;
if (!endpoint || !bucket || !keyId || !secret) throw new Error("缺少 OSS_ENDPOINT / OSS_BUCKET / OSS_ACCESS_KEY_ID / OSS_ACCESS_KEY_SECRET");
const host = new URL(endpoint.includes("://") ? endpoint : `https://${endpoint}`).hostname;
const origin = `https://${host.startsWith(bucket + ".") ? host : `${bucket}.${host}`}`;
const manifestKey = "nexbot/releases/manifest.json";

const patterns = {
  windows: /^NexBot-(\d+\.\d+\.\d+)-x64-Client-Portable\.exe$/,
  "windows-setup": /^NexBot-(\d+\.\d+\.\d+)-x64-Client-Setup\.exe$/,
  android: /^nexbot-(\d+\.\d+\.\d+)-(?!unsigned)[a-z]+\.apk$/,
  mac: /^NexBot-(\d+\.\d+\.\d+)-mac-arm64\.dmg$/,
  ios: /^NexBot-(\d+\.\d+\.\d+)-ios-unsigned\.ipa$/,
  // The headless Linux node (scripts/build-linux-node.mjs); its install script fetches it through Core.
  "linux-x64": /^nexbot-node-(\d+\.\d+\.\d+)-linux-x64\.tar\.gz$/,
  "linux-arm64": /^nexbot-node-(\d+\.\d+\.\d+)-linux-arm64\.tar\.gz$/,
};

function signed(method, key, headers = {}, md5 = "", type = "") {
  const date = new Date().toUTCString();
  const oss = Object.entries(headers).filter(([name]) => name.startsWith("x-oss-")).sort(([a], [b]) => a.localeCompare(b)).map(([name, value]) => `${name}:${value}\n`).join("");
  const signature = createHmac("sha1", secret).update(`${method}\n${md5}\n${type}\n${date}\n${oss}/${bucket}/${key}`).digest("base64");
  return { Date: date, Authorization: `OSS ${keyId}:${signature}`, ...headers, ...(md5 ? { "Content-MD5": md5 } : {}), ...(type ? { "Content-Type": type } : {}) };
}
async function put(key, body, type, overwrite) {
  const md5 = createHash("md5").update(body).digest("base64");
  const headers = { "x-oss-object-acl": "private", ...(overwrite ? {} : { "x-oss-forbid-overwrite": "true" }) };
  // fetch() gives up after five minutes without response headers, which a large installer over a slow link exceeds.
  const status = await new Promise((resolve, reject) => {
    const request = https.request(`${origin}/${key}`, { method: "PUT", headers: { ...signed("PUT", key, headers, md5, type), "Content-Length": body.length } }, (response) => { response.resume(); response.on("end", () => resolve(response.statusCode)); response.on("error", reject); });
    request.setTimeout(10 * 60_000, () => request.destroy(new Error(`上传 ${key} 超过 10 分钟没有数据往来`)));
    request.on("error", reject);
    // OSS answers 409 to a forbidden overwrite before the body is sent and closes the connection; the write then fails
    // with EPIPE after the response, which must not crash the run (the object is read back and checked either way).
    request.on("socket", (socket) => socket.on("error", () => {}));
    request.end(body);
  });
  if (status === 409 && !overwrite) return "exists";
  if (status < 200 || status >= 300) throw new Error(`上传 ${key} 返回 HTTP ${status}`);
  return "uploaded";
}
async function get(key) {
  return fetch(`${origin}/${key}`, { headers: signed("GET", key), redirect: "error" });
}

const files = [];
for (const name of readdirSync(dir).sort()) {
  for (const [platform, pattern] of Object.entries(patterns)) {
    const match = pattern.exec(name);
    if (!match) continue;
    if (files.some((file) => file.platform === platform)) throw new Error(`同一平台有多个安装包：${platform}`);
    const bytes = readFileSync(path.join(dir, name));
    files.push({ platform, version: match[1], file: name, key: `nexbot/releases/${tag}/${name}`, size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex"), tag, notes, publishedAt, bytes,
      ...(platform === "mac" && macNotarized ? { notarized: true } : {}),
      ...(platform === "ios" && testFlightUrl ? { testFlightUrl } : {}),
      ...(platform === "ios" && appStoreUrl ? { appStoreUrl } : {}),
    });
  }
}
if (!files.length) throw new Error("目录里没有可发布的安装包");

let previous = { platforms: {} };
const current = await get(manifestKey);
if (current.ok) previous = await current.json(); else { await current.body?.cancel(); if (current.status !== 404) throw new Error(`读取发布清单返回 HTTP ${current.status}`); }
const manifest = { version: 1, tag, publishedAt, notes, platforms: {} };
// Entries kept from earlier releases keep (or, if written before per-entry fields, gain) their own release's details.
for (const [platform, entry] of Object.entries(previous.platforms ?? {})) {
  const keyTag = String(entry.key ?? "").split("/")[2], own = keyTag === previous.tag;
  manifest.platforms[platform] = { ...entry, tag: entry.tag ?? keyTag, notes: entry.notes ?? (own ? previous.notes ?? "" : ""), publishedAt: entry.publishedAt ?? (own ? previous.publishedAt ?? "" : "") };
}
for (const { platform, bytes: _bytes, ...entry } of files) manifest.platforms[platform] = entry;
for (const file of files) console.log(`${file.platform.padEnd(8)} ${file.version.padEnd(8)} ${file.file} ${file.size} ${file.sha256}`);
if (dryRun) { console.log(JSON.stringify(manifest, null, 2)); process.exit(0); }

for (const file of files) {
  const state = await put(file.key, file.bytes, "application/octet-stream", false);
  // Read the object back so the manifest never points at a missing or different file.
  const check = await get(file.key);
  const remote = Buffer.from(await check.arrayBuffer());
  if (!check.ok || createHash("sha256").update(remote).digest("hex") !== file.sha256) throw new Error(`${file.key} 读回校验失败`);
  console.log(`${state === "exists" ? "已存在且一致" : "已上传并校验"}：${file.key}`);
}
await put(manifestKey, Buffer.from(JSON.stringify(manifest, null, 2)), "application/json", true);
console.log(`发布清单已更新：${tag}`);
