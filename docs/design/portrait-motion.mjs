// Original transparent animation cels, drawn in the 384px portrait coordinate system.
// Run this file to author the six artwork sheets. It never reads or rewrites the portraits.
import { createRequire } from "node:module";
import { writeFile } from "node:fs/promises";

const require = createRequire(import.meta.url);
const { createCanvas, Path2D } = createRequire(require.resolve("pdfjs-dist/package.json"))("@napi-rs/canvas");
const ink = "#171318", white = "#fff9e8", tau = 2 * Math.PI;
const clamp = x => Math.min(1, Math.max(0, x));
const phase = (t, start, end) => clamp((t - start) / (end - start));
const ease = u => u * u * (3 - 2 * u);
const envelope = (t, a, b, c, d) => ease(phase(t, a, b)) * (1 - ease(phase(t, c, d)));

function layer(ctx, x, y, angle, scale, draw) {
  if (scale <= 0.001) return;
  ctx.save();
  ctx.translate(x, y);
  ctx.rotate(angle);
  ctx.scale(scale, scale);
  draw();
  ctx.restore();
}
function fill(ctx, color, path) {
  ctx.fillStyle = color;
  ctx.fill(new Path2D(path));
}
function stroke(ctx, color, width, path) {
  ctx.lineWidth = width;
  ctx.strokeStyle = color;
  ctx.stroke(new Path2D(path));
}
function oval(ctx, color, x, y, rx, ry = rx, angle = 0) {
  ctx.fillStyle = color;
  ctx.beginPath();
  ctx.ellipse(x, y, rx, ry, angle, 0, tau);
  ctx.fill();
}
function glint(ctx, x, y, radius, angle, color = white) {
  layer(ctx, x, y, angle, radius / 20, () => {
    fill(ctx, color, "M0 -24 Q2 -3 19 0 Q2 3 0 24 Q-2 3 -19 0 Q-2 -3 0 -24");
  });
}

// Eyelids close faster than they open. Each patch follows the ink edge of the original eye.
function blink(ctx, amount, skin, patch, closed) {
  if (amount <= 0) return;
  ctx.save();
  ctx.globalAlpha = amount;
  fill(ctx, skin, patch);
  stroke(ctx, ink, 3.5, closed);
  ctx.restore();
}

function shades(ctx, t) {
  // A passing skyline and two bands of light, clipped separately to the angled lenses.
  for (const [x, y, rx, ry, a, delay] of [[245.5,139.5,27,16.8,0.37,0], [309,152,19.2,15.7,0.31,0.19]]) {
    const u = ease(phase(t - delay, 0.04, 1.6));
    layer(ctx, x, y, a, 1, () => {
      ctx.beginPath();
      ctx.ellipse(0, 0, rx, ry, 0, 0, tau);
      ctx.clip();
      ctx.globalAlpha = 0.88 * Math.sin(Math.PI * u);
      const sky = ctx.createLinearGradient(0, -17, 0, 17);
      sky.addColorStop(0, "#4e72f9");
      sky.addColorStop(0.7, "#9cf6ff");
      sky.addColorStop(1, "#ff9d54");
      ctx.fillStyle = sky;
      ctx.fillRect(-30, -20, 60, 40);
      ctx.save();
      ctx.translate(36 - 85 * u, 3);
      fill(ctx, "#141942", "M-70 20V2H-30V-6H-19V1H-11V-14H-2V-4H9V4H18V-9H33V0H54V-5H90V20Z");
      ctx.restore();
      ctx.translate(118 * u - 59, 0);
      fill(ctx, white, "M1 -19H13L-2 19H-14Z M19 -19H23L8 19H4Z");
    });
  }
  glint(ctx, 220, 123, 13 * envelope(t, 0.15, 0.36, 0.39, 0.68), -t);
  glint(ctx, 324, 139, 24 * envelope(t, 1.19, 1.52, 1.6, 2.09), t * 1.75);
  glint(ctx, 344, 119, 8 * envelope(t, 1.52, 1.75, 1.79, 2.18), t);
}

