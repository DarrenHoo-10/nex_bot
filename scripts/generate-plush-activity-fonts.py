#!/usr/bin/env python3
"""Generate Apple sbix color sprite fonts for iOS Dynamic Island / Live Activity plush animations.

Renders poses directly from `public/companions/plush/blue.webp` and `blue-eyes.webp`
using the exact eye placement from `apps/apple/Shared/PlushTabIcon.swift`, then packs
unique PNG frames into compact sbix TrueType fonts with OpenType `calt` rules so
`Text(timerInterval:countsDown:false)` displays only the final (ones-place second) frame.

Usage:
    python scripts/generate-plush-activity-fonts.py [--preview path/to/sheet.png]
"""

from __future__ import annotations

import argparse
import io
from dataclasses import dataclass
from pathlib import Path
from typing import Sequence

from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
from fontTools.fontBuilder import FontBuilder
from fontTools.ttLib import newTable
from fontTools.ttLib.tables._g_l_y_f import Glyph
from fontTools.ttLib.tables.sbixGlyph import Glyph as SbixGlyph
from fontTools.ttLib.tables.sbixStrike import Strike as SbixStrike
from PIL import Image, ImageDraw

REPO_ROOT = Path(__file__).resolve().parent.parent
PLUSH_DIR = REPO_ROOT / "public" / "companions" / "plush"
OUT_DIR = REPO_ROOT / "apps" / "apple" / "NexActivityWidget" / "Fonts"

# Exact Bot eye geometry from apps/apple/Shared/PlushTabIcon.swift & NexActivityWidget.swift
EYE_X = 0.414
EYE_Y = 0.542
EYE_WIDTH_RATIO = 0.466
EYE_TILT_DEG = -9.4  # SwiftUI degrees (negative = counter-clockwise)

# Font & bitmap strike metrics (96px >= @3x of 26pt headerFace)
UNITS_PER_EM = 1000
ASCENT = 850
DESCENT = -150
STRIKE_PPEM = 96
ORIGIN_OFFSET_Y = -round((-DESCENT / UNITS_PER_EM) * STRIKE_PPEM)  # -14
RENDER_SUPERSAMPLE = 4  # Render at 384x384 then Lanczos downscale to 96x96
BODY_FIT_SCALE = 0.90   # Leave margin so +/-9 deg tilt and hop never clip edges


@dataclass(frozen=True)
class PoseSpec:
    name: str
    tilt_deg: float = 0.0      # SwiftUI degrees (positive = clockwise)
    body_scale: float = 1.0
    dy: float = 0.0            # Vertical body shift as fraction of canvas (+down, -up)
    eye_scale_x: float = 1.0
    eye_scale_y: float = 1.0
    gaze_x: float = 0.0        # Fraction of canvas (+right)
    gaze_y: float = 0.0        # Fraction of canvas (+down)
    closed_lid: bool = False   # Draw crisp curved closed eyelids for blinks


# 10-second loop for "working" (focused work + gentle head tilts & occasional blinks)
WORKING_POSES: tuple[PoseSpec, ...] = (
    PoseSpec("base", tilt_deg=-2.5, eye_scale_x=0.98, eye_scale_y=0.88, gaze_x=-0.012, gaze_y=0.048),
    PoseSpec("look_right", tilt_deg=6.0, eye_scale_x=0.99, eye_scale_y=0.92, gaze_x=0.030, gaze_y=0.034),
    PoseSpec("blink", tilt_deg=-2.0, dy=0.014, gaze_x=-0.010, gaze_y=0.050, closed_lid=True),
    PoseSpec("nod", tilt_deg=-8.0, dy=-0.014, eye_scale_x=1.00, eye_scale_y=0.96, gaze_x=-0.024, gaze_y=0.020),
    PoseSpec("look_up", tilt_deg=2.5, dy=-0.010, eye_scale_x=1.01, eye_scale_y=0.98, gaze_x=0.016, gaze_y=-0.014),
    PoseSpec("blink_soft", tilt_deg=-3.0, dy=0.010, gaze_x=-0.012, gaze_y=0.048, closed_lid=True),
)
# Digit 0..9 -> index into WORKING_POSES
WORKING_SEQUENCE: tuple[int, ...] = (0, 0, 1, 0, 2, 0, 3, 0, 4, 5)

