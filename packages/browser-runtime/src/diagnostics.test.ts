import "fake-indexeddb/auto";
import { describe, expect, it, vi } from "vitest";
import {
  BrowserDiagnosticsController,
  WEB_DIAGNOSTIC_EVENTS,
  WEB_DIAGNOSTIC_FIELDS,
  createIndexedDbDiagnosticsStore,
  createIndexedDbRevocationStore,
  createMemoryDiagnosticsRevocationStore,
  createMemoryDiagnosticsStore,
  generateReportId,
  serializeGzippedOtlp,
  type BrowserDiagnosticsControllerOptions,
  type DiagnosticsBackingStore,
  type DiagnosticsGrantWireResponse,
  type DiagnosticsPersistedRecord,
  type DiagnosticsRevocationStore,
} from "./diagnostics";

const INGEST = "https://ingest.example.test";

it("falls back to deletion when disabling cannot write the wiped snapshot", async () => {
  const backing = createMemoryDiagnosticsStore();
  const store = {
    read: backing.read,
    write: async (record: DiagnosticsPersistedRecord) => {
      if (!record.grant) throw new Error("write failed");
      await backing.write(record);
    },
    deleteAll: vi.fn(() => backing.deleteAll()),
  };
  const { clock } = harness({ store, isHostedSession: () => true });
  const mint = grantFor(clock);
  const subject = harness({ store, isHostedSession: () => true, mintGrant: mint }).controller;
  await subject.setAutoShare(true);
  await subject.setAutoShare(false);
  expect(store.deleteAll).toHaveBeenCalled();
  expect(await backing.read()).toBeNull();
});

it("does not restore Auto-share after both the wipe write and deletion fail", async () => {
  const backing = createMemoryDiagnosticsStore();
  const revocationStore = createMemoryDiagnosticsRevocationStore();
  let fail = false;
  const store: DiagnosticsBackingStore = {
    read: backing.read,
    write: async (record) => {
      if (fail) throw new Error("write failed");
      await backing.write(record);
    },
    deleteAll: async () => {
      if (fail) throw new Error("delete failed");
      await backing.deleteAll();
    },
  };
  const clock = { now: 1_700_000_000_000 };
  const subject = harness({ store, revocationStore, isHostedSession: () => true, mintGrant: grantFor(clock) }).controller;
  await subject.setAutoShare(true);
  const persisted = await backing.read();
  fail = true;
  await expect(subject.setAutoShare(false)).rejects.toMatchObject({ code: "diagnostics-storage" });
  expect(await subject.getState()).toMatchObject({ autoShareEnabled: false, storageError: true });
  fail = false;
  expect(await backing.read()).toEqual(persisted);

  const restarted = harness({ store, revocationStore, isHostedSession: () => true }).controller;
  expect(await restarted.getState()).toMatchObject({ autoShareEnabled: false });
  expect((await backing.read())?.grant ?? null).toBeNull();
});

it("rejects clear when the durable write of the cleared records fails", async () => {
  const backing = createMemoryDiagnosticsStore();
  await backing.write({ enabled: false, current: "event=1 session=1 timestamp_ms=1 trace=1", previous: "", grant: null });
  const controller = harness({
    store: {
      ...backing,
      write: async () => {
        throw new Error("failed");
      },
    },
  }).controller;
  await expect(controller.clear()).rejects.toMatchObject({ code: "diagnostics-storage" });
  expect(await controller.getState()).toMatchObject({ storageError: true });
});

it.each(["off", "clear", "lifecycle"] as const)("cancels a pending mint on %s", async (action) => {
  let resolve!: (wire: DiagnosticsGrantWireResponse) => void;
  const mint = vi.fn(() => new Promise<DiagnosticsGrantWireResponse>((done) => { resolve = done; }));
  const { controller, clock, store } = harness({ isHostedSession: () => true, mintGrant: mint });
  await controller.hydrate();
  const on = controller.setAutoShare(true);
  await vi.waitFor(() => expect(mint).toHaveBeenCalledOnce());
  const off = action === "off" ? controller.setAutoShare(false) : action === "clear" ? controller.clear() : controller.wipeOnLifecycleEnd();
  resolve(await grantFor(clock)());
  await expect(on).rejects.toMatchObject({ code: "diagnostics-auto-share" });
  await off;
  expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
  expect((await store.read())?.grant ?? null).toBeNull();
});

it("coalesces simultaneous mint requests", async () => {
  let resolve!: (wire: DiagnosticsGrantWireResponse) => void;
  const mint = vi.fn(() => new Promise<DiagnosticsGrantWireResponse>((done) => { resolve = done; }));
  const { controller, clock } = harness({ isHostedSession: () => true, mintGrant: mint });
  const first = controller.setAutoShare(true);
  const second = controller.setAutoShare(true);
  await vi.waitFor(() => expect(mint).toHaveBeenCalledOnce());
  resolve(await grantFor(clock)());
  await Promise.all([first, second]);
  expect(mint).toHaveBeenCalledOnce();
  controller.stopTimer();
});

it("clear rejects when deletion fails during Auto-share and a restart does not restore it", async () => {
  const backing = createMemoryDiagnosticsStore();
  const revocationStore = createMemoryDiagnosticsRevocationStore();
  const store: DiagnosticsBackingStore = {
    read: backing.read,
    write: backing.write,
    deleteAll: async () => { throw new Error("delete failed"); },
  };
  const clock = { now: 1_700_000_000_000 };
  const subject = harness({ store, revocationStore, isHostedSession: () => true, mintGrant: grantFor(clock) }).controller;
  await subject.setAutoShare(true);
  const persisted = await backing.read();
  expect(persisted?.grant).not.toBeNull();

  await expect(subject.clear()).rejects.toMatchObject({ code: "diagnostics-storage" });
  expect(await subject.getState()).toMatchObject({ autoShareEnabled: false, storageError: true });
  expect(await backing.read()).toEqual(persisted);

  const restarted = harness({ store, revocationStore, isHostedSession: () => true }).controller;
  expect(await restarted.getState()).toMatchObject({ autoShareEnabled: false });
  expect((await backing.read())?.grant ?? null).toBeNull();
});

