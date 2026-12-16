import { afterEach, describe, expect, it, vi } from "vitest";
import { BrowserDiagnosticsController, createMemoryDiagnosticsRevocationStore, createMemoryDiagnosticsStore, WEB_DIAGNOSTIC_EVENTS, WEB_DIAGNOSTIC_FIELDS, WEB_TYPING_INBOUND_OUTCOMES, WEB_TYPING_SEND_OUTCOMES, type DiagnosticsGrantWireResponse } from "./diagnostics.js";
import { BROWSER_ERROR_CODES, BrowserWorkerHost, browserHostDependencies, browserOrigins, type BrowserNetwork, type HostSession } from "./host.js";
import { BrowserScheduler } from "./scheduler.js";
import { CheckpointError } from "./checkpoint.js";
import { BrowserCoreError, CoreRejectedError, type CoreResult } from "./core.js";
import { LiveTypingEngine } from "./live.js";
import { OriginTransport } from "./transport.js";
import { FakeLocks } from "./test-support/locks.js";
import { port } from "./test-support/port.js";
import { deferred } from "./test-support/deferred.js";

const INGEST = "https://ingest.example.test";
const GRANT_NOW = 1_700_000_000_000;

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

class ReadySession implements HostSession {
  public phase: "unenrolled" | "locked" | "ready" | "closed" = "ready";
  public generation = 0;
  public async query(command: string): Promise<CoreResult> {
    if (command === "_worker_identity_metadata") return { vaultId: "00000000-0000-4000-8000-000000000001", deviceId: "00000000-0000-0000-0000-000000000001" };
    return {};
  }
  public async mutate() { this.generation += 1; return {}; }
  public async unlock() { this.phase = "ready"; }
  public async enroll() { this.phase = "ready"; }
  public shutdown() { this.phase = "closed"; }
}

function controllerWith(overrides: ConstructorParameters<typeof BrowserDiagnosticsController>[0] = {}) {
  const fetchImpl = vi.fn(async () => new Response(null, { status: 200 }));
  const controller = new BrowserDiagnosticsController({
    configuredIngestUrl: INGEST,
    revocationStore: createMemoryDiagnosticsRevocationStore(),
    fetchImpl: fetchImpl as unknown as typeof fetch,
    nowMs: () => GRANT_NOW,
    monotonicMs: () => 0,
    periodicIntervalMs: 60_000,
    ...overrides,
  });
  return { controller, fetchImpl };
}

async function hostWith(options: { session?: ReadySession; controller?: BrowserDiagnosticsController; network?: Partial<BrowserNetwork> } = {}) {
  const session = options.session ?? new ReadySession();
  const host = new BrowserWorkerHost({
    locks: new FakeLocks("peppy-browser-v1"),
    boot: async () => session,
    diagnostics: options.controller,
    network: options.network ? ({ start: async () => undefined, stop: async () => undefined, ...options.network } as unknown as BrowserNetwork) : undefined,
  });
  const attached = port();
  await host.attach(attached);
  return { host, attached, session };
}

type ReplyView = { id: number; ok: boolean; value?: unknown; error?: { code: string; message?: string } };

function replyFor(attached: ReturnType<typeof port>, id: number): ReplyView | undefined {
  return attached.messages.find((message): message is ReplyView => typeof message === "object" && message !== null && "id" in message && message.id === id);
}

async function call(attached: ReturnType<typeof port>, id: number, command: string, args: Record<string, unknown> = {}) {
  attached.emit({ id, command, args });
  await vi.waitFor(() => expect(replyFor(attached, id)).toBeDefined());
  return replyFor(attached, id)!;
}

