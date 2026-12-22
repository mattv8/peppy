import "fake-indexeddb/auto";
import { afterEach, describe, expect, it, vi } from "vitest";
import { BrowserCore, BrowserCoreError, CoreRejectedError, type EmscriptenCoreModule } from "./core.js";
import { BrowserEnrollment, type EnrollmentSession } from "./enrollment.js";
import { browserRememberedUnlock, BrowserWorkerHost, DraftSyncPrompt, dispatchBrowserRpc, sendBrowserDraft, type BrowserPort, type HostSession, type RpcRequest } from "./host.js";
import { FakeLocks } from "./test-support/locks.js";
import { port } from "./test-support/port.js";
import { deferred as createDeferred } from "./test-support/deferred.js";
import { TransportError } from "./transport.js";
import { RememberedUnlock } from "./remembered-unlock.js";
import { TypingController, type TypingSignal } from "./typing-controller.js";
import { IndexedDbCheckpointStore } from "./checkpoint.js";
import { BrowserSession } from "./session.js";
import { BrowserScheduler } from "./scheduler.js";
import { MemoryFs } from "./test-support/memory-fs.js";

const locks = () => new FakeLocks("peppy-browser-v1");

async function eventually(predicate: () => boolean): Promise<void> {
  for (let attempt = 0; attempt < 50; attempt += 1) {
    if (predicate()) return;
    await new Promise(resolve => setTimeout(resolve, 0));
  }
  throw new Error("condition was not met");
}

function deferred(): { promise: Promise<void>; release(): void } {
  const { promise, resolve } = createDeferred<void>();
  return { promise, release: resolve };
}

class FakeSession implements HostSession {
  public phase: "unenrolled" | "locked" | "ready" | "closed" = "ready";
  public generation = 0;
  public readonly calls: Array<{ command: string; args: Record<string, unknown>; mutation: boolean }> = [];
  public snapshot: Record<string, unknown> = {};
  public previewAttachment?: (id: string) => Promise<string | undefined>;
  public exportAttachment?: (id: string) => Promise<Record<string, unknown> & { bytes: Uint8Array }>;
  public openMediaAttachment?: (id: string, maxBytes: number) => Promise<Record<string, unknown> & { bytes: Uint8Array }>;
  public clearRememberedUnlock?: () => Promise<void>;
  public async query(command: string, args: Record<string, unknown>): Promise<import("./core.js").CoreResult> {
    this.calls.push({ command, args, mutation: false });
    if (command === "contact_snapshot" && !Array.isArray(args.addresses)) throw { code: "invalid-request" };
    if (command === "_worker_identity_metadata") return { vaultId: "00000000-0000-4000-8000-000000000001", deviceId: "00000000-0000-0000-0000-000000000001" };
    return command === "snapshot" ? this.snapshot : { command };
  }
  public async mutate(command: string, args: Record<string, unknown>): Promise<import("./core.js").CoreResult> { this.calls.push({ command, args, mutation: true }); this.generation += 1; return { command }; }
  public async unlock(_passphrase: string, _signal?: AbortSignal, _options?: { remember?: boolean }) { this.phase = "ready"; }
  public async enroll(_metadata: unknown, _deviceToken: string, _passphrase: string) { this.phase = "ready"; }
  public shutdown() { this.phase = "closed"; }
}

type LedgerCandidate = { id: string; kind: "message" | "notification"; title: string; body: string; createdAt: number; conversationId?: string; notificationTarget?: { sourceDeviceId: string; notificationKey: string; lifetime: string } };

class BannerLedgerSession extends FakeSession {
  public candidates: LedgerCandidate[] = [];
  public failedAcknowledgements = 0;

  public override async query(command: string, args: Record<string, unknown>): Promise<import("./core.js").CoreResult> {
    this.calls.push({ command, args, mutation: false });
    if (command === "pending_banner_candidates") return this.candidates.slice(0, 20);
    if (command === "notification_preferences") return { messageBanners: true, mirroredBanners: true, preview: "full" };
    return {};
  }

  public override async mutate(command: string, args: Record<string, unknown>): Promise<import("./core.js").CoreResult> {
    this.calls.push({ command, args, mutation: true });
    if (command === "ack_banner_candidates" && this.failedAcknowledgements-- > 0) throw new Error("durable acknowledgement failed");
    if (command === "ack_banner_candidates") {
      const acknowledged = new Set(args.ids as string[]);
      this.candidates = this.candidates.filter(candidate => !acknowledged.has(candidate.id));
    }
    this.generation += 1;
    return { command };
  }
}

function ledgerCandidate(id: string, createdAt: number, conversationId?: string): LedgerCandidate {
  return { id, kind: "message", title: "Private", body: "Private", createdAt, ...(conversationId ? { conversationId } : {}) };
}

function bannerCount(attached: ReturnType<typeof port>): number {
  return attached.messages.filter(message => typeof message === "object" && message !== null && "event" in message && message.event === "banner").length;
}

function response(attached: ReturnType<typeof port>, id: number): unknown {
  return attached.messages.find(message => typeof message === "object" && message !== null && "id" in message && message.id === id);
}

function familyEnrollment(response: Response): BrowserEnrollment {
  const session: EnrollmentSession = {
    phase: "ready",
    async finishEnrollment() {},
    async unlock() {},
    publicIdentity: () => ({ role: "owner" }),
    tokenForTransport: () => "device-token",
  };
  return new BrowserEnrollment(
    { invoke: async () => ({}) },
    session,
    "https://peppy.test",
    async () => response.clone(),
  );
}

function familyHost(enrollment: BrowserEnrollment): BrowserWorkerHost {
  return new BrowserWorkerHost({
    locks: locks(),
    boot: async () => new FakeSession(),
    network: {
      start: async () => undefined,
      stop: async () => undefined,
      enrollmentCreateInvite: () => enrollment.createInvite(),
      enrollmentApproveVaultRequest: (requestId: string) => enrollment.approveVaultRequest(requestId),
      enrollmentDenyVaultRequest: (requestId: string) => enrollment.denyVaultRequest(requestId),
    } as unknown as import("./host.js").BrowserNetwork,
  });
}