describe("failed cleanup reporting", () => {
  const clock = { now: 1_700_000_000_000 };
  const RECORDED = "revocation was recorded";
  const UNRECORDED = "could not be recorded; stored consent may remain on disk";

  function failingRevocationStore(): DiagnosticsRevocationStore {
    return {
      ...createMemoryDiagnosticsRevocationStore(),
      markRevoked: async () => { throw new Error("revocation write failed"); },
    };
  }

  it("keeps Auto-share off after a failed read and failed deletion while disabling", async () => {
    const backing = createMemoryDiagnosticsStore();
    const revocationStore = createMemoryDiagnosticsRevocationStore();
    let fail = false;
    const store: DiagnosticsBackingStore = {
      read: async () => {
        if (fail) throw new Error("read failed");
        return backing.read();
      },
      write: backing.write,
      deleteAll: async () => {
        if (fail) throw new Error("delete failed");
        await backing.deleteAll();
      },
    };
    const subject = harness({ store, revocationStore, isHostedSession: () => true, mintGrant: grantFor(clock) }).controller;
    await subject.setAutoShare(true);
    const persisted = await backing.read();

    fail = true;
    await expect(subject.setAutoShare(false)).rejects.toMatchObject({ code: "diagnostics-storage", message: expect.stringContaining(RECORDED) });
    fail = false;
    expect(await backing.read()).toEqual(persisted);

    const restarted = harness({ store, revocationStore, isHostedSession: () => true }).controller;
    expect(await restarted.getState()).toMatchObject({ autoShareEnabled: false });
  });

  it("reports a recorded revocation when both writes and deletion fail and the revocation is durable", async () => {
    const backing = createMemoryDiagnosticsStore();
    let fail = false;
    const store: DiagnosticsBackingStore = {
      read: backing.read,
      write: async (record) => {
        if (fail) throw new Error("write failed");
        await backing.write(record);
      },
      deleteAll: async () => {
        if (fail) throw new Error("delete failed");
        await backing.deleteAll();
      },
    };
    const subject = harness({ store, isHostedSession: () => true, mintGrant: grantFor(clock) }).controller;
    await subject.setAutoShare(true);
    fail = true;
    await expect(subject.setAutoShare(false)).rejects.toMatchObject({ code: "diagnostics-storage", message: expect.stringContaining(RECORDED) });
  });

  it("warns that consent may remain when the revocation cannot be recorded during disable", async () => {
    const backing = createMemoryDiagnosticsStore();
    let fail = false;
    const store: DiagnosticsBackingStore = {
      read: backing.read,
      write: async (record) => {
        if (fail) throw new Error("write failed");
        await backing.write(record);
      },
      deleteAll: async () => {
        if (fail) throw new Error("delete failed");
        await backing.deleteAll();
      },
    };
    const subject = harness({ store, revocationStore: failingRevocationStore(), isHostedSession: () => true, mintGrant: grantFor(clock) }).controller;
    await subject.setAutoShare(true);
    fail = true;
    await expect(subject.setAutoShare(false)).rejects.toMatchObject({ code: "diagnostics-revocation-unpersisted", message: expect.stringContaining(UNRECORDED) });
  });

  it("warns that consent may remain when clear cannot record the revocation", async () => {
    const backing = createMemoryDiagnosticsStore();
    const store: DiagnosticsBackingStore = {
      read: backing.read,
      write: backing.write,
      deleteAll: async () => { throw new Error("delete failed"); },
    };
    const subject = harness({ store, revocationStore: failingRevocationStore(), isHostedSession: () => true, mintGrant: grantFor(clock) }).controller;
    await subject.setAutoShare(true);
    await expect(subject.clear()).rejects.toMatchObject({ code: "diagnostics-revocation-unpersisted", message: expect.stringContaining(UNRECORDED) });
  });

  it("warns that consent may remain when the store is unreadable and no grant is known", async () => {
    const backing = createMemoryDiagnosticsStore();
    await backing.write({ enabled: true, current: "", previous: "", grant: { grantToken: "grant-token-1", expiresAtMs: clock.now + 60_000, streamId: "stream", ingestUrl: INGEST } });
    const store: DiagnosticsBackingStore = {
      read: async () => { throw new Error("read failed"); },
      write: backing.write,
      deleteAll: async () => { throw new Error("delete failed"); },
    };
    const subject = harness({ store, isHostedSession: () => true }).controller;
    await expect(subject.setAutoShare(false)).rejects.toMatchObject({ code: "diagnostics-revocation-unpersisted", message: expect.stringContaining(UNRECORDED) });
  });

  it("keeps Auto-share off after a rollback whose primary read and delete both fail", async () => {
    const backing = createMemoryDiagnosticsStore();
    const revocationStore = createMemoryDiagnosticsRevocationStore();
    let release!: () => void;
    let fail = false;
    const store: DiagnosticsBackingStore = {
      read: async () => {
        if (fail) throw new Error("read failed");
        return backing.read();
      },
      write: async (record) => {
        if (record.grant) await new Promise<void>((resolve) => { release = resolve; });
        await backing.write(record);
      },
      deleteAll: async () => {
        if (fail) throw new Error("delete failed");
        await backing.deleteAll();
      },
    };
    const clock = { now: 1_700_000_000_000 };
    const controller = harness({ store, revocationStore, isHostedSession: () => true, mintGrant: grantFor(clock) }).controller;
    const on = controller.setAutoShare(true);
    await vi.waitFor(() => expect(release).toBeTypeOf("function"));
    const off = controller.setAutoShare(false);
    fail = true;
    release();
    await expect(on).rejects.toMatchObject({ code: "diagnostics-auto-share" });
    // The off transition cannot read storage and knows no stream of its own, so consent is reported as possibly remaining.
    await expect(off).rejects.toMatchObject({ code: "diagnostics-revocation-unpersisted" });
    fail = false;

    const restarted = harness({ store, revocationStore, isHostedSession: () => true }).controller;
    expect(await restarted.getState()).toMatchObject({ autoShareEnabled: false });
  });
});

it("rolls back a grant whose storage write finishes after an off transition", async () => {
  const backing = createMemoryDiagnosticsStore();
  let release!: () => void;
  const entered = vi.fn();
  const store: DiagnosticsBackingStore = {
    read: backing.read,
    deleteAll: backing.deleteAll,
    write: async (record) => {
      if (record.grant) {
        entered();
        await new Promise<void>((resolve) => { release = resolve; });
      }
      await backing.write(record);
    },
  };
  const clock = { now: 1_700_000_000_000 };
  const controller = harness({ store, isHostedSession: () => true, mintGrant: grantFor(clock) }).controller;
  const on = controller.setAutoShare(true);
  await vi.waitFor(() => expect(entered).toHaveBeenCalledOnce());
  const off = controller.setAutoShare(false);
  release();
  await expect(on).rejects.toMatchObject({ code: "diagnostics-auto-share" });
  await off;
  expect(await backing.read()).toMatchObject({ enabled: false, grant: null });
});

