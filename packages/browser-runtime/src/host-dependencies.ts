import { IndexedDbCheckpointStore } from "./checkpoint.js";
import { BrowserCore, type EmscriptenCoreModule } from "./core.js";
import { type EmscriptenFilesystem } from "./filesystem.js";
import { type OwnerLockManager } from "./owner.js";
import { BrowserSession } from "./session.js";
import { BrowserEnrollment, type EnrollmentView, type InstanceManagement, type VaultInviteView, type VaultRequestView, type VaultSummary } from "./enrollment.js";
import { BrowserScheduler, type SchedulerConnection, type SchedulerStatus, type SchedulerSyncProgress } from "./scheduler.js";
import { OriginTransport, TransportError } from "./transport.js";
import { BrowserDiagnosticsController, BrowserDiagnosticsError, WEB_DIAGNOSTIC_EVENTS, WEB_DIAGNOSTIC_FIELDS, createIndexedDbDiagnosticsStore, type DiagnosticsGrantWireResponse } from "./diagnostics.js";
import { IndexedDbNotificationSettings, type NotificationAdapter } from "./presentation.js";
import { type PublicCopyTransport } from "./publication.js";
import { RememberedUnlock } from "./remembered-unlock.js";
import { AttachmentRetentionDriver, AttachmentRetentionStatusFacade } from "./attachment-retention.js";
import { AccountAccessDriver } from "./account-access.js";
import { LiveSupervisor } from "./live.js";
import { TypingController, type TypingSignal } from "./typing-controller.js";
import type { AccountAccessResult } from "@peppy/generated/account-access";
import type { AttachmentRetentionStatusResult } from "@peppy/generated/attachment-retention";
import type { McpAuthorizationDecision, McpAuthorizationView, McpDeviceStatus, McpGrantView, McpScope, WebhookCreated, WebhookInput, WebhookList, WebhookSecret, WebhookTestResult, WebhookView } from "@peppy/generated/mcp";
import { sendBrowserDraft, object, requiredDeviceId, type BrowserPort, type HostSession, type LegacyNotificationSettings } from "./rpc-allowlist.js";

export const OWNER_NAME = "peppy-browser-v1";
const DRAFT_SYNC_DEBOUNCE_MS = 2_000;