function cap(ctx, t) {
  // Inflate from a fixed point at the lips, then release the tension with a short radial pop.
  const u = phase(t, 0.08, 1.41);
  const r = 43 * (1 - (1 - u) ** 2) * (1 + 0.035 * Math.sin(11 * t));
  if (t < 1.42 && r > 0) {
    layer(ctx, 95 - 0.9 * r, 215 - 0.13 * r, 0, r / 43, () => {
      const gum = ctx.createRadialGradient(-16,-19,3, 0,0,43);
      gum.addColorStop(0, "#ffc6e8");
      gum.addColorStop(0.68, "#ff75bd");
      gum.addColorStop(1, "#f73f91");
      oval(ctx, gum, 0, 0, 43);
      stroke(ctx, "#fff1ec", 6, "M-31 -8Q-28 -23 -14 -28");
      oval(ctx, white, -3,-31,3.1);
      stroke(ctx, "#ffb3dc", 3, "M17 31Q27 26 30 17");
    });
  }
  const pop = phase(t, 1.4, 1.98);
  for (let i = 0; i < 7; i++) {
    const a = i * tau / 7 + 0.38;
    const d = 14 + (Math.abs(Math.cos(a)) > 0.7 ? 23 : 46) * (1 - (1 - pop) ** 3);
    layer(ctx, 56 + Math.cos(a) * d, 210 + Math.sin(a) * d + 17 * pop * pop, a, Math.sin(Math.PI * Math.sqrt(pop)), () => {
      stroke(ctx, i % 2 ? white : "#ff87cc", 6, "M-8 0H8");
    });
  }
  blink(ctx, envelope(t,1.34,1.42,1.54,1.72), "#fca96a",
    "M119 155Q127 141 157 144L140 158L124 161Z", "M123 152Q136 158 148 149");
}

function hoops(ctx, t) {
  // Trace the gold hoop, then let a charm swing on a damped pendulum about its lowest point.
  const u = ease(phase(t,0.06,1.08));
  const a = 4.2 - 4.4 * u;
  const x = 265 + 23 * Math.cos(a), y = 247 + 33 * Math.sin(a);
  glint(ctx, x, y, 16 * Math.sin(u * Math.PI), t * 2);
  const fall = t - 0.72;
  const swing = Math.sin(10 * fall) * 0.92 * Math.exp(-1.45 * fall);
  layer(ctx, 268, 279, swing, envelope(t,0.65,0.97,1.78,2.15), () => {
    stroke(ctx, "#ffcb12", 4.5, "M0 0V18");
    const star = "M0 6L7 21L23 24L11 35L14 51L0 43L-14 51L-11 35L-23 24L-7 21Z";
    stroke(ctx, "#a94e18", 4, star);
    fill(ctx, "#ffdc0c", star);
    glint(ctx, -5,24,7,t);
  });
  glint(ctx, 181, 150, 18 * envelope(t,0.29,0.52,0.57,0.91), -0.25);
  glint(ctx, 111, 172, 11 * envelope(t,0.5,0.71,0.76,1.07), -0.25);
  glint(ctx, 288, 252, 17 * envelope(t,1.53,1.71,1.79,2.22), t * 2);
}

function beanie(ctx, t) {
  const closed = envelope(t, 0.15,0.43,1.65,1.96);
  blink(ctx, closed, "#fbaa6e", "M218 135Q248 125 257 147L239 149L218 140Z", "M221 139Q239 151 252 143");
  blink(ctx, closed, "#f9a96d", "M282 141L297 142L296 158L283 154Z", "M283 149Q290 155 296 151");
  // Sleep marks are paths, not font glyphs. Each drifts separately.
  for (const [start, x, y, scale] of [[0.29,307,106,0.76],[0.65,316,108,1.05],[1.04,306,104,0.8]]) {
    const u = phase(t, start, start + 1.08);
    layer(ctx, x - 57 * u + 6 * Math.sin(u * tau), y - 66 * u, 0.22 - 0.55 * u, scale * envelope(u,0,0.21,0.62,1), () => {
      stroke(ctx, "#382585", 9, "M-11 -12H10L-10 12H12");
      stroke(ctx, white, 5, "M-11 -12H10L-10 12H12");
    });
  }
  glint(ctx, 284, 124, 15 * envelope(t,1.78,1.94,2,2.3), t);
}

