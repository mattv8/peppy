import { throwIfFatalTransferError, transferContactPhotoUploads, transferDraftUploads, transferMedia, type MediaTransferResult, type WorkerMediaBridge } from "./scheduler-media.js";
import { SchedulerProtocol, type VaultRefresh } from "./scheduler-protocol.js";
import { TransportError } from "./transport.js";
import { CoreRejectedError, isSnapshotTooLarge } from "./core.js";
import { isPerItemFailure } from "./failure-classification.js";
import type { AttachmentRetentionDriver } from "./attachment-retention.js";
import { DraftTransport, type DraftChangesResponse, type DraftPushWire } from "./drafts.js";
import { isRecord, utf8ByteLength } from "./validation.js";

const PAGE_LIMIT = 100;
const OUTBOX_LIMIT = 32;
const MAX_OUTBOX_BATCHES = 8;
const MAX_REPLAY_PAGES = 20;
const APPLY_LIMIT = 8;
const HISTORY_WORK_STEP_LIMIT = 8;
const MAX_SNAPSHOT_ATTEMPTS = 3;
const SNAPSHOT_TOO_LARGE_RETRY_MS = 6 * 60 * 60 * 1000;
/** Manifest request limit; the server clamps any larger limit to this same maximum. */
const MAX_MANIFEST_PAGE = 5000;
const PAGE_BYTES = 8 * 1024 * 1024;
const REVIEW_BATCH_SIZE = 4;
const MAX_DRAFT_SEQUENCE = 9223372036854775807n;
const REPLAY_DISPATCH_BYTES = PAGE_BYTES - 64 * 1024;
/** Exact UTF-8 size of the ingest_batch dispatch body with an empty events array. */
const EMPTY_INGEST_DISPATCH_BYTES = utf8ByteLength(JSON.stringify({ command: "ingest_batch", args: { events: [] } }));

type ReplayEvent = { cursor: string; envelope: unknown };
type ReplayOutcome = "caughtUp" | "morePages";

export interface SchedulerSession {
  query(command: string, args: Record<string, unknown>): Promise<unknown>;
  mutate(command: string, args: Record<string, unknown>): Promise<unknown>;
  hydrate(id: string): Promise<void>;
  hydrateDraftMedia?(): Promise<void>;
  /** Session checkpoint generation, bumped by every committed mutation. */
  readonly generation?: number;
}
export interface SchedulerTransport {
  json(path: string, request: { method: "GET" | "POST" | "PUT" | "DELETE"; body?: unknown; signal?: AbortSignal; limit?: number }): Promise<unknown>;
  upload(path: string, bytes: Uint8Array, request?: { signal?: AbortSignal }): Promise<void>;
  download(path: string, request: { signal?: AbortSignal; limit?: number }): Promise<Uint8Array>;
  discard?(path: string, request: { method: "POST" | "DELETE"; body?: unknown; signal?: AbortSignal }): Promise<void>;
}

export type SchedulerConnection = "connected" | "offline" | "revoked" | "key-mismatch" | "error";
export interface SchedulerStatus { connection: SchedulerConnection; }
export type SchedulerSyncProgress = {
  phase: "receiving" | "applying" | "waitingForKeys" | "current";
  receivedThrough: string;
  processedThrough: string;
  targetHighWater?: string;
  snapshotReceived?: string;
  snapshotExpected?: string;
  snapshotRemaining?: string;
};
type SnapshotCounts = { snapshotReceived: string; snapshotExpected: string; snapshotRemaining: string };
export interface BrowserSchedulerOptions {
  media?: WorkerMediaBridge;
  hasPendingProjectionWork?: () => Promise<boolean>;
  rotateEpoch?: (profile: unknown, header: unknown, passphrase: string) => Promise<void>;
  onEpochUnlocked?: () => void;
  onPollSettled?: (status: SchedulerStatus) => void;
  onProgress?: (progress: SchedulerSyncProgress) => void;
  retention?: AttachmentRetentionDriver;
}

/** Bounded, single-flight Worker sync round. BrowserSession checkpoints every mutation before it resolves. */
export class BrowserScheduler {
  private running?: Promise<SchedulerStatus>;
  private controller?: AbortController;
  private statusValue: SchedulerStatus = { connection: "offline" };
  private readonly deferredMediaIds = new Set<string>();
  private protocol?: SchedulerProtocol;
  private epochValue?: VaultRefresh;
  private targetHighWater?: string;
  private lastObservedReplayHead: string | undefined;
  private mutationAttemptCountValue = 0;
  /** Generation deltas from scheduler-driven advance_search_index commits; subtracted by the host as index-only. */
  private searchIndexCommitsValue = 0;
  private appliedContextFingerprint = "";
  private readonly historyAttempts = new Set<string>();
  private lastPublishedProgress?: string;
  /** True when this round stopped outbox delivery on a coded server refusal; reset at each round start. */
  private outboxRejected = false;
  /** True when this round's last pull ended at the server head (empty or short page); reset at each round start. */
  private pullCaughtUp = false;
  private draftSyncFailed = false;
  private retentionNegotiationResolved = false;
  private draftSyncEnabled?: boolean;
  private snapshotTooLargeAt?: number;
  private reviewOffset = 0;

  private readonly session: SchedulerSession;

  public constructor(
    session: SchedulerSession,
    private readonly transport: SchedulerTransport,
    private readonly options: BrowserSchedulerOptions = {},
  ) {
    this.session = {
      query: (command, args) => session.query(command, args),
      mutate: async (command, args) => {
        this.mutationAttemptCountValue += 1;
        // history-search index advances commit on this shared session; count their generation
        // deltas so the host can exclude them as index-only (mirrors SearchIndexController.commitCount).
        const advance = command === "advance_search_index";
        const before = advance ? (session.generation ?? 0) : 0;
        try {
          return await session.mutate(command, args);
        } finally {
          if (advance) this.searchIndexCommitsValue += (session.generation ?? 0) - before;
        }
      },
      hydrate: id => session.hydrate(id),
      ...(session.hydrateDraftMedia ? { hydrateDraftMedia: () => session.hydrateDraftMedia!() } : {}),
    };
  }

