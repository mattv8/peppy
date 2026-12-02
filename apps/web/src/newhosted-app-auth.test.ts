import { afterEach, describe, expect, it, vi } from "vitest";
import {
  beginHostedAuthorization,
  exchangeHostedCallback,
  retryHostedAuthorizationAfterSignIn,
} from "./newhosted-app-auth";
import type { HostedWebConfig } from "./newhosted-app-auth";

const STORAGE_KEY = "peppy.hosted-app-auth.v1";
const verifier = "v".repeat(43);
const state = "s".repeat(43);
const hostedConfig: HostedWebConfig = {
  apiOrigin: "https://api.example.test",
  accountUrl: "https://account.example.test/sign-in",
};

function pending(retriedAfterSignIn = false): string {
  return JSON.stringify({ verifier, state, retriedAfterSignIn });
}

function mockBrowser(href: string): {
  assign: ReturnType<typeof vi.fn>;
  replaceState: ReturnType<typeof vi.fn>;
  storage: Map<string, string>;
} {
  const storage = new Map<string, string>();
  const assign = vi.fn();
  const replaceState = vi.fn();
  vi.stubGlobal("sessionStorage", {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => { storage.set(key, value); },
    removeItem: (key: string) => { storage.delete(key); },
  });
  vi.stubGlobal("location", { href, assign });
  vi.stubGlobal("history", { replaceState });
  vi.stubGlobal("crypto", {
    getRandomValues: (bytes: Uint8Array) => bytes.fill(1),
    subtle: { digest: vi.fn(async () => new Uint8Array(32).fill(2).buffer) },
  });
  return { assign, replaceState, storage };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("hosted app authorization", () => {
  it("writes the pending verifier after its challenge is computed and before navigation", async () => {
    const { assign, storage } = mockBrowser("https://app.example.test/");
    let finishDigest: ((value: ArrayBuffer) => void) | undefined;
    const digest = vi.fn(() => new Promise<ArrayBuffer>(resolve => { finishDigest = resolve; }));
    vi.stubGlobal("crypto", {
      getRandomValues: (bytes: Uint8Array) => bytes.fill(1),
      subtle: { digest },
    });
    const authorization = beginHostedAuthorization(hostedConfig);
    expect(storage.has(STORAGE_KEY)).toBe(false);
    finishDigest?.(new Uint8Array(32).fill(2).buffer);
    await authorization;
    const saved = JSON.parse(storage.get(STORAGE_KEY) ?? "");
    const url = new URL(assign.mock.calls[0][0]);
    expect(digest).toHaveBeenCalledWith("SHA-256", new TextEncoder().encode(saved.verifier));
    expect(assign).toHaveBeenCalledTimes(1);
    expect(url.searchParams.get("state")).toBe(saved.state);
    expect(url.searchParams.get("challenge")).toBe(btoa(String.fromCharCode(...new Uint8Array(32).fill(2))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, ""));
  });

  it("clears only its own pending authorization if navigation throws", async () => {
    const { assign, storage } = mockBrowser("https://app.example.test/");
    assign.mockImplementationOnce(() => { throw new Error("blocked"); });
    await expect(beginHostedAuthorization(hostedConfig)).rejects.toThrow();
    expect(storage.has(STORAGE_KEY)).toBe(false);
    assign.mockImplementationOnce(() => { storage.set(STORAGE_KEY, pending()); throw new Error("blocked"); });
    await expect(beginHostedAuthorization(hostedConfig)).rejects.toThrow();
    expect(storage.get(STORAGE_KEY)).toBe(pending());
  });
  it.each(["abcdefghijklmnop", "bad!", ""])("preserves only a valid MCP request across authorization: %s", async id => {
    const { assign, replaceState, storage } = mockBrowser(`https://app.example.test/approve?mcp_authorize=${id}#done`);
    await beginHostedAuthorization(hostedConfig);
    const saved = JSON.parse(storage.get(STORAGE_KEY) ?? "");
    const valid = id === "abcdefghijklmnop";
    expect(saved.mcpAuthorize).toBe(valid ? id : undefined);
    expect(assign.mock.calls[0][0]).not.toContain("mcp_authorize");
    vi.stubGlobal("location", { href: `https://app.example.test/approve?enrollment_code=code&state=${saved.state}#done` });
    const fetch = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => new Response(JSON.stringify({ csrf_token: "csrf" }), { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    await expect(exchangeHostedCallback(vi.fn())).resolves.toBe("complete");
    expect(replaceState).toHaveBeenLastCalledWith(null, "", valid ? `/approve?mcp_authorize=${id}#done` : "/approve#done");
    expect(fetch.mock.calls[0][1]?.body).not.toContain(id || "mcp_authorize");
  });

  it("restores a pending MCP request when exchange must be retried", async () => {
    const id = "abcdefghijklmnop";
    const { replaceState, storage } = mockBrowser(`https://app.example.test/callback?enrollment_code=code&state=${state}#done`);
    storage.set(STORAGE_KEY, JSON.stringify({ verifier, state, retriedAfterSignIn: false, mcpAuthorize: id }));
    vi.stubGlobal("fetch", vi.fn(async () => new Response(null, { status: 500 })));
    await expect(exchangeHostedCallback(vi.fn())).resolves.toBe("retry");
    expect(replaceState).toHaveBeenLastCalledWith(null, "", `/callback?mcp_authorize=${id}#done`);
  });

  it("retains the MCP request through the one-time authorization retry", async () => {
    const id = "abcdefghijklmnop";
    const { storage } = mockBrowser("https://app.example.test/");
    storage.set(STORAGE_KEY, JSON.stringify({ verifier, state, retriedAfterSignIn: false, mcpAuthorize: id }));
    await expect(retryHostedAuthorizationAfterSignIn(hostedConfig)).resolves.toBe(true);
    expect(JSON.parse(storage.get(STORAGE_KEY) ?? "")).toMatchObject({ mcpAuthorize: id, retriedAfterSignIn: true });
  });

  it("rejects malformed stored MCP context", async () => {
    const { replaceState, storage } = mockBrowser(`https://app.example.test/callback?enrollment_code=code&state=${state}`);
    storage.set(STORAGE_KEY, JSON.stringify({ verifier, state, retriedAfterSignIn: false, mcpAuthorize: "../invalid" }));
    const fetch = vi.fn();
    vi.stubGlobal("fetch", fetch);
    await expect(exchangeHostedCallback(vi.fn())).resolves.toBe("retry");
    expect(replaceState).toHaveBeenLastCalledWith(null, "", "/callback");
    expect(fetch).not.toHaveBeenCalled();
  });
  it("retries a pending authorization once and persists the retry guard", async () => {
    const { assign, storage } = mockBrowser("https://app.example.test/");
    storage.set(STORAGE_KEY, pending());

    await expect(retryHostedAuthorizationAfterSignIn(hostedConfig)).resolves.toBe(true);
    await expect(retryHostedAuthorizationAfterSignIn(hostedConfig)).resolves.toBe(false);

    expect(assign).toHaveBeenCalledTimes(1);
    expect(JSON.parse(storage.get(STORAGE_KEY) ?? "")).toMatchObject({ retriedAfterSignIn: true });
  });

  it("clears an invalid callback state without exchanging or resurrecting its retry", async () => {
    const { assign, replaceState, storage } = mockBrowser("https://app.example.test/callback?enrollment_code=code&state=wrong");
    storage.set(STORAGE_KEY, pending());
    const fetch = vi.fn();
    vi.stubGlobal("fetch", fetch);

    await expect(exchangeHostedCallback(vi.fn())).resolves.toBe("retry");
    await expect(retryHostedAuthorizationAfterSignIn(hostedConfig)).resolves.toBe(false);

    expect(storage.has(STORAGE_KEY)).toBe(false);
    expect(fetch).not.toHaveBeenCalled();
    expect(assign).not.toHaveBeenCalled();
    expect(replaceState).toHaveBeenCalledWith(null, "", "/callback");
  });

  it("stores callback CSRF and scrubs callback parameters after a valid exchange", async () => {
    const { replaceState, storage } = mockBrowser(`https://app.example.test/callback?enrollment_code=code&state=${state}#done`);
    storage.set(STORAGE_KEY, pending());
    const fetch = vi.fn(async () => new Response(JSON.stringify({ csrf_token: "csrf-token" }), { status: 200 }));
    const setCsrf = vi.fn(async () => undefined);
    vi.stubGlobal("fetch", fetch);

    await expect(exchangeHostedCallback(setCsrf)).resolves.toBe("complete");

    expect(setCsrf).toHaveBeenCalledWith("csrf-token");
    expect(storage.has(STORAGE_KEY)).toBe(false);
    expect(replaceState).toHaveBeenCalledWith(null, "", "/callback#done");
    expect(fetch).toHaveBeenCalledWith("/hosted/v1/web/app-session", expect.objectContaining({
      method: "POST",
      credentials: "include",
      body: JSON.stringify({ code: "code", verifier }),
    }));
  });
});
