import { beforeEach, describe, expect, it, vi } from "vitest";

const { parseSpy } = vi.hoisted(() => ({
  parseSpy: vi.fn(),
}));

vi.mock("libphonenumber-js/min", async (importOriginal) => {
  const actual = await importOriginal<typeof import("libphonenumber-js/min")>();
  return {
    ...actual,
    parsePhoneNumberFromString: (...args: Parameters<typeof actual.parsePhoneNumberFromString>) => {
      parseSpy(...args);
      return actual.parsePhoneNumberFromString(...args);
    },
  };
});

import {
  canonicalRecipientAddress,
  formatPhoneInput,
  formatPhoneNumber,
  isValidPhoneNumber,
  normalizePhoneNumber,
} from "./phone";

beforeEach(() => {
  parseSpy.mockClear();
});

describe("normalizePhoneNumber", () => {
  it("canonicalizes equivalent valid US numbers", () => {
    expect(normalizePhoneNumber("2025550123")).toBe("+12025550123");
    expect(normalizePhoneNumber("1 (202) 555-0123")).toBe("+12025550123");
    expect(normalizePhoneNumber("+1 202.555.0123")).toBe("+12025550123");
  });

  it("accepts explicit international numbers", () => {
    expect(normalizePhoneNumber("+44 20 7946 0018")).toBe("+442079460018");
  });

  it("rejects incomplete, malformed, and extension-bearing values", () => {
    for (const value of [
      "",
      "202555",
      "20255501234",
      "555",
      "alice",
      "Call 2025550123",
      "2025550123 ext 4",
      "+1+2025550123",
    ]) {
      expect(normalizePhoneNumber(value)).toBeNull();
      expect(isValidPhoneNumber(value)).toBe(false);
    }
  });
});

describe("formatPhoneNumber", () => {
  it("uses US national format and explicit international format", () => {
    expect(formatPhoneNumber("+12025550123")).toBe("(202) 555-0123");
    expect(formatPhoneNumber("2025550123")).toBe("(202) 555-0123");
    expect(formatPhoneNumber("+442079460018")).toBe("+44 20 7946 0018");
  });

  it("leaves invalid values and names unchanged", () => {
    expect(formatPhoneNumber("Aurora")).toBe("Aurora");
    expect(formatPhoneNumber("555")).toBe("555");
    expect(formatPhoneNumber("2025550123 ext 4")).toBe("2025550123 ext 4");
  });

  it("returns the same output from the cache as from a fresh parse", () => {
    for (const value of ["+12025550123", "2025550123", "+442079460018", "Aurora", "555", "2025550123 ext 4"]) {
      const first = formatPhoneNumber(value);
      expect(formatPhoneNumber(value)).toBe(first);
    }
    expect(formatPhoneNumber("+12025550123")).toBe("(202) 555-0123");
  });

  it("parses an uncached valid or short-code number at most once", () => {
    expect(formatPhoneNumber("+12025550198")).toBe("(202) 555-0198");
    expect(parseSpy).toHaveBeenCalledTimes(1);

    parseSpy.mockClear();
    expect(formatPhoneNumber("+442079460991")).toBe("+44 20 7946 0991");
    expect(parseSpy).toHaveBeenCalledTimes(1);

    parseSpy.mockClear();
    expect(formatPhoneNumber("28432")).toBe("28432");
    expect(parseSpy).toHaveBeenCalledTimes(1);

    parseSpy.mockClear();
    expect(formatPhoneNumber("28432")).toBe("28432");
    expect(parseSpy).not.toHaveBeenCalled();
  });

  it("formats 1,000 distinct numbers twice without cache thrash or eviction at 500 entries", () => {
    const entries: Array<{ input: string; expected: string }> = [];
    for (let index = 0; index < 900; index += 1) {
      const suffix = String(1000 + index);
      entries.push({
        input: `+1202555${suffix}`,
        expected: `(202) 555-${suffix}`,
      });
    }
    for (let index = 0; index < 100; index += 1) {
      const suffix = String(index).padStart(4, "0");
      entries.push({
        input: `+44207946${suffix}`,
        expected: `+44 20 7946 ${suffix}`,
      });
    }
    const shortCodes = ["28432", "72465", "  555  "];

    for (const entry of entries) {
      expect(formatPhoneNumber(entry.input)).toBe(entry.expected);
    }
    for (const code of shortCodes) {
      expect(formatPhoneNumber(code)).toBe(code);
    }

    parseSpy.mockClear();

    for (const entry of entries) {
      expect(formatPhoneNumber(entry.input)).toBe(entry.expected);
    }
    for (const code of shortCodes) {
      expect(formatPhoneNumber(code)).toBe(code);
    }
    expect(parseSpy).not.toHaveBeenCalled();
  });

  it("promotes cache hits with LRU eviction at the 4,096-entry bound", () => {
    const numberForIndex = (index: number): string => {
      const area = 201 + Math.floor(index / 1000);
      const line = String(1000 + (index % 1000));
      return `+1${area}555${line}`;
    };

    for (let index = 0; index < 4096; index += 1) {
      formatPhoneNumber(numberForIndex(index));
    }

    parseSpy.mockClear();
    // Touch index 0 so it becomes most-recently-used; index 1 is now least-recently-used.
    expect(formatPhoneNumber(numberForIndex(0))).toBe("(201) 555-1000");
    expect(parseSpy).not.toHaveBeenCalled();

    // Insert index 4096 to trigger eviction of one entry (index 1).
    expect(formatPhoneNumber(numberForIndex(4096))).toBe("(205) 555-1096");
    expect(parseSpy).toHaveBeenCalledTimes(1);

    parseSpy.mockClear();
    // Index 0 was promoted and must still be cached.
    expect(formatPhoneNumber(numberForIndex(0))).toBe("(201) 555-1000");
    expect(parseSpy).not.toHaveBeenCalled();

    // Index 1 was evicted as LRU and must re-parse cleanly with identical output.
    expect(formatPhoneNumber(numberForIndex(1))).toBe("(201) 555-1001");
    expect(parseSpy).toHaveBeenCalledTimes(1);
    expect(formatPhoneNumber("Aurora")).toBe("Aurora");
  });
});

