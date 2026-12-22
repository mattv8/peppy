import { type CheckpointInput, CheckpointError, IndexedDbCheckpointStore, SerializedRuntime } from "./checkpoint.js";
import { BrowserCoreError, CoreRejectedError, type CoreResult } from "./core.js";
import { captureFilesystemCheckpoint, hasHydratedCipher, hydrateCipher, restoreFilesystemCheckpoint, type EmscriptenFilesystem } from "./filesystem.js";
import { type BrowserUnlockResult, type RememberOutcome } from "./remembered-unlock.js";
import { isRecord, utf8ByteLength, CANONICAL_LOWERCASE_UUID_PATTERN } from "./validation.js";

const ROOT = "/peppy";
const MAX_PLAINTEXT_MEDIA_BYTES = 32 * 1024 * 1024;
const MAX_CIPHERTEXT_MEDIA_BYTES = 33 * 1024 * 1024;
const MAX_PLUGIN_ARCHIVE_BYTES = 32 * 1024 * 1024;
const MAX_PLUGIN_ARCHIVE_CIPHERTEXT_BYTES = 33 * 1024 * 1024;
const MAX_PREVIEW_URL_BYTES = 2 * 1024 * 1024;
const PREVIEW_CACHE_LIMIT = 256;
const CIPHER_FILE = /^client\.db\.media\/cipher\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.ppss$/;
const REMEMBERED_UNLOCK_BOOT_TIMEOUT_MS = 3_000;
const PLUGIN_ID = /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$/;
const OFFICIAL_PLUGIN_ID = "pro.peppy.whatsapp";
type ArchiveSigning = { signature: string; signer: string; publisherKey: string | null };

function hasExactOwnFields(value: unknown, fields: readonly string[]): boolean {
  if (!isRecord(value)) return false;
  const keys = Reflect.ownKeys(value);
  return keys.length === fields.length && fields.every(field => Object.prototype.hasOwnProperty.call(value, field));
}

function archiveSigning(pluginId: string, value: unknown): ArchiveSigning | undefined {
  if (!isRecord(value)) return undefined;
  const { signature, signer, publisherKey } = value as Record<string, unknown>;
  if (typeof signature !== "string" || signature.length === 0 || signature.length > 128 || utf8ByteLength(signature) > 128 ||
    typeof signer !== "string" || !/^[0-9a-f]{64}$/.test(signer) ||
    (pluginId === OFFICIAL_PLUGIN_ID ? publisherKey !== null : typeof publisherKey !== "string" || publisherKey.length === 0 || publisherKey.length > 4096 || utf8ByteLength(publisherKey) > 4096)) return undefined;
  return { signature, signer, publisherKey: publisherKey as string | null };
}

export type BrowserSessionPhase = "unenrolled" | "locked" | "ready" | "closed";
export type BrowserPublicIdentity = { role: "owner" | "device" | "gateway" };

export class BrowserSessionError extends Error {
  public constructor(public readonly code: "busy" | "cancelled" | "not-ready" | "closed") {
    super(code);
  }
}

export interface BrowserCoreFacade {
  invoke(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult>;
}

export interface RememberedUnlockLifecycle {
  remember(wrappedIdentity: string, passphrase: string, signal?: AbortSignal): Promise<RememberOutcome>;
  recover(wrappedIdentity: string): Promise<string | undefined>;
  clear(): Promise<void>;
}

export interface BrowserSessionOptions {
  origin: string;
  core: BrowserCoreFacade;
  filesystem: EmscriptenFilesystem;
  checkpoint: IndexedDbCheckpointStore;
  onFatal: (error: Error) => void;
  rememberedUnlock?: RememberedUnlockLifecycle;
  liveTeardown?: () => Promise<void>;
}

function isReadyAttachment(value: CoreResult): value is Record<string, unknown> {
  return isRecord(value) && (value as Record<string, unknown>).state === "ready";
}

function isLocallyPreviewableAttachment(value: CoreResult): value is Record<string, unknown> {
  if (!isRecord(value)) return false;
  const state = (value as Record<string, unknown>).state;
  return state === "uploading" || state === "ready";
}

function attachmentBytes(value: Record<string, unknown>): number {
  const size = value.plaintextBytes ?? value.byteSize;
  if (typeof size !== "number" || !Number.isSafeInteger(size) || size < 0 || size > MAX_PLAINTEXT_MEDIA_BYTES) throw new BrowserCoreError("core-error");
  return size;
}

function exportedAttachment(value: CoreResult, outputId: string, path: string, filesystem: EmscriptenFilesystem, maxBytes: number): Record<string, unknown> & { bytes: Uint8Array } {
  if (!isRecord(value)) throw new BrowserCoreError("core-error");
  const output = value as Record<string, unknown>;
  const length = output.length;
  if (output.file !== `worker-output/${outputId}` || typeof length !== "number" || !Number.isSafeInteger(length) || length < 0 || length > maxBytes || typeof output.displayName !== "string" || typeof output.type !== "string") throw new BrowserCoreError("core-error");
  const bytes = new Uint8Array(filesystem.readFile(path));
  if (bytes.byteLength !== length) throw new BrowserCoreError("core-error");
  return { bytes, displayName: output.displayName, type: output.type };
}

export class BrowserSession {
  private phaseValue: BrowserSessionPhase = "closed";
  private generationValue = 0;
  private searchIndexCommitsValue = 0;
  private files: readonly string[] = [];
  private committedPaths = new Set<string>();
  private wrappedIdentity?: string;
  private transportToken?: string;
  private publicIdentityValue?: BrowserPublicIdentity;
  private lifecycleBusy = false;
  private rememberedUnlockGeneration = 0;
  private rememberOutcome: Promise<BrowserUnlockResult> = Promise.resolve({ remember: "skipped" });
  private rememberController?: AbortController;
  private fatalReported = false;
  private readonly previews = new Map<string, string>();
  private readonly previewedIds = new Set<string>();
  private readonly lifetime = new AbortController();
  private runtime!: SerializedRuntime;

