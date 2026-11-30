import { describe, expect, it } from "vitest";
import { CheckpointError } from "./checkpoint.js";
import { BrowserCoreError, CoreRejectedError } from "./core.js";
import { isPerItemFailure, isSessionPoisoning } from "./failure-classification.js";
import { throwIfFatalTransferError } from "./scheduler-media.js";
import { BrowserSessionError } from "./session.js";
import { TransportError } from "./transport.js";

const live = new AbortController().signal;

describe("throwIfFatalTransferError", () => {
  it("propagates checkpoint failures, core traps and a closed session instead of recording an item failure", () => {
    const failures = [
      new CheckpointError("storage-unavailable"),
      new BrowserCoreError("core-error"),
      new BrowserSessionError("closed"),
    ];
    for (const failure of failures) {
      expect(() => throwIfFatalTransferError(failure, live)).toThrow(failure);
    }
  });

  it("keeps handled core rejections, ordinary transport failures and plain item errors per item", () => {
    expect(() => throwIfFatalTransferError(new CoreRejectedError("invalid-request"), live)).not.toThrow();
    expect(() => throwIfFatalTransferError(new TransportError("status", 503, "busy"), live)).not.toThrow();
    expect(() => throwIfFatalTransferError(new Error("item rejected"), live)).not.toThrow();
  });

  it("keeps transport policies that stop the whole round", () => {
    for (const kind of ["cancelled", "revoked", "offline"] as const) {
      expect(() => throwIfFatalTransferError(new TransportError(kind), live)).toThrow(TransportError);
    }
  });
});

describe("failure classification", () => {
  it("marks only transport and handled core rejections as per-item", () => {
    expect(isPerItemFailure(new TransportError("invalid"))).toBe(true);
    expect(isPerItemFailure(new CoreRejectedError("invalid-request"))).toBe(true);
    expect(isPerItemFailure(new CheckpointError("storage-unavailable"))).toBe(false);
  });

  it("poisons the session for checkpoint failures, core traps and a closed session only", () => {
    expect(isSessionPoisoning(new CheckpointError("storage-unavailable"))).toBe(true);
    expect(isSessionPoisoning(new BrowserCoreError("core-error"))).toBe(true);
    expect(isSessionPoisoning(new BrowserSessionError("closed"))).toBe(true);
    expect(isSessionPoisoning(new BrowserSessionError("cancelled"))).toBe(false);
    expect(isSessionPoisoning(new CoreRejectedError("invalid-request"))).toBe(false);
    expect(isSessionPoisoning(new TransportError("status", 503, "busy"))).toBe(false);
    expect(isSessionPoisoning(new Error("item rejected"))).toBe(false);
  });
});