it.each(["report", "continuous"] as const)("bounds dense %s JSON before compression", async (type) => {
  const fields = Array.from({ length: 12 }, () => "75=1234567890123").join(" ");
  const lines = Array.from({ length: 5000 }, (_, index) => `event=37 session=1 timestamp_ms=123456789 trace=${index} ${fields}`);
  const result = await serializeGzippedOtlp({
    lines,
    appVersion: "1",
    environment: "production",
    kind: type === "report" ? { type, reportId: "PEPPY-TEST", category: "other" } : { type, streamId: "stream" },
    nowEpochNanos: 1n,
  });
  const json = await gunzip(result.payload);
  expect(new TextEncoder().encode(json).byteLength).toBeLessThanOrEqual(4 * 1024 * 1024);
  expect(result.eventCount).toBeLessThan(lines.length);
  if (type === "continuous") expect(result.consumedLines).toBe(result.eventCount);
});

describe("diagnostics ingest URL validation", () => {
  it.each(["%0a", "%7F", "%C2%9F", "%c2%80", "%FF", "%", "%2", "%GG", "\u007f", "\u009f"])(
    "rejects unsafe path %s",
    async (path) => {
      const controller = new BrowserDiagnosticsController({ configuredIngestUrl: `${INGEST}/${path}` });
      expect((await controller.getState()).canSendReport).toBe(false);
    },
  );
});

type Attribute = { key: string; value: { stringValue?: string; intValue?: string } };

type FetchCall = [string | URL | Request, RequestInit | undefined];

function harness(overrides: Partial<BrowserDiagnosticsControllerOptions> = {}) {
  const clock = { now: 1_700_000_000_000, mono: 0 };
  const store = createMemoryDiagnosticsStore();
  const fetchImpl = vi.fn(async (_input: string | URL | Request, _init?: RequestInit) => new Response(null, { status: 200 }));
  const controller = new BrowserDiagnosticsController({
    store,
    revocationStore: createMemoryDiagnosticsRevocationStore(),
    appVersion: "1.2.3",
    configuredIngestUrl: INGEST,
    fetchImpl: fetchImpl as unknown as typeof fetch,
    nowMs: () => clock.now,
    monotonicMs: () => clock.mono,
    periodicIntervalMs: 60_000,
    ...overrides,
  });
  return { controller, store, clock, fetchImpl };
}

function grantFor(clock: { now: number }, lifetimeSeconds = 3600): () => Promise<DiagnosticsGrantWireResponse> {
  return async () => ({
    grant_token: "grant-token-1",
    expires_at: Math.floor(clock.now / 1000) + lifetimeSeconds,
    daily_bytes: 1024,
    ingest_url: INGEST,
  });
}

async function gunzip(bytes: Uint8Array<ArrayBuffer>): Promise<string> {
  const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"));
  return new Response(stream).text();
}

function suspendCompression() {
  const OriginalCompressionStream = globalThis.CompressionStream;
  let resume!: () => void;
  let started!: () => void;
  const waiting = new Promise<void>(resolve => { started = resolve; });
  const gate = new Promise<void>(resolve => { resume = resolve; });
  vi.stubGlobal("CompressionStream", class {
    readonly readable: ReadableStream;
    readonly writable: WritableStream;
    constructor() {
      const input = new TransformStream({
        async transform(chunk, controller) {
          started();
          await gate;
          controller.enqueue(chunk);
        },
      });
      this.writable = input.writable;
      this.readable = input.readable.pipeThrough(new OriginalCompressionStream("gzip"));
    }
  });
  return { waiting, resume };
}

function attribute(record: { attributes: Attribute[] }, key: string): Attribute["value"] | undefined {
  return record.attributes.find((entry) => entry.key === key)?.value;
}

function callAt(fetchImpl: { mock: { calls: unknown[][] } }, index: number): FetchCall {
  return fetchImpl.mock.calls[index] as unknown as FetchCall;
}

describe("IndexedDB diagnostics store", () => {
  it("does not open or create the database while it is absent", async () => {
    const idb = globalThis.indexedDB;
    const dbName = `peppy-diagnostics-test-${Math.random().toString(36).slice(2)}`;
    const openSpy = vi.spyOn(idb, "open");
    const store = createIndexedDbDiagnosticsStore({ indexedDB: idb, dbName });

    expect(await store.read()).toBeNull();
    expect(openSpy).not.toHaveBeenCalled();
    expect((await idb.databases()).map((database) => database.name)).not.toContain(dbName);

    await store.write({ enabled: false, current: "", previous: "", grant: null });
    expect((await idb.databases()).map((database) => database.name)).toContain(dbName);
    expect(await store.read()).toEqual({ enabled: false, current: "", previous: "", grant: null });

    await store.deleteAll();
    expect((await idb.databases()).map((database) => database.name)).not.toContain(dbName);
    openSpy.mockRestore();
  });

  it("starts recording on hydrate without any user setting and writes only after coalescing", async () => {
    const store = createMemoryDiagnosticsStore();
    const write = vi.spyOn(store, "write");
    const { controller } = harness({ store });

    await controller.hydrate();
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await controller.getState()).not.toHaveProperty("enabled");
    controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 1]]);
    expect(write).not.toHaveBeenCalled();

    await controller.flushPersistence();
    expect(write).toHaveBeenCalledOnce();
    const persisted = await store.read();
    expect(persisted).toMatchObject({ enabled: false, grant: null });
    expect(persisted?.current).toContain("event=30 ");
  });
});