describe("diagnostics RPC", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

  it("records a sanitized checkpoint fault through the host", async () => {
    const { controller } = controllerWith();
    await controller.hydrate();
    const session = new ReadySession();
    const query = session.query.bind(session);
    session.query = async command => {
      if (command === "snapshot") throw new CheckpointError("invalid-checkpoint");
      return query(command);
    };
    const { host, attached } = await hostWith({ controller, session });
    await call(attached, 1, "load_state");
    const log = await controller.exportLog();
    expect(log).toMatch(/^event=36 .* 29=4$/m);
    expect(log.split("\n").slice(1).join("\n")).not.toMatch(/invalid-checkpoint|private|sqlite/i);
    await host.stop();
  });

  it("records unrecoverable core faults", async () => {
    const { controller } = controllerWith();
    await controller.hydrate();
    const { host } = await hostWith({ controller });
    await (host as unknown as { fatal(error: Error): Promise<void> }).fatal(new BrowserCoreError("core-error"));
    expect(await controller.exportLog()).toMatch(/^event=36 .* 29=4$/m);
  });

  it("records typing send and inbound outcomes", async () => {
    const diagnostics = vi.fn();
    const engine = new LiveTypingEngine(
      { invoke: async command => command === "_worker_typing_enable" ? { generation: "1" } : command === "_worker_typing_seal" ? { generation: "1", frameJson: "{}" } : { generation: "1", replyFrameJson: "{}", followUpFramesJson: ["{}"] } },
      { transmit: () => true },
      () => ({ wallMs: 0, monoMs: 0 }),
      () => {},
      diagnostics,
    );
    await engine.enable();
    await engine.send("conversation", "started");
    await engine.receive("{}");
    expect(diagnostics).toHaveBeenCalledWith(31, [[28, 1]]);
    expect(diagnostics).toHaveBeenCalledWith(32, [[28, 3]]);
    expect(diagnostics).toHaveBeenCalledWith(32, [[28, 4], [19, 1]]);
  });

  it("records distinct typing skips, displays, and core rejections", async () => {
    const diagnostics = vi.fn();
    const rejected = new CoreRejectedError("invalid");
    const action = (state: string, sequence: string) => ({ kind: "display", peerDeviceId: "peer", sessionToken: "1", sequence, conversationId: "conversation", state, deadlineMono: "9" });
    const invoke = vi.fn()
      .mockResolvedValueOnce({ generation: "1" })
      .mockResolvedValueOnce({ outcome: "no_target" })
      .mockResolvedValueOnce({ outcome: "not_sealed" })
      .mockRejectedValueOnce(rejected)
      .mockResolvedValueOnce({ generation: "1", sessionUpdate: { peerDeviceId: "peer", currentSessionToken: "1", validationRevision: "1" }, action: action("started", "1") })
      .mockResolvedValueOnce({ generation: "1", action: action("stopped", "2") })
      .mockResolvedValueOnce({ generation: "1", action: action("started", "1") })
      .mockRejectedValueOnce(rejected);
    const engine = new LiveTypingEngine({ invoke }, { transmit: () => true }, () => ({ wallMs: 0, monoMs: 0 }), () => {}, diagnostics);
    await engine.enable();
    await engine.send("conversation", "started");
    await engine.send("conversation", "started");
    await expect(engine.send("conversation", "started")).rejects.toBe(rejected);
    await engine.receive("{}");
    await engine.receive("{}");
    await engine.receive("{}");
    await expect(engine.receive("{}")).rejects.toBe(rejected);
    for (const outcome of [WEB_TYPING_SEND_OUTCOMES.NO_TARGET, WEB_TYPING_SEND_OUTCOMES.NOT_SEALED]) {
      expect(diagnostics).toHaveBeenCalledWith(WEB_DIAGNOSTIC_EVENTS.TYPING_SEND, [[WEB_DIAGNOSTIC_FIELDS.OUTCOME, outcome]]);
    }
    for (const outcome of [WEB_TYPING_INBOUND_OUTCOMES.DISPLAY_STARTED, WEB_TYPING_INBOUND_OUTCOMES.DISPLAY_STOPPED, WEB_TYPING_INBOUND_OUTCOMES.NOTHING]) {
      expect(diagnostics).toHaveBeenCalledWith(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, [[WEB_DIAGNOSTIC_FIELDS.OUTCOME, outcome]]);
    }
    expect(diagnostics.mock.calls.filter(([event, fields]) => event === WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND && fields[0][1] === WEB_TYPING_INBOUND_OUTCOMES.NOTHING)).toHaveLength(2);
  });

  it.each([false, true])("records rejected typing seal with retired generation: %s", async retired => {
    const diagnostics = vi.fn();
    const seal = deferred<unknown>();
    const rejected = new CoreRejectedError("invalid");
    const engine = new LiveTypingEngine(
      { invoke: async command => command === "_worker_typing_enable" ? { generation: "1" } : command === "_worker_typing_seal" ? seal.promise : {} },
      { transmit: () => true }, () => ({ wallMs: 0, monoMs: 0 }), () => {}, diagnostics,
    );
    await engine.enable();
    const sending = engine.send("conversation", "started");
    const result = expect(sending).rejects.toBe(rejected);
    if (retired) await engine.disable();
    seal.reject(rejected);
    await result;
    expect(diagnostics).toHaveBeenCalledWith(WEB_DIAGNOSTIC_EVENTS.TYPING_SEND, [[WEB_DIAGNOSTIC_FIELDS.OUTCOME,
      retired ? WEB_TYPING_SEND_OUTCOMES.NOT_CURRENT : WEB_TYPING_SEND_OUTCOMES.NOT_SEALED]]);
  });

  it("mints an Auto-share grant through a real origin transport", async () => {
    const fetcher = vi.fn<typeof fetch>(async () => new Response(JSON.stringify({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST })));
    const transport = new OriginTransport({ origin: "https://app.example.test", deviceToken: () => "a".repeat(96), fetch: fetcher });
    const { controller } = controllerWith({ isHostedSession: () => true, mintGrant: signal => transport.json("/hosted/v1/diagnostics/grant", { method: "POST", body: { project: "peppy" }, signal, includeMutationProtocolHeader: false }) });
    const { host, attached } = await hostWith({ controller });
    expect(await call(attached, 1, "set_diagnostics_auto_share", { enabled: true })).toMatchObject({ ok: true, value: { autoShareEnabled: true } });
    const grantCall = fetcher.mock.calls[0];
    expect(new URL(String(grantCall[0])).pathname).toBe("/hosted/v1/diagnostics/grant");
    expect(grantCall[1]?.method).toBe("POST");
    expect(grantCall[1]?.body).toBe('{"project":"peppy"}');
    const headers = grantCall[1]?.headers as Headers;
    expect(headers.get("Authorization")).toBe(`Bearer ${"a".repeat(96)}`);
    expect(headers.get("Content-Type")).toBe("application/json");
    expect(headers.get("Peppy-Attachment-Retention-Protocol")).toBeNull();
    await host.stop();
  });

  it("records sanitized live socket transitions from the worker transport", async () => {
    const session = Object.assign(new ReadySession(), {
      enrollmentCore: () => ({ invoke: async () => ({}) }),
      tokenForTransport: () => "a".repeat(96),
    });
    const query = session.query.bind(session);
    session.query = async command => command === "_worker_attachment_retention_capability_request"
      ? { method: "PUT", relativePath: "/v1/devices/self/retention-capability", jsonBody: "{}", protocolHeader: null, expectedSuccessStatus: 204 }
      : command === "_worker_typing_context_key" ? { key: null } : query(command);
    productionFixture.session = session;
    class Socket {
      static OPEN = 1;
      static current: Socket;
      readyState = 1;
      onopen: ((event: Event) => void) | null = null;
      onmessage: ((event: MessageEvent) => void) | null = null;
      onclose: ((event: CloseEvent) => void) | null = null;
      onerror: ((event: Event) => void) | null = null;
      constructor(_url: string, public protocol: string) { Socket.current = this; }
      close() {}
      send() {}
    }
    vi.stubGlobal("self", { location: { origin: "https://app.example.test" } });
    vi.stubGlobal("WebSocket", Socket);
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = new URL(String(input), "https://app.example.test").pathname;
      if (path === "/v1/live/tickets" && init?.method === "POST") return new Response(JSON.stringify({ ticket: "b".repeat(43), expires_at_ms: 9999999999999, lifetime_handle: "c".repeat(11) }), { status: 201, headers: { "Content-Type": "application/json" } });
      if (path === "/v1/live/tickets") return new Response(null, { status: 204 });
      return new Response(null, { status: 404 });
    }));
    vi.spyOn(BrowserScheduler.prototype, "poll").mockResolvedValue({ connection: "offline" });
    const dependencies = browserHostDependencies(new FakeLocks("peppy-browser-v1"), () => {});
    const host = new BrowserWorkerHost(dependencies);
    await host.attach(port());
    await vi.waitFor(() => expect(Socket.current).toBeDefined());
    Socket.current.onopen?.(new Event("open"));
    Socket.current.onmessage?.(new MessageEvent("message", { data: JSON.stringify({ type: "hello", protocol_version: 2, max_ttl_ms: 15000, max_ciphertext_bytes: 5400 }) }));
    Socket.current.onclose?.(new Event("close") as CloseEvent);
    const firstSocket = Socket.current;
    await vi.waitFor(() => expect(Socket.current).not.toBe(firstSocket), { timeout: 2_000 });
    Socket.current.onopen?.(new Event("open"));
    Socket.current.onmessage?.(new MessageEvent("message", { data: "private invalid hello" }));
    const controller = (dependencies.diagnostics as () => BrowserDiagnosticsController)();
    await vi.waitFor(async () => expect(await controller.exportLog()).toMatch(/^event=30 .* 29=4(?: |$)/m));
    const log = (await controller.exportLog()).split("\n").slice(1).join("\n");
    for (const reason of [1, 2, 3, 4, 5, 6]) expect(log).toMatch(new RegExp(`^event=30 .* 29=${reason}(?: |$)`, "m"));
    expect(log).not.toMatch(/https|peppy-live|bbbb|aaaa|cccc|private/);
    await host.stop();
  });

  it("rejects the obsolete recording setter from an older renderer", async () => {
    const { controller } = controllerWith();
    const { host, attached } = await hostWith({ controller });
    expect(await call(attached, 1, "set_diagnostics_enabled", { enabled: false })).toMatchObject({ ok: false });
    await host.stop();
  });

  it("serves state, export, and clear through the ready host", async () => {
    const { controller } = controllerWith();
    const { host, attached } = await hostWith({ controller });

    expect(await call(attached, 1, "get_diagnostics_state")).toMatchObject({ ok: true, value: { canSendReport: true, ingestHost: "ingest.example.test" } });
    const exported = await call(attached, 3, "export_diagnostics_log");
    expect(exported).toMatchObject({ ok: true, value: { content: expect.stringMatching(/^schema=1 platform=web /) } });
    expect(await call(attached, 4, "clear_diagnostics_log")).toMatchObject({ ok: true, value: { retainedBytes: 0 } });
    await host.stop();
  });

  it("rejects malformed diagnostics arguments before touching the controller", async () => {
    const { controller } = controllerWith();
    const sendReport = vi.spyOn(controller, "sendReport");
    const { host, attached } = await hostWith({ controller });

    expect(await call(attached, 2, "get_diagnostics_state", { extra: true })).toMatchObject({ ok: false, error: { code: "invalid-request" } });
    expect(await call(attached, 3, "send_diagnostics_report", { category: "free text" })).toMatchObject({ ok: false, error: { code: "invalid-request" } });
    expect(await call(attached, 4, "send_diagnostics_report", { category: "sending", extra: 1 })).toMatchObject({ ok: false, error: { code: "invalid-request" } });
    expect(await call(attached, 5, "set_diagnostics_auto_share", { enabled: 1 })).toMatchObject({ ok: false, error: { code: "invalid-request" } });
    expect(sendReport).not.toHaveBeenCalled();
    await host.stop();
  });

  it("rejects diagnostics RPCs while the session is locked", async () => {
    const session = new ReadySession();
    session.phase = "locked";
    const { controller } = controllerWith();
    const getState = vi.spyOn(controller, "getState");
    const { host, attached } = await hostWith({ session, controller });

    expect(await call(attached, 1, "get_diagnostics_state")).toEqual({ id: 1, ok: false, error: { code: "locked", message: "Browser session is not ready." } });
    expect(getState).not.toHaveBeenCalled();
    await host.stop();
  });

  it("passes diagnostics error codes through to the renderer unscrubbed", async () => {
    const { controller } = controllerWith({ fetchImpl: vi.fn(async () => new Response(null, { status: 503 })) as unknown as typeof fetch });
    await controller.hydrate();
    const { host, attached } = await hostWith({ controller });

    expect(BROWSER_ERROR_CODES.has("diagnostics-storage")).toBe(true);
    expect(BROWSER_ERROR_CODES.has("diagnostics-upload")).toBe(true);
    expect(BROWSER_ERROR_CODES.has("diagnostics-auto-share")).toBe(true);
    expect(BROWSER_ERROR_CODES.has("diagnostics-revocation-unpersisted")).toBe(true);
    expect(await call(attached, 1, "send_diagnostics_report", { category: "sending" })).toMatchObject({ ok: false, error: { code: "diagnostics-upload" } });
    await host.stop();
  });

  it("keeps persisted Auto-share through a clean shutdown", async () => {
    const { controller } = controllerWith({ isHostedSession: () => true, mintGrant: async (): Promise<DiagnosticsGrantWireResponse> => ({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST }) });
    await controller.setAutoShare(true);
    const { host } = await hostWith({ controller });

    await host.stop();
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: true });
  });
});

