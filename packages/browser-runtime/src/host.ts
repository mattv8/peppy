import { BrowserCoreError, CoreRejectedError, type CoreResult } from "./core.js";
import { CheckpointError } from "./checkpoint.js";
import { BrowserDiagnosticsController, WEB_DIAGNOSTIC_EVENTS, WEB_DIAGNOSTIC_FIELDS, type DiagnosticCategory } from "./diagnostics.js";
import { acquireWorkerOwner, type WorkerOwner } from "./owner.js";
import { type SchedulerSyncProgress } from "./scheduler.js";
import { TransportError } from "./transport.js";
import { BannerPresenter, BrowserNotificationAdapter, type BannerContext } from "./presentation.js";
import { type BrowserHostDependencies, OWNER_NAME } from "./host-dependencies.js";
import { type BrowserPort, DRAFT_SAVE_COMMANDS, ENROLLMENT_ACTIVATIONS, ENROLLMENT_MUTATIONS, HISTORY_COMMANDS, type HostSession, INVOCATIONS, type MediaLeases, MigratingCoreNotificationSettings, RECOVERY_CLEAR_ERROR, type RpcRequest, type RpcResponse, canonicalUuid, deviceManagementError, deviceRoster, dispatchValidatedBrowserRpc, errorFor, exactKeys, familyEnrollmentErrorFor, fatalDiagnostic, historyAttemptId, isActivationView, isFamilyEnrollmentCommand, mcpErrorFor, mediaSyncRequestAccepted, notificationContext, object, producerCommand, rememberOutcome, requestId, requiredDeviceId, requiredId, requiredMcpAuthorizationId, requiredMcpScopes, requiredString, secretString, shouldForgetRememberedUnlock, validDisplayIds, validRequest, webhookInput } from "./rpc-allowlist.js";
import { isIndexing, SearchIndexController } from "./search-index.js";
export type { RpcError, RpcResponse, RpcRequest, BrowserDispatchContext, WorkerMessage, BrowserPort, HostSession } from "./rpc-allowlist.js";
export { BROWSER_ERROR_CODES, INVOCATIONS, dispatchBrowserRpc, sendBrowserDraft } from "./rpc-allowlist.js";
export type { BrowserNetwork, BrowserHostDependencies } from "./host-dependencies.js";
export { DraftSyncPrompt, loadBrowserCore, browserOrigins, browserRememberedUnlock, browserHostDependencies } from "./host-dependencies.js";

function decimalCursor(value: string): bigint | undefined {
  try { return BigInt(value); } catch { return undefined; }
}

const DATABASE_FAULT_OTHER = 4;
const DIAGNOSTICS_COMMANDS = new Set(["get_diagnostics_state", "clear_diagnostics_log", "export_diagnostics_log", "send_diagnostics_report", "set_diagnostics_auto_share"]);
const DIAGNOSTIC_CATEGORIES = new Set(["sending", "receiving", "rcs_link", "typing", "contacts", "notifications", "sync_performance", "other"]);
function isPossibleCommittedRevokeError(error: unknown): boolean {
  return typeof error === "object" && error !== null && "code" in error && error.code === "revoke-refresh-failed";
}

function catchingUp(progress: SchedulerSyncProgress | undefined, replayPageInFlight = false): boolean {
  if (replayPageInFlight) return true;
  if (progress?.targetHighWater === undefined) return false;
  const receivedThrough = decimalCursor(progress.receivedThrough);
  const targetHighWater = decimalCursor(progress.targetHighWater);
  return receivedThrough !== undefined && targetHighWater !== undefined && receivedThrough < targetHighWater;
}

type PresentationContext = { context: BannerContext; sequence: number };

/** SharedWorker coordinator: all renderer ports share the same session and serialized checkpoint owner. */
export class BrowserWorkerHost {
  private readonly ports = new Set<BrowserPort>();
  private owner?: WorkerOwner<HostSession>;
  private starting?: Promise<void>;
  private stopping = false;
  private unsubscribeNetwork?: () => void;
  private unsubscribePollSettled?: () => void;
  private contactExpiryTimer?: ReturnType<typeof setTimeout>;
  private contactExpiryDeadline?: number;
  private unsubscribeTyping?: () => void;
  private presenter?: BannerPresenter;
  private readonly presentationContexts = new Map<BrowserPort, PresentationContext>();
  private readonly presentationRecipients = new Map<string, BrowserPort>();
  private presentationSequence = 0;
  private readonly mediaLeases = new Map<BrowserPort, Map<string, number>>();
  /** View-local interest only; core retains admitted work after a port detaches. */
  private readonly historyAttempts = new Map<BrowserPort, string>();
  private readonly searchIndex = new SearchIndexController({ session: () => this.owner?.owner, stopping: () => this.stopping, dispatchesInFlight: () => this.dispatchesInFlight, changed: () => this.changed() });
  /** Dispatched RPCs in flight; maintenance waits for zero so its generation delta is exact. */
  private dispatchesInFlight = 0;
  private deviceSessionScope?: { binding: string; id: string };
  private producerAdmissionReady = false;
  private networkStarted = false;
  private networkStarting?: Promise<void>;
  // Created only when no real controller is supplied, so an unused host holds no diagnostics state or timers.
  private memoryDiagnostics?: BrowserDiagnosticsController;

  public constructor(private readonly dependencies: BrowserHostDependencies) {}

  private diagnostics(): BrowserDiagnosticsController {
    const source = this.dependencies.diagnostics;
    const supplied = typeof source === "function" ? source() : source;
    if (supplied) return supplied;
    this.memoryDiagnostics ??= new BrowserDiagnosticsController();
    return this.memoryDiagnostics;
  }

