import { beforeEach, describe, expect, it, vi } from "vitest";
import vectors from "../../contracts/fixtures/phone-canonical.json";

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

type PhoneModule = typeof import("./phone");

// The formatted-number cache is module-level; a fresh module per test keeps each test's cache state its own.
let phone: PhoneModule;

beforeEach(async () => {
  vi.resetModules();
  parseSpy.mockClear();
  phone = await import("./phone");
});

describe("normalizePhoneNumber", () => {
  it.each(vectors.filter(({ region }) => region === "US" || region === null)
    .filter(({ name }) => name !== "national without region"))(
    "matches the shared normalization vector: $name",
    ({ input, e164 }) => {
      expect(phone.normalizePhoneNumber(input)).toBe(e164);
    },
  );

  // Desktop always defaults to US and preserves extensions and vanity inputs;
  // the shared canonical identity contract parses those two inputs differently.
  it.each(vectors.filter(({ region, name }) =>
    (region === "US" || region === null) &&
    !["national without region", "extension", "vanity number"].includes(name),
  ))("matches the shared recipient vector: $name", ({ input, canonical }) => {
    expect(phone.canonicalRecipientAddress(input)).toBe(canonical);
  });

  it("canonicalizes equivalent valid US numbers", () => {
    expect(phone.normalizePhoneNumber("2025550123")).toBe("+12025550123");
    expect(phone.normalizePhoneNumber("1 (202) 555-0123")).toBe("+12025550123");
    expect(phone.normalizePhoneNumber("+1 202.555.0123")).toBe("+12025550123");
  });

  it("accepts explicit international numbers", () => {
    expect(phone.normalizePhoneNumber("+44 20 7946 0018")).toBe("+442079460018");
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
      expect(phone.normalizePhoneNumber(value)).toBeNull();
      expect(phone.isValidPhoneNumber(value)).toBe(false);
    }
  });
});

describe("formatPhoneNumber", () => {
  it("uses US national format and explicit international format", () => {
    expect(phone.formatPhoneNumber("+12025550123")).toBe("(202) 555-0123");
    expect(phone.formatPhoneNumber("2025550123")).toBe("(202) 555-0123");
    expect(phone.formatPhoneNumber("+442079460018")).toBe("+44 20 7946 0018");
  });

  it("leaves invalid values and names unchanged", () => {
    expect(phone.formatPhoneNumber("Aurora")).toBe("Aurora");
    expect(phone.formatPhoneNumber("555")).toBe("555");
    expect(phone.formatPhoneNumber("2025550123 ext 4")).toBe("2025550123 ext 4");
  });

  it("passes non-phone text through unchanged", () => {
    expect(phone.formatPhoneNumber("Aurora")).toBe("Aurora");
  });

  it("parses an uncached valid or short-code number at most once", () => {
    expect(phone.formatPhoneNumber("+12025550198")).toBe("(202) 555-0198");
    expect(parseSpy).toHaveBeenCalledTimes(1);

    parseSpy.mockClear();
    expect(phone.formatPhoneNumber("+442079460991")).toBe("+44 20 7946 0991");
    expect(parseSpy).toHaveBeenCalledTimes(1);

    parseSpy.mockClear();
    expect(phone.formatPhoneNumber("28432")).toBe("28432");
    expect(parseSpy).toHaveBeenCalledTimes(1);

    parseSpy.mockClear();
    expect(phone.formatPhoneNumber("28432")).toBe("28432");
    expect(parseSpy).not.toHaveBeenCalled();
  });

  it("serves a second pass over 1,000 distinct numbers from the cache", () => {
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
      expect(phone.formatPhoneNumber(entry.input)).toBe(entry.expected);
    }
    for (const code of shortCodes) {
      expect(phone.formatPhoneNumber(code)).toBe(code);
    }

    parseSpy.mockClear();

    for (const entry of entries) {
      expect(phone.formatPhoneNumber(entry.input)).toBe(entry.expected);
    }
    for (const code of shortCodes) {
      expect(phone.formatPhoneNumber(code)).toBe(code);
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
      phone.formatPhoneNumber(numberForIndex(index));
    }

    parseSpy.mockClear();
    // Touch index 0 so it becomes most-recently-used; index 1 is now least-recently-used.
    expect(phone.formatPhoneNumber(numberForIndex(0))).toBe("(201) 555-1000");
    expect(parseSpy).not.toHaveBeenCalled();

    // Insert index 4096 to trigger eviction of one entry (index 1).
    expect(phone.formatPhoneNumber(numberForIndex(4096))).toBe("(205) 555-1096");
    expect(parseSpy).toHaveBeenCalledTimes(1);

    parseSpy.mockClear();
    // Index 0 was promoted and must still be cached.
    expect(phone.formatPhoneNumber(numberForIndex(0))).toBe("(201) 555-1000");
    expect(parseSpy).not.toHaveBeenCalled();

    // Index 1 was evicted as LRU and must re-parse cleanly with identical output.
    expect(phone.formatPhoneNumber(numberForIndex(1))).toBe("(201) 555-1001");
    expect(parseSpy).toHaveBeenCalledTimes(1);
  });
});

describe("canonicalRecipientAddress", () => {
  it("canonicalizes valid numbers and keeps other addresses trimmed", () => {
    expect(phone.canonicalRecipientAddress("1 (202) 555-0123")).toBe("+12025550123");
    expect(phone.canonicalRecipientAddress("  +44 20 7946 0018 ")).toBe("+442079460018");
    expect(phone.canonicalRecipientAddress("  28432  ")).toBe("28432");
    expect(phone.canonicalRecipientAddress("   ")).toBe("");
  });
});

describe("formatPhoneInput", () => {
  it("formats a US number as it is typed", () => {
    expect(phone.formatPhoneInput("2")).toBe("2");
    expect(phone.formatPhoneInput("202")).toBe("(202)");
    expect(phone.formatPhoneInput("2025")).toBe("(202) 5");
    expect(phone.formatPhoneInput("2025550123")).toBe("(202) 555-0123");
  });

  it("preserves invalid or multi-recipient input for correction", () => {
    expect(phone.formatPhoneInput("202abc")).toBe("202abc");
    expect(phone.formatPhoneInput("2025550123, 3035550123")).toBe(
      "2025550123, 3035550123",
    );
    expect(phone.formatPhoneInput("2025550123 ext 4")).toBe("2025550123 ext 4");
  });

  it("preserves a whitespace boundary after a complete number", () => {
    expect(phone.formatPhoneInput("2025550100 2025550101")).toBe(
      "2025550100 2025550101",
    );
    expect(phone.formatPhoneInput("(202) 555-0100 2025550101")).toBe(
      "(202) 555-0100 2025550101",
    );
  });

  it("preserves overlong input instead of truncating it", () => {
    expect(phone.formatPhoneInput("2025550100123456")).toBe("2025550100123456");
  });

  it("continues formatting one spaced valid number", () => {
    expect(phone.formatPhoneInput("202 555 0100")).toBe("(202) 555-0100");
    expect(phone.formatPhoneInput("+44 20 7946 0018")).toBe("+44 20 7946 0018");
  });
});