describe("diagnostics lifecycle wipes", () => {
  afterEach(() => { vi.restoreAllMocks(); });

  it.each(["enrollment_revoke_device", "revoke_device"])("wipes retained diagnostics on %s without Auto-share", async (command) => {
    const { controller } = controllerWith();
    const wipe = vi.fn(async () => {});
    Object.assign(controller, { wipeOnDeviceRemoval: wipe });
    const { host, attached } = await hostWith({ controller, network: { revokeDevice: async () => undefined, enrollmentRevokeDevice: async () => ({ vault_id: "", devices: [], storage_bytes: 0, quota_bytes: 0, replay_retention_days: 0, isAdmin: false, username: "" }) } });
    expect(await call(attached, 1, command, { deviceId: "00000000-0000-0000-0000-000000000001" })).toMatchObject({ ok: true });
    expect(wipe).toHaveBeenCalledOnce();
    await host.stop();
  });

  it("wipes Auto-share immediately only when revoking the current device", async () => {
    const { controller } = controllerWith({ isHostedSession: () => true, mintGrant: async () => ({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST }) });
    await controller.setAutoShare(true);
    const { host, attached } = await hostWith({ controller, network: { revokeDevice: async () => undefined } });
    expect(await call(attached, 1, "revoke_device", { deviceId: "00000000-0000-0000-0000-000000000002" })).toMatchObject({ ok: true });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: true });
    expect(await call(attached, 2, "revoke_device", { deviceId: "00000000-0000-0000-0000-000000000001" })).toMatchObject({ ok: true });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    await host.stop();
  });

  it("wipes Auto-share when enrollment revokes the current device", async () => {
    const { controller } = controllerWith({ isHostedSession: () => true, mintGrant: async () => ({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST }) });
    await controller.setAutoShare(true);
    const { host, attached } = await hostWith({ controller, network: { enrollmentRevokeDevice: async () => ({ vault_id: "", devices: [], storage_bytes: 0, quota_bytes: 0, replay_retention_days: 0, isAdmin: false, username: "" }) } });
    expect(await call(attached, 1, "enrollment_revoke_device", { deviceId: "00000000-0000-0000-0000-000000000001" })).toMatchObject({ ok: true });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    await host.stop();
  });

  it.each([["revoke-refresh-failed", false], ["http-401", true]])("handles Auto-share after revoke error %s", async (code, enabled) => {
    const { controller } = controllerWith({ isHostedSession: () => true, mintGrant: async () => ({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST }) });
    await controller.setAutoShare(true);
    const { host, attached } = await hostWith({ controller, network: { enrollmentRevokeDevice: async () => { throw { code }; } } });
    expect(await call(attached, 1, "enrollment_revoke_device", { deviceId: "00000000-0000-0000-0000-000000000001" })).toMatchObject({ ok: false });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: enabled });
    await host.stop();
  });

  it.each([false, true])("wipes a mint started during revoke (mint resolves first: %s)", async mintFirst => {
    const grant = deferred<DiagnosticsGrantWireResponse>();
    const revokeResult = deferred<Awaited<ReturnType<BrowserNetwork["enrollmentRevokeDevice"]>>>();
    const mintGrant = vi.fn((_signal: AbortSignal) => grant.promise);
    const enrollmentRevokeDevice = vi.fn(() => revokeResult.promise);
    const { controller } = controllerWith({ isHostedSession: () => true, mintGrant });
    const { host, attached } = await hostWith({ controller, network: { enrollmentRevokeDevice } });
    const revoke = call(attached, 1, "enrollment_revoke_device", { deviceId: "00000000-0000-0000-0000-000000000001" });
    await vi.waitFor(() => expect(enrollmentRevokeDevice).toHaveBeenCalledOnce());
    const mint = controller.setAutoShare(true);
    const mintOutcome = mint.then(() => "resolved", () => "rejected");
    await vi.waitFor(() => expect(mintGrant).toHaveBeenCalledOnce());
    if (mintFirst) {
      grant.resolve({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST });
      expect(await mintOutcome).toBe("resolved");
    }
    revokeResult.resolve({ vault_id: "", devices: [], storage_bytes: 0, quota_bytes: 0, replay_retention_days: 0, isAdmin: false, username: "" });
    if (!mintFirst) {
      await vi.waitFor(() => expect(mintGrant.mock.calls[0][0].aborted).toBe(true));
      grant.resolve({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST });
      expect(await mintOutcome).toBe("rejected");
    }
    expect(await revoke).toMatchObject({ ok: true });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    await host.stop();
  });

  it("fences an in-flight mint when enrollment revokes the current device", async () => {
    const grant = deferred<DiagnosticsGrantWireResponse>();
    const mintGrant = vi.fn((_signal: AbortSignal) => grant.promise);
    const { controller } = controllerWith({ isHostedSession: () => true, mintGrant });
    const { host, attached } = await hostWith({ controller, network: { enrollmentRevokeDevice: async () => ({ vault_id: "", devices: [], storage_bytes: 0, quota_bytes: 0, replay_retention_days: 0, isAdmin: false, username: "" }) } });
    const mint = controller.setAutoShare(true);
    const mintResult = expect(mint).rejects.toMatchObject({ code: "diagnostics-auto-share" });
    await vi.waitFor(() => expect(mintGrant).toHaveBeenCalledOnce());
    const revoke = call(attached, 1, "enrollment_revoke_device", { deviceId: "00000000-0000-0000-0000-000000000001" });
    await vi.waitFor(() => expect(mintGrant.mock.calls[0][0].aborted).toBe(true));
    grant.resolve({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST });
    await mintResult;
    expect(await revoke).toMatchObject({ ok: true });
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    await host.stop();
  });

  it.each([false, true])("locks and handles wipe failure (delete fails: %s)", async (deleteFails) => {
    const backing = createMemoryDiagnosticsStore();
    let failing = false;
    const store = {
      read: () => backing.read(),
      write: async (...args: Parameters<typeof backing.write>) => {
        if (failing) throw new Error("private storage error");
        await backing.write(...args);
      },
      deleteAll: async () => {
        if (failing && deleteFails) throw new Error("private storage error");
        await backing.deleteAll();
      },
    };
    const revocationStore = createMemoryDiagnosticsRevocationStore();
    const options = { store, revocationStore, isHostedSession: () => true, mintGrant: async (): Promise<DiagnosticsGrantWireResponse> => ({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST }) };
    const { controller } = controllerWith(options);
    await controller.setAutoShare(true);
    const { attached, session } = await hostWith({ controller });
    failing = true;
    const result = await call(attached, 1, "lock_sync");
    expect(session.phase).toBe("closed");
    expect(result).toMatchObject(deleteFails ? { ok: false, error: { code: "diagnostics-storage" } } : { ok: true });
    failing = false;
    const locked = new ReadySession();
    locked.phase = "locked";
    const restarted = controllerWith(options).controller;
    const next = await hostWith({ session: locked, controller: restarted });
    expect(await restarted.getState()).toMatchObject({ autoShareEnabled: false });
    expect((await backing.read())?.grant ?? null).toBeNull();
    await next.host.stop();
  });

  it("forwards an unpersisted revocation to the renderer as diagnostics-revocation-unpersisted", async () => {
    const backing = createMemoryDiagnosticsStore();
    let failing = false;
    const store = {
      read: () => backing.read(),
      write: async (...args: Parameters<typeof backing.write>) => {
        if (failing) throw new Error("private storage error");
        await backing.write(...args);
      },
      deleteAll: async () => {
        if (failing) throw new Error("private storage error");
        await backing.deleteAll();
      },
    };
    const revocationStore = { ...createMemoryDiagnosticsRevocationStore(), markRevoked: async () => { throw new Error("revocation write failed"); } };
    const options = { store, revocationStore, isHostedSession: () => true, mintGrant: async (): Promise<DiagnosticsGrantWireResponse> => ({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST }) };
    const { controller } = controllerWith(options);
    await controller.setAutoShare(true);
    const { attached } = await hostWith({ controller });
    failing = true;
    const result = await call(attached, 1, "lock_sync");
    expect(result).toMatchObject({ ok: false, error: { code: "diagnostics-revocation-unpersisted" } });
  });

  it.each(["lock_sync", "enrollment_sign_out"])("%s wipes Auto-share", async (command) => {
    const { controller } = controllerWith({ isHostedSession: () => true, mintGrant: async (): Promise<DiagnosticsGrantWireResponse> => ({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST }) });
    await controller.setAutoShare(true);
    controller.record(WEB_DIAGNOSTIC_EVENTS.DATABASE_FAULT, [[WEB_DIAGNOSTIC_FIELDS.REASON, 4]]);
    const retainedBefore = (await controller.getState()).retainedBytes;
    const wipe = vi.spyOn(controller, "wipeOnLifecycleEnd");
    const { host, attached } = await hostWith({ controller, network: { enrollmentSignOut: async () => undefined } });

    await call(attached, 1, command);

    expect(wipe).toHaveBeenCalledTimes(1);
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
    expect((await controller.getState()).retainedBytes).toBe(retainedBefore);
    await host.stop();
  });

  it("revoked stop wipes Auto-share", async () => {
    const { controller } = controllerWith({ isHostedSession: () => true, mintGrant: async (): Promise<DiagnosticsGrantWireResponse> => ({ grant_token: "grant", expires_at: GRANT_NOW / 1000 + 3600, daily_bytes: 1, ingest_url: INGEST }) });
    await controller.setAutoShare(true);
    const wipe = vi.spyOn(controller, "wipeOnDeviceRemoval");
    const { host } = await hostWith({ controller });

    await host.stop("revoked");

    expect(wipe).toHaveBeenCalledTimes(1);
    expect(await controller.getState()).toMatchObject({ autoShareEnabled: false });
  });

  it("tears down a revoked session even when diagnostics storage fails", async () => {
    const backing = createMemoryDiagnosticsStore();
    let failing = false;
    const { controller } = controllerWith({ store: {
      read: () => backing.read(),
      write: async record => { if (failing) throw new Error("private"); await backing.write(record); },
      deleteAll: async () => { if (failing) throw new Error("private"); await backing.deleteAll(); },
    } });
    await controller.hydrate();
    const session = new ReadySession();
    const originalQuery = session.query.bind(session);
    session.query = async command => {
      if (command === "snapshot") throw { code: "device-revoked" };
      return originalQuery(command);
    };
    const { attached } = await hostWith({ session, controller });
    failing = true;
    attached.emit({ id: 1, command: "load_state", args: {} });
    await vi.waitFor(() => expect(session.phase).toBe("closed"));
  });

  it("waits for asynchronous session shutdown before the revocation wipe", async () => {
    const { controller } = controllerWith();
    const session = new ReadySession();
    let finishShutdown!: () => void;
    const shutdown = new Promise<void>(resolve => { finishShutdown = resolve; });
    session.shutdown = async () => { await shutdown; session.phase = "closed"; };
    const wipe = vi.spyOn(controller, "wipeOnDeviceRemoval");
    const { host } = await hostWith({ session, controller });
    const stopped = host.stop("revoked");
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(wipe).not.toHaveBeenCalled();
    finishShutdown();
    await stopped;
    expect(session.phase).toBe("closed");
    expect(wipe).toHaveBeenCalledOnce();
  });

  it("stops the host on scheduler revocation even if diagnostics persistence fails", async () => {
    const session = Object.assign(new ReadySession(), {
      enrollmentCore: () => ({ invoke: async () => ({}) }),
      tokenForTransport: () => "a".repeat(96),
      clearRememberedUnlock: async () => undefined,
    });
    const query = session.query.bind(session);
    session.query = async command => command === "_worker_attachment_retention_capability_request"
      ? { method: "PUT", relativePath: "/v1/devices/self/retention-capability", jsonBody: "{}", protocolHeader: null, expectedSuccessStatus: 204 }
      : query(command);
    productionFixture.session = session;
    vi.stubGlobal("self", { location: { origin: "https://app.example.test" } });
    vi.stubGlobal("fetch", vi.fn(async () => new Response(null, { status: 404 })));
    let settled: ((status: { connection: "revoked" }) => void) | undefined;
    vi.spyOn(BrowserScheduler.prototype, "poll").mockImplementation(function (this: BrowserScheduler) {
      settled = (this as unknown as { options: { onPollSettled(status: { connection: "revoked" }): void } }).options.onPollSettled;
      return Promise.resolve({ connection: "offline" });
    });
    const backing = createMemoryDiagnosticsStore();
    let failing = false;
    const { controller } = controllerWith({ store: {
      read: () => backing.read(),
      write: async record => { if (failing) throw new Error("private"); await backing.write(record); },
      deleteAll: async () => { if (failing) throw new Error("private"); await backing.deleteAll(); },
    } });
    await controller.hydrate();
    const wipe = vi.spyOn(controller, "wipeOnDeviceRemoval");
    const dependencies = browserHostDependencies(new FakeLocks("peppy-browser-v1"), () => {});
    dependencies.diagnostics = controller;
    const host = new BrowserWorkerHost(dependencies);
    const attached = port();
    await host.attach(attached);
    expect(attached.messages).toContainEqual({ event: "ready", version: 1 });
    await vi.waitFor(() => expect(settled).toBeDefined());
    failing = true;
    settled!({ connection: "revoked" });
    await vi.waitFor(() => expect(session.phase).toBe("closed"));
    await vi.waitFor(() => expect(wipe).toHaveBeenCalledOnce());
    await vi.waitFor(() => expect(attached.messages).toContainEqual({ event: "stopped", reason: "revoked" }));
    await host.stop();
  });
});