# 10-second loop for "waiting" (curious head tilts left/right + bright eyes + gentle hop & blink)
WAITING_POSES: tuple[PoseSpec, ...] = (
    PoseSpec("eager_left", tilt_deg=-8.5, dy=-0.008, eye_scale_x=1.05, eye_scale_y=1.12, gaze_x=-0.004, gaze_y=-0.032),
    PoseSpec("eager_right", tilt_deg=7.5, dy=-0.008, eye_scale_x=1.05, eye_scale_y=1.10, gaze_x=0.030, gaze_y=-0.026),
    PoseSpec("blink_eager", tilt_deg=-7.5, dy=0.010, gaze_x=-0.004, gaze_y=-0.018, closed_lid=True),
    PoseSpec("hop", tilt_deg=-4.0, body_scale=1.02, dy=-0.022, eye_scale_x=1.06, eye_scale_y=1.15, gaze_x=0.004, gaze_y=-0.040),
)
# Digit 0..9 -> index into WAITING_POSES
WAITING_SEQUENCE: tuple[int, ...] = (0, 0, 1, 0, 2, 3, 0, 1, 2, 0)


def draw_closed_lids(size: int, eye_w: float, eye_h: float) -> Image.Image:
    """Render soft curved closed eyelids matching CurvedEyesShape(happy: false) for blinks."""
    layer = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    draw = ImageDraw.Draw(layer)
    # Build eyelids on a local eye box, then rotate & paste
    pad = max(8, int(round(eye_w * 0.25)))
    box_w = int(round(eye_w)) + pad * 2
    box_h = int(round(eye_h)) + pad * 2
    eye_img = Image.new("RGBA", (box_w, box_h), (0, 0, 0, 0))
    ed = ImageDraw.Draw(eye_img)

    stroke_w = max(4, int(round(eye_w * 0.145)))
    shadow_offset = max(2, int(round(size * 0.012)))
    half_span = eye_w * 0.135
    base_y = pad + eye_h * 0.48
    ctrl_y = pad + eye_h * 0.72

    def quad_points(cx: float, oy: float) -> list[tuple[float, float]]:
        x0, y0 = cx - half_span, base_y + oy
        x1, y1 = cx, ctrl_y + oy
        x2, y2 = cx + half_span, base_y + oy
        pts = []
        steps = 20
        for i in range(steps + 1):
            t = i / steps
            u = 1.0 - t
            x = u * u * x0 + 2 * u * t * x1 + t * t * x2
            y = u * u * y0 + 2 * u * t * y1 + t * t * y2
            pts.append((x, y))
        return pts

    for ratio in (0.22, 0.78):
        cx = pad + eye_w * ratio
        # Subtle shadow underneath
        s_pts = quad_points(cx, shadow_offset)
        ed.line(s_pts, fill=(13, 31, 97, 115), width=stroke_w, joint="curve")
        for px, py in (s_pts[0], s_pts[-1]):
            r = stroke_w / 2.0
            ed.ellipse((px - r, py - r, px + r, py + r), fill=(13, 31, 97, 115))
        # Crisp bright eyelid stroke with rounded caps
        pts = quad_points(cx, 0.0)
        ed.line(pts, fill=(246, 250, 255, 255), width=stroke_w, joint="curve")
        for px, py in (pts[0], pts[-1]):
            r = stroke_w / 2.0
            ed.ellipse((px - r, py - r, px + r, py + r), fill=(246, 250, 255, 255))

    return eye_img