describe("BrowserDiagnosticsController recording", () => {
  it("records without any runtime setting once hydrated and exposes no verbose setter", async () => {
    const { controller } = harness();
    expect((controller as unknown as { setEnabled?: unknown }).setEnabled).toBeUndefined();
    await controller.hydrate();
    const before = (await controller.getState()).retainedBytes;
    controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 1]]);
    expect(await controller.getState()).toMatchObject({ droppedEvents: 0 });
    expect((await controller.getState()).retainedBytes).toBeGreaterThan(before);
  });

  it("drops events recorded before hydration completes", async () => {
    const { controller } = harness();
    controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 1]]);
    await controller.hydrate();
    expect(await controller.exportLog()).not.toContain("event=30 ");
  });

  it("drops invalid and oversize lines and counts them", async () => {
    const { controller } = harness();
    await controller.hydrate();
    const before = (await controller.getState()).retainedBytes;

    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.DRAFT_STAGE, 1.5]]);
    const wide = Array.from({ length: 100 }, (_, index) => [index + 1, 123456789] as const);
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, wide);

    const state = await controller.getState();
    expect(state.droppedEvents).toBe(2);
    expect(state.retainedBytes).toBe(before);
  });

  it("rotates current into previous and keeps retained logs within the limit", async () => {
    const { controller } = harness();
    await controller.hydrate();
    for (let index = 0; index < 60_000; index += 1) {
      controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, index]]);
    }

    const state = await controller.getState();
    expect(state.retainedBytes).toBeGreaterThan(2 * 1024 * 1024);
    expect(state.retainedBytes).toBeLessThanOrEqual(state.limitBytes);
    const exported = await controller.exportLog();
    expect(exported.startsWith("schema=1 platform=web version=1.2.3 ")).toBe(true);
    expect(exported).not.toContain(" trace=1 ");
    expect(exported).toContain(" trace=60000 ");
  });

  it("clear drops retained lines and keeps recording", async () => {
    const { controller, store } = harness();
    await controller.hydrate();
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.DRAFT_STAGE, 1]]);
    const state = await controller.clear();
    expect(state).toMatchObject({ autoShareEnabled: false, retainedBytes: 0, oldestEventAtMs: null, newestEventAtMs: null });

    controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 2]]);
    await controller.flushPersistence();
    const persisted = await store.read();
    expect(persisted).toMatchObject({ grant: null });
    expect(persisted?.current).toContain("event=30 ");
    expect(persisted?.current).not.toContain("event=37 ");
  });

  it("clear on stored records writes them back empty", async () => {
    const { controller, store } = harness();
    await controller.hydrate();
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.DRAFT_STAGE, 1]]);
    await controller.flushPersistence();

    await controller.clear();
    expect(await store.read()).toMatchObject({ current: "", previous: "", grant: null });
  });

  it("reports the retained event time range from cached timestamps", async () => {
    const { controller, clock } = harness();
    await controller.hydrate();
    const start = clock.now;
    clock.now += 100;
    controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 1]]);

    expect(await controller.getState()).toMatchObject({ oldestEventAtMs: start, newestEventAtMs: start + 100 });
  });

  it("restores the retained time range from persisted lines after a restart", async () => {
    const store = createMemoryDiagnosticsStore();
    const first = harness({ store });
    await first.controller.hydrate();
    const start = first.clock.now;
    first.clock.now += 250;
    first.controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 1]]);
    await first.controller.flushPersistence();

    // The restart begins a new session, whose session_start line is the newest retained line.
    const restarted = harness({ store, nowMs: () => start + 10_000 }).controller;
    expect(await restarted.getState()).toMatchObject({ oldestEventAtMs: start, newestEventAtMs: start + 10_000 });
  });
});

describe("report upload", () => {
  it("keeps the fence until all overlapping cleanups finish, even if one fails", async () => {
    const backing = createMemoryDiagnosticsStore();
    const releases: Array<() => void> = [];
    let pause = false;
    const store = { ...backing, read: async () => {
      if (pause) await new Promise<void>(resolve => releases.push(resolve));
      return backing.read();
    }, deleteAll: async () => { throw new Error("delete failed"); } };
    const { controller } = harness({ store });
    await controller.hydrate();
    pause = true;
    const removal = controller.wipeOnDeviceRemoval();
    const clear = controller.clear();
    await vi.waitFor(() => expect(releases).toHaveLength(2));
    pause = false;
    releases[0]();
    await expect(removal).rejects.toMatchObject({ code: "diagnostics-storage" });
    await expect(controller.exportLog()).rejects.toMatchObject({ code: "diagnostics-storage" });
    await expect(controller.sendReport("other")).rejects.toMatchObject({ code: "diagnostics-upload" });
    releases[1]();
    await clear;
    await expect(controller.exportLog()).resolves.toContain("schema=1");
  });

  it.each(["clear", "removal"] as const)("blocks reports and exports during %s", async action => {
    const backing = createMemoryDiagnosticsStore();
    let release!: () => void;
    let entered!: () => void;
    const waiting = new Promise<void>(resolve => { entered = resolve; });
    const gate = new Promise<void>(resolve => { release = resolve; });
    let pause = false;
    const store = { ...backing, read: async () => {
      if (pause) { entered(); await gate; }
      return backing.read();
    } };
    const { controller, fetchImpl } = harness({ store });
    await controller.hydrate();
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 42]]);
    pause = true;
    const cleanup = action === "clear" ? controller.clear() : controller.wipeOnDeviceRemoval();
    await waiting;
    try {
      await expect(controller.sendReport("other")).rejects.toMatchObject({ code: "diagnostics-upload" });
      await expect(controller.exportLog()).rejects.toMatchObject({ code: "diagnostics-storage" });
      expect(fetchImpl).not.toHaveBeenCalled();
    } finally {
      pause = false;
      release();
      await cleanup;
    }
  });

  it.each(["clear", "removal"] as const)("cancels report preparation on %s", async action => {
    const { controller, fetchImpl } = harness();
    await controller.hydrate();
    const compression = suspendCompression();
    try {
      const report = controller.sendReport("other");
      await compression.waiting;
      if (action === "clear") await controller.clear();
      else await controller.wipeOnDeviceRemoval();
      compression.resume();
      await expect(report).rejects.toMatchObject({ code: "diagnostics-upload" });
      expect(fetchImpl).not.toHaveBeenCalled();
    } finally {
      compression.resume();
      vi.unstubAllGlobals();
    }
  });

  it("serializes a gzipped OTLP report with a wall-clock anchor and posts it without credentials", async () => {
    const { controller, clock, fetchImpl } = harness();
    const start = clock.now;
    await controller.hydrate();
    clock.now += 250;
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.DRAFT_STAGE, 2]], 9);

    const result = await controller.sendReport("typing");

    expect(result.reportId).toMatch(/^PEPPY-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}$/);
    expect(result.receivedEvents).toBe(2);
    const [url, init] = callAt(fetchImpl, 0);
    expect(url).toBe(`${INGEST}/report/v1/logs`);
    expect(init).toMatchObject({ method: "POST", credentials: "omit", cache: "no-store", redirect: "error" });
    const headers = init?.headers as Record<string, string>;
    expect(headers["Content-Encoding"]).toBe("gzip");
    expect(headers["Content-Type"]).toBe("application/json");
    expect(headers.Authorization).toBeUndefined();

    const body = JSON.parse(await gunzip(init?.body as Uint8Array<ArrayBuffer>)) as {
      resourceLogs: Array<{
        resource: { attributes: Attribute[] };
        scopeLogs: Array<{ scope: { name: string; version: string }; logRecords: Array<{ timeUnixNano: string; body: unknown; attributes: Attribute[] }> }>;
      }>;
    };
    const resourceLog = body.resourceLogs[0];
    expect(resourceLog.resource.attributes.map((entry) => entry.key)).toEqual([
      "service.namespace",
      "service.name",
      "deployment.environment",
      "client.platform",
      "diagnostics.ingest_kind",
    ]);
    expect(attribute({ attributes: resourceLog.resource.attributes }, "client.platform")).toEqual({ stringValue: "web" });
    expect(resourceLog.scopeLogs[0].scope).toEqual({ name: "peppy.diagnostics", version: "1" });

    const [sessionStart, draft] = resourceLog.scopeLogs[0].logRecords;
    expect(sessionStart.body).toEqual({ stringValue: "" });
    expect(attribute(sessionStart, "peppy.event_name")).toEqual({ stringValue: "session_start" });
    expect(attribute(sessionStart, "peppy.estimated_wall_clock_ms")).toEqual({ intValue: String(start) });
    expect(attribute(draft, "peppy.event_name")).toEqual({ stringValue: "draft" });
    expect(attribute(draft, "peppy.field.draft_stage")).toEqual({ intValue: "2" });
    expect(attribute(draft, "peppy.trace_seq")).toEqual({ intValue: "9" });
    expect(attribute(draft, "peppy.estimated_wall_clock_ms")).toEqual({ intValue: String(clock.now) });
    expect(attribute(draft, "peppy.report_id")).toEqual({ stringValue: result.reportId });
    expect(attribute(draft, "peppy.category")).toEqual({ stringValue: "typing" });
    expect(attribute(draft, "peppy.app_version")).toEqual({ stringValue: "1.2.3" });
  });

  it("rejects a report when nothing is retained or no ingest URL is configured", async () => {
    const { controller } = harness();
    await controller.clear();
    await expect(controller.sendReport("other")).rejects.toMatchObject({ code: "diagnostics-upload" });

    const unconfigured = harness({ configuredIngestUrl: undefined }).controller;
    expect((await unconfigured.getState()).canSendReport).toBe(false);
    await expect(unconfigured.sendReport("other")).rejects.toMatchObject({ code: "diagnostics-upload" });
  });

  it("throws a diagnostics-upload error on a non-2xx response", async () => {
    const { controller, fetchImpl } = harness();
    await controller.hydrate();
    fetchImpl.mockResolvedValueOnce(new Response(null, { status: 500 }));
    await expect(controller.sendReport("sending")).rejects.toMatchObject({ code: "diagnostics-upload" });
  });

  it("generates PEPPY report ids", () => {
    expect(generateReportId()).toMatch(/^PEPPY-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}$/);
  });

  it("only accepts HTTPS ingest URLs with valid hosts", async () => {
    for (const url of ["http://ingest.example.test", "https://user@ingest.example.test", "https://[::1]", "https://ingest.example.test/?x=1", "https://bad_label.example.test"]) {
      const state = await harness({ configuredIngestUrl: url }).controller.getState();
      expect(state.canSendReport, url).toBe(false);
    }
    expect((await harness({ configuredIngestUrl: "https://192.168.1.10:8443" }).controller.getState()).ingestHost).toBe("192.168.1.10:8443");
  });
});