  public async attach(port: BrowserPort): Promise<void> {
    if (this.stopping) {
      port.postMessage({ event: "stopped", reason: "closed" });
      port.close();
      return;
    }
    try {
      await this.start();
      if (this.stopping) {
        port.postMessage({ event: "stopped", reason: "closed" });
        port.close();
        return;
      }
      this.ports.add(port);
      this.mediaLeases.set(port, new Map());
      port.onmessage = event => { void this.handle(port, event.data); };
      port.start?.();
      port.postMessage({ event: "ready", version: 1 });
    } catch (error: unknown) {
      this.recordDatabaseFault(error);
      port.postMessage({ id: -1, ok: false, error: errorFor(error) });
      port.postMessage({ event: "stopped", reason: "unavailable" });
      port.close();
    }
  }

  public async stop(reason = "closed", acknowledge?: () => void): Promise<void> {
    if (!this.beginStop()) return;
    try {
      if (reason === "revoked") {
        try { await this.owner?.owner.clearRememberedUnlock?.(); } catch {}
      }
      await this.finishStop(reason, async () => {
        if (reason === "revoked") await this.diagnostics().wipeOnDeviceRemoval().catch(() => undefined);
        acknowledge?.();
      });
    } catch {
      await this.finishStop(reason, acknowledge);
    }
  }

  private beginStop(): boolean {
    if (this.stopping) return false;
    this.stopping = true;
    clearTimeout(this.contactExpiryTimer);
    this.contactExpiryTimer = undefined;
    this.contactExpiryDeadline = undefined;
    void this.dependencies.network?.stopTyping?.().catch(() => {});
    this.presenter?.clear();
    this.presentationContexts.clear();
    this.presentationRecipients.clear();
    return true;
  }

  private async finishStop(reason: string, acknowledge?: () => void | Promise<void>): Promise<void> {
    try {
      try { await this.dependencies.network?.stop(); } catch {}
      this.unsubscribeNetwork?.();
      this.unsubscribePollSettled?.();
      this.unsubscribeTyping?.();
      this.searchIndex.cancel();
      this.diagnostics().stopTimer();
      // Shutdown is the last point where unsaved recorded lines can be written before the worker is terminated.
      await this.diagnostics().flushPersistence().catch(() => undefined);
      try { await this.owner?.owner.shutdown(); } catch {}
      try { await this.owner?.owner.drain?.(); } catch {}
      await acknowledge?.();
      for (const port of this.ports) { port.postMessage({ event: "stopped", reason }); port.close(); }
      this.ports.clear();
      this.mediaLeases.clear();
      this.historyAttempts.clear();
      this.deviceSessionScope = undefined;
      try { await this.owner?.release(); } catch {}
    } finally { this.dependencies.terminate?.(); }
  }

  private async start(): Promise<void> {
    if (this.owner) return;
    this.starting ??= this.acquire();
    try {
      await this.starting;
    } finally {
      if (!this.owner) this.starting = undefined;
    }
  }

  private async acquire(): Promise<void> {
    const owner = await acquireWorkerOwner({ locks: this.dependencies.locks, name: OWNER_NAME, start: signal => this.dependencies.boot(signal, error => { void this.fatal(error); }), stop: async session => { await session.shutdown(); await session.drain?.(); } });
    this.owner = owner;
    try {
      // Recording is always on: attaching starts it, and a locked session also ends any Auto-share it inherited.
      await this.diagnostics().hydrate().catch(() => undefined);
      if (owner.owner.phase !== "ready") await this.diagnostics().wipeOnLifecycleEnd().catch(() => undefined);
      this.presenter = new BannerPresenter(owner.owner, new MigratingCoreNotificationSettings(owner.owner, this.dependencies.legacySettings, () => { this.changed(); this.dependencies.network?.wake?.(); }), this.dependencies.notification ?? new BrowserNotificationAdapter(), () => {
        const recipient = this.selectedPresentationPort();
        return recipient ? candidate => {
          this.presentationRecipients.set(candidate.id, recipient);
          recipient.postMessage({ event: "banner", candidate });
        } : undefined;
      }, Date.now, ids => ids.forEach(id => this.presentationRecipients.delete(id)), () => catchingUp(
        this.dependencies.network?.syncProgress?.(),
        this.dependencies.network?.replayPageInFlight?.(),
      ));
      this.unsubscribeNetwork = this.dependencies.network?.subscribeChanges?.(() => this.changed());
      this.unsubscribePollSettled = this.dependencies.network?.subscribePollSettled?.(() => {
        if (this.presenter?.needsRetry) this.drainPresentation();
      });
      this.unsubscribeTyping = this.dependencies.network?.subscribeTyping?.(signal => {
        if (!this.stopping) for (const port of this.ports) port.postMessage({ event: "typing", signal });
      });
      if (owner.owner.phase === "ready") await this.startNetwork();
    } catch (error) {
      if (error instanceof TransportError && error.kind === "revoked") {
        await this.stop("revoked");
        throw error;
      }
      this.unsubscribeNetwork?.();
      this.unsubscribePollSettled?.();
      this.unsubscribeTyping?.();
      try { await this.dependencies.network?.stop(); } catch {}
      owner.owner.shutdown();
      try { await owner.owner.drain?.(); } catch {}
      try { await owner.release(); } catch {}
      if (this.owner === owner) this.owner = undefined;
      throw error;
    }
  }