  public get status(): SchedulerStatus { return this.statusValue; }
  public get epochStatus(): VaultRefresh | undefined { return this.epochValue; }
  public get mutationAttemptCount(): number { return this.mutationAttemptCountValue; }
  /** Generation commits made by scheduler-driven index-only maintenance, excluded from user-visible generation comparisons. */
  public get searchIndexCommits(): number { return this.searchIndexCommitsValue; }

  public observableStatusKey(): string {
    return JSON.stringify({
      mutationAttemptCount: this.mutationAttemptCountValue,
      connection: this.statusValue.connection,
      epoch: this.epochValue ?? null,
      producersReady: this.retentionNegotiationResolved,
      draftSyncEnabled: this.isDraftSyncEnabled,
      context: this.appliedContextFingerprint,
    });
  }

  public async ensureRetentionNegotiated(signal: AbortSignal): Promise<boolean> {
    await this.options.retention?.negotiate(signal);
    this.retentionNegotiationResolved = this.options.retention?.negotiationResolved ?? true;
    return this.retentionNegotiationResolved;
  }

  public get producersReady(): boolean { return this.retentionNegotiationResolved; }
  public get isDraftSyncEnabled(): boolean { return this.draftSyncEnabled !== false; }

  public async unlockNewEpoch(passphrase: string): Promise<void> {
    if (!this.protocol || !this.options.rotateEpoch) throw new TransportError("invalid");
    this.mutationAttemptCountValue += 1;
    this.epochValue = await this.protocol.unlockNewEpoch(passphrase, this.options.rotateEpoch, this.controller?.signal);
    this.options.onEpochUnlocked?.();
  }

  public poll(): Promise<SchedulerStatus> {
    if (this.running) return this.running;
    this.controller = new AbortController();
    const running = this.round(this.controller.signal)
      .then(() => this.setStatus(this.draftSyncFailed ? "error" : "connected"))
      .catch(error => {
        if (isCancelled(error)) throw error;
        // A refused import keeps the connection; the window was stamped where the core refused it.
        if (isSnapshotTooLarge(error)) return this.setStatus("connected");
        return this.setStatus(statusFor(error));
      })
    this.running = running.finally(() => {
      this.running = undefined;
      this.controller = undefined;
      this.options.onPollSettled?.(this.statusValue);
    });
    return this.running;
  }

  public stop(): void {
    this.lastObservedReplayHead = undefined;
    this.controller?.abort();
  }