export interface BrowserNetwork {
  start(): Promise<boolean | void>;
  stop(): Promise<void>;
  enrollmentDiscover(origin?: string): Promise<EnrollmentView>;
  enrollmentCreateOwner(secrets: { setupToken?: string; adminPassword?: string; passphrase: string }, username?: string): Promise<EnrollmentView>;
  enrollmentSignIn(adminPassword: string, username?: string): Promise<EnrollmentView>;
  enrollmentSetHostedCsrf(csrf: string): Promise<void>;
  enrollmentConnectSharedSecret(passphrase: string, vaultOwner?: string): Promise<EnrollmentView>;
  enrollmentBeginVaultRequest(inviteLink: string, displayName: string): Promise<EnrollmentView>;
  enrollmentVaultRequestStatus(): Promise<EnrollmentView>;
  enrollmentCreateVault(username: string, secrets: { adminPassword: string; passphrase: string }): Promise<EnrollmentView>;
  enrollmentPendingVaultRequest(): Promise<{ origin: string; requestId: string; displayName: string } | null>;
  enrollmentAddPhone(method: "transfer" | "shared_secret"): Promise<EnrollmentView>;
  enrollmentConnectComputer(): Promise<EnrollmentView>;
  enrollmentComputerStatus(): Promise<EnrollmentView>;
  enrollmentConfirmComputer(): Promise<EnrollmentView>;
  enrollmentCancelComputer(): Promise<EnrollmentView>;
  enrollmentStatus(): Promise<EnrollmentView>;
  enrollmentApprove(): Promise<EnrollmentView>;
  enrollmentPromoteOwner?(passphrase: string): Promise<{ outcome: "promoted" | "already_owner" }>;
  enrollmentCancel(options?: { waitingOnly?: boolean }): Promise<EnrollmentView | undefined>;
  enrollmentSignOut(): Promise<void>;
  enrollmentGenerateSecret(): Promise<string>;
  enrollmentManagement(): Promise<InstanceManagement>;
  enrollmentRevokeDevice(deviceId: string): Promise<InstanceManagement>;
  enrollmentListVaults(): Promise<VaultSummary[]>;
  enrollmentCreateInvite(): Promise<{ inviteId: string; inviteLink: string; expiresInSeconds: number }>;
  enrollmentListInvites(): Promise<VaultInviteView[]>;
  enrollmentRevokeInvite(inviteId: string): Promise<void>;
  enrollmentListVaultRequests(): Promise<VaultRequestView[]>;
  enrollmentApproveVaultRequest(requestId: string): Promise<void>;
  enrollmentDenyVaultRequest(requestId: string): Promise<void>;
  listDevices(): Promise<unknown>;
  /** Server capability reports; setup state is decoration, so a failed read only drops that badge. */
  listCapabilities?(): Promise<unknown>;
  revokeDevice(deviceId: string): Promise<void>;
  renameDevice(deviceId: string, name: string): Promise<void>;
  mcpStatus(): Promise<McpDeviceStatus>;
  mcpEnable(): Promise<McpDeviceStatus>;
  mcpGrants(): Promise<McpGrantView[]>;
  mcpRevokeGrant(id: string): Promise<void>;
  webhooksList(): Promise<WebhookList>;
  webhookCreate(input: WebhookInput): Promise<WebhookCreated>;
  webhookUpdate(id: string, input: WebhookInput): Promise<WebhookView>;
  webhookDelete(id: string): Promise<void>;
  webhookRevealSecret(id: string): Promise<WebhookSecret>;
  webhookRotateSecret(id: string): Promise<WebhookSecret>;
  webhookTest(id: string): Promise<WebhookTestResult>;
  mcpAuthorization(id: string): Promise<McpAuthorizationView>;
  mcpApproveAuthorization(id: string, scopes: McpScope[]): Promise<McpAuthorizationDecision>;
  mcpDenyAuthorization(id: string): Promise<McpAuthorizationDecision>;
  subscribeChanges?(listener: () => void): () => void;
  subscribePollSettled?(listener: () => void): () => void;
  subscribeTyping?(listener: (signal: TypingSignal) => void): () => void;
  sendTyping?(port: BrowserPort, conversationId: string, state: "started" | "stopped"): Promise<void>;
  setTypingSharing?(enabled: boolean): Promise<void>;
  disconnectTyping?(port: BrowserPort): Promise<void>;
  stopTyping?(): Promise<void>;
  retryAttachment?(id: string): void;
  /** The user asked for a fresh history import attempt (Reload on the too-large notice). */
  retrySnapshotImport?(): void;
  wake?(): void;
  startHistorySearch?(attemptId: string): void;
  stopHistorySearch?(attemptId: string): void;
  unlockNewEpoch?(passphrase: string): Promise<void>;
  epochStatus?(): "epoch-mismatch" | "needs-unlock" | undefined;
  syncProgress?(): SchedulerSyncProgress | undefined;
  /** Generation commits made by scheduler-driven index-only maintenance (history search indexing); excluded from user-visible generation comparisons. */
  searchIndexCommits?(): number;
  replayPageInFlight?(): boolean;
  producerReady?(): boolean;
  attachmentRetentionStatus?(): Promise<AttachmentRetentionStatusResult>;
  accountAccess?(): Promise<AccountAccessResult>;
  sendDraft?(args: Record<string, unknown>): Promise<unknown>;
  draftSaved?(): void;
  flushDraftSync?(): void;
}

export interface BrowserHostDependencies {
  boot(signal: AbortSignal, onFatal: (error: Error) => void): Promise<HostSession>;
  locks?: OwnerLockManager;
  terminate?(): void;
  network?: BrowserNetwork;
  legacySettings?: LegacyNotificationSettings;
  publisher?: PublicCopyTransport & { origin: string };
  notification?: NotificationAdapter;
  diagnostics?: BrowserDiagnosticsController | (() => BrowserDiagnosticsController | undefined);
}

export class DraftSyncPrompt {
  private timer?: ReturnType<typeof setTimeout>;
  private pending = false;

  public constructor(
    private readonly canRun: () => boolean,
    private readonly run: () => void,
  ) {}

  public schedule(): void {
    this.pending = true;
    this.cancel();
    this.timer = setTimeout(() => {
      this.timer = undefined;
      this.runPending();
    }, DRAFT_SYNC_DEBOUNCE_MS);
  }