  private constructor(private readonly options: BrowserSessionOptions) {}

  public static async boot(options: BrowserSessionOptions): Promise<BrowserSession> {
    const session = new BrowserSession(options);
    try {
      await options.core.invoke({ command: "_worker_initialize", args: { origin: options.origin } });
      session.assertFreshFilesystem();
      const loaded = await options.checkpoint.load();
      if (loaded.kind === "absent") {
        session.createRuntime();
        session.phaseValue = "unenrolled";
        return session;
      }
      restoreFilesystemCheckpoint(loaded.checkpoint, options.filesystem);
      session.generationValue = loaded.checkpoint.manifest.generation;
      session.files = [...loaded.checkpoint.manifest.files];
      session.committedPaths = new Set(session.files);
      session.wrappedIdentity = decodeWrappedIdentity(loaded.checkpoint.manifest.wrappedCredentials);
      session.createRuntime();
      session.phaseValue = "locked";
      await session.recoverRememberedUnlock();
      return session;
    } catch (error: unknown) {
      const failure = error instanceof Error ? error : new CheckpointError("storage-unavailable");
      await session.shutdown();
      throw failure;
    }
  }

  public get phase(): BrowserSessionPhase { return this.phaseValue; }
  public get generation(): number { return this.generationValue; }
  public get visibleGeneration(): number { return this.generationValue - this.searchIndexCommitsValue; }
  public get signal(): AbortSignal { return this.lifetime.signal; }
  public publicIdentity(): BrowserPublicIdentity | undefined { return this.publicIdentityValue ? { ...this.publicIdentityValue } : undefined; }