  private async handle(port: BrowserPort, request: unknown): Promise<void> {
    if (!this.owner || this.stopping || !this.ports.has(port)) return;
    if (!validRequest(request)) {
      port.postMessage({ id: requestId(request), ok: false, error: { code: "invalid-request", message: "The request is invalid." } });
      return;
    }
    if (request.command === "lock_sync") {
      if (!this.beginStop()) return;
      let clearFailed = false;
      try { await this.owner.owner.clearRememberedUnlock?.(); } catch { clearFailed = true; }
      await this.finishStop(clearFailed ? "locked-recovery-clear-failed" : "locked", async () => {
        try {
          await this.diagnostics().wipeOnLifecycleEnd();
          port.postMessage(clearFailed ? { id: request.id, ok: false, error: RECOVERY_CLEAR_ERROR } : { id: request.id, ok: true, value: undefined });
        } catch (error) {
          port.postMessage({ id: request.id, ok: false, error: errorFor(error) });
        }
      });
      return;
    }
    if (request.command === "disconnect") {
      this.ports.delete(port);
      // Losing the last port is a lifecycle boundary: persist what was recorded while it was open.
      if (this.ports.size === 0) void this.diagnostics().flushPersistence().catch(() => undefined);
      try { await this.dependencies.network?.disconnectTyping?.(port); } catch {}
      try { await this.releasePortMedia(port); } catch {} finally {
        this.mediaLeases.delete(port);
        this.detachHistoryAttempt(port);
        this.removePresentationPort(port);
        port.postMessage({ event: "stopped", reason: "disconnected" });
        port.close();
      }
      return;
    }
    if (request.command === "send_typing" || request.command === "set_typing_sharing") {
      if (this.owner.owner.phase !== "ready") { port.postMessage({ id: request.id, ok: false, error: { code: "locked", message: "Browser session is not ready." } }); return; }
      try {
        if (request.command === "send_typing") {
          if (Object.keys(request.args).length !== 2 || (request.args.state !== "started" && request.args.state !== "stopped")) throw { code: "invalid-request" };
          const conversationId = requiredId({ id: request.args.conversationId });
          if (!this.dependencies.network?.sendTyping) throw { code: "unavailable" };
          await this.dependencies.network.sendTyping(port, conversationId, request.args.state);
        } else {
          if (Object.keys(request.args).length !== 1 || typeof request.args.enabled !== "boolean") throw { code: "invalid-request" };
          if (!this.dependencies.network?.setTypingSharing) throw { code: "unavailable" };
          await this.dependencies.network.setTypingSharing(request.args.enabled);
        }
        if (this.ports.has(port)) port.postMessage({ id: request.id, ok: true, value: undefined });
      } catch (error) {
        if (this.ports.has(port)) port.postMessage({ id: request.id, ok: false, error: errorFor(error) });
      }
      return;
    }
    if (request.command === "set_notification_context") {
      const context = notificationContext(request.args);
      if (!context) { port.postMessage({ id: request.id, ok: false, error: { code: "invalid-request", message: "The request is invalid." } }); return; }
      this.presentationContexts.set(port, { context, sequence: ++this.presentationSequence });
      this.updatePresentationContext();
      port.postMessage({ id: request.id, ok: true, value: undefined });
      this.drainPresentation();
      return;
    }
    if (request.command === "flush_draft_sync") {
      if (Object.keys(request.args).length !== 0) { port.postMessage({ id: request.id, ok: false, error: { code: "invalid-request", message: "The request is invalid." } }); return; }
      this.dependencies.network?.flushDraftSync?.();
      port.postMessage({ id: request.id, ok: true, value: undefined });
      return;
    }
    if (request.command === "display_ack") {
      const ids = request.args.ids;
      if (!validDisplayIds(ids) || ids.some(id => this.presentationRecipients.get(id) !== port)) { port.postMessage({ id: request.id, ok: false, error: { code: "invalid-request", message: "The request is invalid." } }); return; }
      try { await this.presenter?.acknowledgeDisplayed(ids); ids.forEach(id => this.presentationRecipients.delete(id)); port.postMessage({ id: request.id, ok: true, value: undefined }); } catch (error) { port.postMessage({ id: request.id, ok: false, error: errorFor(error) }); }
      return;
    }
    if (request.command === "display_failed") {
      const ids = request.args.ids;
      if (!validDisplayIds(ids) || ids.some(id => this.presentationRecipients.get(id) !== port)) { port.postMessage({ id: request.id, ok: false, error: { code: "invalid-request", message: "The request is invalid." } }); return; }
      this.presenter?.releaseDisplayed(ids);
      ids.forEach(id => this.presentationRecipients.delete(id));
      port.postMessage({ id: request.id, ok: true, value: undefined });
      return;
    }
    if (DIAGNOSTICS_COMMANDS.has(request.command)) {
      port.postMessage(await this.diagnosticsRpc(request));
      return;
    }
    if (request.command === "attachment_retention_status") {
      if (this.owner.owner.phase !== "ready") { port.postMessage({ id: request.id, ok: false, error: { code: "locked", message: "Browser session is not ready." } }); return; }
      if (Object.keys(request.args).length !== 0) { port.postMessage({ id: request.id, ok: false, error: { code: "invalid-request", message: "The request is invalid." } }); return; }
      try {
        const value = await this.dependencies.network?.attachmentRetentionStatus?.();
        if (value === undefined) throw { code: "unsupported" };
        port.postMessage({ id: request.id, ok: true, value });
      } catch (error) { port.postMessage({ id: request.id, ok: false, error: errorFor(error) }); }
      return;
    }
    if (request.command === "account_access") {
      if (this.owner.owner.phase !== "ready") { port.postMessage({ id: request.id, ok: false, error: { code: "locked", message: "Browser session is not ready." } }); return; }
      if (Object.keys(request.args).length !== 0) { port.postMessage({ id: request.id, ok: false, error: { code: "invalid-request", message: "The request is invalid." } }); return; }
      try {
        const value = await this.dependencies.network?.accountAccess?.() ?? { kind: "unsupported" };
        port.postMessage({ id: request.id, ok: true, value });
      } catch (error) { port.postMessage({ id: request.id, ok: false, error: errorFor(error) }); }
      return;
    }
    if (request.command === "unlock" && this.owner.owner.phase === "ready") {
      const passphrase = secretString(request.args, "passphrase");
      if (!passphrase) { port.postMessage({ id: request.id, ok: false, error: { code: "invalid-request", message: "The request is invalid." } }); return; }
      if (!this.dependencies.network?.epochStatus?.() || !this.dependencies.network.unlockNewEpoch) {
        port.postMessage({ id: request.id, ok: true, value: { remember: "skipped" } });
        return;
      }
      try { await this.dependencies.network.unlockNewEpoch(passphrase); void this.searchIndex.startWhenReady(); port.postMessage({ id: request.id, ok: true, value: { remember: "skipped" } }); this.changed(); this.dependencies.network.wake?.(); } catch (error) { port.postMessage({ id: request.id, ok: false, error: errorFor(error) }); }
      return;
    }
    if (request.command.startsWith("enrollment_")) {
      const response = await this.enrollment(request);
      if (response.ok && ENROLLMENT_ACTIVATIONS.has(request.command) && this.owner.owner.phase === "ready" && isActivationView(request.command, response.value)) {
        try {
          await this.startNetwork();
        } catch (error) {
          port.postMessage({ id: request.id, ok: false, error: errorFor(error) });
          await this.stop(error instanceof TransportError && error.kind === "revoked" ? "revoked" : "unavailable");
          return;
        }
      }
      port.postMessage(response);
      if (response.ok && ENROLLMENT_MUTATIONS.has(request.command)) this.changed();
      if (this.owner.owner.phase === "closed") await this.stop("closed");
      return;
    }
    if (request.command === "list_devices" || request.command === "revoke_device" || request.command === "rename_device") {
      const response = await this.deviceManagement(request);
      port.postMessage(response);
      if (response.ok && request.command !== "list_devices") this.changed();
      return;
    }
    if (request.command.startsWith("mcp_") || request.command === "webhooks_list" || request.command.startsWith("webhook_")) {
      const response = await this.mcpManagement(request);
      port.postMessage(response);
      if (response.ok && !["mcp_status", "mcp_grants", "mcp_authorization", "webhooks_list", "webhook_reveal_secret", "webhook_test"].includes(request.command)) this.changed();
      return;
    }
    if (request.command === "advance_search_index") {
      const response = await this.searchIndex.explicitAdvance(request);
      if (this.ports.has(port)) port.postMessage(response);
      return;
    }
    if (HISTORY_COMMANDS.has(request.command)) {
      const response = await this.historySearch(port, request);
      if (this.ports.has(port)) port.postMessage(response);
      return;
    }
    if (request.command === "send_draft" && this.dependencies.network?.sendDraft) {
      if (producerCommand(request) && !(this.dependencies.network.producerReady?.() ?? this.producerAdmissionReady)) {
        port.postMessage({ id: request.id, ok: false, error: { code: "unavailable", message: "Browser session is not ready." } });
        return;
      }
      try {
        const value = await this.dependencies.network.sendDraft(request.args);
        port.postMessage({ id: request.id, ok: true, value });
        this.changed();
        this.dependencies.network.wake?.();
      } catch (error) {
        port.postMessage({ id: request.id, ok: false, error: errorFor(error) });
      }
      return;
    }
    const generation = this.visibleGeneration();
    const command = request.command;
    if (this.dependencies.network && producerCommand(request) && !(this.dependencies.network.producerReady?.() ?? this.producerAdmissionReady)) { port.postMessage({ id: request.id, ok: false, error: { code: "unavailable", message: "Browser session is not ready." } }); return; }
    let response: RpcResponse;
    this.dispatchesInFlight += 1;
    try {
      const sessionScopeId = command === "load_state" ? await this.currentSessionScopeId() : undefined;
      response = await dispatchValidatedBrowserRpc(this.owner.owner, request, this.dependencies.legacySettings, this.dependencies.publisher, this.portMediaLeases(port), this.dependencies.network?.syncProgress?.(), { sessionScopeId, onContactEditExpiry: expiry => this.scheduleContactEditExpiry(expiry), onFault: error => this.recordDatabaseFault(error) });
    } finally {
      this.dispatchesInFlight -= 1;
    }
    if (!response.ok && response.error.code === "device-revoked") {
      port.postMessage(response);
      await this.stop("revoked");
      return;
    }
    if (response.ok && command === "load_state" && this.dependencies.network?.epochStatus?.()) {
      const value = response.value;
      if (typeof value === "object" && value !== null && !Array.isArray(value)) {
        response = { ...response, value: { ...value as Record<string, unknown>, encryption: { ...(value as Record<string, unknown>).encryption as Record<string, unknown>, state: "mismatch" } } };
      }
    }
    if (response.ok && command === "unlock") {
      const outcome = rememberOutcome(this.owner.owner, request.args.remember === true);
      this.changed();
      // The remember deadline runs concurrently, but network startup must settle before any reply.
      try {
        await this.startNetwork();
      } catch (error) {
        response = { id: request.id, ok: false, error: errorFor(error) };
        if (this.ports.has(port)) port.postMessage(response);
        await this.stop(error instanceof TransportError && error.kind === "revoked" ? "revoked" : "unavailable");
        return;
      }
      response = { id: request.id, ok: true, value: await outcome };
    }
    if (!response.ok && command === "unlock" && response.error.code !== "busy") this.changed();
    if (!this.ports.has(port)) return;
    port.postMessage(response);
    if (this.owner.owner.phase === "closed") {
      await this.stop("closed");
      return;
    }
    const mediaSyncNoop = command === "media_sync_request" && response.ok && !mediaSyncRequestAccepted(response.value);
    const mutationChanged = command !== "advance_search_index" && command !== undefined && INVOCATIONS[command]?.mutation && !mediaSyncNoop && (response.ok || (!response.ok && response.error.code === "draft-moved"));
    const successfulSideEffect = response.ok && (command === "publish_attachment" || command === "retry_attachment" || command === "retry_snapshot_import");
    const generationChanged = generation !== this.visibleGeneration();
    if (mutationChanged || successfulSideEffect || generationChanged) {
      this.changed();
      if (response.ok && DRAFT_SAVE_COMMANDS.has(command)) this.dependencies.network?.draftSaved?.();
      if (command === "load_state" && generationChanged) this.dependencies.network?.wake?.();
      if (command === "retry_attachment") this.dependencies.network?.retryAttachment?.(requiredId(request.args));
      if (command === "retry_snapshot_import") this.dependencies.network?.retrySnapshotImport?.();
      if (command === "send_draft" || command === "send_again" || command === "retry_attachment" || command === "request_contact_sync" || command === "request_attachment_download" || command === "media_sync_request" || command === "load_media" || command === "save_attachment") this.dependencies.network?.wake?.();
    }
    if (response.ok && command === "search_local") {
      this.searchIndex.recordState(response.value);
      if (isIndexing(response.value)) this.searchIndex.schedule();
    }
  }

