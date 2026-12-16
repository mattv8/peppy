import { describe, expect, it } from "vitest";
import { diagnosticsUsagePercent, formatDiagnosticsDateTime, formatDiagnosticsRange, formatDiagnosticsSize } from "./diagnosticsDisplay";

const DAY_MS = 86_400_000;
const EPOCH = Date.UTC(2026, 11, 14, 9, 0);

describe("formatDiagnosticsDateTime", () => {
  it.each([Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, 8.64e15 + 1, -8.64e15 - 1])("returns undefined for %d instead of throwing", value => {
    expect(formatDiagnosticsDateTime(value)).toBeUndefined();
  });

  it("formats the largest representable instants", () => {
    expect(formatDiagnosticsDateTime(8.64e15)).toEqual(expect.any(String));
    expect(formatDiagnosticsDateTime(-8.64e15)).toEqual(expect.any(String));
  });
});

describe("formatDiagnosticsRange", () => {
  it("formats an ordered range with both ends", () => {
    const range = formatDiagnosticsRange(EPOCH, EPOCH + DAY_MS);
    expect(range).toEqual({ oldest: formatDiagnosticsDateTime(EPOCH), newest: formatDiagnosticsDateTime(EPOCH + DAY_MS) });
  });

  it("allows an equal start and end", () => {
    expect(formatDiagnosticsRange(EPOCH, EPOCH)).toBeDefined();
  });

  it.each([
    ["a reversed range", EPOCH + DAY_MS, EPOCH],
    ["a missing end", EPOCH, null],
    ["a missing start", undefined, EPOCH],
    ["an out-of-range end", EPOCH, 9e15],
    ["an out-of-range start", -9e15, EPOCH],
    ["a non-finite end", EPOCH, Number.NaN],
  ])("returns undefined for %s", (_label, oldest, newest) => {
    expect(formatDiagnosticsRange(oldest, newest)).toBeUndefined();
  });
});

describe("formatDiagnosticsSize", () => {
  it.each([
    [0, "0 B"],
    [1023, "1023 B"],
    [1024, "1 KiB"],
    [1536, "1 KiB"],
    [1048575, "1023 KiB"],
    [1048576, "1 MiB"],
    [1572864, "1.5 MiB"],
    [4194304, "4 MiB"],
  ])("formats %i bytes as %s", (bytes, text) => {
    expect(formatDiagnosticsSize(bytes)).toBe(text);
  });
});

describe("diagnosticsUsagePercent", () => {
  it("returns the share of the limit in use", () => {
    expect(diagnosticsUsagePercent(1572864, 4194304)).toBe(37.5);
  });

  it("clamps to the 0 through 100 range", () => {
    expect(diagnosticsUsagePercent(-1, 4194304)).toBe(0);
    expect(diagnosticsUsagePercent(5_000_000, 4194304)).toBe(100);
  });

  it("returns 0 when the limit is not positive", () => {
    expect(diagnosticsUsagePercent(1024, 0)).toBe(0);
  });
});
