import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { NavigationPosition, RecipientPosition } from "@peppy/desktop-ui";
import {
  persistAccentColor,
  persistLayoutPatch,
  persistRecipientPosition,
  readAccentColor,
  readComposerAttachmentLayout,
  readCompactTimestamps,
  readContactsBookCollapsed,
  readContactsBookWidth,
  readContactsDetailWidth,
  readGroupSenderAvatars,
  readShareTyping,
  readTheme,
} from "./layout-persistence";

const LAYOUT_KEY = "peppy.layout.v1";
const recipientPosition: RecipientPosition = { x: 24, y: 48 };
const storedValues = new Map<string, string>();
const memoryStorage = {
  getItem: (key: string) => storedValues.get(key) ?? null,
  setItem: (key: string, value: string) => storedValues.set(key, value),
  clear: () => storedValues.clear(),
};

beforeEach(() => {
  vi.stubGlobal("localStorage", memoryStorage);
  localStorage.clear();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("layout persistence", () => {
  it("reads only boolean book collapse and finite book width values", () => {
    expect(readContactsBookCollapsed()).toBe(false);
    expect(readContactsBookWidth()).toBeUndefined();
    localStorage.setItem(LAYOUT_KEY, '{"contactsBookCollapsed":true,"contactsBookWidth":220}');
    expect(readContactsBookCollapsed()).toBe(true);
    expect(readContactsBookWidth()).toBe(220);
    localStorage.setItem(LAYOUT_KEY, '{"contactsBookCollapsed":"true","contactsBookWidth":1e999}');
    expect(readContactsBookCollapsed()).toBe(false);
    expect(readContactsBookWidth()).toBeUndefined();
  });
  it("reads only a valid saved accent color", () => {
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ accentColor: 61 }));
    expect(readAccentColor()).toBe(61);
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ accentColor: "61" }));
    expect(readAccentColor()).toBeNull();
  });

  it.each([
    ["{not json", "system"],
    ["[\"dark\"]", "system"],
    ["null", "system"],
    ['{"theme":42}', "system"],
    ['{"theme":"neon"}', "system"],
    ['{"theme":"dark"}', "dark"],
    ['{"theme":"light"}', "light"],
  ])("reads a theme only when the stored layout is a valid object: %s", (stored, expected) => {
    localStorage.setItem(LAYOUT_KEY, stored);
    expect(readTheme()).toBe(expected);
  });

  it("merges accent color with sibling layout keys", () => {
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ sibling: "kept", theme: "dark" }));

    expect(persistAccentColor(61)).toBe(true);

    expect(JSON.parse(localStorage.getItem(LAYOUT_KEY)!)).toEqual({
      sibling: "kept",
      theme: "dark",
      accentColor: 61,
    });
  });

  it("re-reads the latest layout before persisting accent color", () => {
    persistAccentColor(61);
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ sibling: "newer" }));

    persistAccentColor(60);

    expect(JSON.parse(localStorage.getItem(LAYOUT_KEY)!)).toEqual({ sibling: "newer", accentColor: 60 });
  });

  it("deletes a saved accent color for the default", () => {
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ accentColor: 61, sibling: "kept" }));

    expect(persistAccentColor(null)).toBe(true);

    expect(JSON.parse(localStorage.getItem(LAYOUT_KEY)!)).toEqual({ sibling: "kept" });
  });

  it("preserves accent and attachment layout preferences when either changes", () => {
    persistLayoutPatch({ composerAttachmentLayout: "rows" });
    expect(persistAccentColor(61)).toBe(true);
    expect(readComposerAttachmentLayout()).toBe("rows");

    persistLayoutPatch({ composerAttachmentLayout: "tiles" });
    expect(readAccentColor()).toBe(61);
  });

  it("does not overwrite malformed saved layout JSON with an accent color", () => {
    localStorage.setItem(LAYOUT_KEY, "{");
    const write = vi.spyOn(memoryStorage, "setItem");

    expect(persistAccentColor(61)).toBe(false);
    expect(write).not.toHaveBeenCalled();
  });

  it("reports failed accent color writes", () => {
    vi.stubGlobal("localStorage", {
      getItem: () => "{}",
      setItem: () => { throw new Error("unavailable"); },
    });

    expect(persistAccentColor(61)).toBe(false);
  });

  it("does not write when the saved layout JSON is malformed", () => {
    localStorage.setItem(LAYOUT_KEY, "{");
    const write = vi.spyOn(memoryStorage, "setItem");

    persistLayoutPatch({ listWidth: 320 });

    expect(write).not.toHaveBeenCalled();
  });

  it.each(["null", "[]", "false", "42", '"layout"'])(
    "merges a patch into an empty layout for a saved nonobject %s",
    (savedLayout) => {
      localStorage.setItem(LAYOUT_KEY, savedLayout);

      persistLayoutPatch({ listCollapsed: true });

      expect(localStorage.getItem(LAYOUT_KEY)).toBe('{"listCollapsed":true}');
    },
  );

  it("preserves sibling keys and explicit null values", () => {
    localStorage.setItem(
      LAYOUT_KEY,
      JSON.stringify({ composerHeight: null, sibling: "kept" }),
    );

    persistLayoutPatch({ listWidth: 320 });

    expect(JSON.parse(localStorage.getItem(LAYOUT_KEY)!)).toEqual({
      composerHeight: null,
      sibling: "kept",
      listWidth: 320,
    });
  });

  it("reads only a finite saved contact detail width", () => {
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ contactsDetailWidth: 360 }));
    expect(readContactsDetailWidth()).toBe(360);
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ contactsDetailWidth: "360" }));
    expect(readContactsDetailWidth()).toBeUndefined();
  });

  it.each([
    { label: "missing layout", savedLayout: null },
    { label: "malformed layout", savedLayout: "{" },
    { label: "a stored JSON null", savedLayout: "null" },
    { label: "a stored JSON array", savedLayout: "[]" },
    { label: "a stored JSON number", savedLayout: "42" },
    { label: "a string value", savedLayout: JSON.stringify({ compactTimestamps: "false" }) },
    { label: "a numeric value", savedLayout: JSON.stringify({ compactTimestamps: 0 }) },
    { label: "a null value", savedLayout: JSON.stringify({ compactTimestamps: null }) },
  ])("defaults compact timestamps on for $label", ({ savedLayout }) => {
    if (savedLayout !== null) {
      localStorage.setItem(LAYOUT_KEY, savedLayout);
    }

    expect(readCompactTimestamps()).toBe(true);
  });

  it("reloads explicit compact timestamp preferences", () => {
    persistLayoutPatch({ compactTimestamps: false });
    expect(readCompactTimestamps()).toBe(false);

    persistLayoutPatch({ compactTimestamps: true });
    expect(readCompactTimestamps()).toBe(true);
  });

  it("defaults typing sharing on and reloads an explicit preference", () => {
    expect(readShareTyping()).toBe(true);
    persistLayoutPatch({ shareTyping: false });
    expect(readShareTyping()).toBe(false);
  });

  it("retains an observed disabled typing preference when storage becomes unreadable", () => {
    persistLayoutPatch({ shareTyping: false });
    expect(readShareTyping()).toBe(false);
    vi.stubGlobal("localStorage", {
      getItem: () => {
        throw new Error("unavailable");
      },
    });

    expect(readShareTyping()).toBe(false);
  });

  it.each(["{", "null", "[]", '{"shareTyping":"false"}', '{"shareTyping":null}'])("retains an observed opt-out for malformed typing preference %s", (stored) => {
    persistLayoutPatch({ shareTyping: false });
    expect(readShareTyping()).toBe(false);
    localStorage.setItem(LAYOUT_KEY, stored);

    expect(readShareTyping()).toBe(false);
  });

  it("merges compact timestamp preferences with existing layout keys", () => {
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ sibling: "kept" }));

    persistLayoutPatch({ compactTimestamps: false });

    expect(JSON.parse(localStorage.getItem(LAYOUT_KEY)!)).toEqual({
      sibling: "kept",
      compactTimestamps: false,
    });
  });

  it.each([
    { label: "missing layout", savedLayout: null },
    { label: "malformed layout", savedLayout: "{" },
    { label: "a stored JSON null", savedLayout: "null" },
    { label: "a string value", savedLayout: JSON.stringify({ groupSenderAvatars: "false" }) },
  ])("defaults group sender avatars on for $label", ({ savedLayout }) => {
    if (savedLayout !== null) {
      localStorage.setItem(LAYOUT_KEY, savedLayout);
    }

    expect(readGroupSenderAvatars()).toBe(true);
  });

  it("reloads group sender avatar preferences", () => {
    persistLayoutPatch({ groupSenderAvatars: false });
    expect(readGroupSenderAvatars()).toBe(false);

    persistLayoutPatch({ groupSenderAvatars: true });
    expect(readGroupSenderAvatars()).toBe(true);
  });

  it("re-reads sibling keys before each patch", () => {
    persistLayoutPatch({ listWidth: 320 });
    localStorage.setItem(LAYOUT_KEY, JSON.stringify({ sibling: "newer" }));

    persistLayoutPatch({ listCollapsed: true });

    expect(JSON.parse(localStorage.getItem(LAYOUT_KEY)!)).toEqual({
      sibling: "newer",
      listCollapsed: true,
    });
  });

  it("preserves recipientAnchor for ordinary patches and removes it only for recipient movement", () => {
    localStorage.setItem(
      LAYOUT_KEY,
      JSON.stringify({ recipientAnchor: "bottom-left", sibling: true }),
    );

    persistLayoutPatch({
      navigationPosition: "title-bar" as NavigationPosition,
      recipientPosition,
    });
    expect(JSON.parse(localStorage.getItem(LAYOUT_KEY)!)).toMatchObject({
      recipientAnchor: "bottom-left",
      recipientPosition,
    });

    persistRecipientPosition(recipientPosition);

    expect(JSON.parse(localStorage.getItem(LAYOUT_KEY)!)).toEqual({
      sibling: true,
      navigationPosition: "title-bar",
      recipientPosition,
    });
  });

  it("swallows unavailable storage read failures", () => {
    vi.stubGlobal("localStorage", {
      getItem: () => {
        throw new Error("unavailable");
      },
      setItem: vi.fn(),
    });

    expect(() => persistLayoutPatch({ listWidth: 320 })).not.toThrow();
    expect(() => persistRecipientPosition(recipientPosition)).not.toThrow();
    expect(readCompactTimestamps()).toBe(true);
  });

  it("swallows an absent storage global", () => {
    vi.stubGlobal("localStorage", undefined);

    expect(() => persistLayoutPatch({ listWidth: 320 })).not.toThrow();
    expect(() => persistRecipientPosition(recipientPosition)).not.toThrow();
    expect(readCompactTimestamps()).toBe(true);
  });

  it("swallows unavailable storage write failures", () => {
    vi.stubGlobal("localStorage", {
      getItem: () => "{}",
      setItem: () => {
        throw new Error("unavailable");
      },
    });

    expect(persistLayoutPatch({ listWidth: 320 })).toBe(false);
    expect(() => persistRecipientPosition(recipientPosition)).not.toThrow();
  });
});
