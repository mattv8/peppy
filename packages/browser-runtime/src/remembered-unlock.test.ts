import "fake-indexeddb/auto";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RememberedUnlock } from "./remembered-unlock.js";

const origin = "https://peppy.test";
const account = "11111111-1111-7111-8111-111111111111";
const otherAccount = "22222222-2222-7222-8222-222222222222";
const vault = "33333333-3333-7333-8333-333333333333";
const identity = JSON.stringify({ metadata: { vaultId: vault, deviceId: "device", epoch: "1" } });
const rotatedIdentity = JSON.stringify({ metadata: { vaultId: vault, deviceId: "device", epoch: "2" } });

function sessionFetch(
  session: unknown = { signed_in: true, account_id: account },
  sessionStatus = 200,
  appAccount: unknown = { account_id: account, vault_id: vault },
  appAccountStatus = 200,
): typeof fetch {
  return vi.fn(async input => {
    const path = new URL(String(input)).pathname;
    const [body, status] = path === "/hosted/v1/web/app-session" ? [session, sessionStatus] : [appAccount, appAccountStatus];
    return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
  }) as unknown as typeof fetch;
}

function unlock(fetch = sessionFetch(), databaseName = `remembered-${crypto.randomUUID()}`): RememberedUnlock {
  return new RememberedUnlock(databaseName, { origin, fetch, crypto });
}