  private async diagnosticsRpc(request: RpcRequest): Promise<RpcResponse> {
    if (this.owner?.owner.phase !== "ready") return { id: request.id, ok: false, error: { code: "locked", message: "Browser session is not ready." } };
    const args = request.args;
    const argCount = Object.keys(args).length;
    const invalid: RpcResponse = { id: request.id, ok: false, error: { code: "invalid-request", message: "The request is invalid." } };
    try {
      switch (request.command) {
        case "get_diagnostics_state":
          if (argCount !== 0) return invalid;
          return { id: request.id, ok: true, value: await this.diagnostics().getState() };
        case "clear_diagnostics_log":
          if (argCount !== 0) return invalid;
          return { id: request.id, ok: true, value: await this.diagnostics().clear() };
        case "export_diagnostics_log":
          if (argCount !== 0) return invalid;
          return { id: request.id, ok: true, value: { content: await this.diagnostics().exportLog() } };
        case "send_diagnostics_report": {
          const category = args.category;
          if (argCount !== 1 || typeof category !== "string" || !DIAGNOSTIC_CATEGORIES.has(category)) return invalid;
          return { id: request.id, ok: true, value: await this.diagnostics().sendReport(category as DiagnosticCategory) };
        }
        case "set_diagnostics_auto_share":
          if (argCount !== 1 || typeof args.enabled !== "boolean") return invalid;
          return { id: request.id, ok: true, value: await this.diagnostics().setAutoShare(args.enabled) };
        default:
          return invalid;
      }
    } catch (error: unknown) {
      return { id: request.id, ok: false, error: errorFor(error) };
    }
  }

