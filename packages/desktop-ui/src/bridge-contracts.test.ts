import { describe, expect, expectTypeOf, it, vi } from "vitest";
import {
  notificationPersistence,
  readAccountAccess,
  type AccountAccessResult,
  type DesktopBridge,
  type LoadStateOptions,
} from "./bridge-contracts";

describe("load_state bridge options contract", () => {
  it("accepts metadataOnly and conversationOnly on LoadStateOptions", () => {
    const metadataOpts: LoadStateOptions = { metadataOnly: true };
    const conversationOpts: LoadStateOptions = { conversationOnly: true };
    const combinedOpts: LoadStateOptions = { metadataOnly: false, conversationOnly: true };
    expectTypeOf<Parameters<DesktopBridge["load_state"]>[2]>().toEqualTypeOf<LoadStateOptions | undefined>();
    expect(metadataOpts).toEqual({ metadataOnly: true });
    expect(conversationOpts).toEqual({ conversationOnly: true });
    expect(combinedOpts).toEqual({ metadataOnly: false, conversationOnly: true });
  });
});

describe("account access bridge contract", () => {
  const notice: AccountAccessResult = {
    kind: "notice",
    notice: {
      kind: "read_only_past_due",
      severity: "error",
      deadline: null,
      manageUrl: "https://peppy.pro/account",
      dismissible: false,
      snoozeKey: "read_only_past_due:none",
    },
  };

  it("treats a bridge without the method as unsupported", async () => {
    await expect(readAccountAccess({})).resolves.toEqual({ kind: "unsupported" });
  });

  it("passes through each typed host result", async () => {
    for (const result of [notice, { kind: "none" }, { kind: "unsupported" }, { kind: "temporarily_unavailable" }] as const) {
      const account_access = vi.fn().mockResolvedValue(result);
      await expect(readAccountAccess({ account_access })).resolves.toEqual(result);
    }
  });

  it("never turns a thrown host error into a notice", async () => {
    const account_access = vi.fn().mockRejectedValue(new Error("offline"));
    await expect(readAccountAccess({ account_access })).resolves.toEqual({ kind: "temporarily_unavailable" });
  });
});

describe("notification persistence bridge contract", () => {
  const cases: Array<{ input: unknown; expected?: { seconds: number | null } }> = [
    { input: { seconds: null }, expected: { seconds: null } },
    { input: { seconds: 1 }, expected: { seconds: 1 } },
    { input: { seconds: 5.0 }, expected: { seconds: 5 } },
    { input: { seconds: 5.5 } },
    { input: { seconds: 3600 }, expected: { seconds: 3600 } },
    { input: { seconds: 0 } },
    { input: { seconds: 3601 } },
    { input: { seconds: -1 } },
    { input: { seconds: -0 } },
    { input: { seconds: Number.NaN } },
    { input: { seconds: Number.POSITIVE_INFINITY } },
    { input: { seconds: Number.NEGATIVE_INFINITY } },
    { input: { seconds: "5" } },
    { input: { seconds: true } },
    { input: { seconds: undefined } },
    { input: {} },
    { input: { seconds: 5, extra: 1 } },
    { input: { seconds: null, extra: 1 } },
    { input: { extra: 1 } },
    { input: [] },
    { input: null },
    { input: undefined },
    { input: 5 },
  ];

  it.each(cases)("validates $input at the persistence boundary", ({ input, expected }) => {
    const result = notificationPersistence(input);
    expect(result).toEqual(expected);
    if (expected) expect(result).not.toBe(input);
  });
});