  public flush(): void {
    if (!this.pending) return;
    this.cancel();
    this.runPending();
  }

  public stop(): void {
    this.cancel();
    this.pending = false;
  }

  private runPending(): void {
    if (!this.pending) return;
    this.pending = false;
    if (this.canRun()) this.run();
  }

  private cancel(): void {
    if (this.timer !== undefined) clearTimeout(this.timer);
    this.timer = undefined;
  }
}

export async function loadBrowserCore(): Promise<EmscriptenCoreModule> {
  const coreEntrypoint = "/core/peppy-browser-core.js";
  const module = await import(/* @vite-ignore */ coreEntrypoint) as { default?: (options: { locateFile(file: string): string }) => Promise<EmscriptenCoreModule> };
  if (!module.default) throw new Error("Browser core is unavailable");
  return module.default({ locateFile: file => file.endsWith(".wasm") ? "/core/peppy_browser_core.wasm" : `/core/${file}` });
}

const WEB_CONFIG_TIMEOUT_MS = 5_000;

/** Bounds only the config discovery; a lifetime abort stops boot instead of falling back. */
export async function browserOrigins(
  lifetime: AbortSignal,
): Promise<{ logicalOrigin: string; fetchBase: string; accountOrigin?: string; diagnosticsIngestUrl?: string }> {
  const fetchBase = self.location.origin;
  const fallback = { logicalOrigin: fetchBase, fetchBase };
  const bounded = boundedSignal(lifetime, WEB_CONFIG_TIMEOUT_MS);
  try {
    let response: Response;
    try {
      response = await fetch("/web/config.json", { credentials: "omit", signal: bounded.signal });
    } catch {
      if (lifetime.aborted) throw new TransportError("cancelled");
      throw new TransportError("offline");
    }
    if (response.status === 404 || response.status === 405) return fallback;
    if (!response.ok) throw new TransportError("status", response.status);
    let config: unknown;
    try {
      config = await response.json();
    } catch (error) {
      if (lifetime.aborted) throw new TransportError("cancelled");
      if (bounded.signal.aborted) throw new TransportError("offline");
      throw new TransportError(error instanceof SyntaxError ? "invalid" : "offline");
    }
    if (typeof config !== "object" || config === null || Array.isArray(config)) throw new TransportError("invalid");
    const { apiOrigin, accountUrl, diagnosticsIngestUrl: rawDiagnosticsIngestUrl } = config as { apiOrigin?: unknown; accountUrl?: unknown; diagnosticsIngestUrl?: unknown };
    const diagnosticsIngestUrl = typeof rawDiagnosticsIngestUrl === "string" && rawDiagnosticsIngestUrl.length > 0 ? rawDiagnosticsIngestUrl : undefined;
    let parsed: URL | undefined;
    try {
      parsed = typeof apiOrigin === "string" ? new URL(apiOrigin) : undefined;
    } catch {
      throw new TransportError("invalid");
    }
    if (!parsed || parsed.protocol !== "https:" || parsed.username || parsed.password) return { ...fallback, diagnosticsIngestUrl };
    return { logicalOrigin: parsed.origin, fetchBase, accountOrigin: httpsOrigin(accountUrl), diagnosticsIngestUrl };
  } finally {
    bounded.dispose();
  }
}

/** Combines a lifetime and a deadline without AbortSignal.any/timeout, which Chromium 115 lacks. */
function boundedSignal(lifetime: AbortSignal, timeoutMs: number): { signal: AbortSignal; dispose(): void } {
  const controller = new AbortController();
  const abort = (): void => controller.abort();
  const timer = setTimeout(abort, timeoutMs);
  if (lifetime.aborted) abort();
  else lifetime.addEventListener("abort", abort);
  return {
    signal: controller.signal,
    dispose: () => {
      clearTimeout(timer);
      lifetime.removeEventListener("abort", abort);
    },
  };
}

function httpsOrigin(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  try {
    const url = new URL(value);
    return url.protocol === "https:" && !url.username && !url.password ? url.origin : undefined;
  } catch { return undefined; }
}

export function browserRememberedUnlock(fetchBase: string): RememberedUnlock {
  return new RememberedUnlock(OWNER_NAME, { origin: fetchBase });
}

