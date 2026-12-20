import { createRequire } from "node:module";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { plushIds } from "../shared/personal-appearance.ts";
import { plushArt, plushEyes } from "../shared/plush-art.ts";

const require = createRequire(import.meta.url);
const pdfRequire = createRequire(require.resolve("pdfjs-dist/package.json"));
const { createCanvas, loadImage } = pdfRequire("@napi-rs/canvas");

export async function buildFeishuAvatars(root, ui) {
  const output = path.join(ui, "feishu-avatars");
  const load = async name => loadImage(await readFile(path.join(root, "public/companions/plush", `${name}.webp`)));
  await mkdir(output, { recursive: true });
  const size = 256;
  for (const id of plushIds) {
    const [body, eyes] = await Promise.all([load(id), load(plushEyes(id))]);
    const art = plushArt[id];
    const canvas = createCanvas(size, size);
    const context = canvas.getContext("2d");
    const height = size * body.height / body.width;
    context.drawImage(body, 0, (size - height) / 2, size, height);
    context.translate(size * art.x / 100, size * art.y / 100);
    context.rotate(art.tilt * Math.PI / 180);
    const w = size * art.width / 100, h = w * eyes.height / eyes.width;
    context.drawImage(eyes, -w / 2, -h / 2, w, h);
    await writeFile(path.join(output, `plush-${id}.png`), canvas.toBuffer("image/png"));
  }
}
