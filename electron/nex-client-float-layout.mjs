// All coordinates are Electron screen DIPs, including on displays left of the primary one.
// The anchor is the centre of the collapsed ball. Opening a larger surface never moves it.
const radius = 32;
const clamp = (value, min, max) => Math.max(min, Math.min(max, Math.round(value)));

export function floatLayout(area, anchor, chat, view) {
  const { x, y, width, height } = area;
  const right = anchor.x >= x + width / 2;
  const bottom = anchor.y >= y + height / 2;
  const compact = view.mode === "orb";
  const size = compact ? { width: 64, height: 64 }
    : view.mode === "list" ? { width: 348, height: 440 }
      : view.wide ? { width: 660, height: 640 } : chat;
  const w = Math.min(size.width, width), h = Math.min(size.height, height);
  const left = clamp(anchor.x + (right ? radius - w : -radius), x, x + width - w);
  const top = clamp(anchor.y + (bottom ? radius - h : -radius), y, y + height - h);
  const edge = view.mode === "orb" && (left === x || left + w === x + width);
  const body = { x: 0, y: 0, width: w, height: h };
  const bounds = { x: left, y: top, width: w, height: h };
  let preview, card;
  // The padded orb and card touch, so the cursor can cross the gap without
  // activating the desktop. Only their two rectangles receive mouse events.
  if (compact && view.cardHeight && width > w) {
    const cw = Math.min(292, right ? left - x : x + width - left - w);
    const ch = Math.min(view.cardHeight, height);
    const cy = clamp(top + (h - ch) / 2, y, y + height - ch);
    bounds.x = right ? left - cw : left;
    bounds.y = Math.min(top, cy);
    bounds.width = w + cw;
    bounds.height = Math.max(top + h, cy + ch) - bounds.y;
    body.x = left - bounds.x;
    body.y = top - bounds.y;
    card = { x: right ? 0 : w, y: cy - bounds.y, width: cw, height: ch };
  } else if (compact && view.preview && height >= 260) {
    const pw = Math.min(346, width), ph = 102;
    const px = clamp(right ? left + w - pw : left, x, x + width - pw);
    const py = top - y >= ph ? top - ph : top + h;
    bounds.x = Math.min(left, px);
    bounds.y = Math.min(top, py);
    bounds.width = Math.max(left + w, px + pw) - bounds.x;
    bounds.height = h + ph;
    body.x = left - bounds.x;
    body.y = top - bounds.y;
    preview = { x: px - bounds.x, y: py - bounds.y, width: pw, height: ph };
  }
  return { bounds, body, preview, card, right, edge };
}

// Inverse of the layout above. Dock only when released near an edge, so a drag
// can cross the seam between monitors without sticking to it.
export function anchorForBody(area, body, snap) {
  const right = body.x + body.width / 2 >= area.x + area.width / 2;
  const bottom = body.y + body.height / 2 >= area.y + area.height / 2;
  let x = right ? body.x + body.width - radius : body.x + radius;
  const y = bottom ? body.y + body.height - radius : body.y + radius;
  if (snap && body.x - area.x < 28) x = area.x + radius;
  else if (snap && area.x + area.width - body.x - body.width < 28) x = area.x + area.width - radius;
  return {
    x: clamp(x, area.x + radius, area.x + area.width - radius),
    y: clamp(y, area.y + radius, area.y + area.height - radius),
  };
}

export function resizeFloat(area, start, edge, dx, dy) {
  const west = edge.endsWith("w"), north = edge.startsWith("n");
  const maxWidth = west ? start.x + start.width - area.x : area.x + area.width - start.x;
  const maxHeight = north ? start.y + start.height - area.y : area.y + area.height - start.y;
  const width = clamp(start.width + (west ? -dx : dx), Math.min(338, maxWidth), maxWidth);
  const height = clamp(start.height + (north ? -dy : dy), Math.min(380, maxHeight), maxHeight);
  return { x: start.x + (west ? start.width - width : 0), y: start.y + (north ? start.height - height : 0), width, height };
}