function breeze(ctx, t) {
  const wind = envelope(t,0.02,0.5,1.53,2.3);
  // Two tapered, independently bending locks behind the temple.
  ctx.save();
  ctx.globalAlpha = wind;
  for (let i=0; i<2; i++) {
    const wave = Math.sin(5.8 * t - i * 1.3);
    const tip = 84 + i * 111 - wind * (18 + 17 * wave);
    const root = 106 + i * 63;
    const hair = new Path2D();
    hair.moveTo(136, root);
    hair.bezierCurveTo(78,root + wave * 24,87,tip - 28,4,tip);
    hair.bezierCurveTo(93,tip - 9,65,root + 29 + wave * 24,136,root);
    ctx.fillStyle = "#151218";
    ctx.fill(hair);
  }
  ctx.restore();
  const closed = envelope(t,0.49,0.59,0.66,0.84);
  blink(ctx, closed, "#fcc18f", "M143 143Q155 138 172 143L159 156H143Z", "M144 150Q154 156 167 147");
  blink(ctx, closed, "#ffc492", "M195 139Q199 117 246 122L221 138Z", "M200 133Q218 140 238 126");
  glint(ctx, 279,92,33 * envelope(t,0.42,0.83,0.93,1.43), t * 1.7);
  for (let i=0; i<3; i++) {
    const u = phase(t,0.4 + i * 0.32, 1.48 + i * 0.32);
    glint(ctx, 170 - 147*u, 73 + i*45 - Math.sin(u*Math.PI)*26, (12 - i) * Math.sin(u*Math.PI), u * 2.2);
  }
}

function beat(ctx,t) {
  // Five equalizer bands pulse to the same bass clock as the rings, with a slight phase offset.
  const gain = envelope(t,0.02,0.24,1.85,2.33);
  const pulse = (offset) => (1 + Math.cos(tau * (t - 0.21) / 0.52 - offset)) / 2;
  layer(ctx, 252,178,0.19,gain, () => {
    for (let i=-2;i<=2;i++) {
      const h = 4 + (25 - Math.abs(i) * 6) * pulse(i * 1.5);
      stroke(ctx, "#074247", 7.2, "M" + (i * 12) + " " + (-h) + "v" + (2 * h));
    }
  });
  for (let i=0; i<3; i++) {
    const u = phase(t,0.12 + i*0.52,1.18 + i*0.52);
    layer(ctx, 306 + 27 * Math.sin(u * 3.5), 179 - 97 * u, 0.26 - u * 0.68, envelope(u,0,0.17,0.67,1), () => {
      const color = i === 1 ? "#006b79" : "#132526";
      oval(ctx, color, -6,12,10,7,-0.48);
      stroke(ctx,color,5,"M1 10V-18L14 -14");
    });
    layer(ctx, 251,178,0.25,0.94 + 0.54 * u, () => {
      ctx.globalAlpha = Math.sin(Math.PI * u);
      stroke(ctx, white, 5, "M52 -32Q69 0 52 32");
    });
  }
}

for (const [name, draw] of Object.entries({ shades, cap, hoops, beanie, breeze, beat })) {
  const size = 192;
  const canvas = createCanvas(size * 8, size * 6);
  const ctx = canvas.getContext("2d");
  ctx.lineCap = ctx.lineJoin = "round";
  // The first and last cels stay empty so the static portrait and loop join cleanly.
  for (let frame=1; frame<47; frame++) {
    ctx.save();
    ctx.translate((frame % 8) * size, Math.floor(frame / 8) * size);
    ctx.scale(size / 384, size / 384);
    ctx.beginPath();
    ctx.rect(0,0,384,384);
    ctx.clip();
    draw(ctx,frame / 20);
    ctx.restore();
  }
  await writeFile(new URL("../../public/companions/plush/motion-" + name + ".webp", import.meta.url), canvas.toBuffer("image/webp", 96));
}
