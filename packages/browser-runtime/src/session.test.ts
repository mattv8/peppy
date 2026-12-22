import "fake-indexeddb/auto";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CheckpointError, type CheckpointInput, IndexedDbCheckpointStore, RuntimeCoreError } from "./checkpoint.js";
import { CoreRejectedError, type CoreResult } from "./core.js";
import { type EmscriptenFilesystem } from "./filesystem.js";
import { BrowserSession, BrowserSessionError } from "./session.js";
import { BrowserEnrollment } from "./enrollment.js";
import { browserHostDependencies, BrowserWorkerHost, dispatchBrowserRpc } from "./host.js";
import { FakeLocks } from "./test-support/locks.js";
import { port as workerPort } from "./test-support/port.js";
import { MemoryFs } from "./test-support/memory-fs.js";
import { deferred as createDeferred } from "./test-support/deferred.js";

const encoder = new TextEncoder();
const id = "123e4567-e89b-12d3-a456-426614174000";
const signingFixture = { signature: "signature", signer: "b".repeat(64), publisherKey: "public key" };
const cipherPath = `client.db.media/cipher/${id}.ppss`;
const previewIds = Array.from({ length: 24 }, (_, index) => `123e4567-e89b-12d3-a456-${String(index + 1).padStart(12, "0")}`);

