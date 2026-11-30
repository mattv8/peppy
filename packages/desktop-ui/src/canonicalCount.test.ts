import { describe, expect, it } from "vitest";
import { canonicalCount } from "./canonicalCount";
import { errorCode, errorMessage } from "./errorCode";

describe("canonicalCount", () => {
  it("parses canonical decimal digits", () => {
    expect(canonicalCount("0")).toBe(0);
    expect(canonicalCount("14592")).toBe(14592);
    expect(canonicalCount("9007199254740991")).toBe(9007199254740991);
  });

  it("rejects strings that Number() would coerce", () => {
    for (const value of ["", " 5", "5 ", "0x10", "1e3", "-1", "1.5", "+2", "９"]) {
      expect(canonicalCount(value), value).toBeUndefined();
    }
  });

  it("rejects absent values and unsafe integers", () => {
    expect(canonicalCount(undefined)).toBeUndefined();
    expect(canonicalCount("9007199254740992")).toBeUndefined();
  });
});

describe("errorCode and errorMessage", () => {
  it("returns only string codes and non-empty string messages", () => {
    expect(errorCode({ code: "update-in-progress" })).toBe("update-in-progress");
    expect(errorCode({ code: 5 })).toBeUndefined();
    expect(errorCode({ code: null })).toBeUndefined();
    expect(errorCode({ message: "no code" })).toBeUndefined();
    expect(errorCode("code")).toBeUndefined();
    expect(errorCode(undefined)).toBeUndefined();
    expect(errorMessage({ message: "Sign in again." })).toBe("Sign in again.");
    expect(errorMessage({ message: "" })).toBeUndefined();
    expect(errorMessage({ message: 42 })).toBeUndefined();
    expect(errorMessage(null)).toBeUndefined();
  });
});