describe("Auto-share", () => {
  it("ends the stream without posting when the grant expires during compression", async () => {
    const { controller, clock, store, fetchImpl } = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }, 60) });
    await controller.setAutoShare(true);
    const compression = suspendCompression();
    try {
      const flush = controller.flushSpoolOnce();
      await compression.waiting;
      clock.now += 60_000;
      compression.resume();
      await flush;
      expect(fetchImpl).not.toHaveBeenCalled();
      expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
      expect((await store.read())?.grant).toBeNull();
      expect((await controller.getState()).retainedBytes).toBeGreaterThan(0);
    } finally {
      compression.resume();
      vi.unstubAllGlobals();
    }
  });

  it("discards a valid stored grant outside Hosted while retaining local records", async () => {
    const store = createMemoryDiagnosticsStore();
    await store.write({ enabled: true, current: "event=37 session=1 timestamp_ms=1700000000000 trace=1 19=42\n", previous: "", grant: {
      grantToken: "token", expiresAtMs: 1_700_003_600_000, streamId: "stream", ingestUrl: INGEST,
    } });
    const { controller, fetchImpl } = harness({ store, isHostedSession: () => false });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await controller.exportLog()).toContain("19=42");
    expect((await store.read())?.grant).toBeNull();
    await controller.flushSpoolOnce();
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it("stops sharing on Hosted session loss, retains records, and never sends the queued spool", async () => {
    let hosted = true;
    const { controller, store, fetchImpl } = harness({ isHostedSession: () => hosted, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await controller.setAutoShare(true);
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 42]]);
    hosted = false;
    await controller.flushSpoolOnce();
    expect(fetchImpl).not.toHaveBeenCalled();
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await controller.exportLog()).toContain("19=42");
    expect((await store.read())?.grant).toBeNull();
    hosted = true;
    await controller.flushSpoolOnce();
    expect(fetchImpl).not.toHaveBeenCalled();
  });
  it("keeps recording while Auto-share runs and keeps recording after it is turned off", async () => {
    const { controller, clock } = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    const state = await controller.setAutoShare(true);
    expect(state).toMatchObject({ autoShareEnabled: true, canAutoShare: true });
    expect(state.autoShareExpiresAtMs).toBe(Math.floor(clock.now / 1000) * 1000 + 3600 * 1000);
    expect(state).not.toHaveProperty("enabled");

    await controller.setAutoShare(false);
    const before = (await controller.getState()).retainedBytes;
    controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 1]]);
    expect((await controller.getState()).retainedBytes).toBeGreaterThan(before);
  });

  it("refuses to start outside hosted sessions", async () => {
    const mintGrant = vi.fn(grantFor({ now: 1_700_000_000_000 }));
    const { controller } = harness({ isHostedSession: () => false, mintGrant });
    await expect(controller.setAutoShare(true)).rejects.toMatchObject({ code: "diagnostics-auto-share" });
    expect(mintGrant).not.toHaveBeenCalled();
  });

  it("turning Auto-share off wipes the grant and spool and keeps logs recording", async () => {
    const { controller, store, fetchImpl } = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await controller.setAutoShare(true);
    controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 1]]);

    const state = await controller.setAutoShare(false);
    expect(state).toMatchObject({ autoShareEnabled: false });
    expect(state.retainedBytes).toBeGreaterThan(0);
    expect(await store.read()).toMatchObject({ grant: null });

    await controller.flushSpoolOnce();
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it("uploads spool batches with the bearer grant and no credentials", async () => {
    const { controller, fetchImpl } = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await controller.setAutoShare(true);
    await controller.flushSpoolOnce();

    expect(fetchImpl).toHaveBeenCalledTimes(1);
    const [url, init] = callAt(fetchImpl, 0);
    expect(url).toBe(`${INGEST}/v1/logs`);
    expect(init).toMatchObject({ method: "POST", credentials: "omit", cache: "no-store", redirect: "error" });
    expect((init?.headers as Record<string, string>).Authorization).toBe("Bearer grant-token-1");
    const body = JSON.parse(await gunzip(init?.body as Uint8Array<ArrayBuffer>)) as {
      resourceLogs: Array<{ scopeLogs: Array<{ logRecords: Array<{ attributes: Attribute[] }> }> }>;
    };
    const [record] = body.resourceLogs[0].scopeLogs[0].logRecords;
    expect(attribute(record, "peppy.stream_id")?.stringValue).toMatch(/^[0-9a-f-]{36}$/);
    expect(attribute(record, "peppy.report_id")).toBeUndefined();
  });

  it("a 401 discards the grant and spool and keeps recording", async () => {
    const { controller, store, fetchImpl } = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await controller.setAutoShare(true);
    fetchImpl.mockResolvedValueOnce(new Response(null, { status: 401 }));
    await controller.flushSpoolOnce();

    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await store.read()).toMatchObject({ grant: null });
    await controller.flushSpoolOnce();
    expect(fetchImpl).toHaveBeenCalledTimes(1);
  });

  it("an expired grant ends Auto-share and keeps recording when flushing", async () => {
    const { controller, clock, store, fetchImpl } = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }, 60) });
    await controller.setAutoShare(true);
    clock.now += 61_000;
    await controller.flushSpoolOnce();

    expect(fetchImpl).not.toHaveBeenCalled();
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await store.read()).toMatchObject({ grant: null });
  });

  it("hydrating an expired persisted grant ends Auto-share and cleans the store", async () => {
    const store = createMemoryDiagnosticsStore();
    const { clock } = harness();
    await store.write({
      enabled: true,
      current: "",
      previous: "",
      grant: { grantToken: "grant-token-1", expiresAtMs: clock.now - 1, streamId: "stream", ingestUrl: INGEST },
    });
    const { controller } = harness({ store });

    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await store.read()).toMatchObject({ grant: null });
  });

  it("a legacy disabled marker with a grant starts local recording and discards the grant", async () => {
    const store = createMemoryDiagnosticsStore();
    const { clock } = harness();
    await store.write({
      enabled: false,
      current: "event=30 session=1 timestamp_ms=1 trace=1",
      previous: "",
      grant: { grantToken: "grant-token-1", expiresAtMs: clock.now + 60_000, streamId: "stream", ingestUrl: INGEST },
    });
    const { controller } = harness({ store });

    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await controller.getState()).toHaveProperty("retainedBytes");
    expect(await store.read()).toMatchObject({ enabled: false, grant: null });
  });

  it("a missing legacy marker with a grant is ambiguous and fails closed", async () => {
    const store = createMemoryDiagnosticsStore();
    const { clock } = harness();
    await store.write({
      current: "",
      previous: "",
      grant: { grantToken: "grant-token-1", expiresAtMs: clock.now + 60_000, streamId: "stream", ingestUrl: INGEST },
    } as unknown as DiagnosticsPersistedRecord);
    const { controller } = harness({ store });

    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await store.read()).toMatchObject({ grant: null });
  });

  it("a legacy enabled marker with a valid unrevoked grant resumes Auto-share", async () => {
    const store = createMemoryDiagnosticsStore();
    const { clock } = harness();
    await store.write({
      enabled: true,
      current: "",
      previous: "",
      grant: { grantToken: "grant-token-1", expiresAtMs: clock.now + 60_000, streamId: "stream", ingestUrl: INGEST },
    });
    const { controller } = harness({ store, isHostedSession: () => true });

    expect(await controller.getState()).toMatchObject({ autoShareEnabled: true });
  });

  it("a revoked stored grant is not resurrected on restart", async () => {
    const store = createMemoryDiagnosticsStore();
    const revocationStore = createMemoryDiagnosticsRevocationStore();
    const { clock } = harness();
    await revocationStore.markRevoked("stream");
    await store.write({
      enabled: true,
      current: "",
      previous: "",
      grant: { grantToken: "grant-token-1", expiresAtMs: clock.now + 60_000, streamId: "stream", ingestUrl: INGEST },
    });
    const { controller } = harness({ store, revocationStore, isHostedSession: () => true });

    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await store.read()).toMatchObject({ grant: null });
  });

  it("clear and lifecycle end end Auto-share, with clear dropping the grant and lines", async () => {
    const first = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await first.controller.setAutoShare(true);
    expect(await first.controller.clear()).toMatchObject({ autoShareEnabled: false, retainedBytes: 0 });
    expect(await first.store.read()).toBeNull();

    const second = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await second.controller.setAutoShare(true);
    await second.controller.wipeOnLifecycleEnd();
    expect(await second.controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await second.store.read()).toMatchObject({ grant: null });
  });

  it("drops a batch on other 4xx without retrying", async () => {
    const { controller, fetchImpl } = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await controller.setAutoShare(true);
    fetchImpl.mockResolvedValueOnce(new Response(null, { status: 400 }));
    await controller.flushSpoolOnce();
    await controller.flushSpoolOnce();

    expect(fetchImpl).toHaveBeenCalledTimes(1);
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: true });
  });

  it("keeps a batch on 5xx and backs off exponentially", async () => {
    const { controller, clock, fetchImpl } = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await controller.setAutoShare(true);
    fetchImpl.mockResolvedValue(new Response(null, { status: 503 }));

    await controller.flushSpoolOnce();
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    await controller.flushSpoolOnce();
    expect(fetchImpl).toHaveBeenCalledTimes(1);

    clock.mono = 60_000;
    await controller.flushSpoolOnce();
    expect(fetchImpl).toHaveBeenCalledTimes(2);

    clock.mono = 179_999;
    await controller.flushSpoolOnce();
    expect(fetchImpl).toHaveBeenCalledTimes(2);

    clock.mono = 180_000;
    await controller.flushSpoolOnce();
    expect(fetchImpl).toHaveBeenCalledTimes(3);
  });
});