describe("canonicalRecipientAddress", () => {
  it("canonicalizes valid numbers and keeps other addresses trimmed", () => {
    expect(canonicalRecipientAddress("1 (202) 555-0123")).toBe("+12025550123");
    expect(canonicalRecipientAddress("  +44 20 7946 0018 ")).toBe("+442079460018");
    expect(canonicalRecipientAddress("  28432  ")).toBe("28432");
    expect(canonicalRecipientAddress("   ")).toBe("");
  });
});

describe("formatPhoneInput", () => {
  it("formats a US number as it is typed", () => {
    expect(formatPhoneInput("2")).toBe("2");
    expect(formatPhoneInput("202")).toBe("(202)");
    expect(formatPhoneInput("2025")).toBe("(202) 5");
    expect(formatPhoneInput("2025550123")).toBe("(202) 555-0123");
  });

  it("preserves invalid or multi-recipient input for correction", () => {
    expect(formatPhoneInput("202abc")).toBe("202abc");
    expect(formatPhoneInput("2025550123, 3035550123")).toBe(
      "2025550123, 3035550123",
    );
    expect(formatPhoneInput("2025550123 ext 4")).toBe("2025550123 ext 4");
  });

  it("preserves a whitespace boundary after a complete number", () => {
    expect(formatPhoneInput("2025550100 2025550101")).toBe(
      "2025550100 2025550101",
    );
    expect(formatPhoneInput("(202) 555-0100 2025550101")).toBe(
      "(202) 555-0100 2025550101",
    );
  });

  it("preserves overlong input instead of truncating it", () => {
    expect(formatPhoneInput("2025550100123456")).toBe("2025550100123456");
  });

  it("continues formatting one spaced valid number", () => {
    expect(formatPhoneInput("202 555 0100")).toBe("(202) 555-0100");
    expect(formatPhoneInput("+44 20 7946 0018")).toBe("+44 20 7946 0018");
  });
});
