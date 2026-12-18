// Reproducible platform icons from the original NexBot vector mark.
import { createRequire } from "node:module";
import { readFileSync, writeFileSync, realpathSync, copyFileSync } from "node:fs";
import { deflateSync } from "node:zlib";
const require = createRequire(realpathSync("node_modules/pdfjs-dist/package.json"));
const { createCanvas, loadImage } = require("@napi-rs/canvas");
const source = "src/personal/assets/nexbot-mark.svg";
const iosOnly = process.argv.includes("--ios-only");
const mark = await loadImage(readFileSync(source));
// iOS uses the plush app icon (light and dark appearance); the vector mark stays for small sizes and other platforms.
const appIcon = await loadImage(readFileSync("src/personal/assets/nexbot-app-icon.png"));
const appIconDark = await loadImage(readFileSync("src/personal/assets/nexbot-app-icon-dark.png"));
const render = (size) => { const canvas = createCanvas(size, size); canvas.getContext("2d").drawImage(mark, 0, 0, size, size); return canvas.toBuffer("image/png"); };

// App Store Connect rejects iOS AppIcon PNGs that contain an alpha channel (ITMS-90717).
// Encode a true 24-bit RGB PNG (colorType=2) flattened onto solid white.
const crcTable = new Uint32Array(256);
for (let n = 0; n < 256; n++) {
  let c = n;
  for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
  crcTable[n] = c >>> 0;
}
function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) c = crcTable[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}
function pngChunk(type, data) {
  const len = Buffer.alloc(4); len.writeUInt32BE(data.length, 0);
  const tag = Buffer.from(type, "ascii");
  const crc = Buffer.alloc(4); crc.writeUInt32BE(crc32(Buffer.concat([tag, data])), 0);
  return Buffer.concat([len, tag, data, crc]);
}
function renderOpaqueRgbPng(size, background = "#FFFFFF", image = mark) {
  const canvas = createCanvas(size, size);
  const ctx = canvas.getContext("2d");
  ctx.fillStyle = background;
  ctx.fillRect(0, 0, size, size);
  ctx.drawImage(image, 0, 0, size, size);
  const rgba = ctx.getImageData(0, 0, size, size).data;
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0); ihdr.writeUInt32BE(size, 4); ihdr[8] = 8; ihdr[9] = 2;
  const stride = 1 + size * 3;
  const raw = Buffer.alloc(stride * size);
  for (let y = 0; y < size; y++) {
    const rowOff = y * stride;
    raw[rowOff] = 0;
    for (let x = 0; x < size; x++) {
      const src = (y * size + x) * 4, dst = rowOff + 1 + x * 3;
      raw[dst] = rgba[src]; raw[dst + 1] = rgba[src + 1]; raw[dst + 2] = rgba[src + 2];
    }
  }
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), pngChunk("IHDR", ihdr), pngChunk("IDAT", deflateSync(raw, { level: 9 })), pngChunk("IEND", Buffer.alloc(0))]);
}

writeFileSync("apps/apple/NexBotiOS/AppIcon.xcassets/AppIcon.appiconset/AppIcon.png", renderOpaqueRgbPng(1024, "#F6F6F3", appIcon));
writeFileSync("apps/apple/NexBotiOS/AppIcon.xcassets/AppIcon.appiconset/AppIcon-Dark.png", renderOpaqueRgbPng(1024, "#0B0C10", appIconDark));
if (iosOnly) {
  console.log("Generated opaque RGB iOS AppIcon (1024x1024).");
  process.exit(0);
}
const sizes = [16, 24, 32, 48, 64, 128, 256];
const images = sizes.map(render), header = Buffer.alloc(6 + sizes.length * 16);
header.writeUInt16LE(1, 2); header.writeUInt16LE(sizes.length, 4);
let offset = header.length;
images.forEach((png, i) => { const entry = 6 + i * 16; header[entry] = sizes[i] % 256; header[entry + 1] = sizes[i] % 256; header.writeUInt16LE(1, entry + 4); header.writeUInt16LE(32, entry + 6); header.writeUInt32LE(png.length, entry + 8); header.writeUInt32LE(offset, entry + 12); offset += png.length; });
writeFileSync("build/nexbot-icon.ico", Buffer.concat([header, ...images]));
const chunks = [["icp4", 16], ["icp5", 32], ["icp6", 64], ["ic07", 128], ["ic08", 256], ["ic09", 512], ["ic10", 1024]].map(([type, size]) => { const png = render(size), chunk = Buffer.alloc(8); chunk.write(type); chunk.writeUInt32BE(png.length + 8, 4); return Buffer.concat([chunk, png]); });
const icns = Buffer.alloc(8); icns.write("icns"); icns.writeUInt32BE(8 + chunks.reduce((sum, chunk) => sum + chunk.length, 0), 4);
writeFileSync("build/nexbot-icon.icns", Buffer.concat([icns, ...chunks]));
writeFileSync("electron/client/nexbot-icon.png", render(512));
copyFileSync(source, "electron/client/nexbot-mark.svg");
console.log("Generated NexBot Windows, macOS, iOS and window icons.");
