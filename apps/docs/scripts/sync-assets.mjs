import { copyFile, mkdir, readdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';

const screenshotsSource = fileURLToPath(new URL('../../../docs/screenshots/', import.meta.url));
const screenshotsTarget = fileURLToPath(new URL('../public/screenshots/', import.meta.url));
const iconSource = new URL('../../../public/brand/', import.meta.url);
const iconTarget = new URL('../public/brand/', import.meta.url);

await mkdir(screenshotsTarget, { recursive: true });

for (const name of await readdir(screenshotsSource)) {
  if (!/\.(png|jpe?g|webp)$/i.test(name)) continue;
  await copyFile(`${screenshotsSource}/${name}`, `${screenshotsTarget}/${name}`);
}

await mkdir(iconTarget, { recursive: true });
for (const name of ['favicon.png', 'favicon-dark.png', 'apple-touch-icon.png']) {
  await copyFile(new URL(name, iconSource), new URL(name, iconTarget));
}