describe("browser host RPC", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers(); });

  it("omits the worker-only expiry from a direct contact snapshot", async () => {
    const session = new FakeSession();
    session.query = async () => ({ contacts: [{ id: "contact" }], nextContactEditExpiryMs: 123456 });
    await expect(dispatchBrowserRpc(session, { id: 1, command: "contact_snapshot", args: { addresses: [] } }))
      .resolves.toEqual({ id: 1, ok: true, value: { contacts: [{ id: "contact" }] } });
  });

  it.each([
    ["replaces a later contact expiry with an earlier one", 20_000, 5_000],
    ["keeps an earlier contact expiry when a later one is reported", 5_000, 20_000],
  ])("%s", async (_name, firstOffset, secondOffset) => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000_000);
    const start = Date.now();
    let expiry = start + firstOffset;
    const session = new FakeSession();
    const query = session.query.bind(session);
    session.query = async (command, args) => command === "contact_snapshot"
      ? { nextContactEditExpiryMs: expiry }
      : query(command, args);
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "load_state", args: {} });
    await vi.waitFor(() => expect(response(attached, 1)).toBeDefined());
    expiry = start + secondOffset;
    attached.emit({ id: 2, command: "load_state", args: {} });
    await vi.waitFor(() => expect(response(attached, 2)).toBeDefined());
    const changed = () => attached.messages.filter(message => (message as { event?: string }).event === "changed");
    const deadline = start + Math.min(firstOffset, secondOffset) + 1_000;
    await vi.advanceTimersByTimeAsync(deadline - Date.now() - 1);
    expect(changed()).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(changed()).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(changed()).toHaveLength(1);
    await host.stop();
  });

  it("refreshes a distant contact expiry at the six-hour clamp", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000_000);
    const start = Date.now();
    let reportedAt = start;
    const session = new FakeSession();
    const query = session.query.bind(session);
    session.query = async (command, args) => {
      if (command !== "contact_snapshot") return query(command, args);
      reportedAt = Date.now();
      return { nextContactEditExpiryMs: start + 7 * 60 * 60 * 1_000 };
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "load_state", args: {} });
    await vi.waitFor(() => expect(response(attached, 1)).toBeDefined());
    const changed = () => attached.messages.filter(message => (message as { event?: string }).event === "changed");
    await vi.advanceTimersByTimeAsync(reportedAt + 6 * 60 * 60 * 1_000 - Date.now() - 1);
    expect(changed()).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(changed()).toHaveLength(1);
    await host.stop();
  });

  it("retries a full banner batch after an unchanged poll without broadcasting", async () => {
    const session = new BannerLedgerSession();
    session.candidates = Array.from({ length: 21 }, (_, index) => ledgerCandidate(String(index), Date.now()));
    let changed: (() => void) | undefined;
    let settled: (() => void) | undefined;
    const shown: string[] = [];
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification.tag); } },
      network: {
        start: async () => undefined, stop: async () => undefined,
        subscribeChanges: (listener: () => void) => { changed = listener; return () => {}; },
        subscribePollSettled: (listener: () => void) => { settled = listener; return () => {}; },
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    changed?.();
    await eventually(() => session.candidates.length === 1);
    const broadcasts = attached.messages.filter(message => (message as { event?: string }).event === "changed").length;
    settled?.();
    await eventually(() => session.candidates.length === 0);
    expect(shown).toHaveLength(21);
    expect(attached.messages.filter(message => (message as { event?: string }).event === "changed")).toHaveLength(broadcasts);
    const queries = session.calls.filter(call => call.command === "pending_banner_candidates").length;
    settled?.();
    await Promise.resolve();
    expect(session.calls.filter(call => call.command === "pending_banner_candidates")).toHaveLength(queries);
    await host.stop();
  });

  it("keeps contact expiry worker-private and broadcasts at expiry, clearing the timer on stop", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000_000);
    const session = new FakeSession();
    const query = session.query.bind(session);
    session.query = async (command, args) => command === "contact_snapshot"
      ? { contacts: [], nextContactEditExpiryMs: 1_005_000 }
      : query(command, args);
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "load_state", args: {} });
    await vi.waitFor(() => expect(response(attached, 1)).toBeDefined());
    expect(response(attached, 1)).toMatchObject({ ok: true, value: { contacts: [] } });
    expect((response(attached, 1) as { value: Record<string, unknown> }).value).not.toHaveProperty("nextContactEditExpiryMs");
    await vi.advanceTimersByTimeAsync(6_000);
    expect(attached.messages.filter(message => (message as { event?: string }).event === "changed")).toHaveLength(1);
    attached.emit({ id: 2, command: "load_state", args: {} });
    await vi.waitFor(() => expect(response(attached, 2)).toBeDefined());
    const contactTimer = (host as unknown as { contactExpiryTimer?: ReturnType<typeof setTimeout> }).contactExpiryTimer;
    expect(contactTimer).toBeDefined();
    const clearTimer = vi.spyOn(globalThis, "clearTimeout");
    await host.stop();
    expect(clearTimer).toHaveBeenCalledWith(contactTimer);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(attached.messages.filter(message => (message as { event?: string }).event === "changed")).toHaveLength(1);
  });

  it("routes validated typing RPCs and rejects private fields", async () => {
    const sendTyping = vi.fn(async () => {});
    const setTypingSharing = vi.fn(async () => {});
    const network = { start: async () => true, stop: async () => {}, sendTyping, setTypingSharing } as unknown as import("./host.js").BrowserNetwork;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => new FakeSession(), network });
    const attached = port();
    await host.attach(attached);
    const conversationId = "00000000-0000-4000-8000-000000000001";
    attached.emit({ id: 1, command: "send_typing", args: { conversationId, state: "started" } });
    attached.emit({ id: 2, command: "set_typing_sharing", args: { enabled: false } });
    attached.emit({ id: 3, command: "send_typing", args: { conversationId, state: "started", gatewayDeviceId: "forged" } });
    await eventually(() => response(attached, 1) !== undefined && response(attached, 2) !== undefined && response(attached, 3) !== undefined);
    expect(response(attached, 1)).toEqual({ id: 1, ok: true, value: undefined });
    expect(response(attached, 2)).toEqual({ id: 2, ok: true, value: undefined });
    expect(response(attached, 3)).toMatchObject({ ok: false, error: { code: "invalid-request" } });
    expect(sendTyping).toHaveBeenCalledWith(attached, conversationId, "started");
    expect(setTypingSharing).toHaveBeenCalledWith(false);
    await host.stop();
  });

  it("fans typing out to tabs, retires their interests, and suppresses events on lock", async () => {
    const conversationId = "00000000-0000-4000-8000-000000000001";
    let callbacks!: { onReady: () => void; onClosed: () => void; onFrame: (frame: string) => void };
    let listener: ((signal: TypingSignal) => void) | undefined;
    const invoke = vi.fn(async (command: string, _args: Record<string, unknown>): Promise<unknown> => {
      if (command === "_worker_typing_context_key") return { key: "context" };
      if (command === "_worker_typing_enable") return { generation: "1" };
      if (command === "_worker_typing_seal") return { generation: "1", frameJson: "sealed" };
      if (command === "_worker_typing_open") return {
        generation: "1",
        sessionUpdate: { peerDeviceId: "peer", currentSessionToken: "1", validationRevision: "1" },
        action: { kind: "display", peerDeviceId: "peer", sessionToken: "1", sequence: "1", conversationId, state: "started", deadlineMono: "200" },
      };
      return null;
    });
    const controller = new TypingController({
      core: { invoke }, clock: () => ({ wallMs: 1_000, monoMs: 100 }),
      publish: signal => listener?.(signal), onError: error => { throw error; },
      supervisor: handlers => { callbacks = handlers; return { start() {}, async stop() {}, transmit: () => true }; },
    });
    const network = {
      async start() { controller.start(); },
      async stop() { await controller.stop(); },
      stopTyping: () => controller.stop(),
      sendTyping: (port: BrowserPort, id: string, state: "started" | "stopped") => controller.send(port, id, state),
      setTypingSharing: (enabled: boolean) => controller.setSharing(enabled),
      disconnectTyping: (port: BrowserPort) => controller.disconnect(port),
      subscribeTyping: (callback: (signal: TypingSignal) => void) => { listener = callback; return () => { listener = undefined; }; },
    } as unknown as import("./host.js").BrowserNetwork;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => new FakeSession(), network });
    const first = port();
    const second = port();
    await host.attach(first);
    await host.attach(second);
    callbacks.onReady();
    await eventually(() => invoke.mock.calls.some(([command]) => command === "_worker_typing_set_sharing"));
    await controller.refreshContext();
    expect(invoke.mock.calls.filter(([command]) => command === "_worker_typing_enable")).toHaveLength(1);
    callbacks.onFrame("frame");
    const event = { event: "typing", signal: { conversationId, state: "started", expiresAtMs: "1100" } };
    await eventually(() => first.messages.some(message => JSON.stringify(message) === JSON.stringify(event)));
    expect(second.messages).toContainEqual(event);
    first.emit({ id: 1, command: "send_typing", args: { conversationId, state: "started" } });
    second.emit({ id: 2, command: "send_typing", args: { conversationId, state: "started" } });
    await eventually(() => response(first, 1) !== undefined && response(second, 2) !== undefined);
    first.emit({ id: 3, command: "send_typing", args: { conversationId, state: "stopped" } });
    await eventually(() => response(first, 3) !== undefined);
    expect(invoke.mock.calls.filter(([command, args]) => command === "_worker_typing_seal" && args.state === "stopped")).toHaveLength(0);
    second.emit({ id: 4, command: "disconnect", args: {} });
    await eventually(() => second.closed);
    expect(invoke.mock.calls.filter(([command, args]) => command === "_worker_typing_seal" && args.state === "stopped")).toHaveLength(1);
    first.emit({ id: 5, command: "lock_sync", args: {} });
    await eventually(() => first.closed);
    expect(invoke.mock.calls.filter(([command]) => command === "_worker_typing_disable")).toHaveLength(1);
    callbacks.onFrame("frame");
    await Promise.resolve();
    expect(first.messages.filter(message => JSON.stringify(message) === JSON.stringify(event))).toHaveLength(1);
  });

  it("ignores requests from a port while its disconnect stop is pending", async () => {
    const conversationId = "00000000-0000-4000-8000-000000000001";
    let ready!: () => void;
    let finishStop!: (value: unknown) => void;
    let stopCount = 0;
    const invoke = vi.fn(async (command: string, args: Record<string, unknown>): Promise<unknown> => {
      if (command === "_worker_typing_context_key") return { key: "context" };
      if (command === "_worker_typing_enable") return { generation: "1" };
      if (command === "_worker_typing_seal") {
        if (args.state === "stopped" && ++stopCount === 1) return new Promise(resolve => { finishStop = resolve; });
        return { generation: "1", frameJson: "frame" };
      }
      return null;
    });
    const controller = new TypingController({
      core: { invoke }, clock: () => ({ wallMs: 1, monoMs: 1 }), publish: () => {}, onError: error => { throw error; },
      supervisor: callbacks => { ready = callbacks.onReady; return { start() {}, async stop() {}, transmit: () => true }; },
    });
    const network = {
      async start() { controller.start(); },
      stop: () => controller.stop(), stopTyping: () => controller.stop(),
      sendTyping: (port: BrowserPort, id: string, state: "started" | "stopped") => controller.send(port, id, state),
      disconnectTyping: (port: BrowserPort) => controller.disconnect(port),
    } as unknown as import("./host.js").BrowserNetwork;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => new FakeSession(), network });
    const first = port();
    const second = port();
    await host.attach(first);
    await host.attach(second);
    ready();
    await eventually(() => invoke.mock.calls.some(([command]) => command === "_worker_typing_set_sharing"));
    first.emit({ id: 1, command: "send_typing", args: { conversationId, state: "started" } });
    await eventually(() => response(first, 1) !== undefined);
    first.emit({ id: 2, command: "disconnect", args: {} });
    await eventually(() => finishStop !== undefined);
    first.emit({ id: 3, command: "send_typing", args: { conversationId, state: "started" } });
    finishStop({ generation: "1", frameJson: "stop" });
    await eventually(() => first.closed);
    second.emit({ id: 4, command: "send_typing", args: { conversationId, state: "stopped" } });
    await eventually(() => response(second, 4) !== undefined);
    expect(stopCount).toBe(2);
    expect(invoke.mock.calls.filter(([command, args]) => command === "_worker_typing_seal" && args.state === "started")).toHaveLength(1);
    await host.stop();
  });

  it("rejects typing when locked and never exposes worker typing commands", async () => {
    const session = new FakeSession();
    session.phase = "locked";
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "set_typing_sharing", args: { enabled: true } });
    attached.emit({ id: 2, command: "_worker_typing_enable", args: { clock: {} } });
    await eventually(() => response(attached, 1) !== undefined && response(attached, 2) !== undefined);
    expect(response(attached, 1)).toMatchObject({ ok: false, error: { code: "locked" } });
    expect(response(attached, 2)).toMatchObject({ ok: false, error: { code: "invalid-request" } });
    expect(session.calls.some(call => call.command === "_worker_typing_enable")).toBe(false);
    await host.stop();
  });

  it.each([
    ["create_owner", { setupToken: "setup", adminPassword: "admin", passphrase: "phrase", username: "user" }, "enrollmentCreateOwner", [{ setupToken: "setup", adminPassword: "admin", passphrase: "phrase" }, "user"]],
    ["sign_in", { username: "user" }, "enrollmentSignIn", ["", "user"]],
    ["connect_shared_secret", { passphrase: "phrase", vaultOwner: "owner" }, "enrollmentConnectSharedSecret", ["phrase", "owner"]],
    ["begin_vault_request", { inviteLink: "link", displayName: "name" }, "enrollmentBeginVaultRequest", ["link", "name"]],
    ["create_vault", { username: "user", adminPassword: "admin", passphrase: "phrase" }, "enrollmentCreateVault", ["user", { adminPassword: "admin", passphrase: "phrase" }]],
  ])("maps enrollment_%s arguments to the network", async (command, args, method, methodArgs) => {
    const trace: unknown[] = [];
    const network = new Proxy({}, {
      get: (_target, name: string) => async (...networkArgs: unknown[]) => {
        trace.push([name, ...networkArgs]);
      },
    }) as import("./host.js").BrowserNetwork;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => new FakeSession(), network });
    const enrollment = (host as unknown as { enrollment(request: RpcRequest): Promise<unknown> }).enrollment.bind(host);

    await enrollment({ id: 1, command: `enrollment_${command}`, args });
    expect(trace).toEqual([[method, ...methodArgs]]);
  });

  it("rejects invalid enrollment requests without network calls", async () => {
    const trace: unknown[] = [];
    const network = new Proxy({}, {
      get: (_target, name: string) => async (...args: unknown[]) => {
        trace.push([name, ...args]);
      },
    }) as import("./host.js").BrowserNetwork;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => new FakeSession(), network });
    const enrollment = (request: RpcRequest) =>
      (host as unknown as { enrollment(request: RpcRequest): Promise<unknown> }).enrollment(request);
    for (const [command, args] of [
      ["enrollment_unknown", {}],
      ["enrollment_create_owner", {}],
      ["enrollment_set_hosted_csrf", {}],
      ["enrollment_discover", { waitingOnly: "true" }],
    ] as Array<[string, Record<string, unknown>]>) {
      trace.length = 0;
      expect(await enrollment({ id: 2, command, args })).toMatchObject({ id: 2, ok: false, error: { code: "invalid-request" } });
      expect(trace).toEqual([]);
    }
  });

  it("keeps the focused context over a later unfocused port and chooses the latest focused context", async () => {
    let now = 10_000;
    vi.spyOn(Date, "now").mockImplementation(() => now);
    const session = new BannerLedgerSession();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, notification: { available: false, permission: "denied", show: () => undefined } });
    const focusedA = port();
    const unfocusedB = port();
    await host.attach(focusedA);
    await host.attach(unfocusedB);

    focusedA.emit({ id: 1, command: "set_notification_context", args: { view: "conversations", conversationId: "a", notificationPermission: "granted", focused: true } });
    await eventually(() => response(focusedA, 1) !== undefined);
    unfocusedB.emit({ id: 2, command: "set_notification_context", args: { view: "conversations", conversationId: "b", notificationPermission: "granted", focused: false } });
    await eventually(() => response(unfocusedB, 2) !== undefined);
    await new Promise(resolve => setTimeout(resolve, 0));
    session.candidates.push(ledgerCandidate("for-a", now, "a"));
    unfocusedB.emit({ id: 3, command: "set_notification_context", args: { view: "conversations", conversationId: "b", notificationPermission: "granted", focused: false } });
    await eventually(() => session.candidates.length === 0);
    expect(bannerCount(unfocusedB)).toBe(0);
    expect(bannerCount(focusedA)).toBe(0);

    unfocusedB.emit({ id: 4, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: true } });
    await eventually(() => response(unfocusedB, 4) !== undefined);
    await new Promise(resolve => setTimeout(resolve, 0));
    session.candidates.push(ledgerCandidate("latest-focused", now));
    unfocusedB.emit({ id: 5, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: true } });
    await eventually(() => bannerCount(unfocusedB) === 1);
    expect(bannerCount(focusedA)).toBe(0);
  });

  it("stale-suppresses disconnected recipients to free a full ledger without replaying them", async () => {
    let now = 10_000;
    vi.spyOn(Date, "now").mockImplementation(() => now);
    const session = new BannerLedgerSession();
    session.candidates = [
      ...Array.from({ length: 20 }, (_, index) => ledgerCandidate(`candidate-${index + 1}`, now)),
      ledgerCandidate("candidate-21", now + 2 * 60 * 1000 + 1),
    ];
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, notification: { available: false, permission: "denied", show: () => undefined } });
    const recipient = port();
    const survivor = port();
    await host.attach(recipient);
    await host.attach(survivor);
    recipient.emit({ id: 1, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: true } });
    await eventually(() => bannerCount(recipient) === 20);
    survivor.emit({ id: 2, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: false } });
    recipient.emit({ id: 3, command: "disconnect", args: {} });
    await eventually(() => recipient.closed);
    expect(bannerCount(survivor)).toBe(0);
    recipient.emit({ id: 4, command: "display_ack", args: { ids: ["candidate-1"] } });
    survivor.emit({ id: 5, command: "display_failed", args: { ids: ["candidate-1"] } });
    await eventually(() => response(survivor, 5) !== undefined);
    expect(response(recipient, 4)).toBeUndefined();
    expect(response(survivor, 5)).toEqual(expect.objectContaining({ ok: false }));

    now += 2 * 60 * 1000 + 1;
    survivor.emit({ id: 6, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: false } });
    await eventually(() => session.candidates.length === 1);
    survivor.emit({ id: 7, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: false } });
    await eventually(() => bannerCount(survivor) === 1);
    expect(session.candidates).toEqual([expect.objectContaining({ id: "candidate-21" })]);
  });

  it("keeps another recipient's outstanding banner through a different port disconnect", async () => {
    const session = new BannerLedgerSession();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, notification: { available: false, permission: "denied", show: () => undefined } });
    const survivor = port();
    const disconnecting = port();
    await host.attach(survivor);
    await host.attach(disconnecting);

    survivor.emit({ id: 1, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: true } });
    await eventually(() => response(survivor, 1) !== undefined);
    await new Promise(resolve => setTimeout(resolve, 0));
    session.candidates.push(ledgerCandidate("survivor-candidate", Date.now()));
    survivor.emit({ id: 2, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: true } });
    await eventually(() => bannerCount(survivor) === 1);

    disconnecting.emit({ id: 3, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: true } });
    await eventually(() => response(disconnecting, 3) !== undefined);
    await new Promise(resolve => setTimeout(resolve, 0));
    session.candidates.push(ledgerCandidate("disconnecting-candidate", Date.now()));
    disconnecting.emit({ id: 4, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: true } });
    await eventually(() => bannerCount(disconnecting) === 1);
    disconnecting.emit({ id: 5, command: "disconnect", args: {} });
    await eventually(() => disconnecting.closed);
    expect(bannerCount(survivor)).toBe(1);

    survivor.emit({ id: 6, command: "display_ack", args: { ids: ["survivor-candidate"] } });
    await eventually(() => response(survivor, 6) !== undefined);
    expect(response(survivor, 6)).toEqual({ id: 6, ok: true, value: undefined });
    expect(session.candidates).not.toContainEqual(expect.objectContaining({ id: "survivor-candidate" }));
    expect(session.candidates).toContainEqual(expect.objectContaining({ id: "disconnecting-candidate" }));
  });

  it("does not suppress a direct banner for a conversation whose focused port disconnected", async () => {
    const session = new BannerLedgerSession();
    const shown: Array<{ title: string; body: string; tag: string }> = [];
    let changed: (() => void) | undefined;
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } },
      network: { start: async () => undefined, stop: async () => undefined, subscribeChanges: (listener: () => void) => { changed = listener; return () => undefined; } } as unknown as import("./host.js").BrowserNetwork,
    });
    const focused = port();
    await host.attach(focused);
    focused.emit({ id: 1, command: "set_notification_context", args: { view: "conversations", conversationId: "a", notificationPermission: "granted", focused: true } });
    await eventually(() => response(focused, 1) !== undefined);
    focused.emit({ id: 2, command: "disconnect", args: {} });
    await eventually(() => focused.closed);

    session.candidates.push(ledgerCandidate("for-a", Date.now(), "a"));
    changed?.();
    await eventually(() => shown.length === 1);
    expect(shown).toEqual([expect.objectContaining({ tag: "peppy-for-a" })]);
    await eventually(() => session.candidates.length === 0);
  });

  it("drains held banners when scheduler progress catches up", async () => {
    const session = new BannerLedgerSession();
    session.candidates = [ledgerCandidate("candidate-1", Date.now())];
    let progress = { phase: "receiving" as const, receivedThrough: "10", processedThrough: "10", targetHighWater: "10" };
    let replayPageInFlight = true;
    let changed: (() => void) | undefined;
    const shown: unknown[] = [];
    const syncProgress = vi.fn(() => progress);
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } },
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        syncProgress,
        replayPageInFlight: () => replayPageInFlight,
        subscribeChanges: (listener: () => void) => { changed = listener; return () => undefined; },
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();

    await host.attach(attached);
    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings" } });
    await eventually(() => syncProgress.mock.calls.length > 0);
    expect(shown).toEqual([]);
    expect(session.calls).not.toContainEqual(expect.objectContaining({ command: "ack_banner_candidates" }));

    replayPageInFlight = false;
    changed?.();

    await eventually(() => shown.length === 1);
    expect(session.calls).toContainEqual(expect.objectContaining({ command: "ack_banner_candidates" }));
  });

  it.each([
    ["unknown target", { phase: "current" as const, receivedThrough: "0", processedThrough: "0" }],
    ["equal cursors", { phase: "receiving" as const, receivedThrough: "10", processedThrough: "10", targetHighWater: "10" }],
    ["malformed cursors", { phase: "receiving" as const, receivedThrough: "not-a-cursor", processedThrough: "0", targetHighWater: "10" }],
  ])("does not hold banners with %s", async (_description, progress) => {
    const session = new BannerLedgerSession();
    session.candidates = [ledgerCandidate("candidate-1", Date.now())];
    const shown: unknown[] = [];
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } },
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        syncProgress: () => progress,
        replayPageInFlight: () => false,
      } as unknown as import("./host.js").BrowserNetwork,
    });

    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings" } });

    await eventually(() => shown.length === 1);
  });

  it("releases held banners when a failed poll clears the replay-page hold", async () => {
    const session = new BannerLedgerSession();
    session.candidates = [ledgerCandidate("candidate-1", Date.now())];
    let replayPageInFlight = true;
    let changed: (() => void) | undefined;
    const shown: unknown[] = [];
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } },
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        syncProgress: () => ({ phase: "receiving", receivedThrough: "10", processedThrough: "10", targetHighWater: "10" }),
        replayPageInFlight: () => replayPageInFlight,
        subscribeChanges: (listener: () => void) => { changed = listener; return () => undefined; },
      } as unknown as import("./host.js").BrowserNetwork,
    });

    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings" } });
    replayPageInFlight = false;
    changed?.();

    await eventually(() => shown.length === 1);
  });

  it("releases held banners when boot resets stale sync progress", async () => {
    const session = new BannerLedgerSession();
    session.candidates = [ledgerCandidate("candidate-1", Date.now())];
    let progress: { phase: "receiving"; receivedThrough: string; processedThrough: string; targetHighWater: string } | undefined = {
      phase: "receiving", receivedThrough: "0", processedThrough: "0", targetHighWater: "10",
    };
    let replayPageInFlight = true;
    let changed: (() => void) | undefined;
    const shown: unknown[] = [];
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } },
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        syncProgress: () => progress,
        replayPageInFlight: () => replayPageInFlight,
        subscribeChanges: (listener: () => void) => { changed = listener; return () => undefined; },
      } as unknown as import("./host.js").BrowserNetwork,
    });

    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings" } });
    progress = undefined;
    replayPageInFlight = false;
    changed?.();

    await eventually(() => shown.length === 1);
  });

  it("retries a failed durable display acknowledgement without reposting and retires its result authorization", async () => {
    const session = new BannerLedgerSession();
    session.candidates = [ledgerCandidate("candidate-1", Date.now())];
    session.failedAcknowledgements = 1;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, notification: { available: false, permission: "denied", show: () => undefined } });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
    await eventually(() => bannerCount(attached) === 1);
    attached.emit({ id: 2, command: "display_ack", args: { ids: ["candidate-1"] } });
    await eventually(() => response(attached, 2) !== undefined);
    expect(response(attached, 2)).toEqual(expect.objectContaining({ ok: false }));
    attached.emit({ id: 3, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
    await eventually(() => session.candidates.length === 0);
    expect(bannerCount(attached)).toBe(1);
    attached.emit({ id: 4, command: "display_ack", args: { ids: ["candidate-1"] } });
    await eventually(() => response(attached, 4) !== undefined);
    expect(response(attached, 4)).toEqual(expect.objectContaining({ ok: false }));
  });

  it("retires stale display result authorization across repeated ledger batches", async () => {
    let now = 10_000;
    vi.spyOn(Date, "now").mockImplementation(() => now);
    const session = new BannerLedgerSession();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, notification: { available: false, permission: "denied", show: () => undefined } });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
    await eventually(() => response(attached, 1) !== undefined);
    await new Promise(resolve => setTimeout(resolve, 0));
    for (const batch of [1, 2]) {
      session.candidates = Array.from({ length: 20 }, (_, index) => ledgerCandidate(`batch-${batch}-${index}`, now));
      attached.emit({ id: batch + 1, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
      await eventually(() => bannerCount(attached) === batch * 20);
      now += 2 * 60 * 1000 + 1;
      attached.emit({ id: batch + 10, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
      await eventually(() => session.candidates.length === 0);
      attached.emit({ id: batch + 20, command: "display_ack", args: { ids: [`batch-${batch}-0`] } });
      await eventually(() => response(attached, batch + 20) !== undefined);
      expect(response(attached, batch + 20)).toEqual(expect.objectContaining({ ok: false }));
    }
  });

  it("drops non-boolean notification persistence interaction flags", async () => {
    const session = new FakeSession();
    session.query = async command => {
      if (command === "pending_banner_candidates") return [{ id: "candidate-1", kind: "message", conversationId: "conversation-1", title: "Private", body: "Private", createdAt: Date.now() }];
      if (command === "notification_preferences") return { messageBanners: true, mirroredBanners: true, preview: "full" };
      return {};
    };
    const shown: Array<Record<string, unknown>> = [];
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } },
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings", requireInteraction: "yes" } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));

    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: undefined });
    await eventually(() => shown.length === 1);
    expect(shown[0]).not.toHaveProperty("requireInteraction");

    attached.emit({ id: 2, command: "set_notification_context", args: { view: "settings", requireInteraction: true } });
    await eventually(() => shown.length === 2);
    expect(shown[1]).toMatchObject({ requireInteraction: true });
  });

  it("accepts acknowledgements only from the original forwarded recipient after focus changes", async () => {
    const session = new FakeSession();
    session.query = async command => {
      if (command === "pending_banner_candidates") return [{ id: "candidate-1", kind: "message", title: "Private", body: "Private", createdAt: Date.now() }];
      if (command === "notification_preferences") return { messageBanners: true, mirroredBanners: true, preview: "full" };
      return {};
    };
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      notification: { available: false, permission: "denied", show: () => undefined },
    });
    const first = port();
    const second = port();
    await host.attach(first);
    await host.attach(second);

    first.emit({ id: 1, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: true } });
    await eventually(() => first.messages.some(message => typeof message === "object" && message !== null && "event" in message && message.event === "banner"));
    second.emit({ id: 2, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted", focused: true } });
    await eventually(() => second.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));

    second.emit({ id: 3, command: "display_ack", args: { ids: ["candidate-1"] } });
    await eventually(() => second.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 3));
    expect(second.messages).toContainEqual(expect.objectContaining({ id: 3, ok: false }));

    first.emit({ id: 4, command: "display_ack", args: { ids: ["candidate-1"] } });
    await eventually(() => session.calls.some(call => call.command === "ack_banner_candidates"));
    await eventually(() => first.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 4));
    expect(first.messages).toContainEqual({ id: 4, ok: true, value: undefined });
  });

  it("retries an explicit renderer failure only on a later presentation drain", async () => {
    const session = new FakeSession();
    session.query = async command => {
      if (command === "pending_banner_candidates") return [{ id: "candidate-1", kind: "message", title: "Private", body: "Private", createdAt: Date.now() }];
      if (command === "notification_preferences") return { messageBanners: true, mirroredBanners: true, preview: "full" };
      return {};
    };
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      notification: { available: false, permission: "denied", show: () => undefined },
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
    await eventually(() => attached.messages.filter(message => typeof message === "object" && message !== null && "event" in message && message.event === "banner").length === 1);
    attached.emit({ id: 2, command: "display_failed", args: { ids: ["candidate-1"] } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));
    expect(attached.messages.filter(message => typeof message === "object" && message !== null && "event" in message && message.event === "banner")).toHaveLength(1);

    attached.emit({ id: 3, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
    await eventually(() => attached.messages.filter(message => typeof message === "object" && message !== null && "event" in message && message.event === "banner").length === 2);
    expect(session.calls).not.toContainEqual(expect.objectContaining({ command: "ack_banner_candidates" }));
  });

  it("invalidates presentation before lock cleanup finishes", async () => {
    const session = new FakeSession();
    let releaseCandidates!: () => void;
    const candidates = new Promise<void>(resolve => { releaseCandidates = resolve; });
    const cleanup = deferred();
    const shown: unknown[] = [];
    session.query = async command => {
      if (command === "pending_banner_candidates") {
        await candidates;
        return [{ id: "candidate-1", kind: "message", title: "Private", body: "Private", createdAt: Date.now() }];
      }
      if (command === "notification_preferences") return { messageBanners: true, mirroredBanners: true, preview: "full" };
      return {};
    };
    session.clearRememberedUnlock = async () => cleanup.promise;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } } });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings" } });
    attached.emit({ id: 2, command: "lock_sync", args: {} });
    releaseCandidates();
    await new Promise(resolve => setTimeout(resolve, 0));

    expect(shown).toEqual([]);
    expect(session.calls).not.toContainEqual(expect.objectContaining({ command: "ack_banner_candidates" }));
    attached.emit({ id: 3, command: "set_notification_context", args: { view: "settings" } });
    expect(attached.messages).not.toContainEqual(expect.objectContaining({ id: 3, ok: true }));
    cleanup.release();
  });

  it("does not drain presentation from network changes while lock shutdown awaits cleanup or stop", async () => {
    const session = new FakeSession();
    const cleanup = deferred();
    const networkStop = deferred();
    let changed: (() => void) | undefined;
    let pending = false;
    const shown: unknown[] = [];
    session.query = async command => {
      if (command === "pending_banner_candidates") return pending ? [{ id: "candidate-1", kind: "message", title: "Private", body: "Private", createdAt: Date.now() }] : [];
      if (command === "notification_preferences") return { messageBanners: true, mirroredBanners: true, preview: "full" };
      return {};
    };
    session.clearRememberedUnlock = async () => cleanup.promise;
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } },
      network: { start: async () => undefined, stop: async () => networkStop.promise, subscribeChanges: (listener: () => void) => { changed = listener; return () => undefined; } } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "set_notification_context", args: { view: "settings" } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));

    pending = true;
    attached.emit({ id: 2, command: "lock_sync", args: {} });
    changed?.();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(shown).toEqual([]);
    cleanup.release();
    await new Promise(resolve => setTimeout(resolve, 0));
    changed?.();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(shown).toEqual([]);
    expect(session.calls).not.toContainEqual(expect.objectContaining({ command: "ack_banner_candidates" }));
    networkStop.release();
  });

  it("authorizes bounded structured notification IDs for their assigned recipient", async () => {
    const target = { sourceDeviceId: "device", notificationKey: "n".repeat(200), lifetime: "lifetime" };
    const id = JSON.stringify(target);
    expect(id.length).toBeGreaterThan(128);
    const session = new FakeSession();
    session.query = async command => {
      if (command === "pending_banner_candidates") return [{ id, kind: "notification", notificationTarget: target, title: "Private", body: "Private", createdAt: Date.now() }];
      if (command === "notification_preferences") return { messageBanners: true, mirroredBanners: true, preview: "full" };
      return {};
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, notification: { available: false, permission: "denied", show: () => undefined } });
    const assigned = port();
    const forged = port();
    await host.attach(assigned);
    await host.attach(forged);
    assigned.emit({ id: 1, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
    await eventually(() => assigned.messages.some(message => typeof message === "object" && message !== null && "event" in message && message.event === "banner"));

    forged.emit({ id: 2, command: "display_failed", args: { ids: [id] } });
    await eventually(() => forged.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));
    expect(forged.messages).toContainEqual(expect.objectContaining({ id: 2, ok: false }));

    assigned.emit({ id: 3, command: "display_ack", args: { ids: [id] } });
    await eventually(() => assigned.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 3));
    expect(assigned.messages).toContainEqual({ id: 3, ok: true, value: undefined });
  });

  it("retries a valid long structured ID only after its recipient reports display failure", async () => {
    const target = { sourceDeviceId: "device", notificationKey: "n".repeat(200), lifetime: "lifetime" };
    const id = JSON.stringify(target);
    const session = new BannerLedgerSession();
    session.candidates = [{ ...ledgerCandidate(id, Date.now()), id, kind: "notification", notificationTarget: target }];
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, notification: { available: false, permission: "denied", show: () => undefined } });
    const recipient = port();
    const forged = port();
    await host.attach(recipient);
    await host.attach(forged);
    recipient.emit({ id: 1, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
    await eventually(() => bannerCount(recipient) === 1);

    forged.emit({ id: 2, command: "display_failed", args: { ids: [id] } });
    recipient.emit({ id: 3, command: "display_failed", args: { ids: ["x".repeat(129)] } });
    recipient.emit({ id: 4, command: "display_failed", args: { ids: [JSON.stringify({ ...target, notificationKey: "n".repeat(513) })] } });
    await eventually(() => response(forged, 2) !== undefined && response(recipient, 3) !== undefined && response(recipient, 4) !== undefined);
    expect(response(forged, 2)).toEqual(expect.objectContaining({ ok: false }));
    expect(response(recipient, 3)).toEqual(expect.objectContaining({ ok: false }));
    expect(response(recipient, 4)).toEqual(expect.objectContaining({ ok: false }));
    expect(bannerCount(recipient)).toBe(1);

    recipient.emit({ id: 5, command: "display_failed", args: { ids: [id] } });
    await eventually(() => response(recipient, 5) !== undefined);
    expect(response(recipient, 5)).toEqual({ id: 5, ok: true, value: undefined });
    expect(bannerCount(recipient)).toBe(1);
    recipient.emit({ id: 6, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
    await eventually(() => bannerCount(recipient) === 2);
  });

  it("constructs worker recovery against the app origin when the logical API origin differs", async () => {
    const origins = { logicalOrigin: "https://api.peppy.pro", fetchBase: "https://app.peppy.pro" };
    const recovery = browserRememberedUnlock(origins.fetchBase);

    expect(recovery).toBeInstanceOf(RememberedUnlock);
    expect((recovery as unknown as { origin: string }).origin).toBe(origins.fetchBase);
  });

  it.each([
    ["enrollment_revoke_invite", "inviteId"],
    ["enrollment_approve_vault_request", "requestId"],
    ["enrollment_deny_vault_request", "requestId"],
  ] as const)("rejects malformed %s identifiers without mutating or broadcasting", async (command, identifier) => {
    const mutation = vi.fn(async () => undefined);
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => new FakeSession(),
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        enrollmentRevokeInvite: mutation,
        enrollmentApproveVaultRequest: mutation,
        enrollmentDenyVaultRequest: mutation,
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const client = port();
    await host.attach(client);
    client.messages.length = 0;

    for (const [index, value] of [undefined, null, false, 1].entries()) {
      const id = index + 1;
      client.emit({ id, command, args: value === undefined ? {} : { [identifier]: value } });
      await eventually(() => response(client, id) !== undefined);
      expect(response(client, id)).toMatchObject({ ok: false, error: { code: "invalid-request" } });
    }

    expect(mutation).not.toHaveBeenCalled();
    expect(client.messages).not.toContainEqual({ event: "changed" });
  });

  it.each([
    ["invite_limit", 409, "invite_limit", "enrollment_create_invite"],
    ["request_not_pending", 409, "request_not_pending", "enrollment_deny_vault_request"],
    ["invalid_session", 401, "http-401", "enrollment_approve_vault_request"],
    ["admin_required", 403, "http-403", "enrollment_approve_vault_request"],
  ] as const)("maps the real family HTTP %s response to %s", async (serverCode, status, expectedCode, command) => {
    const enrollment = familyEnrollment(new Response(JSON.stringify({ code: serverCode }), { status, headers: { "content-type": "application/json" } }));
    const host = familyHost(enrollment);
    const client = port();
    await host.attach(client);
    client.messages.length = 0;

    client.emit({ id: 1, command, args: command === "enrollment_create_invite" ? {} : { requestId: "request-1" } });
    await eventually(() => response(client, 1) !== undefined);

    expect(response(client, 1)).toMatchObject({ id: 1, ok: false, error: { code: expectedCode } });
  });

  it("keeps successful family RPC results and sanitizes unknown server codes", async () => {
    const successHost = familyHost(familyEnrollment(new Response(JSON.stringify({ invite_id: "invite-1", invite_token: "token", expires_in_seconds: 300 }), { headers: { "content-type": "application/json" } })));
    const successClient = port();
    await successHost.attach(successClient);
    successClient.messages.length = 0;
    successClient.emit({ id: 1, command: "enrollment_create_invite", args: {} });
    await eventually(() => response(successClient, 1) !== undefined);
    expect(response(successClient, 1)).toEqual({ id: 1, ok: true, value: { inviteId: "invite-1", inviteLink: "https://peppy.test/#invite=token", expiresInSeconds: 300 } });

    const unknownHost = familyHost(familyEnrollment(new Response(JSON.stringify({ code: "unexpected_server_detail" }), { status: 409, headers: { "content-type": "application/json" } })));
    const unknownClient = port();
    await unknownHost.attach(unknownClient);
    unknownClient.messages.length = 0;
    unknownClient.emit({ id: 2, command: "enrollment_create_invite", args: {} });
    await eventually(() => response(unknownClient, 2) !== undefined);
    expect(response(unknownClient, 2)).toMatchObject({ id: 2, ok: false, error: { code: "unavailable" } });
  });

  it("accepts canonical opaque MCP authorization IDs and rejects unsafe path values", async () => {
    const authorizationIds = [..."AEIMQUYcgkosw048"].map(finalCharacter => `${"A".repeat(42)}${finalCharacter}`);
    const authorization = vi.fn(async (id: string) => ({ id }));
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => new FakeSession(),
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        mcpAuthorization: authorization,
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    for (const [index, authorizationId] of authorizationIds.entries()) {
      attached.emit({ id: index + 1, command: "mcp_authorization", args: { id: authorizationId } });
    }
    await eventually(() => authorization.mock.calls.length === authorizationIds.length);
    expect(authorization.mock.calls.map(([id]) => id)).toEqual(authorizationIds);

    attached.emit({ id: 17, command: "mcp_authorization", args: { id: `${"A".repeat(42)}.` } });
    await eventually(() => attached.messages.some(message => (message as { id?: number }).id === 17));
    expect(authorization).toHaveBeenCalledTimes(16);
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 17, ok: false }));
  });

  it.each(["locked", "unenrolled"] as const)("does not start networking for a %s boot", async phase => {
    const session = new FakeSession();
    session.phase = phase;
    const start = vi.fn(async () => undefined);
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork });

    await host.attach(port());

    expect(start).not.toHaveBeenCalled();
  });

  it("does not admit renderer producers before retention negotiation completes", async () => {
    const session = new FakeSession();
    const gate = deferred();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start: () => gate.promise, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    const pending = host.attach(attached);

    await Promise.resolve();
    expect(attached.messages).not.toContainEqual({ event: "ready", version: 1 });
    expect(attached.onmessage).toBeNull();
    gate.release();
    await pending;
    expect(attached.messages).toContainEqual({ event: "ready", version: 1 });
  });

  it("starts networking once for an already-ready recovered boot", async () => {
    const session = new FakeSession();
    const start = vi.fn(async () => undefined);
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork });

    await Promise.all([host.attach(port()), host.attach(port())]);

    expect(start).toHaveBeenCalledTimes(1);
  });

  it("releases a failed owner and retries startup with a newly acquired owner", async () => {
    const start = vi.fn()
      .mockRejectedValueOnce(new TransportError("offline"))
      .mockResolvedValueOnce(true);
    const boot = vi.fn(async () => new FakeSession());
    const host = new BrowserWorkerHost({ locks: locks(), boot, network: { start, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork });
    const failedPort = port();
    await host.attach(failedPort);
    expect(failedPort.closed).toBe(true);

    const retryPort = port();
    await host.attach(retryPort);
    expect(retryPort.messages).toContainEqual({ event: "ready", version: 1 });
    expect(boot).toHaveBeenCalledTimes(2);
    expect(start).toHaveBeenCalledTimes(2);
  });

  it("gates special attachment producers during the unlock negotiation window", async () => {
    const session = new FakeSession();
    session.phase = "locked";
    session.unlock = async () => { session.phase = "ready"; };
    const gate = deferred();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start: () => gate.promise, stop: async () => undefined, producerReady: () => false } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "unlock", args: { passphrase: "secret" } });
    await vi.waitFor(() => expect(session.phase).toBe("ready"));
    attached.emit({ id: 2, command: "prepare_attachment", args: { bytes: new ArrayBuffer(1), displayName: "a", mediaType: "image/png" } });
    attached.emit({ id: 3, command: "publish_attachment", args: { id: "00000000-0000-0000-0000-000000000001", confirmed: true } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 3));

    expect(attached.messages).toContainEqual({ id: 2, ok: false, error: expect.objectContaining({ code: "unavailable" }) });
    expect(attached.messages).toContainEqual({ id: 3, ok: false, error: expect.objectContaining({ code: "unavailable" }) });
    expect(session.calls.filter(call => !["pending_banner_candidates", "notification_preferences"].includes(call.command))).toEqual([]);
    gate.release();
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
  });

  it("broadcasts unlock before waiting for remember and caps the reply wait", async () => {
    const session = new FakeSession();
    session.phase = "locked";
    const never = new Promise<import("./remembered-unlock.js").BrowserUnlockResult>(() => {});
    const rememberSession = Object.assign(session, { getRememberOutcome: () => never });
    const start = vi.fn(async () => undefined);
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => rememberSession, network: { start, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);
    let expire!: () => void;
    const realTimeout = globalThis.setTimeout;
    vi.spyOn(globalThis, "setTimeout").mockImplementation(((callback: TimerHandler, delay?: number, ...args: unknown[]) => {
      if (delay === 5_000) { expire = callback as () => void; return 0 as unknown as ReturnType<typeof setTimeout>; }
      return realTimeout(callback, delay, ...args);
    }) as typeof setTimeout);
    attached.emit({ id: 1, command: "unlock", args: { passphrase: "secret", remember: true } });
    await eventually(() => !!expire && start.mock.calls.length === 1);
    expect(attached.messages).toContainEqual({ event: "changed" });
    expect(response(attached, 1)).toBeUndefined();
    expire();
    await eventually(() => response(attached, 1) !== undefined);
    expect(response(attached, 1)).toStrictEqual({ id: 1, ok: true, value: { remember: "failed" } });
    await host.stop();
  });

  it("accepts a second tab unlock when no epoch is pending", async () => {
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => new FakeSession() });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "unlock", args: { passphrase: "secret", remember: true } });
    await eventually(() => response(attached, 1) !== undefined);
    expect(response(attached, 1)).toStrictEqual({ id: 1, ok: true, value: { remember: "skipped" } });
    await host.stop();
  });

  it.each([
    ["missing outcome", true, undefined, "failed"],
    ["saved outcome", true, { remember: "saved" as const }, "saved"],
    ["not requested", false, undefined, "skipped"],
  ])("normalizes unlock reply for %s", async (_label, remember, outcome, expected) => {
    const session = new FakeSession();
    session.phase = "locked";
    if (outcome) Object.assign(session, { getRememberOutcome: async () => outcome });
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "unlock", args: { passphrase: "secret", remember } });
    await eventually(() => response(attached, 1) !== undefined);
    expect(response(attached, 1)).toStrictEqual({ id: 1, ok: true, value: { remember: expected } });
    await host.stop();
  });

  it("starts the remember deadline before slow network startup settles", async () => {
    const session = new FakeSession();
    session.phase = "locked";
    const networkGate = deferred();
    const result = createDeferred<import("./remembered-unlock.js").BrowserUnlockResult>();
    const cancel = vi.fn(() => result.resolve({ remember: "failed" }));
    Object.assign(session, { getRememberOutcome: () => result.promise, cancelRememberOutcome: cancel });
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start: () => networkGate.promise, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);
    let expire!: () => void;
    const realTimeout = globalThis.setTimeout;
    vi.spyOn(globalThis, "setTimeout").mockImplementation(((callback: TimerHandler, delay?: number, ...args: unknown[]) => {
      if (delay === 5_000) { expire = callback as () => void; return 0 as unknown as ReturnType<typeof setTimeout>; }
      return realTimeout(callback, delay, ...args);
    }) as typeof setTimeout);
    attached.emit({ id: 1, command: "unlock", args: { passphrase: "secret", remember: true } });
    await eventually(() => !!expire);
    expire();
    expect(cancel).toHaveBeenCalledOnce();
    expect(response(attached, 1)).toBeUndefined();
    networkGate.release();
    await eventually(() => response(attached, 1) !== undefined);
    expect(response(attached, 1)).toStrictEqual({ id: 1, ok: true, value: { remember: "failed" } });
    await host.stop();
  });

  it("cancels a real pending remember write at the host deadline", async () => {
    const session = new FakeSession();
    session.phase = "locked";
    let release!: (value: ArrayBuffer) => void;
    const gate = new Promise<ArrayBuffer>(resolve => { release = resolve; });
    const digest = crypto.subtle.digest.bind(crypto.subtle);
    const vault = "33333333-3333-7333-8333-333333333333";
    const identity = JSON.stringify({ metadata: { vaultId: vault } });
    vi.spyOn(crypto.subtle, "digest").mockImplementationOnce(() => gate);
    const cache = new RememberedUnlock(`host-${crypto.randomUUID()}`, { origin: "https://peppy.test", crypto });
    const controller = new AbortController();
    let pending!: ReturnType<typeof cache.remember>;
    session.unlock = async phrase => { session.phase = "ready"; pending = cache.remember(identity, phrase, controller.signal); };
    Object.assign(session, { getRememberOutcome: () => pending, cancelRememberOutcome: () => controller.abort() });
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    let expire!: () => void;
    const realTimeout = globalThis.setTimeout;
    vi.spyOn(globalThis, "setTimeout").mockImplementation(((callback: TimerHandler, delay?: number, ...args: unknown[]) => {
      if (delay === 5_000) { expire = callback as () => void; return 0 as unknown as ReturnType<typeof setTimeout>; }
      return realTimeout(callback, delay, ...args);
    }) as typeof setTimeout);
    attached.emit({ id: 1, command: "unlock", args: { passphrase: "secret", remember: true } });
    await eventually(() => !!expire);
    expire();
    await eventually(() => response(attached, 1) !== undefined);
    expect(response(attached, 1)).toStrictEqual({ id: 1, ok: true, value: { remember: "failed" } });
    release(await digest("SHA-256", new TextEncoder().encode(identity)));
    await expect(cache.recover(identity)).resolves.toBeUndefined();
    await host.stop();
  });

  it("broadcasts after a rejected manual unlock releases the guard", async () => {
    const session = new FakeSession();
    session.phase = "locked";
    session.unlock = async () => { throw new CoreRejectedError("unlock-failed"); };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const first = port();
    const second = port();
    await host.attach(first);
    await host.attach(second);
    first.emit({ id: 1, command: "unlock", args: { passphrase: "wrong" } });
    await eventually(() => response(first, 1) !== undefined);
    expect(response(first, 1)).toMatchObject({ ok: false, error: { code: "unlock-failed" } });
    expect(second.messages).toContainEqual({ event: "changed" });
    expect(session.phase).toBe("locked");
    await host.stop();
  });

  it("returns skipped after unlocking a pending epoch", async () => {
    const unlockNewEpoch = vi.fn(async () => undefined);
    const network = { start: async () => undefined, stop: async () => undefined, epochStatus: () => "needs-unlock", unlockNewEpoch } as unknown as import("./host.js").BrowserNetwork;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => new FakeSession(), network });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "unlock", args: { passphrase: "secret" } });
    await eventually(() => response(attached, 1) !== undefined);
    expect(unlockNewEpoch).toHaveBeenCalledWith("secret");
    expect(response(attached, 1)).toEqual({ id: 1, ok: true, value: { remember: "skipped" } });
    await host.stop();
  });

  it("keeps offline-safe mutations available while retention negotiation is unresolved", async () => {
    const session = new FakeSession();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: { start: async () => false, stop: async () => undefined, producerReady: () => false } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "save_draft", args: { input: { text: "offline" } } });
    attached.emit({ id: 2, command: "mark_read_batch", args: { conversationId: "c", throughSequence: "1" } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));

    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 1, ok: true }));
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 2, ok: true }));
    expect(session.calls).toContainEqual(expect.objectContaining({ command: "save_draft", mutation: true }));
    expect(session.calls).toContainEqual(expect.objectContaining({ command: "mark_read_batch", mutation: true }));
  });

  it("prompts draft sync after each successful draft save", async () => {
    const session = new FakeSession();
    const draftSaved = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: { start: async () => true, stop: async () => undefined, draftSaved } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "save_draft", args: { input: { text: "first" } } });
    attached.emit({ id: 2, command: "save_draft", args: { input: { text: "second" } } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));

    expect(draftSaved).toHaveBeenCalledTimes(2);
  });

  it("flushes a pending draft prompt on the lifecycle RPC", async () => {
    const session = new FakeSession();
    const flushDraftSync = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: { start: async () => true, stop: async () => undefined, flushDraftSync } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "flush_draft_sync", args: {} });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));

    expect(flushDraftSync).toHaveBeenCalledOnce();
  });

  it("responds and stops cleanly when unlock negotiation is revoked", async () => {
    const session = new FakeSession();
    session.phase = "locked";
    session.unlock = async () => { session.phase = "ready"; };
    const clearRememberedUnlock = vi.fn(async () => undefined);
    session.clearRememberedUnlock = clearRememberedUnlock;
    const stop = vi.fn(async () => undefined);
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start: async () => { throw new TransportError("revoked"); }, stop } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "unlock", args: { passphrase: "secret", remember: true } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));

    expect(attached.messages).toContainEqual({ id: 1, ok: false, error: expect.objectContaining({ code: "unavailable" }) });
    await eventually(() => attached.closed);
    expect(stop).toHaveBeenCalledTimes(1);
    expect(clearRememberedUnlock).toHaveBeenCalledOnce();
  });

  it("forgets remembered recovery when a ready enrollment activation is revoked", async () => {
    const session = new FakeSession();
    session.phase = "unenrolled";
    const clearRememberedUnlock = vi.fn(async () => undefined);
    session.clearRememberedUnlock = clearRememberedUnlock;
    const start = vi.fn().mockRejectedValueOnce(new TransportError("revoked"));
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: {
        start,
        stop: async () => undefined,
        enrollmentCreateOwner: async () => {
          session.phase = "ready";
          return { mode: "community" as const, stage: "ready" as const };
        },
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_create_owner", args: { passphrase: "phrase" } });

    await eventually(() => attached.closed);
    expect(attached.messages).toContainEqual({ id: 1, ok: false, error: expect.objectContaining({ code: "unavailable" }) });
    expect(clearRememberedUnlock).toHaveBeenCalledOnce();
  });

  it("clears recovery and releases a recovered owner when initial networking is revoked", async () => {
    const ownerLocks = locks();
    const session = new FakeSession();
    const clearRememberedUnlock = vi.fn(async () => undefined);
    session.clearRememberedUnlock = clearRememberedUnlock;
    const failedPort = port();
    const failed = new BrowserWorkerHost({
      locks: ownerLocks,
      boot: async () => session,
      network: { start: async () => { throw new TransportError("revoked"); }, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork,
    });

    await failed.attach(failedPort);

    expect(clearRememberedUnlock).toHaveBeenCalledOnce();
    expect(session.phase).toBe("closed");
    expect(failedPort.messages).toContainEqual({ id: -1, ok: false, error: expect.objectContaining({ code: "unavailable" }) });

    const retryPort = port();
    const retry = new BrowserWorkerHost({ locks: ownerLocks, boot: async () => new FakeSession(), network: { start: async () => undefined, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork });
    await retry.attach(retryPort);
    expect(retryPort.messages).toContainEqual({ event: "ready", version: 1 });
  });

  it("does not forward private worker commands", async () => {
    const session = new FakeSession();
    for (const command of ["_worker_transport_token", "_worker_enrollment_finish_owner", "_worker_attachment_retention_prepare", "_worker_attachment_retention_capability_request"]) {
      await expect(dispatchBrowserRpc(session, { id: 1, command, args: {} }))
        .resolves.toMatchObject({ ok: false, error: { code: "invalid-request" } });
    }
    expect(session.calls).toEqual([]);
  });

  it("serves attachment storage status through the ready host RPC without acknowledgement input", async () => {
    const session = new FakeSession();
    const attachmentRetentionStatus = vi.fn(async () => ({
      kind: "available" as const,
      scopeId: "scope-a",
      status: { usedBytes: 1, limitBytes: 2 },
    }));
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, attachmentRetentionStatus } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "attachment_retention_status", args: {} });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));

    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: expect.objectContaining({ kind: "available", scopeId: "scope-a" }) });
    expect(attachmentRetentionStatus).toHaveBeenCalledOnce();
  });

  it("passes remembered unlock only for an explicit true RPC argument", async () => {
    const session = new FakeSession();
    const unlock = vi.spyOn(session, "unlock");

    await expect(dispatchBrowserRpc(session, { id: 1, command: "unlock", args: { passphrase: "phrase" } })).resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "unlock", args: { passphrase: "phrase", remember: "true" } })).resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 3, command: "unlock", args: { passphrase: "phrase", remember: true } })).resolves.toMatchObject({ ok: true });

    expect(unlock).toHaveBeenNthCalledWith(1, "phrase", undefined, { remember: false });
    expect(unlock).toHaveBeenNthCalledWith(2, "phrase", undefined, { remember: false });
    expect(unlock).toHaveBeenNthCalledWith(3, "phrase", undefined, { remember: true });
  });

  it("keeps notification settings links native-only", async () => {
    const session = new FakeSession();
    await expect(dispatchBrowserRpc(session, { id: 1, command: "open_notification_settings", args: {} }))
      .resolves.toMatchObject({ ok: false, error: { code: "unsupported" } });
    expect(session.calls).toEqual([]);
  });

  it("keeps app lock retries native-only", async () => {
    const session = new FakeSession();

    await expect(dispatchBrowserRpc(session, { id: 1, command: "retry_app_lock_check", args: {} }))
      .resolves.toMatchObject({ ok: false, error: { code: "unsupported" } });
    expect(session.calls).toEqual([]);
  });

  it("keeps history attempts scoped to their owning port and makes status read-only", async () => {
    const session = new FakeSession();
    const attemptId = "018f2c5e-6a3b-7c4d-8e5f-0123456789ab";
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      session.generation += 1;
      return { attemptId, state: command === "cancel_history_search" ? "cancelled" : "catchingUp" };
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const first = port();
    const second = port();
    await Promise.all([host.attach(first), host.attach(second)]);

    first.emit({ id: 1, command: "start_history_search", args: { operationId: attemptId } });
    await eventually(() => first.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    second.emit({ id: 2, command: "cancel_history_search", args: { attemptId } });
    first.emit({ id: 3, command: "get_history_search", args: {} });
    await eventually(() => second.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2)
      && first.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 3));

    expect(second.messages).toContainEqual({ id: 2, ok: false, error: expect.objectContaining({ code: "invalid-request" }) });
    expect(session.calls).toContainEqual({ command: "get_history_search", args: { attemptId }, mutation: false });
    expect(session.calls.filter(call => call.command === "cancel_history_search")).toHaveLength(0);
  });

  it("rejects history renderer extras and never exposes worker-only proof commands", async () => {
    const session = new FakeSession();
    await expect(dispatchBrowserRpc(session, { id: 1, command: "_worker_history_search_work", args: {} }))
      .resolves.toMatchObject({ ok: false, error: { code: "invalid-request" } });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "_worker_draft_mark_push_attempt", args: {} }))
      .resolves.toMatchObject({ ok: false, error: { code: "invalid-request" } });
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 2, command: "start_history_search", args: { operationId: "018f2c5e-6a3b-7c4d-8e5f-0123456789ab", query: "private" } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));
    expect(session.calls).not.toContainEqual(expect.objectContaining({ command: "start_history_search" }));
  });

  it("allows one bounded deferred-media batch as a checkpointed mutation", async () => {
    const session = new FakeSession();
    const attachmentIds = [
      "00000000-0000-0000-0000-000000000001",
      "00000000-0000-0000-0000-000000000002",
    ];

    await expect(dispatchBrowserRpc(session, { id: 1, command: "media_sync_request", args: { attachmentIds } }))
      .resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "media_sync_request", args: { attachmentIds: [] } }))
      .resolves.toMatchObject({ ok: false, error: { code: "invalid-request" } });

    expect(session.calls).toEqual([
      { command: "media_sync_request", args: { attachmentIds }, mutation: true },
    ]);
  });

  it("routes conversation pinning through the checkpointed mutation allowlist", async () => {
    const session = new FakeSession();
    const args = { conversationId: "conversation", pinned: true };

    await expect(dispatchBrowserRpc(session, { id: 1, command: "set_conversation_pinned", args }))
      .resolves.toMatchObject({ ok: true });

    expect(session.calls).toEqual([{ command: "set_conversation_pinned", args, mutation: true }]);
  });

  it("routes conversation nickname changes through the checkpointed mutation allowlist", async () => {
    const session = new FakeSession();
    const setArgs = { conversationId: "conversation", nickname: "Mom" };
    const clearArgs = { conversationId: "conversation", nickname: null };

    await expect(dispatchBrowserRpc(session, { id: 1, command: "set_conversation_nickname", args: setArgs }))
      .resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "set_conversation_nickname", args: clearArgs }))
      .resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 3, command: "set_conversation_nickname", args: { conversationId: "conversation", nickname: "" } }))
      .resolves.toMatchObject({ ok: true });

    expect(session.calls).toEqual([
      { command: "set_conversation_nickname", args: setArgs, mutation: true },
      { command: "set_conversation_nickname", args: clearArgs, mutation: true },
      { command: "set_conversation_nickname", args: { conversationId: "conversation", nickname: "" }, mutation: true },
    ]);
  });

  it("routes conversation folder changes through the checkpointed mutation allowlist", async () => {
    const session = new FakeSession();
    const args = { conversationId: "conversation", folder: "archived" };

    await expect(dispatchBrowserRpc(session, { id: 1, command: "set_conversation_folder", args }))
      .resolves.toMatchObject({ ok: true });

    expect(session.calls).toEqual([{ command: "set_conversation_folder", args, mutation: true }]);
  });

  it("routes sender unblock requests through the checkpointed mutation allowlist", async () => {
    const session = new FakeSession();
    const args = { conversationId: "conversation" };

    await expect(dispatchBrowserRpc(session, { id: 1, command: "request_sender_unblock", args }))
      .resolves.toMatchObject({ ok: true });

    expect(session.calls).toEqual([{ command: "request_sender_unblock", args, mutation: true }]);
  });

  it("routes tone reset through the checkpointed mutation allowlist", async () => {
    const session = new FakeSession();
    const args = { seed: "contact:+15555550100", paletteIndex: null };

    await expect(dispatchBrowserRpc(session, { id: 1, command: "set_conversation_tone", args }))
      .resolves.toMatchObject({ ok: true });

    expect(session.calls).toEqual([{ command: "set_conversation_tone", args, mutation: true }]);
  });

  it("routes reactions and their dismissal through the checkpointed mutation allowlist", async () => {
    const session = new FakeSession();
    const messageId = "message-1";

    await expect(dispatchBrowserRpc(session, { id: 1, command: "react_to_message", args: { messageId, emoji: "👍" } }))
      .resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "react_to_message", args: { messageId, emoji: null } }))
      .resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 3, command: "dismiss_reaction_request", args: { requestId: "request-1" } }))
      .resolves.toMatchObject({ ok: true });

    expect(session.calls).toEqual([
      { command: "react_to_message", args: { messageId, emoji: "👍" }, mutation: true },
      { command: "react_to_message", args: { messageId, emoji: null }, mutation: true },
      { command: "dismiss_reaction_request", args: { requestId: "request-1" }, mutation: true },
    ]);
  });

  it("routes batch notification dismissal through the checkpointed mutation allowlist", async () => {
    const session = new FakeSession();
    const targets = [{ sourceDeviceId: "phone-1", notificationKey: "key-1", lifetime: "lifetime-1" }];

    await expect(dispatchBrowserRpc(session, { id: 1, command: "dismiss_notifications", args: { targets } }))
      .resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "dismiss_notification", args: { target: targets[0] } }))
      .resolves.toMatchObject({ ok: false });
    await expect(dispatchBrowserRpc(session, { id: 3, command: "dismiss_all_notifications", args: {} }))
      .resolves.toMatchObject({ ok: false });

    expect(session.calls).toEqual([
      { command: "dismiss_notifications", args: { targets }, mutation: true },
    ]);
  });

  it("rejects malformed reaction arguments without touching the session", async () => {
    const session = new FakeSession();

    await expect(dispatchBrowserRpc(session, { id: 1, command: "react_to_message", args: { messageId: "", emoji: "👍" } }))
      .resolves.toMatchObject({ ok: false, error: { code: "invalid-request" } });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "react_to_message", args: { messageId: "message-1", emoji: 3 } }))
      .resolves.toMatchObject({ ok: false, error: { code: "invalid-request" } });
    await expect(dispatchBrowserRpc(session, { id: 3, command: "dismiss_reaction_request", args: {} }))
      .resolves.toMatchObject({ ok: false, error: { code: "invalid-request" } });

    expect(session.calls).toEqual([]);
  });

  it("offers no emoji picker command in the browser", async () => {
    const session = new FakeSession();

    await expect(dispatchBrowserRpc(session, { id: 1, command: "open_emoji_picker", args: {} }))
      .resolves.toMatchObject({ ok: false, error: { code: "invalid-request" } });

    expect(session.calls).toEqual([]);
  });

    it("checkpoints media demand and cache release instead of exposing generic core dispatch", async () => {
    const session = new FakeSession();
    const id = "00000000-0000-0000-0000-000000000001";
    await expect(dispatchBrowserRpc(session, { id: 1, command: "request_attachment_download", args: { id } }))
      .resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "close_media", args: { id } }))
      .resolves.toMatchObject({ ok: true });
    expect(session.calls).toEqual([
      { command: "attachment_info", args: { id }, mutation: false },
      { command: "request_attachment_download", args: { id }, mutation: true },
      { command: "release_attachment_ciphertext", args: { id }, mutation: true },
    ]);
  });

  it("makes Save a durable demand while a remote original is pending", async () => {
    const session = new FakeSession();
    const id = "00000000-0000-0000-0000-000000000001";
    session.exportAttachment = async () => { throw new CoreRejectedError("media-pending"); };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "save_attachment", args: { id } }))
      .resolves.toMatchObject({ ok: false, error: { code: "media-pending" } });
    expect(session.calls).toEqual([
      { command: "attachment_info", args: { id }, mutation: false },
      { command: "request_attachment_download", args: { id }, mutation: true },
    ]);
  });

  it("does not checkpoint a repeated demand that core already recorded", async () => {
    const session = new FakeSession();
    const id = "00000000-0000-0000-0000-000000000001";
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      return { downloadRequested: true };
    };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "request_attachment_download", args: { id } }))
      .resolves.toMatchObject({ ok: true, value: { demanded: false } });
    expect(session.calls).toEqual([{ command: "attachment_info", args: { id }, mutation: false }]);
  });

  it("exports a verified local original through Save without demanding it again", async () => {
    const session = new FakeSession();
    const id = "00000000-0000-0000-0000-000000000001";
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      return command === "attachment_info" ? { state: "ready" } : { command };
    };
    session.exportAttachment = async () => ({ bytes: new Uint8Array([1]), displayName: "file.pdf", type: "application/pdf" });
    await expect(dispatchBrowserRpc(session, { id: 1, command: "save_attachment", args: { id } }))
      .resolves.toMatchObject({ ok: true, value: { displayName: "file.pdf" } });
    expect(session.calls).toEqual([]);
  });

  it("enriches a media page from its eager thumbnail without opening the original", async () => {
    const session = new FakeSession();
    const thumbnail = "00000000-0000-0000-0000-000000000002";
    session.previewAttachment = vi.fn(async () => "data:image/png;base64,cHJldmlldw==");
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "media_page") return { items: [{ mediaMeta: { thumbnail: { id: thumbnail, mediaType: "image/png", state: "ready" } } }] };
      return { command };
    };
    const response = await dispatchBrowserRpc(session, { id: 1, command: "media_page", args: { conversationId: "00000000-0000-0000-0000-000000000001" } });
    expect(response).toMatchObject({ ok: true, value: { items: [{ mediaMeta: { thumbnail: { previewUrl: "data:image/png;base64,cHJldmlldw==" } } }] } });
    expect(session.previewAttachment).toHaveBeenCalledWith(thumbnail);
  });

  it.each(["load_state", "load_history"])("enriches v3 timeline thumbnails for %s without demanding the original", async command => {
    const session = new FakeSession();
    const thumbnail = "00000000-0000-0000-0000-000000000002";
    session.previewAttachment = vi.fn(async () => "data:image/png;base64,cHJldmlldw==");
    session.snapshot = { activeConversationId: "conversation", conversations: [{ id: "conversation", messages: [{ attachments: [{ id: "original", mediaType: "image/jpeg", state: "pending", mediaMeta: { thumbnail: { id: thumbnail, mediaType: "image/png", state: "ready" } } }] }] }] };
    session.query = async (coreCommand, args) => {
      session.calls.push({ command: coreCommand, args, mutation: false });
      if (coreCommand === "load_history") return { messages: (session.snapshot.conversations as Array<{ messages: unknown[] }>)[0].messages };
      return coreCommand === "snapshot" ? session.snapshot : { command: coreCommand };
    };
    const response = await dispatchBrowserRpc(session, { id: 1, command, args: command === "load_history" ? { conversationId: "conversation", beforeMessageId: "message" } : {} });
    expect(response).toMatchObject({ ok: true });
    expect(session.previewAttachment).toHaveBeenCalledWith(thumbnail);
    expect(session.previewAttachment).not.toHaveBeenCalledWith("original");
  });

  it.each([
    ["load_state", {}],
    ["load_history", { conversationId: "conversation", beforeMessageId: "message" }],
    ["load_message_window", { direction: "refresh", conversationId: "conversation", messageIds: [] }],
    ["media_page", { conversationId: "00000000-0000-0000-0000-000000000099" }],
    ["media_page_newer", {
      conversationId: "00000000-0000-0000-0000-000000000099",
      cursor: { sortAtMs: "1", localOrder: "1", messageId: "00000000-0000-0000-0000-000000000098", attachmentPosition: 0 },
    }],
    ["media_page_around", {
      conversationId: "00000000-0000-0000-0000-000000000099",
      attachmentId: "00000000-0000-0000-0000-000000000001",
      messageId: "00000000-0000-0000-0000-000000000098",
    }],
  ] as const)("enriches unique attachment retention state once on the %s projection", async (command, args) => {
    const session = new FakeSession();
    const removedId = "00000000-0000-0000-0000-000000000001";
    const localId = "00000000-0000-0000-0000-000000000002";
    const thumbnailId = "00000000-0000-0000-0000-000000000003";
    const thumbnail = { id: thumbnailId, name: "preview.png", mediaType: "image/png", byteSize: 3, state: "ready" };
    const removed = { id: removedId, name: "remote.jpg", mediaType: "image/jpeg", byteSize: 10, state: "pending", retryable: true };
    const local = { id: localId, name: "local.pdf", mediaType: "application/pdf", byteSize: 20, state: "ready", mediaHold: "held" };
    const removedMessageAttachment = { ...removed, mediaMeta: { thumbnail } };
    const localMessageAttachment = { ...local, mediaMeta: { thumbnail } };
    const messages = [{ id: "message-1", attachments: [removedMessageAttachment, removedMessageAttachment] }, { id: "message-2", attachments: [localMessageAttachment] }];
    const snapshot = { activeConversationId: "conversation", conversations: [{ id: "conversation", messages }] };
    const messagePage = { conversationId: "conversation", messages, hasMore: false, hasOlder: false, hasNewer: false };
    const mediaItems = [removed, removed, local].map((attachment, index) => ({ messageId: `message-${index}`, attachment, mediaMeta: { width: 10, thumbnail } }));
    const mediaPage = { items: mediaItems };
    const mediaAround = { target: mediaItems[0], newer: [mediaItems[1]], older: [mediaItems[2]] };
    const retentionQueries: string[] = [];
    session.previewAttachment = vi.fn(async () => "data:image/png;base64,cHJldmlldw==");
    session.query = async (coreCommand, queryArgs) => {
      session.calls.push({ command: coreCommand, args: queryArgs, mutation: false });
      if (coreCommand === "snapshot") return snapshot;
      if (coreCommand === "contact_snapshot") return {};
      if (coreCommand === "load_history" || coreCommand === "load_message_window") return messagePage;
      if (coreCommand === "media_page" || coreCommand === "media_page_newer") return mediaPage;
      if (coreCommand === "media_page_around") return mediaAround;
      if (coreCommand === "attachment_retention_state") {
        const attachmentId = queryArgs.attachmentId as string;
        retentionQueries.push(attachmentId);
        return attachmentId === removedId
          ? { remote: "removed_by_storage_policy", localAvailable: false, deviceToken: "do-not-expose" }
          : { remote: "removed_by_storage_policy", localAvailable: true, deviceToken: "do-not-expose" };
      }
      throw new Error(coreCommand);
    };

    const response = await dispatchBrowserRpc(session, { id: 1, command, args });

    expect(response).toMatchObject({ ok: true });
    if (!response.ok) throw new Error("expected projection");
    const value = response.value as Record<string, unknown>;
    const messageProjection = command === "load_state" || command === "load_history" || command === "load_message_window";
    let projected: unknown[];
    let projectedThumbnail: unknown;
    if (command === "load_state") {
      projected = (value.conversations as Array<{ messages: Array<{ attachments: unknown[] }> }>)[0].messages.flatMap(message => message.attachments);
      projectedThumbnail = (projected[0] as { mediaMeta: { thumbnail: unknown } }).mediaMeta.thumbnail;
    } else if (command === "load_history" || command === "load_message_window") {
      projected = (value.messages as Array<{ attachments: unknown[] }>).flatMap(message => message.attachments);
      projectedThumbnail = (projected[0] as { mediaMeta: { thumbnail: unknown } }).mediaMeta.thumbnail;
    } else if (command === "media_page_around") {
      const target = value.target as { attachment: unknown; mediaMeta: { thumbnail: unknown } };
      projected = [target.attachment, ...(value.newer as Array<{ attachment: unknown }>).map(item => item.attachment), ...(value.older as Array<{ attachment: unknown }>).map(item => item.attachment)];
      projectedThumbnail = target.mediaMeta.thumbnail;
    } else {
      const items = value.items as Array<{ attachment: unknown; mediaMeta: { thumbnail: unknown } }>;
      projected = items.map(item => item.attachment);
      projectedThumbnail = items[0].mediaMeta.thumbnail;
    }
    const expectedRemoved = messageProjection ? removedMessageAttachment : removed;
    const expectedLocal = messageProjection ? localMessageAttachment : local;
    expect(projected[0]).toMatchObject({ ...expectedRemoved, remoteState: "removed_by_storage_policy", localAvailable: false });
    expect(projected[1]).toMatchObject({ ...expectedRemoved, remoteState: "removed_by_storage_policy", localAvailable: false });
    expect(projected[2]).toMatchObject({ ...expectedLocal, remoteState: "removed_by_storage_policy", localAvailable: true });
    expect(projectedThumbnail).toMatchObject({ ...thumbnail, previewUrl: "data:image/png;base64,cHJldmlldw==" });
    expect(session.previewAttachment).toHaveBeenCalledWith(thumbnailId);
    expect(session.previewAttachment).not.toHaveBeenCalledWith(removedId);
    expect(session.previewAttachment).not.toHaveBeenCalledWith(localId);
    expect(retentionQueries).toEqual([removedId, localId]);
    expect(session.calls.every(call => call.mutation === false)).toBe(true);
    expect(JSON.stringify(response)).not.toContain("do-not-expose");
  });

  it("preserves attachment descriptors and ordinary download behavior when retention state is unavailable", async () => {
    const session = new FakeSession();
    const attachment = { id: "00000000-0000-0000-0000-000000000001", name: "photo.jpg", mediaType: "image/jpeg", byteSize: 10, state: "pending", transfer: "download", retryable: true };
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "load_history") return { messages: [{ attachments: [attachment] }] };
      if (command === "attachment_retention_state") throw new CoreRejectedError("unavailable");
      throw new Error(command);
    };

    const response = await dispatchBrowserRpc(session, { id: 1, command: "load_history", args: { conversationId: "conversation", beforeMessageId: "message" } });

    expect(response).toMatchObject({ ok: true, value: { messages: [{ attachments: [attachment] }] } });
    expect(JSON.stringify(response)).not.toContain("remoteState");
    expect(JSON.stringify(response)).not.toContain("localAvailable");
  });

  it("bounds retention enrichment to one hundred unique visible attachments", async () => {
    const session = new FakeSession();
    const attachments = Array.from({ length: 101 }, (_, index) => ({
      id: `00000000-0000-0000-0000-${String(index + 1).padStart(12, "0")}`,
      name: `file-${index}`,
      mediaType: "application/octet-stream",
      byteSize: index + 1,
      state: "pending",
    }));
    let retentionQueries = 0;
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "load_history") return { messages: attachments.map(attachment => ({ attachments: [attachment] })) };
      if (command === "attachment_retention_state") { retentionQueries += 1; return { remote: "available", localAvailable: false }; }
      throw new Error(command);
    };

    const response = await dispatchBrowserRpc(session, { id: 1, command: "load_history", args: { conversationId: "conversation", beforeMessageId: "message" } });

    expect(response).toMatchObject({ ok: true });
    if (!response.ok) throw new Error("expected history");
    const messages = (response.value as { messages: Array<{ attachments: Array<Record<string, unknown>> }> }).messages;
    expect(retentionQueries).toBe(100);
    expect(messages[99].attachments[0]).toMatchObject({ remoteState: "available", localAvailable: false });
    expect(messages[100].attachments[0]).not.toHaveProperty("remoteState");
    expect(messages[100].attachments[0]).not.toHaveProperty("localAvailable");
  });

  it("uses the session's serialized media read instead of splitting availability and export", async () => {
    const session = new FakeSession();
    const id = "00000000-0000-0000-0000-000000000001";
    session.openMediaAttachment = vi.fn(async () => ({ bytes: new Uint8Array([1]), displayName: "image.jpg", type: "image/jpeg" }));
    const response = await dispatchBrowserRpc(session, { id: 1, command: "open_media", args: { id } });
    expect(response).toMatchObject({ ok: true, value: { state: "ready", byteSize: 1 } });
    expect(session.openMediaAttachment).toHaveBeenCalledWith(id, 32 * 1024 * 1024);
    expect(session.calls).toEqual([]);
  });

  it.each([{}, { metadataOnly: true }])("adds an optional session scope to %j load-state projections when host context supplies one", async args => {
    const session = new FakeSession();
    const response = await dispatchBrowserRpc(
      session,
      { id: 1, command: "load_state", args },
      undefined,
      undefined,
      undefined,
      undefined,
      { sessionScopeId: "018f2c5e-6a3b-7c4d-8e5f-0123456789ab" },
    );

    expect(response).toMatchObject({ ok: true, value: { sessionScopeId: "018f2c5e-6a3b-7c4d-8e5f-0123456789ab" } });
  });

  it("keeps the actual host session scope stable without status HTTP and rotates it when the device binding changes", async () => {
    const session = new FakeSession();
    const firstVaultId = "00000000-0000-4000-8000-000000000001";
    const firstDeviceId = "00000000-0000-0000-0000-000000000001";
    const nextVaultId = "00000000-0000-4000-8000-000000000002";
    const nextDeviceId = "00000000-0000-0000-0000-000000000002";
    let vaultId = firstVaultId;
    let deviceId = firstDeviceId;
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "_worker_identity_metadata") return { vaultId, deviceId, deviceToken: "do-not-expose" };
      if (command === "snapshot") return session.snapshot;
      if (command === "contact_snapshot") return {};
      return { command };
    };
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => true, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    const loadState = async (id: number, metadataOnly = false): Promise<Record<string, unknown>> => {
      attached.emit({ id, command: "load_state", args: metadataOnly ? { metadataOnly: true } : {} });
      await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === id));
      const response = attached.messages.find(message => typeof message === "object" && message !== null && "id" in message && message.id === id) as { ok: boolean; value: Record<string, unknown> };
      expect(response.ok).toBe(true);
      return response.value;
    };

    const first = await loadState(1);
    const second = await loadState(2, true);
    vaultId = nextVaultId;
    deviceId = nextDeviceId;
    const switched = await loadState(3);

    expect(first.sessionScopeId).toEqual(expect.any(String));
    expect(second.sessionScopeId).toBe(first.sessionScopeId);
    expect(switched.sessionScopeId).not.toBe(first.sessionScopeId);
    expect(session.calls.every(call => call.mutation === false)).toBe(true);
    const payload = JSON.stringify(attached.messages);
    for (const privateValue of [firstVaultId, firstDeviceId, nextVaultId, nextDeviceId, "do-not-expose"]) expect(payload).not.toContain(privateValue);
  });

  it("rotates the actual host session scope when the same device session is locked and reopened", async () => {
    const firstSession = new FakeSession();
    const firstHost = new BrowserWorkerHost({ locks: locks(), boot: async () => firstSession, network: { start: async () => true, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork });
    const firstPort = port();
    await firstHost.attach(firstPort);
    firstPort.emit({ id: 1, command: "load_state", args: {} });
    await eventually(() => firstPort.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    const firstResponse = firstPort.messages.find(message => typeof message === "object" && message !== null && "id" in message && message.id === 1) as { value: { sessionScopeId?: string } };
    firstPort.emit({ id: 2, command: "lock_sync", args: {} });
    await eventually(() => firstPort.closed);

    const reopenedSession = new FakeSession();
    const reopenedHost = new BrowserWorkerHost({ locks: locks(), boot: async () => reopenedSession, network: { start: async () => true, stop: async () => undefined } as unknown as import("./host.js").BrowserNetwork });
    const reopenedPort = port();
    await reopenedHost.attach(reopenedPort);
    reopenedPort.emit({ id: 3, command: "load_state", args: {} });
    await eventually(() => reopenedPort.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 3));
    const reopenedResponse = reopenedPort.messages.find(message => typeof message === "object" && message !== null && "id" in message && message.id === 3) as { value: { sessionScopeId?: string } };

    expect(firstResponse.value.sessionScopeId).toEqual(expect.any(String));
    expect(reopenedResponse.value.sessionScopeId).toEqual(expect.any(String));
    expect(reopenedResponse.value.sessionScopeId).not.toBe(firstResponse.value.sessionScopeId);
  });

  it.each([
    ["unenrolled", "preview"],
    ["locked", "locked"],
    ["closed", "locked"],
  ] as const)("returns a secret-free safe snapshot for the %s phase without calling core", async (phase, encryptionState) => {
    const session = new FakeSession();
    session.phase = phase;
    const response = await dispatchBrowserRpc(session, { id: 1, command: "load_state", args: { passphrase: "do-not-expose" } });
    expect(response).toEqual({
      id: 1,
      ok: true,
      value: {
        version: "1",
        mode: "browser",
        connection: { state: "offline" },
        encryption: { state: encryptionState },
        gateways: [],
        conversations: [],
        head: { enabled: false, capability: "unsupported" },
        pendingCount: 0,
        quarantineCount: 0,
        notifications: [],
        appFilters: [],
        notificationPreferences: { messageBanners: true, mirroredBanners: true, preview: "full", muteWithHeads: true },
      },
    });
    expect(JSON.stringify(response)).not.toContain("do-not-expose");
    expect(session.calls).toEqual([]);
  });

  it("maps compose intent and group member change commands to checkpointed session calls", async () => {
    const session = new FakeSession();
    const beginInput = { conversationId: "conversation", recipientIds: ["+15551230001"] };
    const endInput = { id: "draft", conversationId: "conversation", expectedRevision: "1", returnToConversationId: "origin" };
    const requestInput = { conversationId: "conversation", action: "add", member: "+15551230002" };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "begin_compose_intent", args: { input: beginInput } })).resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "end_compose_intent", args: { input: endInput } })).resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 3, command: "request_group_member_change", args: { input: requestInput } })).resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 4, command: "dismiss_group_member_change", args: { requestId: "request-1" } })).resolves.toMatchObject({ ok: true });
    const nameInput = { conversationId: "conversation", name: "Team" };
    await expect(dispatchBrowserRpc(session, { id: 5, command: "request_group_name_change", args: { input: nameInput } })).resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 6, command: "dismiss_group_name_change", args: { requestId: "request-2" } })).resolves.toMatchObject({ ok: true });

    expect(session.calls).toEqual([
      { command: "begin_compose_intent", args: beginInput, mutation: true },
      { command: "end_compose_intent", args: endInput, mutation: true },
      { command: "request_group_member_change", args: requestInput, mutation: true },
      { command: "dismiss_group_member_change", args: { requestId: "request-1" }, mutation: true },
      { command: "request_group_name_change", args: nameInput, mutation: true },
      { command: "dismiss_group_name_change", args: { requestId: "request-2" }, mutation: true },
    ]);
  });

  it("enriches compose intent draft previews through the host dispatch", async () => {
    const session = new FakeSession();
    const attachment = { id: "00000000-0000-0000-0000-000000000001", mediaType: "image/png", state: "ready" };
    session.previewAttachment = vi.fn(async () => "data:image/png;base64,cHJldmlldw==");
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      return { id: "draft", attachments: [attachment] };
    };
    const expected = { ok: true, value: { attachments: [{ id: attachment.id, previewUrl: "data:image/png;base64,cHJldmlldw==" }] } };

    await expect(dispatchBrowserRpc(session, { id: 1, command: "begin_compose_intent", args: { input: { conversationId: "conversation", recipientIds: ["+15551230001"] } } }))
      .resolves.toMatchObject(expected);
    await expect(dispatchBrowserRpc(session, { id: 2, command: "end_compose_intent", args: { input: { id: "draft", conversationId: "conversation", expectedRevision: "1" } } }))
      .resolves.toMatchObject(expected);
    expect(session.previewAttachment).toHaveBeenCalledTimes(2);
    expect(session.previewAttachment).toHaveBeenCalledWith(attachment.id);
  });

  it("prompts draft sync after each compose intent change and not after a rejected one", async () => {
    const session = new FakeSession();
    const draftSaved = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: { start: async () => true, stop: async () => undefined, draftSaved } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "begin_compose_intent", args: { input: { conversationId: "conversation", recipientIds: ["+15551230001"] } } });
    attached.emit({ id: 2, command: "end_compose_intent", args: { input: { id: "draft", conversationId: "conversation", expectedRevision: "1" } } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));
    expect(draftSaved).toHaveBeenCalledTimes(2);

    session.mutate = async () => { throw new CoreRejectedError("stale-draft"); };
    attached.emit({ id: 3, command: "end_compose_intent", args: { input: { id: "draft", conversationId: "conversation", expectedRevision: "0" } } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 3));
    expect(draftSaved).toHaveBeenCalledTimes(2);
  });

  it("broadcasts a checkpointed begin_compose_intent to attached tabs", async () => {
    const session = new FakeSession();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const first = port();
    const second = port();
    await Promise.all([host.attach(first), host.attach(second)]);
    first.emit({ id: 1, command: "begin_compose_intent", args: { input: { conversationId: "conversation", recipientIds: ["+15551230001"] } } });
    await eventually(() => second.messages.some(message => typeof message === "object" && message !== null && "event" in message && message.event === "changed"));
    expect(session.calls).toContainEqual({ command: "begin_compose_intent", args: { conversationId: "conversation", recipientIds: ["+15551230001"] }, mutation: true });
  });

  it("rejects malformed compose intent, member change and dismissal arguments without touching the session", async () => {
    const session = new FakeSession();
    const requests = [
      { command: "begin_compose_intent", args: {} },
      { command: "begin_compose_intent", args: { input: "conversation" } },
      { command: "end_compose_intent", args: { input: null } },
      { command: "request_group_member_change", args: { input: [] } },
      { command: "dismiss_group_member_change", args: {} },
      { command: "dismiss_group_member_change", args: { requestId: 3 } },
      { command: "dismiss_group_member_change", args: { requestId: "" } },
      { command: "request_group_name_change", args: { input: [] } },
      { command: "request_group_name_change", args: {} },
      { command: "dismiss_group_name_change", args: {} },
      { command: "dismiss_group_name_change", args: { requestId: 3 } },
      { command: "dismiss_group_name_change", args: { requestId: "" } },
      { command: "set_conversation_nickname", args: { conversationId: 1, nickname: "Mom" } },
      { command: "set_conversation_nickname", args: { conversationId: "", nickname: "Mom" } },
      { command: "set_conversation_nickname", args: { conversationId: "conversation" } },
      { command: "set_conversation_nickname", args: { conversationId: "conversation", nickname: 3 } },
      { command: "set_conversation_nickname", args: { conversationId: "conversation", nickname: "x".repeat(1025) } },
    ];

    for (const [index, request] of requests.entries()) {
      await expect(dispatchBrowserRpc(session, { id: index + 1, ...request }))
        .resolves.toMatchObject({ ok: false, error: { code: "invalid-request" } });
    }
    expect(session.calls).toEqual([]);
  });

  it("preserves stale and moved draft rejections from end_compose_intent", async () => {
    const session = new FakeSession();
    const args = { input: { id: "draft", conversationId: "conversation", expectedRevision: "1", returnToConversationId: "origin" } };
    session.mutate = async () => { throw new CoreRejectedError("stale-draft"); };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "end_compose_intent", args })).resolves.toEqual({
      id: 1,
      ok: false,
      error: { code: "stale-draft", message: "Browser operation failed." },
    });
    session.mutate = async () => { throw new CoreRejectedError("draft-moved", { conversationId: "origin", currentRevision: "2", draftId: "draft-2" }); };
    await expect(dispatchBrowserRpc(session, { id: 2, command: "end_compose_intent", args })).resolves.toEqual({
      id: 2,
      ok: false,
      error: { code: "draft-moved", message: "Browser operation failed.", conversationId: "origin", currentRevision: "2", draftId: "draft-2" },
    });
  });

  it("maps load_state to snapshot and draft mutations to checkpointed session calls", async () => {
    const session = new FakeSession();
    await dispatchBrowserRpc(session, { id: 1, command: "load_state", args: { conversationId: "c" } });
    await dispatchBrowserRpc(session, { id: 2, command: "save_draft", args: { input: { text: "hello" } } });
    await dispatchBrowserRpc(session, { id: 3, command: "discard_draft", args: { input: { id: "draft", conversationId: "conversation", expectedRevision: "1" } } });
    await dispatchBrowserRpc(session, { id: 4, command: "resolve_draft_conflict", args: { draftId: "draft", keepBranchId: null } });
    await dispatchBrowserRpc(session, { id: 5, command: "acknowledge_draft_notice", args: { draftId: "draft" } });
    expect(session.calls).toEqual([
      { command: "snapshot", args: { conversationId: "c" }, mutation: false },
      { command: "contact_snapshot", args: { addresses: [] }, mutation: false },
      { command: "save_draft", args: { text: "hello" }, mutation: true },
      { command: "discard_draft", args: { id: "draft", conversationId: "conversation", expectedRevision: "1" }, mutation: true },
      { command: "resolve_draft_conflict", args: { draftId: "draft", keepBranchId: null }, mutation: true },
      { command: "acknowledge_draft_notice", args: { draftId: "draft" }, mutation: true },
    ]);
  });

  it("routes contact name choices through checkpointed mutations", async () => {
    const session = new FakeSession();
    const entries = [
      ["set_contact_book_lookup", { bookId: "book", enabled: false }, true],
      ["list_contact_name_candidates", { address: "+12025550100" }, false],
      ["set_contact_name_pin", { address: "+12025550100", bookId: "book", contactId: "contact" }, true],
      ["clear_contact_name_pin", { address: "+12025550100" }, true],
    ] as const;
    for (const [command, args] of entries) {
      const result = await dispatchBrowserRpc(session, { id: 1, command, args });
      expect(result.ok).toBe(true);
    }
    expect(session.calls).toEqual(entries.map(([command, args, mutation]) => ({ command, args, mutation })));
  });

  it("routes frozen unread batches as a query and each read batch as a mutation", async () => {
    const session = new FakeSession();

    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      return [["message-1"]];
    };
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      session.generation += 1;
      return "2";
    };

    await expect(dispatchBrowserRpc(session, { id: 1, command: "unread_message_batches", args: {} }))
      .resolves.toEqual({ id: 1, ok: true, value: [["message-1"]] });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "mark_read_batch", args: { messageIds: ["message-1"] } }))
      .resolves.toEqual({ id: 2, ok: true, value: "2" });
    expect(session.calls).toEqual([
      { command: "unread_message_batches", args: {}, mutation: false },
      { command: "mark_read_batch", args: { messageIds: ["message-1"] }, mutation: true },
    ]);
  });

  it("routes search and bounded history windows as reads and index advancement as a checkpointed mutation", async () => {
    const session = new FakeSession();
    await dispatchBrowserRpc(session, { id: 1, command: "search_local", args: { query: "hello" } });
    await dispatchBrowserRpc(session, { id: 2, command: "advance_search_index", args: { budgetRows: 100 } });
    await dispatchBrowserRpc(session, { id: 3, command: "load_message_window", args: { direction: "refresh", conversationId: "conversation", messageIds: [] } });
    expect(session.calls).toEqual([
      { command: "search_local", args: { query: "hello" }, mutation: false },
      { command: "advance_search_index", args: { budgetRows: 100 }, mutation: true },
      { command: "load_message_window", args: { direction: "refresh", conversationId: "conversation", messageIds: [] }, mutation: false },
    ]);
  });

  it("starts one checkpointed index batch after a locked session unlocks", async () => {
    vi.useFakeTimers();
    const session = new FakeSession();
    session.phase = "locked";
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      return command === "search_local" ? { indexState: "indexing" } : { command };
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "unlock", args: { passphrase: "passphrase" } });
    await vi.advanceTimersByTimeAsync(999);
    expect(session.calls.filter(call => call.command === "advance_search_index")).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(session.calls).toContainEqual({ command: "advance_search_index", args: {}, mutation: true });
    vi.useRealTimers();
  });

  it("coalesces index searches, broadcasts only ready completion, and stops after ready", async () => {
    vi.useFakeTimers();
    const session = new FakeSession();
    const states = ["indexing", "indexing", "ready"];
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      session.generation += 1;
      return { indexState: states.shift() };
    };
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      return command === "search_local" ? { indexState: "indexing" } : { command };
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    for (let id = 1; id <= 10; id += 1) attached.emit({ id, command: "search_local", args: { query: "hello" } });
    await vi.advanceTimersByTimeAsync(3_000);
    expect(session.calls.filter(call => call.command === "advance_search_index")).toHaveLength(3);
    expect(attached.messages.filter(message => JSON.stringify(message) === JSON.stringify({ event: "changed" }))).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(session.calls.filter(call => call.command === "advance_search_index")).toHaveLength(3);
    vi.useRealTimers();
  });

  it("waits three times a slow batch duration after completion before the next batch", async () => {
    vi.useFakeTimers();
    const session = new FakeSession();
    let complete!: () => void;
    session.mutate = vi.fn(async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      await new Promise<void>(resolve => { complete = resolve; });
      return { indexState: "indexing" };
    });
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(session.mutate).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(900);
    complete();
    await Promise.resolve();
    await vi.advanceTimersByTimeAsync(999);
    expect(session.mutate).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(4_700);
    expect(session.mutate).toHaveBeenCalledTimes(2);
    vi.useRealTimers();
  });

  it("rate-limits explicit index requests and cancels queued maintenance on lock", async () => {
    vi.useFakeTimers();
    const session = new FakeSession();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "advance_search_index", args: {} });
    await Promise.resolve();
    expect(attached.messages).toContainEqual({ id: 1, ok: false, error: { code: "busy", message: "Search indexing is already scheduled." } });
    attached.emit({ id: 2, command: "lock_sync", args: {} });
    await vi.advanceTimersByTimeAsync(10_000);
    expect(session.calls.filter(call => call.command === "advance_search_index")).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
    vi.useRealTimers();
  });

  it("answers explicit index requests from a locked session with locked rather than busy", async () => {
    const session = new FakeSession();
    session.phase = "locked";
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "advance_search_index", args: {} });
    await eventually(() => attached.messages.length > 1);
    expect(attached.messages).toContainEqual({ id: 1, ok: false, error: { code: "locked", message: "Search indexing is unavailable." } });
    expect(session.calls.filter(call => call.command === "advance_search_index")).toHaveLength(0);
  });

  it("does not checkpoint maintenance when an already-indexed session unlocks", async () => {
    vi.useFakeTimers();
    const session = new FakeSession();
    session.phase = "locked";
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      return command === "search_local" ? { indexState: "ready" } : { command };
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "unlock", args: { passphrase: "passphrase" } });
    await vi.advanceTimersByTimeAsync(10_000);
    expect(session.calls.filter(call => call.command === "search_local")).toHaveLength(1);
    expect(session.calls.filter(call => call.command === "advance_search_index")).toHaveLength(0);
    vi.useRealTimers();
  });

  it("does not start a maintenance batch while a dispatched request is still in flight", async () => {
    vi.useFakeTimers();
    const session = new FakeSession();
    let releaseRead!: () => void;
    const readGate = new Promise<void>(resolve => { releaseRead = resolve; });
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "snapshot") await readGate;
      return command === "snapshot" ? {} : { command };
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "load_state", args: {} });
    await vi.advanceTimersByTimeAsync(5_000);
    expect(session.calls.filter(call => call.command === "advance_search_index")).toHaveLength(0);
    releaseRead();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(session.calls.filter(call => call.command === "advance_search_index")).toHaveLength(1);
    vi.useRealTimers();
  });

  it("retries transient index failures but stops after a closed-session failure", async () => {
    vi.useFakeTimers();
    const transient = new FakeSession();
    let attempts = 0;
    transient.mutate = async (command, args) => {
      transient.calls.push({ command, args, mutation: true });
      attempts += 1;
      if (attempts === 1) throw new CoreRejectedError("unavailable");
      return { indexState: "ready" };
    };
    const transientHost = new BrowserWorkerHost({ locks: locks(), boot: async () => transient });
    await transientHost.attach(port());
    await vi.advanceTimersByTimeAsync(2_000);
    expect(attempts).toBe(2);

    const permanent = new FakeSession();
    permanent.mutate = async (command, args) => {
      permanent.calls.push({ command, args, mutation: true });
      throw new BrowserCoreError("core-error");
    };
    const permanentHost = new BrowserWorkerHost({ locks: locks(), boot: async () => permanent });
    await permanentHost.attach(port());
    await vi.advanceTimersByTimeAsync(10_000);
    expect(permanent.calls.filter(call => call.command === "advance_search_index")).toHaveLength(1);

    const closed = new FakeSession();
    closed.mutate = async (command, args) => {
      closed.calls.push({ command, args, mutation: true });
      closed.phase = "closed";
      throw new BrowserCoreError("core");
    };
    const closedHost = new BrowserWorkerHost({ locks: locks(), boot: async () => closed });
    await closedHost.attach(port());
    await vi.advanceTimersByTimeAsync(10_000);
    expect(closed.calls.filter(call => call.command === "advance_search_index")).toHaveLength(1);
    vi.useRealTimers();
  });

  it.each([
    ["succeeds", false],
    ["commits and then fails as a handled rejection", true],
  ])("does not broadcast a read that finishes behind an index-only checkpoint that %s", async (_outcome, rejects) => {
    vi.useFakeTimers();
    const session = new FakeSession();
    let finishBatch!: () => void;
    const batchGate = new Promise<void>(resolve => { finishBatch = resolve; });
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      if (command !== "advance_search_index") {
        session.generation += 1;
        return { command };
      }
      await batchGate;
      session.generation += 1;
      if (rejects) throw new CoreRejectedError("unavailable");
      return { indexState: "indexing" };
    };
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "search_local") return { indexState: "indexing" };
      if (command === "snapshot") await batchGate;
      return command === "snapshot" ? {} : { command };
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const first = port();
    const second = port();
    await host.attach(first);
    await host.attach(second);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(session.calls.filter(call => call.command === "advance_search_index")).toHaveLength(1);
    first.emit({ id: 1, command: "load_state", args: {} });
    await vi.advanceTimersByTimeAsync(0);
    finishBatch();
    await vi.advanceTimersByTimeAsync(0);
    expect(first.messages).toContainEqual(expect.objectContaining({ id: 1, ok: true }));
    expect(first.messages).not.toContainEqual({ event: "changed" });
    expect(second.messages).not.toContainEqual({ event: "changed" });
    vi.useRealTimers();
  });

  it("still broadcasts when a read overlaps a durable media mutation", async () => {
    const session = new FakeSession();
    let releaseRead!: () => void;
    const readGate = new Promise<void>(resolve => { releaseRead = resolve; });
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "snapshot") await readGate;
      return command === "snapshot" ? {} : { command };
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "load_state", args: {} });
    await eventually(() => session.calls.some(call => call.command === "snapshot"));
    attached.emit({ id: 2, command: "request_attachment_download", args: { id: "00000000-0000-0000-0000-000000000002" } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && (message as { id?: unknown }).id === 2));
    releaseRead();
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && (message as { id?: unknown }).id === 1));
    expect(attached.messages).toContainEqual({ event: "changed" });
  });

  it.each([false, true])("broadcasts a read overlap only when a queued visible mutation commits (visible=%s)", async visibleMutation => {
    const workReady = deferred();
    const continueWork = deferred();
    const snapshotReady = deferred();
    const finishSnapshot = deferred();
    const userStarted = deferred();
    const finishUser = deferred();
    const indexQueued = deferred();
    const indexCommitted = deferred();
    const finishIndex = deferred();
    const calls: string[] = [];
    let workSteps = 0;
    const encoder = new TextEncoder();
    const store = new IndexedDbCheckpointStore(`host-index-${crypto.randomUUID()}`);
    await store.commit({
      expectedGeneration: 0,
      files: [{ path: "client.db", bytes: encoder.encode("encrypted database") }],
      wrappedCredentials: encoder.encode("envelope"),
    });
    const session = await BrowserSession.boot({
      origin: "https://peppy.test",
      checkpoint: store,
      filesystem: new MemoryFs(),
      onFatal: error => { throw error; },
      core: { invoke: async ({ command }) => {
        calls.push(command);
        if (command === "_worker_unlock_identity") return { vaultId: "v", deviceId: "d", role: "owner", unlocked: true, epoch: "1" };
        if (command === "_worker_checkpoint_identity") return { wrappedIdentity: "envelope" };
        if (command === "_worker_transport_token") return { deviceToken: "token" };
        if (command === "_worker_local_attachment_ids" || command === "_worker_draft_attachment_ids") return { attachmentIds: [] };
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        if (command === "_worker_history_search_sync_context") return { startedAtMs: 0, snapshotGeneration: 0 };
        if (command === "_worker_history_search_work") return ++workSteps === 1 ? { kind: "advanceIndex", limit: 100 } : { kind: "wait" };
        if (command === "user_mutation") { userStarted.release(); await finishUser.promise; }
        return {};
      } },
    });
    await session.unlock("passphrase");
    const query = session.query.bind(session);
    // Pause the RPC after its serialized snapshot read, leaving the runtime free to commit.
    session.query = async (command, args) => {
      const result = await query(command, args);
      if (command === "snapshot") { snapshotReady.release(); await finishSnapshot.promise; }
      return result;
    };
    const mutate = session.mutate.bind(session);
    session.mutate = async (command, args) => {
      if (command === "advance_search_index") indexQueued.release();
      const result = await mutate(command, args);
      if (command === "_worker_history_search_work" && workSteps === 1) { workReady.release(); await continueWork.promise; }
      if (command === "advance_search_index") { indexCommitted.release(); await finishIndex.promise; }
      return result;
    };
    const scheduler = new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [], high_water_cursor: "0", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });
    scheduler.trackHistorySearch("018f2c5e-6a3b-7c4d-8e5f-0123456789ab");
    const wake = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, wake } as unknown as import("./host.js").BrowserNetwork,
    });
    const first = port();
    const second = port();
    await host.attach(first);
    await host.attach(second);
    const polling = scheduler.poll();
    await Promise.race([workReady.promise, polling.then(status => { throw new Error(`scheduler ended early: ${JSON.stringify({ status, calls })}`); })]);
    const generation = session.generation;
    const visibleGeneration = session.visibleGeneration;
    first.emit({ id: 1, command: "load_state", args: {} });
    await snapshotReady.promise;
    const user = visibleMutation ? session.mutate("user_mutation", {}) : undefined;
    if (user) await userStarted.promise;
    continueWork.release();
    await indexQueued.promise;
    if (visibleMutation) expect(calls).not.toContain("advance_search_index");
    finishUser.release();
    await user;
    await indexCommitted.promise;
    expect(session.generation).toBe(generation + (visibleMutation ? 2 : 1));
    expect(session.visibleGeneration).toBe(visibleGeneration + (visibleMutation ? 1 : 0));
    expect(calls.filter(command => command === "advance_search_index")).toHaveLength(1);
    expect(response(first, 1)).toBeUndefined();
    finishSnapshot.release();
    await eventually(() => response(first, 1) !== undefined);
    expect(response(first, 1)).toEqual(expect.objectContaining({ id: 1, ok: true }));
    if (visibleMutation) {
      expect(first.messages).toContainEqual({ event: "changed" });
      expect(second.messages).toContainEqual({ event: "changed" });
    } else {
      expect(first.messages).not.toContainEqual({ event: "changed" });
      expect(second.messages).not.toContainEqual({ event: "changed" });
      expect(wake).not.toHaveBeenCalled();
    }
    finishIndex.release();
    await polling;
    await host.stop();
  });

  it("skips preview enrichment for a flat metadata-only snapshot", async () => {
    const session = new FakeSession();
    session.snapshot = { activeConversationId: "conversation", conversations: [{ id: "conversation", messages: [{ attachments: [{ id: "image", mediaType: "image/png", state: "ready" }] }] }] };
    session.previewAttachment = vi.fn(async () => "data:image/png;base64,cHJldmlldw==");
    await expect(dispatchBrowserRpc(session, { id: 1, command: "load_state", args: { metadataOnly: true } })).resolves.toMatchObject({ ok: true });
    expect(session.previewAttachment).not.toHaveBeenCalled();
  });

  it("checkpoints scan requests but reads scan status without a mutation", async () => {
    const session = new FakeSession();
    await dispatchBrowserRpc(session, { id: 1, command: "request_contact_sync", args: { bookId: "book" } });
    await dispatchBrowserRpc(session, { id: 2, command: "get_contact_sync_request", args: { bookId: "book" } });
    expect(session.calls).toEqual([
      { command: "request_contact_sync", args: { bookId: "book" }, mutation: true },
      { command: "get_contact_sync_request", args: { bookId: "book" }, mutation: false },
    ]);
  });

  it("does not broadcast a change for a scan status read, but wakes after an enqueued request", async () => {
    const session = new FakeSession();
    const wake = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, wake } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "get_contact_sync_request", args: { bookId: "book" } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).not.toContainEqual({ event: "changed" });
    expect(wake).not.toHaveBeenCalled();

    attached.emit({ id: 2, command: "request_contact_sync", args: { bookId: "book" } });
    await eventually(() => wake.mock.calls.length === 1);
    expect(attached.messages).toContainEqual({ event: "changed" });
  });

  it("emits one wake and change for an initial demand, then stays quiet for an already-demanded retry", async () => {
    const session = new FakeSession();
    const id = "00000000-0000-0000-0000-000000000001";
    let demanded = false;
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      return command === "attachment_info" ? { downloadRequested: demanded } : { command };
    };
    session.mutate = async (command, args) => { session.calls.push({ command, args, mutation: true }); demanded = true; session.generation += 1; return { command }; };
    const wake = vi.fn();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start: async () => undefined, stop: async () => undefined, wake } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "request_attachment_download", args: { id } });
    await eventually(() => wake.mock.calls.length === 1);
    expect(attached.messages.filter(message => JSON.stringify(message) === JSON.stringify({ event: "changed" }))).toHaveLength(1);
    attached.emit({ id: 2, command: "request_attachment_download", args: { id } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));
    expect(wake).toHaveBeenCalledTimes(1);
    expect(attached.messages.filter(message => JSON.stringify(message) === JSON.stringify({ event: "changed" }))).toHaveLength(1);
  });

  it("wakes only after a committed deferred-media batch accepts an attachment", async () => {
    const session = new FakeSession();
    const attachmentIds = ["00000000-0000-0000-0000-000000000001"];
    const events: string[] = [];
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      session.generation += 1;
      return { requested: attachmentIds, alreadyRequested: [] };
    };
    const wake = vi.fn(() => events.push("wake"));
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, wake } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    const postMessage = attached.postMessage;
    attached.postMessage = message => {
      postMessage(message);
      if (typeof message === "object" && message !== null && "id" in message && message.id === 1) events.push("ack");
    };
    await host.attach(attached);

    attached.emit({ id: 1, command: "media_sync_request", args: { attachmentIds } });
    await eventually(() => wake.mock.calls.length === 1);

    expect(session.calls).toContainEqual({ command: "media_sync_request", args: { attachmentIds }, mutation: true });
    expect(events).toEqual(["ack", "wake"]);
  });

  it("forwards history pages as a read-only core request", async () => {
    const session = new FakeSession();
    await expect(dispatchBrowserRpc(session, {
      id: 1,
      command: "load_history",
      args: { conversationId: "conversation", beforeMessageId: "message" },
    })).resolves.toMatchObject({ id: 1, ok: true });
    expect(session.calls).toEqual([{
      command: "load_history",
      args: { conversationId: "conversation", beforeMessageId: "message" },
      mutation: false,
    }]);
  });

  it("does not query history from a locked browser session", async () => {
    const session = new FakeSession();
    session.phase = "locked";
    await expect(dispatchBrowserRpc(session, {
      id: 1,
      command: "load_history",
      args: { conversationId: "conversation", beforeMessageId: "message" },
    })).resolves.toMatchObject({ ok: false, error: { code: "locked" } });
    expect(session.calls).toEqual([]);
  });

  it("uses the Rust contact_snapshot address contract after loading the snapshot", async () => {
    const session = new FakeSession();
    session.snapshot = {
      conversations: [{ name: "Aurora", participants: ["+15551234567", "Aurora"] }],
      draft: { recipientIds: ["+15557654321"], gatewayId: "gateway-1" },
      notifications: [{ title: "Morgan", target: { sourceDeviceId: "phone-1" } }],
    };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "load_state", args: {} })).resolves.toMatchObject({ ok: true });
    expect(session.calls).toEqual([
      { command: "snapshot", args: {}, mutation: false },
      { command: "contact_snapshot", args: { addresses: [
        { address: "Aurora" },
        { address: "+15551234567" },
        { address: "+15557654321", sourceDeviceId: "gateway-1" },
        { address: "Morgan", sourceDeviceId: "phone-1" },
      ] }, mutation: false },
    ]);
  });

  it("preserves sanctioned draft error details through the browser RPC", async () => {
    const session = new FakeSession();
    session.mutate = async () => { throw new CoreRejectedError("draft-moved", { conversationId: "conversation-2", currentRevision: "2", draftId: "draft-2" }); };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "save_draft", args: { input: {} } })).resolves.toEqual({
      id: 1,
      ok: false,
      error: { code: "draft-moved", message: "Browser operation failed.", conversationId: "conversation-2", currentRevision: "2", draftId: "draft-2" },
    });
  });

  it("keeps the retryable update-in-progress code for notification dismissals", async () => {
    const session = new FakeSession();
    session.mutate = async () => { throw new CoreRejectedError("update-in-progress"); };
    const targets = [{ sourceDeviceId: "phone-1", notificationKey: "key-1", lifetime: "lifetime-1" }];
    await expect(dispatchBrowserRpc(session, { id: 1, command: "dismiss_notifications", args: { targets } })).resolves.toEqual({
      id: 1,
      ok: false,
      error: { code: "update-in-progress", message: "Browser operation failed." },
    });
  });

  it("does not expose malformed draft error details through the browser RPC", async () => {
    const session = new FakeSession();
    session.mutate = async () => { throw new CoreRejectedError("draft-moved", { conversationId: "conversation\n2", currentRevision: "01", draftId: "x".repeat(129) }); };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "save_draft", args: { input: {} } })).resolves.toEqual({
      id: 1,
      ok: false,
      error: { code: "draft-moved", message: "Browser operation failed." },
    });
  });

  it("preserves every message and attachment while bounding optional image preview work", async () => {
    const session = new FakeSession();
    const attachments = Array.from({ length: 33 }, (_, index) => ({ id: `image-${index}`, mediaType: "image/png", state: "ready" }));
    session.snapshot = { activeConversationId: "conversation", conversations: [{ id: "conversation", messages: attachments.map((attachment, index) => ({ id: `message-${index}`, attachments: [attachment] })) }] };
    let previews = 0;
    (session as HostSession).previewAttachment = async () => { previews += 1; return "data:image/png;base64,cHJldmlldw=="; };
    const response = await dispatchBrowserRpc(session, { id: 1, command: "load_state", args: {} });
    expect(response).toMatchObject({ ok: true });
    if (!response.ok) throw new Error("expected state");
    const value = response.value as { conversations: Array<{ messages: Array<{ attachments: unknown[] }> }> };
    expect(value.conversations[0].messages).toHaveLength(33);
    expect(value.conversations[0].messages.every(message => message.attachments)).toBe(true);
    expect(previews).toBe(32);
  });

  it("enriches active draft image previews within the shared snapshot budget", async () => {
    const session = new FakeSession();
    const draftAttachments = Array.from({ length: 2 }, (_, index) => ({ id: `draft-image-${index}`, mediaType: "image/png", state: index === 0 ? "uploading" : "ready" }));
    const messageAttachments = Array.from({ length: 32 }, (_, index) => ({ id: `message-image-${index}`, mediaType: "image/png", state: "ready" }));
    session.snapshot = {
      activeConversationId: "conversation",
      draft: { id: "draft", attachments: draftAttachments },
      conversations: [{ id: "conversation", messages: messageAttachments.map(attachment => ({ attachments: [attachment] })) }],
    };
    session.previewAttachment = vi.fn(async () => "data:image/png;base64,cHJldmlldw==");

    const response = await dispatchBrowserRpc(session, { id: 1, command: "load_state", args: {} });

    expect(response).toMatchObject({ ok: true, value: { draft: { attachments: [
      { id: "draft-image-0", previewUrl: "data:image/png;base64,cHJldmlldw==" },
      { id: "draft-image-1", previewUrl: "data:image/png;base64,cHJldmlldw==" },
    ] } } });
    expect(session.previewAttachment).toHaveBeenCalledTimes(32);
  });

  it("enriches saved draft image previews through the host dispatch", async () => {
    const session = new FakeSession();
    const attachment = { id: "00000000-0000-0000-0000-000000000001", mediaType: "image/png", state: "uploading" };
    session.previewAttachment = vi.fn(async () => "data:image/png;base64,cHJldmlldw==");
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      return { id: "draft", attachments: [attachment] };
    };

    await expect(dispatchBrowserRpc(session, { id: 1, command: "save_draft", args: { input: {} } })).resolves.toMatchObject({
      ok: true,
      value: { attachments: [{ id: attachment.id, previewUrl: "data:image/png;base64,cHJldmlldw==" }] },
    });
    expect(session.previewAttachment).toHaveBeenCalledWith(attachment.id);
  });

  it("enriches active draft previews but not messages in metadata-only snapshots", async () => {
    const session = new FakeSession();
    const draftId = "00000000-0000-0000-0000-000000000001";
    const messageId = "00000000-0000-0000-0000-000000000002";
    session.snapshot = {
      draft: { attachments: [{ id: draftId, mediaType: "image/png", state: "ready" }] },
      activeConversationId: "conversation",
      conversations: [{ id: "conversation", messages: [{ attachments: [{ id: messageId, mediaType: "image/png", state: "ready" }] }] }],
    };
    session.previewAttachment = vi.fn(async id => `data:image/png;base64,${id}`);

    const response = await dispatchBrowserRpc(session, { id: 1, command: "load_state", args: { metadataOnly: true } });

    expect(response).toMatchObject({ ok: true, value: { draft: { attachments: [{ id: draftId, previewUrl: `data:image/png;base64,${draftId}` }] } } });
    expect(session.previewAttachment).toHaveBeenCalledWith(draftId);
    expect(session.previewAttachment).not.toHaveBeenCalledWith(messageId);
  });

  it("uses the smaller preview budget for an older history page", async () => {
    const session = new FakeSession();
    const attachments = Array.from({ length: 13 }, (_, index) => ({ id: `image-${index}`, mediaType: "image/png", state: "ready" }));
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      return command === "load_history" ? { messages: attachments.map((attachment, index) => ({ id: `message-${index}`, attachments: [attachment] })) } : { command };
    };
    let previews = 0;
    session.previewAttachment = async () => { previews += 1; return "data:image/png;base64,cHJldmlldw=="; };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "load_history", args: { conversationId: "conversation", beforeMessageId: "message" } })).resolves.toMatchObject({ ok: true });
    expect(previews).toBe(12);
  });

  it("attaches two ports to one session and broadcasts only after a mutation", async () => {
    const session = new FakeSession();
    let boots = 0;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => { boots++; return session; } });
    const first = port();
    const second = port();
    await Promise.all([host.attach(first), host.attach(second)]);
    first.emit({ id: 1, command: "save_draft", args: { input: {} } });
    await eventually(() => second.messages.some(message => typeof message === "object" && message !== null && "event" in message && message.event === "changed"));
    expect(boots).toBe(1);
    expect(second.messages).toContainEqual({ event: "changed" });
  });

  it("balances one retained media resource lease per port close", async () => {
    const session = new FakeSession();
    const id = "00000000-0000-0000-0000-000000000001";
    session.openMediaAttachment = async () => ({ bytes: new Uint8Array([1]), displayName: "image.jpg", type: "image/jpeg" });
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const first = port();
    const second = port();
    await Promise.all([host.attach(first), host.attach(second)]);
    first.emit({ id: 1, command: "open_media", args: { id } });
    second.emit({ id: 2, command: "open_media", args: { id } });
    await eventually(() => first.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1)
      && second.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));
    first.emit({ id: 3, command: "close_media", args: { id } });
    second.emit({ id: 4, command: "close_media", args: { id } });
    await eventually(() => session.calls.filter(call => call.command === "release_attachment_ciphertext").length === 2);
    expect(session.calls.filter(call => call.command === "release_attachment_ciphertext")).toEqual([
      { command: "release_attachment_ciphertext", args: { id }, mutation: true },
      { command: "release_attachment_ciphertext", args: { id }, mutation: true },
    ]);
  });

  it("detaches a port even when releasing one of its media leases fails", async () => {
    const session = new FakeSession();
    const id = "00000000-0000-0000-0000-000000000001";
    session.openMediaAttachment = async () => ({ bytes: new Uint8Array([1]), displayName: "image.jpg", type: "image/jpeg" });
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      if (command === "release_attachment_ciphertext") throw new CoreRejectedError("media-pending");
      return { command };
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "open_media", args: { id } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));

    attached.emit({ id: 2, command: "disconnect", args: {} });
    await eventually(() => attached.closed);
    expect(attached.messages).toContainEqual({ event: "stopped", reason: "disconnected" });
  });

  it("broadcasts draft deletion after its checkpointed mutation succeeds", async () => {
    const session = new FakeSession();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const first = port();
    const second = port();
    await Promise.all([host.attach(first), host.attach(second)]);
    first.emit({ id: 1, command: "discard_draft", args: { input: { id: "draft", conversationId: "conversation", expectedRevision: "1" } } });
    await eventually(() => second.messages.some(message => typeof message === "object" && message !== null && "event" in message && message.event === "changed"));
    expect(session.calls).toContainEqual({ command: "discard_draft", args: { id: "draft", conversationId: "conversation", expectedRevision: "1" }, mutation: true });
  });

  it("notifies other windows after a persisted draft move rejection", async () => {
    const session = new FakeSession();
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      throw new CoreRejectedError("draft-moved", { conversationId: "conversation-2", currentRevision: "2", draftId: "draft-2" });
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const first = port();
    const second = port();
    await Promise.all([host.attach(first), host.attach(second)]);
    first.emit({ id: 1, command: "send_draft", args: { input: {} } });
    await eventually(() => second.messages.some(message => typeof message === "object" && message !== null && "event" in message && message.event === "changed"));
    expect(first.messages).toContainEqual(expect.objectContaining({ id: 1, ok: false, error: expect.objectContaining({ code: "draft-moved" }) }));
  });

  it("routes local draft sends through the network dispatch and blocks unavailable producers before preparation", async () => {
    const session = new FakeSession();
    const sendDraft = vi.fn(async (args: Record<string, unknown>) => {
      const input = args.input as Record<string, unknown>;
      const prepared = await session.mutate("_worker_draft_prepare_send", { input });
      const gate = await session.mutate("_worker_draft_begin_send", { draftId: (prepared as { id: string }).id, expectedRevision: (prepared as { expectedRevision: string }).expectedRevision });
      if ((gate as { remote: unknown }).remote !== null) throw new Error("expected local draft");
      return session.mutate("send_draft", prepared as Record<string, unknown>);
    });
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      if (command === "_worker_draft_prepare_send") return { id: "draft", expectedRevision: "1", text: (args.input as { text: string }).text };
      if (command === "_worker_draft_begin_send") return { remote: null };
      return { command };
    };
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, producerReady: () => true, sendDraft } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "send_draft", args: { input: { text: "local" } } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));

    expect(sendDraft).toHaveBeenCalledWith({ input: { text: "local" } });
    expect(session.calls).toContainEqual({ command: "_worker_draft_prepare_send", args: { input: { text: "local" } }, mutation: true });
    expect(session.calls).toContainEqual({ command: "send_draft", args: { id: "draft", expectedRevision: "1", text: "local" }, mutation: true });

    const blockedSession = new FakeSession();
    const blockedSend = vi.fn(async () => undefined);
    const blockedHost = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => blockedSession,
      network: { start: async () => undefined, stop: async () => undefined, producerReady: () => false, sendDraft: blockedSend } as unknown as import("./host.js").BrowserNetwork,
    });
    const blocked = port();
    await blockedHost.attach(blocked);
    blocked.emit({ id: 2, command: "send_draft", args: { input: { text: "blocked", attachmentIds: ["attachment"] } } });
    await eventually(() => blocked.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));
    expect(blockedSend).not.toHaveBeenCalled();
    expect(blockedSession.calls).not.toContainEqual(expect.objectContaining({ command: "_worker_draft_prepare_send" }));
  });

  it.each([
    ["named", "group-route-not-owner", "choose Pixel 7 to message this group.", "group-route-not-owner", "choose Pixel 7 to message this group."],
    ["fallback", "group-route-not-owner", "the phone linked to this group isn't available.", "group-route-not-owner", "the phone linked to this group isn't available."],
    ["unknown code", "private-error", "secret", "unavailable", "Browser operation failed."],
    ["other allowed code", "invalid-recipient", "secret", "invalid-recipient", "Browser operation failed."],
    ["maximum length message", "group-route-not-owner", "x".repeat(512), "group-route-not-owner", "x".repeat(512)],
    ["long message", "group-route-not-owner", "x".repeat(513), "group-route-not-owner", "Browser operation failed."],
    ["non-string message", "group-route-not-owner", 42, "group-route-not-owner", "Browser operation failed."],
  ])("round trips a %s preparation rejection without starting an intent or transport", async (_case, code, message, expectedCode, expectedMessage) => {
    const wasm: EmscriptenCoreModule = {
      HEAPU8: new Uint8Array(1024), UTF8ToString: () => JSON.stringify({ ok: false, error: { code, message } }),
      _peppy_browser_alloc: () => 8, _peppy_browser_dispatch: () => 512,
      _peppy_browser_free_request: () => undefined, _peppy_browser_free_response: () => undefined,
    };
    const core = new BrowserCore(async () => wasm);
    const session = new FakeSession();
    const mutate = vi.fn((command: string, args: Record<string, unknown>) => core.invoke({ command, args }));
    const json = vi.fn();
    const discard = vi.fn();
    const synchronizeDraft = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: {
        start: async () => undefined, stop: async () => undefined, producerReady: () => true,
        sendDraft: async (args: Record<string, unknown>) => sendBrowserDraft({
          session: { mutate, signal: new AbortController().signal }, transport: { json, discard }, synchronizeDraft, args,
        }),
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    const input = { id: "00000000-0000-4000-8000-000000000001", expectedRevision: "3" };
    attached.emit({ id: 1, command: "send_draft", args: { input } });
    await eventually(() => response(attached, 1) !== undefined);
    expect(response(attached, 1)).toEqual({ id: 1, ok: false, error: { code: expectedCode, message: expectedMessage } });
    expect(mutate).toHaveBeenCalledTimes(1);
    expect(mutate).toHaveBeenCalledWith("_worker_draft_prepare_send", { input });
    expect(json).not.toHaveBeenCalled();
    expect(discard).not.toHaveBeenCalled();
    expect(synchronizeDraft).not.toHaveBeenCalled();
    await host.stop();
  });

  it("returns a preparation refusal without starting an intent or transport", async () => {
    const refusal = { accepted: false, status: "failed-before-submit", reason: "members_changed", revision: "3", group: { members: ["+14155552671", "+14155552672"], memberRevision: "4" } };
    const mutate = vi.fn(async () => refusal);
    const json = vi.fn();
    const discard = vi.fn();
    const synchronizeDraft = vi.fn();
    const input = { id: "00000000-0000-4000-8000-000000000001", expectedRevision: "3" };
    await expect(sendBrowserDraft({
      session: { signal: new AbortController().signal, mutate },
      transport: { json, discard },
      synchronizeDraft,
      args: { input },
    })).resolves.toEqual(refusal);
    expect(mutate).toHaveBeenCalledTimes(1);
    expect(mutate).toHaveBeenCalledWith("_worker_draft_prepare_send", { input });
    expect(json).not.toHaveBeenCalled();
    expect(discard).not.toHaveBeenCalled();
    expect(synchronizeDraft).not.toHaveBeenCalled();
  });

  it("passes an optional string reply target to the send gate and refuses other types", async () => {
    const draftId = "00000000-0000-4000-8000-000000000001";
    const calls: Array<{ command: string; args: Record<string, unknown> }> = [];
    const session = {
      signal: new AbortController().signal,
      async mutate(command: string, args: Record<string, unknown>) {
        calls.push({ command, args });
        if (command === "_worker_draft_prepare_send") return { ...(args.input as Record<string, unknown>), id: draftId, expectedRevision: "8" };
        if (command === "_worker_draft_begin_send") return { remote: null };
        return { accepted: true };
      },
    };

    await sendBrowserDraft({
      session,
      transport: { json: vi.fn(), discard: vi.fn() },
      synchronizeDraft: async () => undefined,
      args: { input: { id: draftId, expectedRevision: "8", replyTo: "message-1" } },
    });
    expect(calls.find(call => call.command === "_worker_draft_begin_send")?.args).toEqual(expect.objectContaining({ replyTo: "message-1" }));

    calls.length = 0;
    await expect(sendBrowserDraft({
      session,
      transport: { json: vi.fn(), discard: vi.fn() },
      synchronizeDraft: async () => undefined,
      args: { input: { id: draftId, expectedRevision: "8", replyTo: 42 } },
    })).rejects.toEqual({ code: "invalid-request" });
    expect(calls).toEqual([]);

    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => new FakeSession() });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 3, command: "send_draft", args: { input: { text: "reply", replyTo: { id: "message-1" } } } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 3));
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 3, ok: false, error: expect.objectContaining({ code: "invalid-request" }) }));
  });

  it("syncs a route-canonicalized revision before the production send flow accepts it", async () => {
    const calls: string[] = [];
    let syncAttempts = 0;
    const session = {
      signal: new AbortController().signal,
      async mutate(command: string, args: Record<string, unknown>) {
        calls.push(command);
        if (command === "_worker_draft_prepare_send") {
          return { ...(args.input as Record<string, unknown>), id: "00000000-0000-4000-8000-000000000001", expectedRevision: "8" };
        }
        if (command === "_worker_draft_begin_send") {
          if (syncAttempts < 2) throw new CoreRejectedError("draft-not-synced");
          expect(args).toEqual({ draftId: "00000000-0000-4000-8000-000000000001", expectedRevision: "8" });
          return { remote: { draftId: "00000000-0000-4000-8000-000000000001", revisionId: "00000000-0000-4000-8000-000000000002", commandId: "00000000-0000-4000-8000-000000000003" } };
        }
        if (command === "_worker_draft_send_accepted") {
          expect(args).toEqual({ input: expect.objectContaining({ expectedRevision: "8" }), commandId: "00000000-0000-4000-8000-000000000003" });
          return { accepted: true };
        }
        throw new Error(`unexpected command ${command}`);
      },
    };
    const transport = {
      async json() {
        calls.push("accept");
        return { command_id: "00000000-0000-4000-8000-000000000003", duplicate: false };
      },
      async discard() { throw new Error("unexpected discard"); },
    };

    await expect(sendBrowserDraft({
      session,
      transport,
      synchronizeDraft: async () => { calls.push("sync"); syncAttempts += 1; },
      args: { input: { id: "00000000-0000-4000-8000-000000000001", expectedRevision: "7", gatewayId: "gateway", simId: "sim" } },
    })).resolves.toEqual({ accepted: true });

    expect(calls).toEqual([
      "_worker_draft_prepare_send",
      "sync",
      "_worker_draft_begin_send",
      "sync",
      "_worker_draft_begin_send",
      "accept",
      "_worker_draft_send_accepted",
    ]);
  });

  it("retries a not-yet-synced draft after syncing even when the revision is unchanged", async () => {
    const calls: string[] = [];
    let beginAttempts = 0;
    const session = {
      signal: new AbortController().signal,
      async mutate(command: string, args: Record<string, unknown>) {
        calls.push(command);
        if (command === "_worker_draft_prepare_send") {
          return { ...(args.input as Record<string, unknown>), id: "00000000-0000-4000-8000-000000000001", expectedRevision: "8" };
        }
        if (command === "_worker_draft_begin_send") {
          beginAttempts += 1;
          if (beginAttempts === 1) throw new CoreRejectedError("draft-not-synced");
          return { remote: { draftId: "00000000-0000-4000-8000-000000000001", revisionId: "00000000-0000-4000-8000-000000000002", commandId: "00000000-0000-4000-8000-000000000003" } };
        }
        if (command === "_worker_draft_send_accepted") return { accepted: true };
        throw new Error(`unexpected command ${command}`);
      },
    };
    const transport = {
      async json() {
        calls.push("accept");
        return { command_id: "00000000-0000-4000-8000-000000000003", duplicate: false };
      },
      async discard() { throw new Error("unexpected discard"); },
    };

    await expect(sendBrowserDraft({
      session,
      transport,
      synchronizeDraft: async () => { calls.push("sync"); },
      args: { input: { id: "00000000-0000-4000-8000-000000000001", expectedRevision: "8", gatewayId: "gateway", simId: "sim" } },
    })).resolves.toEqual({ accepted: true });

    expect(calls).toEqual([
      "_worker_draft_prepare_send",
      "_worker_draft_begin_send",
      "sync",
      "_worker_draft_begin_send",
      "accept",
      "_worker_draft_send_accepted",
    ]);
  });

  it("returns a sanitized synced-draft revision through the host without accepting", async () => {
    const session = new FakeSession();
    const sendSession = { mutate: (command: string, args: Record<string, unknown>) => session.mutate(command, args), signal: new AbortController().signal };
    const accept = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        producerReady: () => true,
        sendDraft: async () => sendBrowserDraft({
          session: sendSession,
          transport: { json: accept, discard: vi.fn() },
          synchronizeDraft: async () => undefined,
          args: { input: { id: "00000000-0000-4000-8000-000000000001", expectedRevision: "8" } },
        }),
      } as unknown as import("./host.js").BrowserNetwork,
    });
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      if (command === "_worker_draft_prepare_send") return args.input as import("./core.js").CoreResult;
      if (command === "_worker_draft_begin_send") throw new CoreRejectedError("draft-not-synced", { currentRevision: "8" });
      throw new Error(`unexpected command ${command}`);
    };
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "send_draft", args: { input: { id: "00000000-0000-4000-8000-000000000001", expectedRevision: "8" } } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));

    expect(attached.messages).toContainEqual({ id: 1, ok: false, error: { code: "draft-not-synced", message: "This draft could not be synced. Try sending again.", currentRevision: "8" } });
    expect(session.calls.filter(call => call.command === "_worker_draft_begin_send")).toHaveLength(2);
    expect(accept).not.toHaveBeenCalled();
  });

  it.each(["draft-send-unconfirmed", "draft-earlier-send-unconfirmed"])("surfaces %s without retrying or posting it", async (code) => {
    const session = new FakeSession();
    const accept = vi.fn();
    const synchronizeDraft = vi.fn();
    const sendSession = { mutate: (command: string, args: Record<string, unknown>) => session.mutate(command, args), signal: new AbortController().signal };
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      if (command === "_worker_draft_prepare_send") return args.input as import("./core.js").CoreResult;
      if (command === "_worker_draft_begin_send") throw Object.assign(new CoreRejectedError(code), { submittedRevision: "9", details: { submittedRevision: "9" } });
      throw new Error(`unexpected command ${command}`);
    };
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: {
        start: async () => undefined, stop: async () => undefined, producerReady: () => true,
        sendDraft: async (args: Record<string, unknown>) => sendBrowserDraft({
          session: sendSession, transport: { json: accept, discard: vi.fn() }, synchronizeDraft, args,
        }),
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "send_draft", args: { input: { id: "00000000-0000-4000-8000-000000000001", expectedRevision: "8" } } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(response(attached, 1)).toMatchObject({ id: 1, ok: false, error: { code } });
    expect((response(attached, 1) as { error: Record<string, unknown> }).error).not.toHaveProperty("submittedRevision");
    expect(session.calls.filter(call => call.command === "_worker_draft_begin_send")).toHaveLength(1);
    expect(synchronizeDraft).not.toHaveBeenCalled();
    expect(accept).not.toHaveBeenCalled();
  });

  it.each([
    { preparedRevision: "9", remoteDraft: "same", expected: "9" },
    { preparedRevision: "0", remoteDraft: "same", expected: undefined },
    { preparedRevision: "01", remoteDraft: "same", expected: undefined },
    { preparedRevision: "18446744073709551616", remoteDraft: "same", expected: undefined },
    { preparedRevision: "18446744073709551615", remoteDraft: "same", expected: "18446744073709551615" },
    { preparedRevision: "9", remoteDraft: "other", expected: undefined },
  ])("exposes only verified prepared revision $preparedRevision for $remoteDraft draft", async ({ preparedRevision, remoteDraft, expected }) => {
    const draftId = "00000000-0000-4000-8000-000000000001";
    const session = new FakeSession();
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      if (command === "_worker_draft_prepare_send") return { ...(args.input as Record<string, unknown>), expectedRevision: preparedRevision };
      if (command === "_worker_draft_begin_send") return { remote: { draftId: remoteDraft === "same" ? draftId : "00000000-0000-4000-8000-000000000004", revisionId: "00000000-0000-4000-8000-000000000002", commandId: "00000000-0000-4000-8000-000000000003" } };
      throw new Error(`unexpected command ${command}`);
    };
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: {
        start: async () => undefined, stop: async () => undefined, producerReady: () => true,
        sendDraft: async (args: Record<string, unknown>) => sendBrowserDraft({
          session: { mutate: (command, input) => session.mutate(command, input), signal: new AbortController().signal },
          transport: { json: async () => { throw new TransportError("offline"); }, discard: vi.fn() },
          synchronizeDraft: async () => undefined, args,
        }),
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "send_draft", args: { input: { id: draftId, expectedRevision: "8" } } });
    await eventually(() => response(attached, 1) !== undefined);
    expect(response(attached, 1)).toEqual({ id: 1, ok: false, error: {
      code: "draft-send-unconfirmed", message: "The earlier send has not been confirmed.",
      ...(expected === undefined ? {} : { submittedRevision: expected }),
    } });
    await host.stop();
  });

  it.each([
    { revision: "8", expected: { currentRevision: "8" } },
    { revision: "08", expected: {} },
  ])("sanitizes cleared-by-send revision $revision through save RPC", async ({ revision, expected }) => {
    const session = new FakeSession();
    session.mutate = async () => {
      throw new CoreRejectedError("draft-cleared-by-send", { currentRevision: revision, draftId: "secret-draft", conversationId: "secret-conversation" });
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "save_draft", args: { input: { id: "00000000-0000-4000-8000-000000000001", expectedRevision: "7" } } });
    await eventually(() => response(attached, 1) !== undefined);
    expect(response(attached, 1)).toEqual({
      id: 1, ok: false, error: { code: "draft-cleared-by-send", message: "Browser operation failed.", ...expected },
    });
    await host.stop();
  });

  it("does not accept when content changes during the preflight sync", async () => {
    const draftId = "00000000-0000-4000-8000-000000000001";
    const accept = vi.fn();
    const session = {
      signal: new AbortController().signal,
      async mutate(command: string, args: Record<string, unknown>) {
        if (command === "_worker_draft_prepare_send") return { ...(args.input as Record<string, unknown>), id: draftId, expectedRevision: "8" };
        if (command === "_worker_draft_begin_send") throw new CoreRejectedError("stale-draft", { currentRevision: "9" });
        throw new Error(`unexpected command ${command}`);
      },
    };

    await expect(sendBrowserDraft({
      session,
      transport: { json: accept, discard: vi.fn() },
      synchronizeDraft: async () => undefined,
      args: { input: { id: draftId, expectedRevision: "7" } },
    })).rejects.toMatchObject({ code: "stale-draft", details: { currentRevision: "9" } });
    expect(accept).not.toHaveBeenCalled();
  });

  it("does not accept through the production send flow when route preflight rejects", async () => {
    const accept = vi.fn();
    const synchronizeDraft = vi.fn();
    const session = {
      signal: new AbortController().signal,
      async mutate(command: string) {
        if (command === "_worker_draft_prepare_send") throw new CoreRejectedError("invalid-route");
        throw new Error(`unexpected command ${command}`);
      },
    };

    await expect(sendBrowserDraft({
      session,
      transport: { json: accept, discard: vi.fn() },
      synchronizeDraft,
      args: { input: { expectedRevision: "7" } },
    })).rejects.toMatchObject({ code: "invalid-route" });
    expect(accept).not.toHaveBeenCalled();
    expect(synchronizeDraft).not.toHaveBeenCalled();
  });

  it("reuses an existing send intent after ambiguous acceptance without auto-aborting it", async () => {
    const draftId = "00000000-0000-4000-8000-000000000001";
    const revisionId = "00000000-0000-4000-8000-000000000002";
    const commandId = "00000000-0000-4000-8000-000000000003";
    const calls: string[] = [];
    const session = {
      signal: new AbortController().signal,
      async mutate(command: string, args: Record<string, unknown>) {
        calls.push(command);
        if (command === "_worker_draft_prepare_send") return { ...(args.input as Record<string, unknown>), id: draftId };
        if (command === "_worker_draft_begin_send") return { remote: { draftId, revisionId, commandId } };
        if (command === "_worker_draft_send_accepted") return { accepted: true };
        throw new Error(`unexpected command ${command}`);
      },
    };
    const accept = vi.fn()
      .mockRejectedValueOnce(new TransportError("offline"))
      .mockResolvedValueOnce({ command_id: commandId, duplicate: true });
    const request = {
      session,
      transport: { json: accept, discard: vi.fn() },
      synchronizeDraft: vi.fn(),
      args: { input: { id: draftId, expectedRevision: "8" } },
    };

    await expect(sendBrowserDraft(request)).rejects.toMatchObject({ code: "draft-send-unconfirmed" });
    await expect(sendBrowserDraft(request)).resolves.toEqual({ accepted: true });
    expect(request.synchronizeDraft).not.toHaveBeenCalled();
    expect(calls).not.toContain("_worker_draft_abort_send_intent");
    expect(accept).toHaveBeenCalledTimes(2);
  });

  it.each(["lost-response", "queue-failure", "review", "cancelled", "sync-offline", "terminal", "authorization"] as const)("reports %s through worker dispatch", async (scenario) => {
    const session = new FakeSession();
    const controller = new AbortController();
    if (scenario === "cancelled") controller.abort();
    const signal = controller.signal;
    const draftId = "00000000-0000-4000-8000-000000000001";
    const commandId = "00000000-0000-4000-8000-000000000003";
    const accept = vi.fn(async () => {
      if (scenario === "lost-response") throw new TransportError("offline");
      if (scenario === "terminal") throw new TransportError("status", 409, "draft_revision_not_head");
      if (scenario === "authorization") throw new TransportError("status", 403);
      return { command_id: commandId, duplicate: false };
    });
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      if (command === "_worker_draft_prepare_send") return scenario === "sync-offline" ? { ...(args.input as Record<string, unknown>), expectedRevision: "9" } : args.input as import("./core.js").CoreResult;
      if (command === "_worker_draft_begin_send") {
        if (scenario === "review") throw new CoreRejectedError("draft-review-required");
        return { remote: { draftId, revisionId: "00000000-0000-4000-8000-000000000002", commandId } };
      }
      if (command === "_worker_draft_send_accepted") throw new CoreRejectedError("invalid-route");
      if (command === "_worker_draft_abort_send_intent") return {};
      throw new Error(`unexpected command ${command}`);
    };
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: {
        start: async () => undefined, stop: async () => undefined, producerReady: () => true,
        sendDraft: async (args: Record<string, unknown>) => sendBrowserDraft({
          session: { mutate: (command, input) => session.mutate(command, input), signal },
          transport: { json: accept, discard: vi.fn() }, synchronizeDraft: async () => { if (scenario === "sync-offline") throw new TransportError("offline"); }, args,
        }),
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "send_draft", args: { input: { id: draftId, expectedRevision: "8" } } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 1, ok: false, error: expect.objectContaining({
      code: scenario === "review" ? "draft-review-required" : scenario === "cancelled" || scenario === "sync-offline" ? "draft-sync-offline" : scenario === "terminal" ? "draft-revision-not-head" : "draft-send-unconfirmed",
    }) }));
    if (scenario === "queue-failure") expect(response(attached, 1)).toMatchObject({ error: { submittedRevision: "8" } });
    expect(accept).toHaveBeenCalledTimes(scenario === "review" || scenario === "cancelled" || scenario === "sync-offline" ? 0 : 1);
    expect(session.calls.some(call => call.command === "_worker_draft_abort_send_intent")).toBe(scenario === "terminal");
    await host.stop();
  });

  it.each([
    { status: 409, code: "draft_already_sent" },
    { status: 410, code: "draft_sent" },
    { status: 410, code: "draft_discarded" },
    { status: 410, code: "draft_expired" },
  ])("preserves terminal $code and aborts its matching intent", async ({ status, code }) => {
    const draftId = "00000000-0000-4000-8000-000000000001";
    const revisionId = "00000000-0000-4000-8000-000000000002";
    const commandId = "00000000-0000-4000-8000-000000000003";
    const session = new FakeSession();
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      if (command === "_worker_draft_prepare_send") return args.input as import("./core.js").CoreResult;
      if (command === "_worker_draft_begin_send") return { remote: { draftId, revisionId, commandId } };
      if (command === "_worker_draft_abort_send_intent") return {};
      throw new Error(`unexpected command ${command}`);
    };
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: {
        start: async () => undefined, stop: async () => undefined, producerReady: () => true,
        sendDraft: async (args: Record<string, unknown>) => sendBrowserDraft({
          session: { mutate: (command, input) => session.mutate(command, input), signal: new AbortController().signal },
          transport: { json: async () => { throw new TransportError("status", status, code); }, discard: vi.fn() },
          synchronizeDraft: async () => undefined, args,
        }),
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "send_draft", args: { input: { id: draftId, expectedRevision: "8" } } });
    await eventually(() => response(attached, 1) !== undefined);
    expect(response(attached, 1)).toEqual(expect.objectContaining({ id: 1, ok: false, error: expect.objectContaining({ code }) }));
    expect(session.calls.filter(call => call.command === "_worker_draft_abort_send_intent")).toEqual([
      { command: "_worker_draft_abort_send_intent", args: { draftId, commandId }, mutation: true },
    ]);
    await host.stop();
  });

  it("locks all ports and terminates the worker without restoring a live filesystem", async () => {
    const session = new FakeSession();
    let terminated = false;
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, terminate: () => { terminated = true; } });
    const first = port();
    const second = port();
    await host.attach(first);
    await host.attach(second);
    first.emit({ id: 3, command: "lock_sync", args: {} });
    await eventually(() => terminated);
    expect(session.phase).toBe("closed");
    expect(first.closed).toBe(true);
    expect(second.closed).toBe(true);
    expect(terminated).toBe(true);
  });

  it("stops all ports after a fatal session failure", async () => {
    const session = new FakeSession();
    let reportFatal!: (error: Error) => void;
    let terminated = false;
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async (_signal, onFatal) => { reportFatal = onFatal; return session; },
      terminate: () => { terminated = true; },
    });
    const attached = port();
    await host.attach(attached);
    const diagnostic = vi.spyOn(console, "error").mockImplementation(() => undefined);
    try {
      reportFatal(new BrowserCoreError("core-error", { draftId: "secret-draft" }));
      await eventually(() => terminated);
      expect(attached.closed).toBe(true);
      expect(terminated).toBe(true);
      expect(diagnostic).toHaveBeenCalledWith("Browser worker fatal", "core-runtime-failure");
      expect(diagnostic.mock.calls.flat().join(" ")).not.toContain("secret-draft");
    } finally {
      diagnostic.mockRestore();
    }
  });

  it("overlays a pending epoch mismatch and routes a ready-session passphrase to manual rotation", async () => {
    const session = new FakeSession();
    const unlockNewEpoch = vi.fn(async () => undefined);
    const network = {
      start: async () => undefined, stop: async () => undefined,
      epochStatus: () => "needs-unlock" as const, unlockNewEpoch,
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: network as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "load_state", args: {} });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 1, ok: true, value: expect.objectContaining({ encryption: { state: "mismatch" } }) }));
    expect(session.phase).toBe("ready");
    attached.emit({ id: 2, command: "unlock", args: { passphrase: "manual-passphrase" } });
    await eventually(() => unlockNewEpoch.mock.calls.length === 1);
    expect(unlockNewEpoch).toHaveBeenCalledWith("manual-passphrase");
    expect(session.phase).toBe("ready");
  });

  it.each([
    "enrollment_discover",
    "enrollment_status",
    "enrollment_generate_secret",
    "enrollment_management",
  ])("does not broadcast or start sync after the read-only %s request", async command => {
    const session = new FakeSession();
    const start = vi.fn(async () => undefined);
    const network = {
      start,
      stop: async () => undefined,
      enrollmentDiscover: async () => ({ mode: "community" as const, stage: "ready" as const }),
      enrollmentStatus: async () => ({ mode: "community" as const, stage: "ready" as const }),
      enrollmentGenerateSecret: async () => "generated-passphrase",
      enrollmentManagement: async () => ({ vault_id: "00000000-0000-0000-0000-000000000001", devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 }),
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: network as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);
    const startsAtAttach = start.mock.calls.length;

    attached.emit({ id: 1, command, args: {} });

    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).not.toContainEqual({ event: "changed" });
    expect(start).toHaveBeenCalledTimes(startsAtAttach);
  });

  it("lets a subscribed UI reload enrollment and app state once after an enrollment mutation", async () => {
    const session = new FakeSession();
    session.snapshot = { version: "1", connection: { state: "connected" }, conversations: [] };
    const network = {
      start: async () => undefined,
      stop: async () => undefined,
      enrollmentAddPhone: async () => ({ mode: "community" as const, stage: "waiting_phone" as const }),
      enrollmentStatus: async () => ({ mode: "community" as const, stage: "waiting_phone" as const }),
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: network as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    const originalPostMessage = attached.postMessage.bind(attached);
    let changedEvents = 0;
    attached.postMessage = message => {
      originalPostMessage(message);
      if (typeof message !== "object" || message === null || !("event" in message) || message.event !== "changed") return;
      changedEvents += 1;
      if (changedEvents <= 5) {
        attached.emit({ id: 100 + changedEvents * 2, command: "enrollment_status", args: {} });
        attached.emit({ id: 101 + changedEvents * 2, command: "load_state", args: {} });
      }
    };
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_add_phone", args: { method: "shared_secret" } });

    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 103));
    expect(changedEvents).toBe(1);
    expect(attached.messages).toContainEqual({
      id: 103,
      ok: true,
      value: expect.objectContaining({ version: "1", connection: { state: "connected" } }),
    });
  });

  it("routes approval without accepting or forwarding a passphrase", async () => {
    const session = new FakeSession();
    const enrollmentApprove = vi.fn(async () => ({ mode: "community" as const, stage: "waiting_phone" as const }));
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, enrollmentApprove } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_approve", args: { passphrase: "must-not-reach-network" } });

    await eventually(() => enrollmentApprove.mock.calls.length === 1);
    expect(enrollmentApprove).toHaveBeenCalledWith();
  });

  it("routes owner promotion through the private secret RPC", async () => {
    const enrollmentPromoteOwner = vi.fn(async (_passphrase: string) => ({ outcome: "promoted" as const }));
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => new FakeSession(),
      network: { start: async () => undefined, stop: async () => undefined, enrollmentPromoteOwner } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "enrollment_promote_owner", args: { passphrase: "private phrase" } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(enrollmentPromoteOwner).toHaveBeenCalledWith("private phrase");
    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: { outcome: "promoted" } });
    expect(JSON.stringify(attached.messages)).not.toContain("private phrase");
  });

  it("clears remembered recovery before sending hosted sign-out", async () => {
    const session = new FakeSession();
    const events: string[] = [];
    session.clearRememberedUnlock = async () => { events.push("clear"); };
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        enrollmentSignOut: async () => { events.push("signout"); },
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_sign_out", args: {} });

    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(events).toEqual(["clear", "signout"]);
    expect(session.phase).toBe("ready");
  });

  it("stops after Lock even when remembered recovery cannot clear", async () => {
    const session = new FakeSession();
    session.clearRememberedUnlock = async () => { throw new Error("storage unavailable"); };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);
    const otherTab = port();
    await host.attach(otherTab);

    attached.emit({ id: 1, command: "lock_sync", args: {} });

    await eventually(() => attached.closed);
    expect(attached.messages).toContainEqual({ id: 1, ok: false, error: { code: "recovery-clear-failed", message: "Browser recovery could not be forgotten." } });
    expect(attached.messages).toContainEqual({ event: "stopped", reason: "locked-recovery-clear-failed" });
    expect(otherTab.messages).toContainEqual({ event: "stopped", reason: "locked-recovery-clear-failed" });
    expect(session.phase).toBe("closed");
  });

  it("forgets recovery when a core operation reports this device revoked", async () => {
    const session = new FakeSession();
    const clearRememberedUnlock = vi.fn(async () => undefined);
    session.clearRememberedUnlock = clearRememberedUnlock;
    const query = session.query.bind(session);
    session.query = async (command, args) => {
      if (command === "snapshot") throw { code: "device-revoked" };
      return query(command, args);
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "load_state", args: {} });

    await eventually(() => attached.messages.some(message => (message as { id?: number }).id === 1));
    expect(clearRememberedUnlock).toHaveBeenCalledOnce();
  });

  it("does not report hosted sign-out success when remembered recovery cannot clear", async () => {
    const session = new FakeSession();
    session.clearRememberedUnlock = async () => { throw new Error("storage unavailable"); };
    const enrollmentSignOut = vi.fn(async () => undefined);
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, enrollmentSignOut } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_sign_out", args: {} });

    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual({ id: 1, ok: false, error: { code: "recovery-clear-failed", message: "Browser recovery could not be forgotten." } });
    expect(enrollmentSignOut).toHaveBeenCalledTimes(1);
  });

  it("validates and forwards waiting-only enrollment cancellation", async () => {
    const session = new FakeSession();
    const enrollmentCancel = vi.fn(async (options?: { waitingOnly?: boolean }) => options?.waitingOnly ? { mode: "community" as const, stage: "verify_phone" as const } : undefined);
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, enrollmentCancel } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_cancel", args: { waitingOnly: true } });
    attached.emit({ id: 2, command: "enrollment_cancel", args: { waitingOnly: "true" } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));

    expect(enrollmentCancel).toHaveBeenCalledWith({ waitingOnly: true });
    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: { mode: "community", stage: "verify_phone" } });
    expect(attached.messages).toContainEqual({ id: 2, ok: false, error: expect.objectContaining({ code: "invalid-request" }) });
  });

  it.each([
    ["enrollment_create_owner", { passphrase: "manual-passphrase" }],
    ["enrollment_connect_shared_secret", { passphrase: "manual-passphrase" }],
    ["enrollment_create_vault", { username: "taylor", adminPassword: "password-password", passphrase: "manual-passphrase" }],
  ])("starts sync when %s activates a ready session", async (command, args) => {
    const session = new FakeSession();
    session.phase = "unenrolled";
    const start = vi.fn(async () => undefined);
    const activate = async () => {
      session.phase = "ready";
      return { mode: "community" as const, stage: "ready" as const };
    };
    const network = {
      start,
      stop: async () => undefined,
      enrollmentCreateOwner: activate,
      enrollmentConnectSharedSecret: activate,
      enrollmentCreateVault: activate,
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: network as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command, args });

    await eventually(() => start.mock.calls.length === 1);
    expect(attached.messages).toContainEqual({ event: "changed" });
  });

  it("does not start sync when an activating enrollment mutation returns an error view", async () => {
    const session = new FakeSession();
    session.phase = "unenrolled";
    const start = vi.fn(async () => undefined);
    const network = {
      start,
      stop: async () => undefined,
      enrollmentCreateOwner: async () => {
        session.phase = "ready";
        return { mode: "community" as const, stage: "error" as const, errorCode: "activation-failed" };
      },
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: network as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_create_owner", args: { passphrase: "manual-passphrase" } });

    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 1, ok: true, value: expect.objectContaining({ stage: "error" }) }));
    expect(start).not.toHaveBeenCalled();
  });

  it("starts sync exactly once for a ready computer confirmation, but not for waiting or error views", async () => {
    const session = new FakeSession();
    session.phase = "unenrolled";
    const start = vi.fn(async () => undefined);
    const enrollmentConfirmComputer = vi.fn(async () => {
      session.phase = "ready";
      return { mode: "community" as const, stage: "computer_connected" as const, computerClaimant: true };
    });
    const enrollmentStatus = vi.fn(async () => ({ mode: "community" as const, stage: "computer_connected" as const, computerClaimant: true }));
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start, stop: async () => undefined, enrollmentConfirmComputer, enrollmentStatus } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_confirm_computer", args: {} });
    await eventually(() => start.mock.calls.length === 1);
    expect(start).toHaveBeenCalledTimes(1);
    await eventually(() => session.calls.some(call => call.command === "search_local"));
    attached.emit({ id: 2, command: "enrollment_status", args: {} });
    await eventually(() => response(attached, 2) !== undefined);
    expect(response(attached, 2)).toMatchObject({ ok: true, value: { stage: "computer_connected" } });

    const waitingSession = new FakeSession();
    waitingSession.phase = "unenrolled";
    const waitingStart = vi.fn(async () => undefined);
    const waiting = new BrowserWorkerHost({ locks: locks(), boot: async () => waitingSession, network: { start: waitingStart, stop: async () => undefined, enrollmentConfirmComputer: async () => ({ mode: "community" as const, stage: "computer_waiting" as const }) } as unknown as import("./host.js").BrowserNetwork });
    const waitingPort = port();
    await waiting.attach(waitingPort);
    waitingPort.emit({ id: 1, command: "enrollment_confirm_computer", args: {} });
    await eventually(() => response(waitingPort, 1) !== undefined);
    expect(waitingStart).not.toHaveBeenCalled();

    const errorSession = new FakeSession();
    errorSession.phase = "unenrolled";
    const errorStart = vi.fn(async () => undefined);
    const error = new BrowserWorkerHost({ locks: locks(), boot: async () => errorSession, network: { start: errorStart, stop: async () => undefined, enrollmentConfirmComputer: async () => ({ mode: "community" as const, stage: "error" as const, errorCode: "failed" }) } as unknown as import("./host.js").BrowserNetwork });
    const errorPort = port();
    await error.attach(errorPort);
    errorPort.emit({ id: 1, command: "enrollment_confirm_computer", args: {} });
    await eventually(() => response(errorPort, 1) !== undefined);
    expect(errorStart).not.toHaveBeenCalled();
  });

  it("coalesces accepted computer activations while startup is pending and rejects late startup after terminal stop", async () => {
    const session = new FakeSession();
    session.phase = "unenrolled";
    const startup = deferred();
    const start = vi.fn(() => startup.promise);
    const enrollmentConfirmComputer = vi.fn(async () => {
      session.phase = "ready";
      return { mode: "community" as const, stage: "computer_connected" as const, computerClaimant: true };
    });
    let fatal!: (error: Error) => void;
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async (_signal, onFatal) => { fatal = onFatal; return session; },
      network: {
        start,
        stop: async () => undefined,
        enrollmentConfirmComputer,
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_confirm_computer", args: {} });
    await eventually(() => start.mock.calls.length === 1);
    attached.emit({ id: 2, command: "enrollment_confirm_computer", args: {} });
    await eventually(() => enrollmentConfirmComputer.mock.calls.length === 2);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(enrollmentConfirmComputer).toHaveBeenCalledTimes(2);
    expect(start).toHaveBeenCalledTimes(1);
    const lifecycle = host as unknown as { networkStarted: boolean; producerAdmissionReady: boolean };
    expect(lifecycle.networkStarted).toBe(false);
    expect(lifecycle.producerAdmissionReady).toBe(false);

    fatal(new Error("terminal"));
    await eventually(() => attached.closed);
    startup.release();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(start).toHaveBeenCalledTimes(1);
    expect(lifecycle.networkStarted).toBe(false);
    expect(lifecycle.producerAdmissionReady).toBe(false);
    expect(session.calls.filter(call => call.command === "search_local")).toEqual([]);

    const replacement = port();
    await host.attach(replacement);
    expect(replacement.closed).toBe(true);
  });

  it("acknowledges only a valid hosted CSRF callback", async () => {
    const setCsrf = vi.fn();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => new FakeSession(), network: { start: async () => undefined, stop: async () => undefined, enrollmentSetHostedCsrf: setCsrf } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "enrollment_set_hosted_csrf", args: { csrf: "csrf" } });
    attached.emit({ id: 2, command: "enrollment_set_hosted_csrf", args: {} });
    attached.emit({ id: 3, command: "enrollment_set_hosted_csrf", args: { csrf: "" } });
    await eventually(() => response(attached, 3) !== undefined);
    expect(setCsrf).toHaveBeenCalledTimes(1);
    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: undefined });
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 2, ok: false, error: expect.objectContaining({ code: "invalid-request" }) }));
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 3, ok: false, error: expect.objectContaining({ code: "invalid-request" }) }));
  });

  it("does not start sync or broadcast when an activating enrollment mutation fails", async () => {
    const session = new FakeSession();
    session.phase = "unenrolled";
    const start = vi.fn(async () => undefined);
    const network = {
      start,
      stop: async () => undefined,
      enrollmentCreateOwner: async () => { throw new Error("failed activation"); },
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: network as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_create_owner", args: { passphrase: "manual-passphrase" } });

    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 1, ok: false }));
    expect(attached.messages).not.toContainEqual({ event: "changed" });
    expect(start).not.toHaveBeenCalled();
  });

  it("preserves setup-window closure when an enrollment mutation throws", async () => {
    const session = new FakeSession();
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, enrollmentCreateOwner: async () => { throw { code: "setup_window_closed" }; } } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "enrollment_create_owner", args: { passphrase: "manual-passphrase" } });

    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual({ id: 1, ok: false, error: expect.objectContaining({ code: "setup_window_closed" }) });
  });

  it("replies to enrollment cancellation before terminally stopping a closed session", async () => {
    const session = new FakeSession();
    const network = {
      start: async () => undefined, stop: async () => undefined,
      enrollmentCancel: async () => { session.phase = "closed"; },
    };
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: network as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "enrollment_cancel", args: {} });
    await eventually(() => attached.closed);
    const reply = attached.messages.findIndex(message => typeof message === "object" && message !== null && "id" in message && message.id === 1);
    const stopped = attached.messages.findIndex(message => typeof message === "object" && message !== null && "event" in message && message.event === "stopped");
    expect(reply).toBeGreaterThanOrEqual(0);
    expect(stopped).toBeGreaterThan(reply);
  });

  it("routes management RPCs only through the browser network adapter", async () => {
    const session = new FakeSession();
    const enrollmentManagement = vi.fn(async () => ({ vault_id: "00000000-0000-0000-0000-000000000001", devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 }));
    const enrollmentRevokeDevice = vi.fn(async () => ({ vault_id: "00000000-0000-0000-0000-000000000001", devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 }));
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start: async () => undefined, stop: async () => undefined, enrollmentManagement, enrollmentRevokeDevice } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "enrollment_management", args: {} });
    attached.emit({ id: 2, command: "enrollment_revoke_device", args: { deviceId: "00000000-0000-0000-0000-000000000002" } });
    await eventually(() => enrollmentRevokeDevice.mock.calls.length === 1);
    expect(enrollmentManagement).toHaveBeenCalledOnce();
    expect(enrollmentRevokeDevice).toHaveBeenCalledWith("00000000-0000-0000-0000-000000000002");
    // Revoking a device reads the session's own identity to decide whether the wipe applies; that read is not a mutation.
    expect(session.calls.filter(call => call.command !== "search_local" && !(call.command === "_worker_identity_metadata" && call.mutation === false))).toEqual([]);
  });

  it("routes roster reads and revocation through the device-authenticated network adapter", async () => {
    const session = new FakeSession();
    const listDevices = vi.fn(async () => ({ devices: [] }));
    const revokeDevice = vi.fn(async () => undefined);
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, listDevices, revokeDevice } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 1, command: "list_devices", args: {} });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: { currentDeviceId: "00000000-0000-0000-0000-000000000001", devices: [] } });
    attached.emit({ id: 2, command: "revoke_device", args: { deviceId: "00000000-0000-0000-0000-000000000002" } });
    await eventually(() => revokeDevice.mock.calls.length === 1);
    expect(listDevices).toHaveBeenCalledOnce();
    expect(revokeDevice).toHaveBeenCalledWith("00000000-0000-0000-0000-000000000002");
    expect(session.calls.filter(call => call.command === "_worker_identity_metadata")).toEqual([
      { command: "_worker_identity_metadata", args: {}, mutation: false },
      { command: "_worker_identity_metadata", args: {}, mutation: false },
    ]);
    expect(session.calls).not.toContainEqual(expect.objectContaining({ command: "list_devices" }));
    expect(session.calls).not.toContainEqual(expect.objectContaining({ command: "revoke_device" }));
  });

  it("routes rename through the network, validates input, and wakes synchronization", async () => {
    const renameDevice = vi.fn(async () => undefined);
    const wake = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => new FakeSession(),
      network: { start: async () => undefined, stop: async () => undefined, renameDevice, wake } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    const deviceId = "00000000-0000-0000-0000-000000000002";
    attached.emit({ id: 1, command: "rename_device", args: { deviceId, name: "Phone" } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(renameDevice).toHaveBeenCalledWith(deviceId, "Phone");
    expect(wake).toHaveBeenCalledOnce();
    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: undefined });
    attached.emit({ id: 2, command: "rename_device", args: { deviceId, name: 42 } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));
    expect(renameDevice).toHaveBeenCalledOnce();
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 2, ok: false }));
  });

  it("forwards optional raw roster presence without requiring older servers to provide it", async () => {
    const session = new FakeSession();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, listDevices: async () => ({ devices: [{ device_id: "00000000-0000-0000-0000-000000000002", name: "Pixel 8", kind: "android", role: "owner", revoked: false, presence: { state: "seen", last_seen_age_seconds: 300 }, wake_route: true }] }) } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "list_devices", args: {} });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: { currentDeviceId: "00000000-0000-0000-0000-000000000001", devices: [{ id: "00000000-0000-0000-0000-000000000002", name: "Pixel 8", kind: "android", role: "owner", revoked: false, presence: { state: "seen", last_seen_age_seconds: 300 }, wakeRoute: true }] } });
  });

  it("marks only the importing device as setting up in the browser roster", async () => {
    const session = new FakeSession();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: {
        start: async () => undefined, stop: async () => undefined,
        listDevices: async () => ({ devices: [
          { device_id: "00000000-0000-0000-0000-000000000002", name: "Pixel 8", kind: "android", role: "gateway", revoked: false, presence: { state: "connected", last_seen_age_seconds: 0 } },
          { device_id: "00000000-0000-0000-0000-000000000003", name: "Galaxy", kind: "android", role: "gateway", revoked: false, presence: { state: "connected", last_seen_age_seconds: 0 } },
        ] }),
        listCapabilities: async () => ({ capabilities: [
          { device_id: "00000000-0000-0000-0000-000000000002", simulator: false, capabilities: { sims: [], setup: { state: "importing" } } },
          { device_id: "00000000-0000-0000-0000-000000000003", simulator: false, capabilities: { sims: [], setup: { state: "ready" } } },
        ] }),
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "list_devices", args: {} });
    await eventually(() => attached.messages.some(message => (message as { id?: number }).id === 1));
    const roster = attached.messages.find(message => (message as { id?: number }).id === 1) as { value: { devices: { id: string; settingUp?: boolean }[] } };
    expect(roster.value.devices.find(device => device.id === "00000000-0000-0000-0000-000000000002")?.settingUp).toBe(true);
    expect(roster.value.devices.find(device => device.id === "00000000-0000-0000-0000-000000000003")?.settingUp).toBeUndefined();
  });

  it("keeps the browser roster loaded when the capabilities read fails", async () => {
    const session = new FakeSession();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: {
        start: async () => undefined, stop: async () => undefined,
        listDevices: async () => ({ devices: [{ device_id: "00000000-0000-0000-0000-000000000002", name: "Pixel 8", kind: "android", role: "gateway", revoked: false }] }),
        listCapabilities: async () => { throw new TransportError("status", 500, "server"); },
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "list_devices", args: {} });
    await eventually(() => attached.messages.some(message => (message as { id?: number }).id === 1));
    const roster = attached.messages.find(message => (message as { id?: number }).id === 1) as { ok: boolean; value: { devices: { id: string; settingUp?: boolean }[] } };
    expect(roster.ok).toBe(true);
    expect(roster.value.devices).toHaveLength(1);
    expect(roster.value.devices[0].settingUp).toBeUndefined();
  });

  it("drops an unrecognized optional presence state while retaining the roster", async () => {
    const session = new FakeSession();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session, network: { start: async () => undefined, stop: async () => undefined, listDevices: async () => ({ devices: [{ device_id: "00000000-0000-0000-0000-000000000002", name: "Pixel 8", kind: "android", role: "owner", revoked: false, presence: { state: "future", last_seen_age_seconds: 1 } }] }) } as unknown as import("./host.js").BrowserNetwork });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "list_devices", args: {} });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: { currentDeviceId: "00000000-0000-0000-0000-000000000001", devices: [{ id: "00000000-0000-0000-0000-000000000002", name: "Pixel 8", kind: "android", role: "owner", revoked: false }] } });
  });

  it("preserves device-management server codes without changing unrelated transport failures", async () => {
    const session = new FakeSession();
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        listDevices: async () => { throw new TransportError("revoked"); },
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "list_devices", args: {} });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
    expect(attached.messages).toContainEqual({ id: 1, ok: false, error: expect.objectContaining({ code: "invalid_bearer" }) });

    session.query = async () => { throw new TransportError("revoked"); };
    const response = await dispatchBrowserRpc(session, { id: 2, command: "list_contact_books", args: {} });
    expect(response).toMatchObject({ ok: false, error: { code: "unavailable" } });
  });

  it("forgets remembered unlock when this device's credential is rejected", async () => {
    const session = new FakeSession();
    const clearRememberedUnlock = vi.fn(async () => undefined);
    session.clearRememberedUnlock = clearRememberedUnlock;
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: {
        start: async () => undefined,
        stop: async () => undefined,
        revokeDevice: async () => { throw new TransportError("status", undefined, "invalid_bearer"); },
      } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "revoke_device", args: { deviceId: "00000000-0000-0000-0000-000000000001" } });

    await eventually(() => clearRememberedUnlock.mock.calls.length === 1);
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 1, ok: false, error: expect.objectContaining({ code: "invalid_bearer" }) }));
  });

  it("fails closed when Web Locks are unavailable", async () => {
    const attached = port();
    await new BrowserWorkerHost({ boot: async () => new FakeSession() }).attach(attached);
    expect(attached.messages).toContainEqual({ event: "stopped", reason: "unavailable" });
  });

  it("writes notification preferences through the checkpointed core session", async () => {
    const session = new FakeSession();
    const response = await dispatchBrowserRpc(session, { id: 1, command: "set_notification_preferences", args: { preferences: { preview: "hidden" } } });
    expect(response).toMatchObject({ ok: true });
    expect(session.calls).toEqual([{ command: "set_notification_preferences", args: { messageBanners: true, mirroredBanners: true, preview: "hidden", showSource: false, muteWithHeads: true }, mutation: true }]);
  });

  it("keeps a failed-clear adoption bound to its original vault", async () => {
    const first = new FakeSession();
    const second = new FakeSession();
    second.query = async (command, args) => {
      second.calls.push({ command, args, mutation: false });
      if (command === "_worker_identity_metadata") return { vaultId: "00000000-0000-4000-8000-000000000002" };
      return {};
    };
    first.query = async (command, args) => {
      first.calls.push({ command, args, mutation: false });
      if (command === "_worker_identity_metadata") return { vaultId: "00000000-0000-4000-8000-000000000001" };
      if (command === "notification_preferences") return null;
      return {};
    };
    first.mutate = async (command, args) => { first.calls.push({ command, args, mutation: true }); return { adopted: true }; };
    const legacy = { claimForVault: vi.fn().mockResolvedValueOnce({ messageBanners: true, mirroredBanners: true, preview: "hidden" }).mockResolvedValueOnce(undefined), clear: vi.fn().mockRejectedValue(new Error("clear failed")) };
    await expect(dispatchBrowserRpc(first, { id: 1, command: "load_state", args: {} }, legacy)).resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(second, { id: 2, command: "load_state", args: {} }, legacy)).resolves.toMatchObject({ ok: true });
    expect(second.calls).not.toContainEqual(expect.objectContaining({ command: "adopt_legacy_notification_preferences" }));
    expect(legacy.claimForVault).toHaveBeenNthCalledWith(1, "00000000-0000-4000-8000-000000000001");
    expect(legacy.claimForVault).toHaveBeenNthCalledWith(2, "00000000-0000-4000-8000-000000000002");
  });

  it("retries cleanup after an established vault value without failing load state", async () => {
    const session = new FakeSession();
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "_worker_identity_metadata") return { vaultId: "00000000-0000-4000-8000-000000000001" };
      if (command === "notification_preferences") return { messageBanners: true, mirroredBanners: true, preview: "hidden" };
      return {};
    };
    const clear = vi.fn().mockRejectedValueOnce(new Error("clear failed")).mockResolvedValue(undefined);
    const legacy = { claimForVault: vi.fn().mockResolvedValue({ messageBanners: true, mirroredBanners: true, preview: "hidden" }), clear };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "load_state", args: {} }, legacy)).resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "load_state", args: {} }, legacy)).resolves.toMatchObject({ ok: true });
    expect(clear).toHaveBeenCalledTimes(2);
  });

  it("settles the legacy migration once per worker session after a conclusive empty claim", async () => {
    const session = new FakeSession();
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "_worker_identity_metadata") return { vaultId: "00000000-0000-4000-8000-000000000001" };
      return {};
    };
    const legacy = { claimForVault: vi.fn().mockResolvedValue(undefined), clear: vi.fn().mockResolvedValue(undefined) };
    for (let id = 1; id <= 3; id += 1) {
      await expect(dispatchBrowserRpc(session, { id, command: "load_state", args: {} }, legacy)).resolves.toMatchObject({ ok: true });
    }
    expect(legacy.claimForVault).toHaveBeenCalledOnce();
    expect(session.calls.filter(call => call.command === "_worker_identity_metadata")).toHaveLength(1);
  });

  it("blocks startup banner delivery until legacy hidden preferences migrate", async () => {
    const session = new FakeSession();
    let adopted = false;
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "_worker_identity_metadata") return { vaultId: "00000000-0000-4000-8000-000000000001" };
      if (command === "notification_preferences") return adopted ? { messageBanners: true, mirroredBanners: true, preview: "hidden" } : null;
      if (command === "pending_banner_candidates") return [{ id: "candidate-1", kind: "message", title: "Private title", body: "Private body", createdAt: Date.now() }];
      if (command === "search_local") return { indexState: "ready" };
      return {};
    };
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      if (command === "adopt_legacy_notification_preferences") { adopted = true; return { adopted: true }; }
      return {};
    };
    let changed: (() => void) | undefined;
    const wake = vi.fn();
    const shown: Array<{ title: string; body: string; tag: string }> = [];
    const legacy = { claimForVault: vi.fn().mockRejectedValueOnce(new Error("IndexedDB unavailable")).mockResolvedValue({ messageBanners: true, mirroredBanners: true, preview: "hidden" }), clear: vi.fn().mockResolvedValue(undefined) };
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      legacySettings: legacy,
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } },
      network: { start: async () => undefined, stop: async () => undefined, wake, subscribeChanges: (listener: () => void) => { changed = listener; return () => undefined; } } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    changed?.();
    await eventually(() => legacy.claimForVault.mock.calls.length === 1);
    expect(shown).toEqual([]);
    changed?.();
    await eventually(() => shown.length === 1);
    expect(shown).toEqual([expect.objectContaining({ title: "New message", body: "", tag: "peppy-candidate-1" })]);
    expect(wake).toHaveBeenCalledOnce();
    expect(attached.messages).toContainEqual({ event: "changed" });
  });

  it("keeps candidates queued when adoption reports unresolved", async () => {
    const session = new FakeSession();
    session.query = async (command, args) => {
      session.calls.push({ command, args, mutation: false });
      if (command === "_worker_identity_metadata") return { vaultId: "00000000-0000-4000-8000-000000000001" };
      if (command === "notification_preferences") return null;
      if (command === "pending_banner_candidates") return [{ id: "candidate-1", kind: "message", title: "Private title", body: "Private body", createdAt: Date.now() }];
      if (command === "search_local") return { indexState: "ready" };
      return {};
    };
    session.mutate = async (command, args) => {
      session.calls.push({ command, args, mutation: true });
      return command === "adopt_legacy_notification_preferences" ? { adopted: false } : {};
    };
    let changed: (() => void) | undefined;
    const shown: unknown[] = [];
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      legacySettings: { claimForVault: async () => ({ messageBanners: true, mirroredBanners: true, preview: "hidden" }), clear: async () => undefined },
      notification: { available: true, permission: "granted", show: notification => { shown.push(notification); } },
      network: { start: async () => undefined, stop: async () => undefined, subscribeChanges: (listener: () => void) => { changed = listener; return () => undefined; } } as unknown as import("./host.js").BrowserNetwork,
    });
    await host.attach(port());
    changed?.();
    await eventually(() => session.calls.some(call => call.command === "adopt_legacy_notification_preferences"));
    expect(shown).toEqual([]);
    expect(session.calls).not.toContainEqual(expect.objectContaining({ command: "ack_banner_candidates" }));
  });

  it("retires default legacy settings without checkpointing adoption", async () => {
    const session = new FakeSession();
    const legacy = { claimForVault: vi.fn().mockResolvedValue({ messageBanners: true, mirroredBanners: true, preview: "full", muteWithHeads: true }), clear: vi.fn().mockResolvedValue(undefined) };
    await expect(dispatchBrowserRpc(session, { id: 1, command: "load_state", args: {} }, legacy)).resolves.toMatchObject({ ok: true });
    expect(session.calls).not.toContainEqual(expect.objectContaining({ command: "adopt_legacy_notification_preferences" }));
    expect(legacy.clear).toHaveBeenCalledOnce();
  });

  it("echoes a valid id for an oversized malformed request", async () => {
    const response = await dispatchBrowserRpc(new FakeSession(), { id: 7, command: "load_state", args: { value: "x".repeat(1024 * 1024) } });
    expect(response).toMatchObject({ id: 7, ok: false, error: { code: "invalid-request" } });
  });

  it("serializes an exported-dispatcher request exactly once", async () => {
    let serializations = 0;
    const session = new FakeSession();
    const args = { probe: { toJSON() { serializations += 1; return "probe"; } } };

    await expect(dispatchBrowserRpc(session, { id: 8, command: "load_state", args })).resolves.toMatchObject({ id: 8, ok: true });
    expect(serializations).toBe(1);
  });

  it("serializes an attached-port request exactly once before dispatch", async () => {
    let serializations = 0;
    const session = new FakeSession();
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = port();
    await host.attach(attached);

    attached.emit({ id: 8, command: "load_state", args: { probe: { toJSON() { serializations += 1; return "probe"; } } } });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 8));

    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 8, ok: true }));
    expect(serializations).toBe(1);
  });

  it("rejects an unallowlisted command without touching the session", async () => {
    const session = new FakeSession();
    await expect(dispatchBrowserRpc(session, { id: 9, command: "not_allowlisted", args: {} }))
      .resolves.toMatchObject({ id: 9, ok: false, error: { code: "invalid-request" } });
    expect(session.calls).toEqual([]);
  });

  it("rejects an oversized draft before any session call", async () => {
    const session = new FakeSession();
    await expect(dispatchBrowserRpc(session, { id: 10, command: "save_draft", args: { input: { text: "x".repeat(1024 * 1024) } } }))
      .resolves.toMatchObject({ id: 10, ok: false, error: { code: "invalid-request" } });
    expect(session.calls).toEqual([]);
  });
});