const productionHostFixture = vi.hoisted(() => ({
  core: undefined as { invoke(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult> } | undefined,
  filesystem: undefined as EmscriptenFilesystem | undefined,
  liveTeardown: undefined as Promise<void> | undefined,
}));

vi.mock("./core.js", async importOriginal => {
  const actual = await importOriginal<typeof import("./core.js")>();
  return {
    ...actual,
    BrowserCore: class {
      public invoke(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult> {
        if (!productionHostFixture.core) throw new Error("production core fixture is unavailable");
        return productionHostFixture.core.invoke(request);
      }
    },
  };
});

vi.mock("./live.js", async importOriginal => {
  const actual = await importOriginal<typeof import("./live.js")>();
  return {
    ...actual,
    LiveSupervisor: class {
      public start(): void {}
      public transmit(): boolean { return false; }
      public async stop(): Promise<void> { await productionHostFixture.liveTeardown; }
    },
  };
});

vi.mock("/core/peppy-browser-core.js", () => ({
  default: async () => {
    if (!productionHostFixture.filesystem) throw new Error("production filesystem fixture is unavailable");
    return { FS: productionHostFixture.filesystem };
  },
}));

function cipherPathFor(attachmentId: string): string { return `client.db.media/cipher/${attachmentId}.ppss`; }

const nextTurn = (): Promise<void> => new Promise(resolve => {
  const channel = new MessageChannel();
  channel.port1.onmessage = () => { channel.port1.close(); channel.port2.close(); resolve(); };
  channel.port2.postMessage(null);
});

async function flushAsync(predicate: () => boolean): Promise<void> {
  for (let step = 0; step < 200; step += 1) {
    if (predicate()) return;
    await nextTurn();
  }
  throw new Error("condition was not met");
}

function observeScheduledPolls(network: NonNullable<ReturnType<typeof browserHostDependencies>["network"]>) {
  let settled = 0;
  const timers = vi.spyOn(globalThis, "setTimeout");
  const unsubscribe = network.subscribePollSettled!(() => { settled += 1; });
  return {
    wait: (count: number) => flushAsync(() => settled >= count && timers.mock.calls.filter(
      ([callback]) => typeof callback === "function" && callback.name === "schedulePoll",
    ).length >= count),
    stop: () => { unsubscribe(); timers.mockRestore(); },
  };
}

class TrustedCore {
  public envelope = "envelope-1";
  public tokenCalls = 0;
  public attachmentIds: string[] = [];
  public unlockFailure?: Error;
  public mutationFailure?: Error;
  public finishFailure?: Error;
  public tokenGate?: Promise<void>;
  public publicIdentity = { vaultId: id, deviceId: id, role: "owner", unlocked: true, epoch: "1" };
  public readonly commands: string[] = [];
  public async invoke({ command }: { command: string; args: Record<string, unknown> }): Promise<CoreResult> {
    this.commands.push(command);
    if ((command === "_worker_enrollment_finish_owner" || command === "_worker_enrollment_finish_manual") && this.finishFailure) throw this.finishFailure;
    if (command === "_worker_unlock_identity" && this.unlockFailure) throw this.unlockFailure;
    if (command === "_worker_enrollment_finish_owner" || command === "_worker_enrollment_finish_manual" || command === "_worker_enrollment_finish_computer" || command === "_worker_unlock_identity" || command === "_worker_enroll_identity") return this.publicIdentity;
    if (command === "mutate" && this.mutationFailure) throw this.mutationFailure;
    if (command === "_worker_checkpoint_identity") return { wrappedIdentity: this.envelope };
    if (command === "_worker_local_attachment_ids") return { attachmentIds: this.attachmentIds };
    if (command === "attachment_info") return { state: "ready", plaintextBytes: 3 };
    if (command === "retain_attachment_ciphertext" || command === "touch_attachment_ciphertext" || command === "release_attachment_ciphertext") return {};
    if (command === "_worker_transport_token") { await this.tokenGate; this.tokenCalls++; return { deviceToken: "private-token" }; }
    if (command === "preview_attachment") return { previewUrl: "data:image/png;base64,cHJldmlldw==" };
    if (command === "_worker_rotate_identity") this.envelope = "rotated-envelope";
    return {};
  }
}

class AttachmentCore extends TrustedCore {
  public state: "ready" | "uploading" | "pending" = "ready";
  public readonly attachmentCommands: string[] = [];
  public attachmentInfoGate?: Promise<void>;
  public exportFailure?: CoreRejectedError;
  public touchFailure?: CoreRejectedError;
  public snapshot?: CoreResult;
  public snapshotDraftMediaState = false;
  public history?: CoreResult;
  public content = encoder.encode("cat");
  public previewFailure?: CoreRejectedError;
  public constructor(private readonly fs: MemoryFs) { super(); }

  public override async invoke(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult> {
    const { command, args } = request;
    this.attachmentCommands.push(command);
    if (command === "attachment_info") {
      await this.attachmentInfoGate;
      return { state: this.state, plaintextBytes: this.content.byteLength };
    }
    if (command === "preview_attachment" && this.previewFailure) throw this.previewFailure;
    if (command === "retain_attachment_ciphertext") {
      if (this.state !== "ready") throw new CoreRejectedError("media-pending");
      return {};
    }
    if (command === "touch_attachment_ciphertext") {
      if (this.touchFailure) throw this.touchFailure;
      return {};
    }
    if (command === "evict_attachment_ciphertext") {
      this.state = "pending";
      try { this.fs.unlink(`/peppy/${cipherPath}`); } catch {}
      return {};
    }
    if (command === "export_attachment") {
      if (this.state !== "ready") throw new CoreRejectedError("media-pending");
      if (this.exportFailure) throw this.exportFailure;
      const outputId = args.outputId;
      if (typeof outputId !== "string") throw new Error("missing output ID");
      if (!this.fs.readdir("/peppy").includes("worker-output")) this.fs.mkdir("/peppy/worker-output");
      this.fs.writeFile(`/peppy/worker-output/${outputId}`, this.content);
      return { file: `worker-output/${outputId}`, length: this.content.byteLength, displayName: "cat.jpg", type: "image/jpeg" };
    }
    if (command === "public_image") {
      const outputId = args.outputId;
      if (typeof outputId !== "string") throw new Error("missing output ID");
      if (!this.fs.readdir("/peppy").includes("worker-output")) this.fs.mkdir("/peppy/worker-output");
      this.fs.writeFile(`/peppy/worker-output/${outputId}`, encoder.encode("cat"));
      return { file: `worker-output/${outputId}`, byteSize: 3, name: "public.png" };
    }
    if (command === "_worker_attachment_remote") return { remoteObjectId: "remote-object" };
    if (command === "_worker_local_attachment_ids") return { attachmentIds: this.state === "pending" ? [] : this.attachmentIds };
    if (command === "_worker_draft_attachment_ids") return { attachmentIds: this.attachmentIds };
    if (command === "snapshot" && this.snapshotDraftMediaState) {
      return { drafts: [{ attachment: this.fs.readdir("/peppy/client.db.media/cipher").includes(`${id}.ppss`) ? "ready" : "unavailable" }] };
    }
    if (command === "snapshot" && this.snapshot) return this.snapshot;
    if (command === "load_history" && this.history) return this.history;
    return super.invoke(request);
  }
}

function deferred(): { promise: Promise<void>; release(): void } {
  const { promise, resolve } = createDeferred<void>();
  return { promise, release: resolve };
}

async function unlockedAttachmentSession(state: "ready" | "uploading" | "pending", files: CheckpointInput["files"], attachmentIds = [id]): Promise<{ core: AttachmentCore; fs: MemoryFs; session: BrowserSession; store: IndexedDbCheckpointStore }> {
  const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
  await store.commit(checkpoint(0, "envelope-1", files));
  const fs = new MemoryFs();
  const core = new AttachmentCore(fs);
  core.state = state;
  core.attachmentIds = attachmentIds;
  const session = await BrowserSession.boot(sessionOptions(core, fs, store));
  await session.unlock("passphrase");
  return { core, fs, session, store };
}

const locks = () => new FakeLocks("peppy-browser-v1");

function checkpoint(generation: number, envelope = "envelope-1", files: CheckpointInput["files"] = [{ path: "client.db", bytes: encoder.encode("encrypted database") }]): CheckpointInput {
  return { expectedGeneration: generation, files, wrappedCredentials: encoder.encode(envelope) };
}

function sessionOptions(core: TrustedCore, fs: MemoryFs, store: IndexedDbCheckpointStore, onFatal = vi.fn()) {
  return { origin: "https://peppy.test", core, filesystem: fs, checkpoint: store, onFatal };
}

function rememberedUnlock() {
  return {
    remember: vi.fn(async () => ({ remember: "saved" as const })),
    recover: vi.fn(async () => undefined as string | undefined),
    clear: vi.fn(async () => undefined),
  };
}

describe("BrowserSession", () => {
  it("excludes only committed search-index mutations from visible generation", async () => {
    const { core, session } = await unlockedAttachmentSession("ready", [{ path: "client.db", bytes: encoder.encode("encrypted database") }], []);
    const initial = session.generation;
    const visible = session.visibleGeneration;
    await session.mutate("advance_search_index", {});
    expect(session.generation).toBe(initial + 1);
    expect(session.visibleGeneration).toBe(visible);

    const invoke = core.invoke.bind(core);
    core.invoke = async request => {
      if (request.command === "advance_search_index") throw new CoreRejectedError("core");
      return invoke(request);
    };
    await expect(session.mutate("advance_search_index", {})).rejects.toBeInstanceOf(CoreRejectedError);
    expect(session.generation).toBe(initial + 2);
    expect(session.visibleGeneration).toBe(visible);
  });

  it("counts a queued visible mutation separately from overlapping index commits", async () => {
    const { core, session } = await unlockedAttachmentSession("ready", [{ path: "client.db", bytes: encoder.encode("encrypted database") }], []);
    const gate = deferred();
    const started = deferred();
    const invoke = core.invoke.bind(core);
    core.invoke = async request => {
      if (request.command === "mutate") { started.release(); await gate.promise; }
      return invoke(request);
    };
    const initial = session.generation;
    const visible = session.visibleGeneration;
    const mutation = session.mutate("mutate", {});
    await started.promise;
    const firstIndex = session.mutate("advance_search_index", {});
    const secondIndex = session.mutate("advance_search_index", {});
    gate.release();
    await Promise.all([mutation, firstIndex, secondIndex]);
    expect(session.generation).toBe(initial + 3);
    expect(session.visibleGeneration).toBe(visible + 1);
  });
  afterEach(() => { vi.useRealTimers(); });

  it("does not checkpoint promotion when a queued rotation clears its candidate", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const gate = deferred();
    let candidate = true;
    const invoke = vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command === "_worker_rotate_identity") { await gate.promise; candidate = false; return {}; }
      if (request.command === "_worker_verify_owner_promotion_response" && !candidate) throw new CoreRejectedError("invalid-request");
      return TrustedCore.prototype.invoke.call(core, request);
    });
    const rotation = session.rotate({}, {}, "phrase");
    const promotion = session.commitOwnerPromotion("{}");
    gate.release();
    await rotation;
    const generation = session.generation;
    await expect(promotion).rejects.toMatchObject({ code: "invalid-request" });
    expect(session.generation).toBe(generation);
    expect(invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_commit_owner_promotion" }));
    const loaded = await store.load();
    expect(loaded.kind === "present" && loaded.checkpoint.manifest.generation).toBe(generation);
  });

  it("keeps rotation out of the verification and promotion commit fence", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const gate = deferred();
    const commands: string[] = [];
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      commands.push(request.command);
      if (request.command === "_worker_verify_owner_promotion_response") { await gate.promise; return {}; }
      if (request.command === "_worker_commit_owner_promotion") return { outcome: "promoted" };
      return TrustedCore.prototype.invoke.call(core, request);
    });
    const promotion = session.commitOwnerPromotion("{}");
    await vi.waitFor(() => expect(commands).toContain("_worker_verify_owner_promotion_response"));
    const rotation = session.rotate({}, {}, "phrase");
    gate.release();
    await promotion;
    await rotation;
    expect(commands.indexOf("_worker_commit_owner_promotion")).toBeLessThan(commands.indexOf("_worker_rotate_identity"));
  });

  it("does not checkpoint an unverified promotion response", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const invoke = vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command === "_worker_prepare_owner_promotion") return { requestJson: "{}" };
      if (request.command === "_worker_verify_owner_promotion_response") throw new CoreRejectedError("invalid-request");
      return TrustedCore.prototype.invoke.call(core, request);
    });
    const enrollment = new BrowserEnrollment(session.enrollmentCore(), session, "https://peppy.test", vi.fn(async () => new Response("invalid")));
    const generation = session.generation;
    const mutate = vi.spyOn(session, "mutate");
    await expect(enrollment.promoteOwner("secret")).rejects.toMatchObject({ code: "invalid-request" });
    expect(mutate).not.toHaveBeenCalled();
    expect(session.generation).toBe(generation);
    expect(invoke).toHaveBeenCalledWith({ command: "_worker_abort_owner_promotion", args: {} });
  });

  it("checkpoints the promoted identity before reporting the owner role", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    core.publicIdentity.role = "device";
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command === "_worker_commit_owner_promotion") {
        core.envelope = "owner-envelope";
        return { outcome: "promoted" };
      }
      return TrustedCore.prototype.invoke.call(core, request);
    });
    const generation = session.generation;
    await expect(session.commitOwnerPromotion("{}")).resolves.toEqual({ outcome: "promoted" });
    expect(session.generation).toBe(generation + 1);
    expect(session.publicIdentity()).toEqual({ role: "owner" });
    const checkpoint = await store.load();
    expect(checkpoint.kind).toBe("present");
    if (checkpoint.kind === "present") expect(new TextDecoder().decode(checkpoint.checkpoint.manifest.wrappedCredentials)).toBe("owner-envelope");
  });

  it("snapshots signing evidence before queued storage and returns it on authenticated open", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const gate = deferred();
    const commit = store.commit.bind(store);
    let blocking = true;
    vi.spyOn(store, "commit").mockImplementation(async checkpoint => { if (blocking) { blocking = false; await gate.promise; } return commit(checkpoint); });
    const first = session.mutate("mutate", {});
    await vi.waitFor(() => expect(store.commit).toHaveBeenCalled());
    const signing = { signature: "signature", signer: "b".repeat(64), publisherKey: "public key", extra: "not forwarded" };
    const expected = { signature: signing.signature, signer: signing.signer, publisherKey: signing.publisherKey };
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command === "_worker_store_plugin_archive") {
        expect(request.args.signing).toEqual(expected);
        fs.writeFile(`/peppy/plugin-archive-output/${request.args.slot}.ppss`, new Uint8Array([8]));
        return { installId: id, objectId: id, ciphertextBytes: 1, retainedIds: [] };
      }
      if (request.command === "_worker_open_plugin_archive") {
        fs.writeFile(`/peppy/plugin-archive-checked-output/${request.args.slot}.zip`, new Uint8Array([1]));
        return { plaintextBytes: 1, sha256: "a".repeat(64), pluginId: "org.example", signing: expected };
      }
      return TrustedCore.prototype.invoke.call(core, request);
    });
    const writing = session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing });
    signing.signature = "changed";
    signing.signer = "c".repeat(64);
    signing.publisherKey = "changed";
    gate.release();
    await first;
    await writing;
    await expect(session.openPluginArchive({ installId: id, objectId: id })).resolves.toEqual({ bytes: new Uint8Array([1]), sha256: "a".repeat(64), pluginId: "org.example", signing: expected });
  });

  it.each([
    { pluginId: "org.example", signing: { ...signingFixture, signature: "" } },
    { pluginId: "org.example", signing: { ...signingFixture, signature: "é".repeat(65) } },
    { pluginId: "org.example", signing: { ...signingFixture, signer: "A".repeat(64) } },
    { pluginId: "org.example", signing: { ...signingFixture, publisherKey: null } },
    { pluginId: "org.example", signing: { ...signingFixture, publisherKey: "é".repeat(2049) } },
    { pluginId: "pro.peppy.whatsapp", signing: signingFixture },
  ])("rejects invalid signing metadata before staging: %#", async input => {
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    await expect(session.storePluginArchive({ ...input, sha256: "a".repeat(64), bytes: new Uint8Array([1]) })).rejects.toMatchObject({ code: "cancelled" });
    expect(core.commands).not.toContain("_worker_store_plugin_archive");
  });

  it.each([
    { pluginId: "org.example", signing: undefined },
    { pluginId: "ORG.example", signing: signingFixture },
    { pluginId: "org.example", signing: { ...signingFixture, publisherKey: null } },
    { pluginId: "pro.peppy.whatsapp", signing: signingFixture },
    { pluginId: "org.example", signing: { ...signingFixture, signature: "é".repeat(65) } },
    { pluginId: "org.example", signing: { ...signingFixture, signer: "B".repeat(64) } },
    { pluginId: "org.example", signing: signingFixture, extra: "unexpected" },
    { pluginId: "org.example", signing: { ...signingFixture, extra: "unexpected" } },
    { pluginId: "org.example", signing: { signature: "signature", signer: "b".repeat(64) } },
  ])("rejects malformed authenticated signing evidence before reading plaintext: %#", async evidence => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit({ ...checkpoint(0), pluginArchives: { added: [{ id, ciphertext: new Uint8Array([8]) }], retainedIds: [] } });
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    await session.unlock("passphrase");
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_open_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      fs.writeFile(`/peppy/plugin-archive-checked-output/${request.args.slot}.zip`, new Uint8Array([1]));
      return { plaintextBytes: 1, sha256: "a".repeat(64), ...evidence };
    });
    const read = vi.spyOn(fs, "readFile");
    await expect(session.openPluginArchive({ installId: id, objectId: id })).rejects.toBeInstanceOf(CheckpointError);
    expect(read.mock.calls.some(([path]) => path.includes("plugin-archive-checked-output"))).toBe(false);
    expect(fs.readdir("/peppy/plugin-archive-checked-output")).toEqual([".", ".."]);
  });

  it("accepts the explicit official selector and preserves the prior object after failed commit", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit({ ...checkpoint(0), pluginArchives: { added: [{ id, ciphertext: new Uint8Array([8]) }], retainedIds: [] } });
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    await session.unlock("passphrase");
    const generation = session.generation;
    const newId = "123e4567-e89b-12d3-a456-426614174001";
    const official = { ...signingFixture, publisherKey: null };
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_store_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      expect(request.args.signing).toEqual(official);
      fs.writeFile(`/peppy/plugin-archive-output/${request.args.slot}.ppss`, new Uint8Array([9]));
      return { installId: newId, objectId: newId, ciphertextBytes: 1, retainedIds: [id] };
    });
    vi.spyOn(store, "commit").mockRejectedValueOnce(new CheckpointError("storage-unavailable"));
    await expect(session.storePluginArchive({ pluginId: "pro.peppy.whatsapp", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: official })).rejects.toBeInstanceOf(CheckpointError);
    await expect(store.readPluginArchive(id, generation)).resolves.toEqual(new Uint8Array([8]));
    await expect(store.readPluginArchive(newId, generation)).rejects.toBeInstanceOf(CheckpointError);
  });

  it("returns explicit official signing evidence from an authenticated read", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit({ ...checkpoint(0), pluginArchives: { added: [{ id, ciphertext: new Uint8Array([8]) }], retainedIds: [] } });
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    await session.unlock("passphrase");
    const signing = { ...signingFixture, publisherKey: null };
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_open_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      fs.writeFile(`/peppy/plugin-archive-checked-output/${request.args.slot}.zip`, new Uint8Array([1]));
      return { plaintextBytes: 1, sha256: "a".repeat(64), pluginId: "pro.peppy.whatsapp", signing };
    });
    await expect(session.openPluginArchive({ installId: id, objectId: id })).resolves.toEqual({ bytes: new Uint8Array([1]), sha256: "a".repeat(64), pluginId: "pro.peppy.whatsapp", signing });
  });

  it("lazily opens a committed archive without advancing its generation", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit({ ...checkpoint(0), pluginArchives: { added: [{ id, ciphertext: new Uint8Array([8, 9]) }], retainedIds: [] } });
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    await session.unlock("passphrase");
    const generation = session.generation;
    const commit = vi.spyOn(store, "commit");
    const readFile = fs.readFile.bind(fs);
    let temporary: Uint8Array | undefined;
    vi.spyOn(fs, "readFile").mockImplementation(path => {
      const bytes = readFile(path);
      if (path.includes("plugin-archive-checked-output")) temporary = bytes;
      return bytes;
    });
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_open_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      expect(request.args).toEqual({ slot: expect.any(String), installId: id, objectId: id });
      expect(fs.readFile(`/peppy/plugin-archive-sealed-input/${request.args.slot}.ppss`)).toEqual(new Uint8Array([8, 9]));
      fs.writeFile(`/peppy/plugin-archive-checked-output/${request.args.slot}.zip`, new Uint8Array([1, 2]));
      return { plaintextBytes: 2, sha256: "a".repeat(64), pluginId: "org.example", signing: signingFixture };
    });
    await expect(session.openPluginArchive({ installId: id, objectId: id })).resolves.toEqual({ bytes: new Uint8Array([1, 2]), sha256: "a".repeat(64), pluginId: "org.example", signing: signingFixture });
    expect(temporary).toEqual(new Uint8Array([0, 0]));
    expect(session.generation).toBe(generation);
    expect(commit).not.toHaveBeenCalled();
    expect(fs.readdir("/peppy/plugin-archive-sealed-input")).toEqual([".", ".."]);
    expect(fs.readdir("/peppy/plugin-archive-checked-output")).toEqual([".", ".."]);
    await expect(dispatchBrowserRpc(session, { id: 66, command: "_worker_open_plugin_archive", args: {} })).resolves.toMatchObject({ ok: false });
  });

  it("reads the newly committed generation when queued behind archive storage", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const gate = deferred();
    const commit = store.commit.bind(store);
    vi.spyOn(store, "commit").mockImplementation(async input => { await gate.promise; return commit(input); });
    const read = vi.spyOn(store, "readPluginArchive");
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command === "_worker_store_plugin_archive") {
        fs.writeFile(`/peppy/plugin-archive-output/${request.args.slot}.ppss`, new Uint8Array([8]));
        return { installId: id, objectId: id, ciphertextBytes: 1, retainedIds: [] };
      }
      if (request.command === "_worker_open_plugin_archive") {
        fs.writeFile(`/peppy/plugin-archive-checked-output/${request.args.slot}.zip`, new Uint8Array([1]));
        return { plaintextBytes: 1, sha256: "a".repeat(64), pluginId: "org.example", signing: signingFixture };
      }
      return TrustedCore.prototype.invoke.call(core, request);
    });
    const write = session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: signingFixture });
    await vi.waitFor(() => expect(store.commit).toHaveBeenCalled());
    const opening = session.openPluginArchive({ installId: id, objectId: id });
    gate.release();
    await write;
    await expect(opening).resolves.toEqual({ bytes: new Uint8Array([1]), sha256: "a".repeat(64), pluginId: "org.example", signing: signingFixture });
    expect(read).toHaveBeenCalledWith(id, session.generation);
  });

  it("cancels an archive read after shutdown while waiting for IndexedDB without poisoning", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit({ ...checkpoint(0), pluginArchives: { added: [{ id, ciphertext: new Uint8Array([8]) }], retainedIds: [] } });
    const core = new TrustedCore();
    const onFatal = vi.fn();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store, onFatal));
    await session.unlock("passphrase");
    const gate = deferred();
    const read = store.readPluginArchive.bind(store);
    vi.spyOn(store, "readPluginArchive").mockImplementation(async (...args) => { await gate.promise; return read(...args); });
    const pending = session.openPluginArchive({ installId: id, objectId: id });
    const rejected = expect(pending).rejects.toMatchObject({ code: "cancelled" });
    await vi.waitFor(() => expect(store.readPluginArchive).toHaveBeenCalled());
    await session.shutdown();
    gate.release();
    await rejected;
    expect(onFatal).not.toHaveBeenCalled();
    expect(core.commands).not.toContain("_worker_open_plugin_archive");
  });

  it.each(["refusal", "malformed", "partial", "shutdown"] as const)("withholds archive plaintext on %s", async failure => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit({ ...checkpoint(0), pluginArchives: { added: [{ id, ciphertext: new Uint8Array([8]) }], retainedIds: [] } });
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const onFatal = vi.fn();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store, onFatal));
    await session.unlock("passphrase");
    const generation = session.generation;
    const gate = deferred();
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_open_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      fs.writeFile(`/peppy/plugin-archive-checked-output/${request.args.slot}.zip`, new Uint8Array([1]));
      if (failure === "refusal") throw new CoreRejectedError("invalid-request");
      if (failure === "shutdown") await gate.promise;
      return { plaintextBytes: failure === "partial" ? 2 : 1, sha256: failure === "malformed" ? "BAD" : "a".repeat(64), pluginId: "org.example", signing: signingFixture };
    });
    const pending = session.openPluginArchive({ installId: id, objectId: id });
    const rejected = failure === "shutdown"
      ? expect(pending).rejects.toMatchObject({ code: "cancelled" })
      : expect(pending).rejects.toBeInstanceOf(failure === "refusal" ? CoreRejectedError : CheckpointError);
    if (failure === "shutdown") {
      await vi.waitFor(() => expect(fs.readdir("/peppy/plugin-archive-checked-output")).toHaveLength(3));
      await session.shutdown();
      gate.release();
    }
    await rejected;
    if (failure === "shutdown") expect(onFatal).not.toHaveBeenCalled();
    expect(session.generation).toBe(generation);
    expect(fs.readdir("/peppy/plugin-archive-sealed-input")).toEqual([".", ".."]);
    expect(fs.readdir("/peppy/plugin-archive-checked-output")).toEqual([".", ".."]);
  });

  it("rejects malformed IDs and missing or stale archives before invoking Rust", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, new MemoryFs(), store));
    await session.unlock("passphrase");
    await expect(session.openPluginArchive({ installId: "BAD", objectId: id })).rejects.toBeInstanceOf(BrowserSessionError);
    await store.commit(checkpoint(session.generation));
    await expect(session.openPluginArchive({ installId: id, objectId: id })).rejects.toMatchObject({ code: "storage-conflict" });
    expect(core.commands).not.toContain("_worker_open_plugin_archive");
  });

  it("rejects a missing object and a locked session without calling Rust", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, new MemoryFs(), store));
    await expect(session.openPluginArchive({ installId: id, objectId: id })).rejects.toMatchObject({ code: "not-ready" });
    await session.unlock("passphrase");
    await expect(session.openPluginArchive({ installId: id, objectId: id })).rejects.toMatchObject({ code: "invalid-checkpoint" });
    expect(core.commands).not.toContain("_worker_open_plugin_archive");
  });

  it("cleans a partial sealed-input write and fails closed", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit({ ...checkpoint(0), pluginArchives: { added: [{ id, ciphertext: new Uint8Array([8]) }], retainedIds: [] } });
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    await session.unlock("passphrase");
    const write = fs.writeFile.bind(fs);
    vi.spyOn(fs, "writeFile").mockImplementation((path, bytes) => {
      write(path, bytes);
      if (path.includes("plugin-archive-sealed-input")) throw new Error("partial write");
    });
    await expect(session.openPluginArchive({ installId: id, objectId: id })).rejects.toBeInstanceOf(RuntimeCoreError);
    expect(fs.readdir("/peppy/plugin-archive-sealed-input")).toEqual([".", ".."]);
    expect(fs.readdir("/peppy/plugin-archive-checked-output")).toEqual([".", ".."]);
    expect(session.phase).toBe("closed");
  });

  it("rejects a symlinked checked output without reading it", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit({ ...checkpoint(0), pluginArchives: { added: [{ id, ciphertext: new Uint8Array([8]) }], retainedIds: [] } });
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    await session.unlock("passphrase");
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_open_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      fs.symlink(`/peppy/plugin-archive-checked-output/${request.args.slot}.zip`);
      return { plaintextBytes: 1, sha256: "a".repeat(64), pluginId: "org.example", signing: signingFixture };
    });
    const read = vi.spyOn(fs, "readFile");
    await expect(session.openPluginArchive({ installId: id, objectId: id })).rejects.toBeInstanceOf(CheckpointError);
    expect(read.mock.calls.some(([path]) => path.includes("plugin-archive-checked-output"))).toBe(false);
    expect(fs.readdir("/peppy/plugin-archive-checked-output")).toEqual([".", ".."]);
  });

  it("snapshots archive arguments while queued and retains both committed objects", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const gate = deferred();
    const commit = store.commit.bind(store);
    let block = true;
    vi.spyOn(store, "commit").mockImplementation(async input => { if (block) { block = false; await gate.promise; } return commit(input); });
    const firstId = "123e4567-e89b-12d3-a456-426614174001";
    const secondId = "123e4567-e89b-12d3-a456-426614174002";
    let calls = 0;
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_store_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      calls++;
      const expected = calls === 1 ? 1 : 2;
      expect(request.args.pluginId).toBe("org.example");
      expect(request.args.sha256).toBe("a".repeat(64));
      expect(fs.readFile(`/peppy/plugin-archive-input/${request.args.slot}.zip`)).toEqual(new Uint8Array([expected]));
      fs.writeFile(`/peppy/plugin-archive-output/${request.args.slot}.ppss`, new Uint8Array([expected + 10]));
      return { installId: id, objectId: calls === 1 ? firstId : secondId, ciphertextBytes: 1, retainedIds: calls === 1 ? [] : [firstId] };
    });
    const first = session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: signingFixture });
    await vi.waitFor(() => expect(calls).toBe(1));
    const input = { pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([2]), signing: signingFixture };
    const second = session.storePluginArchive(input);
    input.pluginId = "org.changed";
    input.sha256 = "b".repeat(64);
    input.bytes[0] = 9;
    gate.release();
    await first;
    await second;
    await expect(store.readPluginArchive(firstId, session.generation)).resolves.toEqual(new Uint8Array([11]));
    await expect(store.readPluginArchive(secondId, session.generation)).resolves.toEqual(new Uint8Array([12]));
  });

  it("removes a partially staged file when writeFile throws", async () => {
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const write = fs.writeFile.bind(fs);
    vi.spyOn(fs, "writeFile").mockImplementation((path, bytes) => {
      write(path, bytes);
      if (path.includes("plugin-archive-input")) throw new Error("partial write");
    });
    await expect(session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: signingFixture })).rejects.toBeInstanceOf(RuntimeCoreError);
    expect(fs.readdir("/peppy/plugin-archive-input")).toEqual([".", ".."]);
    expect(session.phase).toBe("closed");
  });

  it("does not remove a preexisting input slot", async () => {
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    fs.mkdir("/peppy/plugin-archive-input");
    fs.writeFile(`/peppy/plugin-archive-input/${id}.zip`, new Uint8Array([7]));
    const uuid = vi.spyOn(crypto, "randomUUID").mockReturnValue(id);
    try {
      await expect(session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: signingFixture })).rejects.toBeInstanceOf(RuntimeCoreError);
      expect(fs.readFile(`/peppy/plugin-archive-input/${id}.zip`)).toEqual(new Uint8Array([7]));
    } finally {
      uuid.mockRestore();
    }
  });

  it("fails closed when input cleanup fails", async () => {
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_store_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      throw new CoreRejectedError("invalid-request");
    });
    vi.spyOn(fs, "unlink").mockImplementation(() => { throw new Error("cleanup failed"); });
    await expect(session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: signingFixture })).rejects.toBeInstanceOf(RuntimeCoreError);
    expect(session.phase).toBe("closed");
  });

  it("never traverses a symlinked archive input directory", async () => {
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    fs.symlink("/peppy/plugin-archive-input");
    const write = vi.spyOn(fs, "writeFile");
    const unlink = vi.spyOn(fs, "unlink");
    await expect(session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: signingFixture })).rejects.toBeInstanceOf(RuntimeCoreError);
    expect(write).not.toHaveBeenCalled();
    expect(unlink).not.toHaveBeenCalled();
  });

  it("wipes queued archive copies even if a prior operation poisons the runtime", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const gate = deferred();
    vi.spyOn(store, "commit").mockImplementation(async () => { await gate.promise; throw new CheckpointError("storage-unavailable"); });
    const first = session.mutate("mutate", {});
    const failedFirst = expect(first).rejects.toBeInstanceOf(CheckpointError);
    await vi.waitFor(() => expect(store.commit).toHaveBeenCalled());
    const fill = vi.spyOn(Uint8Array.prototype, "fill");
    const second = session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([17, 18, 19]), signing: signingFixture });
    const failedSecond = expect(second).rejects.toBeInstanceOf(CheckpointError);
    gate.release();
    await failedFirst;
    await failedSecond;
    expect(fill).toHaveBeenCalledWith(0);
    expect(fill.mock.instances.some(bytes => bytes instanceof Uint8Array && bytes.length === 3 && bytes.every(byte => byte === 0))).toBe(true);
    fill.mockRestore();
    expect(core.commands).not.toContain("_worker_store_plugin_archive");
  });

  it("does not return an archive receipt after shutdown during commit", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const gate = deferred();
    const commit = store.commit.bind(store);
    vi.spyOn(store, "commit").mockImplementation(async input => { await gate.promise; return commit(input); });
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_store_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      fs.writeFile(`/peppy/plugin-archive-output/${request.args.slot}.ppss`, new Uint8Array([1]));
      return { installId: id, objectId: id, ciphertextBytes: 1, retainedIds: [] };
    });
    const pending = session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: signingFixture });
    const rejected = expect(pending).rejects.toBeInstanceOf(BrowserSessionError);
    await vi.waitFor(() => expect(store.commit).toHaveBeenCalled());
    await session.shutdown();
    gate.release();
    await rejected;
  });

  it("atomically commits a private archive from the exact byte view before returning, with serialized cleanup", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const archiveId = "123e4567-e89b-12d3-a456-426614174001";
    const ciphertext = encoder.encode("encrypted archive");
    const gate = deferred();
    const originalCommit = store.commit.bind(store);
    const commit = vi.spyOn(store, "commit").mockImplementation(async input => { await gate.promise; return originalCommit(input); });
    const invoke = vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_store_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      expect(request.args).toEqual({ slot: expect.any(String), pluginId: "org.example", sha256: "a".repeat(64), signing: signingFixture });
      const slot = request.args.slot;
      expect(fs.readFile(`/peppy/plugin-archive-input/${slot}.zip`)).toEqual(new Uint8Array([1, 2, 3]));
      fs.writeFile(`/peppy/plugin-archive-output/${slot}.ppss`, ciphertext);
      return { installId: id, objectId: archiveId, ciphertextBytes: ciphertext.length, retainedIds: [], extra: "not returned" };
    });
    let settled = false;
    const pending = session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([9, 1, 2, 3, 9]).subarray(1, 4), signing: signingFixture }).then(value => { settled = true; return value; });
    await vi.waitFor(() => expect(commit).toHaveBeenCalledTimes(1));
    expect(settled).toBe(false);
    expect(fs.readdir("/peppy/plugin-archive-input")).toEqual([".", ".."]);
    expect(fs.readdir("/peppy/plugin-archive-output")).toEqual([".", ".."]);
    const queued = session.mutate("mutate", {});
    expect(invoke.mock.calls.filter(([request]) => request.command === "mutate")).toHaveLength(0);
    gate.release();
    await expect(pending).resolves.toEqual({ installId: id, objectId: archiveId, ciphertextBytes: ciphertext.length });
    await queued;
    await expect(store.readPluginArchive(archiveId, session.generation)).resolves.toEqual(ciphertext);
    await expect(dispatchBrowserRpc(session, { id: 55, command: "_worker_store_plugin_archive", args: {} })).resolves.toMatchObject({ id: 55, ok: false });
  });

  it.each(["refusal", "capture", "commit"] as const)("cleans archive slots and handles %s failure", async failure => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const onFatal = vi.fn();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store, onFatal));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    const generation = session.generation;
    const archiveId = "123e4567-e89b-12d3-a456-426614174001";
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command === "_worker_store_plugin_archive") {
        if (failure === "refusal") throw new CoreRejectedError("invalid-request");
        fs.writeFile(`/peppy/plugin-archive-output/${request.args.slot}.ppss`, encoder.encode("cipher"));
        return { installId: id, objectId: archiveId, ciphertextBytes: 6, retainedIds: [] };
      }
      if (failure === "capture" && request.command === "_worker_checkpoint_identity") throw new Error("capture failed");
      return TrustedCore.prototype.invoke.call(core, request);
    });
    if (failure === "commit") vi.spyOn(store, "commit").mockRejectedValue(new CheckpointError("storage-unavailable"));
    await expect(session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: signingFixture })).rejects.toBeInstanceOf(failure === "refusal" ? CoreRejectedError : CheckpointError);
    expect(fs.readdir("/peppy/plugin-archive-input")).toEqual([".", ".."]);
    expect(fs.readdir("/peppy/plugin-archive-output")).toEqual([".", ".."]);
    expect(session.phase).toBe(failure === "refusal" ? "ready" : "closed");
    expect(onFatal).toHaveBeenCalledTimes(failure === "refusal" ? 0 : 1);
    const expectedGeneration = generation + (failure === "refusal" ? 1 : 0);
    await expect(store.load(expectedGeneration)).resolves.toMatchObject({ kind: "present" });
    await expect(store.readPluginArchive(archiveId, expectedGeneration)).rejects.toBeInstanceOf(CheckpointError);
  });

  it("rejects a symlink archive output before reading it and poisons the owner", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    await session.enroll({}, "token", "passphrase");
    vi.spyOn(core, "invoke").mockImplementation(async request => {
      if (request.command !== "_worker_store_plugin_archive") return TrustedCore.prototype.invoke.call(core, request);
      fs.symlink(`/peppy/plugin-archive-output/${request.args.slot}.ppss`);
      return { installId: id, objectId: id, ciphertextBytes: 1, retainedIds: [] };
    });
    const read = vi.spyOn(fs, "readFile");
    await expect(session.storePluginArchive({ pluginId: "org.example", sha256: "a".repeat(64), bytes: new Uint8Array([1]), signing: signingFixture })).rejects.toBeInstanceOf(RuntimeCoreError);
    expect(read.mock.calls.some(([path]) => path.includes("plugin-archive-output"))).toBe(false);
    expect(fs.readdir("/peppy/plugin-archive-output")).toEqual([".", ".."]);
    expect(session.phase).toBe("closed");
  });

  it("boots fresh or restores a locked checkpoint without exposing its identity", async () => {
    const fresh = await BrowserSession.boot(sessionOptions(new TrustedCore(), new MemoryFs(), new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    expect(fresh.phase).toBe("unenrolled");
    expect(() => fresh.tokenForTransport()).toThrow(BrowserSessionError);

    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const locked = await BrowserSession.boot(sessionOptions(new TrustedCore(), new MemoryFs(), store));
    expect(locked.phase).toBe("locked");
    expect(locked.generation).toBe(1);
  });

  it("hydrates committed draft ciphertext before a restored snapshot inspects draft media", async () => {
    const { core, fs, session } = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("draft ciphertext") },
    ]);
    core.state = "pending";
    core.snapshotDraftMediaState = true;

    await expect(session.query("snapshot", {})).resolves.toEqual({ drafts: [{ attachment: "ready" }] });
    expect(fs.readdir("/peppy/client.db.media/cipher")).toContain(`${id}.ppss`);
  });

  it("hydrates only the selected draft for a conversation snapshot and all drafts for a full snapshot", async () => {
    const other = previewIds[0];
    const { core, fs, session } = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("selected") },
      { path: cipherPathFor(other), bytes: encoder.encode("other") },
    ], [other, id]);
    const invoke = core.invoke.bind(core);
    const requested: Record<string, unknown>[] = [];
    core.invoke = async request => {
      if (request.command === "_worker_draft_attachment_ids") {
        requested.push(request.args);
        return { attachmentIds: request.args.conversationId === id ? [id] : [id, other] };
      }
      return invoke(request);
    };

    await session.query("snapshot", { conversationOnly: true, conversationId: id });
    expect(requested).toEqual([{ conversationId: id }]);
    expect(fs.readdir("/peppy/client.db.media/cipher")).toContain(`${id}.ppss`);
    expect(fs.readdir("/peppy/client.db.media/cipher")).not.toContain(`${other}.ppss`);
    await session.query("snapshot", {});
    expect(requested[1]).toEqual({});
    expect(fs.readdir("/peppy/client.db.media/cipher")).toContain(`${other}.ppss`);
  });

  it.each(["begin_compose_intent", "end_compose_intent"])("hydrates committed draft ciphertext before %s runs in the core", async command => {
    const { core, fs, session } = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("draft ciphertext") },
    ]);
    const cipherPresent = (): boolean => {
      try { return fs.readdir("/peppy/client.db.media/cipher").includes(`${id}.ppss`); } catch { return false; }
    };
    expect(cipherPresent()).toBe(false);
    let presentWhenInvoked: boolean | undefined;
    const invoke = core.invoke.bind(core);
    core.invoke = async request => {
      if (request.command === command) presentWhenInvoked = cipherPresent();
      return invoke(request);
    };

    await session.mutate(command, { id: "draft" });

    expect(presentWhenInvoked).toBe(true);
  });

  it("restores a committed checkpoint with a remembered phrase without saving it again", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    recovery.recover.mockResolvedValue("remembered-passphrase");

    const session = await BrowserSession.boot({ ...sessionOptions(new TrustedCore(), new MemoryFs(), store), rememberedUnlock: recovery });

    expect(session.phase).toBe("ready");
    expect(recovery.recover).toHaveBeenCalledWith("envelope-1");
    expect(recovery.remember).not.toHaveBeenCalled();
  });

  it("keeps a restored checkpoint locked when its remembered phrase is rejected", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    recovery.recover.mockResolvedValue("wrong-passphrase");
    const core = new TrustedCore();
    core.unlockFailure = new CoreRejectedError("unlock-failed");

    const session = await BrowserSession.boot({ ...sessionOptions(core, new MemoryFs(), store), rememberedUnlock: recovery });

    expect(session.phase).toBe("locked");
    expect(recovery.clear).toHaveBeenCalledTimes(1);
    await expect(store.load(1)).resolves.toMatchObject({ kind: "present" });
  });

  it("does not unlock when recovery resolves after shutdown", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    const core = new TrustedCore();
    const session = await BrowserSession.boot({ ...sessionOptions(core, new MemoryFs(), store), rememberedUnlock: recovery });
    const gate = deferred();
    recovery.recover.mockImplementation(async () => { await gate.promise; return "remembered-passphrase"; });

    const recovering = (session as unknown as { recoverRememberedUnlock(): Promise<void> }).recoverRememberedUnlock();
    session.shutdown();
    gate.release();

    await expect(recovering).resolves.toBeUndefined();
    expect(core.commands.filter(command => command === "_worker_unlock_identity")).toHaveLength(0);
    expect(session.phase).toBe("closed");
  });

  it("reaches locked boot when remembered recovery hangs and never unlocks after the deadline", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    let release!: (phrase: string) => void;
    recovery.recover.mockImplementation(() => new Promise<string | undefined>(resolve => { release = resolve; }));
    const core = new TrustedCore();
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const boot = BrowserSession.boot({ ...sessionOptions(core, new MemoryFs(), store), rememberedUnlock: recovery });
      for (let attempt = 0; attempt < 10 && recovery.recover.mock.calls.length === 0; attempt += 1) {
        await new Promise<void>(resolve => {
          const channel = new MessageChannel();
          channel.port1.onmessage = () => {
            channel.port1.close();
            channel.port2.close();
            resolve();
          };
          channel.port2.postMessage(undefined);
        });
      }
      expect(recovery.recover).toHaveBeenCalledOnce();
      await vi.advanceTimersByTimeAsync(3_000);

      await expect(boot).resolves.toMatchObject({ phase: "locked" });
      release("remembered-passphrase");
      await Promise.resolve();
      await Promise.resolve();
      expect(core.commands).not.toContain("_worker_unlock_identity");
    } finally {
      vi.useRealTimers();
    }
  });

  it("awaits durable remembered unlock work after recovery resolves before the deadline", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    recovery.recover.mockResolvedValue("remembered-passphrase");
    const core = new TrustedCore();
    const token = deferred();
    core.tokenGate = token.promise;
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      let settled = false;
      const boot = BrowserSession.boot({ ...sessionOptions(core, new MemoryFs(), store), rememberedUnlock: recovery }).then(session => {
        settled = true;
        return session;
      });
      await vi.waitFor(() => expect(core.commands).toContain("_worker_transport_token"));

      await vi.advanceTimersByTimeAsync(3_000);
      expect(settled).toBe(false);
      expect(core.commands).toContain("_worker_unlock_identity");

      token.release();
      await expect(boot).resolves.toMatchObject({ phase: "ready" });
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not become ready or expose the transport token before durable enrollment", async () => {
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const commit = store.commit.bind(store);
    let release!: () => void;
    store.commit = vi.fn(async input => { await new Promise<void>(resolve => { release = resolve; }); return commit(input); });
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    const pending = session.enroll({}, "device-token", "passphrase");
    await vi.waitFor(() => expect(release).toBeTypeOf("function"));
    expect(session.phase).toBe("unenrolled");
    expect(() => session.tokenForTransport()).toThrow(BrowserSessionError);
    release();
    await pending;
    expect(session.phase).toBe("ready");
    expect(session.tokenForTransport()).toBe("private-token");
    expect(core.tokenCalls).toBe(1);
  });

  it("finishes verified enrollment before checkpointing and never becomes ready when the Rust finish command rejects", async () => {
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    fs.seedDatabase();

    await session.finishEnrollment("_worker_enrollment_finish_owner", "admission-response", "vault-secret");
    expect(core.commands).toEqual(expect.arrayContaining(["_worker_enrollment_finish_owner", "_worker_checkpoint_identity", "_worker_transport_token"]));
    expect(core.commands.indexOf("_worker_enrollment_finish_owner")).toBeLessThan(core.commands.indexOf("_worker_checkpoint_identity"));
    expect(core.commands.indexOf("_worker_checkpoint_identity")).toBeLessThan(core.commands.indexOf("_worker_transport_token"));
    expect(session.phase).toBe("ready");
    expect(session.publicIdentity()).toEqual({ role: "owner" });

    const failedFs = new MemoryFs();
    const failedCore = new TrustedCore();
    failedCore.finishFailure = new CoreRejectedError("invalid-request");
    const failed = await BrowserSession.boot(sessionOptions(failedCore, failedFs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    failedFs.seedDatabase();
    await expect(failed.finishEnrollment("_worker_enrollment_finish_manual", "admission-response", "vault-secret")).rejects.toMatchObject({ code: "invalid-request" });
    expect(failed.phase).toBe("unenrolled");
  });

  it("closes the owner before a poisoned enrollment invocation can checkpoint or continue", async () => {
    const fs = new MemoryFs();
    const core = new TrustedCore();
    core.finishFailure = new WebAssembly.RuntimeError("fixture trap");
    const session = await BrowserSession.boot(sessionOptions(core, fs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    fs.seedDatabase();

    await expect(session.finishEnrollment("_worker_enrollment_finish_owner", "admission-response", "vault-secret")).rejects.toBeInstanceOf(WebAssembly.RuntimeError);
    expect(session.phase).toBe("closed");
    expect(core.commands).not.toContain("_worker_checkpoint_identity");
    await expect(session.finishEnrollment("_worker_enrollment_finish_owner", "admission-response", "vault-secret")).rejects.toBeInstanceOf(BrowserSessionError);
  });

  it("fences the production enrollment facade during asynchronous fatal teardown while preserving handled rejections", async () => {
    const fs = new MemoryFs();
    const core = new TrustedCore();
    const teardown = deferred();
    const onFatal = vi.fn();
    const session = await BrowserSession.boot({ ...sessionOptions(core, fs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`), onFatal), liveTeardown: () => teardown.promise });
    const facade = session.enrollmentCore();
    const invoke = vi.spyOn(core, "invoke").mockRejectedValueOnce(new WebAssembly.RuntimeError("trap"));

    await expect(facade.invoke({ command: "_worker_enrollment_prepare_hosted_owner", args: {} })).rejects.toBeInstanceOf(WebAssembly.RuntimeError);
    await expect(facade.invoke({ command: "_worker_enrollment_clear_vault_request", args: {} })).rejects.toMatchObject({ code: "closed" });
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(onFatal).toHaveBeenCalledTimes(1);
    teardown.release();

    const recoverable = await BrowserSession.boot(sessionOptions(new TrustedCore(), new MemoryFs(), new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)));
    const recoveryFacade = recoverable.enrollmentCore();
    const recoveryCore = (recoveryFacade as unknown as { invoke(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult> });
    await expect(recoveryCore.invoke({ command: "_worker_enrollment_prepare_hosted_owner", args: {} })).resolves.toEqual({});
  });

  it("stops the production enrollment wiring once and fences an accepted continuation during fatal teardown", async () => {
    const pendingVaultRequest = deferred();
    const liveTeardown = deferred();
    class PoisonedEnrollmentCore extends TrustedCore {
      public override async invoke(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult> {
        this.commands.push(request.command);
        if (request.command === "_worker_enrollment_pending_vault_request") {
          await pendingVaultRequest.promise;
          return { origin: "https://peppy.test", requestId: "request-1", displayName: "Taylor" };
        }
        if (request.command === "_worker_enrollment_new") throw new WebAssembly.RuntimeError("fixture trap");
        return super.invoke(request);
      }
    }

    const core = new PoisonedEnrollmentCore();
    productionHostFixture.core = core;
    productionHostFixture.filesystem = new MemoryFs();
    productionHostFixture.liveTeardown = liveTeardown.promise;
    const fetcher = vi.fn(async (input: RequestInfo | URL) => {
      const path = new URL(String(input), "https://peppy.test").pathname;
      if (path === "/web/config.json" || path === "/hosted/v1/enrollment/config") return new Response(null, { status: 404 });
      if (path === "/v1/instance") return new Response(JSON.stringify({ mode: "community", claimed: false }));
      throw new Error(`unexpected request: ${path}`);
    });
    vi.stubGlobal("fetch", fetcher);
    vi.stubGlobal("self", { location: { origin: "https://peppy.test" } });

    try {
      const host = new BrowserWorkerHost(browserHostDependencies(locks(), () => undefined));
      const attached = workerPort();
      await host.attach(attached);

      attached.emit({ id: 1, command: "enrollment_cancel", args: {} });
      await vi.waitFor(() => expect(core.commands).toContain("_worker_enrollment_pending_vault_request"));
      attached.emit({ id: 2, command: "enrollment_discover", args: {} });
      await vi.waitFor(() => expect(core.commands).toContain("_worker_enrollment_new"));
      await vi.waitFor(() => expect(attached.messages).toContainEqual(expect.objectContaining({ id: 2, ok: false })));

      pendingVaultRequest.release();
      await vi.waitFor(() => expect(attached.messages).toContainEqual(expect.objectContaining({ id: 1, ok: false, error: expect.objectContaining({ code: "closed" }) })));
      expect(core.commands).not.toContain("_worker_enrollment_clear_vault_request");
      expect(core.commands).not.toContain("_worker_checkpoint_identity");

      liveTeardown.release();
      await vi.waitFor(() => expect(attached.messages).toContainEqual({ event: "stopped", reason: "fatal" }));
      expect(attached.messages.filter(message => typeof message === "object" && message !== null && "event" in message && message.event === "stopped")).toHaveLength(1);
    } finally {
      pendingVaultRequest.release();
      liveTeardown.release();
      productionHostFixture.core = undefined;
      productionHostFixture.filesystem = undefined;
      productionHostFixture.liveTeardown = undefined;
      vi.unstubAllGlobals();
    }
  });

  it("keeps an old checkpoint after a rejected unlock and permits a retry", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const core = new TrustedCore();
    core.unlockFailure = new CoreRejectedError("unlock-failed");
    const session = await BrowserSession.boot(sessionOptions(core, new MemoryFs(), store));
    await expect(session.unlock("wrong")).rejects.toMatchObject({ code: "unlock-failed" });
    await expect(store.load(1)).resolves.toMatchObject({ kind: "present" });
    expect(session.phase).toBe("locked");
    await expect(session.query("read", {})).rejects.toThrow(BrowserSessionError);
    core.unlockFailure = undefined;
    await expect(session.unlock("correct")).resolves.toBeUndefined();
    expect(session.phase).toBe("ready");
  });

  it("does not remember a manually unlocked phrase by default", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    const session = await BrowserSession.boot({ ...sessionOptions(new TrustedCore(), new MemoryFs(), store), rememberedUnlock: recovery });

    await session.unlock("correct-passphrase");

    expect(recovery.remember).not.toHaveBeenCalled();
    await expect(session.getRememberOutcome()).resolves.toEqual({ remember: "skipped" });
  });

  it("remembers an opted-in manually unlocked phrase only after its checkpoint commits", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const commit = store.commit.bind(store);
    const gate = deferred();
    store.commit = vi.fn(async input => { await gate.promise; return commit(input); });
    const recovery = rememberedUnlock();
    const core = new TrustedCore();
    const session = await BrowserSession.boot({ ...sessionOptions(core, new MemoryFs(), store), rememberedUnlock: recovery });

    const unlock = session.unlock("correct-passphrase", undefined, { remember: true });
    await vi.waitFor(() => expect(core.commands).toContain("_worker_checkpoint_identity"));
    expect(recovery.remember).not.toHaveBeenCalled();
    gate.release();
    await unlock;

    expect(recovery.remember).toHaveBeenCalledWith("envelope-1", "correct-passphrase", expect.any(AbortSignal));
  });

  it("completes explicit unlock after checkpointing without waiting for remembered recovery", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    const gate = deferred();
    recovery.remember.mockImplementation(async () => { await gate.promise; return { remember: "saved" }; });
    const session = await BrowserSession.boot({ ...sessionOptions(new TrustedCore(), new MemoryFs(), store), rememberedUnlock: recovery });

    await expect(session.unlock("correct-passphrase", undefined, { remember: true })).resolves.toBeUndefined();

    expect(session.phase).toBe("ready");
    expect(recovery.remember).toHaveBeenCalledWith("envelope-1", "correct-passphrase", expect.any(AbortSignal));
    await expect(store.load(session.generation)).resolves.toMatchObject({ kind: "present" });
    gate.release();
    await expect(session.getRememberOutcome()).resolves.toEqual({ remember: "saved" });
  });

  it("never remembers a rejected manual unlock", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    const core = new TrustedCore();
    core.unlockFailure = new CoreRejectedError("unlock-failed");
    const session = await BrowserSession.boot({ ...sessionOptions(core, new MemoryFs(), store), rememberedUnlock: recovery });

    await expect(session.unlock("wrong-passphrase")).rejects.toMatchObject({ code: "unlock-failed" });

    expect(recovery.remember).not.toHaveBeenCalled();
  });

  it("fences a pending unlock from remembering after sign-out clears recovery", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    const core = new TrustedCore();
    const gate = deferred();
    core.tokenGate = gate.promise;
    const session = await BrowserSession.boot({ ...sessionOptions(core, new MemoryFs(), store), rememberedUnlock: recovery });

    const unlock = session.unlock("correct-passphrase", undefined, { remember: true });
    await vi.waitFor(() => expect(core.commands).toContain("_worker_transport_token"));
    await session.clearRememberedUnlock();
    gate.release();
    await unlock;

    expect(recovery.clear).toHaveBeenCalledTimes(1);
    expect(recovery.remember).not.toHaveBeenCalled();
    await expect(session.getRememberOutcome()).resolves.toEqual({ remember: "failed" });
  });

  it("reports a remembered recovery clear failure without changing the checkpoint", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    const recovery = rememberedUnlock();
    recovery.clear.mockRejectedValue(new Error("storage unavailable"));
    const session = await BrowserSession.boot({ ...sessionOptions(new TrustedCore(), new MemoryFs(), store), rememberedUnlock: recovery });

    await expect(session.clearRememberedUnlock()).rejects.toThrow("storage unavailable");
    expect(session.phase).toBe("locked");
    await expect(store.load(1)).resolves.toMatchObject({ kind: "present" });
  });

  it("re-keys the rotated wrapped identity only after recovering the prior opted-in identity", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const recovery = rememberedUnlock();
    recovery.recover.mockResolvedValue("first-passphrase");
    const core = new TrustedCore();
    const session = await BrowserSession.boot({ ...sessionOptions(core, fs, store), rememberedUnlock: recovery });
    fs.seedDatabase();
    await session.enroll({}, "device-token", "first-passphrase");
    recovery.remember.mockClear();

    await session.rotate({}, {}, "rotated-passphrase");

    await vi.waitFor(() => expect(recovery.recover).toHaveBeenCalledWith("envelope-1"));
    expect(recovery.remember).toHaveBeenCalledWith("rotated-envelope", "rotated-passphrase", undefined);
  });

  it("does not create remembered recovery while rotating without an existing record", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const recovery = rememberedUnlock();
    recovery.recover.mockResolvedValue(undefined);
    const session = await BrowserSession.boot({ ...sessionOptions(new TrustedCore(), fs, store), rememberedUnlock: recovery });
    fs.seedDatabase();
    await session.enroll({}, "device-token", "first-passphrase");

    await session.rotate({}, {}, "rotated-passphrase");

    expect(recovery.recover).toHaveBeenCalledWith("envelope-1");
    expect(recovery.remember).not.toHaveBeenCalled();
  });

  it("never remembers enrollment paths", async () => {
    const recovery = rememberedUnlock();
    recovery.recover.mockResolvedValue(undefined);
    const fs = new MemoryFs();
    const enrolled = await BrowserSession.boot({ ...sessionOptions(new TrustedCore(), fs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)), rememberedUnlock: recovery });
    fs.seedDatabase();
    await enrolled.enroll({}, "device-token", "passphrase");
    expect(recovery.remember).not.toHaveBeenCalled();

    const finishedFs = new MemoryFs();
    const finished = await BrowserSession.boot({ ...sessionOptions(new TrustedCore(), finishedFs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)), rememberedUnlock: recovery });
    finishedFs.seedDatabase();
    await finished.finishEnrollment("_worker_enrollment_finish_owner", "response", "passphrase");
    expect(recovery.remember).not.toHaveBeenCalled();

    const computerFs = new MemoryFs();
    const computer = await BrowserSession.boot({ ...sessionOptions(new TrustedCore(), computerFs, new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`)), rememberedUnlock: recovery });
    computerFs.seedDatabase();
    await computer.finishComputerEnrollment("response");
    expect(recovery.remember).not.toHaveBeenCalled();
  });

  it("retains a completed checkpoint when cancellation arrives during its commit", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const original = store.commit.bind(store);
    let release!: () => void;
    store.commit = vi.fn(async input => { await new Promise<void>(resolve => { release = resolve; }); return original(input); });
    const session = await BrowserSession.boot(sessionOptions(new TrustedCore(), fs, store));
    fs.seedDatabase();
    const controller = new AbortController();
    const pending = session.enroll({}, "device-token", "passphrase", controller.signal);
    await vi.waitFor(() => expect(release).toBeTypeOf("function"));
    controller.abort();
    release();
    await expect(pending).rejects.toMatchObject({ code: "cancelled" });
    await expect(store.load(1)).resolves.toMatchObject({ kind: "present" });
    expect(session.phase).toBe("closed");
  });

  it("commits a fresh Rust envelope after handled mutation errors and rotation", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const core = new TrustedCore();
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    fs.seedDatabase();
    const enrollment = session.enroll({}, "device-token", "passphrase");
    await enrollment;
    core.envelope = "envelope-after-error";
    core.mutationFailure = new CoreRejectedError("core");
    await expect(session.mutate("mutate", {})).rejects.toMatchObject({ code: "core" });
    expect(session.generation).toBe(2);
    core.mutationFailure = undefined;
    await session.rotate({}, {}, "passphrase");
    const loaded = await store.load(3);
    expect(loaded).toMatchObject({ kind: "present" });
    if (loaded.kind === "present") expect(new TextDecoder().decode(loaded.checkpoint.manifest.wrappedCredentials)).toBe("rotated-envelope");
  });

  it("closes the owner and reports one fatal error when a mutation checkpoint fails", async () => {
    const fs = new MemoryFs();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    const onFatal = vi.fn();
    const session = await BrowserSession.boot(sessionOptions(new TrustedCore(), fs, store, onFatal));
    fs.seedDatabase();
    await session.enroll({}, "device-token", "passphrase");
    store.commit = vi.fn(async () => { throw new CheckpointError("storage-unavailable"); });
    await expect(session.mutate("mutate", {})).rejects.toMatchObject({ code: "storage-unavailable" });
    expect(session.phase).toBe("closed");
    expect(onFatal).toHaveBeenCalledTimes(1);
  });

  it("hydrates only a requested cold cipher at the committed generation", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0, "envelope-1", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]));
    const fs = new MemoryFs();
    const core = new TrustedCore();
    core.attachmentIds = [id];
    const session = await BrowserSession.boot(sessionOptions(core, fs, store));
    await session.unlock("passphrase");
    await session.hydrate(id);
    expect(new TextDecoder().decode(fs.readFile(`/peppy/${cipherPath}`))).toBe("cold cipher");
  });

  it("hydrates a cold attachment before returning a sanitized preview and clears it on lock", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0, "envelope-1", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]));
    const core = new TrustedCore();
    core.attachmentIds = [id];
    const session = await BrowserSession.boot(sessionOptions(core, new MemoryFs(), store));
    await session.unlock("passphrase");
    await expect(session.previewAttachment(id)).resolves.toBe("data:image/png;base64,cHJldmlldw==");
    await session.shutdown();
    await expect(session.previewAttachment(id)).rejects.toThrow(BrowserSessionError);
  });

  it("stops live transport while its device token is still available", async () => {
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0));
    let session!: BrowserSession;
    const observed: string[] = [];
    session = await BrowserSession.boot({
      ...sessionOptions(new TrustedCore(), new MemoryFs(), store),
      liveTeardown: async () => { observed.push(session.tokenForTransport()); },
    });
    await session.unlock("passphrase");
    expect(session.phase).toBe("ready");
    await session.shutdown();
    expect(observed).toEqual(["private-token"]);
    expect(() => session.tokenForTransport()).toThrow(BrowserSessionError);
  });

  it("restores and previews a locally staged attachment while its upload is pending", async () => {
    const { core, session } = await unlockedAttachmentSession("uploading", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]);

    await expect(session.previewAttachment(id)).resolves.toBe("data:image/png;base64,cHJldmlldw==");
    expect(core.attachmentCommands).toContain("preview_attachment");
  });

  it("keeps ready-media availability, hydration, and export atomic when queued eviction races two callers", async () => {
    const { promise, release } = deferred();
    const { core, session, store } = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]);
    core.attachmentInfoGate = promise;

    const first = session.openMediaAttachment(id, 32 * 1024 * 1024);
    await vi.waitFor(() => expect(core.attachmentCommands.filter(command => command === "attachment_info")).toHaveLength(1));
    const eviction = session.mutate("evict_attachment_ciphertext", { id });
    const second = session.openMediaAttachment(id, 32 * 1024 * 1024);
    const firstFailure = expect(first).rejects.toMatchObject({ code: "media-pending" });
    const secondFailure = expect(second).rejects.toMatchObject({ code: "media-pending" });
    release();

    await expect(eviction).resolves.toEqual({});
    await firstFailure;
    await secondFailure;
    expect(core.attachmentCommands).not.toContain("export_attachment");
    expect(core.attachmentCommands).not.toContain("retain_attachment_ciphertext");
    expect(session.phase).toBe("ready");
    const saved = await store.load(session.generation);
    expect(saved).toMatchObject({ kind: "present" });
    if (saved.kind === "present") expect(saved.checkpoint.manifest.files).not.toContain(cipherPath);
  });

  it("persists an opened cipher after LRU touch and avoids checkpoint work for repeated passive media-pending opens", async () => {
    const ready = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]);
    await expect(ready.session.openMediaAttachment(id, 32 * 1024 * 1024)).resolves.toMatchObject({ bytes: encoder.encode("cat") });
    expect(ready.core.attachmentCommands).toEqual(expect.arrayContaining(["retain_attachment_ciphertext", "export_attachment", "touch_attachment_ciphertext"]));
    expect(ready.core.attachmentCommands.lastIndexOf("touch_attachment_ciphertext")).toBeLessThan(ready.core.attachmentCommands.lastIndexOf("_worker_checkpoint_identity"));
    const durable = await ready.store.load(ready.session.generation);
    if (durable.kind !== "present") throw new Error("checkpoint missing");
    await expect(durable.checkpoint.readCipher(cipherPath)).resolves.toEqual(encoder.encode("cold cipher"));

    const pending = await unlockedAttachmentSession("pending", [{ path: "client.db", bytes: encoder.encode("encrypted database") }]);
    const commit = vi.spyOn(pending.store, "commit");
    await expect(pending.session.openMediaAttachment(id, 32 * 1024 * 1024)).rejects.toMatchObject({ code: "media-pending" });
    await expect(pending.session.openMediaAttachment(id, 32 * 1024 * 1024)).rejects.toMatchObject({ code: "media-pending" });
    expect(commit).not.toHaveBeenCalled();
    expect(pending.core.attachmentCommands.filter(command => command === "attachment_info")).toHaveLength(2);
    expect(pending.session.phase).toBe("ready");
  });

  it("poisons the session when ready local media is absent from the committed manifest", async () => {
    const setup = await unlockedAttachmentSession("pending", [{ path: "client.db", bytes: encoder.encode("encrypted database") }]);
    setup.core.state = "ready";

    await expect(setup.session.openMediaAttachment(id, 32 * 1024 * 1024)).rejects.toBeInstanceOf(RuntimeCoreError);
    expect(setup.session.phase).toBe("closed");
    await expect(setup.session.openMediaAttachment(id, 32 * 1024 * 1024)).rejects.toThrow(BrowserSessionError);
  });

  it.each(["exportFailure", "touchFailure"] as const)("releases an acquired media lease after a handled %s", async failure => {
    const { core, session } = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]);
    core[failure] = new CoreRejectedError("media-pending");

    await expect(session.openMediaAttachment(id, 32 * 1024 * 1024)).rejects.toMatchObject({ code: "media-pending" });
    expect(core.attachmentCommands.lastIndexOf("release_attachment_ciphertext")).toBeGreaterThan(core.attachmentCommands.lastIndexOf("retain_attachment_ciphertext"));
    expect(session.phase).toBe("ready");
  });

  it("maps pending open and load RPCs from a real BrowserSession to ready pending values", async () => {
    const { core, session } = await unlockedAttachmentSession("pending", [{ path: "client.db", bytes: encoder.encode("encrypted database") }]);
    await expect(dispatchBrowserRpc(session, { id: 1, command: "open_media", args: { id } })).resolves.toEqual({ id: 1, ok: true, value: { state: "pending" } });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "load_media", args: { id } })).resolves.toEqual({ id: 2, ok: true, value: { state: "pending" } });
    expect(core.attachmentCommands).not.toContain("export_attachment");
    expect(session.phase).toBe("ready");
  });

  it("keeps snapshot and history previews serialized without checkpointing every passive preview", async () => {
    const files = [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      ...previewIds.map(attachmentId => ({ path: cipherPathFor(attachmentId), bytes: encoder.encode(`cipher-${attachmentId}`) })),
    ];
    const { core, session, store } = await unlockedAttachmentSession("ready", files, previewIds);
    const attachments = (ids: string[]) => ids.map(attachmentId => ({ id: attachmentId, mediaType: "image/png", state: "ready" }));
    core.snapshot = { activeConversationId: "conversation", conversations: [{ id: "conversation", messages: attachments(previewIds.slice(0, 12)).map(attachment => ({ attachments: [attachment] })) }] };
    core.history = { messages: attachments(previewIds.slice(12)).map(attachment => ({ attachments: [attachment] })) };
    const commit = vi.spyOn(store, "commit");

    await expect(dispatchBrowserRpc(session, { id: 1, command: "load_state", args: {} })).resolves.toMatchObject({ ok: true });
    await expect(dispatchBrowserRpc(session, { id: 2, command: "load_history", args: { conversationId: "conversation", beforeMessageId: "message" } })).resolves.toMatchObject({ ok: true });

    expect(core.attachmentCommands.filter(command => command === "preview_attachment")).toHaveLength(24);
    expect(core.attachmentCommands).not.toContain("touch_attachment_ciphertext");
    expect(commit).not.toHaveBeenCalled();
  });

  it("hydrates each committed draft cipher only once per session generation", async () => {
    const files = [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ];
    const { session, store } = await unlockedAttachmentSession("ready", files);
    const readCipher = vi.spyOn(store, "readCipher");

    await session.hydrateDraftMedia();
    await session.hydrateDraftMedia();

    expect(readCipher).toHaveBeenCalledTimes(1);
    expect(readCipher).toHaveBeenCalledWith(cipherPath, session.generation);
  });

  it("treats an evicted queued preview as transient pending without poisoning or caching it", async () => {
    const { core, session } = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]);
    await session.mutate("evict_attachment_ciphertext", { id });

    await expect(session.previewAttachment(id)).resolves.toBeUndefined();
    expect(core.attachmentCommands).not.toContain("preview_attachment");
    expect(session.phase).toBe("ready");
    await expect(session.previewAttachment(id)).resolves.toBeUndefined();
    expect(core.attachmentCommands.filter(command => command === "attachment_info")).toHaveLength(2);
  });

  it("poisons a preview read when ready local media is absent from the committed manifest", async () => {
    const { core, session } = await unlockedAttachmentSession("pending", [{ path: "client.db", bytes: encoder.encode("encrypted database") }]);
    core.state = "ready";

    await expect(session.previewAttachment(id)).resolves.toBeUndefined();
    expect(session.phase).toBe("closed");
  });

  it("accepts a zero-byte ready attachment without poisoning preview or save, and still rejects a genuinely missing cipher", async () => {
    const { core, session } = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]);
    core.content = new Uint8Array();
    core.previewFailure = new CoreRejectedError("unsupported");

    await expect(session.previewAttachment(id)).resolves.toBeUndefined();
    expect(session.phase).toBe("ready");
    await expect(session.exportAttachment(id)).resolves.toMatchObject({ bytes: new Uint8Array(), displayName: "cat.jpg", type: "image/jpeg" });
    await expect(session.openMediaAttachment(id, 32 * 1024 * 1024)).resolves.toMatchObject({ bytes: new Uint8Array() });
    expect(session.phase).toBe("ready");

    const missing = await unlockedAttachmentSession("pending", [{ path: "client.db", bytes: encoder.encode("encrypted database") }]);
    missing.core.state = "ready";
    await expect(missing.session.previewAttachment(id)).resolves.toBeUndefined();
    expect(missing.session.phase).toBe("closed");
  });

  it("releases a completed real open and suppresses its plaintext reply after port disconnect", async () => {
    const { promise, release } = deferred();
    const { core, session } = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]);
    const host = new BrowserWorkerHost({ locks: locks(), boot: async () => session });
    const attached = workerPort();
    await host.attach(attached);
    core.attachmentInfoGate = promise;

    attached.emit({ id: 1, command: "open_media", args: { id } });
    await vi.waitFor(() => expect(core.attachmentCommands.filter(command => command === "attachment_info")).toHaveLength(1));
    attached.emit({ id: 2, command: "disconnect", args: {} });
    await vi.waitFor(() => expect(attached.closed).toBe(true));
    release();

    await vi.waitFor(() => expect(core.attachmentCommands.filter(command => command === "release_attachment_ciphertext")).toHaveLength(1));
    expect(attached.messages).not.toContainEqual(expect.objectContaining({ id: 1 }));
    expect(session.phase).toBe("ready");
  });

  it.each(["export_attachment", "save_attachment", "publish_attachment"])("keeps a real %s RPC from exporting after queued eviction", async command => {
    const { promise, release } = deferred();
    const { core, session } = await unlockedAttachmentSession("ready", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cold cipher") },
    ]);
    core.attachmentInfoGate = promise;
    const upload = vi.fn(async () => ({ token: "share-token", safe_name: "public.png" }));
    const publisher: import("./publication.js").PublicCopyTransport & { origin: string } = { origin: "https://peppy.test", postPublicCopy: upload as unknown as import("./publication.js").PublicCopyTransport["postPublicCopy"] };
    const request = dispatchBrowserRpc(session, { id: 1, command, args: command === "publish_attachment" ? { id, confirmed: true } : { id } }, undefined, publisher);
    await vi.waitFor(() => expect(core.attachmentCommands.filter(value => value === "attachment_info")).toHaveLength(1));
    const eviction = session.mutate("evict_attachment_ciphertext", { id });
    release();

    await expect(eviction).resolves.toEqual({});
    await expect(request).resolves.toMatchObject({ id: 1, ok: false, error: { code: "media-pending" } });
    expect(core.attachmentCommands).not.toContain(command === "publish_attachment" ? "public_image" : "export_attachment");
    expect(session.phase).toBe("ready");
    expect(upload).not.toHaveBeenCalled();
  });

  it("does not return or cache a preview that finishes during shutdown", async () => {
    const readGate = deferred();
    const teardownGate = deferred();
    const store = new IndexedDbCheckpointStore(`session-${crypto.randomUUID()}`);
    await store.commit(checkpoint(0, "envelope-1", [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      { path: cipherPath, bytes: encoder.encode("cipher") },
    ]));
    const fs = new MemoryFs();
    const core = new AttachmentCore(fs);
    core.attachmentIds = [id];
    const session = await BrowserSession.boot({ ...sessionOptions(core, fs, store), liveTeardown: () => teardownGate.promise });
    await session.unlock("passphrase");
    core.attachmentInfoGate = readGate.promise;
    const preview = session.previewAttachment(id);
    await vi.waitFor(() => expect(core.attachmentCommands).toContain("attachment_info"));
    const shutdown = session.shutdown();
    readGate.release();
    await expect(preview).resolves.toBeUndefined();
    expect((session as unknown as { previews: Map<string, string> }).previews.size).toBe(0);
    expect((session as unknown as { previewedIds: Set<string> }).previewedIds.size).toBe(0);
    teardownGate.release();
    await shutdown;
  });

  it("retains up to 256 attachment previews with LRU promotion on hit and clears them on shutdown", async () => {
    const ids = Array.from({ length: 257 }, (_, index) => `123e4567-e89b-12d3-a456-${String(index + 1).padStart(12, "0")}`);
    const files = [
      { path: "client.db", bytes: encoder.encode("encrypted database") },
      ...ids.map(attachmentId => ({ path: cipherPathFor(attachmentId), bytes: encoder.encode(`cipher-${attachmentId}`) })),
    ];
    const { core, session } = await unlockedAttachmentSession("ready", files, ids);

    for (let index = 0; index < 256; index += 1) {
      await expect(session.previewAttachment(ids[index]!)).resolves.toBe("data:image/png;base64,cHJldmlldw==");
    }
    expect(core.attachmentCommands.filter(command => command === "preview_attachment")).toHaveLength(256);

    // Hit index 40 (> 32 old cap) and index 0 (promoting index 0 ahead of index 1 in LRU order).
    await expect(session.previewAttachment(ids[40]!)).resolves.toBe("data:image/png;base64,cHJldmlldw==");
    await expect(session.previewAttachment(ids[0]!)).resolves.toBe("data:image/png;base64,cHJldmlldw==");
    expect(core.attachmentCommands.filter(command => command === "preview_attachment")).toHaveLength(256);

    // Inserting the 257th preview evicts index 1 (least recently used), keeping promoted index 0 cached.
    await expect(session.previewAttachment(ids[256]!)).resolves.toBe("data:image/png;base64,cHJldmlldw==");
    expect(core.attachmentCommands.filter(command => command === "preview_attachment")).toHaveLength(257);

    await expect(session.previewAttachment(ids[0]!)).resolves.toBe("data:image/png;base64,cHJldmlldw==");
    expect(core.attachmentCommands.filter(command => command === "preview_attachment")).toHaveLength(257);

    await expect(session.previewAttachment(ids[1]!)).resolves.toBe("data:image/png;base64,cHJldmlldw==");
    expect(core.attachmentCommands.filter(command => command === "preview_attachment")).toHaveLength(258);

    await session.shutdown();
    expect((session as unknown as { previews: Map<string, string> }).previews.size).toBe(0);
    await expect(session.previewAttachment(ids[0]!)).rejects.toThrow(BrowserSessionError);
  });

  it("skips IndexedDB checkpoint commits and changed broadcasts on unchanged 5s idle polls, then commits and notifies when high_water_cursor advances", async () => {
    let highWaterCursor = "42";
    let lastSeenAgeSeconds = 5;
    let eventsCalls = 0;
    let bannerCandidates: Array<{ id: string; kind: "message"; title: string; body: string; createdAt: number }> = [];
    const shownBanners: string[] = [];
    const observedHeads: string[] = [];

    class IdlePollCore extends TrustedCore {
      public override async invoke(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult> {
        const { command, args } = request;
        if (command === "_worker_identity_metadata") return { vaultId: id, deviceId: id };
        if (command === "_worker_transport_token") return { deviceToken: "a".repeat(96) };
        if (command === "_worker_attachment_retention_capability_request") {
          return { method: "PUT", relativePath: "/v1/devices/self/retention-capability", jsonBody: "{}", protocolHeader: null, expectedSuccessStatus: 204 };
        }
        if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
        if (command === "compaction_status") return { server_supported: false, server_active: false, backfill_complete: true };
        if (command === "contact_photo_transfer_state") return { uploads: [], registrations: [], reclaims: [] };
        if (command === "contact_repair_status") return { repairRequired: false };
        if (command === "sync_work_status") return { pendingSeal: false, pendingApply: false, pendingSnapshot: false };
        if (command === "_worker_draft_bootstrap_required") return { required: false };
        if (command === "_worker_draft_sync_cursor") return { cursor: "0" };
        if (command === "_worker_draft_review_scan_candidates") return { candidates: [] };
        if (command === "_worker_draft_pending_uploads") return { uploads: [] };
        if (command === "_worker_draft_pending_pushes") return { pushes: [] };
        if (command === "_worker_draft_pending_discards") return { draftIds: [] };
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "pending_uploads" || command === "pending_downloads") return [];
        if (command === "receive_cursor") return { cursor: highWaterCursor };
        if (command === "sync_progress") return { receivedThrough: highWaterCursor, processedThrough: highWaterCursor, waitingForKeys: "0" };
        if (command === "_worker_observe_replay_head") {
          observedHeads.push(String(args.highWaterCursor));
          return {};
        }
        if (command === "_worker_apply_server_context") {
          return {
            connection: args.connection,
            deviceRole: "owner",
            gateways: [{ id, name: "Phone", online: false, lastSeenAgeSeconds, presence: { state: "seen", last_seen_age_seconds: lastSeenAgeSeconds } }],
          };
        }
        if (command === "search_local") return { indexState: "ready", hits: [] };
        if (command === "_worker_typing_context_key") return { contextKey: null };
        if (command === "pending_banner_candidates") return bannerCandidates.slice(0, 20);
        if (command === "notification_preferences") return { messageBanners: true, mirroredBanners: true, preview: "full" };
        if (command === "ack_banner_candidates") {
          const acknowledged = new Set(args.ids as string[]);
          bannerCandidates = bannerCandidates.filter(candidate => !acknowledged.has(candidate.id));
          return {};
        }
        return super.invoke(request);
      }
    }

    const core = new IdlePollCore();
    const fs = new MemoryFs();
    const seededStore = new IndexedDbCheckpointStore("peppy-browser-v1");
    await seededStore.commit(checkpoint(seededStore ? (await seededStore.load().then(loaded => loaded.kind === "present" ? loaded.checkpoint.manifest.generation : 0)) : 0));

    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    productionHostFixture.core = core;
    productionHostFixture.filesystem = fs;
    const commitSpy = vi.spyOn(IndexedDbCheckpointStore.prototype, "commit");

    vi.stubGlobal("self", { location: { origin: "https://peppy.test" } });
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "https://peppy.test");
      const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
      if (url.pathname === "/web/config.json" || url.pathname === "/v1/devices/self/retention-capability" || url.pathname === "/v1/compaction/capability") {
        return json({ code: "not_found" }, 404);
      }
      if (url.pathname === "/v1/drafts/changes") return json({ changes: [], next_after: "0", more: false });
      if (url.pathname === "/v1/vault") {
        return json({ vault_id: id, device_id: id, key_epoch: 1, profile_fingerprint: "fp-1", public_key_profile: {}, encrypted_vault_check_header: btoa("{}") });
      }
      if (url.pathname === "/v1/events") {
        eventsCalls += 1;
        return json({ events: [], high_water_cursor: highWaterCursor, next_after: null });
      }
      if (url.pathname === "/v1/devices") {
        return json({ devices: [{ device_id: id, role: "owner", revoked: false, presence: { state: "seen", last_seen_age_seconds: lastSeenAgeSeconds } }] });
      }
      if (url.pathname === "/v1/capabilities") return json({ capabilities: [] });
      if (url.pathname === "/v1/live/tickets") return new Response(null, { status: 204 });
      throw new Error(`unexpected fetch: ${url.pathname}`);
    }));

    const deps = browserHostDependencies(locks(), () => undefined);
    const polls = observeScheduledPolls(deps.network!);
    deps.notification = { available: true, permission: "granted", show: notification => { shownBanners.push(notification.tag); } };
    let networkChanges = 0;
    let unsubscribe: (() => void) | undefined;
    const host = new BrowserWorkerHost(deps);
    const attached = workerPort();
    try {
      await host.attach(attached);
      unsubscribe = deps.network?.subscribeChanges?.(() => { networkChanges += 1; });
      attached.emit({ id: 1, command: "unlock", args: { passphrase: "correct-passphrase" } });
      await flushAsync(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
      await polls.wait(1);

      expect(eventsCalls).toBe(1);
      expect(observedHeads).toEqual(["42"]);
      // Poll #1 itself emitted exactly 1 network change notification (not 2!).
      expect(networkChanges).toBe(1);

      const changedCount = () => attached.messages.filter(message => JSON.stringify(message) === JSON.stringify({ event: "changed" })).length;
      const changesAfterPoll1 = changedCount();
      const commitsAfterPoll1 = commitSpy.mock.calls.length;

      // Poll #2 (5s later): same high_water_cursor "42", offline last_seen_age_seconds ticks to 10.
      lastSeenAgeSeconds = 10;
      await vi.advanceTimersByTimeAsync(5_000);
      await polls.wait(2);

      expect(eventsCalls).toBe(2);
      expect(observedHeads).toEqual(["42"]);
      expect(commitSpy.mock.calls.length).toBe(commitsAfterPoll1);
      expect(networkChanges).toBe(1);
      expect(changedCount()).toBe(changesAfterPoll1);

      // Poll #3 (5s later): high_water_cursor advances to "43".
      highWaterCursor = "43";
      lastSeenAgeSeconds = 15;
      await vi.advanceTimersByTimeAsync(5_000);
      await polls.wait(3);

      expect(eventsCalls).toBe(3);
      expect(observedHeads).toEqual(["42", "43"]);
      expect(commitSpy.mock.calls.length).toBe(commitsAfterPoll1 + 1);
      expect(networkChanges).toBe(2);
      expect(changedCount()).toBe(changesAfterPoll1 + 1);

      bannerCandidates = Array.from({ length: 21 }, (_, index) => ({
        id: `idle-banner-${index}`, kind: "message" as const, title: "Title", body: "Body", createdAt: Date.now(),
      }));
      attached.emit({ id: 2, command: "set_notification_context", args: { view: "settings", notificationPermission: "granted" } });
      await flushAsync(() => bannerCandidates.length === 1 && attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 2));
      await commitSpy.mock.results.at(-1)?.value;
      await nextTurn();
      expect(shownBanners).toHaveLength(20);
      const changesBeforeRetry = changedCount();
      const networkChangesBeforeRetry = networkChanges;
      await vi.advanceTimersByTimeAsync(5_000);
      await polls.wait(4);
      await flushAsync(() => bannerCandidates.length === 0);
      expect(shownBanners).toHaveLength(21);
      expect(networkChanges).toBe(networkChangesBeforeRetry);
      expect(changedCount()).toBe(changesBeforeRetry);
    } finally {
      unsubscribe?.();
      try {
        await host.stop();
      } finally {
        polls.stop();
        commitSpy.mockRestore();
        productionHostFixture.core = undefined;
        productionHostFixture.filesystem = undefined;
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    }
  });

  it("retries _worker_observe_replay_head and broadcasts changed when an earlier idle poll head mutation rejected", async () => {
    let failObserveHead = true;
    const observedHeads: string[] = [];

    class RejectOnceIdleCore extends TrustedCore {
      public override async invoke(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult> {
        const { command, args } = request;
        if (command === "_worker_identity_metadata") return { vaultId: id, deviceId: id };
        if (command === "_worker_transport_token") return { deviceToken: "a".repeat(96) };
        if (command === "_worker_attachment_retention_capability_request") {
          return { method: "PUT", relativePath: "/v1/devices/self/retention-capability", jsonBody: "{}", protocolHeader: null, expectedSuccessStatus: 204 };
        }
        if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
        if (command === "compaction_status") return { server_supported: false, server_active: false, backfill_complete: true };
        if (command === "contact_photo_transfer_state") return { uploads: [], registrations: [], reclaims: [] };
        if (command === "contact_repair_status") return { repairRequired: false };
        if (command === "sync_work_status") return { pendingSeal: false, pendingApply: false, pendingSnapshot: false };
        if (command === "_worker_draft_bootstrap_required") return { required: false };
        if (command === "_worker_draft_sync_cursor") return { cursor: "0" };
        if (command === "_worker_draft_review_scan_candidates") return { candidates: [] };
        if (command === "_worker_draft_pending_uploads") return { uploads: [] };
        if (command === "_worker_draft_pending_pushes") return { pushes: [] };
        if (command === "_worker_draft_pending_discards") return { draftIds: [] };
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "pending_uploads" || command === "pending_downloads") return [];
        if (command === "receive_cursor") return { cursor: "42" };
        if (command === "sync_progress") return { receivedThrough: "42", processedThrough: "42", waitingForKeys: "0" };
        if (command === "_worker_observe_replay_head") {
          observedHeads.push(String(args.highWaterCursor));
          if (failObserveHead) {
            failObserveHead = false;
            throw new CoreRejectedError("core");
          }
          return {};
        }
        if (command === "_worker_apply_server_context") {
          return { connection: args.connection, deviceRole: "owner", gateways: [] };
        }
        if (command === "search_local") return { indexState: "ready", hits: [] };
        if (command === "_worker_typing_context_key") return { contextKey: null };
        if (command === "pending_banner_candidates") return [];
        return super.invoke(request);
      }
    }

    const seededStore = new IndexedDbCheckpointStore("peppy-browser-v1");
    const prior = await seededStore.load();
    await seededStore.commit(checkpoint(prior.kind === "present" ? prior.checkpoint.manifest.generation : 0));

    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    productionHostFixture.core = new RejectOnceIdleCore();
    productionHostFixture.filesystem = new MemoryFs();

    vi.stubGlobal("self", { location: { origin: "https://peppy.test" } });
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "https://peppy.test");
      const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
      if (url.pathname === "/web/config.json" || url.pathname === "/v1/devices/self/retention-capability" || url.pathname === "/v1/compaction/capability") {
        return json({ code: "not_found" }, 404);
      }
      if (url.pathname === "/v1/drafts/changes") return json({ changes: [], next_after: "0", more: false });
      if (url.pathname === "/v1/vault") {
        return json({ vault_id: id, device_id: id, key_epoch: 1, profile_fingerprint: "fp-1", public_key_profile: {}, encrypted_vault_check_header: btoa("{}") });
      }
      if (url.pathname === "/v1/events") return json({ events: [], high_water_cursor: "42", next_after: null });
      if (url.pathname === "/v1/devices") return json({ devices: [{ device_id: id, role: "owner", revoked: false }] });
      if (url.pathname === "/v1/capabilities") return json({ capabilities: [] });
      if (url.pathname === "/v1/live/tickets") return new Response(null, { status: 204 });
      throw new Error(`unexpected fetch: ${url.pathname}`);
    }));

    const deps = browserHostDependencies(locks(), () => undefined);
    const polls = observeScheduledPolls(deps.network!);
    let networkChanges = 0;
    let unsubscribe: (() => void) | undefined;
    const host = new BrowserWorkerHost(deps);
    const attached = workerPort();
    try {
      await host.attach(attached);
      unsubscribe = deps.network?.subscribeChanges?.(() => { networkChanges += 1; });
      attached.emit({ id: 1, command: "unlock", args: { passphrase: "correct-passphrase" } });
      await flushAsync(() => attached.messages.some(message => typeof message === "object" && message !== null && "id" in message && message.id === 1));
      await polls.wait(1);

      expect(observedHeads).toEqual(["42"]);
      expect(networkChanges).toBe(1);
      const changedCount = () => attached.messages.filter(message => JSON.stringify(message) === JSON.stringify({ event: "changed" })).length;
      const changesAfterFailedPoll = changedCount();

      // Poll #1 rejected ("error"), so backoff is 10_000ms; Poll #2 retries "42", succeeds, and broadcasts changed.
      await vi.advanceTimersByTimeAsync(10_000);
      await polls.wait(2);

      expect(observedHeads).toEqual(["42", "42"]);
      expect(networkChanges).toBe(2);
      expect(changedCount()).toBe(changesAfterFailedPoll + 1);

      // Poll #3 (5s later, same "42"): now settled, 0 mutations and 0 changed broadcasts.
      await vi.advanceTimersByTimeAsync(5_000);
      await polls.wait(3);

      expect(observedHeads).toEqual(["42", "42"]);
      expect(networkChanges).toBe(2);
      expect(changedCount()).toBe(changesAfterFailedPoll + 1);
    } finally {
      unsubscribe?.();
      try {
        await host.stop();
      } finally {
        polls.stop();
        productionHostFixture.core = undefined;
        productionHostFixture.filesystem = undefined;
        vi.unstubAllGlobals();
        vi.useRealTimers();
      }
    }
  });
});