  /** Worker-private enrollment facade that poisons this owner after unsafe ABI/core failures. */
  public enrollmentCore(): { invoke(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult> } {
    return { invoke: request => this.invokeEnrollment(request) };
  }

  public async enroll(metadata: unknown, deviceToken: string, passphrase: string, signal?: AbortSignal): Promise<void> {
    return this.lifecycle("unenrolled", signal, async () => {
      const identity = await this.invokeEnrollment({ command: "_worker_enroll_identity", args: { metadata, deviceToken, passphrase } });
      this.publicIdentityValue = publicIdentity(identity);
      await this.commitCheckpoint();
      this.throwIfAborted(signal);
      await this.loadTransportToken();
      this.throwIfAborted(signal);
      this.phaseValue = "ready";
    });
  }

  /** Completes a Rust-verified enrollment handoff without routing it through generic identity enrollment. */
  public async finishEnrollment(command: "_worker_enrollment_finish_owner" | "_worker_enrollment_finish_manual" | "_worker_enrollment_finish_hosted_owner", responseJson: string, passphrase: string, signal?: AbortSignal): Promise<void> {
    return this.lifecycle("unenrolled", signal, async () => {
      const identity = await this.invokeEnrollment({ command, args: { responseJson, passphrase } });
      this.publicIdentityValue = publicIdentity(identity);
      await this.commitCheckpoint();
      this.throwIfAborted(signal);
      await this.loadTransportToken();
      this.throwIfAborted(signal);
      this.phaseValue = "ready";
    });
  }

  public async finishComputerEnrollment(responseJson: string, signal?: AbortSignal): Promise<void> {
    return this.lifecycle("unenrolled", signal, async () => {
      const identity = await this.invokeEnrollment({ command: "_worker_enrollment_finish_computer", args: { completeJson: responseJson } });
      this.publicIdentityValue = publicIdentity(identity);
      await this.commitCheckpoint();
      this.throwIfAborted(signal);
      await this.loadTransportToken();
      this.throwIfAborted(signal);
      this.phaseValue = "ready";
    });
  }

  public async unlock(passphrase: string, signal?: AbortSignal, options?: { remember?: boolean }): Promise<void> {
    return this.unlockWithPassphrase(passphrase, signal, options?.remember === true, this.rememberedUnlockGeneration);
  }

  public getRememberOutcome(): Promise<BrowserUnlockResult> {
    return this.rememberOutcome;
  }

  public cancelRememberOutcome(): void { this.rememberController?.abort(); }

  public async clearRememberedUnlock(): Promise<void> {
    this.rememberedUnlockGeneration += 1;
    await this.options.rememberedUnlock?.clear();
  }

  private async unlockWithPassphrase(passphrase: string, signal: AbortSignal | undefined, remember: boolean, rememberedUnlockGeneration: number): Promise<void> {
    return this.lifecycle("locked", signal, async () => {
      const wrappedIdentity = this.wrappedIdentity;
      if (!wrappedIdentity) throw new CheckpointError("invalid-checkpoint");
      const identity = await this.invokeEnrollment({ command: "_worker_unlock_identity", args: { wrappedIdentity, passphrase } });
      this.publicIdentityValue = publicIdentity(identity);
      await this.commitCheckpoint();
      this.throwIfAborted(signal);
      await this.loadTransportToken();
      this.throwIfAborted(signal);
      this.phaseValue = "ready";
      this.rememberController = remember ? new AbortController() : undefined;
      this.rememberOutcome = remember
        ? this.rememberUnlock(passphrase, rememberedUnlockGeneration, this.rememberController?.signal)
        : Promise.resolve({ remember: "skipped" });
    });
  }

  private async invokeEnrollment(request: { command: string; args: Record<string, unknown> }): Promise<CoreResult> {
    if (this.fatalReported || this.lifetime.signal.aborted || this.phaseValue === "closed") {
      throw new BrowserSessionError("closed");
    }
    try {
      return await this.options.core.invoke(request);
    } catch (error: unknown) {
      if (!(error instanceof CoreRejectedError)) this.fatal(asError(error));
      throw error;
    }
  }

  public async rotate(profile: unknown, header: unknown, passphrase: string): Promise<void> {
    this.requireReady();
    const rememberedUnlockGeneration = this.rememberedUnlockGeneration;
    const previousWrappedIdentity = this.wrappedIdentity;
    let checkpoint: CheckpointInput | undefined;
    try {
      const result = await this.runtime.mutate({
        invoke: () => this.options.core.invoke({ command: "_worker_rotate_identity", args: { profile, header, passphrase } }),
        capture: async generation => checkpoint = await this.capture(generation),
      });
      this.applyCheckpoint(checkpoint, result.generation);
      if (previousWrappedIdentity) this.rekeyRememberedUnlock(previousWrappedIdentity, passphrase, rememberedUnlockGeneration);
    } catch (error: unknown) {
      this.applyHandledCheckpoint(checkpoint, error);
      throw error;
    }
  }

  /** Trusted Worker-internal operation; the SharedWorker entry must never route UI messages here. */
  public async query(command: string, args: Record<string, unknown>): Promise<CoreResult> {
    this.requireReady();
    return this.runtime.read(async () => {
      this.requireReady();
      try {
        if (command === "snapshot") {
          const conversationId = args.conversationOnly === true && typeof args.conversationId === "string" ? args.conversationId : undefined;
          await this.hydrateDraftMediaInRuntime(conversationId);
        }
        return await this.options.core.invoke({ command, args });
      } catch (error: unknown) {
        if (!(error instanceof CoreRejectedError)) this.fatal(asError(error));
        throw error;
      }
    });
  }

  /** Hydrates only checkpointed draft ciphertext before core paths that inspect draft media. */
  public async hydrateDraftMedia(): Promise<void> {
    this.requireReady();
    return this.runtime.read(async () => {
      this.requireReady();
      try {
        await this.hydrateDraftMediaInRuntime();
      } catch (error: unknown) {
        this.fatal(asError(error));
        throw error;
      }
    });
  }

  /** Trusted Worker-internal operation; the SharedWorker entry must never route UI messages here. */
  public async mutate(command: string, args: Record<string, unknown>): Promise<CoreResult> {
    this.requireReady();
    const indexOnly = command === "advance_search_index";
    let capturedFrom = this.generationValue;
    let checkpoint: CheckpointInput | undefined;
    try {
      const result = await this.runtime.mutate({
        invoke: async () => {
          this.requireReady();
          if (draftMediaMutation(command)) await this.hydrateDraftMediaInRuntime();
          return this.options.core.invoke({ command, args });
        },
        capture: async generation => {
          capturedFrom = generation;
          checkpoint = await this.capture(generation);
          return checkpoint;
        },
      });
      this.applyCheckpoint(checkpoint, result.generation, indexOnly ? result.generation - capturedFrom : 0);
      return result.value;
    } catch (error: unknown) {
      this.applyHandledCheckpoint(checkpoint, error, capturedFrom, indexOnly);
      throw error;
    }
  }

  public async commitOwnerPromotion(responseJson: string): Promise<CoreResult> {
    this.requireReady();
    let checkpoint: CheckpointInput | undefined;
    let verified = false;
    try {
      const result = await this.runtime.mutate({
        preflight: async () => {
          this.requireReady();
          await this.options.core.invoke({ command: "_worker_verify_owner_promotion_response", args: { responseJson } });
          verified = true;
        },
        invoke: () => this.options.core.invoke({ command: "_worker_commit_owner_promotion", args: { responseJson } }),
        capture: async generation => checkpoint = await this.capture(generation),
      });
      this.applyCheckpoint(checkpoint, result.generation);
      if (isRecord(result.value) && (result.value.outcome === "promoted" || result.value.outcome === "already_owner")) this.publicIdentityValue = { role: "owner" };
      return result.value;
    } catch (error: unknown) {
      if (verified) this.applyHandledCheckpoint(checkpoint, error);
      throw error;
    }
  }

  /** Worker-private storage primitive; it is not an installation authorization. */
  public async storePluginArchive(input: { pluginId: string; sha256: string; bytes: Uint8Array; signing: ArchiveSigning }): Promise<{ installId: string; objectId: string; ciphertextBytes: number }> {
    this.requireReady();
    const { pluginId, sha256, bytes: source } = input;
    const signing = archiveSigning(pluginId, input.signing);
    if (typeof pluginId !== "string" || pluginId.length > 100 || !PLUGIN_ID.test(pluginId) ||
      typeof sha256 !== "string" || !/^[0-9a-f]{64}$/.test(sha256) ||
      !(source instanceof Uint8Array) || source.byteLength === 0 || source.byteLength > MAX_PLUGIN_ARCHIVE_BYTES || !signing) {
      throw new BrowserSessionError("cancelled");
    }
    const slot = crypto.randomUUID();
    const inputPath = `${ROOT}/plugin-archive-input/${slot}.zip`;
    const outputPath = `${ROOT}/plugin-archive-output/${slot}.ppss`;
    const bytes = new Uint8Array(source);
    let checkpoint: CheckpointInput | undefined;
    let archive: { id: string; ciphertext: Uint8Array; retainedIds: string[] } | undefined;
    try {
      const result = await this.runtime.mutate({
        invoke: async () => {
          this.throwIfAborted(undefined);
          this.requireReady();
          let inputOwned = false;
          let outputOwned = false;
          try {
            for (const name of ["plugin-archive-input", "plugin-archive-output"]) {
              const directory = `${ROOT}/${name}`;
              if (!this.options.filesystem.readdir(ROOT).includes(name)) this.options.filesystem.mkdir(directory);
              const stat = this.options.filesystem.lstat(directory);
              if (this.options.filesystem.isLink(stat.mode) || !this.options.filesystem.isDir(stat.mode)) throw new CheckpointError("invalid-checkpoint");
            }
            if (this.options.filesystem.readdir(`${ROOT}/plugin-archive-input`).includes(`${slot}.zip`) ||
              this.options.filesystem.readdir(`${ROOT}/plugin-archive-output`).includes(`${slot}.ppss`)) throw new CheckpointError("invalid-checkpoint");
            inputOwned = true;
            outputOwned = true;
            this.options.filesystem.writeFile(inputPath, bytes);
            const value = await this.options.core.invoke({ command: "_worker_store_plugin_archive", args: { slot, pluginId, sha256, signing } });
            if (!isRecord(value)) throw new CheckpointError("invalid-checkpoint");
            const { installId, objectId, ciphertextBytes, retainedIds } = value as Record<string, unknown>;
            if (typeof installId !== "string" || !CANONICAL_LOWERCASE_UUID_PATTERN.test(installId) || typeof objectId !== "string" || !CANONICAL_LOWERCASE_UUID_PATTERN.test(objectId) ||
              typeof ciphertextBytes !== "number" || !Number.isSafeInteger(ciphertextBytes) || ciphertextBytes <= 0 || ciphertextBytes > MAX_PLUGIN_ARCHIVE_CIPHERTEXT_BYTES ||
              !Array.isArray(retainedIds) || retainedIds.some(id => typeof id !== "string" || !CANONICAL_LOWERCASE_UUID_PATTERN.test(id)) ||
              new Set(retainedIds).size !== retainedIds.length || retainedIds.includes(objectId) || retainedIds.length >= 8) throw new CheckpointError("invalid-checkpoint");
            const before = this.options.filesystem.lstat(outputPath);
            if (this.options.filesystem.isLink(before.mode) || !this.options.filesystem.isFile(before.mode) || before.size !== ciphertextBytes) throw new CheckpointError("invalid-checkpoint");
            const ciphertext = new Uint8Array(this.options.filesystem.readFile(outputPath));
            const after = this.options.filesystem.lstat(outputPath);
            if (this.options.filesystem.isLink(after.mode) || !this.options.filesystem.isFile(after.mode) || after.size !== ciphertextBytes || ciphertext.byteLength !== ciphertextBytes) throw new CheckpointError("invalid-checkpoint");
            archive = { id: objectId, ciphertext, retainedIds };
            return { installId, objectId, ciphertextBytes };
          } finally {
            try {
              if (inputOwned) cleanupArchiveSlot(this.options.filesystem, "plugin-archive-input", `${slot}.zip`);
            } finally {
              if (outputOwned) cleanupArchiveSlot(this.options.filesystem, "plugin-archive-output", `${slot}.ppss`);
            }
          }
        },
        capture: async generation => {
          checkpoint = await this.capture(generation);
          if (archive) checkpoint.pluginArchives = { added: [{ id: archive.id, ciphertext: archive.ciphertext }], retainedIds: archive.retainedIds };
          return checkpoint;
        },
      });
      this.applyCheckpoint(checkpoint, result.generation);
      this.throwIfAborted(undefined);
      this.requireReady();
      return result.value;
    } catch (error: unknown) {
      this.applyHandledCheckpoint(checkpoint, error);
      throw error;
    } finally {
      bytes.fill(0);
    }
  }

  /** Worker-only authenticated storage read, not a publisher trust decision. */
  public async openPluginArchive(input: { installId: string; objectId: string }): Promise<{ bytes: Uint8Array; sha256: string; pluginId: string; signing: ArchiveSigning }> {
    this.requireReady();
    const { installId, objectId } = input;
    if (typeof installId !== "string" || !CANONICAL_LOWERCASE_UUID_PATTERN.test(installId) || typeof objectId !== "string" || !CANONICAL_LOWERCASE_UUID_PATTERN.test(objectId)) throw new BrowserSessionError("cancelled");
    let plaintext: Uint8Array | undefined;
    try {
      const result = await this.runtime.read(async () => {
        if (this.lifetime.signal.aborted) return undefined;
        this.requireReady();
        const ciphertext = await this.options.checkpoint.readPluginArchive(objectId, this.generationValue);
        if (this.lifetime.signal.aborted) return undefined;
        this.requireReady();
        if (ciphertext.byteLength === 0 || ciphertext.byteLength > MAX_PLUGIN_ARCHIVE_CIPHERTEXT_BYTES) throw new CheckpointError("invalid-checkpoint");
        const slot = crypto.randomUUID();
        const inputDirectory = "plugin-archive-sealed-input";
        const outputDirectory = "plugin-archive-checked-output";
        const inputName = `${slot}.ppss`;
        const outputName = `${slot}.zip`;
        let owned = false;
        try {
          for (const name of [inputDirectory, outputDirectory]) {
            const path = `${ROOT}/${name}`;
            if (!this.options.filesystem.readdir(ROOT).includes(name)) this.options.filesystem.mkdir(path);
            const stat = this.options.filesystem.lstat(path);
            if (this.options.filesystem.isLink(stat.mode) || !this.options.filesystem.isDir(stat.mode)) throw new CheckpointError("invalid-checkpoint");
          }
          if (this.options.filesystem.readdir(`${ROOT}/${inputDirectory}`).includes(inputName) ||
            this.options.filesystem.readdir(`${ROOT}/${outputDirectory}`).includes(outputName)) throw new CheckpointError("invalid-checkpoint");
          owned = true;
          this.options.filesystem.writeFile(`${ROOT}/${inputDirectory}/${inputName}`, ciphertext);
          const value = await this.options.core.invoke({ command: "_worker_open_plugin_archive", args: { slot, installId, objectId } });
          if (this.lifetime.signal.aborted) return undefined;
          this.requireReady();
          if (!hasExactOwnFields(value, ["plaintextBytes", "sha256", "pluginId", "signing"])) throw new CheckpointError("invalid-checkpoint");
          const { plaintextBytes, sha256, pluginId, signing: evidence } = value as Record<string, unknown>;
          const signing = typeof pluginId === "string" && hasExactOwnFields(evidence, ["signature", "signer", "publisherKey"]) ? archiveSigning(pluginId, evidence) : undefined;
          if (typeof plaintextBytes !== "number" || !Number.isSafeInteger(plaintextBytes) || plaintextBytes <= 0 || plaintextBytes > MAX_PLUGIN_ARCHIVE_BYTES ||
            typeof sha256 !== "string" || !/^[0-9a-f]{64}$/.test(sha256) ||
            typeof pluginId !== "string" || pluginId.length > 100 || !PLUGIN_ID.test(pluginId) || !signing) throw new CheckpointError("invalid-checkpoint");
          const directoryStat = this.options.filesystem.lstat(`${ROOT}/${outputDirectory}`);
          if (this.options.filesystem.isLink(directoryStat.mode) || !this.options.filesystem.isDir(directoryStat.mode)) throw new CheckpointError("invalid-checkpoint");
          const outputPath = `${ROOT}/${outputDirectory}/${outputName}`;
          const before = this.options.filesystem.lstat(outputPath);
          if (this.options.filesystem.isLink(before.mode) || !this.options.filesystem.isFile(before.mode) || before.size !== plaintextBytes) throw new CheckpointError("invalid-checkpoint");
          const temporary = this.options.filesystem.readFile(outputPath);
          try { plaintext = new Uint8Array(temporary); }
          finally { temporary.fill(0); }
          const after = this.options.filesystem.lstat(outputPath);
          if (this.options.filesystem.isLink(after.mode) || !this.options.filesystem.isFile(after.mode) || after.size !== plaintextBytes || plaintext.byteLength !== plaintextBytes) throw new CheckpointError("invalid-checkpoint");
          return { bytes: plaintext, sha256, pluginId, signing };
        } finally {
          if (owned) {
            try { cleanupArchiveSlot(this.options.filesystem, inputDirectory, inputName); }
            finally { cleanupArchiveSlot(this.options.filesystem, outputDirectory, outputName); }
          }
        }
      });
      this.throwIfAborted(undefined);
      this.requireReady();
      if (!result) throw new BrowserSessionError("cancelled");
      return result;
    } catch (error: unknown) {
      plaintext?.fill(0);
      throw error;
    }
  }

  public async hydrate(id: string): Promise<void> {
    this.requireReady();
    return this.runtime.read(async () => {
      this.requireReady();
      try {
        await hydrateCipher(id, this.generationValue, this.options.checkpoint, this.options.filesystem);
      } catch (error: unknown) {
        this.fatal(asError(error));
        throw error;
      }
    });
  }

  /** Worker-private media bridge; renderer RPC never accepts filesystem paths. */
  public async readCiphertext(file: string, expectedBytes: number, signal: AbortSignal): Promise<Uint8Array> {
    this.requireReady();
    if (!CIPHER_FILE.test(file) || !Number.isSafeInteger(expectedBytes) || expectedBytes <= 0 || expectedBytes > MAX_CIPHERTEXT_MEDIA_BYTES || signal.aborted) throw new BrowserSessionError("cancelled");
    return this.runtime.read(async () => {
      this.requireReady();
      if (signal.aborted) throw new BrowserSessionError("cancelled");
      const bytes = new Uint8Array(this.options.filesystem.readFile(`${ROOT}/${file}`));
      if (bytes.byteLength !== expectedBytes) throw new CheckpointError("invalid-checkpoint");
      return bytes;
    });
  }

  public async stageDownload(bytes: Uint8Array, signal: AbortSignal): Promise<string> {
    this.requireReady();
    if (bytes.byteLength === 0 || bytes.byteLength > MAX_CIPHERTEXT_MEDIA_BYTES || signal.aborted) throw new BrowserSessionError("cancelled");
    return this.runtime.read(async () => {
      this.requireReady();
      if (signal.aborted) throw new BrowserSessionError("cancelled");
      const directory = `${ROOT}/worker-input`;
      if (!this.options.filesystem.readdir(ROOT).includes("worker-input")) this.options.filesystem.mkdir(directory);
      const name = `${crypto.randomUUID()}.ppss`;
      this.options.filesystem.writeFile(`${directory}/${name}`, new Uint8Array(bytes));
      return name;
    });
  }

  public async stageInput(bytes: Uint8Array): Promise<string> {
    return this.stageDownload(bytes, new AbortController().signal);
  }

  /** Removes a Worker-only downloaded ciphertext staging file; callers cannot supply a path. */
  public async cleanupStagedDownload(source: string): Promise<void> {
    if (!/^[0-9a-f-]{36}\.ppss$/.test(source)) return;
    await this.runtime.read(async () => {
      try { this.options.filesystem.unlink(`${ROOT}/worker-input/${source}`); } catch {}
    });
  }

  /** Stages browser plaintext, invokes the core, checkpoints, and removes the staging file as one serialized operation. */
  public async prepareAttachment(bytes: Uint8Array, displayName: string, mediaType: string): Promise<CoreResult> {
    this.requireReady();
    if (bytes.byteLength === 0 || bytes.byteLength > MAX_PLAINTEXT_MEDIA_BYTES) throw new BrowserSessionError("cancelled");
    let checkpoint: CheckpointInput | undefined;
    const name = `${crypto.randomUUID()}.ppss`;
    const path = `${ROOT}/worker-input/${name}`;
    try {
      const result = await this.runtime.mutate({
        invoke: async () => {
          this.requireReady();
          const directory = `${ROOT}/worker-input`;
          if (!this.options.filesystem.readdir(ROOT).includes("worker-input")) this.options.filesystem.mkdir(directory);
          this.options.filesystem.writeFile(path, new Uint8Array(bytes));
          return this.options.core.invoke({ command: "prepare_attachment", args: { temporaryInputFilename: name, displayName, mediaType } });
        },
        capture: async generation => checkpoint = await this.capture(generation),
      });
      this.applyCheckpoint(checkpoint, result.generation);
      return await this.withPreview(result.value);
    } catch (error: unknown) {
      this.applyHandledCheckpoint(checkpoint, error);
      throw error;
    } finally {
      try { this.options.filesystem.unlink(path); } catch {}
    }
  }

  /** Returns a sanitized PNG data URL for one attachment without exposing its plaintext path. */
  public async previewAttachment(id: string): Promise<string | undefined> {
    this.requireReady();
    if (!/^[0-9a-f-]{36}$/.test(id)) return undefined;
    const cached = this.previews.get(id);
    if (cached !== undefined) {
      this.previews.delete(id);
      this.previews.set(id, cached);
      return cached;
    }
    if (this.previewedIds.has(id)) return undefined;
    let previewUrl: unknown;
    try {
      previewUrl = await this.runtime.read(async () => {
        this.requireReady();
        const info = await this.options.core.invoke({ command: "attachment_info", args: { id } });
        if (!isLocallyPreviewableAttachment(info)) throw new CoreRejectedError("media-pending");
        attachmentBytes(info);
        await hydrateCipher(id, this.generationValue, this.options.checkpoint, this.options.filesystem);
        const value = await this.options.core.invoke({ command: "preview_attachment", args: { id } });
        return isRecord(value) ? (value as Record<string, unknown>).previewUrl : undefined;
      });
    } catch {
      return undefined;
    }
    if (this.lifetime.signal.aborted || this.phaseValue !== "ready") return undefined;
    if (typeof previewUrl !== "string" || previewUrl.length > MAX_PREVIEW_URL_BYTES || !/^data:image\/png;base64,[A-Za-z0-9+/]*={0,2}$/.test(previewUrl)) {
      this.previewedIds.add(id);
      return undefined;
    }
    if (this.previews.has(id)) {
      this.previews.delete(id);
    } else if (this.previews.size >= PREVIEW_CACHE_LIMIT) {
      const oldest = this.previews.keys().next().value;
      if (oldest !== undefined) this.previews.delete(oldest);
    }
    this.previews.set(id, previewUrl);
    return previewUrl;
  }

  public async readWorkerOutput(id: string, expectedBytes: number): Promise<Uint8Array> {
    this.requireReady();
    if (!/^[0-9a-f-]{36}$/.test(id) || !Number.isSafeInteger(expectedBytes) || expectedBytes < 0 || expectedBytes > MAX_PLAINTEXT_MEDIA_BYTES) throw new BrowserSessionError("cancelled");
    return this.runtime.read(async () => {
      this.requireReady();
      const path = `${ROOT}/worker-output/${id}`;
      const bytes = new Uint8Array(this.options.filesystem.readFile(path));
      if (bytes.byteLength !== expectedBytes) throw new CheckpointError("invalid-checkpoint");
      return bytes;
    });
  }

  /** Exports media and deletes the Worker-only plaintext output after its serialized mutation settles. */
  public async exportAttachment(id: string): Promise<Record<string, unknown> & { bytes: Uint8Array }> {
    this.requireReady();
    if (!/^[0-9a-f-]{36}$/.test(id)) throw new BrowserSessionError("cancelled");
    const outputId = crypto.randomUUID();
    const path = `${ROOT}/worker-output/${outputId}`;
    try {
      return await this.accessMedia(id, MAX_PLAINTEXT_MEDIA_BYTES, false, async () => {
        this.requireReady();
        const value = await this.options.core.invoke({ command: "export_attachment", args: { id, outputId } });
        return exportedAttachment(value, outputId, path, this.options.filesystem, MAX_PLAINTEXT_MEDIA_BYTES);
      });
    } finally { try { this.options.filesystem.unlink(path); } catch {} }
  }

  /** Checks availability, hydrates, and exports under one checkpointed mutation. */
  public async openMediaAttachment(id: string, maxBytes: number): Promise<Record<string, unknown> & { bytes: Uint8Array }> {
    this.requireReady();
    if (!/^[0-9a-f-]{36}$/.test(id) || !Number.isSafeInteger(maxBytes) || maxBytes <= 0 || maxBytes > MAX_PLAINTEXT_MEDIA_BYTES) throw new BrowserSessionError("cancelled");
    const outputId = crypto.randomUUID();
    const path = `${ROOT}/worker-output/${outputId}`;
    try {
      return await this.accessMedia(id, maxBytes, true, async () => {
        const value = await this.options.core.invoke({ command: "export_attachment", args: { id, outputId } });
        return exportedAttachment(value, outputId, path, this.options.filesystem, maxBytes);
      });
    } finally { try { this.options.filesystem.unlink(path); } catch {} }
  }

  /** Produces and consumes a private metadata-free derivative without exposing a Worker path. */
  public async publicImage(id: string): Promise<Record<string, unknown> & { bytes: Uint8Array; name: string }> {
    this.requireReady();
    if (!/^[0-9a-f-]{36}$/.test(id)) throw new BrowserSessionError("cancelled");
    const outputId = crypto.randomUUID();
    const path = `${ROOT}/worker-output/${outputId}`;
    try {
      return await this.accessMedia(id, MAX_PLAINTEXT_MEDIA_BYTES, false, async () => {
        this.requireReady();
        const value = await this.options.core.invoke({ command: "public_image", args: { id, outputId } });
        if (!isRecord(value)) throw new BrowserCoreError("core-error");
        const output = value as Record<string, unknown>;
        const byteSize = output.byteSize;
        const name = output.name;
        if (output.file !== `worker-output/${outputId}` || typeof byteSize !== "number" || !Number.isSafeInteger(byteSize) || byteSize <= 0 || byteSize > MAX_PLAINTEXT_MEDIA_BYTES || typeof name !== "string" || !/^[A-Za-z0-9_.-]{1,128}$/.test(name)) throw new BrowserCoreError("core-error");
        const bytes = new Uint8Array(this.options.filesystem.readFile(path));
        if (bytes.byteLength !== byteSize) throw new BrowserCoreError("core-error");
        return { ...output, name, bytes };
      });
    } finally { try { this.options.filesystem.unlink(path); } catch {} }
  }

  public tokenForTransport(): string {
    this.requireReady();
    if (!this.transportToken) throw new BrowserSessionError("closed");
    return this.transportToken;
  }

  public async shutdown(): Promise<void> {
    if (this.phaseValue === "closed") return;
    this.lifetime.abort();
    this.previews.clear();
    this.previewedIds.clear();
    const liveTeardown = this.options.liveTeardown;
    if (liveTeardown) await liveTeardown().catch(() => undefined);
    this.phaseValue = "closed";
    this.transportToken = undefined;
    this.publicIdentityValue = undefined;
  }

  private async withPreview(value: CoreResult): Promise<CoreResult> {
    if (!isRecord(value)) return value;
    const attachment = value as Record<string, unknown>;
    if (typeof attachment.id !== "string") return value;
    const previewUrl = await this.previewAttachment(attachment.id);
    return previewUrl ? { ...attachment, previewUrl } : attachment;
  }

  private async recoverRememberedUnlock(): Promise<void> {
    const wrappedIdentity = this.wrappedIdentity;
    if (!wrappedIdentity || !this.options.rememberedUnlock) return;
    const rememberedUnlockGeneration = this.rememberedUnlockGeneration;
    const passphrase = await this.recoverRememberedPassphraseWithinBootDeadline(wrappedIdentity);
    if (!passphrase || rememberedUnlockGeneration !== this.rememberedUnlockGeneration || this.phaseValue !== "locked") return;
    try {
      await this.unlockWithPassphrase(passphrase, undefined, false, rememberedUnlockGeneration);
    } catch (error: unknown) {
      if (error instanceof CoreRejectedError) {
        await this.discardRememberedUnlock();
        return;
      }
      throw error;
    }
  }

  private async recoverRememberedPassphraseWithinBootDeadline(wrappedIdentity: string): Promise<string | undefined> {
    const rememberedUnlock = this.options.rememberedUnlock;
    if (!rememberedUnlock) return undefined;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    const timedOut = Symbol("remembered-unlock-timeout");
    try {
      const passphrase = await Promise.race([
        rememberedUnlock.recover(wrappedIdentity).catch(() => undefined),
        new Promise<typeof timedOut>(resolve => {
          timeout = setTimeout(() => {
            resolve(timedOut);
          }, REMEMBERED_UNLOCK_BOOT_TIMEOUT_MS);
        }),
      ]);
      if (passphrase === timedOut) {
        this.rememberedUnlockGeneration += 1;
        return undefined;
      }
      return passphrase;
    } finally {
      if (timeout !== undefined) clearTimeout(timeout);
    }
  }

  private rememberUnlock(passphrase: string, generation: number, signal?: AbortSignal): Promise<RememberOutcome> {
    const wrappedIdentity = this.wrappedIdentity;
    if (!wrappedIdentity || generation !== this.rememberedUnlockGeneration || !this.options.rememberedUnlock) return Promise.resolve({ remember: "failed" });
    return this.options.rememberedUnlock.remember(wrappedIdentity, passphrase, signal).catch(() => ({ remember: "failed" }));
  }

  private rekeyRememberedUnlock(previousWrappedIdentity: string, passphrase: string, generation: number): void {
    const rememberedUnlock = this.options.rememberedUnlock;
    if (!rememberedUnlock) return;
    void rememberedUnlock.recover(previousWrappedIdentity)
      .then(recoveredPassphrase => {
        if (recoveredPassphrase) void this.rememberUnlock(passphrase, generation);
      })
      .catch(() => undefined);
  }

  private async discardRememberedUnlock(): Promise<void> {
    this.rememberedUnlockGeneration += 1;
    await this.options.rememberedUnlock?.clear().catch(() => undefined);
  }

  /** Ensures work accepted before shutdown finishes before the owner lock is released. */
  public async drain(): Promise<void> { await this.runtime.drain(); }

  private async lifecycle(expected: BrowserSessionPhase, signal: AbortSignal | undefined, operation: () => Promise<void>): Promise<void> {
    if (this.lifecycleBusy) throw new BrowserSessionError("busy");
    this.requirePhase(expected);
    this.throwIfAborted(signal);
    this.lifecycleBusy = true;
    try {
      await operation();
    } catch (error: unknown) {
      if (error instanceof BrowserSessionError && error.code === "cancelled") {
        await this.shutdown();
        throw error;
      }
      if (error instanceof CoreRejectedError) throw error;
      this.fatal(asError(error));
      if (error instanceof BrowserCoreError) throw new CoreRejectedError("core");
      throw error;
    } finally {
      this.lifecycleBusy = false;
    }
  }

  private async commitCheckpoint(): Promise<void> {
    const checkpoint = await this.capture(this.generationValue);
    const generation = await this.options.checkpoint.commit(checkpoint);
    this.applyCheckpoint(checkpoint, generation);
    this.createRuntime();
  }

  private async accessMedia<T>(id: string, maxBytes: number, retainLease: boolean, operation: () => Promise<T>): Promise<T> {
    const preflight = await this.query("attachment_info", { id });
    if (!isReadyAttachment(preflight)) throw new CoreRejectedError("media-pending");
    if (attachmentBytes(preflight) > maxBytes) throw new CoreRejectedError("unsupported");
    let checkpoint: CheckpointInput | undefined;
    try {
      const result = await this.runtime.mutate({
        invoke: async () => {
          this.requireReady();
          const info = await this.options.core.invoke({ command: "attachment_info", args: { id } });
          if (!isReadyAttachment(info)) throw new CoreRejectedError("media-pending");
          if (attachmentBytes(info) > maxBytes) throw new CoreRejectedError("unsupported");
          await this.options.core.invoke({ command: "retain_attachment_ciphertext", args: { id } });
          try {
            await hydrateCipher(id, this.generationValue, this.options.checkpoint, this.options.filesystem);
            const value = await operation();
            await this.options.core.invoke({ command: "touch_attachment_ciphertext", args: { id } });
            if (!retainLease) await this.options.core.invoke({ command: "release_attachment_ciphertext", args: { id } });
            return value;
          } catch (error: unknown) {
            try { await this.options.core.invoke({ command: "release_attachment_ciphertext", args: { id } }); } catch {}
            throw error;
          }
        },
        capture: async generation => checkpoint = await this.capture(generation),
      });
      this.applyCheckpoint(checkpoint, result.generation);
      return result.value;
    } catch (error: unknown) {
      this.applyHandledCheckpoint(checkpoint, error);
      throw error;
    }
  }

  private async capture(expectedGeneration: number): Promise<CheckpointInput> {
    return captureFilesystemCheckpoint({
      fs: this.options.filesystem,
      core: this.options.core,
      expectedGeneration,
      previousFiles: this.files,
    });
  }

  private async hydrateDraftMediaInRuntime(conversationId?: string): Promise<void> {
    const args = conversationId === undefined ? {} : { conversationId };
    const result = await this.options.core.invoke({ command: "_worker_draft_attachment_ids", args });
    const attachmentIds = draftAttachmentIds(result);
    for (const id of attachmentIds) {
      if (this.committedPaths.has(`client.db.media/cipher/${id}.ppss`) && !hasHydratedCipher(id, this.options.filesystem)) {
        await hydrateCipher(id, this.generationValue, this.options.checkpoint, this.options.filesystem);
      }
    }
  }

  private applyHandledCheckpoint(checkpoint: CheckpointInput | undefined, error: unknown, capturedFrom?: number, indexOnly = false): void {
    if (checkpoint && error instanceof CoreRejectedError) this.applyCheckpoint(checkpoint, Math.max(this.generationValue, (capturedFrom ?? this.generationValue) + 1), indexOnly ? 1 : 0);
  }

  private applyCheckpoint(checkpoint: CheckpointInput | undefined, generation: number, searchIndexDelta = 0): void {
    if (!checkpoint) throw new CheckpointError("storage-unavailable");
    this.generationValue = generation;
    this.searchIndexCommitsValue += searchIndexDelta;
    this.files = [...checkpoint.files.map(file => file.path), ...(checkpoint.retainedCipherPaths ?? [])];
    this.committedPaths = new Set(this.files);
    this.wrappedIdentity = decodeWrappedIdentity(checkpoint.wrappedCredentials);
  }

  private async loadTransportToken(): Promise<void> {
    const result = await this.options.core.invoke({ command: "_worker_transport_token", args: {} });
    if (!isRecord(result)) {
      throw new BrowserCoreError("core-error");
    }
    const deviceToken = (result as Record<string, unknown>).deviceToken;
    if (typeof deviceToken !== "string" || !deviceToken) throw new BrowserCoreError("core-error");
    this.transportToken = deviceToken;
  }

  private assertFreshFilesystem(): void {
    if (!this.options.filesystem.readdir("/").includes("peppy")) return;
    if (this.options.filesystem.readdir(ROOT).includes("client.db")) throw new CheckpointError("invalid-checkpoint");
  }

  private createRuntime(): void {
    this.runtime = new SerializedRuntime(this.options.checkpoint, cause => this.fatal(cause), this.generationValue);
  }

  private requireReady(): void { this.requirePhase("ready"); }
  private requirePhase(expected: BrowserSessionPhase): void {
    if (this.phaseValue === "closed") throw new BrowserSessionError("closed");
    if (this.phaseValue !== expected) throw new BrowserSessionError("not-ready");
  }

  private throwIfAborted(signal: AbortSignal | undefined): void {
    if (signal?.aborted || this.lifetime.signal.aborted) throw new BrowserSessionError("cancelled");
  }

  private fatal(error: Error): void {
    void this.shutdown();
    if (this.fatalReported) return;
    this.fatalReported = true;
    this.options.onFatal(error);
  }
}

function decodeWrappedIdentity(bytes: Uint8Array): string {
  if (bytes.byteLength === 0 || bytes.byteLength > 64 * 1024) throw new CheckpointError("invalid-checkpoint");
  try {
    const value = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    if (!value) throw new Error("empty");
    return value;
  } catch {
    throw new CheckpointError("invalid-checkpoint");
  }
}

function asError(error: unknown): Error {
  return error instanceof Error ? error : new BrowserCoreError("core-error");
}

function cleanupArchiveSlot(fs: EmscriptenFilesystem, directory: string, name: string): void {
  const path = `${ROOT}/${directory}`;
  const stat = fs.lstat(path);
  if (fs.isLink(stat.mode) || !fs.isDir(stat.mode)) throw new CheckpointError("invalid-checkpoint");
  if (fs.readdir(path).includes(name)) fs.unlink(`${path}/${name}`);
}

function draftAttachmentIds(value: CoreResult): string[] {
  if (!isRecord(value)) throw new BrowserCoreError("core-error");
  const ids = (value as Record<string, unknown>).attachmentIds;
  if (!Array.isArray(ids) || ids.some(id => typeof id !== "string")) throw new BrowserCoreError("core-error");
  return ids;
}

function draftMediaMutation(command: string): boolean {
  return command === "save_draft"
    || command === "begin_compose_intent"
    || command === "end_compose_intent"
    || command === "resolve_draft_conflict"
    || command === "_worker_draft_apply_changes"
    || command === "_worker_draft_finish_bootstrap";
}

function publicIdentity(value: CoreResult): BrowserPublicIdentity {
  if (!isRecord(value)) throw new BrowserCoreError("core-error");
  const role = (value as Record<string, unknown>).role;
  if (role !== "owner" && role !== "device" && role !== "gateway") throw new BrowserCoreError("core-error");
  return { role };
}