describe("device removal wipe", () => {
  it("deletes records and resumes recording when the wipe marker cannot be written", async () => {
    const store = createMemoryDiagnosticsStore();
    const revocationStore = { ...createMemoryDiagnosticsRevocationStore(), markRevoked: async () => { throw new Error("marker unavailable"); }, clear: async () => { throw new Error("marker unavailable"); } };
    const { controller } = harness({ store, revocationStore });
    await controller.hydrate();
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 123]]);
    await controller.flushPersistence();
    await expect(controller.wipeOnDeviceRemoval()).resolves.toBeUndefined();
    expect(await store.read()).toBeNull();
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 456]]);
    await controller.flushPersistence();
    expect((await store.read())?.current).toContain("19=456");
    expect((await store.read())?.current).not.toContain("19=123");
  });

  it("fails closed when both the wipe marker and primary deletion fail", async () => {
    const backing = createMemoryDiagnosticsStore();
    const store = { ...backing, deleteAll: vi.fn(async () => { throw new Error("delete failed"); }) };
    const revocationStore = { ...createMemoryDiagnosticsRevocationStore(), markRevoked: async () => { throw new Error("marker unavailable"); } };
    const { controller } = harness({ store, revocationStore });
    await controller.hydrate();
    await expect(controller.wipeOnDeviceRemoval()).rejects.toMatchObject({ code: "diagnostics-storage" });
    expect(store.deleteAll).toHaveBeenCalledOnce();
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT);
    expect((await controller.getState()).retainedBytes).toBe(0);
  });

  it("never restores or uploads a stored grant when the wipe marker cannot be read", async () => {
    const store = createMemoryDiagnosticsStore();
    await store.write({ enabled: true, current: "event=37 session=1 timestamp_ms=1700000000000 trace=1\n", previous: "", grant: {
      grantToken: "grant-token-1", expiresAtMs: 1_700_003_600_000, streamId: "stream", ingestUrl: INGEST,
    } });
    const revocationStore = { ...createMemoryDiagnosticsRevocationStore(), isRevoked: async () => { throw new Error("marker unavailable"); } };
    const { controller, fetchImpl } = harness({ store, revocationStore, isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false, storageError: true });
    await controller.flushSpoolOnce();
    await expect(controller.sendReport("other")).rejects.toMatchObject({ code: "diagnostics-upload" });
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it("does not restore grantless records after failed deletion and recovers on restart", async () => {
    const backing = createMemoryDiagnosticsStore();
    const revocationStore = createMemoryDiagnosticsRevocationStore();
    let fail = true;
    const store = { ...backing, deleteAll: async () => {
      if (fail) throw new Error("blocked");
      await backing.deleteAll();
    } };
    const first = harness({ store, revocationStore }).controller;
    await first.hydrate();
    first.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 123]]);
    await first.flushPersistence();
    await expect(first.wipeOnDeviceRemoval()).rejects.toThrow();
    fail = false;
    const restarted = harness({ store, revocationStore }).controller;
    expect(await restarted.exportLog()).not.toContain("19=123");
    restarted.record(WEB_DIAGNOSTIC_EVENTS.DRAFT, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 456]]);
    await restarted.flushPersistence();
    expect((await backing.read())?.current).toContain("19=456");
  });

  it("reports true timestamp extrema after a wall clock rollback", async () => {
    const { controller, clock } = harness();
    await controller.hydrate();
    const start = clock.now;
    clock.now += 100;
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT);
    clock.now -= 200;
    controller.record(WEB_DIAGNOSTIC_EVENTS.DRAFT);
    expect(await controller.getState()).toMatchObject({ oldestEventAtMs: start - 100, newestEventAtMs: start + 100 });
  });

  it("fails closed when the independent wipe marker cannot be read", async () => {
    const store = createMemoryDiagnosticsStore();
    await store.write({ enabled: false, current: "event=37 session=1 timestamp_ms=100 trace=1 19=123\n", previous: "", grant: null });
    const revocationStore = { ...createMemoryDiagnosticsRevocationStore(), isRevoked: async () => { throw new Error("unavailable"); } };
    const { controller } = harness({ store, revocationStore });
    expect(await controller.exportLog()).not.toContain("19=123");
    expect((await controller.getState()).storageError).toBe(true);
  });

  it("combines extrema across restored segments despite rollback", async () => {
    const store = createMemoryDiagnosticsStore();
    await store.write({ enabled: false, previous: "event=37 session=1 timestamp_ms=1700000000300 trace=1\n", current: "event=37 session=1 timestamp_ms=1699999999900 trace=2\n", grant: null });
    const { controller } = harness({ store });
    expect(await controller.getState()).toMatchObject({ oldestEventAtMs: 1699999999900, newestEventAtMs: 1700000000300 });
  });

  it("omits coverage when a retained timestamp is outside the Date range", async () => {
    const store = createMemoryDiagnosticsStore();
    await store.write({ enabled: false, current: "event=37 session=1 timestamp_ms=9000000000000000 trace=1\n", previous: "", grant: null });
    const { controller } = harness({ store });
    expect(await controller.getState()).toMatchObject({ oldestEventAtMs: null, newestEventAtMs: null });
  });
  it("deletes retained records and consent, fences old writes, and resumes recording in a new session", async () => {
    const store = createMemoryDiagnosticsStore();
    const { controller } = harness({ store, isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await controller.setAutoShare(true);
    controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 7]]);
    await controller.flushPersistence();

    await controller.wipeOnDeviceRemoval();

    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    const exported = await controller.exportLog();
    expect(exported).not.toContain("event=30 ");
    expect(await store.read()).toBeNull();

    controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 8]]);
    await controller.flushPersistence();
    const persisted = await store.read();
    expect(persisted).toMatchObject({ grant: null });
    expect(persisted?.current).toContain("event=38 ");
    expect(persisted?.current).not.toContain("trace=0 ");
  });
});

