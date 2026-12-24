export type VideoFitMode = "auto" | "fit" | "fill";

export interface FrameMargins {
  top: number;
  bottom: number;
  left: number;
  right: number;
  meanLuma: number;
}

const BLACK_CHANNEL_MAX = 18;
const DARK_PIXEL_FRACTION_MIN = 0.98;
const MIN_FRAME_LUMA = 18;
const MAX_MARGIN_FRACTION = 0.35;
const MAX_ASYMMETRY = 0.04;
const MIN_EFFECTIVE_MARGIN = 0.03;

/**
 * Inspects a downscaled RGBA frame buffer and returns normalized baked-in
 * letterbox/pillarbox margins when the frame is bright enough and bars are symmetric.
 */
export function detectFrameMargins(
  rgba: Uint8ClampedArray | Uint8Array,
  width: number,
  height: number,
): FrameMargins | null {
  if (width < 16 || height < 16 || rgba.length < width * height * 4) {
    return null;
  }

  let lumaSum = 0;
  const totalPixels = width * height;
  for (let i = 0; i < totalPixels * 4; i += 4) {
    lumaSum += Math.max(rgba[i], rgba[i + 1], rgba[i + 2]);
  }
  const meanLuma = lumaSum / totalPixels;
  if (meanLuma < MIN_FRAME_LUMA) {
    return null;
  }

  const isRowDark = (y: number): boolean => {
    let dark = 0;
    const rowStart = y * width * 4;
    for (let x = 0; x < width; x++) {
      const i = rowStart + x * 4;
      if (Math.max(rgba[i], rgba[i + 1], rgba[i + 2]) <= BLACK_CHANNEL_MAX) {
        dark += 1;
      }
    }
    return dark / width >= DARK_PIXEL_FRACTION_MIN;
  };

  const isColDark = (x: number): boolean => {
    let dark = 0;
    for (let y = 0; y < height; y++) {
      const i = (y * width + x) * 4;
      if (Math.max(rgba[i], rgba[i + 1], rgba[i + 2]) <= BLACK_CHANNEL_MAX) {
        dark += 1;
      }
    }
    return dark / height >= DARK_PIXEL_FRACTION_MIN;
  };

  const maxY = Math.floor(height * MAX_MARGIN_FRACTION);
  const maxX = Math.floor(width * MAX_MARGIN_FRACTION);

  let topPx = 0;
  while (topPx < maxY && isRowDark(topPx)) topPx += 1;
  let bottomPx = 0;
  while (bottomPx < maxY && isRowDark(height - 1 - bottomPx)) bottomPx += 1;
  let leftPx = 0;
  while (leftPx < maxX && isColDark(leftPx)) leftPx += 1;
  let rightPx = 0;
  while (rightPx < maxX && isColDark(width - 1 - rightPx)) rightPx += 1;

  let top = topPx / height;
  let bottom = bottomPx / height;
  let left = leftPx / width;
  let right = rightPx / width;

  if (Math.abs(top - bottom) > MAX_ASYMMETRY || top < MIN_EFFECTIVE_MARGIN || bottom < MIN_EFFECTIVE_MARGIN) {
    top = 0;
    bottom = 0;
  }
  if (Math.abs(left - right) > MAX_ASYMMETRY || left < MIN_EFFECTIVE_MARGIN || right < MIN_EFFECTIVE_MARGIN) {
    left = 0;
    right = 0;
  }

  return { top, bottom, left, right, meanLuma };
}

/**
 * Returns the CSS transform scale for an `object-contain` video element.
 * - `fit`: always 1.0 (shows full encoded frame).
 * - `auto`: removes windowboxing up to the largest scale that crops ZERO active picture.
 * - `fill`: removes baked-in bars and fills the full viewport edge-to-edge.
 */
export function computeVideoScale(
  viewportW: number,
  viewportH: number,
  videoW: number,
  videoH: number,
  margins: FrameMargins | null,
  mode: VideoFitMode,
): number {
  if (mode === "fit" || viewportW <= 0 || viewportH <= 0 || videoW <= 0 || videoH <= 0) {
    return 1;
  }

  const baseScale = Math.min(viewportW / videoW, viewportH / videoH);
  const renderedW = videoW * baseScale;
  const renderedH = videoH * baseScale;

  const activeWFrac = margins ? Math.max(0.3, 1 - margins.left - margins.right) : 1;
  const activeHFrac = margins ? Math.max(0.3, 1 - margins.top - margins.bottom) : 1;

  const activeW = renderedW * activeWFrac;
  const activeH = renderedH * activeHFrac;

  if (mode === "auto") {
    const noCropScale = Math.min(viewportW / activeW, viewportH / activeH);
    return Math.min(1.45, Math.max(1, noCropScale));
  }

  const coverScale = Math.max(viewportW / activeW, viewportH / activeH);
  return Math.min(1.6, Math.max(1, coverScale));
}

export function nextVideoFitMode(current: VideoFitMode): VideoFitMode {
  if (current === "auto") return "fill";
  if (current === "fill") return "fit";
  return "auto";
}

export function videoFitLabel(mode: VideoFitMode): string {
  if (mode === "auto") return "Smart";
  if (mode === "fill") return "Fill";
  return "Fit";
}