async function cacheRecords(databaseName: string): Promise<{ record: unknown; key: CryptoKey | undefined }> {
  const database = await new Promise<IDBDatabase>((resolve, reject) => {
    const request = indexedDB.open(`${databaseName}-remembered-unlock-v1`, 2);
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
  if (!database.objectStoreNames.contains("records") || !database.objectStoreNames.contains("keys")) {
    database.close();
    return { record: undefined, key: undefined };
  }
  const transaction = database.transaction(["records", "keys"], "readonly");
  const recordRequest = transaction.objectStore("records").get("current");
  const keyRequest = transaction.objectStore("keys").get("current");
  const result = await new Promise<{ record: unknown; key: CryptoKey | undefined }>((resolve, reject) => {
    transaction.oncomplete = () => resolve({ record: recordRequest.result, key: keyRequest.result });
    transaction.onabort = transaction.onerror = () => reject(transaction.error);
  });
  database.close();
  return result;
}

describe("RememberedUnlock", () => {
  afterEach(() => vi.restoreAllMocks());

  it("restores a phrase only for the authenticated account", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await expect(unlock(sessionFetch(), databaseName).remember(identity, "phrase")).resolves.toEqual({ remember: "saved" });

    await expect(unlock(sessionFetch(), databaseName).recover(identity)).resolves.toBe("phrase");
  });

  it("reports definitive and transient session failures", async () => {
    for (const fetcher of [sessionFetch({ signed_in: false }), sessionFetch({}, 401), sessionFetch(undefined, 200, { account_id: otherAccount, vault_id: vault })]) {
      await expect(unlock(fetcher).remember(identity, "phrase")).resolves.toEqual({ remember: "failed", reason: "no-account-session" });
    }
    await expect(unlock(sessionFetch({}, 503)).remember(identity, "phrase")).resolves.toEqual({ remember: "failed", reason: "unavailable" });
    await expect(unlock().remember("invalid", "phrase")).resolves.toEqual({ remember: "failed", reason: "unavailable" });
  });

  it("reports crypto errors and a session cleared during the final check", async () => {
    vi.spyOn(crypto.subtle, "digest").mockRejectedValueOnce(new Error("crypto unavailable"));
    await expect(unlock().remember(identity, "phrase")).resolves.toEqual({ remember: "failed", reason: "unavailable" });
    let calls = 0;
    const fetcher = vi.fn(async input => {
      calls += 1;
      if (calls === 3) return new Response(JSON.stringify({ signed_in: false }));
      return sessionFetch()(input);
    }) as unknown as typeof fetch;
    await expect(unlock(fetcher).remember(identity, "phrase")).resolves.toEqual({ remember: "failed", reason: "no-account-session" });
  });

  it("reports missing crypto, storage failure, and a transient final check", async () => {
    const name = `remembered-${crypto.randomUUID()}`;
    const savedCrypto = globalThis.crypto;
    vi.stubGlobal("crypto", undefined);
    try {
      const cache = new RememberedUnlock(name, { origin, fetch: sessionFetch() });
      await expect(cache.remember(identity, "phrase")).resolves.toEqual({ remember: "failed", reason: "unavailable" });
    } finally {
      vi.stubGlobal("crypto", savedCrypto);
    }
    vi.spyOn(indexedDB, "open").mockImplementationOnce(() => { throw new Error("storage unavailable"); });
    await expect(unlock().remember(identity, "phrase")).resolves.toEqual({ remember: "failed", reason: "unavailable" });
    let calls = 0;
    const fetcher = vi.fn(async input => {
      calls += 1;
      if (calls === 3) return new Response("unavailable", { status: 503 });
      return sessionFetch()(input);
    }) as unknown as typeof fetch;
    await expect(unlock(fetcher).remember(identity, "phrase")).resolves.toEqual({ remember: "failed", reason: "unavailable" });
  });

  it("deletes recovery when the session is signed out or belongs to another account", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");

    await expect(unlock(sessionFetch({ signed_in: false }), databaseName).recover(identity)).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();

    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");
    await expect(unlock(sessionFetch({ signed_in: true, account_id: otherAccount }), databaseName).recover(identity)).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("deletes recovery after a definitive 401", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");

    await expect(unlock(sessionFetch({ error: "unauthenticated" }, 401), databaseName).recover(identity)).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("preserves recovery on a transient session outage", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");

    await expect(unlock(sessionFetch({ error: "unavailable" }, 503), databaseName).recover(identity)).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeDefined();
  });

  it("does not cache a phrase when the authenticated account does not own the identity vault", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await expect(unlock(sessionFetch(undefined, 200, { account_id: account, vault_id: otherAccount }), databaseName).remember(identity, "phrase")).resolves.toEqual({ remember: "failed", reason: "no-account-session" });

    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("does not allocate a cache record for oversized secrets or identities", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const cache = unlock(sessionFetch(), databaseName);
    await expect(cache.remember(identity, "p".repeat(4097))).resolves.toEqual({ remember: "failed", reason: "unavailable" });
    await expect(cache.remember(`${identity}${"x".repeat(64 * 1024)}`, "phrase")).resolves.toEqual({ remember: "failed", reason: "unavailable" });

    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("fails closed and deletes an authenticated-tampered ciphertext", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");
    const database = await new Promise<IDBDatabase>((resolve, reject) => {
      const request = indexedDB.open(`${databaseName}-remembered-unlock-v1`, 2);
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    const transaction = database.transaction("records", "readwrite");
    const store = transaction.objectStore("records");
    const request = store.get("current");
    await new Promise<void>((resolve, reject) => {
      request.onsuccess = () => {
        const record = request.result as { ciphertext: ArrayBuffer };
        new Uint8Array(record.ciphertext)[0] ^= 1;
        store.put(record, "current");
      };
      transaction.oncomplete = () => resolve();
      transaction.onabort = transaction.onerror = () => reject(transaction.error);
    });
    database.close();

    await expect(unlock(sessionFetch(), databaseName).recover(identity)).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("binds recovery to the canonical origin and exact wrapped identity", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");

    await expect(unlock(sessionFetch(), databaseName).recover(rotatedIdentity)).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();
    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");
    const otherOrigin = new RememberedUnlock(databaseName, { origin: "https://other.peppy.test", fetch: sessionFetch(), crypto });
    await expect(otherOrigin.recover(identity)).resolves.toBeUndefined();
  });

  it("stores only ciphertext and a nonextractable encryption key", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), databaseName).remember(identity, "a private phrase");

    const { record, key } = await cacheRecords(databaseName);
    expect(JSON.stringify(record)).not.toContain("a private phrase");
    expect(key?.extractable).toBe(false);
  });

  it("deletes a valid baseline automatic record instead of recovering it", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const database = await new Promise<IDBDatabase>((resolve, reject) => {
      const request = indexedDB.open(`${databaseName}-remembered-unlock-v1`, 1);
      request.onupgradeneeded = () => {
        request.result.createObjectStore("records");
        request.result.createObjectStore("keys");
      };
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    const identityDigest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(identity));
    const key = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const aad = new TextEncoder().encode(`peppy.remembered-unlock.v1\0${account}\0${origin}\0${[...new Uint8Array(identityDigest)].map(byte => byte.toString(16).padStart(2, "0")).join("")}`);
    const ciphertext = await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData: aad }, key, new TextEncoder().encode("phrase"));
    const transaction = database.transaction(["records", "keys"], "readwrite");
    transaction.objectStore("records").put({ version: 1, accountId: account, vaultId: vault, origin, identityDigest, iv: iv.buffer, ciphertext }, "current");
    transaction.objectStore("keys").put(key, "current");
    await new Promise<void>((resolve, reject) => {
      transaction.oncomplete = () => resolve();
      transaction.onabort = transaction.onerror = () => reject(transaction.error);
    });
    database.close();

    await expect(unlock(sessionFetch(), databaseName).recover(identity)).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("recovers a version 2 explicit opt-in record", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");

    await expect(unlock(sessionFetch(), databaseName).recover(identity)).resolves.toBe("phrase");
    expect((await cacheRecords(databaseName)).record).toMatchObject({ version: 2 });
  });

  it("fences a pending save when cleared", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    let release!: (digest: ArrayBuffer) => void;
    const gate = new Promise<ArrayBuffer>(resolve => { release = resolve; });
    const subtle = crypto.subtle;
    vi.spyOn(subtle, "digest").mockImplementationOnce(() => gate);
    const cache = unlock(sessionFetch(), databaseName);
    const save = cache.remember(identity, "phrase");
    await Promise.resolve();
    await cache.clear();
    release(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(identity)));
    await expect(save).resolves.toEqual({ remember: "failed", reason: "unavailable" });

    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("cancels a slow session check without a later write", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    let release!: () => void;
    const gate = new Promise<void>(resolve => { release = resolve; });
    let started = false;
    const fetcher = vi.fn(async input => {
      started = true;
      await gate;
      return sessionFetch()(input);
    }) as unknown as typeof fetch;
    const controller = new AbortController();
    const save = unlock(fetcher, databaseName).remember(identity, "phrase", controller.signal);
    await vi.waitFor(() => expect(started).toBe(true));
    controller.abort();
    await expect(save).resolves.toEqual({ remember: "failed", reason: "unavailable" });
    release();
    await vi.waitFor(async () => expect((await cacheRecords(databaseName)).record).toBeUndefined());
  });

  it("aborts an active transaction and reports a completed transaction as saved", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const controller = new AbortController();
    const original = IDBObjectStore.prototype.put;
    vi.spyOn(IDBObjectStore.prototype, "put").mockImplementation(function (this: IDBObjectStore, ...args) {
      const result = original.apply(this, args);
      controller.abort();
      return result;
    });
    await expect(unlock(sessionFetch(), databaseName).remember(identity, "phrase", controller.signal)).resolves.toEqual({ remember: "failed", reason: "unavailable" });
    vi.restoreAllMocks();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();
    const completedController = new AbortController();
    const saved = await unlock(sessionFetch(), databaseName).remember(identity, "phrase", completedController.signal);
    completedController.abort();
    expect(saved).toEqual({ remember: "saved" });
    expect((await cacheRecords(databaseName)).record).toBeDefined();
  });

  it("reports saved if abort cannot stop a transaction that commits", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const controller = new AbortController();
    const original = IDBObjectStore.prototype.put;
    let puts = 0;
    vi.spyOn(IDBTransaction.prototype, "abort").mockImplementationOnce(() => { throw new DOMException("finished", "InvalidStateError"); });
    vi.spyOn(IDBObjectStore.prototype, "put").mockImplementation(function (this: IDBObjectStore, ...args) {
      const result = original.apply(this, args);
      if (++puts === 2) controller.abort();
      return result;
    });
    await expect(unlock(sessionFetch(), databaseName).remember(identity, "phrase", controller.signal)).resolves.toEqual({ remember: "saved" });
    vi.restoreAllMocks();
    expect((await cacheRecords(databaseName)).record).toBeDefined();
  });

  it("does not return a decrypted phrase when clear fences recovery", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");
    let release!: () => void;
    const recheck = new Promise<void>(resolve => { release = resolve; });
    let requests = 0;
    const fetcher = vi.fn(async input => {
      requests += 1;
      if (requests === 3) await recheck;
      const path = new URL(String(input)).pathname;
      const body = path === "/hosted/v1/web/app-session" ? { signed_in: true, account_id: account } : { account_id: account, vault_id: vault };
      return new Response(JSON.stringify(body));
    }) as unknown as typeof fetch;
    const cache = unlock(fetcher, databaseName);
    const recovery = cache.recover(identity);
    await vi.waitFor(() => expect(requests).toBe(3));
    const cleared = cache.clear();
    release();
    await cleared;

    await expect(recovery).resolves.toBeUndefined();
  });

  it("uses no-store credentialed requests that reject redirects", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const fetcher = sessionFetch();
    await unlock(fetcher, databaseName).remember(identity, "phrase");

    expect(fetcher).toHaveBeenCalledWith(`${origin}/hosted/v1/web/app-session`, expect.objectContaining({ credentials: "include", cache: "no-store", redirect: "error" }));
    expect(fetcher).toHaveBeenCalledWith(`${origin}/hosted/v1/web/app-account`, expect.objectContaining({ credentials: "include", cache: "no-store", redirect: "error" }));
  });

  it("aborts a bounded session request and preserves the cache", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), databaseName).remember(identity, "phrase");
    vi.spyOn(globalThis, "setTimeout").mockImplementation(((callback: TimerHandler) => {
      queueMicrotask(() => typeof callback === "function" && callback());
      return 0 as unknown as ReturnType<typeof setTimeout>;
    }) as unknown as typeof setTimeout);
    const fetcher = vi.fn((_input: RequestInfo | URL, init?: RequestInit) => new Promise<Response>((_resolve, reject) => {
      init?.signal?.addEventListener("abort", () => reject(new DOMException("timed out", "AbortError")));
    })) as unknown as typeof fetch;
    const recovery = unlock(fetcher, databaseName).recover(identity);
    await expect(recovery).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeDefined();
  });

  it("times out optional recovery and fences a late save", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const subtle = crypto.subtle;
    const digest = subtle.digest.bind(subtle);
    let release!: (value: ArrayBuffer) => void;
    let expire!: () => void;
    vi.spyOn(globalThis, "setTimeout").mockImplementation(((callback: TimerHandler, delay?: number) => {
      if (delay === 10_000) expire = callback as () => void;
      return 0 as unknown as ReturnType<typeof setTimeout>;
    }) as unknown as typeof setTimeout);
    const delayedDigest = new Promise<ArrayBuffer>(resolve => { release = resolve; });
    let digestStarted = false;
    vi.spyOn(subtle, "digest").mockImplementationOnce(() => { digestStarted = true; return delayedDigest; });
    const cache = unlock(sessionFetch(), databaseName);

    const save = cache.remember(identity, "phrase");
    await vi.waitFor(() => expect(digestStarted).toBe(true));
    expire();
    await expect(save).resolves.toEqual({ remember: "failed", reason: "unavailable" });
    release(await digest("SHA-256", new TextEncoder().encode(identity)));
    await vi.waitFor(async () => expect((await cacheRecords(databaseName)).record).toBeUndefined());

    expect((await cacheRecords(databaseName)).record).toBeUndefined();
    vi.restoreAllMocks();
    const recoveryDatabaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(sessionFetch(), recoveryDatabaseName).remember(identity, "phrase");
    vi.spyOn(globalThis, "setTimeout").mockImplementation(((callback: TimerHandler, delay?: number) => {
      if (delay === 10_000) expire = callback as () => void;
      return 0 as unknown as ReturnType<typeof setTimeout>;
    }) as unknown as typeof setTimeout);
    let releaseDecrypt!: (value: ArrayBuffer) => void;
    const delayedDecrypt = new Promise<ArrayBuffer>(resolve => { releaseDecrypt = resolve; });
    let decryptStarted = false;
    vi.spyOn(subtle, "decrypt").mockImplementationOnce(() => { decryptStarted = true; return delayedDecrypt; });
    const recovery = unlock(sessionFetch(), recoveryDatabaseName).recover(identity);
    await vi.waitFor(() => expect(decryptStarted).toBe(true));
    expire();

    await expect(recovery).resolves.toBeUndefined();
    releaseDecrypt(new ArrayBuffer(0));
  });
});
