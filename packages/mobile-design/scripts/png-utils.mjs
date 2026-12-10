import { inflateSync } from "node:zlib";

const pngSignature = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);

export function pngChunks(png) {
  if (!png.subarray(0, 8).equals(pngSignature)) throw new Error("Expected a PNG");
  const chunks = [];
  for (let offset = 8; offset < png.length;) {
    if (offset + 12 > png.length) throw new Error("Truncated PNG chunk");
    const length = png.readUInt32BE(offset);
    const type = png.subarray(offset + 4, offset + 8).toString("ascii");
    const end = offset + 12 + length;
    if (end > png.length) throw new Error("Truncated PNG data");
    chunks.push({ type, data: png.subarray(offset + 8, offset + 8 + length) });
    offset = end;
  }
  return chunks;
}

export function inflateImageData(chunks) {
  return inflateSync(Buffer.concat(chunks.filter(({ type }) => type === "IDAT").map(({ data }) => data)));
}

function paethPredictor(left, above, aboveLeft) {
  const estimate = left + above - aboveLeft;
  const distanceLeft = Math.abs(estimate - left);
  const distanceAbove = Math.abs(estimate - above);
  const distanceAboveLeft = Math.abs(estimate - aboveLeft);
  if (distanceLeft <= distanceAbove && distanceLeft <= distanceAboveLeft) return left;
  return distanceAbove <= distanceAboveLeft ? above : aboveLeft;
}

function filterPredictor(filter, left, above, aboveLeft) {
  switch (filter) {
    case 0: return 0;
    case 1: return left;
    case 2: return above;
    case 3: return Math.floor((left + above) / 2);
    case 4: return paethPredictor(left, above, aboveLeft);
    default: throw new Error(`Unsupported PNG filter ${filter}`);
  }
}

export function unfilterScanlines(rows, width, height, bytesPerPixel = 4) {
  const stride = width * bytesPerPixel;
  const pixels = Buffer.alloc(height * stride);
  for (let row = 0; row < height; row++) {
    const source = row * (stride + 1);
    const target = row * stride;
    const filter = rows[source];
    for (let column = 0; column < stride; column++) {
      const left = column >= bytesPerPixel ? pixels[target + column - bytesPerPixel] : 0;
      const above = row ? pixels[target - stride + column] : 0;
      const aboveLeft = row && column >= bytesPerPixel ? pixels[target - stride + column - bytesPerPixel] : 0;
      pixels[target + column] = (rows[source + column + 1] + filterPredictor(filter, left, above, aboveLeft)) & 255;
    }
  }
  return pixels;
}