describe("bounded upload bodies", () => {
  const MIB = 1024 * 1024;

  async function reportRecords(fetchImpl: { mock: { calls: unknown[][] } }, index: number): Promise<{ records: Array<{ attributes: Attribute[] }>; decompressedBytes: number }> {
    const [, init] = callAt(fetchImpl, index);
    const text = await gunzip(init?.body as Uint8Array<ArrayBuffer>);
    const body = JSON.parse(text) as { resourceLogs: Array<{ scopeLogs: Array<{ logRecords: Array<{ attributes: Attribute[] }> }> }> };
    return { records: body.resourceLogs[0].scopeLogs[0].logRecords, decompressedBytes: new TextEncoder().encode(text).byteLength };
  }

  it("caps a report to 3000 records, keeps the older session anchor, and stays under 4 MiB decompressed", async () => {
    const { controller, fetchImpl } = harness();
    await controller.hydrate();
    for (let index = 0; index < 4_000; index += 1) {
      controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, index]]);
    }

    await controller.sendReport("sending");

    const { records, decompressedBytes } = await reportRecords(fetchImpl, 0);
    expect(records.length).toBeLessThanOrEqual(3_000);
    expect(decompressedBytes).toBeLessThan(4 * MIB);
    expect(attribute(records[0], "peppy.event_name")).toEqual({ stringValue: "session_start" });
    expect(records.some((record) => attribute(record, "peppy.estimated_wall_clock_ms") !== undefined)).toBe(true);
    expect(attribute(records[records.length - 1], "peppy.field.count")).toEqual({ intValue: "3999" });
  });

  it("drains a full 512 KiB spool in batches of at most 256 KiB and 2000 lines", async () => {
    const { controller, fetchImpl } = harness({ isHostedSession: () => true, mintGrant: grantFor({ now: 1_700_000_000_000 }) });
    await controller.setAutoShare(true);
    const fields = Array.from({ length: 60 }, (_, index) => [100 + index, 1] as const);
    for (let index = 0; index < 1_400; index += 1) controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, fields);

    await controller.flushSpoolOnce();
    await controller.flushSpoolOnce();

    expect(fetchImpl).toHaveBeenCalledTimes(2);
    for (let index = 0; index < 2; index += 1) {
      const { records, decompressedBytes } = await reportRecords(fetchImpl, index);
      // The 256 KiB byte cap binds before the 2000-line cap for ~415-byte lines.
      expect(records.length).toBeLessThan(2_000);
      expect(decompressedBytes).toBeLessThan(4 * MIB);
    }
  });

  it.each(["https://-ingest.example.test", "https://ingest-.example.test", "https://ingest.-example.test"])("rejects a DNS label with a leading or trailing hyphen: %s", async (url) => {
    const { controller } = harness({ configuredIngestUrl: url });
    expect((await controller.getState()).canSendReport).toBe(false);
  });

  it("accepts a DNS label with an inner hyphen", async () => {
    const { controller } = harness({ configuredIngestUrl: "https://in-gest.example.test" });
    expect((await controller.getState()).canSendReport).toBe(true);
  });
});