  private async startNetwork(): Promise<void> {
    if (this.networkStarted) return;
    const owner = this.owner;
    if (!owner || this.stopping) return;
    this.networkStarting ??= Promise.resolve()
      .then(() => this.dependencies.network?.start())
      .then(ready => {
        if (this.owner !== owner || owner.owner.phase !== "ready" || this.stopping) return;
        this.networkStarted = true;
        this.producerAdmissionReady = ready !== false;
        void this.diagnostics().hydrate().catch(() => undefined);
        void this.searchIndex.startWhenReady();
      });
    const starting = this.networkStarting;
    try {
      await starting;
    } finally {
      if (this.networkStarting === starting && !this.networkStarted) this.networkStarting = undefined;
    }
  }

  private async currentSessionScopeId(): Promise<string | undefined> {
    const session = this.owner?.owner;
    if (!session || session.phase !== "ready") return undefined;
    try {
      const identity = object(await session.query("_worker_identity_metadata", {}));
      if (typeof identity.vaultId !== "string" || identity.vaultId.length === 0 || typeof identity.deviceId !== "string" || identity.deviceId.length === 0) return undefined;
      const binding = `${identity.vaultId}\0${identity.deviceId}`;
      if (this.deviceSessionScope?.binding !== binding) this.deviceSessionScope = { binding, id: crypto.randomUUID() };
      return this.deviceSessionScope.id;
    } catch {
      return undefined;
    }
  }

