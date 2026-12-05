import { describe, expect, it } from "vitest";
import { CONNECTOR_MANAGED_TEXT, errorCode, errorText } from "./bridgeErrors";

describe("bridge errors", () => {
  it("explains that the connector device is managed in Connected apps, whatever the native message says", () => {
    expect(errorText({ code: "connector_managed", message: "raw native text" })).toBe(CONNECTOR_MANAGED_TEXT);
    expect(CONNECTOR_MANAGED_TEXT).toMatch(/Peppy connector/);
    expect(CONNECTOR_MANAGED_TEXT).toMatch(/Connected apps/);
  });

  it("explains when message updates pause a native operation", () => {
    expect(errorText({ code: "update-in-progress" })).toBe(
      "Peppy is updating your messages. Try again when it finishes.",
    );
  });

  it("uses native error details when they have the expected shape", () => {
    const error = { code: "stale-draft", message: "The draft changed elsewhere." };

    expect(errorText(error)).toBe("The draft changed elsewhere.");
    expect(errorCode(error)).toBe("stale-draft");
  });

  it("keeps the draft-safe fallback for malformed native errors", () => {
    expect(errorText({ message: "" })).toBe(
      "The native operation failed. Your edits remain in this window.",
    );
    expect(errorCode({ code: 42 })).toBeUndefined();
  });
});
