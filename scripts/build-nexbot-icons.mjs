// Export the checked-in NexBot artwork. No app build or platform SDK is needed.
import { createRequire } from "node:module";
import { readFileSync, writeFileSync, realpathSync } from "node:fs";

const require = createRequire(realpathSync("node_modules/pdfjs-dist/package.json"));
const { createCanvas, loadImage } = require("@napi-rs/canvas");
const ios = "apps/apple/NexBotiOS/AppIcon.xcassets/AppIcon.appiconset";
const marks = "apps/apple/Shared/Assets.xcassets";

// iOS applies its own mask. Keep the approved 24-bit RGB PNGs byte-for-byte.
function artwork(name) {
  const file = `src/personal/assets/${name}.png`;
  const png = readFileSync(file);
  if (png.toString("ascii", 1, 4) !== "PNG" || png.readUInt32BE(16) !== 1024 ||
      png.readUInt32BE(20) !== 1024 || png[24] !== 8 || png[25] !== 2) {
    throw new Error(`${file} must be a 1024×1024 RGB PNG without alpha`);
  }
  return png;
}

// iOS shows the app icon in every notification and fills any transparency itself. The whole plush on the
// banner's own light and dark tone reads as the plush alone.
writeFileSync(`${ios}/AppIcon.png`, artwork("nexbot-ios-icon"));
writeFileSync(`${ios}/AppIcon-Dark.png`, artwork("nexbot-ios-icon-dark"));
if (process.argv.includes("--ios-only")) process.exit(0);
const light = artwork("nexbot-app-icon");
const dark = artwork("nexbot-app-icon-dark");

// Reduce in stages so the long fur doesn't alias at tray and favicon sizes.
function resize(image, size) {
  let source = image;
  do {
    const side = Math.max(size, Math.ceil(source.width / 2));
    const canvas = createCanvas(side, side);
    const ctx = canvas.getContext("2d");
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(source, 0, 0, side, side);
    source = canvas;
  } while (source.width > size);
  return source;
}

// Desktop icons and standalone brand marks need their own transparent corners.
// Leave the standard 100 px margin around the macOS Dock tile.
function tile(image, inset = 0) {
  const result = createCanvas(1024, 1024);
  const ctx = result.getContext("2d");
  const side = 1024 - 2 * inset;
  ctx.beginPath();
  ctx.roundRect(inset, inset, side, side, side * 0.224);
  if (inset) {
    ctx.save();
    ctx.shadowBlur = 28;
    ctx.shadowOffsetY = 12;
    ctx.shadowColor = "rgba(0,0,0,0.24)";
    ctx.fill();
    ctx.restore();
  }
  ctx.clip();
  ctx.drawImage(image, inset, inset, side, side);
  return result;
}

function pngAt(source, size) {
  return resize(source, size).toBuffer("image/png");
}

const day = await loadImage(light);
const night = await loadImage(dark);
const desktop = tile(day);
const desktopDark = tile(night);
writeFileSync("public/brand/apple-touch-icon.png", pngAt(day, 180));
for (const [rounded, suffix] of [[desktop, ""], [desktopDark, "-dark"]]) {
  writeFileSync(`public/brand/favicon${suffix}.png`, pngAt(rounded, 64));
  writeFileSync(`electron/client/nexbot-icon${suffix}.png`, pngAt(rounded, 512));
}

// In-app marks are the plush alone, so NexBot and NexAgent look the same on every surface and theme.
// Eye placement is `plushArt` in shared/plush-art.ts, enlarged as it is for every small avatar.
for (const [name, id, x, y, width, tilt] of [["NexBotMark", "blue", 41.4, 54.2, 42, -9.4], ["NexAgentMark", "green", 45.53, 50.27, 42.1, 8.6]]) {
  const [body, eyes] = await Promise.all([id, `${id}-eyes`].map(file => loadImage(`public/companions/plush/${file}.webp`)));
  const mark = createCanvas(512, 512), ctx = mark.getContext("2d");
  const fit = 512 / Math.max(body.width, body.height), w = 5.12 * width * 1.11, h = w * eyes.height / eyes.width;
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(body, (512 - body.width * fit) / 2, (512 - body.height * fit) / 2, body.width * fit, body.height * fit);
  ctx.translate(5.12 * x, 5.12 * y);
  ctx.rotate(tilt * Math.PI / 180);
  ctx.drawImage(eyes, -w / 2, -h / 2, w, h);
  writeFileSync(`public/brand/${name === "NexBotMark" ? "nexbot" : "nexagent"}-mark.webp`, resize(mark, 256).toBuffer("image/webp", 92));
  // The Apple apps draw NexAgent from the companion layers, so only NexBot needs an asset.
  if (name === "NexBotMark") writeFileSync(`${marks}/NexBotMark.imageset/NexBotMark.png`, pngAt(mark, 256));
}

const sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256];
const images = sizes.map(size => pngAt(desktop, size));
const header = Buffer.alloc(6 + sizes.length * 16);
header.writeUInt16LE(1, 2);
header.writeUInt16LE(sizes.length, 4);
let offset = header.length;
images.forEach((png, i) => {
  const entry = 6 + i * 16;
  header[entry] = header[entry + 1] = sizes[i] % 256;
  header.writeUInt16LE(1, entry + 4);
  header.writeUInt16LE(32, entry + 6);
  header.writeUInt32LE(png.length, entry + 8);
  header.writeUInt32LE(offset, entry + 12);
  offset += png.length;
});
writeFileSync("build/nexbot-icon.ico", Buffer.concat([header, ...images]));

const dock = tile(day, 100);
const types = { icp4: 16, icp5: 32, icp6: 64, ic07: 128, ic08: 256, ic09: 512, ic10: 1024 };
const chunks = Object.entries(types).map(([type, size]) => {
  const png = pngAt(dock, size);
  const chunk = Buffer.alloc(8);
  chunk.write(type);
  chunk.writeUInt32BE(png.length + 8, 4);
  return Buffer.concat([chunk, png]);
});
const icns = Buffer.alloc(8);
icns.write("icns");
icns.writeUInt32BE(8 + chunks.reduce((sum, chunk) => sum + chunk.length, 0), 4);
writeFileSync("build/nexbot-icon.icns", Buffer.concat([icns, ...chunks]));