def render_pose(body_src: Image.Image, eyes_src: Image.Image, pose: PoseSpec) -> Image.Image:
    """Render one 96x96 RGBA pose matching SwiftUI PlushActivityFace."""
    hi = STRIKE_PPEM * RENDER_SUPERSAMPLE
    canvas = Image.new("RGBA", (hi, hi), (0, 0, 0, 0))

    # Build unrotated upright plush on an inner square matching BODY_FIT_SCALE * pose.body_scale
    unit = hi * BODY_FIT_SCALE * pose.body_scale
    unit_i = int(round(unit))
    base = Image.new("RGBA", (hi, hi), (0, 0, 0, 0))

    body_resized = body_src.resize((unit_i, unit_i), Image.Resampling.LANCZOS)
    bx = (hi - unit_i) // 2
    by = (hi - unit_i) // 2
    base.alpha_composite(body_resized, (bx, by))

    eye_w = unit * EYE_WIDTH_RATIO
    eye_h = eye_w * (eyes_src.height / eyes_src.width)
    eye_cx = bx + unit * (EYE_X + pose.gaze_x)
    eye_cy = by + unit * (EYE_Y + pose.gaze_y)

    if pose.closed_lid:
        eye_img = draw_closed_lids(hi, eye_w, eye_h)
    else:
        scaled_w = max(2, int(round(eye_w * pose.eye_scale_x)))
        scaled_h = max(2, int(round(eye_h * pose.eye_scale_y)))
        eye_img = eyes_src.resize((scaled_w, scaled_h), Image.Resampling.LANCZOS)

    # PIL rotate(+angle) is counter-clockwise; SwiftUI positive angle is clockwise -> negate
    eye_rot = eye_img.rotate(-EYE_TILT_DEG, resample=Image.Resampling.BICUBIC, expand=True)
    ex = int(round(eye_cx - eye_rot.width / 2.0))
    ey = int(round(eye_cy - eye_rot.height / 2.0))
    base.alpha_composite(eye_rot, (ex, ey))

    # Apply whole-head tilt and subtle vertical bob around canvas center
    rotated = base.rotate(-pose.tilt_deg, resample=Image.Resampling.BICUBIC, expand=False)
    dy_px = int(round(pose.dy * hi))
    canvas.alpha_composite(rotated, (0, dy_px))

    return canvas.resize((STRIKE_PPEM, STRIKE_PPEM), Image.Resampling.LANCZOS)


def encode_png(image: Image.Image) -> bytes:
    buf = io.BytesIO()
    image.save(buf, format="PNG", optimize=True, compress_level=9)
    return buf.getvalue()


def build_sbix_font(
    font_name: str,
    poses: Sequence[PoseSpec],
    digit_to_pose: Sequence[int],
    body_src: Image.Image,
    eyes_src: Image.Image,
    out_path: Path,
) -> list[Image.Image]:
    assert len(digit_to_pose) == 10, "digit_to_pose must map digits 0..9"

    rendered_images = [render_pose(body_src, eyes_src, pose) for pose in poses]
    png_bytes = [encode_png(img) for img in rendered_images]

    pose_glyph_names = [f"pose{i}" for i in range(len(poses))]
    sep_chars: list[tuple[int, str]] = [
        (0x003A, "colon"),
        (0x002E, "period"),
        (0x002C, "comma"),
        (0x002D, "hyphen"),
        (0x2013, "endash"),
        (0x2212, "minus"),
        (0x0020, "space"),
        (0x00A0, "nbsp"),
        (0x202F, "nnbsp"),
        (0x2009, "thinspace"),
        (0x0068, "h"),
        (0x006D, "m"),
        (0x0073, "s"),
        (0x0048, "H"),
        (0x004D, "M"),
        (0x0053, "S"),
    ]
    sep_glyph_names = [name for _, name in sep_chars]
    glyph_order = [".notdef", "hide", *pose_glyph_names, *sep_glyph_names]

    fb = FontBuilder(UNITS_PER_EM, isTTF=True)
    fb.setupGlyphOrder(glyph_order)

    cmap: dict[int, str] = {}
    for digit, pose_idx in enumerate(digit_to_pose):
        cmap[0x0030 + digit] = pose_glyph_names[pose_idx]
    for codepoint, glyph_name in sep_chars:
        cmap[codepoint] = glyph_name
    fb.setupCharacterMap(cmap)

    # Empty glyf outlines (CoreText renders sbix bitmaps exclusively when sbix.flags == 1)
    fb.setupGlyf({name: Glyph() for name in glyph_order})

    metrics: dict[str, tuple[int, int]] = {".notdef": (0, 0), "hide": (0, 0)}
    for name in pose_glyph_names:
        metrics[name] = (UNITS_PER_EM, 0)
    for name in sep_glyph_names:
        metrics[name] = (0, 0)
    fb.setupHorizontalMetrics(metrics)
    fb.setupHorizontalHeader(ascent=ASCENT, descent=DESCENT, lineGap=0)

    fb.setupNameTable(
        {
            "familyName": font_name,
            "styleName": "Regular",
            "uniqueFontIdentifier": f"cn.nexorai.nexbot.{font_name}",
            "fullName": font_name,
            "version": "Version 1.0",
            "psName": font_name,
        }
    )
    fb.setupOS2(
        version=4,
        sTypoAscender=ASCENT,
        sTypoDescender=DESCENT,
        sTypoLineGap=0,
        usWinAscent=ASCENT,
        usWinDescent=-DESCENT,
        fsSelection=0x00C0,  # USE_TYPO_METRICS | REGULAR
    )
    fb.setupPost()

    tt = fb.font
    tt["head"].xMin = 0
    tt["head"].yMin = DESCENT
    tt["head"].xMax = UNITS_PER_EM
    tt["head"].yMax = ASCENT

    # Build OpenType GSUB `calt` so every digit before another digit or separator collapses to zero-width `hide`.
    fea = f"""
languagesystem DFLT dflt;
languagesystem latn dflt;

@POSES = [{" ".join(pose_glyph_names)}];
@SEPS = [{" ".join(sep_glyph_names)}];

lookup HideNonLastPose {{
    sub @POSES' @POSES by hide;
    sub @POSES' @SEPS by hide;
}} HideNonLastPose;

feature calt {{
    lookup HideNonLastPose;
}} calt;
"""
    addOpenTypeFeaturesFromString(tt, fea)

    # Build Apple sbix color bitmap strike
    sbix = newTable("sbix")
    sbix.version = 1
    sbix.flags = 1  # bit 0 = 1, bit 1 = 0 -> draw bitmaps only
    strike = SbixStrike()
    strike.ppem = STRIKE_PPEM
    strike.resolution = 72
    strike.glyphs = {}
    for name in glyph_order:
        g = SbixGlyph(glyphName=name)
        g.graphicType = None
        g.imageData = b""
        strike.glyphs[name] = g
    for name, data in zip(pose_glyph_names, png_bytes):
        g = SbixGlyph(glyphName=name)
        g.graphicType = "png "
        g.originOffsetX = 0
        g.originOffsetY = ORIGIN_OFFSET_Y
        g.imageData = data
        strike.glyphs[name] = g
    sbix.strikes = {STRIKE_PPEM: strike}
    tt["sbix"] = sbix

    out_path.parent.mkdir(parents=True, exist_ok=True)
    tt.save(str(out_path))
    return rendered_images


