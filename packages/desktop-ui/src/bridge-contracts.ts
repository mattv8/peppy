/**
 * UI-only native boundary. These DTOs intentionally contain no credentials,
 * cryptographic material, root or device keys, device tokens, or raw filesystem paths.
 * Renderer-visible invitation and webhook secrets are explicit, narrowly scoped exceptions.
 * Connector sign-in QR data and pairing codes are a second narrow exception: they reach only the
 * sign-in modal, are held in memory until it closes, and are never logged.
 */
import type {
  HistorySearchAttemptInput,
  HistorySearchSnapshot,
  LocalSearchHit,
  LocalSearchPage,
  LocalSearchRequest,
  MessageWindow as GeneratedMessageWindow,
  MessageWindowRequest,
  SearchIndexProgress,
  SearchKind,
  StartHistorySearchInput,
} from "@peppy/generated/local-search";
import type {
  AttachmentRetentionStateDto,
  AttachmentStorageStatusDto,
  AttachmentRetentionStatusResult,
} from "@peppy/generated/attachment-retention";
import type { AccountAccessResult } from "@peppy/generated/account-access";
import type { NotificationDismissalBlock } from "@peppy/generated/notification-dismissal";
export type { NotificationDismissalBlock, NotificationDismissalBlockReason } from "@peppy/generated/notification-dismissal";
import type { RcsStatusSnapshot } from "@peppy/generated/rcs-status";
import type { InstallPreview, PluginActionRequest, PluginActionResult, PluginRenderResult, PluginSummary, PluginSurfaceRequest } from "@peppy/generated/plugins";
import type { ConnectorAccountList, ConnectorNetwork, ConnectorStatus, LoginSteps } from "@peppy/generated/connectors";
export type { ConnectorAccount, ConnectorAccountList, ConnectorAccountState, ConnectorLoginFlow, ConnectorNetwork, ConnectorStatusState, ConnectorWaitingDevice, LoginField, LoginFieldKind, LoginStep, LoginStepEntry, LoginSteps } from "@peppy/generated/connectors";
export type ConnectorNetworkView = ConnectorNetwork;
/** The public `GET /v1/connectors` DTO plus whether this computer's connector registration is current. */
export type ConnectorsStatusView = Omit<ConnectorStatus, "networks"> & { networks: ConnectorNetworkView[]; registered: boolean };
export type { ActionResult, InstallPreview, InstallWarning, PermissionDelta, PluginActionRequest, PluginActionResult, PluginConversation, PluginMedia, PluginMessage, PluginRenderResult, PluginState, PluginSummary, PluginSurfaceRequest, RenderContext, UiEvent, UiNode, UiTree } from "@peppy/generated/plugins";
import type { GatewayPresence, GatewayView } from "@peppy/generated/gateway";
export type { GatewayAvailability, GatewayPresence, GatewayView } from "@peppy/generated/gateway";
import type { AttachmentView, AttachmentState, DraftAttachmentState, MediaMetadataView, MessageStatus, MessageView, RcsAttachmentState, RcsSendStatus, ReactionActorView, ReactionRoute, MessageReactionView, OwnReactionRequestView, SendCancellationView, SendRecoveryKind, SendRecoveryView } from "@peppy/generated/message";
export type { AttachmentState, AttachmentView, DraftAttachmentState, MediaMetadataView, MessageReactionView, MessageStatus, MessageTimeFallbackKind, MessageTimeFallbackView, MessageView, OwnReactionRequestView, RcsAttachmentState, RcsSendStatus, ReactionActorView, ReactionRoute, SendCancellationView, SendRecoveryKind } from "@peppy/generated/message";
import type { DraftView } from "@peppy/generated/draft";
export type { DraftConflictView, DraftSyncView } from "@peppy/generated/draft";
import type { ConversationFolder, ConversationView, HistoryPage } from "@peppy/generated/conversation";
export type { ConversationFolder, ConversationFolderReason, ConversationView, GroupMemberChangeView, GroupNameChangeUnavailableReason, GroupNameChangeView, GroupNoticeKindView, GroupNoticeView, GroupState, GroupView, HistoryPage, ReactionSupport, SenderUnblockStatus } from "@peppy/generated/conversation";
/** Message-family wire types, generated from desktop-api. `SendRecovery` is the name the UI uses for `SendRecoveryView`. */
export type SendRecovery = SendRecoveryView;
import type { McpAuthorizationDecision, McpAuthorizationView, McpDeviceStatus, McpGrantView, McpScope, WebhookCreated, WebhookInput, WebhookList, WebhookSecret, WebhookTestResult, WebhookView } from "@peppy/generated/mcp";
export type {
  HistorySearchAttemptInput,
  HistorySearchReason,
  HistorySearchSnapshot,
  HistorySearchState,
  LocalSearchHit,
  LocalSearchPage,
  LocalSearchRequest,
  MessageWindowRequest,
  SearchHasMore,
  SearchIndexProgress,
  SearchIndexState,
  SearchKind,
  StartHistorySearchInput,
} from "@peppy/generated/local-search";
export type {
  AttachmentRetentionStateDto,
  AttachmentStorageStatusDto,
  AttachmentRetentionStatusResult,
} from "@peppy/generated/attachment-retention";
export type { AccountAccessResult, AccountNoticeDto, AccountNoticeKindDto, AccountNoticeSeverityDto } from "@peppy/generated/account-access";
export type { RcsConversationEligibility, RcsEligibilityState, RcsGatewayState, RcsGatewayStatus, RcsStatusSnapshot } from "@peppy/generated/rcs-status";
export type { McpAuthorizationDecision, McpAuthorizationView, McpDeviceState, McpDeviceStatus, McpDeviceView, McpGrantView, McpScope, WebhookCreated, WebhookDeliveryState, WebhookEvent, WebhookFilterEntry, WebhookFilterMode, WebhookInput, WebhookList, WebhookSecret, WebhookTestResult, WebhookView } from "@peppy/generated/mcp";