  private async historySearch(port: BrowserPort, request: RpcRequest): Promise<RpcResponse> {
    const session = this.owner?.owner;
    if (!session || session.phase !== "ready") return { id: request.id, ok: false, error: { code: "locked", message: "Browser session is not ready." } };
    try {
      if (request.command === "get_history_search") {
        if (Object.keys(request.args).length !== 0) throw { code: "invalid-request" };
        return { id: request.id, ok: true, value: await session.query("get_history_search", this.historyArgs(port)) };
      }
      if (request.command === "start_history_search") {
        const operationId = canonicalUuid(request.args.operationId);
        if (Object.keys(request.args).length !== 1 || !operationId) throw { code: "invalid-request" };
        const value = await this.historyMutation(session, "start_history_search", { operationId });
        const attemptId = historyAttemptId(value);
        if (attemptId && this.ports.has(port)) {
          this.historyAttempts.set(port, attemptId);
          this.dependencies.network?.startHistorySearch?.(attemptId);
        }
        this.changed();
        return { id: request.id, ok: true, value };
      }
      const attemptId = canonicalUuid(request.args.attemptId);
      if (Object.keys(request.args).length !== 1 || !attemptId || this.historyAttempts.get(port) !== attemptId) throw { code: "invalid-request" };
      const value = await this.historyMutation(session, "cancel_history_search", { attemptId });
      this.detachHistoryAttempt(port);
      this.changed();
      return { id: request.id, ok: true, value };
    } catch (error: unknown) {
      return { id: request.id, ok: false, error: errorFor(error) };
    }
  }

  private historyArgs(port: BrowserPort): Record<string, unknown> {
    const attemptId = this.historyAttempts.get(port);
    return attemptId ? { attemptId } : {};
  }

  private async historyMutation(session: HostSession, command: string, args: Record<string, unknown>): Promise<CoreResult> {
    this.dispatchesInFlight += 1;
    try { return await session.mutate(command, args); }
    finally { this.dispatchesInFlight -= 1; }
  }

  private detachHistoryAttempt(port: BrowserPort): void {
    const attemptId = this.historyAttempts.get(port);
    this.historyAttempts.delete(port);
    if (attemptId && ![...this.historyAttempts.values()].includes(attemptId)) {
      this.dependencies.network?.stopHistorySearch?.(attemptId);
    }
  }

  private broadcastChanged(): void {
    for (const port of this.ports) port.postMessage({ event: "changed" });
  }

  private scheduleContactEditExpiry(expiry: number): void {
    if (this.stopping) return;
    const delay = Math.min(Math.max(0, expiry - Date.now()) + 1_000, 6 * 60 * 60 * 1_000);
    const deadline = Date.now() + delay;
    if (this.contactExpiryDeadline !== undefined && this.contactExpiryDeadline <= deadline) return;
    clearTimeout(this.contactExpiryTimer);
    this.contactExpiryDeadline = deadline;
    this.contactExpiryTimer = setTimeout(() => {
      this.contactExpiryTimer = undefined;
      this.contactExpiryDeadline = undefined;
      this.changed();
    }, delay);
  }

  private changed(): void {
    this.broadcastChanged();
    this.drainPresentation();
  }

  private drainPresentation(): void {
    if (this.stopping) return;
    void this.presenter?.drain().catch(() => undefined);
  }

  private selectedPresentationPort(): BrowserPort | undefined {
    const contexts = [...this.presentationContexts.entries()];
    const focused = contexts.filter(([, entry]) => entry.context.focused);
    return (focused.length > 0 ? focused : contexts)
      .sort(([, left], [, right]) => right.sequence - left.sequence)[0]?.[0];
  }

  private updatePresentationContext(): void {
    const port = this.selectedPresentationPort();
    this.presenter?.setContext(port ? this.presentationContexts.get(port)!.context : undefined);
  }

  private removePresentationPort(port: BrowserPort): void {
    this.presentationContexts.delete(port);
    for (const [id, recipient] of this.presentationRecipients) {
      if (recipient === port) this.presentationRecipients.delete(id);
    }
    this.updatePresentationContext();
  }

  /** User-visible generation: index-only checkpoint bumps (controller and scheduler driven) are excluded on both sides of a comparison. */
  private visibleGeneration(): number {
    const session = this.owner?.owner;
    if (session?.visibleGeneration !== undefined) return session.visibleGeneration;
    return (session?.generation ?? 0) - this.searchIndex.commits;
  }