describe("draft sync prompt", () => {
  afterEach(() => { vi.useRealTimers(); });

  it("debounces saves until two seconds after the last one", () => {
    vi.useFakeTimers();
    const run = vi.fn();
    const prompt = new DraftSyncPrompt(() => true, run);

    prompt.schedule();
    vi.advanceTimersByTime(1_500);
    prompt.schedule();
    vi.advanceTimersByTime(1_999);
    expect(run).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);

    expect(run).toHaveBeenCalledOnce();
  });

  it("flushes once across hidden and pagehide lifecycle signals", () => {
    vi.useFakeTimers();
    const run = vi.fn();
    const prompt = new DraftSyncPrompt(() => true, run);

    prompt.schedule();
    prompt.flush();
    prompt.flush();
    vi.advanceTimersByTime(2_000);

    expect(run).toHaveBeenCalledOnce();
  });

  it("does not flush when no draft save is pending", () => {
    const run = vi.fn();
    const prompt = new DraftSyncPrompt(() => true, run);

    prompt.flush();

    expect(run).not.toHaveBeenCalled();
  });

  it("does not run disabled draft sync and clears pending timers on teardown", () => {
    vi.useFakeTimers();
    const run = vi.fn();
    const prompt = new DraftSyncPrompt(() => false, run);

    prompt.schedule();
    prompt.flush();
    expect(run).not.toHaveBeenCalled();

    prompt.schedule();
    prompt.stop();
    vi.advanceTimersByTime(2_000);
    prompt.flush();

    expect(run).not.toHaveBeenCalled();
  });
});