export type ConnectionState = "connected" | "offline" | "missing-native-host" | "error";
/** Device-local diagnostics state. Carries counters and sizes only; never message content or identifiers. */
export type DiagnosticsState = {
  /** Bytes currently retained on disk (current + previous file). */
  retainedBytes: number;
  /** Retention cap in bytes. The UI never hard-codes it. */
  limitBytes: number;
  /** Records dropped since this app started (queue full, oversize, or invalid). */
  droppedEvents: number;
  /** Retained event coverage, when reliably anchored to wall-clock time. */
  oldestEventAtMs?: number | null;
  newestEventAtMs?: number | null;
  /** The native writer could not write, rotate or read the log. */
  storageError: boolean;
  canSendReport: boolean;
  ingestHost?: string;
  canAutoShare: boolean;
  autoShareEnabled: boolean;
  autoShareExpiresAtMs?: number;
};
export type DiagnosticCategory = "sending" | "receiving" | "rcs_link" | "typing" | "contacts" | "notifications" | "sync_performance" | "other";
export type DiagnosticsReportResult = { reportId: string; receivedEvents: number };
/** `cancelled` when the person closes the native save panel; that is not an error. */
export type DiagnosticsExportResult = { outcome: "saved" | "cancelled" };

export type TypingSignal = {
  conversationId: string;
  state: "started" | "stopped";
  expiresAtMs?: string;
  participant?: string;
};
export const MAX_DRAFT_ATTACHMENTS = 10;
export type ReactionSubmitView = { accepted: boolean; requestId?: string; route?: ReactionRoute; reason?: "offline" | "unsupported" | "needs_phone_update" | "busy" | "not_reactable" | "invalid_emoji" };
export type MessageWindow = GeneratedMessageWindow<MessageView>;
export type MediaCursor = { sortAtMs: string; localOrder: string; messageId: string; attachmentPosition: number };
export type MediaPageItem = { messageId: string; senderAddress?: string; timestamp: string; attachment: AttachmentView; mediaMeta?: MediaMetadataView; cursor: MediaCursor };
export type MediaPage = { items: MediaPageItem[]; nextCursor?: MediaCursor };
export type MediaPageAround = { target: MediaPageItem; newer: MediaPageItem[]; older: MediaPageItem[]; newerCursor?: MediaCursor; olderCursor?: MediaCursor };
export type MediaOpen = { state: "ready"; url: string; mediaType: string; byteSize: number } | { state: "pending" };
export type SendResultView = { accepted: boolean; status: MessageStatus; conversationId?: string; reason?: "members_changed" | "update_required" | "withdrawn" | "create_unconfirmed" | "create_not_rcs" | string; refusedAttachmentIds?: string[]; revision?: string; parts?: number; group?: { members: string[]; memberRevision: string } };
/** Attachments are authoritative host views for the draft. */
export type Draft = DraftView;
export type PastedImage = { bytes: ArrayBuffer; name: string; mediaType: string };
/** Successful pasted attachments plus per-file failures. Hosts never discard successful files because another file failed. */
export type PreparedPastedAttachments = { views: AttachmentView[]; failures: string[] };
/** Exact durable cursors only; `targetHighWater` is a transient authenticated replay cut, not a percentage denominator. */
export type SyncProgress = { phase: "updating" | "receiving" | "applying" | "waitingForKeys" | "repairing" | "blocked" | "current"; receivedThrough: string; processedThrough: string; targetHighWater?: string; snapshotReceived?: string; snapshotExpected?: string; snapshotRemaining?: string; snapshotTotal?: string; updateCompleted?: string; updateTotal?: string };
export type DesktopSnapshot = { writesPaused?: boolean; ownerPromotionSupported?: boolean; localOwnerMetadataPending?: boolean; version: "1"; mode: "fixture" | "native" | "browser"; connection: { state: ConnectionState; origin?: string; errorCode?: string }; encryption: { state: "locked" | "unlocked" | "preview" | "mismatch"; profileFingerprint?: string }; gateways: GatewayView[]; conversations: ConversationView[]; activeConversationId?: string; requestedRedirect?: { from: string; to: string }; draft?: Draft; desktop?: { trayAvailable: boolean; startAtLogin: boolean; startupSupported: boolean; background: boolean }; deviceRole?: string; sessionScopeId?: string; head: { enabled: boolean; capability: "available" | "supported" | "unsupported" | "unconfirmed"; note?: string; panel?: boolean; pinnedConversationIds?: string[] }; pendingCount: number; quarantineCount: number; notifications: MirroredNotification[]; notificationDismissalBlocks?: NotificationDismissalBlock[]; appFilters: AppFilter[]; notificationPreferences: NotificationPreferences; contactResolution?: ContactResolutionMap; contactBooks?: ContactBookView[]; contactsPendingCount?: number; contactSync?: ContactSyncStatus; contactNameConflicts?: string[]; toneOverrides?: Record<string, number>; syncProgress?: SyncProgress; rcsStatus?: RcsStatusSnapshot };
export type PromoteOwnerResult = { outcome: "promoted" | "already_owner" | "cancelled" };
/** gatewayId/simId are optional on saves (omitted = keep the stored route) and required on sends. */
export type DraftInput = Pick<Draft, "id" | "conversationId" | "text" | "recipientIds" | "attachmentIds" | "groupName"> & { expectedRevision: string; gatewayId?: string; simId?: string };
export type DiscardDraftInput = Pick<Draft, "id" | "conversationId"> & { expectedRevision: string };
export type GroupMemberChangeReason = "expired" | "members_changed" | "already_member" | "not_member" | "group_unavailable" | "link_unavailable" | "rejected" | "busy";
export type GroupNameChangeReason = "expired" | "group_unavailable" | "link_unavailable" | "rejected" | "busy";
/** `expectedMemberRevision` is required for a group send; `groupCreateConfirmDuplicate` is set only by the explicit "Create it again" action. */
export type SendDraftInput = DraftInput & { gatewayId: string; simId: string; expectedMemberRevision?: string; groupCreateConfirmDuplicate?: boolean; replyTo?: string };
/** A separate, server-readable re-encoded copy created only after native confirmation. */
export type PublicCopy = { url: string; expiresInSeconds: number };
export type NotificationTarget = { sourceDeviceId: string; notificationKey: string; lifetime: string };
export type NotificationDismissOutcome = "recorded" | "alreadyRecorded" | "notDismissible" | "gone" | "muted";
export type NotificationDismissResult = { target: NotificationTarget; outcome: NotificationDismissOutcome };
export type OneTimeCodeTarget = { kind: "message"; messageId: string } | { kind: "notification"; target: NotificationTarget };
export type MirroredNotification = { target: NotificationTarget; packageName: string; appName: string; appIconPngBase64?: string; title: string; text: string; category?: string; postedAt: number; dismissible: boolean; seen: boolean; dismissalPending: boolean; oneTimeCode?: string };
export type AppFilter = { sourceDeviceId: string; packageName: string; appName: string; muted: boolean };
export type NotificationPreferences = { messageBanners: boolean; mirroredBanners: boolean; preview: "full" | "hidden"; showSource?: boolean; muteWithHeads?: boolean };
export type NotificationPermissionStatus = "granted" | "quiet" | "denied" | "unknown";
export type NotificationCheck = { status: NotificationPermissionStatus; testSent: boolean; canOpenSettings: boolean };
/** Per-device banner on-screen time; `seconds: null` requests banners stay until dismissed where the platform supports it. Platforms may shorten or ignore it. */
export type NotificationPersistence = { seconds: number | null };
export type NotificationPersistenceSettings = NotificationPersistence & {
  supported: boolean;
  platform?: "macos" | "windows" | "linux" | "browser";
  macosStyle?: "banners" | "alerts" | "off" | "unknown";
};
export type NotificationQuickReplySettings = { enabled: boolean; supported: boolean };
export type NotificationReplyRecovery = {
  id: string;
  conversationId: string;
  body: string;
  reason: string;
  state: "ready" | "claimed" | "uncertain";
};
export type NotificationReplyRecoveries = { sessionGeneration: string; items: NotificationReplyRecovery[] };
export const DEFAULT_NOTIFICATION_PERSISTENCE: NotificationPersistence = { seconds: 5 };
export const MAX_NOTIFICATION_PERSISTENCE_SECONDS = 3600;
export const notificationPersistence = (value: unknown): NotificationPersistence | undefined => {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return undefined;
  const keys = Object.keys(value);
  if (keys.length !== 1 || keys[0] !== "seconds") return undefined;
  const { seconds } = value as { seconds: unknown };
  if (seconds === null) return { seconds: null };
  return Number.isInteger(seconds) && (seconds as number) >= 1 && (seconds as number) <= MAX_NOTIFICATION_PERSISTENCE_SECONDS
    ? { seconds: seconds as number }
    : undefined;
};
export type ContactBookState = "active" | "limited" | "unavailable" | "retired";
/** Native values: requests go to the owner phone, so `canRestore` follows `canWrite`; `supportsNotes`/`supportsBirthday` follow the phone's platform (iOS has no notes). */
export type BookCapabilities = { canWrite: boolean; canDelete: boolean; supportsNotes: boolean; supportsPhoto: boolean; canRestore?: boolean; supportsBirthday?: boolean; canSync?: boolean };
export type ContactBookView = { id: string; deviceName: string; state: ContactBookState; capabilities: BookCapabilities; contactCount: number; defaultAccountLabel?: string; lastSyncAt?: string; stalenessNote?: string; pendingEditCount: number; ownerDeviceId?: string; sourceRevoked?: boolean; lookupExcluded?: boolean; /** IDs of books this book replaced, hidden from the list. */ replacedBookIds?: string[] };
/** A contact that could supply a name for an address; `bookId`/`contactId` identify it for pinning. */
export type ContactNameCandidate = { bookId: string; contactId: string; displayName: string };
export type ContactNameCandidates = { candidates: ContactNameCandidate[]; pinned: { bookId: string; contactId: string } | null; moreIndexing: boolean };
export type ManagedDeviceView = { id: string; name: string; kind: string | null; role: string; revoked: boolean; settingUp?: boolean; presence?: GatewayPresence; wakeRoute?: boolean };
export type DeviceRosterView = { currentDeviceId: string; devices: ManagedDeviceView[] };
export type ContactScanStatus = { requestId: string; bookId: string; state: "queued" | "waiting" | "scanning" | "completed" | "blocked" | "failed" | "expired"; reason?: string; expiresAt?: number };
/** `label` is the wire value (round-trips unchanged); `displayLabel` is for people (e.g. Apple raw labels). */
export type ContactPhone = { id?: string; label: string; displayLabel?: string; number: string; readOnly?: boolean };
export type ContactEmail = { id?: string; label: string; displayLabel?: string; address: string; readOnly?: boolean };
/** Unshown components (poBox, subLocality, isoCountryCode, …) must round-trip unchanged; `readOnly` items cannot be edited from this computer. */
export type ContactAddress = { id?: string; label: string; displayLabel?: string; formatted?: string; street?: string; poBox?: string; neighborhood?: string; subLocality?: string; city?: string; subAdministrativeArea?: string; state?: string; postalCode?: string; country?: string; isoCountryCode?: string; readOnly?: boolean };
export type ContactBirthday = { year?: number; month?: number; day?: number };
export type ContactSort = { key: "given" | "family"; direction: "asc" | "desc" };
/** `cursor` is opaque: pass the previous `nextCursor` back unchanged. `through` asks for rows up to and including that contact. */
export type ContactPageRequest = { cursor?: string; through?: string; sort?: ContactSort; /** Trimmed search text; empty or absent lists every contact. */ query?: string };
export type ContactPage = { contacts: ContactView[]; total: number; nextCursor?: string; throughFound?: boolean };
export type ContactView = { id: string; bookId: string; revision?: string; displayName: string; givenName?: string; familyName?: string; nickname?: string; phones: ContactPhone[]; emails: ContactEmail[]; addresses: ContactAddress[]; organization?: string; title?: string; birthday?: ContactBirthday; notes?: string; photoDataUrl?: string; photoPending?: boolean; pendingEditId?: string; pendingEditState?: "pending" | "awaiting-approval" | "outcome-unknown" | "conflict" | "rejected" | "failed" | "expired"; pendingEditSummary?: string; deletedAt?: string };
export type ContactEditRequestInput = { targetBookId: string; kind: "create" | "update" | "delete"; contactId?: string; baseRevision?: string; patches: unknown[]; photo: { kind: "keep" } | { kind: "remove" } | { kind: "set"; croppedDataUrl: string } };
export type ContactEditOutcome = { state: "pending"; requestId: string } | { state: "applied"; newRevision: string } | { state: "awaiting-approval" } | { state: "conflict"; conflictSummary: string } | { state: "rejected"; reason: string } | { state: "expired" };
/** Requester-ledger status of one edit request; only an owner result moves it past `pending`/`awaiting-approval`. */
export type ContactEditStatus = { requestId: string; bookId: string; state: "pending" | "awaiting-approval" | "outcome-unknown" | "applied" | "conflict" | "rejected" | "expired" | "failed"; reason?: string; kind?: "create" | "update" | "delete"; contactId?: string; displayName?: string; summary?: string; expiresAt?: number };
/** Contact projection health: a failed or pending rebuild means contacts may be stale. */
export type ContactSyncStatus = { repairRequired: boolean; projection?: { state: "current" | "rebuilding" | "failed"; reason?: string }; readiness?: { state: "server_unsupported" | "needs_unlock" | "backfill_pending" | "ready"; contacts_ready: boolean; server_active: boolean; backfill_unreadable: number } };
/** A phone number of a matching contact; `address` (never the contact ID) is the recipient. `normalized` is false for numbers kept as entered (e.g. short codes). */
export type RecipientSuggestion = { address: string; bookId: string; displayName: string; number: string; label?: string; normalized: boolean; contactId: string; phoneId: string; avatarUrl?: string };
export type RestorableContact = { id: string; bookId: string; displayName: string; deletedAt: string; photoDataUrl?: string };
/** Identity ids are present only for identity matches; name-only entries carry `nameBasis` instead. */
export type ResolvedContact = { contactId?: string; bookId?: string; displayName: string; photoDataUrl?: string; nameBasis?: "consensus" | "pinned" };
export type ContactResolutionMap = Record<string, ResolvedContact>;
/** `currentRevision` is set when the stored draft revision is known (stale saves/sends, refused sends). */
export type BridgeErrorCode = "database-key-unavailable" | "cancelled" | "update-in-progress" | (string & {});
export type BridgeError = { code: BridgeErrorCode; message: string; conversationId?: string; draftId?: string; currentRevision?: string };
export type HostedSignInProvider = "google" | "apple";
export type BillingProvider = "none" | "stripe" | "apple" | "google_play";
export type BillingManageableIn = "none" | "website" | "app_store" | "google_play";
export type HostedBillingSummary = { provider: BillingProvider; manageableIn: BillingManageableIn };
/** Account-wide billing state. `storageRenewsWithoutPlan` is true only when Apple storage still renews after the plan lapsed. */
export type BillingSummaryView = HostedBillingSummary & { planActive: boolean; storagePacks: number; storageRenewsWithoutPlan: boolean; deletionPending: boolean };
/** `providers` lists server-advertised sign-in providers; a missing field means none are known. */
export type HostedAccountView = { available: boolean; signedIn: boolean; accountLabel: string | null; classification: "new" | "pending" | "incomplete" | "provisioning" | "existing" | "lapsed" | null; entitlement: string | null; access: "read_write" | "read_only" | null; hasVault: boolean; resumable: boolean; deletionPending?: boolean; providers?: HostedSignInProvider[] };
export type StartupStatus = { state: "on" | "off" | "approval_needed" | "unavailable"; background: boolean };
export type PurchaseOptions = { appStore: boolean; website: boolean };
export type StoreProduct = { id: string; kind: "plan" | "storage"; displayName: string; displayPrice: string; period: "month" | "year" | null; storageBytes?: number };
/** Sanitized enrollment state. Root/private keys and device credentials remain host-side; the rendered QR payload may intentionally contain an enrollment invitation secret. */
export type EnrollmentView = {
  mode: "community" | "hosted";
  stage: "server" | "setup" | "signin" | "locked" | "ready" | "waiting_phone" | "verify_phone" | "phone_approved" | "phone_connected" | "expired" | "error" | "invite_request" | "invite_waiting" | "invite_approved" | "invite_denied" | "invite_expired";
  origin?: string | null;
  owner?: boolean | null;
  hasGateway?: boolean | null;
  qrPayload?: string | null;
  verificationCode?: string | null;
  expiresInSeconds?: number | null;
  errorCode?: string | null;
  setupCodeRequired?: boolean;
  ownerResumePending?: boolean;
  vaultOwnerRequired?: boolean;
  /** Host-authoritative: this local identity has no saved binding and may request owner approval. */
  canConnectComputer?: boolean;
  newIdentity?: boolean;
  displayName?: string;
  username?: string;
};
/** Sanitized computer-claimant state. The QR and comparison code are not credentials. */
export type ComputerClaimantView = {
  stage: "computer_waiting" | "computer_approved" | "computer_finishing" | "computer_connected" | "computer_expired" | "computer_denied" | "computer_error";
  qrPayload?: string;
  verificationCode?: string;
  expiresInSeconds?: number;
  awaitingOwner: boolean;
  computerClaimant: true;
  errorCode?: string;
};
export type HostedPreviewView = {
  scenario: string; screen: string; accountState: string; entitlementState: string;
  approvalState: string; unlocked: boolean; rejected: boolean;
  statusKey: string | null; localError: string | null; operationId: string | null;
  fixture: { accountLabel: string | null; signInProvider: "apple" | "google" | null; subscription: { displayPrice: string; status: string } | null; approvalCode: string | null; hostedOrigin: string | null };
  scenarios: string[];
};
/** App-open password state; no password or verifier crosses this boundary. */
export type AppLockStatus = { enabled: boolean; locked: boolean; storageAvailable: boolean; pending: boolean };
/**
 * `skipped`: not requested, or not applicable to this unlock (already unlocked by another tab).
 * Rejections carry `code`: `unlock-failed` means a wrong phrase; `busy` means another unlock is in progress.
 */
