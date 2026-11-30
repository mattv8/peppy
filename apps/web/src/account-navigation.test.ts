import { describe, expect, it } from "vitest";
import { validateAccountUrl } from "./account-navigation";

describe("account navigation metadata", () => {
  it("accepts a separate HTTPS account host and preserves its path", () => {
    expect(validateAccountUrl("https://account.example.com/account", "app.example.com")).toBe("https://account.example.com/account");
  });

  it.each([
    undefined,
    "http://account.example.com/account",
    "https://app.example.com/account",
    "https://user@account.example.com/account",
    "https://account.example.com/account?source=app",
    "https://account.example.com/account#billing",
    "https://account.example.com/\naccount",
    "https://account.example.com/%0Aaccount",
  ])("rejects unsafe or absent account URLs: %s", (value) => {
    expect(validateAccountUrl(value, "app.example.com")).toBeUndefined();
  });

});