describe("persisted record", () => {
  it("writes only the persisted record shape with the consent marker false without a grant", async () => {
    const store: DiagnosticsBackingStore = createMemoryDiagnosticsStore();
    const { controller } = harness({ store });
    await controller.hydrate();
    await controller.flushPersistence();
    const record = (await store.read()) as DiagnosticsPersistedRecord;
    expect(record.enabled).toBe(false);
    expect(record.current).toContain("event=38 ");
    expect(record.grant).toBeNull();
  });
});

describe("IndexedDB revocation store", () => {
  it("creates its database only when a grant is marked revoked", async () => {
    const idb = globalThis.indexedDB;
    const dbName = `peppy-diagnostics-revoked-test-${Math.random().toString(36).slice(2)}`;
    const openSpy = vi.spyOn(idb, "open");
    const store = createIndexedDbRevocationStore({ indexedDB: idb, dbName });
    const names = async () => (await idb.databases()).map((database) => database.name);

    expect(await store.isRevoked("stream-a")).toBe(false);
    expect(openSpy).not.toHaveBeenCalled();
    expect(await names()).not.toContain(dbName);

    await store.markRevoked("stream-a");
    expect(await store.isRevoked("stream-a")).toBe(true);
    expect(await store.isRevoked("stream-b")).toBe(false);
    expect(await names()).toContain(dbName);

    await store.clear("stream-a");
    expect(await store.isRevoked("stream-a")).toBe(false);
    openSpy.mockRestore();
  });
});

describe("recording without Auto-share", () => {
  it("survives a restart and a lifecycle end, and keeps its lines until cleared", async () => {
    const store = createMemoryDiagnosticsStore();
    const first = harness({ store }).controller;
    await first.hydrate();
    first.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, 1]]);
    // Waits for the coalesced write of the recorded line before the restart reads the store.
    await first.flushPersistence();
    await first.wipeOnLifecycleEnd();

    const restarted = harness({ store }).controller;
    expect(await restarted.getState()).toMatchObject({ autoShareEnabled: false });
    expect((await restarted.getState()).retainedBytes).toBeGreaterThan(0);

    await restarted.wipeOnLifecycleEnd();
    expect(await restarted.getState()).toMatchObject({ autoShareEnabled: false });
    expect(await store.read()).toMatchObject({ grant: null });
    expect((await store.read())?.current).toContain("event=30 ");
  });

  it("performs no store writes or deletions when Auto-share is ended with no state", async () => {
    const store = createMemoryDiagnosticsStore();
    const write = vi.spyOn(store, "write");
    const deleteAll = vi.spyOn(store, "deleteAll");
    const { controller } = harness({ store });

    await controller.setAutoShare(false);
    await controller.wipeOnLifecycleEnd();

    expect(write).not.toHaveBeenCalled();
    expect(deleteAll).not.toHaveBeenCalled();
    expect(await store.read()).toBeNull();
  });

  it("deletes stored state when the store cannot be read during a wipe", async () => {
    const backing = createMemoryDiagnosticsStore();
    const deleteAll = vi.fn(() => backing.deleteAll());
    const store = {
      read: async (): Promise<DiagnosticsPersistedRecord | null> => { throw new Error("unreadable"); },
      write: backing.write,
      deleteAll,
    };
    const { controller } = harness({ store });

    await controller.wipeOnLifecycleEnd();
    expect(deleteAll).toHaveBeenCalledOnce();
  });

  it("coalesces many recorded lines into one write and persists them after the bounded delay", async () => {
    const store = createMemoryDiagnosticsStore();
    const write = vi.spyOn(store, "write");
    const { controller } = harness({ store });
    await controller.hydrate();
    for (let index = 0; index < 1_000; index += 1) {
      controller.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [[WEB_DIAGNOSTIC_FIELDS.COUNT, index]]);
    }
    expect(write).not.toHaveBeenCalled();

    await vi.waitFor(() => expect(write).toHaveBeenCalled(), { timeout: 3_000 });
    expect(write.mock.calls.length).toBe(1);
    expect((await store.read())?.current).toContain(" trace=1000 ");
  });
});

describe("Auto-share ingest origin", () => {
  function mintAt(ingestUrl: string): () => Promise<DiagnosticsGrantWireResponse> {
    return async () => ({ grant_token: "grant-token-1", expires_at: 1_700_003_600, daily_bytes: 1024, ingest_url: ingestUrl });
  }

  it("accepts a same-origin grant with a path prefix and uploads to that prefix", async () => {
    const { controller, fetchImpl } = harness({ isHostedSession: () => true, mintGrant: mintAt(`${INGEST}/ingest`) });
    expect((await controller.setAutoShare(true)).autoShareEnabled).toBe(true);
    await controller.flushSpoolOnce();
    expect(callAt(fetchImpl, 0)[0]).toBe(`${INGEST}/ingest/v1/logs`);
  });

  it.each([
    "https://other.example.test/ingest",
    "https://ingest.example.test:8443/ingest",
    "http://ingest.example.test/ingest",
  ])("rejects a grant for a different host or port: %s", async (ingestUrl) => {
    const { controller } = harness({ isHostedSession: () => true, mintGrant: mintAt(ingestUrl) });
    await expect(controller.setAutoShare(true)).rejects.toMatchObject({ code: "diagnostics-auto-share" });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
  });

  it("refuses a persisted grant whose port differs from the configured ingest", async () => {
    const store = createMemoryDiagnosticsStore();
    const { clock } = harness();
    await store.write({
      enabled: true,
      current: "",
      previous: "",
      grant: { grantToken: "grant-token-1", expiresAtMs: clock.now + 60_000, streamId: "stream", ingestUrl: "https://ingest.example.test:8443" },
    });
    const { controller } = harness({ store });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
  });
});