export type BrowserUnlockResult = { remember: "saved" | "skipped" | "failed" };
export type MaximizeButtonRegion = { x: number; y: number; width: number; height: number };
/** A host without `account_access` reports `unsupported`; a thrown host error never shows a notice. */
export const readAccountAccess = async (bridge: { account_access?(): Promise<AccountAccessResult> }): Promise<AccountAccessResult> => {
  if (!bridge.account_access) return { kind: "unsupported" };
  try {
    return await bridge.account_access();
  } catch {
    return { kind: "temporarily_unavailable" };
  }
};

export type PluginPhoneRulesStatus = "running" | "off" | "invalid" | "pending";

/** One phone that holds a rule set this desktop wrote. `label` is null when the phone's name is unknown. */
export type PluginPhoneRulesEntry = { gatewayId: string; label: string | null; status: PluginPhoneRulesStatus };

/** The phones holding this desktop's rule sets for one plugin. */
export type PluginPhoneRules = { pluginId: string; phones: PluginPhoneRulesEntry[] };

export type LoadStateOptions = {
  metadataOnly?: boolean;
  conversationOnly?: boolean;
};

export interface DesktopBridge {
  load_state(conversationId?: string, historyFromMessageId?: string, options?: LoadStateOptions): Promise<DesktopSnapshot>;
  search_local(input: LocalSearchRequest): Promise<LocalSearchPage>;
  advance_search_index(input?: { budgetRows?: number }): Promise<SearchIndexProgress>;
  get_history_search(): Promise<HistorySearchSnapshot>;
  start_history_search(input: StartHistorySearchInput): Promise<HistorySearchSnapshot>;
  cancel_history_search(input: HistorySearchAttemptInput): Promise<HistorySearchSnapshot>;
  load_message_window(input: MessageWindowRequest): Promise<MessageWindow>;
  open_external_url?(url: string): Promise<void>;
  open_mcp_oauth_redirect?(url: string): Promise<void>;
  load_history(conversationId: string, beforeMessageId: string): Promise<HistoryPage>;
  configure_server(origin: string): Promise<void>;
  unlock_sync(): Promise<void>;
  /** Browser-only: unlock with a phrase the app collected; reports whether the browser saved it when asked to. */
  unlock_with_passphrase?(passphrase: string, remember: boolean): Promise<BrowserUnlockResult>;
  get_app_lock_status(): Promise<AppLockStatus>;
  retry_app_lock_check(): Promise<AppLockStatus>;
  set_app_lock(enabled: boolean): Promise<boolean>;
  unlock_app(): Promise<boolean>;
  /** Browser-only capability for locking a shared encrypted session. */
  lock_sync?(): Promise<void>;
  save_draft(input: DraftInput): Promise<Draft>;
  discard_draft(input: DiscardDraftInput): Promise<void>;
  begin_compose_intent(input: { conversationId: string; recipientIds: string[] }): Promise<Draft>;
  end_compose_intent(input: { id: string; conversationId: string; expectedRevision: string; returnToConversationId?: string }): Promise<Draft>;
  request_group_member_change(input: { conversationId: string; action: "add" | "remove"; member: string }): Promise<{ accepted: true; requestId: string } | { accepted: false; reason: GroupMemberChangeReason }>;
  dismiss_group_member_change(requestId: string): Promise<void>;
  request_group_name_change(input: { conversationId: string; name: string }): Promise<{ accepted: true; requestId: string } | { accepted: false; reason: GroupNameChangeReason }>;
  dismiss_group_name_change(requestId: string): Promise<void>;
  /** `accepted` means durably queued in the local encrypted outbox; `revision` is the stored draft revision afterwards. */
  send_draft(input: SendDraftInput): Promise<SendResultView>;
  cancel_send?(input: { messageId: string }): Promise<SendCancellationView>;
  /** Creates a new outgoing message for the original's content on the given carrier route. Never automatic. Rejects with `already-sent-again`, `route-unavailable`, `attachments-unavailable` or `offline`. */
  send_again(input: { messageId: string; gatewayId: string; simId: string }): Promise<{ messageId: string; conversationId?: string }>;
  react_to_message?(input: { messageId: string; emoji: string | null }): Promise<ReactionSubmitView>;
  dismiss_reaction_request?(input: { requestId: string }): Promise<void>;
  open_emoji_picker?(): Promise<void>;
  mark_seen(visibleMessageIds: string[]): Promise<void>;
  copy_one_time_code(target: OneTimeCodeTarget, code: string): Promise<void>;
  /** Actual number changed, encoded as a canonical unsigned decimal string. */
  mark_all_read(): Promise<string>;
  set_conversation_pinned(conversationId: string, pinned: boolean): Promise<void>;
  set_conversation_nickname(conversationId: string, nickname: string | null): Promise<void>;
  set_conversation_folder(conversationId: string, folder: ConversationFolder): Promise<void>;
  request_sender_unblock(conversationId: string): Promise<void>;
  set_conversation_tone(seed: string, paletteIndex: number | null): Promise<void>;
  /** Records dismissals for up to 100 targets in one core transaction; results follow input order. */
  dismiss_notifications(targets: NotificationTarget[]): Promise<NotificationDismissResult[]>;
  set_app_muted(sourceDeviceId: string, packageName: string, appName: string, muted: boolean): Promise<void>;
  mark_notifications_seen(targets: NotificationTarget[]): Promise<void>;
  set_notification_preferences(preferences: NotificationPreferences): Promise<void>;
  set_notification_context(view: "conversations" | "notifications" | "settings" | "contacts", conversationId?: string): Promise<void>;
  request_notification_permission(): Promise<NotificationCheck>;
  open_notification_settings(): Promise<void>;
  pick_attachments(): Promise<AttachmentView[]>;
  prepare_pasted_attachments(files: PastedImage[]): Promise<PreparedPastedAttachments>;
  resolve_draft_conflict(input: { draftId: string; keepBranchId: string | null }): Promise<Draft>;
  acknowledge_draft_notice(draftId: string): Promise<void>;
  retry_attachment(id: string): Promise<void>;
  /** Asks the browser worker for one fresh history import attempt (Reload on the too-large notice). */
  retry_snapshot_import(): Promise<void>;
  save_attachment(id: string): Promise<boolean>;
  request_attachment_download(id: string): Promise<void>;
  /** Explicit user request to release named held originals using mobile data. */
  media_sync_request?(attachmentIds: string[]): Promise<void>;
  /** Native composer-only capability; unsupported hosts use the in-window media viewer. */
  open_media_viewer?(conversationId: string, attachmentId: string, messageId: string): Promise<void>;
  media_page(conversationId: string, cursor?: MediaCursor, limit?: number): Promise<MediaPage>;
  media_page_around(conversationId: string, attachmentId: string, messageId?: string, limit?: number): Promise<MediaPageAround>;
  media_page_newer(conversationId: string, cursor: MediaCursor, limit?: number): Promise<MediaPage>;
  open_media(id: string): Promise<MediaOpen>;
  close_media(id: string, url?: string): Promise<void>;
  load_media(id: string): Promise<MediaOpen>;
  /** Native-only: `id` is the original attachment of `messageId`; the host resolves that exact message's metadata and returns its best local preview, attributed by the returned `id`. Never scans the vault or downloads originals. */
  hydrate_media_preview?(messageId: string, id: string): Promise<AttachmentView>;
  /** Native-only: copies one original image to the OS clipboard; rejects with `media-pending` while the original is still downloading. */
  copy_attachment_image?(id: string): Promise<void>;
  /** Resolves null when the person cancels the native confirmation. */
  publish_attachment(id: string): Promise<PublicCopy | null>;
  /** Explicit user action only; omitting the ID starts a new-conversation draft. */
  open_composer(conversationId?: string): Promise<void>;
  set_start_at_login(enabled: boolean): Promise<void>;
  startup_status(): Promise<StartupStatus>;
  set_open_in_background(enabled: boolean): Promise<void>;
  open_login_items(): Promise<void>;
  get_notification_sound?(): Promise<boolean>;
  set_notification_sound?(enabled: boolean): Promise<void>;
  get_notification_persistence?(): Promise<NotificationPersistenceSettings>;
  set_notification_persistence?(value: NotificationPersistence): Promise<void>;
  get_notification_quick_reply?(): Promise<NotificationQuickReplySettings>;
  set_notification_quick_reply?(enabled: boolean): Promise<void>;
  notification_reply_recoveries?(conversationId: string): Promise<NotificationReplyRecoveries>;
  claim_notification_reply_restore?(input: { id: string; restoreId: string; sessionGeneration: string }): Promise<boolean>;
  release_notification_reply_restore?(input: { id: string; restoreId: string; sessionGeneration: string }): Promise<void>;
  ack_notification_reply_restore?(input: { id: string; restoreId: string; sessionGeneration: string }): Promise<void>;
  discard_notification_reply?(input: { id: string; sessionGeneration: string }): Promise<void>;
  popout_conversation(conversationId: string): Promise<{ headCreated: boolean; warning?: string }>;
  hide_head(conversationId: string): Promise<void>;
  close_composer(): Promise<void>;
  close_head_panel(): Promise<void>;
  set_maximize_button_region(region: MaximizeButtonRegion | null): Promise<void>;
  subscribe(listener: () => void): (() => void) & { ready?: Promise<void> };
  subscribe_maximize_button_hover(listener: (hovered: boolean) => void): () => void;
  /** `ready` resolves once the native listener is installed and rejects if registration fails; legacy callers may ignore it. */
  subscribe_drafts?(listener: (draft: Draft) => void): (() => void) & { ready?: Promise<void> };
  send_typing?(input: { conversationId: string; state: TypingSignal["state"] }): Promise<void>;
  set_typing_sharing?(input: { enabled: boolean }): Promise<void>;
  /** Rejects with `diagnostics-storage` when the native log cannot be written, rotated or read. */
  get_diagnostics_state?(): Promise<DiagnosticsState>;
  /** Flushes the writer, then opens the native save panel. The webview never sees a path. */
  export_diagnostics_log?(): Promise<DiagnosticsExportResult>;
  /** Deletes retained logs and any pending export copy; returns the state after the clear. */
  clear_diagnostics_log?(): Promise<DiagnosticsState>;
  send_diagnostics_report?(input: { category: DiagnosticCategory }): Promise<DiagnosticsReportResult>;
  set_diagnostics_auto_share?(input: { enabled: boolean }): Promise<DiagnosticsState>;
  subscribe_typing?(listener: (signal: TypingSignal) => void): (() => void) & { ready?: Promise<void> };
  subscribe_lifecycle(listener: (request: { id: string; action: "quit" | "close" | "collapse" }) => void): () => void;
  subscribe_lifecycle_finished(listener: (result: { id: string; ok: boolean }) => void): () => void;
  acknowledge_lifecycle(id: string, ok: boolean, reason?: "send"): Promise<void>;
  window(action: "minimize" | "maximize" | "close"): Promise<void>;
  list_contact_books(): Promise<ContactBookView[]>;
  list_devices(): Promise<DeviceRosterView>;
  revoke_device(deviceId: string): Promise<void>;
  rename_device(deviceId: string, name: string): Promise<void>;
  mcp_status(): Promise<McpDeviceStatus>;
  mcp_enable(): Promise<McpDeviceStatus>;
  mcp_grants(): Promise<McpGrantView[]>;
  mcp_revoke_grant(id: string): Promise<void>;
  webhooks_list(): Promise<WebhookList>;
  webhook_create(input: WebhookInput): Promise<WebhookCreated>;
  webhook_update(id: string, input: WebhookInput): Promise<WebhookView>;
  webhook_delete(id: string): Promise<void>;
  webhook_reveal_secret(id: string): Promise<WebhookSecret>;
  webhook_rotate_secret(id: string): Promise<WebhookSecret>;
  webhook_test(id: string): Promise<WebhookTestResult>;
  mcp_authorization(id: string): Promise<McpAuthorizationView>;
  mcp_approve_authorization(id: string, scopes: McpScope[]): Promise<McpAuthorizationDecision>;
  mcp_deny_authorization(id: string): Promise<McpAuthorizationDecision>;
  forget_contact_book(bookId: string): Promise<void>;
  /** Deletes a removed phone's synced copy of its contacts for every vault device. Never touches the phone. Rejects with `offline` (no live server connection, refused before core runs), `sync-not-current` (this device has not applied every row through the server head yet), `contact-book-not-deletable`, `contact-book-deleted` or `locked`. */
  delete_contact_book(bookId: string): Promise<{ bookId: string; contacts: number }>;
  /** Hides a book from names and recipient search on this computer only; `enabled: true` restores it. */
  set_contact_book_lookup(bookId: string, enabled: boolean): Promise<void>;
  list_contact_name_candidates(address: string, sourceDeviceId?: string): Promise<ContactNameCandidates>;
  set_contact_name_pin(address: string, bookId: string, contactId: string, sourceDeviceId?: string): Promise<void>;
  clear_contact_name_pin(address: string, sourceDeviceId?: string): Promise<void>;
  /** One page of at most 200 contacts; request the next page with `offset`. */
  list_contacts(bookId: string, query?: string, offset?: number, sort?: ContactSort): Promise<ContactView[]>;
  /** Cursor page of at most 200 contacts; pass `nextCursor` back unchanged to continue. */
  list_contacts_page(bookId: string, request: ContactPageRequest): Promise<ContactPage>;
  submit_contact_edit(input: ContactEditRequestInput): Promise<ContactEditOutcome>;
  list_contact_edits(bookId?: string): Promise<ContactEditStatus[]>;
  search_contact_recipients(query: string, sourceDeviceId?: string): Promise<RecipientSuggestion[]>;
  request_contact_repair(): Promise<ContactSyncStatus>;
  request_contact_sync(bookId: string): Promise<ContactScanStatus>;
  get_contact_sync_request(bookId: string): Promise<ContactScanStatus | null>;
  pick_contact_photo(): Promise<{ dataUrl: string; naturalWidth: number; naturalHeight: number } | null>;
  list_restorable_contacts(bookId: string): Promise<RestorableContact[]>;
  restore_contact(bookId: string, contactId: string): Promise<ContactEditOutcome>;
  hosted_account(): Promise<HostedAccountView>;
  /** Returns the host-validated public Peppy Hosted origin. */
  hosted_origin_url(): Promise<string>;
  hosted_sign_in(provider: HostedSignInProvider): Promise<HostedAccountView>;
  hosted_sign_out(): Promise<void>;
  hosted_delete_account(): Promise<"deleted" | "pending">;
  hosted_deletion_status(): Promise<{ executeAfter: string | null; cancellable: boolean }>;
  hosted_cancel_account_deletion(): Promise<void>;
  hosted_open_billing(): Promise<void>;
  hosted_provision(): Promise<void>;
  billing_summary(): Promise<BillingSummaryView>;
  purchase_options(): Promise<PurchaseOptions>;
  store_products(): Promise<StoreProduct[]>;
  store_purchase(productId: string): Promise<"purchased" | "pending" | "cancelled">;
  store_restore(): Promise<void>;
  open_store_subscriptions(): Promise<void>;
  open_play_subscriptions(): Promise<void>;
  /** Optional while older fixture hosts do not implement device retention status. Fetch only on settings open or explicit refresh. */
  attachment_retention_status?(): Promise<AttachmentRetentionStatusResult>;
  /** Optional host read of one attachment's core-owned remote/local availability. */
  attachment_retention_state?(attachmentId: string): Promise<AttachmentRetentionStateDto>;
  /** Optional account-access notice. A missing method is treated as `unsupported`. */
  account_access?(): Promise<AccountAccessResult>;
  enrollment_discover(origin?: string): Promise<EnrollmentView>;
  enrollment_promote_owner?: (passphrase?: string) => Promise<PromoteOwnerResult>;
  enrollment_start_over(): Promise<EnrollmentView>;
  enrollment_create_owner(input?: { username?: string }): Promise<EnrollmentView>;
  enrollment_sign_in(input?: { username?: string }): Promise<EnrollmentView>;
  enrollment_connect_shared_secret(input?: { vaultOwner?: string }): Promise<EnrollmentView>;
  enrollment_begin_vault_request(input: { inviteLink: string; displayName: string }): Promise<EnrollmentView>;
  enrollment_vault_request_status(): Promise<EnrollmentView>;
  enrollment_create_vault(input: { username: string }): Promise<EnrollmentView>;
  enrollment_pending_invite?(): Promise<string | null>;
  enrollment_add_phone(method: "transfer" | "shared_secret"): Promise<EnrollmentView>;
  enrollment_rotate_phone(method: "transfer" | "shared_secret"): Promise<EnrollmentView>;
  enrollment_cancel_phone(): Promise<EnrollmentView>;
  reveal_vault_secret(): Promise<void>;
  enrollment_status(): Promise<EnrollmentView>;
  enrollment_approve(): Promise<EnrollmentView>;
  enrollment_cancel(): Promise<void>;
  enrollment_sign_out(): Promise<void>;
  enrollment_connect_computer(): Promise<ComputerClaimantView>;
  enrollment_computer_status(): Promise<ComputerClaimantView>;
  enrollment_confirm_computer(): Promise<ComputerClaimantView>;
  enrollment_cancel_computer(): Promise<ComputerClaimantView | void>;
  retryRcsMediaDownload(messageId: string, attachmentIndex: number): Promise<void>;
  /** Desktop plugins: native only. Browser and Mac App Store builds omit these methods. */
  plugins_list?(): Promise<PluginSummary[]>;
  /** Which phones hold rule sets this desktop wrote, per plugin. Reading it also retries any phone
   * withdrawal that is still due, so a call can publish withdrawals. */
  plugin_phone_rules?(): Promise<PluginPhoneRules[]>;
  plugins_developer_folders_status?(): Promise<boolean>;
  plugins_set_developer_folders?(enabled: boolean): Promise<boolean>;
  /** Resolves `null` when the person cancels the native picker. */
  plugin_pick_package?(source: "folder" | "zip"): Promise<InstallPreview | null>;
  plugin_install?(previewId: string): Promise<PluginSummary>;
  plugin_set_enabled?(id: string, enabled: boolean): Promise<PluginSummary>;
  plugin_reload?(id: string): Promise<PluginSummary>;
  plugin_remove?(id: string): Promise<void>;
  plugin_render?(request: PluginSurfaceRequest): Promise<PluginRenderResult>;
  plugin_action?(request: PluginActionRequest): Promise<PluginActionResult>;
  /** Plugin links and updates: native only. Downloads resolve `null` when cancelled; `requestId` is a renderer UUID. */
  plugin_resolve_link?(url: string, requestId: string): Promise<InstallPreview | null>;
  plugin_fetch_update?(id: string, requestId: string): Promise<InstallPreview | null>;
  plugin_cancel_download?(requestId: string): Promise<void>;
  plugin_check_updates?(id: string): Promise<PluginSummary>;
  plugin_set_update_checks?(id: string, enabled: boolean): Promise<PluginSummary>;
  /** Fires when a background update check changes a plugin. The returned function unsubscribes. */
  subscribe_plugins_changed?(listener: () => void): () => void;
  /** Connected apps: native only and owner-only. Browser and Mac App Store builds omit these methods. */
  connectors_status?(): Promise<ConnectorsStatusView>;
  connector_enable?(): Promise<ConnectorsStatusView>;
  connector_disable?(): Promise<ConnectorsStatusView>;
  connector_login_start?(input: { network: string; flow: string }): Promise<{ loginId: string }>;
  connector_login_input?(input: { loginId: string; fields: Record<string, string> }): Promise<void>;
  connector_login_cancel?(input: { loginId: string }): Promise<void>;
  connector_login_steps?(input: { loginId: string; after: number }): Promise<LoginSteps>;
  connector_accounts?(): Promise<ConnectorAccountList>;
  connector_logout?(input: { network: string; accountId: string }): Promise<void>;

}
