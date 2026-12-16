import "fake-indexeddb/auto";
import { afterEach, describe, expect, it, vi } from "vitest";
import { BrowserWorkerHost, browserHostDependencies, type HostSession } from "./host.js";
import { BrowserDiagnosticsController, createIndexedDbDiagnosticsStore } from "./diagnostics.js";
import { BrowserScheduler } from "./scheduler.js";
import type { CoreResult } from "./core.js";
import { FakeLocks } from "./test-support/locks.js";
import { port } from "./test-support/port.js";

const INGEST = "https://ingest.example.test";

// Kept in its own file so no earlier test leaves a diagnostics database connection open.
const productionFixture = vi.hoisted(() => ({ session: undefined as unknown }));
vi.mock("./core.js", async importOriginal => {
  const actual = await importOriginal<typeof import("./core.js")>();
  return { ...actual, BrowserCore: class { public async invoke() { return {}; } } };
});
vi.mock("./session.js", async importOriginal => {
  const actual = await importOriginal<typeof import("./session.js")>();
  return { ...actual, BrowserSession: { boot: async () => productionFixture.session } };
});
vi.mock("/core/peppy-browser-core.js", () => ({ default: async () => ({ FS: {} }) }));

// Boot always builds the enrollment and transport wiring, so the session answers those calls for locked and ready phases alike.
class ReadySession implements HostSession {
  public phase: "unenrolled" | "locked" | "ready" | "closed" = "ready";
  public generation = 0;
  public async query(command: string): Promise<CoreResult> {
    if (command === "_worker_identity_metadata") return { vaultId: "00000000-0000-4000-8000-000000000001", deviceId: "00000000-0000-0000-0000-000000000001" };
    if (command === "_worker_attachment_retention_capability_request") return { method: "PUT", relativePath: "/v1/devices/self/retention-capability", jsonBody: "{}", protocolHeader: null, expectedSuccessStatus: 204 };
    if (command === "_worker_typing_context_key") return { key: null };
    return {};
  }
  public async mutate() { this.generation += 1; return {}; }
  public async unlock() { this.phase = "ready"; }
  public async enroll() { this.phase = "ready"; }
  public shutdown() { this.phase = "closed"; }
  public enrollmentCore() { return { invoke: async () => ({}) }; }
  public tokenForTransport() { return "a".repeat(96); }
  public async clearRememberedUnlock() { return undefined; }
}

class IdleSocket {
  static OPEN = 1;
  readyState = 0;
  onopen: ((event: Event) => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  constructor(_url: string, public protocol: string) {}
  close() {}
  send() {}
}

async function bootHost(phase: "locked" | "ready") {
  const session = new ReadySession();
  session.phase = phase;
  productionFixture.session = session;
  vi.stubGlobal("self", { location: { origin: "https://app.example.test" } });
  vi.stubGlobal("WebSocket", IdleSocket);
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => String(input).endsWith("/web/config.json")
    ? new Response(JSON.stringify({ diagnosticsIngestUrl: INGEST }), { status: 200, headers: { "Content-Type": "application/json" } })
    : new Response(null, { status: 404 })));
  vi.spyOn(BrowserScheduler.prototype, "poll").mockResolvedValue({ connection: "offline" });
  const host = new BrowserWorkerHost(browserHostDependencies(new FakeLocks("peppy-browser-v1"), () => {}));
  const attached = port();
  await host.attach(attached);
  return { session, attached, host };
}

// Recording is always on, so a booted host may persist structured lines, but never a grant or consent.
async function expectOnlySessionAnchorsPersisted(): Promise<void> {
  const record = await createIndexedDbDiagnosticsStore().read();
  if (record === null) return;
  expect(record.enabled).toBe(false);
  expect(record.grant).toBeNull();
  // Every persisted line is a structured diagnostics record; no free-form content is stored.
  const lines = [record.previous, record.current].join("").split("\n").filter(line => line.length > 0);
  expect(lines.every(line => /^event=[0-9]+ session=[0-9]+ timestamp_ms=[0-9]+ trace=[0-9]+( [0-9]+=-?[0-9]+)*$/.test(line))).toBe(true);
}

// A clean attach posts ready and no error reply; any startup fallback would post id -1 and stop the port.
function expectCleanAttach(attached: ReturnType<typeof port>, session: ReadySession, phase: "locked" | "ready"): void {
  expect(session.phase).toBe(phase);
  expect(attached.messages).toContainEqual({ event: "ready", version: 1 });
  expect(attached.messages).not.toContainEqual(expect.objectContaining({ id: -1 }));
  expect(attached.messages).not.toContainEqual(expect.objectContaining({ event: "stopped" }));
}

describe("diagnostics boot footprint", () => {
  afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });

  it.each(["locked", "ready"] as const)("boots a %s non-Hosted session cleanly, runs the lifecycle wipe, and persists only structured lines and no consent on stop", async phase => {
    const wipe = vi.spyOn(BrowserDiagnosticsController.prototype, "wipeOnLifecycleEnd");
    const { session, attached, host } = await bootHost(phase);
    expectCleanAttach(attached, session, phase);
    expect(wipe).toHaveBeenCalledTimes(1);
    await host.stop();
    await expectOnlySessionAnchorsPersisted();
  });

  it.each(["locked", "ready"] as const)("boots a %s session without indexedDB.databases cleanly, runs the lifecycle wipe, and persists only structured lines and no consent on stop", async phase => {
    const wipe = vi.spyOn(BrowserDiagnosticsController.prototype, "wipeOnLifecycleEnd");
    Object.defineProperty(indexedDB, "databases", { value: undefined, configurable: true });
    let booted: Awaited<ReturnType<typeof bootHost>>;
    try {
      booted = await bootHost(phase);
    } finally {
      Reflect.deleteProperty(indexedDB, "databases");
    }
    expectCleanAttach(booted.attached, booted.session, phase);
    expect(wipe).toHaveBeenCalledTimes(1);
    await booted.host.stop();
    await expectOnlySessionAnchorsPersisted();
  });
});
