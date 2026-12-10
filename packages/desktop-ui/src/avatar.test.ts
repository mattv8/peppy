import { describe, expect, it } from "vitest";
import vectors from "../../contracts/fixtures/avatar-vectors.json";
import {
  AVATAR_PALETTE_SIZE,
  contactSeed,
  conversationAvatar,
  fnv1a32,
  initials,
  paletteIndex,
  seedKey,
} from "./avatar";

describe("seedKey", () => {
  it.each(vectors.seeds as [string, string, string, number][])("normalizes %j", (address, expectedKey, expectedHash, expectedIndex) => {
    const key = seedKey(address);

    expect(key).toBe(expectedKey);
    expect(fnv1a32(key).toString(16).padStart(8, "0")).toBe(expectedHash);
    expect(paletteIndex(key)).toBe(expectedIndex);
  });

  it("returns an empty key for empty input", () => {
    expect(seedKey("")).toBe("");
  });
});

describe("fnv1a32", () => {
  it("hashes UTF-8 text with FNV-1a", () => {
    expect(fnv1a32("").toString(16)).toBe("811c9dc5");
    expect(fnv1a32("a").toString(16)).toBe("e40c292c");
  });
});

describe("conversationAvatar", () => {
  it.each(vectors.conversations as [Parameters<typeof conversationAvatar>[0], string, string, number][])("derives identity for %j", (input, seed, kind, index) => {
    const avatar = conversationAvatar(input);

    expect(avatar).toEqual({ seed, kind });
    expect(paletteIndex(avatar.seed)).toBe(index);
  });
});

describe("contactSeed", () => {
  it("uses the first phone with a non-empty normalized key", () => {
    expect(
      contactSeed([{ number: "" }, { number: "(801) 555-1234" }, { number: "5556" }], "c1"),
    ).toBe("+18015551234");
  });

  it.each([
    [[], "c2"],
    [undefined, "c3"],
    [[{ number: "" }], "c4"],
  ])("falls back to contact ID for %j", (phones, contactId) => {
    expect(contactSeed(phones, contactId)).toBe(`contact:${contactId}`);
  });
});

describe("initials", () => {
  it.each(vectors.initials as [string, number, string][])("extracts initials from %j", (name, max, expected) => {
    expect(initials(name, max)).toBe(expected);
  });
});

describe("paletteIndex", () => {
  it("always returns a palette index", () => {
    for (const seed of ["", "alice", "😀", "group:豈,😀"]) {
      expect(paletteIndex(seed)).toBeGreaterThanOrEqual(0);
      expect(paletteIndex(seed)).toBeLessThan(AVATAR_PALETTE_SIZE);
    }
  });
});
