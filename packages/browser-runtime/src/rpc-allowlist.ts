import { CheckpointError } from "./checkpoint.js";
import { CoreRejectedError, type CoreResult } from "./core.js";
import { BrowserSession, BrowserSessionError, type BrowserSessionPhase } from "./session.js";
import { isRecord, utf8ByteLength } from "./validation.js";
import { type BrowserUnlockResult } from "./remembered-unlock.js";
import { MCP_ENABLE_UNCONFIRMED_MESSAGE } from "./enrollment.js";
import { type SchedulerSyncProgress } from "./scheduler.js";
import { TransportError } from "./transport.js";
import { CoreNotificationSettings, DEFAULT_NOTIFICATION_PREFERENCES, notificationPreferences, type BannerContext, type NotificationPreferences, type NotificationSettings } from "./presentation.js";
import { publishAttachment, type PublicCopyTransport } from "./publication.js";
import { type TypingSignal } from "./typing-controller.js";
import { DraftTransport } from "./drafts.js";
import type { McpScope, WebhookEvent, WebhookFilterEntry, WebhookFilterMode, WebhookInput } from "@peppy/generated/mcp";


const MAX_RPC_BYTES = 1024 * 1024;
const MAX_CONTACT_ADDRESSES = 500;
const MAX_PREVIEWS_PER_SNAPSHOT = 32;
const MAX_PREVIEWS_PER_HISTORY_PAGE = 12;
const MAX_ATTACHMENT_RETENTION_STATES_PER_PROJECTION = 100;
const MAX_INLINE_MEDIA_BYTES = 32 * 1024 * 1024;
const MAX_MEDIA_SYNC_ATTACHMENTS = 32;
const MAX_WEBHOOK_INPUT_BYTES = 64 * 1024;
const MAX_WEBHOOK_FILTER_ENTRIES = 50;
const MAX_WEBHOOK_URL_BYTES = 2048;
const MAX_WEBHOOK_NAME_BYTES = 320;
const MAX_WEBHOOK_ADDRESS_BYTES = 64;
const MAX_WEBHOOK_FIELD_BYTES = 128;
const WEBHOOK_INPUT_KEYS = ["name", "url", "events", "filterMode", "filter", "paused"];
const WEBHOOK_FILTER_ENTRY_KEYS = ["address", "label", "contactId", "bookId"];
const WEBHOOK_EVENTS: readonly WebhookEvent[] = ["message.received"];
const WEBHOOK_FILTER_MODES: readonly WebhookFilterMode[] = ["all", "only", "except"];

export const RECOVERY_CLEAR_ERROR: RpcError = { code: "recovery-clear-failed", message: "Browser recovery could not be forgotten." };

export type RpcError = { code: string; message: string; conversationId?: string; currentRevision?: string; draftId?: string; submittedRevision?: string };
export type RpcResponse = { id: number; ok: true; value: unknown } | { id: number; ok: false; error: RpcError };
export type RpcRequest = { id: number; command: string; args: Record<string, unknown> };
export type BrowserDispatchContext = { sessionScopeId?: string; onContactEditExpiry?: (expiry: number) => void; onFault?: (error: unknown) => void };
export type WorkerMessage = RpcRequest | { event: "changed" } | { event: "ready"; version: 1 } | { event: "stopped"; reason: string } | { event: "banner"; candidate: Record<string, unknown> } | { event: "typing"; signal: TypingSignal };

export interface BrowserPort {
  postMessage(message: WorkerMessage | RpcResponse): void;
  start?(): void;
  close(): void;
  onmessage: ((event: MessageEvent<unknown>) => void) | null;
}


export interface HostSession {
  readonly phase: BrowserSessionPhase;
  readonly visibleGeneration?: number;
  query(command: string, args: Record<string, unknown>): Promise<CoreResult>;
  mutate(command: string, args: Record<string, unknown>): Promise<CoreResult>;
  unlock(passphrase: string, signal?: AbortSignal, options?: { remember?: boolean }): Promise<void>;
  getRememberOutcome?(): Promise<BrowserUnlockResult>;
  cancelRememberOutcome?(): void;
  enroll(metadata: unknown, deviceToken: string, passphrase: string): Promise<void>;
  clearRememberedUnlock?(): Promise<void>;
  shutdown(): void | Promise<void>;
  drain?(): Promise<void>;
  tokenForTransport?(): string;
  stageInput?(bytes: Uint8Array): Promise<string>;
  readWorkerOutput?(id: string, expectedBytes: number): Promise<Uint8Array>;
  exportAttachment?(id: string): Promise<Record<string, unknown> & { bytes: Uint8Array }>;
  openMediaAttachment?(id: string, maxBytes: number): Promise<Record<string, unknown> & { bytes: Uint8Array }>;
  prepareAttachment?(bytes: Uint8Array, displayName: string, mediaType: string): Promise<CoreResult>;
  publicImage?(id: string): Promise<Record<string, unknown> & { bytes: Uint8Array; name: string }>;
  previewAttachment?(id: string): Promise<string | undefined>;
  cleanupStagedDownload?(source: string): Promise<void>;
  readonly generation?: number;
}

const REMEMBER_OUTCOME_TIMEOUT_MS = 5_000;

