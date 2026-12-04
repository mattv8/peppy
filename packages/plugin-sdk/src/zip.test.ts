import { inflateRawSync } from "node:zlib";
import { describe, expect, it } from "vitest";
import { createZip, crc32 } from "./zip.js";

const encoder = { encode: (text: string): Buffer => Buffer.from(text, "utf8") };

interface ZipEntryInfo {
  name: string;
  method: number;
  crc: number;
  data: Buffer;
}

/** Reads the central directory of an archive written by createZip. */
function readEntries(zip: Buffer): ZipEntryInfo[] {
  const end = zip.length - 22;
  expect(zip.readUInt32LE(end)).toBe(0x06054b50);
  const count = zip.readUInt16LE(end + 10);
  let position = zip.readUInt32LE(end + 16);
  const entries: ZipEntryInfo[] = [];
  for (let index = 0; index < count; index += 1) {
    expect(zip.readUInt32LE(position)).toBe(0x02014b50);
    const method = zip.readUInt16LE(position + 10);
    const crc = zip.readUInt32LE(position + 16);
    const compressedSize = zip.readUInt32LE(position + 20);
    const nameLength = zip.readUInt16LE(position + 28);
    const localOffset = zip.readUInt32LE(position + 42);
    const name = zip.subarray(position + 46, position + 46 + nameLength).toString("utf8");
    const dataStart = localOffset + 30 + zip.readUInt16LE(localOffset + 26);
    const data = zip.subarray(dataStart, dataStart + compressedSize);
    entries.push({ name, method, crc, data: method === 8 ? inflateRawSync(data) : Buffer.from(data) });
    position += 46 + nameLength;
  }
  return entries;
}

describe("createZip", () => {
  const files = [
    { name: "main.js", data: encoder.encode("peppy.register({});") },
    { name: "peppy-plugin.json", data: encoder.encode('{"id":"a.b"}') },
    { name: "assets/icon.png", data: Buffer.from([0x89, 0x50, 0x4e, 0x47]) },
  ];

  it("sorts entries by name and stores deflated content", () => {
    const entries = readEntries(createZip(files));
    expect(entries.map((entry) => entry.name)).toEqual(["assets/icon.png", "main.js", "peppy-plugin.json"]);
    expect(entries.every((entry) => entry.method === 8)).toBe(true);
    expect(Buffer.from(entries[1].data).toString("utf8")).toBe("peppy.register({});");
  });

  it("records a CRC-32 that matches the content", () => {
    for (const entry of readEntries(createZip(files))) {
      expect(entry.crc).toBe(crc32(new Uint8Array(entry.data)));
    }
    expect(crc32(encoder.encode("123456789"))).toBe(0xcbf43926);
    expect(crc32(new Uint8Array(0))).toBe(0);
  });

  it("is byte-for-byte deterministic regardless of input order", () => {
    const first = createZip(files);
    const second = createZip([...files].reverse());
    expect(first.equals(second)).toBe(true);
    expect(createZip(files).equals(first)).toBe(true);
  });

  it("writes a fixed 1980 timestamp", () => {
    const zip = createZip(files);
    expect(zip.readUInt16LE(12)).toBe(0x0021);
    expect(zip.readUInt16LE(10)).toBe(0);
  });
});