/** Mutable runtime state for one browser host; every closure below reads and writes these fields. */
interface HostDependenciesState {
  enrollment?: BrowserEnrollment;
  enrollmentAbort?: AbortController;
  scheduler?: BrowserScheduler;
  publicTransport?: OriginTransport;
  retention?: AttachmentRetentionDriver;
  retentionStatus?: AttachmentRetentionStatusFacade;
  accountAccess?: AccountAccessDriver;
  retentionGeneration: number;
  retentionAbort?: AbortController;
  pollTimer?: ReturnType<typeof setTimeout>;
  polling: boolean;
  networkActive: boolean;
  pollPromise?: Promise<void>;
  activePoll?: Promise<SchedulerStatus>;
  activePollStartMutations: number;
  activePollStartGeneration: number;
  lastNotifiedPollState?: string;
  lastResolvedConnection?: SchedulerConnection;
  lastPollRejected: boolean;
  pollDelay: number;
  syncProgress?: SchedulerSyncProgress;
  replayPageInFlight: boolean;
  activeSession?: BrowserSession;
  typingController?: TypingController;
}

export function browserHostDependencies(locks: OwnerLockManager | undefined, terminate: () => void): BrowserHostDependencies {
  let diagnostics: BrowserDiagnosticsController | undefined;
  let onRevoked: (() => void) | undefined;
  const state: HostDependenciesState = {
    retentionGeneration: 0,
    polling: false,
    networkActive: false,
    lastPollRejected: false,
    pollDelay: 5_000,
    activePollStartMutations: 0,
    activePollStartGeneration: 0,
    replayPageInFlight: false,
  };
  const changeListeners = new Set<() => void>();
  const pollSettledListeners = new Set<() => void>();
  const typingListeners = new Set<(signal: TypingSignal) => void>();
  const notifyChanges = () => { for (const listener of changeListeners) listener(); };
  const currentSessionGeneration = (): number => state.activeSession?.generation ?? 0;
  const currentSchedulerMutationAttempts = (): number => state.scheduler?.mutationAttemptCount ?? 0;
  const observablePollState = (): string => JSON.stringify({
    generation: currentSessionGeneration(),
    scheduler: state.scheduler?.observableStatusKey() ?? null,
    resolvedConnection: state.lastResolvedConnection ?? null,
    syncProgress: state.syncProgress ?? null,
    replayPageInFlight: state.replayPageInFlight,
    lastPollRejected: state.lastPollRejected,
  });
  const clearReplayPageInFlight = () => {
    if (!state.replayPageInFlight) return;
    state.replayPageInFlight = false;
    notifyChanges();
  };
  const pollNetwork = (): Promise<SchedulerStatus> | undefined => {
    const currentScheduler = state.scheduler;
    if (!currentScheduler) return undefined;
    if (state.activePoll) return state.activePoll;
    const before = observablePollState();
    state.activePollStartMutations = currentSchedulerMutationAttempts();
    state.activePollStartGeneration = currentSessionGeneration();
    state.lastNotifiedPollState = undefined;
    const run = currentScheduler.poll()
      .then(status => {
        state.lastResolvedConnection = status.connection;
        state.lastPollRejected = false;
        state.replayPageInFlight = false;
        const after = observablePollState();
        if (after !== before && after !== state.lastNotifiedPollState) notifyChanges();
        return status;
      })
      .catch((error: unknown) => {
        const cancelledStop = !state.networkActive && error instanceof TransportError && error.kind === "cancelled";
        if (!cancelledStop) state.lastPollRejected = true;
        const hadReplayInFlight = state.replayPageInFlight;
        state.replayPageInFlight = false;
        const after = observablePollState();
        if (!cancelledStop && (hadReplayInFlight || (after !== before && after !== state.lastNotifiedPollState))) {
          notifyChanges();
        }
        throw error;
      })
      .finally(() => {
        clearReplayPageInFlight();
        if (state.activePoll === run) state.activePoll = undefined;
        for (const listener of pollSettledListeners) listener();
      });
    state.activePoll = run;
    return run;
  };
  const draftSyncPrompt = new DraftSyncPrompt(
    () => state.polling && state.scheduler?.isDraftSyncEnabled === true && state.scheduler.status.connection === "connected",
    () => { void pollNetwork()?.catch(() => undefined); },
  );
  const resetSyncProgress = () => {
    state.syncProgress = undefined;
    state.replayPageInFlight = false;
    state.lastResolvedConnection = undefined;
    state.lastPollRejected = false;
    notifyChanges();
  };
  const stopNetwork = async () => {
    state.networkActive = false;
    resetSyncProgress();
    state.polling = false;
    if (state.pollTimer !== undefined) clearTimeout(state.pollTimer);
    state.pollTimer = undefined;
    draftSyncPrompt.stop();
    state.scheduler?.stop();
    await state.typingController?.stop();
    state.enrollmentAbort?.abort();
    state.retentionAbort?.abort();
    state.retentionStatus?.clear();
    await Promise.all([state.activePoll?.catch(() => undefined), state.pollPromise?.catch(() => undefined)]);
  };
  const schedulePoll = () => {
    if (!state.polling || !state.scheduler) return;
    const run = pollNetwork();
    if (!run) return;
    state.pollPromise = run.then(status => {
      if (status.connection === "revoked") {
        state.polling = false;
        onRevoked?.();
      }
      state.pollDelay = status.connection === "connected" ? 5_000 : Math.min(state.pollDelay * 2, 60_000);
    }).catch(() => {
      state.pollDelay = Math.min(state.pollDelay * 2, 60_000);
    }).finally(() => {
      state.pollPromise = undefined;
      if (state.polling) state.pollTimer = setTimeout(schedulePoll, state.pollDelay);
    });
  };
  const sendDraft = async (args: Record<string, unknown>): Promise<unknown> => {
    const session = state.activeSession;
    const sendScheduler = state.scheduler;
    diagnostics?.record(WEB_DIAGNOSTIC_EVENTS.DRAFT);
    if (!session || !state.publicTransport || !sendScheduler) throw { code: "draft-sync-offline" };
    return sendBrowserDraft({ session, transport: state.publicTransport, synchronizeDraft: async () => { await pollNetwork(); }, args });
  };
  return {
    locks,
    terminate,
    network: {
      async start() {
        if (!state.scheduler || !state.retentionAbort) return false;
        state.networkActive = true;
        const ready = await state.scheduler.ensureRetentionNegotiated(state.retentionAbort.signal);
        if (!state.networkActive || state.retentionAbort.signal.aborted) return false;
        state.typingController?.start();
        if (!state.polling) {
          state.polling = true;
          schedulePoll();
        }
        return ready;
      },
      wake() { void pollNetwork()?.catch(() => undefined); },
      draftSaved() { draftSyncPrompt.schedule(); diagnostics?.record(WEB_DIAGNOSTIC_EVENTS.DRAFT); },
      flushDraftSync() { draftSyncPrompt.flush(); },
      startHistorySearch(attemptId) { state.scheduler?.trackHistorySearch(attemptId); void pollNetwork()?.catch(() => undefined); },
      stopHistorySearch(attemptId) { state.scheduler?.untrackHistorySearch(attemptId); },
      retryAttachment(id) { state.scheduler?.retryAttachment(id); },
      retrySnapshotImport() { state.scheduler?.retrySnapshotImport(); void pollNetwork()?.catch(() => undefined); },
      async unlockNewEpoch(passphrase) { if (!state.scheduler) throw { code: "unavailable" }; await state.scheduler.unlockNewEpoch(passphrase); },
      epochStatus() {
        const epoch = state.scheduler?.epochStatus?.state;
        return epoch === "epoch-mismatch" || epoch === "needs-unlock" ? epoch : undefined;
      },
      syncProgress() { return state.syncProgress; },
      searchIndexCommits() { return state.scheduler?.searchIndexCommits ?? 0; },
      replayPageInFlight() { return state.replayPageInFlight; },
      producerReady() { return state.scheduler?.producersReady ?? false; },
      async attachmentRetentionStatus() {
        return state.retentionStatus?.status() ?? { kind: "temporarily_unavailable" };
      },
      stop: stopNetwork,
      subscribeChanges(listener) { changeListeners.add(listener); return () => changeListeners.delete(listener); },
      subscribePollSettled(listener) { pollSettledListeners.add(listener); return () => pollSettledListeners.delete(listener); },
      subscribeTyping(listener) { typingListeners.add(listener); return () => typingListeners.delete(listener); },
      async sendTyping(port, conversationId, sendState) { await state.typingController?.send(port, conversationId, sendState); },
      async setTypingSharing(enabled) { await state.typingController?.setSharing(enabled); },
      async disconnectTyping(port) { await state.typingController?.disconnect(port); },
      async stopTyping() { state.networkActive = false; await state.typingController?.stop(); },
      async enrollmentDiscover(origin) { return state.enrollment?.discover(origin) ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentCreateOwner(secrets, username) { return state.enrollment?.createOwner(secrets, username) ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentSignIn(adminPassword, username) { return state.enrollment?.signIn(adminPassword, username) ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentSetHostedCsrf(csrf) { state.enrollment?.setHostedCsrf(csrf); },
      async enrollmentConnectSharedSecret(passphrase, vaultOwner) { return state.enrollment?.connectSharedSecret(passphrase, vaultOwner) ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentBeginVaultRequest(inviteLink, displayName) { return state.enrollment?.beginVaultRequest(inviteLink, displayName) ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentVaultRequestStatus() { return state.enrollment?.vaultRequestStatus() ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentCreateVault(username, secrets) { return state.enrollment?.createVault(username, secrets) ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentPendingVaultRequest() { return state.enrollment?.pendingVaultRequest() ?? null; },
      async enrollmentAddPhone(method) { return state.enrollment?.addPhone(method) ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentConnectComputer() { return state.enrollment?.connectComputer() ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentComputerStatus() { return state.enrollment?.computerStatus() ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentConfirmComputer() { return state.enrollment?.confirmComputer() ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentCancelComputer() { return state.enrollment?.cancelComputer() ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentStatus() { return state.enrollment?.status() ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentApprove() { return state.enrollment?.approve() ?? { mode: "community", stage: "error", errorCode: "unavailable" }; },
      async enrollmentPromoteOwner(passphrase) {
        if (!state.enrollment) throw { code: "unavailable" };
        const result = await state.enrollment.promoteOwner(passphrase);
        void (async () => {
          if (state.activePoll) await state.activePoll.catch(() => undefined);
          await pollNetwork();
        })().catch(() => undefined);
        return result;
      },
      async enrollmentCancel(options) { return state.enrollment?.cancel(options); },
      async enrollmentSignOut() { await state.enrollment?.signOut(); },
      async enrollmentGenerateSecret() { if (!state.enrollment) throw { code: "unavailable" }; return state.enrollment.generateSecret(); },
      async enrollmentManagement() { if (!state.enrollment) throw { code: "unavailable" }; return state.enrollment.management(); },
      async enrollmentRevokeDevice(deviceId) {
        if (!state.enrollment) throw { code: "unavailable" };
        return state.enrollment.revokeDevice(deviceId, async () => {
          if (!state.activeSession) return;
          let currentDeviceId: string | undefined;
          try { currentDeviceId = requiredDeviceId(object(await state.activeSession.query("_worker_identity_metadata", {})).deviceId); } catch {}
          if (deviceId === currentDeviceId) await diagnostics?.wipeOnDeviceRemoval().catch(() => undefined);
        });
      },
      async enrollmentListVaults() { if (!state.enrollment) throw { code: "unavailable" }; return state.enrollment.listVaults(); },
      async enrollmentCreateInvite() { if (!state.enrollment) throw { code: "unavailable" }; return state.enrollment.createInvite(); },
      async enrollmentListInvites() { if (!state.enrollment) throw { code: "unavailable" }; return state.enrollment.listInvites(); },
      async enrollmentRevokeInvite(inviteId) { if (!state.enrollment) throw { code: "unavailable" }; await state.enrollment.revokeInvite(inviteId); },
      async enrollmentListVaultRequests() { if (!state.enrollment) throw { code: "unavailable" }; return state.enrollment.listVaultRequests(); },
      async enrollmentApproveVaultRequest(requestId) { if (!state.enrollment) throw { code: "unavailable" }; await state.enrollment.approveVaultRequest(requestId); },
      async enrollmentDenyVaultRequest(requestId) { if (!state.enrollment) throw { code: "unavailable" }; await state.enrollment.denyVaultRequest(requestId); },
      async listDevices() { if (!state.publicTransport) throw new TransportError("invalid"); return state.publicTransport.json("/v1/devices", { method: "GET" }); },
      async listCapabilities() { if (!state.publicTransport) throw new TransportError("invalid"); return state.publicTransport.json("/v1/capabilities", { method: "GET" }); },
      async revokeDevice(deviceId) { if (!state.publicTransport) throw new TransportError("invalid"); await state.publicTransport.discard(`/v1/devices/${deviceId}/revoke`, { method: "POST" }); },
      async renameDevice(deviceId, name) { if (!state.publicTransport) throw new TransportError("invalid"); await state.publicTransport.discard(`/v1/devices/${deviceId}/name`, { method: "PUT", body: { name } }); },
      async mcpStatus() { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.mcpStatus(); },
      async mcpEnable() { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.mcpEnable(); },
      async mcpGrants() { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.mcpGrants(); },
      async mcpRevokeGrant(id) { if (!state.enrollment) throw new TransportError("invalid"); await state.enrollment.mcpRevokeGrant(id); },
      async webhooksList() { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.webhooksList(); },
      async webhookCreate(input) { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.webhookCreate(input); },
      async webhookUpdate(id, input) { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.webhookUpdate(id, input); },
      async webhookDelete(id) { if (!state.enrollment) throw new TransportError("invalid"); await state.enrollment.webhookDelete(id); },
      async webhookRevealSecret(id) { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.webhookRevealSecret(id); },
      async webhookRotateSecret(id) { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.webhookRotateSecret(id); },
      async webhookTest(id) { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.webhookTest(id); },
      async mcpAuthorization(id) { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.mcpAuthorization(id); },
      async mcpApproveAuthorization(id, scopes) { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.mcpApproveAuthorization(id, scopes); },
      async mcpDenyAuthorization(id) { if (!state.enrollment) throw new TransportError("invalid"); return state.enrollment.mcpDenyAuthorization(id); },
      async accountAccess() {
        return state.accountAccess?.status() ?? { kind: "temporarily_unavailable" };
      },
      sendDraft,
    },
    async boot(signal, onFatal) {
      resetSyncProgress();
      onRevoked = () => onFatal(new TransportError("revoked"));
      const modulePromise = loadBrowserCore();
      const core = new BrowserCore(() => modulePromise);
      const module = await modulePromise as EmscriptenCoreModule & { FS: EmscriptenFilesystem };
      const origins = await browserOrigins(signal);
      const controller = new BrowserDiagnosticsController({
        store: createIndexedDbDiagnosticsStore(),
        configuredIngestUrl: origins.diagnosticsIngestUrl,
        isHostedSession: () => origins.accountOrigin !== undefined && state.activeSession?.phase === "ready",
        mintGrant: grantSignal => {
          if (!state.publicTransport) throw new BrowserDiagnosticsError("diagnostics-auto-share", "Session is not ready.");
          return state.publicTransport.json<DiagnosticsGrantWireResponse>("/hosted/v1/diagnostics/grant", { method: "POST", body: { project: "peppy" }, signal: grantSignal, includeMutationProtocolHeader: false });
        },
      });
      diagnostics = controller;
      const session = await BrowserSession.boot({ origin: origins.logicalOrigin, core, filesystem: module.FS, checkpoint: new IndexedDbCheckpointStore(OWNER_NAME), rememberedUnlock: browserRememberedUnlock(origins.fetchBase), liveTeardown: () => state.typingController?.stop() ?? Promise.resolve(), onFatal });
      state.activeSession = session;
      if (session.phase === "ready" && origins.accountOrigin !== undefined) void controller.hydrate().catch(() => undefined);
      else if (session.phase === "ready") await controller.wipeOnLifecycleEnd().catch(() => undefined);
      state.enrollmentAbort = new AbortController();
      state.enrollment = new BrowserEnrollment(session.enrollmentCore(), session, origins.logicalOrigin, undefined, origins.fetchBase, state.enrollmentAbort.signal, origins.accountOrigin === undefined ? "community" : "hosted");
      state.publicTransport = new OriginTransport({ origin: self.location.origin, deviceToken: () => session.tokenForTransport() });
      state.typingController = new TypingController({
        core: { invoke: (command, args) => session.query(command, args) },
        clock: () => ({ wallMs: Date.now(), monoMs: Math.floor(performance.now()) }),
        publish: signal => { diagnostics?.record(WEB_DIAGNOSTIC_EVENTS.LIVE_TYPING); for (const listener of typingListeners) listener(signal); },
        onDiagnostic: (event, fields) => diagnostics?.record(event, fields),
        onError: error => onFatal(error instanceof Error ? error : new Error("typing failure")),
        supervisor: callbacks => new LiveSupervisor({
          transport: state.publicTransport!,
          origin: self.location.origin,
          socket: (url, protocol) => new WebSocket(url, protocol),
          onDiagnostic: (reason, fields) => diagnostics?.record(WEB_DIAGNOSTIC_EVENTS.LIVE_SOCKET, [
            [WEB_DIAGNOSTIC_FIELDS.REASON, reason],
            ...(fields?.attempt === undefined ? [] : [[WEB_DIAGNOSTIC_FIELDS.ATTEMPT, fields.attempt] as const]),
            ...(fields?.delay_ms === undefined ? [] : [[WEB_DIAGNOSTIC_FIELDS.DELAY_MS, fields.delay_ms] as const]),
          ]),
          ...callbacks,
        }),
      });
      state.retentionGeneration += 1;
      state.retentionAbort = new AbortController();
      state.retention = new AttachmentRetentionDriver(session, { retention: (request, signal) => state.publicTransport!.retention(request, signal) });
      state.retentionStatus = new AttachmentRetentionStatusFacade(session, { retention: (request, signal) => state.publicTransport!.retention(request, signal) }, () => state.retentionGeneration, () => state.retentionAbort!.signal);
      state.accountAccess = new AccountAccessDriver(session, { retention: (request, signal) => state.publicTransport!.retention(request, signal) }, () => [origins.logicalOrigin, origins.accountOrigin].filter((origin): origin is string => origin !== undefined), () => state.retentionGeneration, () => state.retentionAbort!.signal);
      state.scheduler = new BrowserScheduler(
        session,
        state.publicTransport,
        {
          media: { readCiphertext: (file, expectedBytes, signal) => session.readCiphertext(file, expectedBytes, signal), stageDownload: (bytes, signal) => session.stageDownload(bytes, signal), cleanupStagedDownload: source => session.cleanupStagedDownload(source) },
          rotateEpoch: (profile, header, passphrase) => session.rotate(profile, header, passphrase),
          onEpochUnlocked: () => { void state.typingController?.refreshContext().catch(error => onFatal(error instanceof Error ? error : new Error("typing failure"))); },
          onPollSettled: status => {
            if (status.connection === "revoked") {
              state.polling = false;
              state.networkActive = false;
              onRevoked?.();
            } else {
              void state.typingController?.refreshContext().catch(error => onFatal(error instanceof Error ? error : new Error("typing failure")));
            }
          },
          onProgress: progress => {
            const pollMutated = currentSchedulerMutationAttempts() !== state.activePollStartMutations
              || currentSessionGeneration() !== state.activePollStartGeneration;
            const progressChanged = !sameSyncProgress(state.syncProgress, progress);
            if (!progressChanged && !pollMutated && !state.replayPageInFlight) return;
            const nextInFlight = progress.phase === "receiving";
            const changed = progressChanged || state.replayPageInFlight !== nextInFlight;
            state.syncProgress = progress;
            state.replayPageInFlight = nextInFlight;
            if (changed && progress.phase !== "current") {
              state.lastNotifiedPollState = observablePollState();
              notifyChanges();
            }
          },
          retention: state.retention,
        },
      );

      return session;
    },
    diagnostics: () => diagnostics,
    legacySettings: new IndexedDbNotificationSettings(`${OWNER_NAME}-presentation`),
    publisher: {
      origin: self.location.origin,
      postPublicCopy: (path, bytes, request) => {
        if (!state.publicTransport) throw { code: "unavailable" };
        return state.publicTransport.postPublicCopy(path, bytes, request);
      },
    },
  };
}

function sameSyncProgress(left: SchedulerSyncProgress | undefined, right: SchedulerSyncProgress | undefined): boolean {
  if (left === right) return true;
  if (!left || !right) return false;
  return left.phase === right.phase
    && left.receivedThrough === right.receivedThrough
    && left.processedThrough === right.processedThrough
    && left.targetHighWater === right.targetHighWater
    && left.snapshotReceived === right.snapshotReceived
    && left.snapshotExpected === right.snapshotExpected
    && left.snapshotRemaining === right.snapshotRemaining;
}
