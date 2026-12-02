import "fake-indexeddb/auto";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RememberedUnlock } from "./remembered-unlock.js";

const origin = "https://peppy.test";
const account = "11111111-1111-7111-8111-111111111111";
const vault = "33333333-3333-7333-8333-333333333333";
const identity = JSON.stringify({ metadata: { vaultId: vault, deviceId: "device", epoch: "1" } });
const rotatedIdentity = JSON.stringify({ metadata: { vaultId: vault, deviceId: "device", epoch: "2" } });

function unlock(databaseName = `remembered-${crypto.randomUUID()}`): RememberedUnlock {
  return new RememberedUnlock(databaseName, { origin, crypto });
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

  it("remembers, recovers and clears without network access", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const fetcher = vi.spyOn(globalThis, "fetch").mockRejectedValue(new Error("offline"));
    const open = vi.spyOn(indexedDB, "open");
    const cache = unlock(databaseName);
    await expect(cache.remember(identity, "phrase")).resolves.toStrictEqual({ remember: "saved" });
    await expect(cache.recover(identity)).resolves.toBe("phrase");
    await cache.clear();
    expect(fetcher).not.toHaveBeenCalled();
    expect(open).toHaveBeenCalledWith(`${databaseName}-remembered-unlock-v1`, 2);
  });

  it("reports invalid identities and crypto errors", async () => {
    await expect(unlock().remember("invalid", "phrase")).resolves.toEqual({ remember: "failed" });
    vi.spyOn(crypto.subtle, "digest").mockRejectedValueOnce(new Error("crypto unavailable"));
    await expect(unlock().remember(identity, "phrase")).resolves.toEqual({ remember: "failed" });
  });

  it("reports missing crypto and storage failure", async () => {
    const name = `remembered-${crypto.randomUUID()}`;
    const savedCrypto = globalThis.crypto;
    vi.stubGlobal("crypto", undefined);
    try {
      const cache = new RememberedUnlock(name, { origin });
      await expect(cache.remember(identity, "phrase")).resolves.toEqual({ remember: "failed" });
    } finally {
      vi.stubGlobal("crypto", savedCrypto);
    }
    vi.spyOn(indexedDB, "open").mockImplementationOnce(() => { throw new Error("storage unavailable"); });
    await expect(unlock().remember(identity, "phrase")).resolves.toEqual({ remember: "failed" });
  });

  it("does not allocate a cache record for oversized secrets or identities", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const cache = unlock(databaseName);
    await expect(cache.remember(identity, "p".repeat(4097))).resolves.toEqual({ remember: "failed" });
    await expect(cache.remember(`${identity}${"x".repeat(64 * 1024)}`, "phrase")).resolves.toEqual({ remember: "failed" });

    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("fails closed and deletes an authenticated-tampered ciphertext", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(databaseName).remember(identity, "phrase");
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

    await expect(unlock(databaseName).recover(identity)).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("binds recovery to the canonical origin and exact wrapped identity", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(databaseName).remember(identity, "phrase");

    await expect(unlock(databaseName).recover(rotatedIdentity)).resolves.toBeUndefined();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();
    await unlock(databaseName).remember(identity, "phrase");
    const otherOrigin = new RememberedUnlock(databaseName, { origin: "https://other.peppy.test", crypto });
    await expect(otherOrigin.recover(identity)).resolves.toBeUndefined();
    expect(await cacheRecords(databaseName)).toStrictEqual({ record: undefined, key: undefined });
  });

  it("stores only ciphertext and a nonextractable encryption key", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(databaseName).remember(identity, "a private phrase");

    const { record, key } = await cacheRecords(databaseName);
    expect(JSON.stringify(record)).not.toContain("a private phrase");
    expect(key?.extractable).toBe(false);
  });

  it.each([false, true])("wipes encryption input before storage settles (blocked: %s)", async blocked => {
    const encrypt = crypto.subtle.encrypt.bind(crypto.subtle);
    let plaintext: BufferSource | undefined;
    vi.spyOn(crypto.subtle, "encrypt").mockImplementation((algorithm, key, data) => {
      plaintext = data;
      return encrypt(algorithm, key, data);
    });
    if (blocked) vi.spyOn(indexedDB, "open").mockImplementation(() => ({} as IDBOpenDBRequest));
    const controller = new AbortController();
    const cache = new RememberedUnlock(`remembered-${crypto.randomUUID()}`, { origin, crypto });
    const save = cache.remember(identity, "private phrase", controller.signal);
    if (blocked) {
      await vi.waitFor(() => expect(indexedDB.open).toHaveBeenCalled());
      controller.abort();
      await expect(save).resolves.toEqual({ remember: "failed" });
    } else {
      await expect(save).resolves.toEqual({ remember: "saved" });
    }
    expect(plaintext).toBeDefined();
    const bytes = plaintext instanceof ArrayBuffer
      ? new Uint8Array(plaintext)
      : new Uint8Array(plaintext!.buffer, plaintext!.byteOffset, plaintext!.byteLength);
    expect([...bytes]).toEqual(new Array(bytes.length).fill(0));
  });

  it("deletes a version 2 record and its key instead of recovering it", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const database = await new Promise<IDBDatabase>((resolve, reject) => {
      const request = indexedDB.open(`${databaseName}-remembered-unlock-v1`, 2);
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
    const aad = new TextEncoder().encode(`peppy.remembered-unlock.v2\0${account}\0${origin}\0${[...new Uint8Array(identityDigest)].map(byte => byte.toString(16).padStart(2, "0")).join("")}`);
    const ciphertext = await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData: aad }, key, new TextEncoder().encode("phrase"));
    const transaction = database.transaction(["records", "keys"], "readwrite");
    transaction.objectStore("records").put({ version: 2, accountId: account, vaultId: vault, origin, identityDigest, iv: iv.buffer, ciphertext }, "current");
    transaction.objectStore("keys").put(key, "current");
    await new Promise<void>((resolve, reject) => {
      transaction.oncomplete = () => resolve();
      transaction.onabort = transaction.onerror = () => reject(transaction.error);
    });
    database.close();

    await expect(unlock(databaseName).recover(identity)).resolves.toBeUndefined();
    expect(await cacheRecords(databaseName)).toStrictEqual({ record: undefined, key: undefined });
  });

  it.each(["vaultId", "origin", "identityDigest"] as const)("clears a record with tampered %s", async field => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const cache = unlock(databaseName);
    await cache.remember(identity, "phrase");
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
        const record = request.result;
        if (field === "identityDigest") new Uint8Array(record.identityDigest)[0] ^= 1;
        else record[field] = field === "origin" ? "https://other.test" : "22222222-2222-7222-8222-222222222222";
        store.put(record, "current");
      };
      transaction.oncomplete = () => resolve();
      transaction.onabort = transaction.onerror = () => reject(transaction.error);
    });
    database.close();
    await expect(cache.recover(identity)).resolves.toBeUndefined();
    expect(await cacheRecords(databaseName)).toStrictEqual({ record: undefined, key: undefined });
  });

  it("rekeys an existing record to the new identity", async () => {
    const cache = unlock();
    await expect(cache.remember(identity, "old phrase")).resolves.toEqual({ remember: "saved" });
    await expect(cache.remember(rotatedIdentity, "new phrase")).resolves.toEqual({ remember: "saved" });
    await expect(cache.recover(rotatedIdentity)).resolves.toBe("new phrase");
    await expect(cache.recover(identity)).resolves.toBeUndefined();
  });

  it("recovers a version 3 explicit opt-in record", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(databaseName).remember(identity, "phrase");

    await expect(unlock(databaseName).recover(identity)).resolves.toBe("phrase");
    expect((await cacheRecords(databaseName)).record).toMatchObject({ version: 3 });
  });

  it("fences a pending save when cleared", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    let release!: (digest: ArrayBuffer) => void;
    const gate = new Promise<ArrayBuffer>(resolve => { release = resolve; });
    const subtle = crypto.subtle;
    vi.spyOn(subtle, "digest").mockImplementationOnce(() => gate);
    const cache = unlock(databaseName);
    const save = cache.remember(identity, "phrase");
    await Promise.resolve();
    await cache.clear();
    release(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(identity)));
    await expect(save).resolves.toEqual({ remember: "failed" });

    expect((await cacheRecords(databaseName)).record).toBeUndefined();
  });

  it("cancels a slow digest without a later write", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    const digest = crypto.subtle.digest.bind(crypto.subtle);
    let release!: (value: ArrayBuffer) => void;
    const gate = new Promise<ArrayBuffer>(resolve => { release = resolve; });
    let started = false;
    vi.spyOn(crypto.subtle, "digest").mockImplementationOnce(() => { started = true; return gate; });
    const controller = new AbortController();
    const save = unlock(databaseName).remember(identity, "phrase", controller.signal);
    await vi.waitFor(() => expect(started).toBe(true));
    controller.abort();
    await expect(save).resolves.toEqual({ remember: "failed" });
    release(await digest("SHA-256", new TextEncoder().encode(identity)));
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
    await expect(unlock(databaseName).remember(identity, "phrase", controller.signal)).resolves.toEqual({ remember: "failed" });
    vi.restoreAllMocks();
    expect((await cacheRecords(databaseName)).record).toBeUndefined();
    const completedController = new AbortController();
    const saved = await unlock(databaseName).remember(identity, "phrase", completedController.signal);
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
    await expect(unlock(databaseName).remember(identity, "phrase", controller.signal)).resolves.toEqual({ remember: "saved" });
    vi.restoreAllMocks();
    expect((await cacheRecords(databaseName)).record).toBeDefined();
  });

  it("does not return a decrypted phrase when clear fences recovery", async () => {
    const databaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(databaseName).remember(identity, "phrase");
    const decrypt = crypto.subtle.decrypt.bind(crypto.subtle);
    let release!: (value: ArrayBuffer) => void;
    const gate = new Promise<ArrayBuffer>(resolve => { release = resolve; });
    let started = false;
    let decrypted!: Promise<ArrayBuffer>;
    vi.spyOn(crypto.subtle, "decrypt").mockImplementationOnce((...args) => {
      started = true;
      decrypted = decrypt(...args);
      return gate;
    });
    const cache = unlock(databaseName);
    const recovery = cache.recover(identity);
    await vi.waitFor(() => expect(started).toBe(true));
    const cleared = cache.clear();
    release(await decrypted);
    await cleared;

    await expect(recovery).resolves.toBeUndefined();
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
    const cache = unlock(databaseName);

    const save = cache.remember(identity, "phrase");
    await vi.waitFor(() => expect(digestStarted).toBe(true));
    expire();
    await expect(save).resolves.toEqual({ remember: "failed" });
    release(await digest("SHA-256", new TextEncoder().encode(identity)));
    await vi.waitFor(async () => expect((await cacheRecords(databaseName)).record).toBeUndefined());

    expect((await cacheRecords(databaseName)).record).toBeUndefined();
    vi.restoreAllMocks();
    const recoveryDatabaseName = `remembered-${crypto.randomUUID()}`;
    await unlock(recoveryDatabaseName).remember(identity, "phrase");
    vi.spyOn(globalThis, "setTimeout").mockImplementation(((callback: TimerHandler, delay?: number) => {
      if (delay === 10_000) expire = callback as () => void;
      return 0 as unknown as ReturnType<typeof setTimeout>;
    }) as unknown as typeof setTimeout);
    let releaseDecrypt!: (value: ArrayBuffer) => void;
    const delayedDecrypt = new Promise<ArrayBuffer>(resolve => { releaseDecrypt = resolve; });
    let decryptStarted = false;
    vi.spyOn(subtle, "decrypt").mockImplementationOnce(() => { decryptStarted = true; return delayedDecrypt; });
    const recovery = unlock(recoveryDatabaseName).recover(identity);
    await vi.waitFor(() => expect(decryptStarted).toBe(true));
    expire();

    await expect(recovery).resolves.toBeUndefined();
    releaseDecrypt(new ArrayBuffer(0));
  });
});