  /** Registers trusted host-owned interest; renderer input never reaches this scheduler API. */
  public trackHistorySearch(attemptId: string): void {
    if (/^[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(attemptId)) this.historyAttempts.add(attemptId);
  }

  public untrackHistorySearch(attemptId: string): void { this.historyAttempts.delete(attemptId); }

  /** Makes a previously deferred attachment eligible for the next bounded poll. */
  /** User-requested retry (Reload): clears the window so the next round attempts one fresh import. */
  public retrySnapshotImport(): void {
    this.snapshotTooLargeAt = undefined;
    this.lastObservedReplayHead = undefined;
  }

  public retryAttachment(id: string): void {
    this.deferredMediaIds.delete(requiredString(id));
  }

  private async round(signal: AbortSignal): Promise<void> {
    this.lastPublishedProgress = undefined;
    this.outboxRejected = false;
    this.pullCaughtUp = false;
    try {
      throwIfAborted(signal);
      const retention = await this.options.retention?.prepareRound(signal);
      const negotiationResolved = retention?.negotiationResolved ?? true;
      const uploadsAllowed = retention === undefined || !retention.protocolEnabled || retention.dueExhausted;
      this.retentionNegotiationResolved = negotiationResolved;
      if (negotiationResolved && this.transport.discard) {
        const protocol = await this.protocolCoordinator();
        const outcome = await protocol.run(signal, {
          beforeSeal: uploadsAllowed
            ? async ids => this.recordMediaTransfer(await transferContactPhotoUploads(this.session, this.transport, this.options.media, ids, signal, this.deferredMediaIds))
            : async () => undefined,
          afterReferences: async () => this.recordMediaTransfer(await transferMedia(this.session, this.transport, this.options.media, signal, this.deferredMediaIds, uploadsAllowed)),
          repairSnapshot: async () => this.snapshot(signal),
          snapshotRefused: () => this.snapshotRetryBlocked(),
        });
        this.epochValue = outcome.vault;
      } else if (this.transport.discard === undefined || !negotiationResolved) {
        this.recordMediaTransfer(await transferMedia(this.session, this.transport, this.options.media, signal, this.deferredMediaIds, negotiationResolved && uploadsAllowed));
      }
      if (this.transport.discard) {
        try {
          await this.syncDrafts(signal, negotiationResolved && uploadsAllowed);
        } catch (error) {
          throwIfFatalDraftError(error, signal);
          this.draftSyncFailed ||= isActionableDraftError(error);
        }
      }
      await this.sendOutbox(signal);
      if (negotiationResolved) {
        let pull = await this.replay(signal);
        while (pull === "morePages") {
          throwIfAborted(signal);
          pull = await this.replay(signal);
        }
        this.pullCaughtUp = pull === "caughtUp";
        if (await this.hasPendingProjectionWork()) await this.apply(signal);
        await this.options.retention?.reconcile(signal);
      }
      await this.driveHistorySearch(signal);
      await this.refreshServerContext(signal);
      await this.publishProgress("applying");
    } catch (error) {
      // A refused import keeps the server reachable; it is not a connection error.
      await this.refreshOfflineContext(isSnapshotTooLarge(error) ? "connected" : statusFor(error), signal);
      throw error;
    }
  }

  private async protocolCoordinator(): Promise<SchedulerProtocol> {
    if (this.protocol) return this.protocol;
    const identity = object(await this.session.query("_worker_identity_metadata", {}));
    if (!this.transport.discard) throw new TransportError("invalid");
    this.protocol = new SchedulerProtocol(this.session, this.transport as SchedulerTransport & { discard: NonNullable<SchedulerTransport["discard"]> }, {
      vaultId: requiredString(identity.vaultId),
      deviceId: requiredString(identity.deviceId),
    });
    return this.protocol;
  }

  private async syncDrafts(signal: AbortSignal, allowDraftUploads: boolean): Promise<void> {
    if (!this.transport.discard) return;
    const drafts = new DraftTransport({
      json: (path: string, request: { method: "GET" | "POST" | "PUT"; body?: unknown; signal?: AbortSignal; limit?: number }) => this.transport.json(path, request),
      discard: (path, request) => this.transport.discard!(path, request),
    });
    const bootstrap = object(await this.session.query("_worker_draft_bootstrap_required", {})).required === true;
    const cursor = bootstrap ? "0" : stringField(await this.session.query("_worker_draft_sync_cursor", {}), "cursor");
    const seenDraftIds = new Set<string>();
    let after = cursor;
    let incompletePush = false;
    try {
      for (;;) {
        const changes = await drafts.draftChanges(after, signal);
        await this.setDraftSyncSupport(true);
        collectDraftIds(changes, seenDraftIds);
        if (changes.changes.length === 0 && changes.next_after === after) {
          if (!changes.more) break;
          throw new TransportError("invalid");
        }
        const applied = object(await this.session.mutate("_worker_draft_apply_changes", changes));
        await this.session.hydrateDraftMedia?.();
        after = stringField(applied, "nextAfter");
        if (applied.more !== true) break;
      }
    } catch (error) {
      if (await isUnsupportedDraftRoute(error, drafts, signal)) {
        await this.setDraftSyncSupport(false);
        return;
      }
      throw error;
    }
    if (bootstrap) {
      await this.session.mutate("_worker_draft_finish_bootstrap", { draftIds: [...seenDraftIds] });
    }
    try {
      incompletePush = await this.reviewDrafts(drafts, signal);
    } catch (error) {
      if (signal.aborted || !(error instanceof CoreRejectedError || error instanceof TransportError && error.kind === "invalid")) {
        throwIfFatalDraftError(error, signal);
      }
      this.draftSyncFailed ||= isActionableDraftError(error);
      incompletePush = true;
    }
    if (allowDraftUploads) {
      const uploads = await transferDraftUploads(this.session, this.transport, this.options.media, signal, this.deferredMediaIds);
      this.recordMediaTransfer(uploads);
    }
    const pendingPushes = object(await this.session.query("_worker_draft_pending_pushes", {})).pushes;
    if (!Array.isArray(pendingPushes)) throw new TransportError("invalid");
    for (const push of pendingPushes) {
      const input = draftPush(push);
      const checkpoint = object(await this.session.mutate("_worker_draft_mark_push_attempt", {
        draftId: input.draftId,
        revisionId: input.revisionId,
      }));
      if (checkpoint.attempted === false) continue;
      if (checkpoint.attempted !== true) throw new TransportError("invalid");
      try {
        const outcome = await drafts.putDraft(input, signal);
        const baseRevisionId = input.request.base_revision_id ?? null;
        if (baseRevisionId !== null) draftUuid(baseRevisionId);
        await this.session.mutate("_worker_draft_record_push", { draftId: input.draftId, revisionId: input.revisionId, baseRevisionId, outcome });
      } catch (error) {
        throwIfFatalDraftError(error, signal);
        incompletePush = true;
        this.draftSyncFailed ||= isActionableDraftError(error);
      }
    }
    const pendingDiscards = object(await this.session.query("_worker_draft_pending_discards", {})).draftIds;
    if (!Array.isArray(pendingDiscards)) throw new TransportError("invalid");
    for (const draftId of pendingDiscards) {
      if (typeof draftId !== "string" || draftId.length === 0) throw new TransportError("invalid");
      await drafts.discardDraft(draftId, signal);
      await this.session.mutate("_worker_draft_record_discard", { draftId });
    }
    if (!incompletePush) this.draftSyncFailed = false;
  }

  private async reviewDrafts(drafts: DraftTransport, signal: AbortSignal): Promise<boolean> {
    const candidates = object(await this.session.query("_worker_draft_review_scan_candidates", {})).candidates;
    if (!Array.isArray(candidates)) throw new TransportError("invalid");
    if (candidates.length === 0) return false;
    const selected = Array.from({ length: Math.min(REVIEW_BATCH_SIZE, candidates.length) }, (_, index) =>
      object(candidates[(this.reviewOffset + index) % candidates.length]));
    this.reviewOffset = (this.reviewOffset + selected.length) % candidates.length;
    const batches = new Map<string, { candidate: Record<string, unknown>; heads: Map<string, { change: Record<string, unknown>; bytes: number }>; bytes: number; overflow: boolean }>();
    for (const candidate of selected) {
      const draftId = draftUuid(candidate.draftId);
      const normalized = {
        draftId,
        branchId: draftUuid(candidate.branchId),
        revisionId: draftUuid(candidate.revisionId),
        scanFence: draftScanFence(candidate.scanFence),
      };
      if (batches.has(draftId)) throw new TransportError("invalid");
      const bytes = utf8ByteLength(JSON.stringify({ command: "_worker_draft_finish_review_scan", args: { candidates: [normalized], heads: [] } }));
      batches.set(draftId, { candidate: normalized, heads: new Map(), bytes, overflow: false });
    }
    // Terminal identities stay sticky for this scan; the set is bounded by the selected candidates.
    const terminated = new Set<string>();
    let after = "0";
    for (;;) {
      throwIfAborted(signal);
      const page = await drafts.draftChanges(after, signal);
      let last = BigInt(after);
      for (const change of page.changes) {
        const seq = stringField(change, "seq");
        const current = draftSequence(seq);
        if (current <= last) throw new TransportError("invalid");
        last = current;
        const draftId = draftUuid(change.draft_id);
        const kind = stringField(change, "kind");
        if (kind !== "head" && kind !== "branch_closed" && kind !== "terminal") throw new TransportError("invalid");
        const branchId = kind === "terminal" ? undefined : draftUuid(change.branch_id);
        validateReviewChange(change, kind);
        const batch = batches.get(draftId);
        if (!batch) continue;
        if (kind === "head" && terminated.has(draftId)) throw new TransportError("invalid");
        if (kind === "terminal") terminated.add(draftId);
        if (batch.overflow) continue;
        if (kind === "terminal") {
          batch.heads.clear();
          batch.bytes = utf8ByteLength(JSON.stringify({ command: "_worker_draft_finish_review_scan", args: { candidates: [batch.candidate], heads: [] } }));
        } else if (kind === "branch_closed") {
          const prior = batch.heads.get(branchId!);
          if (prior) {
            batch.bytes -= prior.bytes + (batch.heads.size > 1 ? 1 : 0);
            batch.heads.delete(branchId!);
          }
        } else {
          const prior = batch.heads.get(branchId!);
          const bytes = utf8ByteLength(JSON.stringify(change));
          const nextBytes = batch.bytes - (prior?.bytes ?? 0) + bytes + (!prior && batch.heads.size > 0 ? 1 : 0);
          if (nextBytes > PAGE_BYTES) {
            batch.overflow = true;
            batch.heads.clear();
          } else {
            batch.bytes = nextBytes;
            batch.heads.set(branchId!, { change, bytes });
          }
        }
      }
      if (draftSequence(page.next_after) !== last || (page.more && last === BigInt(after))) throw new TransportError("invalid");
      after = page.next_after;
      if (!page.more) break;
    }
    throwIfAborted(signal);
    let rejected = false;
    for (const batch of batches.values()) {
      throwIfAborted(signal);
      if (batch.overflow) continue;
      try {
        await this.session.mutate("_worker_draft_finish_review_scan", { candidates: [batch.candidate], heads: [...batch.heads.values()].map(head => head.change) });
      } catch (error) {
        throwIfAborted(signal);
        if (!(error instanceof CoreRejectedError)) throw error;
        this.draftSyncFailed = true;
        rejected = true;
      }
    }
    return rejected;
  }

  private async setDraftSyncSupport(supported: boolean): Promise<void> {
    if (this.draftSyncEnabled === supported) return;
    await this.session.mutate("_worker_draft_sync_supported", { supported });
    this.draftSyncEnabled = supported;
  }

  private async hasPendingProjectionWork(): Promise<boolean> {
    try {
      const work = object(await this.session.query("sync_work_status", {}));
      return work.pendingApply === true || await this.options.hasPendingProjectionWork?.() === true;
    } catch {
      return await this.options.hasPendingProjectionWork?.() === true;
    }
  }

  private async sendOutbox(signal: AbortSignal): Promise<void> {
    for (let batch = 0; batch < MAX_OUTBOX_BATCHES; batch += 1) {
      throwIfAborted(signal);
      const pending = array(object(await this.session.query("pending_outbox", { limit: OUTBOX_LIMIT })).envelopes);
      if (pending.length === 0) return;
      for (const envelope of pending) {
        throwIfAborted(signal);
        try {
          const record = object(envelope);
          const path = eventPath(requiredString(record.purpose));
          await this.transport.json(path, { method: "POST", body: record, signal });
          throwIfAborted(signal);
          await this.session.mutate("ack_outbox", { envelopeId: requiredString(record.envelope_id) });
        } catch (error) {
          throwIfFatalTransferError(error, signal);
          if (isCodedServerRefusal(error)) this.outboxRejected = true;
          return;
        }
      }
    }
  }

  private async replay(signal: AbortSignal): Promise<ReplayOutcome> {
    const replayStartCursor = requiredString(object(await this.session.query("receive_cursor", {})).cursor);
    let finalPageWasFull = false;
    for (let pageNumber = 0; pageNumber < MAX_REPLAY_PAGES; pageNumber += 1) {
      throwIfAborted(signal);
      const cursor = requiredString(object(await this.session.query("receive_cursor", {})).cursor);
      const attempts = [...this.historyAttempts];
      const context = attempts.length > 0
        ? await this.session.query("_worker_history_search_sync_context", {})
        : undefined;
      let page: Record<string, unknown>;
      try {
        page = object(await this.transport.json(`/v1/events?after=${encodeURIComponent(cursor)}&limit=${PAGE_LIMIT}`, { method: "GET", signal, limit: PAGE_BYTES }));
      } catch (error) {
        if (isResync(error)) {
          // Throws while the window is open: a refused import is never "caught up".
          await this.snapshot(signal);
          finalPageWasFull = false;
          continue;
        }
        throw error;
      }
      const events = array(page.events);
      const highWater = optionalDecimal(page.high_water_cursor);
      this.targetHighWater = highWater;
      if (events.length === 0) {
        if (highWater !== undefined && highWater !== this.lastObservedReplayHead) {
          await this.session.mutate("_worker_observe_replay_head", { highWaterCursor: highWater });
          if (!signal.aborted) this.lastObservedReplayHead = highWater;
        }
        await this.publishProgress("applying");
        await this.observeHistorySearch(attempts, context, page);
        return "caughtUp";
      }
      for (const batch of replayBatches(events)) {
        throwIfAborted(signal);
        await this.session.mutate("ingest_batch", { events: batch });
        await this.publishProgress("receiving");
      }
      if (highWater !== undefined) {
        await this.session.mutate("_worker_observe_replay_head", { highWaterCursor: highWater });
        if (!signal.aborted) this.lastObservedReplayHead = highWater;
      }
      await this.apply(signal);
      // Duplicate or quarantine-only pages may apply nothing; settle the page's final phase from durable frontiers.
      await this.publishProgress("applying");
      await this.observeHistorySearch(attempts, context, page);
      finalPageWasFull = events.length === PAGE_LIMIT && page.next_after !== null;
      if (!finalPageWasFull) return "caughtUp";
    }
    const replayEndCursor = requiredString(object(await this.session.query("receive_cursor", {})).cursor);
    return finalPageWasFull && decimal(replayEndCursor) > decimal(replayStartCursor) ? "morePages" : "caughtUp";
  }

  private async observeHistorySearch(attempts: readonly string[], context: unknown, page: Record<string, unknown>): Promise<void> {
    const nextAfterPresent = Object.prototype.hasOwnProperty.call(page, "next_after");
    const terminalNextAfter = nextAfterPresent && page.next_after === null;
    const highWaterCursor = page.high_water_cursor;
    for (const attemptId of attempts) {
      if (!this.historyAttempts.has(attemptId)) continue;
      const proof = typeof highWaterCursor === "string"
        ? { context, highWaterCursor, nextAfterPresent, terminalNextAfter }
        : undefined;
      try {
        const status = await this.session.mutate("_worker_observe_history_search_sync", {
          attemptId,
          facts: proof ? { proof } : {},
        });
        if (isTerminalHistoryStatus(status)) this.untrackHistorySearch(attemptId);
      } catch (error) {
        this.handleHistoryRejection(attemptId, error);
      }
    }
  }

  private async driveHistorySearch(signal: AbortSignal): Promise<void> {
    for (const attemptId of [...this.historyAttempts]) {
      for (let step = 0; step < HISTORY_WORK_STEP_LIMIT; step += 1) {
        throwIfAborted(signal);
        let work: Record<string, unknown>;
        try {
          work = object(await this.session.mutate("_worker_history_search_work", { attemptId }));
        } catch (error) {
          this.handleHistoryRejection(attemptId, error);
          break;
        }
        if (work.kind === "advanceIndex") {
          await this.session.mutate("advance_search_index", { budgetRows: typeof work.limit === "number" ? work.limit : 100 });
          continue;
        }
        if (work.kind === "requestPhone") {
          await this.sendOutbox(signal);
          continue;
        }
        if (work.kind === "wakeSync") break;
        if (work.kind === "wait") break;
        throw new TransportError("invalid");
      }
    }
  }

  private handleHistoryRejection(attemptId: string, error: unknown): void {
    if (!(error instanceof CoreRejectedError)) throw error;
    if (error.code === "not-found") this.untrackHistorySearch(attemptId);
  }

  private async snapshot(signal: AbortSignal): Promise<void> {
    if (this.snapshotRetryBlocked()) throw new CoreRejectedError("snapshot-too-large");
    this.lastObservedReplayHead = undefined;
    let attempt = 0;
    let fresh = false;
    let manifestAllowed = true;
    for (;;) {
      try {
        const progress = await this.startOrResumeSnapshot(signal, fresh, manifestAllowed);
        this.snapshotTooLargeAt = undefined;
        await this.importSnapshotCut(progress, signal);
        await this.apply(signal);
        return;
      } catch (error) {
        if (error instanceof SnapshotManifestUnsupported) {
          // Not a resync attempt: the manifest is off for the rest of this call, and the marker never leaves it.
          if (!manifestAllowed) throw new TransportError("invalid");
          manifestAllowed = false;
          fresh = true;
          continue;
        }
        if (isSnapshotTooLarge(error)) {
          // Stamp every refusal, so each later window starts from the newest rejection.
          this.snapshotTooLargeAt = Date.now();
          void this.refreshSnapshotTooLargeContext(signal);
          throw error;
        }
        attempt += 1;
        if (!isResync(error) || attempt === MAX_SNAPSHOT_ATTEMPTS) throw error;
        fresh = true;
      }
    }
  }

  private async startOrResumeSnapshot(signal: AbortSignal, fresh: boolean, manifestAllowed: boolean): Promise<Record<string, unknown>> {
    if (!fresh) {
      const existing = object(await this.session.query("snapshot_progress", {})).progress;
      if (existing !== null && existing !== undefined) {
        const progress = object(existing);
        if (decimal(progress.receivedRecords) < decimal(progress.expectedRecords)) return progress;
      }
    }
    const start = object(await this.transport.json("/v1/snapshot", { method: "GET", signal }));
    const manifest = manifestAllowed && start.manifest_supported === true;
    const begin = {
      highWater: requiredString(start.high_water_cursor),
      recordCount: requiredString(start.record_count),
      serverCompactionGeneration: start.compaction_supported === true ? requiredString(start.compaction_generation) : undefined,
    };
    const progress = object(manifest
      ? await this.session.mutate("begin_snapshot_manifest", begin)
      : await this.session.mutate("begin_snapshot", { ...begin, purpose: "bootstrap" }));
    await this.publishSnapshotProgress("receiving", progress);
    return progress;
  }

  private async importSnapshotCut(progress: Record<string, unknown>, signal: AbortSignal): Promise<void> {
    let current = progress;
    while (decimal(current.receivedRecords) < decimal(current.expectedRecords)) {
      throwIfAborted(signal);
      current = current.manifest === true
        ? await this.importManifestPage(current, signal)
        : await this.importRecordPage(current, PAGE_LIMIT, signal);
    }
    await this.session.mutate("finish_snapshot", { generation: requiredString(current.generation) });
    await this.publishSnapshotProgress("applying", current);
  }

  /** Verifies one manifest page against the journal, then downloads only the records the core reports missing. */
  private async importManifestPage(current: Record<string, unknown>, signal: AbortSignal): Promise<Record<string, unknown>> {
    const query = snapshotCutQuery(current, MAX_MANIFEST_PAGE);
    let page: Record<string, unknown>;
    try {
      // Only the manifest GET maps 404/405 to the fallback; the core and records requests keep their own errors.
      page = object(await this.transport.json(`/v1/snapshot/manifest?${query}`, { method: "GET", signal, limit: PAGE_BYTES }));
    } catch (error) {
      if (error instanceof TransportError && error.kind === "status" && (error.status === 404 || error.status === 405)) throw new SnapshotManifestUnsupported();
      throw error;
    }
    const entries = array(page.entries);
    if (entries.length === 0) throw new TransportError("status", 409, "resync_required");
    const verified = object(await this.session.mutate("append_snapshot_manifest", { generation: requiredString(current.generation), entries }));
    let progress = object(verified.progress);
    await this.publishSnapshotProgress("receiving", progress);
    // Each records page stages at least one record or fails the attempt, so the loop ends; extra records from a server that ignores `limit` are kept.
    const target = decimal(progress.receivedRecords) + BigInt(nonNegativeCount(verified.missing));
    while (decimal(progress.receivedRecords) < target) {
      throwIfAborted(signal);
      const remaining = Number(target - decimal(progress.receivedRecords));
      progress = await this.importRecordPage(progress, Math.min(remaining, PAGE_LIMIT), signal);
    }
    return progress;
  }

  private async importRecordPage(current: Record<string, unknown>, limit: number, signal: AbortSignal): Promise<Record<string, unknown>> {
    const page = object(await this.transport.json(`/v1/snapshot/records?${snapshotCutQuery(current, limit)}`, { method: "GET", signal, limit: PAGE_BYTES }));
    const records = array(page.records);
    if (records.length === 0) throw new TransportError("status", 409, "resync_required");
    const progress = object(await this.session.mutate("append_snapshot_page", { generation: requiredString(current.generation), records }));
    await this.publishSnapshotProgress("receiving", progress);
    return progress;
  }

  private async apply(signal: AbortSignal): Promise<void> {
    for (let step = 0; step < APPLY_LIMIT; step += 1) {
      throwIfAborted(signal);
      const report = object(await this.session.mutate("apply_pending", { limit: 1000 }));
      if (nonNegative(report.applied) + nonNegative(report.quarantined) + nonNegative(report.drained) + nonNegative(report.superseded) === 0) return;
      await this.publishProgress("applying");
    }
  }

  /** Publishes the phase implied by durable frontiers, pending apply work, and waiting keys; never a stale or unsettled "current". */
  private async publishProgress(requested: "receiving" | "applying", snapshot?: SnapshotCounts): Promise<void> {
    if (!this.options.onProgress) return;
    const progress = object(await this.session.query("sync_progress", {}));
    const phase = progressPhase(requested, progress, this.targetHighWater, await this.hasPendingProjectionWork(), snapshot !== undefined && snapshot.snapshotRemaining !== "0");
    this.publish({
      phase,
      receivedThrough: decimalString(progress.receivedThrough),
      processedThrough: decimalString(progress.processedThrough),
      ...(this.targetHighWater ? { targetHighWater: this.targetHighWater } : {}),
      ...snapshot,
    });
  }

  private async publishSnapshotProgress(phase: "receiving" | "applying", snapshot: Record<string, unknown>): Promise<void> {
    if (!this.options.onProgress) return;
    this.targetHighWater = decimalString(snapshot.highWater);
    const snapshotReceived = decimalString(snapshot.receivedRecords);
    const snapshotExpected = decimalString(snapshot.expectedRecords);
    const snapshotRemaining = BigInt(snapshotExpected) - BigInt(snapshotReceived);
    if (snapshotRemaining < 0n) throw new TransportError("invalid");
    await this.publishProgress(phase, { snapshotReceived, snapshotExpected, snapshotRemaining: snapshotRemaining.toString() });
  }

  private publish(progress: SchedulerSyncProgress): void {
    const key = JSON.stringify(progress);
    if (key === this.lastPublishedProgress) return;
    this.lastPublishedProgress = key;
    try {
      this.options.onProgress?.(progress);
    } catch {
      // UI notification failures cannot make a committed replay checkpoint fail.
    }
  }

  private recordMediaTransfer(result: MediaTransferResult): void {
    for (const id of result.completedIds) this.deferredMediaIds.delete(id);
    for (const id of result.failedIds) this.deferredMediaIds.add(id);
  }

  private async refreshServerContext(signal: AbortSignal): Promise<void> {
    throwIfAborted(signal);
    const devices = await this.transport.json("/v1/devices", { method: "GET", signal });
    throwIfAborted(signal);
    const capabilities = await this.transport.json("/v1/capabilities", { method: "GET", signal });
    const connection = this.draftSyncFailed ? "error" : "connected";
    const contextArgs: Record<string, unknown> = {
      devices,
      capabilities,
      ownerPromotionSupported: this.protocol?.ownerPromotionSupported ?? false,
      connection,
      outboxRejected: this.outboxRejected,
      syncCurrent: connection === "connected" && await this.serverHeadApplied(),
      ...(this.snapshotTooLargeAt !== undefined ? { snapshotTooLarge: true } : {}),
    };
    const applied = await this.session.query("_worker_apply_server_context", contextArgs);
    this.recordAppliedContext(contextArgs, applied);
  }

  /**
   * Same meaning as the desktop's sync currency: the last pull reached the server head and every row through it is
   * applied, with no key wait or apply backlog. Any read failure is not current (fail closed).
   */
  private async serverHeadApplied(): Promise<boolean> {
    if (!this.pullCaughtUp) return false;
    try {
      const progress = object(await this.session.query("sync_progress", {}));
      const pendingWork = await this.hasPendingProjectionWork();
      return progressPhase("applying", progress, this.targetHighWater, pendingWork, false) === "current";
    } catch {
      return false;
    }
  }

  private async refreshSnapshotTooLargeContext(signal: AbortSignal | undefined): Promise<void> {
    if (!signal || signal.aborted) return;
    try {
      const [devices, capabilities] = await Promise.all([
        this.transport.json("/v1/devices", { method: "GET", signal }),
        this.transport.json("/v1/capabilities", { method: "GET", signal }),
      ]);
      const contextArgs: Record<string, unknown> = {
        devices,
        capabilities,
        ownerPromotionSupported: this.protocol?.ownerPromotionSupported ?? false,
        connection: "connected",
        snapshotTooLarge: true,
      };
      const applied = await this.session.query("_worker_apply_server_context", contextArgs);
      this.recordAppliedContext(contextArgs, applied);
    } catch {
      // The handled core rejection remains the visible state; polling will retry context refresh.
    }
  }

  private snapshotRetryBlocked(): boolean {
    return this.snapshotTooLargeAt !== undefined
      && Date.now() - this.snapshotTooLargeAt < SNAPSHOT_TOO_LARGE_RETRY_MS;
  }

  private async refreshOfflineContext(connection: SchedulerConnection, signal: AbortSignal): Promise<void> {
    if (signal.aborted) return;
    try {
      // Every context write carries the refusal, or the host would clear a window that is still open.
      const contextArgs: Record<string, unknown> = {
        devices: null,
        capabilities: null,
        connection,
        ...(this.snapshotTooLargeAt !== undefined ? { snapshotTooLarge: true } : {}),
      };
      const applied = await this.session.query("_worker_apply_server_context", contextArgs);
      this.recordAppliedContext(contextArgs, applied);
    } catch {
      // Context is advisory; retain the original sync error and prior Rust-validated gateways.
    }
  }

  private recordAppliedContext(contextArgs: Record<string, unknown>, result: unknown): void {
    this.appliedContextFingerprint = JSON.stringify({
      connection: contextArgs.connection,
      outboxRejected: contextArgs.outboxRejected === true,
      syncCurrent: contextArgs.syncCurrent === true,
      snapshotTooLarge: contextArgs.snapshotTooLarge === true,
      ownerPromotionSupported: contextArgs.ownerPromotionSupported === true,
      hasRoster: contextArgs.devices !== null && contextArgs.devices !== undefined,
      roster: bucketPresenceAges(contextArgs.devices ?? null),
      context: bucketPresenceAges(result),
    });
  }

  private setStatus(connection: SchedulerConnection): SchedulerStatus {
    this.statusValue = { connection };
    return this.statusValue;
  }
}

function eventPath(purpose: string): "/v1/commands" | "/v1/events" {
  if (purpose === "Command" || purpose === "command") return "/v1/commands";
  if (purpose === "Event" || purpose === "event") return "/v1/events";
  throw new TransportError("invalid");
}

function statusFor(error: unknown): SchedulerConnection {
  if (error instanceof TransportError) {
    if (error.kind === "revoked") return "revoked";
    if (error.kind === "offline" || isUnavailableStatus(error.status)) return "offline";
    return "error";
  }
  return typeof error === "object" && error !== null && "code" in error && (error as { code?: unknown }).code === "key-mismatch" ? "key-mismatch" : "error";
}

function isCancelled(error: unknown): boolean {
  return error instanceof TransportError && error.kind === "cancelled";
}

function throwIfFatalDraftError(error: unknown, signal: AbortSignal): void {
  if (signal.aborted || isCancelled(error) || !isPerItemFailure(error)
    || error instanceof TransportError && (error.kind === "revoked" || (error.kind === "status" && error.status === 401))) throw error;
}

function isActionableDraftError(error: unknown): boolean {
  return error instanceof CoreRejectedError
    || error instanceof TransportError && error.kind === "status" && error.status !== undefined && error.status >= 400 && error.status < 500 && error.code !== undefined;
}

function isUnavailableStatus(status: number | undefined): boolean {
  return status === 502 || status === 503 || status === 504;
}

/** A 4xx response carrying a server code refuses the envelope itself; code-less proxy failures do not. */
function isCodedServerRefusal(error: unknown): boolean {
  return error instanceof TransportError && error.kind === "status" && error.status !== undefined && error.status >= 400 && error.status < 500 && typeof error.code === "string";
}

/** The server lacks the manifest route; the import restarts as a full record download. */
class SnapshotManifestUnsupported extends Error {}

function snapshotCutQuery(progress: Record<string, unknown>, limit: number): URLSearchParams {
  const query = new URLSearchParams({ high_water: requiredString(progress.highWater), after: requiredString(progress.lastCursor), limit: String(limit) });
  const fence = optionalString(progress.serverCompactionGeneration);
  if (fence) query.set("compaction_generation", fence);
  return query;
}

function isResync(error: unknown): boolean {
  return error instanceof TransportError && error.kind === "status" && (error.status === 409 || error.status === 400) && error.code === "resync_required";
}

function object(value: unknown): Record<string, unknown> {
  if (!isRecord(value)) throw new TransportError("invalid");
  return value as Record<string, unknown>;
}
function stringField(value: unknown, key: string): string { return requiredString(object(value)[key]); }
function collectDraftIds(response: DraftChangesResponse, seen: Set<string>): void {
  for (const change of response.changes) seen.add(stringField(change, "draft_id"));
}
function draftUuid(value: unknown): string {
  if (typeof value !== "string" || !/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(value)) throw new TransportError("invalid");
  return value;
}
/** Core's per-candidate evidence fingerprint: exactly 64 lowercase hex characters, forwarded unchanged. */
function draftScanFence(value: unknown): string {
  if (typeof value !== "string" || !/^[0-9a-f]{64}$/.test(value)) throw new TransportError("invalid");
  return value;
}
function draftSequence(value: unknown): bigint {
  if (typeof value !== "string" || !/^(0|[1-9][0-9]*)$/.test(value) || value.length > 19) throw new TransportError("invalid");
  const sequence = BigInt(value);
  if (sequence > MAX_DRAFT_SEQUENCE) throw new TransportError("invalid");
  return sequence;
}
function canonicalBase64Url(value: unknown): boolean {
  if (typeof value !== "string" || !/^[A-Za-z0-9_-]*$/.test(value) || value.length % 4 === 1) return false;
  const tail = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_".indexOf(value.slice(-1));
  return value.length % 4 === 0 || (value.length % 4 === 2 ? (tail & 15) === 0 : (tail & 3) === 0);
}
function validDraftTimestamp(value: unknown): boolean {
  if (typeof value !== "string") return false;
  const match = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?Z$/.exec(value);
  if (!match) return false;
  const [, yearText, monthText, dayText, hourText, minuteText, secondText] = match;
  const year = Number(yearText), month = Number(monthText), day = Number(dayText);
  const leap = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  return month >= 1 && month <= 12 && day >= 1 && day <= days[month - 1]!
    && Number(hourText) <= 23 && Number(minuteText) <= 59 && Number(secondText) <= 59;
}
function validateReviewChange(change: Record<string, unknown>, kind: string): void {
  if (kind === "head") {
    draftUuid(change.revision_id);
    if (change.parent_revision_id !== null) draftUuid(change.parent_revision_id);
    draftUuid(change.producer_device_id);
    if (!canonicalBase64Url(change.sealed_record)
      || !Array.isArray(change.attachment_ids)) throw new TransportError("invalid");
    change.attachment_ids.forEach(draftUuid);
    for (const field of ["expires_at", "accepted_at"]) {
      if (!validDraftTimestamp(change[field])) throw new TransportError("invalid");
    }
  } else if (kind === "branch_closed") {
    if (!["superseded", "resolved", "expired"].includes(change.reason as string)) throw new TransportError("invalid");
  } else {
    if (!["sent", "discarded", "expired"].includes(change.reason as string)) throw new TransportError("invalid");
    if (change.command_id !== null) draftUuid(change.command_id);
    if (!validDraftTimestamp(change.terminated_at)) throw new TransportError("invalid");
  }
}
function draftPush(value: unknown): DraftPushWire {
  const push = object(value);
  return {
    draftId: requiredString(push.draftId),
    revisionId: requiredString(push.revisionId),
    request: object(push.request),
  };
}
async function isUnsupportedDraftRoute(error: unknown, drafts: DraftTransport, signal: AbortSignal): Promise<boolean> {
  if (!(error instanceof TransportError) || error.kind !== "status") return false;
  if ((error.status === 404 || error.status === 405) && typeof error.code === "string") return true;
  return error.status === 404
    && error.statusBody === "empty"
    && await drafts.probeAuthenticatedRoute(signal);
}
function replayBatches(events: readonly unknown[]): ReplayEvent[][] {
  const batches: ReplayEvent[][] = [];
  let batch: ReplayEvent[] = [];
  let batchBytes = EMPTY_INGEST_DISPATCH_BYTES;
  for (const event of events) {
    const record = object(event);
    const replayEvent = { cursor: requiredString(record.cursor), envelope: record.envelope };
    const eventBytes = utf8ByteLength(JSON.stringify(replayEvent));
    if (EMPTY_INGEST_DISPATCH_BYTES + eventBytes > REPLAY_DISPATCH_BYTES) throw new TransportError("invalid");
    const separatorBytes = batch.length === 0 ? 0 : 1;
    if (batch.length === PAGE_LIMIT || batchBytes + separatorBytes + eventBytes > REPLAY_DISPATCH_BYTES) {
      batches.push(batch);
      batch = [];
      batchBytes = EMPTY_INGEST_DISPATCH_BYTES;
    }
    batchBytes += (batch.length === 0 ? 0 : 1) + eventBytes;
    batch.push(replayEvent);
  }
  if (batch.length > 0) batches.push(batch);
  return batches;
}
function array(value: unknown): unknown[] { if (!Array.isArray(value)) throw new TransportError("invalid"); return value; }
function requiredString(value: unknown): string { if (typeof value !== "string" || value.length === 0) throw new TransportError("invalid"); return value; }
function optionalString(value: unknown): string | undefined { return typeof value === "string" && value.length > 0 ? value : undefined; }
function optionalDecimal(value: unknown): string | undefined { return typeof value === "string" && /^(?:0|[1-9][0-9]*)$/.test(value) ? value : undefined; }
function decimalString(value: unknown): string {
  const result = optionalDecimal(value);
  if (result === undefined) throw new TransportError("invalid");
  return result;
}
/**
 * Waiting keys win; "current" needs received and processed frontiers at the authenticated target, no pending apply, and
 * no open snapshot. A processed gap is still current when the host reports it as withheld history: rows that a snapshot
 * isolated on purpose, with nothing else runnable. Desktop maps the same state to Current. Repairing and failed history
 * stay applying.
 */
function progressPhase(
  requested: "receiving" | "applying",
  progress: Record<string, unknown>,
  targetHighWater: string | undefined,
  pendingWork: boolean,
  snapshotOpen: boolean,
): SchedulerSyncProgress["phase"] {
  if (decimalString(progress.waitingForKeys) !== "0") return "waitingForKeys";
  if (requested === "receiving" || snapshotOpen || targetHighWater === undefined) return "receiving";
  const target = BigInt(targetHighWater);
  if (BigInt(decimalString(progress.receivedThrough)) < target) return "receiving";
  if (pendingWork) return "applying";
  if (BigInt(decimalString(progress.processedThrough)) < target && progress.historyBlock !== "withheld") return "applying";
  return "current";
}
function nonNegative(value: unknown): number { return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : 0; }
function nonNegativeCount(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) throw new TransportError("invalid");
  return value;
}
function isTerminalHistoryStatus(value: unknown): boolean {
  if (!isRecord(value)) return false;
  return ["partial", "completed", "blocked", "failed", "cancelled"].includes((value as Record<string, unknown>).state as string);
}
function decimal(value: unknown): bigint { const text = requiredString(value); if (!/^(?:0|[1-9][0-9]*)$/.test(text)) throw new TransportError("invalid"); return BigInt(text); }
function throwIfAborted(signal: AbortSignal): void { if (signal.aborted) throw new TransportError("cancelled"); }
function bucketPresenceAges(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(bucketPresenceAges);
  if (typeof value !== "object" || value === null) return value;
  const cleaned: Record<string, unknown> = {};
  for (const [key, entry] of Object.entries(value)) {
    if ((key === "lastSeenAgeSeconds" || key === "last_seen_age_seconds") && typeof entry === "number") {
      cleaned[key] = entry < 60 ? "under-minute" : entry < 3_600 ? `${Math.floor(entry / 60)}m` : `${Math.floor(entry / 3_600)}h`;
    } else {
      cleaned[key] = bucketPresenceAges(entry);
    }
  }
  return cleaned;
}