def save_preview_sheet(
    working_imgs: Sequence[Image.Image],
    waiting_imgs: Sequence[Image.Image],
    out_path: Path,
) -> None:
    cols = max(len(WORKING_SEQUENCE), len(WAITING_SEQUENCE))
    cell = STRIKE_PPEM
    pad = 12
    w = pad + cols * (cell + pad)
    h = pad + 2 * (cell + pad + 18)
    sheet = Image.new("RGBA", (w, h), (16, 18, 22, 255))
    draw = ImageDraw.Draw(sheet)

    rows = [
        ("working (0..9s)", WORKING_SEQUENCE, working_imgs),
        ("waiting (0..9s)", WAITING_SEQUENCE, waiting_imgs),
    ]
    for r_idx, (label, seq, imgs) in enumerate(rows):
        y0 = pad + r_idx * (cell + pad + 18)
        draw.text((pad, y0), label, fill=(210, 220, 235, 255))
        for c_idx, pose_idx in enumerate(seq):
            x0 = pad + c_idx * (cell + pad)
            y_img = y0 + 18
            draw.rounded_rectangle(
                (x0, y_img, x0 + cell - 1, y_img + cell - 1),
                radius=16,
                fill=(0, 0, 0, 255),
                outline=(55, 65, 80, 255),
            )
            sheet.alpha_composite(imgs[pose_idx], (x0, y_img))
    out_path.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(str(out_path))


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--preview", type=Path, default=None, help="Optional contact sheet PNG path")
    args = parser.parse_args()

    body_src = Image.open(PLUSH_DIR / "blue.webp").convert("RGBA")
    eyes_src = Image.open(PLUSH_DIR / "blue-eyes.webp").convert("RGBA")

    working_out = OUT_DIR / "NexPlushWorking.ttf"
    waiting_out = OUT_DIR / "NexPlushWaiting.ttf"

    working_imgs = build_sbix_font("NexPlushWorking", WORKING_POSES, WORKING_SEQUENCE, body_src, eyes_src, working_out)
    waiting_imgs = build_sbix_font("NexPlushWaiting", WAITING_POSES, WAITING_SEQUENCE, body_src, eyes_src, waiting_out)

    print(f"Generated {working_out.relative_to(REPO_ROOT)} ({working_out.stat().st_size:,} bytes)")
    print(f"Generated {waiting_out.relative_to(REPO_ROOT)} ({waiting_out.stat().st_size:,} bytes)")

    if args.preview:
        save_preview_sheet(working_imgs, waiting_imgs, args.preview)
        print(f"Saved preview sheet to {args.preview}")


if __name__ == "__main__":
    main()