describe("browserOrigins diagnostics ingest", () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  function stubConfig(body: unknown): void {
    vi.stubGlobal("self", { location: { origin: "https://app.example.test" } });
    vi.stubGlobal("fetch", vi.fn<typeof fetch>(async () => new Response(JSON.stringify(body), { status: 200, headers: { "Content-Type": "application/json" } })));
  }

  const signal = () => new AbortController().signal;

  it("extracts the ingest URL for a Hosted configuration", async () => {
    stubConfig({ apiOrigin: "https://api.example.test", accountUrl: "https://account.example.test/", diagnosticsIngestUrl: INGEST });
    await expect(browserOrigins(signal())).resolves.toMatchObject({ accountOrigin: "https://account.example.test", diagnosticsIngestUrl: INGEST });
  });

  it("extracts the ingest URL for a Community configuration without an API origin", async () => {
    stubConfig({ diagnosticsIngestUrl: INGEST });
    await expect(browserOrigins(signal())).resolves.toEqual({ logicalOrigin: "https://app.example.test", fetchBase: "https://app.example.test", diagnosticsIngestUrl: INGEST });
  });

  it("treats an empty ingest URL as absent", async () => {
    stubConfig({ apiOrigin: "https://api.example.test", diagnosticsIngestUrl: "" });
    const origins = await browserOrigins(signal());
    expect(origins.diagnosticsIngestUrl).toBeUndefined();
  });
});