export async function rememberOutcome(session: HostSession, requested: boolean): Promise<BrowserUnlockResult> {
  if (!requested) return { remember: "skipped" };
  let timer: ReturnType<typeof setTimeout> | undefined;
  const unavailable: BrowserUnlockResult = { remember: "failed" };
  try {
    const result = session.getRememberOutcome?.() ?? Promise.resolve(unavailable);
    const value = await Promise.race([
      result,
      new Promise<BrowserUnlockResult>(resolve => { timer = setTimeout(() => {
        session.cancelRememberOutcome?.();
        if (session.cancelRememberOutcome) void result.then(resolve, () => resolve(unavailable));
        else resolve(unavailable);
      }, REMEMBER_OUTCOME_TIMEOUT_MS); }),
    ]);
    if (value?.remember === "saved") return { remember: "saved" };
    return unavailable;
  } catch {
    return unavailable;
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

export type LegacyNotificationSettings = {
  claimForVault(vaultId: string): Promise<NotificationPreferences | undefined>;
  clear(): Promise<void>;
};

type Invocation = { coreCommand: string; mutation: boolean };

/** Rejection codes the renderer may see; any other core or server code is reported as `unavailable`. */
export const BROWSER_ERROR_CODES: ReadonlySet<string> = new Set([
  "wrong-passphrase", "invalid-profile", "hosted-session-required", "revoked", "offline", "operation_not_permitted", "device_not_eligible", "stale_device_epoch", "admission_key_unavailable", "promotion_limited",
  "diagnostics-storage", "diagnostics-upload", "diagnostics-auto-share", "diagnostics-revocation-unpersisted",
  "already-open", "attachment-invalid", "attachment-local", "busy", "core", "database-key-mismatch", "gateway-offline", "gateway-unavailable", "gateway-unsupported", "gateways-unknown", "group-route-not-owner", "invalid-request", "locked", "not-found", "request-too-large", "stale-draft", "draft-moved", "draft-not-discardable", "recipientless-draft-exists", "draft-merge-overflow", "unknown-command", "unlock-failed", "update-in-progress", "invalid-contact-edit", "contact-book-read-only", "contact-book-deleted", "contact-book-not-deletable", "contact-field-read-only", "contact-photo-invalid", "identity-exists", "identity-unavailable", "epoch-mismatch", "invalid-rotation", "unavailable", "invalid-draft", "invalid-route", "invalid-recipient", "invalid-attachment", "empty-message", "message-too-long", "already-sent-again", "route-unavailable", "attachments-unavailable", "mms-unsupported", "mms-too-many-recipients", "mms-too-large", "media-pending", "public-copy-unsupported", "public-copy-too-large", "host-state", "device-revoked", "unsupported", "http-401", "http-403", "invalid_setup_token", "instance_already_claimed", "setup_window_closed",
]);

/** Renderer command table; exported so the bridge allowlist test can check it against the bridge's calls. */
export const INVOCATIONS: Readonly<Record<string, Invocation>> = {
  load_state: { coreCommand: "snapshot", mutation: false },
  load_history: { coreCommand: "load_history", mutation: false },
  save_draft: { coreCommand: "save_draft", mutation: true },
  send_draft: { coreCommand: "send_draft", mutation: true },
  send_again: { coreCommand: "send_again", mutation: true },
  discard_draft: { coreCommand: "discard_draft", mutation: true },
  begin_compose_intent: { coreCommand: "begin_compose_intent", mutation: true },
  end_compose_intent: { coreCommand: "end_compose_intent", mutation: true },
  request_group_member_change: { coreCommand: "request_group_member_change", mutation: true },
  dismiss_group_member_change: { coreCommand: "dismiss_group_member_change", mutation: true },
  request_group_name_change: { coreCommand: "request_group_name_change", mutation: true },
  dismiss_group_name_change: { coreCommand: "dismiss_group_name_change", mutation: true },
  resolve_draft_conflict: { coreCommand: "resolve_draft_conflict", mutation: true },
  acknowledge_draft_notice: { coreCommand: "acknowledge_draft_notice", mutation: true },
  mark_seen: { coreCommand: "mark_seen", mutation: true },
  unread_message_batches: { coreCommand: "unread_message_batches", mutation: false },
  mark_read_batch: { coreCommand: "mark_read_batch", mutation: true },
  evict_attachment_ciphertext: { coreCommand: "evict_attachment_ciphertext", mutation: true },
  dismiss_notifications: { coreCommand: "dismiss_notifications", mutation: true },
  set_app_muted: { coreCommand: "set_app_muted", mutation: true },
  set_conversation_pinned: { coreCommand: "set_conversation_pinned", mutation: true },
  set_conversation_nickname: { coreCommand: "set_conversation_nickname", mutation: true },
  request_sender_unblock: { coreCommand: "request_sender_unblock", mutation: true },
  set_conversation_folder: { coreCommand: "set_conversation_folder", mutation: true },
  set_conversation_tone: { coreCommand: "set_conversation_tone", mutation: true },
  mark_notifications_seen: { coreCommand: "mark_notifications_seen", mutation: true },
  set_notification_preferences: { coreCommand: "set_notification_preferences", mutation: true },
  list_contact_books: { coreCommand: "list_contact_books", mutation: false },
  forget_contact_book: { coreCommand: "forget_contact_book", mutation: true },
  delete_contact_book: { coreCommand: "delete_contact_book", mutation: true },
  set_contact_book_lookup: { coreCommand: "set_contact_book_lookup", mutation: true },
  list_contact_name_candidates: { coreCommand: "list_contact_name_candidates", mutation: false },
  set_contact_name_pin: { coreCommand: "set_contact_name_pin", mutation: true },
  clear_contact_name_pin: { coreCommand: "clear_contact_name_pin", mutation: true },
  list_contacts: { coreCommand: "list_contacts", mutation: false },
  list_contacts_page: { coreCommand: "list_contacts_page", mutation: false },
  submit_contact_edit: { coreCommand: "submit_contact_edit", mutation: true },
  list_contact_edits: { coreCommand: "list_contact_edits", mutation: false },
  search_contact_recipients: { coreCommand: "search_contact_recipients", mutation: false },
  request_contact_repair: { coreCommand: "request_contact_repair", mutation: true },
  request_contact_sync: { coreCommand: "request_contact_sync", mutation: true },
  get_contact_sync_request: { coreCommand: "get_contact_sync_request", mutation: false },
  list_restorable_contacts: { coreCommand: "list_restorable_contacts", mutation: false },
  restore_contact: { coreCommand: "restore_contact", mutation: true },
  contact_snapshot: { coreCommand: "contact_snapshot", mutation: false },
  search_local: { coreCommand: "search_local", mutation: false },
  advance_search_index: { coreCommand: "advance_search_index", mutation: true },
  load_message_window: { coreCommand: "load_message_window", mutation: false },
  retry_rcs_media_download: { coreCommand: "retry_rcs_media_download", mutation: true },
  media_sync_request: { coreCommand: "media_sync_request", mutation: true },
  react_to_message: { coreCommand: "react_to_message", mutation: true },
  dismiss_reaction_request: { coreCommand: "dismiss_reaction_request", mutation: true },
};

export const HISTORY_COMMANDS = new Set(["get_history_search", "start_history_search", "cancel_history_search"]);

const NATIVE_ONLY = new Set([
  "configure_server", "get_app_lock_status", "retry_app_lock_check", "set_app_lock", "unlock_app", "pick_attachments",
  "open_composer", "set_start_at_login", "popout_conversation", "hide_head",
  "close_composer", "close_head_panel", "window", "request_notification_permission", "open_notification_settings", "set_notification_context",
  "subscribe_lifecycle", "subscribe_lifecycle_finished", "acknowledge_lifecycle", "hosted_account",
  "hosted_sign_in", "hosted_sign_out", "hosted_open_billing", "hosted_provision",
]);

export const ENROLLMENT_MUTATIONS = new Set([
  "enrollment_create_owner",
  "enrollment_sign_in",
  "enrollment_set_hosted_csrf",
  "enrollment_connect_shared_secret",
  "enrollment_add_phone",
  "enrollment_connect_computer",
  "enrollment_confirm_computer",
  "enrollment_cancel_computer",
  "enrollment_approve",
  "enrollment_promote_owner",
  "enrollment_cancel",
  "enrollment_sign_out",
  "enrollment_revoke_device",
  "enrollment_begin_vault_request",
  "enrollment_create_vault",
  "enrollment_revoke_invite",
  "enrollment_approve_vault_request",
  "enrollment_deny_vault_request",
]);

export const ENROLLMENT_ACTIVATIONS = new Set([
  "enrollment_create_owner",
  "enrollment_connect_shared_secret",
  "enrollment_create_vault",
  "enrollment_confirm_computer",
]);

function isReadyEnrollmentView(value: unknown): boolean {
  return isRecord(value) && (value as Record<string, unknown>).stage === "ready";
}

export function isActivationView(command: string, value: unknown): boolean {
  return isReadyEnrollmentView(value)
    || command === "enrollment_confirm_computer"
      && typeof value === "object"
      && value !== null
      && !Array.isArray(value)
      && (value as Record<string, unknown>).stage === "computer_connected";
}

export function fatalDiagnostic(error: Error): "checkpoint-conflict" | "checkpoint-invalid" | "storage-unavailable" | "core-runtime-failure" {
  if (error instanceof CheckpointError) {
    if (error.code === "storage-conflict") return "checkpoint-conflict";
    if (error.code === "invalid-checkpoint") return "checkpoint-invalid";
    return "storage-unavailable";
  }
  // BrowserCore deliberately normalizes malformed ABI, poison, and WASM traps to BrowserCoreError.
  return "core-runtime-failure";
}

function safeSnapshot(phase: BrowserSessionPhase): Record<string, unknown> {
  return {
    version: "1", mode: "browser", connection: { state: "offline" },
    encryption: { state: phase === "unenrolled" ? "preview" : "locked" }, gateways: [], conversations: [],
    head: { enabled: false, capability: "unsupported" }, pendingCount: 0, quarantineCount: 0,
    notifications: [], appFilters: [], notificationPreferences: { messageBanners: true, mirroredBanners: true, preview: "full", muteWithHeads: true },
  };
}

export function errorFor(error: unknown): RpcError {
  if (typeof error === "object" && error !== null && (error as { code?: unknown }).code === "draft-not-synced") {
    return { code: "draft-not-synced", message: "This draft could not be synced. Try sending again.", ...errorDetails(error) };
  }
  if (typeof error === "object" && error !== null && (error as { code?: unknown }).code === "draft-send-unconfirmed") {
    const submittedRevision = error instanceof UnconfirmedDraftSend ? error.submittedRevision : undefined;
    return { code: "draft-send-unconfirmed", message: "The earlier send has not been confirmed.", ...errorDetails(error), ...(submittedRevision && safeRevision(submittedRevision) && submittedRevision !== "0" ? { submittedRevision } : {}) };
  }
  if (typeof error === "object" && error !== null && (error as { code?: unknown }).code === "draft-cleared-by-send") {
    const { currentRevision } = errorDetails(error);
    return { code: "draft-cleared-by-send", message: "Browser operation failed.", ...(currentRevision === undefined ? {} : { currentRevision }) };
  }
  if (typeof error === "object" && error !== null && ["draft-review-required", "draft-sync-offline", "draft-revision-not-head", "draft-earlier-send-unconfirmed"].includes((error as { code?: string }).code ?? "")) {
    return { code: (error as { code: string }).code, message: "Browser operation failed.", ...errorDetails(error) };
  }
  if (typeof error === "object" && error !== null && typeof (error as { code?: unknown }).code === "string") {
    const code = (error as { code: string }).code;
    const terminalMessages: Record<string, string> = {
      draft_already_sent: "This draft was already sent from another device.",
      draft_discarded: "This draft was discarded on another device.",
      draft_expired: "This draft expired on another device.",
      draft_revision_not_head: "A newer draft version exists on another device.",
      draft_sent: "This draft was already sent from another device.",
    };
    if (terminalMessages[code]) return { code, message: terminalMessages[code], ...errorDetails(error) };
  }
  if (error instanceof TransportError) {
    return { code: error.kind === "offline" ? "offline" : "unavailable", message: "Browser operation failed." };
  }
  if (error instanceof BrowserSessionError) return { code: error.code, message: "Browser session is not ready." };
  if (typeof error === "object" && error !== null && "code" in error && typeof error.code === "string") {
    const details = errorDetails(error);
    const code = BROWSER_ERROR_CODES.has(error.code) ? error.code : "unavailable";
    const message = error instanceof CoreRejectedError && code === "group-route-not-owner"
      ? error.details?.uiMessage ?? "Browser operation failed."
      : "Browser operation failed.";
    return { code, message, ...details };
  }
  return { code: "unavailable", message: "Browser operation failed." };
}

export function familyEnrollmentErrorFor(error: unknown): RpcError {
  if (typeof error === "object" && error !== null && typeof (error as { status?: unknown }).status === "number") {
    const { status, code } = error as { status: number; code?: unknown };
    if (code === "invite_limit" || code === "request_not_pending") return { code, message: "Browser operation failed." };
    if (status === 401 || status === 403) return { code: `http-${status}`, message: "Browser operation failed." };
  }
  return errorFor(error);
}

export function isFamilyEnrollmentCommand(command: string): boolean {
  return ["enrollment_create_invite", "enrollment_list_invites", "enrollment_revoke_invite", "enrollment_list_vault_requests", "enrollment_approve_vault_request", "enrollment_deny_vault_request"].includes(command);
}

export function mcpErrorFor(error: unknown): RpcError {
  if (isMcpCancellation(error)) return { code: "cancelled", message: "MCP status check was cancelled. Try again." };
  if (typeof error === "object" && error !== null && (error as { code?: unknown }).code === "mcp-enable-unconfirmed") {
    return { code: "mcp-enable-unconfirmed", message: error instanceof Error ? error.message : MCP_ENABLE_UNCONFIRMED_MESSAGE };
  }
  if (error instanceof Error && error.message === "enrollment-timeout") return { code: "timeout", message: "MCP status check timed out. Try again." };
  if (error instanceof Error && error.message === "session-expired") return { code: "session-expired", message: "Your sign-in session expired. Sign in again." };
  const httpError = mcpHttpError(error);
  if (httpError) return httpError;
  if (error instanceof TypeError) return { code: "network", message: "Peppy could not connect to the MCP server. Try again." };
  if (error instanceof Error && isMcpLocalCode(error.message)) return { code: error.message, message: "The MCP operation could not be completed. Try again." };
  return errorFor(error);
}

function isMcpLocalCode(value: string): value is "owner_required" | "mcp-response" | "enrollment-state" {
  return value === "owner_required" || value === "mcp-response" || value === "enrollment-state";
}

function isMcpCancellation(error: unknown): boolean {
  return error instanceof Error && (error.name === "AbortError" || error.message === "enrollment-cancelled");
}

function mcpHttpError(error: unknown): RpcError | undefined {
  if (typeof error !== "object" || error === null || !("status" in error) || typeof error.status !== "number" || !Number.isInteger(error.status)) return undefined;
  const status = error.status;
  if (status < 100 || status > 599) return undefined;
  const code = "code" in error && isMcpServerCode(error.code) ? error.code : `http-${status}`;
  return { code, message: "The MCP server could not complete the request. Try again." };
}

function isMcpServerCode(value: unknown): value is string {
  return typeof value === "string" && /^[a-z][a-z0-9_-]{0,63}$/.test(value);
}

export function deviceManagementError(error: unknown): RpcError {
  if (error instanceof TransportError) {
    if (error.kind === "revoked") {
      return { code: "invalid_bearer", message: "The server rejected this device credential." };
    }
    if (error.kind === "status" && error.code && ["owner_required", "last_active_owner", "device_already_revoked", "device_not_found", "invalid_bearer", "invalid_device_name", "operation_not_permitted"].includes(error.code)) {
      return { code: error.code, message: "The server rejected the device request." };
    }
  }
  return errorFor(error);
}

export function shouldForgetRememberedUnlock(error: unknown, request: RpcRequest, currentDeviceId: string | undefined): boolean {
  if (!(error instanceof TransportError)) return false;
  if (error.kind === "revoked" || error.code === "invalid_bearer") return true;
  return error.code === "device_not_found" && request.command === "revoke_device" && request.args.deviceId === currentDeviceId;
}

function errorDetails(error: object): Pick<RpcError, "conversationId" | "currentRevision" | "draftId"> {
  const details = "details" in error && typeof error.details === "object" && error.details !== null ? error.details : undefined;
  if (!details) return {};
  const values = details as Record<string, unknown>;
  return {
    ...(safeErrorId(values.conversationId) ? { conversationId: values.conversationId } : {}),
    ...(safeRevision(values.currentRevision) ? { currentRevision: values.currentRevision } : {}),
    ...(safeErrorId(values.draftId) ? { draftId: values.draftId } : {}),
  };
}

function safeErrorId(value: unknown): value is string {
  return typeof value === "string" && /^[A-Za-z0-9_-]{1,128}$/.test(value);
}

function safeRevision(value: unknown): value is string {
  return typeof value === "string" && /^(0|[1-9][0-9]{0,19})$/.test(value) && BigInt(value) <= 18_446_744_073_709_551_615n;
}

export function canonicalUuid(value: unknown): string | undefined {
  if (typeof value !== "string" || !/^[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(value)) return undefined;
  return value === "00000000-0000-0000-0000-000000000000" ? undefined : value;
}

export function historyAttemptId(value: unknown): string | undefined {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return undefined;
  return canonicalUuid((value as Record<string, unknown>).attemptId);
}

export function requestId(value: unknown): number {
  return typeof value === "object" && value !== null && Number.isSafeInteger((value as { id?: unknown }).id) ? (value as { id: number }).id : -1;
}

export function validRequest(value: unknown): value is RpcRequest {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const request = value as Partial<RpcRequest>;
  if (!Number.isSafeInteger(request.id) || typeof request.command !== "string" || request.command.length === 0 || request.command.length > 128 ||
    typeof request.args !== "object" || request.args === null || Array.isArray(request.args)) return false;
  if (!Object.prototype.hasOwnProperty.call(request, "id") || !Object.prototype.hasOwnProperty.call(request, "command") || !Object.prototype.hasOwnProperty.call(request, "args")) return false;
  try { return new TextEncoder().encode(JSON.stringify(value)).byteLength <= MAX_RPC_BYTES; } catch { return false; }
}

export function secretString(args: Record<string, unknown>, key: string): string | undefined {
  const value = args[key];
  return typeof value === "string" && value.length > 0 && value.length <= 64 * 1024 ? value : undefined;
}

/** Commands whose renderer arguments are one `input` object that the core receives unwrapped. */
const INPUT_WRAPPED_COMMANDS: ReadonlySet<string> = new Set([
  "save_draft", "send_draft", "discard_draft", "begin_compose_intent", "end_compose_intent", "request_group_member_change", "request_group_name_change", "submit_contact_edit",
]);

/** Commands whose successful result is a draft view that is previewed and records a draft-sync save. */
export const DRAFT_SAVE_COMMANDS: ReadonlySet<string> = new Set(["save_draft", "begin_compose_intent", "end_compose_intent"]);

function coreArgs(command: string, args: Record<string, unknown>): Record<string, unknown> {
  const wrapper = INPUT_WRAPPED_COMMANDS.has(command) ? "input"
    : command === "set_notification_preferences" ? "preferences" : undefined;
  if (command === "media_sync_request") return { attachmentIds: mediaSyncAttachmentIds(args) };
  if (command === "react_to_message") return reactionArgs(args);
  if (command === "dismiss_reaction_request" || command === "dismiss_group_member_change" || command === "dismiss_group_name_change") return { requestId: boundedString(args.requestId, 128) };
  if (command === "set_conversation_nickname") return { conversationId: boundedString(args.conversationId, 128), nickname: nullableBoundedString(args.nickname, 1024) };
  if (!wrapper) return args;
  const value = args[wrapper];
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw { code: "invalid-request" };
  if (command === "send_draft") draftReplyTo(value as Record<string, unknown>);
  return value as Record<string, unknown>;
}

/** The optional reply target is a message ID string; any other type is refused before core sees it. */
function draftReplyTo(input: Record<string, unknown>): void {
  if (input.replyTo !== undefined && typeof input.replyTo !== "string") throw { code: "invalid-request" };
}

/** A reaction carries one message ID and either one emoji or null (remove). Core validates the emoji. */
function reactionArgs(args: Record<string, unknown>): Record<string, unknown> {
  return { messageId: boundedString(args.messageId, 128), emoji: nullableBoundedString(args.emoji, 64) };
}

function mediaSyncAttachmentIds(args: Record<string, unknown>): string[] {
  const attachmentIds = args.attachmentIds;
  if (!Array.isArray(attachmentIds) || attachmentIds.length < 1 || attachmentIds.length > MAX_MEDIA_SYNC_ATTACHMENTS || attachmentIds.some(id => typeof id !== "string" || !/^[0-9a-f-]{36}$/.test(id))) throw { code: "invalid-request" };
  return attachmentIds;
}

/** Dispatches a renderer request without exposing a generic Rust command or worker-private APIs. */
export type MediaLeases = {
  acquire(id: string): boolean;
  release(id: string): boolean;
};

export async function dispatchBrowserRpc(session: HostSession, request: unknown, legacySettings?: LegacyNotificationSettings, publisher?: PublicCopyTransport & { origin: string }, mediaLeases?: MediaLeases, syncProgress?: SchedulerSyncProgress, context?: BrowserDispatchContext): Promise<RpcResponse> {
  if (!validRequest(request)) return { id: requestId(request), ok: false, error: { code: "invalid-request", message: "The request is invalid." } };
  return dispatchValidatedBrowserRpc(session, request, legacySettings, publisher, mediaLeases, syncProgress, context);
}

function rendererContactSnapshot(contacts: Record<string, unknown>, context?: BrowserDispatchContext): Record<string, unknown> {
  const { nextContactEditExpiryMs, ...rendererContacts } = contacts;
  if (Number.isSafeInteger(nextContactEditExpiryMs)) context?.onContactEditExpiry?.(nextContactEditExpiryMs as number);
  return rendererContacts;
}

export async function dispatchValidatedBrowserRpc(session: HostSession, request: RpcRequest, legacySettings?: LegacyNotificationSettings, publisher?: PublicCopyTransport & { origin: string }, mediaLeases?: MediaLeases, syncProgress?: SchedulerSyncProgress, context?: BrowserDispatchContext): Promise<RpcResponse> {
  const { id, command, args } = request;
  try {
    if (command === "load_state" && session.phase !== "ready") return { id, ok: true, value: safeSnapshot(session.phase) };
    if (command === "load_history" && session.phase !== "ready") throw { code: "locked" };
    if (command === "load_state") {
      if (args.metadataOnly !== undefined && typeof args.metadataOnly !== "boolean") throw { code: "invalid-request" };
      if (args.conversationOnly !== undefined && typeof args.conversationOnly !== "boolean") throw { code: "invalid-request" };
      if (legacySettings) await adoptLegacyPreferences(session, legacySettings).catch(() => undefined);
      const { conversationOnly: rawConversationOnly, ...restArgs } = args;
      const conversationOnly = rawConversationOnly === true;
      const snapshotArgs = conversationOnly ? { ...restArgs, conversationOnly: true } : restArgs;
      const snapshot = await session.query("snapshot", snapshotArgs);
      if (typeof snapshot !== "object" || snapshot === null || Array.isArray(snapshot)) throw { code: "invalid-request" };
      const metadataOnly = args.metadataOnly === true;
      const contacts = await session.query("contact_snapshot", {
        addresses: contactAddresses(snapshot as Record<string, unknown>, conversationOnly),
        ...(conversationOnly ? { conversationOnly: true } : {}),
      });
      if (typeof contacts !== "object" || contacts === null || Array.isArray(contacts)) throw { code: "invalid-request" };
      const rendererContacts = rendererContactSnapshot(contacts as Record<string, unknown>, context);
      const enriched = metadataOnly
        ? { ...(snapshot as Record<string, unknown>), draft: await addDraftPreviews(session, (snapshot as Record<string, unknown>).draft, { remaining: MAX_PREVIEWS_PER_SNAPSHOT }) }
        : await addVisiblePreviews(session, snapshot as Record<string, unknown>, MAX_PREVIEWS_PER_SNAPSHOT);
      return { id, ok: true, value: { ...enriched, ...rendererContacts, ...(syncProgress ? { syncProgress } : {}), ...(context?.sessionScopeId ? { sessionScopeId: context.sessionScopeId } : {}) } };
    }
    if (command === "load_history" || command === "load_message_window") {
      const page = await session.query(command, args);
      if (typeof page !== "object" || page === null || Array.isArray(page)) throw { code: "invalid-request" };
      return { id, ok: true, value: await addHistoryPreviews(session, page as Record<string, unknown>) };
    }
    if (command === "unlock") {
      const passphrase = secretString(args, "passphrase");
      if (!passphrase) throw { code: "invalid-request" };
      await session.unlock(passphrase, undefined, { remember: args.remember === true });
      return { id, ok: true, value: undefined };
    }
    if (command === "prepare_attachment") return { id, ok: true, value: await addAttachmentPreview(session, await prepareAttachment(session, args)) };
    if (command === "attachment_retention_state") {
      const attachmentId = requiredId({ id: args.attachmentId });
      return { id, ok: true, value: await session.query("attachment_retention_state", { attachmentId }) };
    }
    if (command === "media_page") {
      const page = await session.query("media_page", mediaPageArgs(args));
      return { id, ok: true, value: await addMediaPagePreviews(session, page) };
    }
    if (command === "media_page_around") {
      const page = await session.query("media_page_around", mediaPageAroundArgs(args));
      return { id, ok: true, value: await addAroundPreviews(session, page) };
    }
    if (command === "media_page_newer") {
      const page = await session.query("media_page_newer", mediaPageArgs(args));
      return { id, ok: true, value: await addMediaPagePreviews(session, page) };
    }
    if (command === "open_media") {
      const value = await openMedia(session, args);
      if (value.state === "ready" && mediaLeases && !mediaLeases.acquire(requiredId(args))) {
        await session.mutate("release_attachment_ciphertext", { id: requiredId(args) });
      }
      return { id, ok: true, value };
    }
    if (command === "request_attachment_download") {
      return { id, ok: true, value: { demanded: await demandAttachmentIfNeeded(session, requiredId(args)) } };
    }
    if (command === "load_media") {
      await demandAttachmentIfNeeded(session, requiredId(args));
      const value = await openMedia(session, args);
      if (value.state === "ready" && mediaLeases && !mediaLeases.acquire(requiredId(args))) {
        await session.mutate("release_attachment_ciphertext", { id: requiredId(args) });
      }
      return { id, ok: true, value };
    }
    if (command === "close_media") {
      const attachmentId = requiredId(args);
      if (!mediaLeases || mediaLeases.release(attachmentId)) await session.mutate("release_attachment_ciphertext", { id: attachmentId });
      return { id, ok: true, value: undefined };
    }
    if (command === "export_attachment") return { id, ok: true, value: await exportAttachment(session, args) };
    if (command === "save_attachment") {
      const attachmentId = requiredId(args);
      try {
        return { id, ok: true, value: await exportAttachment(session, args) };
      } catch (error: unknown) {
        if (!isMediaPending(error)) throw error;
        await demandAttachmentIfNeeded(session, attachmentId);
        throw { code: "media-pending" };
      }
    }
    if (command === "retry_attachment") { await session.query("attachment_info", { id: requiredId(args) }); return { id, ok: true, value: undefined }; }
    if (command === "retry_snapshot_import") return { id, ok: true, value: undefined };
    if (command === "publish_attachment") {
      if (!publisher) throw { code: "unavailable" };
      const value = await publishAttachment(session, publisher, args);
      return { id, ok: true, value: { ...value, url: new URL(value.url, publisher.origin).toString() } };
    }
    if (command === "set_notification_context") return { id, ok: true, value: undefined };
    if (NATIVE_ONLY.has(command)) return { id, ok: false, error: { code: "unsupported", message: "This action is unavailable in the browser." } };
    const invocation = Object.prototype.hasOwnProperty.call(INVOCATIONS, command) ? INVOCATIONS[command] : undefined;
    if (!invocation) return { id, ok: false, error: { code: "invalid-request", message: "The request is invalid." } };
    const invocationArgs = coreArgs(command, args);
    if (command === "set_notification_preferences") {
      const preferences = notificationPreferences(invocationArgs);
      const value = await session.mutate(invocation.coreCommand, preferences);
      return { id, ok: true, value };
    }
    const value = invocation.mutation
      ? await session.mutate(invocation.coreCommand, invocationArgs)
      : await session.query(invocation.coreCommand, invocationArgs);
    if (command === "contact_snapshot" && isRecord(value)) {
      return { id, ok: true, value: rendererContactSnapshot(value as Record<string, unknown>, context) };
    }
    if (DRAFT_SAVE_COMMANDS.has(command)) {
      return { id, ok: true, value: await addDraftPreviews(session, value, { remaining: MAX_PREVIEWS_PER_SNAPSHOT }) };
    }
    return { id, ok: true, value };
  } catch (error: unknown) {
    context?.onFault?.(error);
    return { id, ok: false, error: errorFor(error) };
  }
}

/** Owner sessions whose origin-local legacy flags are settled; a failed claim or clear stays retryable. */
const settledLegacyMigrations = new WeakSet<HostSession>();

async function adoptLegacyPreferences(session: HostSession, legacy: LegacyNotificationSettings): Promise<boolean> {
  if (settledLegacyMigrations.has(session)) return false;
  const identity = object(await session.query("_worker_identity_metadata", {}));
  const vaultId = canonicalUuid(identity.vaultId);
  if (!vaultId) throw { code: "unavailable" };
  const preferences = await legacy.claimForVault(vaultId);
  if (!preferences) {
    settledLegacyMigrations.add(session);
    return false;
  }
  const adopted = sameNotificationPreferences(preferences, DEFAULT_NOTIFICATION_PREFERENCES)
    ? false
    : await adoptClaimedPreferences(session, preferences);
  try {
    await legacy.clear();
    settledLegacyMigrations.add(session);
  } catch {
    // The claim is retried on the next pass; the synced value is never overwritten.
  }
  return adopted;
}

async function adoptClaimedPreferences(session: HostSession, preferences: NotificationPreferences): Promise<boolean> {
  const hasVaultValue = async (): Promise<boolean> => (await session.query("notification_preferences", {})) != null;
  if (await hasVaultValue()) return false;
  const result = await session.mutate("adopt_legacy_notification_preferences", preferences) as { adopted?: boolean } | undefined;
  const adopted = result?.adopted === true;
  if (!adopted && !(await hasVaultValue())) throw { code: "unavailable" };
  return adopted;
}

function sameNotificationPreferences(left: NotificationPreferences, right: NotificationPreferences): boolean {
  return left.messageBanners === right.messageBanners && left.mirroredBanners === right.mirroredBanners
    && left.preview === right.preview && left.showSource === right.showSource && left.muteWithHeads === right.muteWithHeads;
}

export class MigratingCoreNotificationSettings implements NotificationSettings {
  private migration?: Promise<boolean>;

  public constructor(
    private readonly session: HostSession,
    private readonly legacy?: LegacyNotificationSettings,
    private readonly onAdopted?: () => void,
  ) {}

  public async load(): Promise<NotificationPreferences | undefined> {
    if (this.legacy) {
      this.migration ??= adoptLegacyPreferences(this.session, this.legacy);
      try {
        if (await this.migration) this.onAdopted?.();
      } finally {
        this.migration = undefined;
      }
    }
    return new CoreNotificationSettings(this.session).load();
  }
}

function contactAddresses(snapshot: Record<string, unknown>, conversationOnly = false): Array<{ address: string; sourceDeviceId?: string }> {
  const addresses = new Map<string, { address: string; sourceDeviceId?: string }>();
  const add = (address: unknown, sourceDeviceId?: unknown) => {
    if (typeof address !== "string" || address.length === 0 || address.length > 512 || addresses.size >= MAX_CONTACT_ADDRESSES) return;
    const source = typeof sourceDeviceId === "string" && sourceDeviceId.length <= 512 ? sourceDeviceId : undefined;
    addresses.set(`${source ?? ""}\u0000${address}`, { address, ...(source ? { sourceDeviceId: source } : {}) });
  };
  if (Array.isArray(snapshot.conversations)) {
    for (const conversation of snapshot.conversations) {
      if (typeof conversation !== "object" || conversation === null || Array.isArray(conversation)) continue;
      const view = conversation as Record<string, unknown>;
      add(view.name);
      if (Array.isArray(view.participants)) view.participants.forEach(participant => add(participant));
    }
  }
  if (typeof snapshot.draft === "object" && snapshot.draft !== null && !Array.isArray(snapshot.draft)) {
    const draft = snapshot.draft as Record<string, unknown>;
    if (Array.isArray(draft.recipientIds)) draft.recipientIds.forEach(recipient => add(recipient, draft.gatewayId));
  }
  if (!conversationOnly && Array.isArray(snapshot.notifications)) {
    for (const notification of snapshot.notifications) {
      if (typeof notification !== "object" || notification === null || Array.isArray(notification)) continue;
      const value = notification as Record<string, unknown>;
      const target = typeof value.target === "object" && value.target !== null && !Array.isArray(value.target) ? value.target as Record<string, unknown> : undefined;
      add(value.title, target?.sourceDeviceId);
    }
  }
  return [...addresses.values()];
}

type PreviewBudget = { remaining: number };

async function addVisiblePreviews(session: HostSession, snapshot: Record<string, unknown>, limit: number): Promise<Record<string, unknown>> {
  const budget = { remaining: limit };
  const draft = await addDraftPreviews(session, snapshot.draft, budget);
  const enrichedSnapshot = draft === snapshot.draft ? snapshot : { ...snapshot, draft };
  if (!Array.isArray(snapshot.conversations)) return enrichedSnapshot;
  const activeId = typeof snapshot.activeConversationId === "string" ? snapshot.activeConversationId : undefined;
  const conversation = snapshot.conversations.find(value => typeof value === "object" && value !== null && (value as Record<string, unknown>).id === activeId);
  if (!conversation || typeof conversation !== "object" || conversation === null) return enrichedSnapshot;
  const view = conversation as Record<string, unknown>;
  if (!Array.isArray(view.messages)) return enrichedSnapshot;
  const messages = await addMessagePreviews(session, view.messages, budget);
  return { ...enrichedSnapshot, conversations: snapshot.conversations.map(value => value === conversation ? { ...view, messages } : value) };
}

async function addHistoryPreviews(session: HostSession, page: Record<string, unknown>): Promise<Record<string, unknown>> {
  if (!Array.isArray(page.messages)) return page;
  return { ...page, messages: await addMessagePreviews(session, page.messages, { remaining: MAX_PREVIEWS_PER_HISTORY_PAGE }) };
}

async function addDraftPreviews(session: HostSession, draft: unknown, budget: PreviewBudget): Promise<unknown> {
  const view = objectOrUndefined(draft);
  if (!view || !Array.isArray(view.attachments)) return draft;
  const attachments = await Promise.all(view.attachments.map(async attachment => {
    if (budget.remaining <= 0 || !previewableAttachment(attachment)) return attachment;
    budget.remaining -= 1;
    return addAttachmentPreview(session, attachment);
  }));
  return { ...view, attachments };
}

async function addMessagePreviews(session: HostSession, messages: unknown[], budget: PreviewBudget): Promise<unknown[]> {
  const enrichRetention = attachmentRetentionEnricher(session);
  const previewedMessages = await Promise.all(messages.map(async message => {
    if (typeof message !== "object" || message === null) return message;
    const messageView = message as Record<string, unknown>;
    if (!Array.isArray(messageView.attachments)) return message;
    const attachments = await Promise.all(messageView.attachments.map(async attachment => {
      const view = objectOrUndefined(attachment);
      if (!view) return attachment;
      const mediaMeta = objectOrUndefined(view.mediaMeta);
      const thumbnail = mediaMeta?.thumbnail;
      const previewTarget = previewableAttachment(thumbnail) ? thumbnail : attachment;
      const preview = budget.remaining > 0 && previewableAttachment(previewTarget);
      if (preview) budget.remaining -= 1;
      const enriched = await enrichRetention(attachment);
      if (!preview) return enriched;
      if (previewTarget === attachment) return addAttachmentPreview(session, enriched);
      const enrichedView = objectOrUndefined(enriched) ?? view;
      return { ...enrichedView, mediaMeta: { ...mediaMeta, thumbnail: await addAttachmentPreview(session, thumbnail) } };
    }));
    return { ...messageView, attachments };
  }));
  return previewedMessages;
}

function attachmentRetentionEnricher(session: HostSession): (attachment: unknown) => Promise<unknown> {
  let remaining = MAX_ATTACHMENT_RETENTION_STATES_PER_PROJECTION;
  const states = new Map<string, Promise<{ remoteState: "available" | "removed_by_storage_policy"; localAvailable: boolean } | undefined>>();
  return async attachment => {
    const view = objectOrUndefined(attachment);
    if (!view || typeof view.id !== "string" || !/^[0-9a-f-]{36}$/.test(view.id)) return attachment;
    let state = states.get(view.id);
    if (!state) {
      if (remaining === 0) return attachment;
      remaining -= 1;
      state = session.query("attachment_retention_state", { attachmentId: view.id })
        .then(attachmentRetentionProjection)
        .catch(() => undefined);
      states.set(view.id, state);
    }
    const projection = await state;
    return projection ? { ...view, ...projection } : attachment;
  };
}

function attachmentRetentionProjection(value: unknown): { remoteState: "available" | "removed_by_storage_policy"; localAvailable: boolean } | undefined {
  const state = objectOrUndefined(value);
  if (!state || (state.remote !== "available" && state.remote !== "removed_by_storage_policy") || typeof state.localAvailable !== "boolean") return undefined;
  return { remoteState: state.remote, localAvailable: state.localAvailable };
}

async function addAttachmentPreview(session: HostSession, attachment: unknown): Promise<unknown> {
  if (!session.previewAttachment || typeof attachment !== "object" || attachment === null || Array.isArray(attachment)) return attachment;
  const view = attachment as Record<string, unknown>;
  if (typeof view.id !== "string") return attachment;
  const previewUrl = await session.previewAttachment(view.id);
  return previewUrl ? { ...view, previewUrl } : view;
}

function previewableAttachment(attachment: unknown): boolean {
  if (typeof attachment !== "object" || attachment === null || Array.isArray(attachment)) return false;
  const view = attachment as Record<string, unknown>;
  return typeof view.id === "string" && typeof view.mediaType === "string" && /^image\/(jpeg|png|webp|gif)$/.test(view.mediaType) && (view.state === "uploading" || view.state === "ready");
}
function mediaPageArgs(args: Record<string, unknown>): Record<string, unknown> {
  const conversationId = args.conversationId;
  const requestedLimit = args.limit;
  const limit = requestedLimit === undefined ? 50 : requestedLimit;
  if (typeof conversationId !== "string" || !/^[0-9a-f-]{36}$/.test(conversationId) || typeof limit !== "number" || !Number.isSafeInteger(limit) || limit < 1 || limit > 100) throw { code: "invalid-request" };
  if (args.cursor !== undefined && (!isMediaCursor(args.cursor))) throw { code: "invalid-request" };
  return { conversationId, limit, ...(args.cursor === undefined ? {} : { cursor: args.cursor }) };
}
function mediaPageAroundArgs(args: Record<string, unknown>): Record<string, unknown> {
  const page = mediaPageArgs({ ...args, cursor: undefined });
  const attachmentId = args.attachmentId;
  const messageId = args.messageId;
  if (typeof attachmentId !== "string" || !/^[0-9a-f-]{36}$/.test(attachmentId) || (messageId !== undefined && (typeof messageId !== "string" || !/^[0-9a-f-]{36}$/.test(messageId)))) throw { code: "invalid-request" };
  return { ...page, attachmentId, ...(typeof messageId === "string" ? { messageId } : {}) };
}
function isMediaCursor(value: unknown): boolean {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const cursor = value as Record<string, unknown>;
  return typeof cursor.sortAtMs === "string" && /^[0-9]+$/.test(cursor.sortAtMs)
    && typeof cursor.localOrder === "string" && /^[0-9]+$/.test(cursor.localOrder)
    && typeof cursor.messageId === "string" && /^[0-9a-f-]{36}$/.test(cursor.messageId)
    && Number.isSafeInteger(cursor.attachmentPosition) && (cursor.attachmentPosition as number) >= 0;
}
async function addMediaPagePreviews(session: HostSession, value: CoreResult): Promise<CoreResult> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw { code: "invalid-request" };
  const page = value as Record<string, unknown>;
  if (!Array.isArray(page.items)) throw { code: "invalid-request" };
  const enrichRetention = attachmentRetentionEnricher(session);
  const items = await Promise.all(page.items.map(async item => {
    if (typeof item !== "object" || item === null || Array.isArray(item)) return item;
    const view = item as Record<string, unknown>;
    const attachment = await enrichRetention(view.attachment);
    const attachmentField = Object.prototype.hasOwnProperty.call(view, "attachment") ? { attachment } : {};
    const meta = typeof view.mediaMeta === "object" && view.mediaMeta !== null && !Array.isArray(view.mediaMeta) ? view.mediaMeta as Record<string, unknown> : undefined;
    const thumbnail = meta?.thumbnail;
    if (!thumbnail || !previewableAttachment(thumbnail)) return { ...view, ...attachmentField };
    return { ...view, ...attachmentField, mediaMeta: { ...meta, thumbnail: await addAttachmentPreview(session, thumbnail) } };
  }));
  return { ...page, items };
}
async function addAroundPreviews(session: HostSession, value: CoreResult): Promise<CoreResult> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw { code: "invalid-request" };
  const page = value as Record<string, unknown>;
  if (!page.target || !Array.isArray(page.newer) || !Array.isArray(page.older)) throw { code: "invalid-request" };
  const items = await addMediaPagePreviews(session, { items: [page.target, ...page.newer, ...page.older] });
  if (typeof items !== "object" || items === null || !Array.isArray((items as Record<string, unknown>).items)) throw { code: "invalid-request" };
  const [target, ...neighbors] = (items as Record<string, unknown>).items as unknown[];
  return { ...page, target, newer: neighbors.slice(0, page.newer.length), older: neighbors.slice(page.newer.length) };
}
async function openMedia(session: HostSession, args: Record<string, unknown>): Promise<Record<string, unknown>> {
  const id = requiredId(args);
  if (session.openMediaAttachment) {
    try {
      return mediaOutput(await session.openMediaAttachment(id, MAX_INLINE_MEDIA_BYTES));
    } catch (error: unknown) {
      if (isMediaPending(error)) return { state: "pending" };
      throw error;
    }
  }
  const info = await session.query("attachment_info", { id });
  if (typeof info !== "object" || info === null || Array.isArray(info)) throw { code: "invalid-request" };
  if ((info as Record<string, unknown>).state !== "ready") return { state: "pending" };
  if (!session.exportAttachment) throw { code: "unavailable" };
  return mediaOutput(await session.exportAttachment(id));
}
function isMediaPending(error: unknown): boolean {
  return typeof error === "object" && error !== null && "code" in error && error.code === "media-pending";
}
function mediaOutput(output: Record<string, unknown> & { bytes: Uint8Array }): Record<string, unknown> {
  if (output.bytes.byteLength > MAX_INLINE_MEDIA_BYTES) throw { code: "unsupported" };
  return { state: "ready", bytes: output.bytes.buffer.slice(output.bytes.byteOffset, output.bytes.byteOffset + output.bytes.byteLength), mediaType: output.type, byteSize: output.bytes.byteLength };
}
function objectOrUndefined(value: unknown): Record<string, unknown> | undefined {
  return isRecord(value) ? value as Record<string, unknown> : undefined;
}
async function demandAttachmentIfNeeded(session: HostSession, id: string): Promise<boolean> {
  const info = await session.query("attachment_info", { id });
  if (typeof info !== "object" || info === null || Array.isArray(info)) throw { code: "invalid-request" };
  if ((info as Record<string, unknown>).downloadRequested === true) return false;
  await session.mutate("request_attachment_download", { id });
  return true;
}

function attachmentBytes(args: Record<string, unknown>): Uint8Array {
  const bytes = args.bytes;
  if (!(bytes instanceof ArrayBuffer) || bytes.byteLength === 0 || bytes.byteLength > 32 * 1024 * 1024) throw { code: "invalid-request" };
  return new Uint8Array(bytes);
}
export function requiredId(args: Record<string, unknown>): string {
  const id = args.id;
  if (typeof id !== "string" || !/^[0-9a-f-]{36}$/.test(id)) throw { code: "invalid-request" };
  return id;
}
export function requiredString(value: unknown): string {
  if (typeof value !== "string" || value.length === 0) throw { code: "invalid-request" };
  return value;
}
async function prepareAttachment(session: HostSession, args: Record<string, unknown>): Promise<CoreResult> {
  const displayName = args.displayName;
  const mediaType = args.mediaType;
  if (typeof displayName !== "string" || displayName.length === 0 || displayName.length > 255 || typeof mediaType !== "string" || mediaType.length === 0 || mediaType.length > 255 || !session.stageInput) throw { code: "invalid-request" };
  const bytes = attachmentBytes(args);
  if (session.prepareAttachment) return session.prepareAttachment(bytes, displayName, mediaType);
  const temporaryInputFilename = await session.stageInput(bytes);
  return session.mutate("prepare_attachment", { temporaryInputFilename, displayName, mediaType });
}
async function exportAttachment(session: HostSession, args: Record<string, unknown>): Promise<Record<string, unknown>> {
  const id = requiredId(args);
  if (session.exportAttachment) {
    const output = await session.exportAttachment(id);
    if (typeof output.displayName !== "string" || typeof output.type !== "string") throw { code: "invalid-request" };
    return { bytes: output.bytes.buffer, displayName: output.displayName, mediaType: output.type };
  }
  if (!session.readWorkerOutput) throw { code: "unavailable" };
  const outputId = crypto.randomUUID();
  const result = await session.query("export_attachment", { id, outputId });
  if (typeof result !== "object" || result === null || Array.isArray(result)) throw { code: "invalid-request" };
  const output = result as Record<string, unknown>;
  if (output.file !== `worker-output/${outputId}` || typeof output.length !== "number" || typeof output.displayName !== "string" || typeof output.type !== "string") throw { code: "invalid-request" };
  return { bytes: (await session.readWorkerOutput(outputId, output.length)).buffer, displayName: output.displayName, mediaType: output.type };
}

export function producerCommand(request: RpcRequest): boolean {
  if (request.command === "prepare_attachment" || request.command === "publish_attachment" || request.command === "restore_contact") return true;
  const input = objectOrUndefined(request.args.input);
  if (request.command === "send_draft") return Array.isArray(input?.attachmentIds) && input.attachmentIds.length > 0;
  if (request.command === "submit_contact_edit") return objectOrUndefined(input?.photo)?.kind === "set";
  return false;
}


export function mediaSyncRequestAccepted(value: unknown): boolean {
  return isRecord(value)
    && Array.isArray((value as Record<string, unknown>).requested)
    && (value as { requested: unknown[] }).requested.length > 0;
}

/** Device ids whose capability report says they are importing history (same rule as the native host). */
function importingDeviceIds(capabilities: unknown): Set<string> {
  const ids = new Set<string>();
  const rows = objectOrUndefined(capabilities)?.capabilities;
  if (!Array.isArray(rows)) return ids;
  for (const row of rows) {
    const report = objectOrUndefined(row);
    const setup = objectOrUndefined(objectOrUndefined(report?.capabilities)?.setup);
    if (typeof report?.device_id === "string" && setup?.state === "importing") ids.add(report.device_id);
  }
  return ids;
}

export function deviceRoster(value: unknown, currentDeviceId: string, capabilities?: unknown): Record<string, unknown> {
  const roster = object(value);
  if (!Array.isArray(roster.devices)) throw new TransportError("invalid");
  const importing = importingDeviceIds(capabilities);
  const devices = roster.devices.map(device => {
    const row = object(device);
    const id = requiredDeviceId(row.device_id);
    if (typeof row.role !== "string" || typeof row.revoked !== "boolean") throw new TransportError("invalid");
    const presence = optionalPresence(row.presence);
    const wakeRoute = optionalBoolean(row.wake_route);
    return {
      id,
      name: typeof row.name === "string" && row.name.length > 0 ? row.name : "Unnamed device",
      kind: typeof row.kind === "string" ? row.kind : null,
      role: row.role,
      revoked: row.revoked,
      ...(presence ? { presence } : {}),
      ...(wakeRoute === undefined ? {} : { wakeRoute }),
      ...(importing.has(id) ? { settingUp: true } : {}),
    };
  });
  return { currentDeviceId, devices };
}

function optionalPresence(value: unknown): { state: "connected" | "seen" | "never"; last_seen_age_seconds: number | null } | undefined {
  if (value === undefined) return undefined;
  const presence = object(value);
  if (presence.state !== "connected" && presence.state !== "seen" && presence.state !== "never") return undefined;
  if (presence.last_seen_age_seconds !== null && (!Number.isSafeInteger(presence.last_seen_age_seconds) || (presence.last_seen_age_seconds as number) < 0)) throw new TransportError("invalid");
  return { state: presence.state, last_seen_age_seconds: presence.last_seen_age_seconds as number | null };
}

function optionalBoolean(value: unknown): boolean | undefined {
  if (value === undefined) return undefined;
  if (typeof value !== "boolean") throw new TransportError("invalid");
  return value;
}

export function object(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new TransportError("invalid");
  return value as Record<string, unknown>;
}

export function requiredDeviceId(value: unknown): string {
  if (typeof value !== "string" || !/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(value)) throw new TransportError("invalid");
  return value;
}

export function requiredMcpAuthorizationId(value: unknown): string {
  // A 32-byte unpadded base64url value has two unused and four significant final sextet bits.
  if (typeof value !== "string" || !/^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/.test(value)) throw new TransportError("invalid");
  return value;
}

export function requiredMcpScopes(value: unknown): McpScope[] {
  if (!Array.isArray(value) || value.length === 0 || value.length > 3) throw new TransportError("invalid");
  const scopes = value.map(scope => {
    if (scope === "conversations:read" || scope === "messages:send" || scope === "media:send") return scope;
    throw new TransportError("invalid");
  });
  if (new Set(scopes).size !== scopes.length) throw new TransportError("invalid");
  return scopes;
}

export function exactKeys(value: Record<string, unknown>, keys: string[]): boolean {
  const actual = Object.keys(value);
  return actual.length === keys.length && keys.every(key => Object.hasOwn(value, key));
}

export function webhookInput(value: unknown): WebhookInput {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw { code: "invalid-request" };
  const input = value as Record<string, unknown>;
  if (!exactKeys(input, WEBHOOK_INPUT_KEYS) || utf8ByteLength(JSON.stringify(input)) > MAX_WEBHOOK_INPUT_BYTES) throw { code: "invalid-request" };
  return {
    name: nullableBoundedString(input.name, MAX_WEBHOOK_NAME_BYTES),
    url: boundedString(input.url, MAX_WEBHOOK_URL_BYTES),
    events: webhookEvents(input.events),
    filterMode: enumValue(input.filterMode, WEBHOOK_FILTER_MODES),
    filter: webhookFilter(input.filter),
    paused: booleanValue(input.paused),
  };
}

function webhookEvents(value: unknown): WebhookEvent[] {
  if (!Array.isArray(value) || value.length === 0) throw { code: "invalid-request" };
  const events = value.map(event => enumValue(event, WEBHOOK_EVENTS));
  if (new Set(events).size !== events.length) throw { code: "invalid-request" };
  return events;
}

function webhookFilter(value: unknown): WebhookFilterEntry[] {
  if (!Array.isArray(value) || value.length > MAX_WEBHOOK_FILTER_ENTRIES) throw { code: "invalid-request" };
  return value.map(entry => {
    if (typeof entry !== "object" || entry === null || Array.isArray(entry)) throw { code: "invalid-request" };
    const row = entry as Record<string, unknown>;
    if (!exactKeys(row, WEBHOOK_FILTER_ENTRY_KEYS)) throw { code: "invalid-request" };
    return {
      address: boundedString(row.address, MAX_WEBHOOK_ADDRESS_BYTES),
      label: nullableBoundedString(row.label, MAX_WEBHOOK_FIELD_BYTES),
      contactId: nullableBoundedString(row.contactId, MAX_WEBHOOK_FIELD_BYTES),
      bookId: nullableBoundedString(row.bookId, MAX_WEBHOOK_FIELD_BYTES),
    };
  });
}

function enumValue<T extends string>(value: unknown, allowed: readonly T[]): T {
  if (typeof value !== "string" || !(allowed as readonly string[]).includes(value)) throw { code: "invalid-request" };
  return value as T;
}

function booleanValue(value: unknown): boolean {
  if (typeof value !== "boolean") throw { code: "invalid-request" };
  return value;
}

function boundedString(value: unknown, maxBytes: number): string {
  if (typeof value !== "string" || value.length === 0 || utf8ByteLength(value) > maxBytes) throw { code: "invalid-request" };
  return value;
}

function nullableBoundedString(value: unknown, maxBytes: number): string | null {
  if (value === null) return null;
  if (typeof value !== "string" || utf8ByteLength(value) > maxBytes) throw { code: "invalid-request" };
  return value;
}

export function notificationContext(args: Record<string, unknown>): BannerContext | undefined {
  if (args.view !== "conversations" && args.view !== "notifications" && args.view !== "settings" && args.view !== "contacts") return undefined;
  if (args.conversationId !== undefined && typeof args.conversationId !== "string") return undefined;
  if (args.notificationPermission !== undefined && args.notificationPermission !== "granted" && args.notificationPermission !== "denied" && args.notificationPermission !== "default" && args.notificationPermission !== "unsupported") return undefined;
  if (args.focused !== undefined && typeof args.focused !== "boolean") return undefined;
  return { view: args.view, ...(typeof args.conversationId === "string" ? { conversationId: args.conversationId } : {}), ...(typeof args.notificationPermission === "string" ? { notificationPermission: args.notificationPermission } : {}), ...(typeof args.focused === "boolean" ? { focused: args.focused } : {}), ...(typeof args.requireInteraction === "boolean" ? { requireInteraction: args.requireInteraction } : {}) };
}

export function validDisplayIds(value: unknown): value is string[] {
  return Array.isArray(value) && value.length > 0 && value.length <= 20 && value.every(validDisplayId);
}

function validDisplayId(id: unknown): id is string {
  if (typeof id !== "string") return false;
  if (/^[a-zA-Z0-9-]{1,128}$/.test(id)) return true;
  if (new TextEncoder().encode(id).byteLength > 3_328) return false;
  try {
    const target = JSON.parse(id) as unknown;
    if (!target || typeof target !== "object" || Array.isArray(target) || Object.keys(target).length !== 3) return false;
    const value = target as Record<string, unknown>;
    return boundedDisplayIdComponent(value.sourceDeviceId, 128) && boundedDisplayIdComponent(value.notificationKey, 512) && boundedDisplayIdComponent(value.lifetime, 128);
  } catch {
    return false;
  }
}

function boundedDisplayIdComponent(value: unknown, maxBytes: number): value is string {
  return typeof value === "string" && value.length > 0 && new TextEncoder().encode(value).byteLength <= maxBytes;
}


export async function sendBrowserDraft(options: {
  session: Pick<BrowserSession, "mutate" | "signal">;
  transport: ConstructorParameters<typeof DraftTransport>[0];
  synchronizeDraft(): Promise<void>;
  args: Record<string, unknown>;
}): Promise<unknown> {
  const { session, transport, synchronizeDraft, args } = options;
  const input = object(args.input);
  draftReplyTo(input);
  const prepared = object(await session.mutate("_worker_draft_prepare_send", { input }));
  if (prepared.accepted === false) return prepared;
  const draftId = requiredId(prepared);
  const expectedRevision = requiredString(prepared.expectedRevision);
  const revisionChanged = expectedRevision !== requiredString(input.expectedRevision);
  const synchronizeBeforeSend = async () => {
    try {
      await synchronizeDraft();
    } catch (error) {
      if (error instanceof TransportError && (error.kind === "offline" || error.kind === "cancelled")) throw { code: "draft-sync-offline" };
      throw error;
    }
  };
  if (revisionChanged) await synchronizeBeforeSend();
  // The group expectations are persisted with the intent, so the accepted send carries them.
  const beginArgs = {
    draftId,
    expectedRevision,
    expectedMemberRevision: input.expectedMemberRevision,
    groupCreateConfirmDuplicate: input.groupCreateConfirmDuplicate,
    replyTo: input.replyTo,
  };
  let gate: Record<string, unknown>;
  try {
    gate = object(await session.mutate("_worker_draft_begin_send", beginArgs));
  } catch (error) {
    if (!(error instanceof CoreRejectedError && error.code === "draft-not-synced")) throw error;
    await synchronizeBeforeSend();
    gate = object(await session.mutate("_worker_draft_begin_send", beginArgs));
  }
  if (gate.remote === null) return session.mutate("send_draft", prepared);
  const remote = object(gate.remote);
  if (session.signal.aborted) throw { code: "draft-sync-offline" };
  // The binding rejects a reused intent whose expected revision differs from this prepared revision.
  const submittedRevision = input.id === draftId && remote.draftId === draftId && safeRevision(expectedRevision) && expectedRevision !== "0" ? expectedRevision : undefined;
  let accepted: { commandId: string; duplicate: boolean };
  try {
    accepted = await new DraftTransport(transport).acceptDraftSend({
      draftId: requiredString(remote.draftId),
      revisionId: requiredString(remote.revisionId),
      commandId: requiredString(remote.commandId),
    }, session.signal);
  } catch (error) {
    if (isTerminalDraftSendRejection(error)) {
      await session.mutate("_worker_draft_abort_send_intent", { draftId, commandId: requiredString(remote.commandId) });
      throw { code: error.code === "draft_revision_not_head" ? "draft-revision-not-head" : error.code };
    }
    throw new UnconfirmedDraftSend(submittedRevision);
  }
  try {
    return await session.mutate("_worker_draft_send_accepted", { input: prepared, commandId: accepted.commandId });
  } catch {
    throw new UnconfirmedDraftSend(submittedRevision);
  }
}

class UnconfirmedDraftSend {
  public readonly code = "draft-send-unconfirmed";
  public constructor(public readonly submittedRevision?: string) {}
}

function isTerminalDraftSendRejection(error: unknown): error is TransportError {
  return error instanceof TransportError
    && error.kind === "status"
    && ((error.status === 409 && ["draft_already_sent", "draft_revision_not_head"].includes(error.code ?? ""))
      || (error.status === 410 && ["draft_sent", "draft_discarded", "draft_expired"].includes(error.code ?? "")));
}
