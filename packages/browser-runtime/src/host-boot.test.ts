import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { browserOrigins } from "./host.js";
import { TransportError } from "./transport.js";

const origin = "https://peppy.test";

/** Resolves like fetch: a never-answering route rejects only when its signal aborts. */
function stalledFetch(): typeof fetch {
  return vi.fn<typeof fetch>((_input, init) => new Promise<Response>((_resolve, reject) => {
    init?.signal?.addEventListener("abort", () => reject(init.signal?.reason ?? new Error("aborted")));
  }));
}

const hostedConfig = (): Response => new Response(JSON.stringify({
  apiOrigin: "https://api.peppy.test", accountUrl: "https://account.peppy.test",
}), { status: 200, headers: { "content-type": "application/json" } });

describe("browserOrigins", () => {
  beforeEach(() => {
    vi.stubGlobal("self", { location: { origin } });
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("falls back to the same origin when /web/config.json never answers within the deadline", async () => {
    vi.stubGlobal("fetch", stalledFetch());
    const pending = browserOrigins(new AbortController().signal);
    await vi.advanceTimersByTimeAsync(5_000);
    await expect(pending).resolves.toEqual({ logicalOrigin: origin, fetchBase: origin });
  });

  it("applies a valid hosted config that arrives before the deadline", async () => {
    vi.stubGlobal("fetch", vi.fn<typeof fetch>(async () => hostedConfig()));
    await expect(browserOrigins(new AbortController().signal)).resolves.toEqual({
      logicalOrigin: "https://api.peppy.test", fetchBase: origin, accountOrigin: "https://account.peppy.test",
    });
  });

  it("applies a hosted config when AbortSignal.any and AbortSignal.timeout are unavailable", async () => {
    const statics = AbortSignal as unknown as { any?: unknown; timeout?: unknown };
    const { any, timeout } = statics;
    delete statics.any;
    delete statics.timeout;
    try {
      vi.stubGlobal("fetch", vi.fn<typeof fetch>(async () => hostedConfig()));
      await expect(browserOrigins(new AbortController().signal)).resolves.toEqual({
        logicalOrigin: "https://api.peppy.test", fetchBase: origin, accountOrigin: "https://account.peppy.test",
      });
    } finally {
      statics.any = any;
      statics.timeout = timeout;
    }
  });

  it("stops boot instead of falling back when the lifetime is aborted while config is pending", async () => {
    vi.stubGlobal("fetch", stalledFetch());
    const lifetime = new AbortController();
    const pending = browserOrigins(lifetime.signal);
    lifetime.abort();
    await expect(pending).rejects.toBeInstanceOf(TransportError);
  });
});