  private async enrollment(request: RpcRequest): Promise<RpcResponse> {
    const network = this.dependencies.network;
    if (!network) return { id: request.id, ok: false, error: { code: "unavailable", message: "Browser operation failed." } };
    try {
      let recoveryClearFailed = false;
      if (request.command === "enrollment_sign_out") {
        try { await this.owner?.owner.clearRememberedUnlock?.(); } catch { recoveryClearFailed = true; }
      }
      const setupToken = secretString(request.args, "setupToken");
      const adminPassword = secretString(request.args, "adminPassword");
      const csrf = secretString(request.args, "csrf");
      const passphrase = secretString(request.args, "passphrase");
      const method = request.args.method;
      const username = typeof request.args.username === "string" ? request.args.username : undefined;
      const vaultOwner = typeof request.args.vaultOwner === "string" ? request.args.vaultOwner : undefined;
      const inviteLink = typeof request.args.inviteLink === "string" ? request.args.inviteLink : undefined;
      const displayName = typeof request.args.displayName === "string" ? request.args.displayName : undefined;
      const waitingOnly = request.args.waitingOnly;
      if (waitingOnly !== undefined && typeof waitingOnly !== "boolean") throw { code: "invalid-request" };
      if (request.command === "enrollment_set_hosted_csrf" && !csrf) throw { code: "invalid-request" };
      if (request.command === "enrollment_revoke_invite") requiredString(request.args.inviteId);
      if (request.command === "enrollment_approve_vault_request" || request.command === "enrollment_deny_vault_request") requiredString(request.args.requestId);
      let value: unknown;
      switch (request.command) {
        case "enrollment_discover": value = await network.enrollmentDiscover(typeof request.args.origin === "string" ? request.args.origin : undefined); break;
        case "enrollment_create_owner": if (passphrase) value = await network.enrollmentCreateOwner({ ...(setupToken ? { setupToken } : {}), ...(adminPassword ? { adminPassword } : {}), passphrase }, username); break;
        case "enrollment_sign_in": value = await network.enrollmentSignIn(adminPassword ?? "", username); break;
        case "enrollment_set_hosted_csrf": if (csrf) await network.enrollmentSetHostedCsrf(csrf); break;
        case "enrollment_connect_shared_secret": if (passphrase) value = await network.enrollmentConnectSharedSecret(passphrase, vaultOwner); break;
        case "enrollment_begin_vault_request": if (inviteLink && displayName) value = await network.enrollmentBeginVaultRequest(inviteLink, displayName); break;
        case "enrollment_vault_request_status": value = await network.enrollmentVaultRequestStatus(); break;
        case "enrollment_create_vault": if (username && passphrase && adminPassword) value = await network.enrollmentCreateVault(username, { adminPassword, passphrase }); break;
        case "enrollment_pending_vault_request": value = await network.enrollmentPendingVaultRequest(); break;
        case "enrollment_add_phone": if (method === "transfer" || method === "shared_secret") value = await network.enrollmentAddPhone(method); break;
        case "enrollment_connect_computer": value = await network.enrollmentConnectComputer(); break;
        case "enrollment_computer_status": value = await network.enrollmentComputerStatus(); break;
        case "enrollment_confirm_computer": value = await network.enrollmentConfirmComputer(); break;
        case "enrollment_cancel_computer": value = await network.enrollmentCancelComputer(); break;
        case "enrollment_status": value = await network.enrollmentStatus(); break;
        case "enrollment_approve": value = await network.enrollmentApprove(); break;
        case "enrollment_promote_owner": if (passphrase && network.enrollmentPromoteOwner) value = await network.enrollmentPromoteOwner(passphrase); break;
        case "enrollment_cancel": value = await network.enrollmentCancel(waitingOnly === true ? { waitingOnly: true } : undefined); break;
        case "enrollment_sign_out": await network.enrollmentSignOut(); await this.diagnostics().wipeOnLifecycleEnd(); break;
        case "enrollment_generate_secret": value = { passphrase: await network.enrollmentGenerateSecret() }; break;
        case "enrollment_management": value = await network.enrollmentManagement(); break;
        case "enrollment_revoke_device": {
          if (typeof request.args.deviceId === "string") {
            const deviceId = request.args.deviceId;
            const wipeSelfIfNeeded = async () => {
              let currentDeviceId: string | undefined;
              try { if (this.owner) currentDeviceId = requiredDeviceId(object(await this.owner.owner.query("_worker_identity_metadata", {})).deviceId); } catch {}
              if (deviceId === currentDeviceId) await this.diagnostics().wipeOnDeviceRemoval().catch(() => undefined);
            };
            try {
              value = await network.enrollmentRevokeDevice(deviceId);
              await wipeSelfIfNeeded();
            } catch (error: unknown) {
              if (isPossibleCommittedRevokeError(error)) await wipeSelfIfNeeded();
              throw error;
            }
          }
          break;
        }
        case "enrollment_list_vaults": value = await network.enrollmentListVaults(); break;
        case "enrollment_create_invite": value = await network.enrollmentCreateInvite(); break;
        case "enrollment_list_invites": value = await network.enrollmentListInvites(); break;
        case "enrollment_revoke_invite": if (typeof request.args.inviteId === "string") await network.enrollmentRevokeInvite(request.args.inviteId); break;
        case "enrollment_list_vault_requests": value = await network.enrollmentListVaultRequests(); break;
        case "enrollment_approve_vault_request": if (typeof request.args.requestId === "string") await network.enrollmentApproveVaultRequest(request.args.requestId); break;
        case "enrollment_deny_vault_request": if (typeof request.args.requestId === "string") await network.enrollmentDenyVaultRequest(request.args.requestId); break;
      }
      if (value === undefined && !["enrollment_cancel", "enrollment_sign_out", "enrollment_set_hosted_csrf", "enrollment_revoke_invite", "enrollment_approve_vault_request", "enrollment_deny_vault_request"].includes(request.command)) throw { code: "invalid-request" };
      if (request.command === "enrollment_sign_out" && recoveryClearFailed) return { id: request.id, ok: false, error: RECOVERY_CLEAR_ERROR };
      return { id: request.id, ok: true, value };
    } catch (error: unknown) { return { id: request.id, ok: false, error: isFamilyEnrollmentCommand(request.command) ? familyEnrollmentErrorFor(error) : errorFor(error) }; }
  }

  private async deviceManagement(request: RpcRequest): Promise<RpcResponse> {
    const network = this.dependencies.network;
    if (!network) return { id: request.id, ok: false, error: { code: "unavailable", message: "Browser operation failed." } };
    let currentDeviceId: string | undefined;
    try {
      if (request.command === "list_devices") {
        const identity = object(await this.owner!.owner.query("_worker_identity_metadata", {}));
        currentDeviceId = requiredDeviceId(identity.deviceId);
        const devices = await network.listDevices();
        let capabilities: unknown;
        try { capabilities = await network.listCapabilities?.(); } catch { capabilities = undefined; }
        return { id: request.id, ok: true, value: deviceRoster(devices, currentDeviceId, capabilities) };
      }
      const deviceId = requiredDeviceId(request.args.deviceId);
      if (request.command === "rename_device") {
        if (typeof request.args.name !== "string") throw new TransportError("invalid");
        await network.renameDevice(deviceId, request.args.name);
        network.wake?.();
        return { id: request.id, ok: true, value: undefined };
      }
      const identity = object(await this.owner!.owner.query("_worker_identity_metadata", {}));
      currentDeviceId = requiredDeviceId(identity.deviceId);
      await network.revokeDevice(deviceId);
      if (deviceId === currentDeviceId) {
        try { await this.owner?.owner.clearRememberedUnlock?.(); } catch {}
        await this.diagnostics().wipeOnDeviceRemoval().catch(() => undefined);
      }
      return { id: request.id, ok: true, value: undefined };
    } catch (error: unknown) {
      if (shouldForgetRememberedUnlock(error, request, currentDeviceId)) {
        try { await this.owner?.owner.clearRememberedUnlock?.(); } catch {}
        await this.diagnostics().wipeOnDeviceRemoval().catch(() => undefined);
      }
      return { id: request.id, ok: false, error: deviceManagementError(error) };
    }
  }