describe("browser snapshot import retry command", () => {
  it("forwards an explicit retry to the network adapter once", async () => {
    const session = new FakeSession();
    const retrySnapshotImport = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(), boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, listDevices: async () => ({ devices: [] }), retrySnapshotImport } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "retry_snapshot_import", args: {} });
    await eventually(() => retrySnapshotImport.mock.calls.length === 1);
    expect(retrySnapshotImport).toHaveBeenCalledOnce();
    expect(attached.messages).toContainEqual({ id: 1, ok: true, value: undefined });
  });
});

describe("send_again host command", () => {
  const args = { messageId: "message-old", gatewayId: "gateway-pixel", simId: "sim-1" };

  it("is an allowlisted mutation that takes flat arguments, checkpoints through the session and wakes the outbox", async () => {
    const session = new FakeSession();
    const wake = vi.fn();
    const host = new BrowserWorkerHost({
      locks: locks(),
      boot: async () => session,
      network: { start: async () => undefined, stop: async () => undefined, wake } as unknown as import("./host.js").BrowserNetwork,
    });
    const attached = port();
    await host.attach(attached);
    attached.emit({ id: 1, command: "send_again", args });
    await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));

    expect(session.calls).toContainEqual({ command: "send_again", args, mutation: true });
    expect(attached.messages).toContainEqual(expect.objectContaining({ id: 1, ok: true }));
    expect(wake).toHaveBeenCalled();
  });

  it("passes already-sent-again, route-unavailable and attachments-unavailable through to the renderer", async () => {
    for (const code of ["already-sent-again", "route-unavailable", "attachments-unavailable"]) {
      class RefusingSession extends FakeSession {
        public override async mutate(command: string, args: Record<string, unknown>): Promise<import("./core.js").CoreResult> {
          this.calls.push({ command, args, mutation: true });
          throw { code };
        }
      }
      const session = new RefusingSession();
      const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
      const attached = port();
      await host.attach(attached);
      attached.emit({ id: 2, command: "send_again", args });
      await eventually(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));

      expect(attached.messages).toContainEqual(expect.objectContaining({ id: 2, ok: false, error: expect.objectContaining({ code }) }));
    }
  });
});

