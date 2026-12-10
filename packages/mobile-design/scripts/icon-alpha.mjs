import { readFileSync } from "node:fs";
import { inflateImageData, pngChunks, unfilterScanlines } from "./png-utils.mjs";

function invalid(message) { throw new Error(`Invalid icon PNG: ${message}`); }

function unfilteredRgba(png) {
  const chunks = pngChunks(png);
  const width = png.readUInt32BE(16);
  const height = png.readUInt32BE(20);
  if (png[24] !== 8) invalid("expected 8-bit depth");
  if (png[25] !== 6) invalid("expected RGBA color type");
  if (png[28] !== 0) invalid("expected noninterlaced PNG");
  return unfilterScanlines(inflateImageData(chunks), width, height);
}

export function icoFrameAlphas(file) {
  const ico = readFileSync(file);
  if (ico.readUInt16LE(2) !== 1) throw new Error("Invalid icon: expected ICO format");
  return Array.from({ length: ico.readUInt16LE(4) }, (_, index) => {
    const entry = 6 + index * 16;
    const length = ico.readUInt32LE(entry + 8);
    const offset = ico.readUInt32LE(entry + 12);
    return [...unfilteredRgba(ico.subarray(offset, offset + length)).filter((_, pixel) => pixel % 4 === 3)];
  });
}

export function verifyIcoTransparency(file) {
  const frames = icoFrameAlphas(file);
  if (!frames.length) throw new Error(`Invalid icon: no frames in ${file}`);
  for (const [index, alphas] of frames.entries()) {
    if (!alphas.includes(0) || !alphas.includes(255) || !alphas.some(alpha => alpha > 0 && alpha < 255)) {
      throw new Error(`Windows icon frame ${index + 1} must have transparent, opaque, and antialiased pixels`);
    }
  }
}