  private async mcpManagement(request: RpcRequest): Promise<RpcResponse> {
    const network = this.dependencies.network;
    if (!network) return { id: request.id, ok: false, error: { code: "unavailable", message: "Browser operation failed." } };
    try {
      if (request.command === "mcp_status" && Object.keys(request.args).length === 0) return { id: request.id, ok: true, value: await network.mcpStatus() };
      if (request.command === "mcp_enable" && Object.keys(request.args).length === 0) return { id: request.id, ok: true, value: await network.mcpEnable() };
      if (request.command === "mcp_grants" && Object.keys(request.args).length === 0) return { id: request.id, ok: true, value: await network.mcpGrants() };
      if (request.command === "mcp_revoke_grant") {
        await network.mcpRevokeGrant(requiredDeviceId(request.args.id));
        return { id: request.id, ok: true, value: undefined };
      }
      if (request.command === "webhooks_list" && Object.keys(request.args).length === 0) return { id: request.id, ok: true, value: await network.webhooksList() };
      if (request.command === "webhook_create" && exactKeys(request.args, ["input"])) return { id: request.id, ok: true, value: await network.webhookCreate(webhookInput(request.args.input)) };
      if (request.command === "webhook_update" && exactKeys(request.args, ["id", "input"])) return { id: request.id, ok: true, value: await network.webhookUpdate(requiredDeviceId(request.args.id), webhookInput(request.args.input)) };
      if (request.command === "webhook_delete" && exactKeys(request.args, ["id"])) { await network.webhookDelete(requiredDeviceId(request.args.id)); return { id: request.id, ok: true, value: undefined }; }
      if (request.command === "webhook_reveal_secret" && exactKeys(request.args, ["id"])) return { id: request.id, ok: true, value: await network.webhookRevealSecret(requiredDeviceId(request.args.id)) };
      if (request.command === "webhook_rotate_secret" && exactKeys(request.args, ["id"])) return { id: request.id, ok: true, value: await network.webhookRotateSecret(requiredDeviceId(request.args.id)) };
      if (request.command === "webhook_test" && exactKeys(request.args, ["id"])) return { id: request.id, ok: true, value: await network.webhookTest(requiredDeviceId(request.args.id)) };
      if (request.command === "mcp_authorization") return { id: request.id, ok: true, value: await network.mcpAuthorization(requiredMcpAuthorizationId(request.args.id)) };
      if (request.command === "mcp_approve_authorization") return { id: request.id, ok: true, value: await network.mcpApproveAuthorization(requiredMcpAuthorizationId(request.args.id), requiredMcpScopes(request.args.scopes)) };
      if (request.command === "mcp_deny_authorization") return { id: request.id, ok: true, value: await network.mcpDenyAuthorization(requiredMcpAuthorizationId(request.args.id)) };
      throw new TransportError("invalid");
    } catch (error) {
      return { id: request.id, ok: false, error: mcpErrorFor(error) };
    }
  }

  private async fatal(error: Error): Promise<void> {
    if (error instanceof TransportError && error.kind === "revoked") {
      await this.stop("revoked");
      return;
    }
    this.recordDatabaseFault(error);
    console.error("Browser worker fatal", fatalDiagnostic(error));
    await this.stop("fatal");
  }

  private recordDatabaseFault(error: unknown): void {
    if (error instanceof CheckpointError || (error instanceof BrowserCoreError && !(error instanceof CoreRejectedError))) {
      this.diagnostics().record(WEB_DIAGNOSTIC_EVENTS.DATABASE_FAULT, [[WEB_DIAGNOSTIC_FIELDS.REASON, DATABASE_FAULT_OTHER]]);
    }
  }

  private portMediaLeases(port: BrowserPort): MediaLeases {
    return {
      acquire: id => {
        const leases = this.mediaLeases.get(port);
        if (!leases) return false;
        leases.set(id, (leases.get(id) ?? 0) + 1);
        return true;
      },
      release: id => {
        const leases = this.mediaLeases.get(port);
        const count = leases?.get(id) ?? 0;
        if (count > 1) {
          leases!.set(id, count - 1);
          return true;
        }
        if (count === 1) leases?.delete(id);
        return count === 1;
      },
    };
  }

  private async releasePortMedia(port: BrowserPort): Promise<void> {
    const leases = this.mediaLeases.get(port);
    let failure: unknown;
    try {
      for (const [id, count] of leases ?? []) {
        for (let lease = 0; lease < count; lease += 1) {
          try { await this.owner?.owner.mutate("release_attachment_ciphertext", { id }); } catch (error: unknown) { failure ??= error; }
        }
      }
    } finally { leases?.clear(); }
    if (failure) throw failure;
  }

}