describe("load_state conversationOnly contract", () => {
  it.each([
    { conversationOnly: "true" },
    { conversationOnly: 1 },
    { conversationOnly: null },
    { conversationOnly: [] },
    { conversationOnly: {} },
    { metadataOnly: "true" },
    { metadataOnly: 0 },
  ])("rejects invalid boolean flags %j before querying the session", async invalidArgs => {
    const session = new FakeSession();
    const response = await dispatchBrowserRpc(session, { id: 1, command: "load_state", args: invalidArgs });
    expect(response).toEqual({ id: 1, ok: false, error: { code: "invalid-request", message: "Browser operation failed." } });
    expect(session.calls).toEqual([]);
  });

  it("forwards conversationOnly: true to snapshot and contact_snapshot while skipping notification address scanning", async () => {
    const session = new FakeSession();
    session.snapshot = {
      conversations: [{ id: "conversation-1", name: "Aurora", participants: ["+15551234567", "Aurora"] }],
      draft: { recipientIds: ["+15557654321"], gatewayId: "gateway-1" },
      notifications: [{ title: "Morgan", target: { sourceDeviceId: "phone-1" } }],
    };

    await expect(dispatchBrowserRpc(session, {
      id: 1,
      command: "load_state",
      args: { conversationId: "conversation-1", conversationOnly: true },
    })).resolves.toMatchObject({ id: 1, ok: true });

    expect(session.calls).toEqual([
      { command: "snapshot", args: { conversationId: "conversation-1", conversationOnly: true }, mutation: false },
      {
        command: "contact_snapshot",
        args: {
          addresses: [
            { address: "Aurora" },
            { address: "+15551234567" },
            { address: "+15557654321", sourceDeviceId: "gateway-1" },
          ],
          conversationOnly: true,
        },
        mutation: false,
      },
    ]);
  });

  it("omits conversationOnly when false and retains notification address scanning", async () => {
    const session = new FakeSession();
    session.snapshot = {
      conversations: [{ name: "Aurora", participants: [] }],
      notifications: [{ title: "Morgan", target: { sourceDeviceId: "phone-1" } }],
    };

    await expect(dispatchBrowserRpc(session, {
      id: 2,
      command: "load_state",
      args: { conversationId: "conversation-1", conversationOnly: false },
    })).resolves.toMatchObject({ id: 2, ok: true });

    expect(session.calls).toEqual([
      { command: "snapshot", args: { conversationId: "conversation-1" }, mutation: false },
      {
        command: "contact_snapshot",
        args: {
          addresses: [
            { address: "Aurora" },
            { address: "Morgan", sourceDeviceId: "phone-1" },
          ],
        },
        mutation: false,
      },
    ]);
  });
});
