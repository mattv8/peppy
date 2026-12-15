import type {
  GroupView,
  MessageView,
  ConversationView,
  Draft,
  DesktopSnapshot,
  DraftInput,
  OneTimeCodeTarget,
  NotificationPersistence,
  ContactBookView,
  ContactSort,
  ContactView,
  ContactNameCandidate,
  BridgeError,
  HostedAccountView,
  HostedPreviewView,
  ManagedDeviceView,
  ContactScanStatus,
  LocalSearchHit,
  LocalSearchRequest,
  LocalSearchPage,
  SearchIndexProgress,
  HistorySearchSnapshot,
  MessageWindowRequest,
  MessageWindow,
  WebhookCreated,
  WebhookInput,
  WebhookList,
  WebhookTestResult,
  WebhookView,
  DiagnosticsExportResult,
  DiagnosticsState,
  InstallPreview,
  PluginActionRequest,
  PluginActionResult,
  PluginRenderResult,
  PluginSummary,
  PluginSurfaceRequest,
  UiNode,
  UiTree,
} from "@peppy/desktop-ui/bridge-contracts";
import type { DesktopBridge } from "./bridge";
import type { ConnectorAccount, ConnectorLoginFlow, ConnectorsStatusView, LoginField, LoginStep } from "@peppy/desktop-ui/bridge-contracts";
import { currentFixtureScenario } from "./fixtureScenarios";
import { FIXTURE_PLUGIN_ICONS } from "./fixturePluginIcons";
import type { InstallLink, PluginSource } from "@peppy/generated/plugins";
import { FIXTURE_TRANSLATIONS } from "./fixtureTranslations";
import { FIXTURE_WHATSAPP_CHAT_INFO_TREES, FIXTURE_WHATSAPP_NO_CONVERSATION_TREE, FIXTURE_WHATSAPP_NOT_WHATSAPP_TREE, FIXTURE_WHATSAPP_VIEW_TREE } from "./fixturePluginContent";
import { canonicalRecipientAddress } from "@peppy/desktop-ui";
import { fixtureRcsMediaMessages } from "./rcsMediaFixtures";
import { quoteExcerpt } from "../replies/excerpt";
import { dismissMemberChange, requestMemberChange } from "./fixtureGroupMemberChanges";
import { dismissGroupNameChange, isWithinNameLimits, normalizeConversationName, requestGroupNameChange } from "./fixtureGroupNameChanges";
import type { MessageReplyView } from "@peppy/generated/message";

type FixtureConversationInput = Omit<ConversationView, "recipientlessDraft" | "draftOnly" | "composeIntent" | "pinned" | "folder" | "canUnblock"> & Partial<Pick<ConversationView, "recipientlessDraft" | "draftOnly" | "composeIntent" | "pinned" | "folder" | "canUnblock">>;

const fixtureConversation = (conversation: FixtureConversationInput): ConversationView => ({
  recipientlessDraft: false,
  draftOnly: false,
  composeIntent: false,
  pinned: false,
  folder: "inbox",
  canUnblock: false,
  ...conversation,
});

const auroraSentBody = "I'll have it to you shortly.\nIt was received by the phone and can still be cancelled.";
const fixtureMessages: MessageView[] = [
  { id: "message-aurora-1", revision: "1", sender: "other", body: "Can you send over the estimate?", timestamp: "1788434460000", attachments: [] },
  { id: "message-aurora-2", revision: "2", sender: "self", body: auroraSentBody, timestamp: "1788434580000", status: "gateway-persisted", statusAt: "1788434640000", subject: "Fixture subject", attachments: [{ id: "attachment-aurora-1", name: "fixture-photo.png", mediaType: "image/png", byteSize: 67, state: "ready", previewUrl: "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" }], sendCancellation: { state: "none", canCancel: true, requiresGatewayUpdate: false } },
  { id: "message-aurora-3", revision: "1", sender: "other", body: "Your verification code is 482913.", oneTimeCode: "482913", timestamp: "1788434700000", attachments: [] },
  // An inbound reply whose original is loaded in this conversation: the reply context is a locate button.
  { id: "message-aurora-4", revision: "1", sender: "other", body: "Thanks, I'll wait for it.", timestamp: "1788434800000", attachments: [], replyTo: { messageId: "message-aurora-2", sender: "self", excerpt: quoteExcerpt(auroraSentBody), available: true } },
];
const fixtureReactionMessages: MessageView[] = [
  { id: "message-sam-1", revision: "1", sender: "self", body: "Did they discuss the NICU at all in the group conversation that I had muted?? but yes, people suck. “Jerk chicken” are you trying to send a message? 😘", timestamp: "1788434700000", attachments: [] },
  { id: "message-sam-2", revision: "1", sender: "other", senderAddress: "+15555550142", body: "lol it autocorrected", timestamp: "1788434760000", attachments: [] },
  { id: "message-sam-3", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Reacted 😆 to “Did they discuss the NICU at all in the group conversation that I had muted?? but yes, people suck. “Jerk chicken” are you trying to send a message? 😘”", timestamp: "1788434820000", attachments: [] },
  { id: "message-sam-4", revision: "1", sender: "self", body: "Loved “lol it autocorrected”", timestamp: "1788434880000", attachments: [] },
  { id: "message-sam-5", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Reacted 👍 to “a message from last year that is not loaded…”", timestamp: "1788434940000", attachments: [] },
  // A reply to a message that is not in the fixture: the reply context is plain text.
  { id: "message-sam-6", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Still on for tonight?", timestamp: "1788435000000", attachments: [], replyTo: { messageId: "message-sam-missing", sender: "self", available: false } },
];
/** The reply context the core projects for a target: its sender and quote when the target is in this conversation. */
function fixtureReplyContext(target: MessageView): MessageReplyView {
  return { messageId: target.id, sender: target.sender, senderAddress: target.senderAddress, excerpt: quoteExcerpt(target.body) || undefined, available: true };
}
/** The text route body, as spec 4.3: NFC, whitespace collapsed, quote cut to 79 graphemes plus an ellipsis past 80. */
function composeFixtureReactionText(body: string, emoji: string): string {
  const graphemes = Array.from(body.normalize("NFC").trim().replace(/\s+/g, " "));
  const quote = graphemes.length > 80 ? `${graphemes.slice(0, 79).join("").trimEnd()}…` : graphemes.join("");
  return `Reacted ${emoji} to “${quote}”`;
}

/** Reaction states from spec 4.8 and section 9, one conversation per route situation. */
export const fixtureReactionConversations: ConversationView[] = ([
  { id: "conv-reaction-states", name: "Reaction states", preview: "Are we still on for 5 tonight?", unread: 0, reactionSupport: "native", reactionGatewayId: "gateway-pixel8", participants: ["Sam Rivera", "Alex Chen", "Jo Lee", "Maya Ortiz", "Priya Shah"], messages: [
    { id: "reaction-group-dinner", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Dinner at 7 at the usual place?", timestamp: "1788434100000", transport: "rcs", attachments: [], reactable: "native", reactions: [
      { emoji: "👍", actors: [{ self: false, address: "+15555550101" }, { self: false, address: "+15555550102" }, { self: false, address: "+15555550103" }] },
      { emoji: "❤️", actors: [{ self: false, address: "+15555550104" }, { self: false, address: "+15555550105" }] },
      { emoji: "😮", actors: [{ self: false, address: "+15555550106" }] },
    ] },
    { id: "reaction-own-sent", revision: "1", sender: "self", body: "Yes, see you there!", timestamp: "1788434160000", transport: "rcs", status: "delivery-confirmed", attachments: [], reactable: "native", reactions: [{ emoji: "😂", actors: [{ self: true }] }] },
    { id: "reaction-pending", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Are we still on for 5 tonight?", timestamp: "1788434220000", transport: "rcs", attachments: [], reactable: "native", ownReactionRequest: { requestId: "fixture-request-sending", emoji: "😮", state: "sending" } },
    { id: "reaction-removing", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Running late, start without me", timestamp: "1788434280000", transport: "rcs", attachments: [], reactable: "native", reactions: [{ emoji: "🙏", actors: [{ self: true }] }], ownReactionRequest: { requestId: "fixture-request-removing", emoji: null, previousEmoji: "🙏", state: "sending" } },
    { id: "reaction-not-sent", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Sounds good", timestamp: "1788434340000", transport: "rcs", attachments: [], reactable: "native", ownReactionRequest: { requestId: "fixture-request-not-sent", emoji: "🙏", state: "not_sent", refusal: "rejected" } },
    { id: "reaction-unknown", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Did you get the parcel?", timestamp: "1788434400000", transport: "rcs", attachments: [], reactable: "native", ownReactionRequest: { requestId: "fixture-request-unknown", emoji: "❤️", previousEmoji: "👍", state: "unknown" } },
    // A photo-only RCS message with another person's reaction: its badge overlays the photo (media overlay placement).
    { id: "reaction-photo", revision: "1", sender: "other", senderAddress: "+15555550180", body: "", timestamp: "1788434900000", transport: "rcs", attachments: [{ id: "attachment-reaction-photo", name: "harbour.gif", mediaType: "image/gif", byteSize: 67, state: "ready", previewUrl: "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" }], reactable: "native", reactions: [{ emoji: "😍", actors: [{ self: false, address: "+15555550181" }] }] },
    { id: "reaction-photo-note", revision: "1", sender: "self", body: "Nice shots", timestamp: "1788434950000", transport: "rcs", status: "delivery-confirmed", attachments: [] },
    // Two photos in one message, reacted: the badge must render once for the message, not once per photo.
    { id: "reaction-photo-pair", revision: "1", sender: "other", senderAddress: "+15555550180", body: "", timestamp: "1788434960000", transport: "rcs", attachments: [
      { id: "attachment-reaction-pair-1", name: "pier.gif", mediaType: "image/gif", byteSize: 67, state: "ready", previewUrl: "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" },
      { id: "attachment-reaction-pair-2", name: "dune.gif", mediaType: "image/gif", byteSize: 67, state: "ready", previewUrl: "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" },
    ], reactable: "native", reactions: [{ emoji: "🙌", actors: [{ self: false, address: "+15555550182" }] }] },
  ] },
  { id: "conv-reaction-text", name: "Dana Ortiz", preview: "Sent it", unread: 0, reactionSupport: "text", reactionGatewayId: "gateway-pixel8", messages: [
    { id: "reaction-text-incoming", revision: "1", sender: "other", senderAddress: "+15555550150", body: "Running late, start without me", timestamp: "1788434500000", transport: "sms", attachments: [], reactable: "text" },
    { id: "reaction-text-self", revision: "1", sender: "self", body: "Sent it", timestamp: "1788434560000", transport: "sms", status: "sent", attachments: [], reactable: "text" },
    { id: "reaction-text-failed", revision: "1", sender: "self", body: "Reacted 👍 to “Running late, start without me”", timestamp: "1788434620000", transport: "sms", status: "failed-before-submit", attachments: [] },
  ] },
  { id: "conv-needs-update", name: "Priya Shah", preview: "Can we move the review to Friday?", unread: 0, reactionSupport: "needs_phone_update", reactionGatewayId: "gateway-pixel8", messages: [
    { id: "reaction-needs-update", revision: "1", sender: "other", senderAddress: "+15555550160", body: "Can we move the review to Friday?", timestamp: "1788434700000", transport: "rcs", attachments: [] },
  ] },
  { id: "conv-phone-offline", name: "Lee Park", preview: "Are you coming tonight?", unread: 0, reactionSupport: "native", reactionGatewayId: "gateway-offline", messages: [
    { id: "reaction-offline", revision: "1", sender: "other", senderAddress: "+15555550170", body: "Are you coming tonight?", timestamp: "1788434800000", transport: "rcs", attachments: [], reactable: "native" },
  ] },
] satisfies FixtureConversationInput[]).map(fixtureConversation);
const fixtureChatNotificationIcon = "iVBORw0KGgoAAAANSUhEUgAAACAAAAAgCAYAAABzenr0AAAAaUlEQVR42mPQrPz/fyAxw6gDkDmXXiAwLg3UUoMzBOjtCAZaWkCMGgZaW0BIDd5ESA9HEMwFtHYEUdmQ2o7Amw3p4QiC5QC9yoDRgmi0IBotiEYLotGCaLQgGi2IRguiwVcQjfYNBwIDAAwPd9Z4B+yXAAAAAElFTkSuQmCC";
const fixtureMailNotificationIcon = "iVBORw0KGgoAAAANSUhEUgAAACAAAAAgCAYAAABzenr0AAAAaUlEQVR42mP4nx3+fyAxw6gDUAQe3kJgXJqopQZnCNDZEQw0tYAINQw09yUBNfgTIR0cQTgX0NgRxGVDajsCbzakhyMIlgN0KgNGC6LRgmi0IBotiEYLotGCaLQgGi2IBmFBNNo3HAAMAKbz3HgryQcuAAAAAElFTkSuQmCC";
/** Tests only: adds a message (for example one in a send-recovery state) to a fixture conversation. Not used by the app. */
export function addFixtureMessageForTests(conversationId: string, message: MessageView): void {
  fixtureSnapshot.conversations.find((conversation) => conversation.id === conversationId)?.messages.push(message);
}
/** Tests: sets the recipient set a conversation's history is matched by (its participants). */
export function setFixtureParticipantsForTests(conversationId: string, participants: string[]): void {
  const conversation = fixtureSnapshot.conversations.find((item) => item.id === conversationId);
  if (conversation) conversation.participants = participants;
}
/**
 * Tests and the browser fixture: merges `from` into `to` as the core does for a merged-away conversation.
 * The survivor gains the source's messages, `from` leaves the list, and later requests for `from` return
 * `requestedRedirect` with `to` as the active conversation. The returned function undoes the merge.
 */
export function mergeFixtureConversation(from: string, to: string): () => void {
  const conversations = fixtureSnapshot.conversations;
  const source = conversations.find((conversation) => conversation.id === from);
  const survivor = conversations.find((conversation) => conversation.id === to);
  if (!source || !survivor) throw new Error(`Fixture merge needs both conversations: ${from} -> ${to}`);
  const { messages: survivorMessages, unread: survivorUnread } = survivor;
  survivor.messages = [...source.messages, ...survivorMessages].sort((left, right) => Number(left.timestamp) - Number(right.timestamp));
  survivor.unread += source.unread;
  fixtureSnapshot.conversations = conversations.filter((conversation) => conversation.id !== from);
  fixtureRedirects.set(from, to);
  return () => {
    survivor.messages = survivorMessages;
    survivor.unread = survivorUnread;
    fixtureSnapshot.conversations = conversations;
    fixtureRedirects.delete(from);
  };
}

const fixtureSnapshot: DesktopSnapshot = { writesPaused: false, version: "1", mode: "fixture", sessionScopeId: "fixture-session", connection: { state: "connected", origin: "https://push.example.com" }, encryption: { state: "unlocked" }, gateways: [{ id: "gateway-pixel8", name: "Pixel 8", simId: "sim-1", online: true, simulated: true, supportsSms: true, supportsMms: true, availability: "unknown", settingUp: false, wakeRoute: false, mmsContentVersion: 2, mmsMaxBytes: 300 * 1024, mmsLimitSource: "fallback", mmsMaxRecipients: 20 }], conversations: ([{ id: "conv-aurora", name: "Aurora Chen", preview: "Can you send over the estimate?", unread: 2, messages: fixtureMessages }, { id: "conv-river", name: "River Park", preview: "Attachment received", unread: 0, participants: ["River Park", "Mina Torres"], messages: [{ id: "message-river-1", revision: "1", sender: "other", body: "Attachment received", timestamp: "1788348060000", transport: "mms", subject: "Estimate", attachments: [{ id: "attachment-river-1", name: "estimate.pdf", mediaType: "application/pdf", byteSize: 182000, state: "ready", transfer: "download", retryable: true }] }] }, { id: "conv-short-code", name: "5556", preview: "Short code", unread: 0, messages: [] }, { id: "conv-unresolved-number", name: "+18015551234", preview: "Unresolved number", unread: 0, participants: ["+18015551234"], messages: [] }, { id: "conv-group-numbers", name: "+18015551234, +15555550199", preview: "Group conversation", unread: 0, participants: ["+18015551234", "+15555550199"], messages: [] }] satisfies FixtureConversationInput[]).map(fixtureConversation), activeConversationId: "conv-aurora", draft: undefined, head: { enabled: true, capability: "supported" }, deviceRole: "owner", pendingCount: 1, quarantineCount: 0, notifications: [{ target: { sourceDeviceId: "gateway-pixel8", notificationKey: "chat-42", lifetime: "1" }, packageName: "com.example.chat", appName: "Chat", appIconPngBase64: fixtureChatNotificationIcon, title: "Morgan", text: "Are we still meeting after lunch?", postedAt: Date.now() - 120000, dismissible: true, seen: false, dismissalPending: false }, { target: { sourceDeviceId: "gateway-pixel8", notificationKey: "chat-43", lifetime: "1" }, packageName: "com.example.chat", appName: "Chat", appIconPngBase64: fixtureChatNotificationIcon, title: "Verification", text: "Your verification code is 839201.", oneTimeCode: "839201", postedAt: Date.now() - 180000, dismissible: true, seen: false, dismissalPending: false }, { target: { sourceDeviceId: "gateway-pixel8", notificationKey: "mail-7", lifetime: "1" }, packageName: "com.example.mail", appName: "Mail", appIconPngBase64: fixtureMailNotificationIcon, title: "Project update", text: "A detailed update is ready for your review.", postedAt: Date.now() - 3600000, dismissible: true, seen: false, dismissalPending: false }], appFilters: [], notificationPreferences: { messageBanners: true, mirroredBanners: true, preview: "full", muteWithHeads: true }, notificationDismissalBlocks: [] };
fixtureSnapshot.notifications.push(
  { target: { sourceDeviceId: "gateway-pixel8", notificationKey: "slack-1", lifetime: "1" }, packageName: "com.slack", appName: "Slack", title: "Design", text: "Alex mentioned you in #product.", postedAt: Date.now() - 900000, dismissible: true, seen: false, dismissalPending: false },
  { target: { sourceDeviceId: "gateway-work", notificationKey: "calendar-1", lifetime: "1" }, packageName: "com.google.android.calendar", appName: "Calendar", title: "Planning session", text: "Starts tomorrow at 9:00 AM.", postedAt: Date.now() - 26 * 60 * 60 * 1000, dismissible: true, seen: true, dismissalPending: false },
  { target: { sourceDeviceId: "gateway-work", notificationKey: "bank-1", lifetime: "1" }, packageName: "com.chase.sig.android", appName: "Bank", title: "Sign-in code", text: "Your code is 473820.", oneTimeCode: "473820", postedAt: Date.now() - 2 * 24 * 60 * 60 * 1000, dismissible: true, seen: true, dismissalPending: false },
  { target: { sourceDeviceId: "gateway-pixel8", notificationKey: "food-1", lifetime: "1" }, packageName: "com.ubercab.eats", appName: "Food", title: "Your order is on the way", text: "Your driver is nearby.", postedAt: Date.now() - 4 * 60 * 60 * 1000, dismissible: true, seen: false, dismissalPending: true },
);
const fixtureSeenMessageIds = new Set<string>();
const fixtureDevices: ManagedDeviceView[] = [
  { id: "device-desktop", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
  { id: "device-pixel8", name: "Pixel 8", kind: "android", role: "gateway", revoked: false },
  { id: "device-browser", name: "Work browser", kind: "browser", role: "device", revoked: false },
  { id: "device-iphone", name: "iPhone", kind: "ios", role: "device", revoked: false },
  { id: "device-old-iphone", name: "Old iPhone", kind: "ios", role: "owner", revoked: true },
];
const fixtureScanStatuses = new Map<string, ContactScanStatus>();
const fixtureLookupExcludedBookIds = new Set<string>();
/** Test-only gate for `delete_contact_book`: exercises the host's offline and sync-not-current refusals. */
let fixtureContactDeleteGate: "ready" | "offline" | "sync-not-current" = "ready";
export function setFixtureContactDeleteGateForTests(gate: "ready" | "offline" | "sync-not-current"): void {
  fixtureContactDeleteGate = gate;
}
const fixtureNameCandidates: Array<ContactNameCandidate & { address: string }> = [
  { address: "+12025550123", bookId: "book-pixel8", contactId: "contact-aurora", displayName: "Aurora Chen" },
  { address: "+12025550124", bookId: "book-pixel8", contactId: "contact-river", displayName: "River Park" },
];
const fixtureNamePins = new Map<string, { bookId: string; contactId: string }>();
const fixtureNameCandidatesFor = (address: string): ContactNameCandidate[] => fixtureNameCandidates
  .filter(candidate => candidate.address === address && !fixtureLookupExcludedBookIds.has(candidate.bookId))
  .map(({ bookId, contactId, displayName }) => ({ bookId, contactId, displayName }));
// Exercise the same display-only contact resolution path as the native snapshot.
fixtureSnapshot.conversations[0].name = "+12025550123";
fixtureSnapshot.conversations[0].participants = ["+12025550123"];
fixtureSnapshot.contactResolution = {
  "+12025550123": { contactId: "contact-aurora", bookId: "book-pixel8", displayName: "Aurora Chen" },
};
fixtureSnapshot.contactsPendingCount = 1;
fixtureSnapshot.conversations.push(...fixtureReactionConversations);
fixtureSnapshot.conversations.push(fixtureConversation({ id: "conv-sam", name: "Sam Rivera", preview: "Reacted 👍 to “a message from last year that is not loaded…”", unread: 0, participants: ["+15555550142"], messages: fixtureReactionMessages }));

// Group fixtures, one per UX state (ux-spec §2, §4, §7). Member addresses are fixture-only.
const fixtureGroupMembers = ["+15555550142", "+15555550199"];
const fixtureGroupDefaults = { canChangeMembers: false, canChangeName: false, memberChanges: [], memberChangeSettling: false };
let fixtureMemberChangeCount = 0;
let fixtureNameChangeCount = 0;
const fixtureGroupOf = (conversationId: string) => fixtureSnapshot.conversations.find((conversation) => conversation.id === conversationId)?.group;
const fixtureGroupWithChange = (requestId: string) => fixtureSnapshot.conversations.map((conversation) => conversation.group).find((group) => group?.memberChanges.some((change) => change.requestId === requestId));
const fixtureGroupWithNameChange = (requestId: string) => fixtureSnapshot.conversations.map((conversation) => conversation.group).find((group) => group?.nameChange?.requestId === requestId);
/** Test hook: sets whether a fixture group may take a shared-name change, as a roster snapshot reports it. */
export function setFixtureGroupCanChangeNameForTests(conversationId: string, canChangeName: boolean): void {
  const group = fixtureGroupOf(conversationId);
  if (group) group.canChangeName = canChangeName;
}
const fixtureGroupNamed = (name: string, group: Pick<GroupView, "state" | "memberRevision">): GroupView => ({ ...fixtureGroupDefaults, name, members: fixtureGroupMembers, canCreate: false, createNeedsConfirmation: false, notices: [], ...group });
fixtureSnapshot.conversations.push(...([
  { id: "conv-group-live", name: "Weekend crew", preview: "Saturday works", unread: 0, participants: fixtureGroupMembers, group: { ...fixtureGroupNamed("Weekend crew", { state: "live", memberRevision: "3" }), notices: [{ kind: "added", member: "+15555550199", atMs: "1788434100000" }, { kind: "renamed", name: "Weekend crew", atMs: "1788434150000" }] }, messages: [
    { id: "message-group-live-1", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Plans for Saturday?", timestamp: "1788434200000", transport: "rcs", attachments: [] },
    { id: "message-group-live-2", revision: "1", sender: "other", body: "Sent from a number that is not in the roster", timestamp: "1788434300000", transport: "rcs", attachments: [] },
    { id: "message-group-live-3", revision: "1", sender: "self", body: "Saturday works", timestamp: "1788434400000", transport: "rcs", status: "delivery-confirmed", attachments: [] },
  ] },
  { id: "conv-group-unnamed", name: "+15555550142, +15555550199", preview: "Unnamed group", unread: 0, participants: fixtureGroupMembers, group: { ...fixtureGroupDefaults, members: fixtureGroupMembers, state: "live", memberRevision: "1", canCreate: false, createNeedsConfirmation: false, notices: [] }, messages: [] },
  { id: "conv-group-paused", name: "Project team", preview: "Members changed", unread: 0, participants: fixtureGroupMembers, group: { ...fixtureGroupNamed("Project team", { state: "paused", memberRevision: "5" }) }, messages: [
    { id: "message-group-paused-1", revision: "1", sender: "other", senderAddress: "+15555550199", body: "Moving the review to Monday", timestamp: "1788434500000", transport: "rcs", attachments: [] },
  ] },
  { id: "conv-group-withdrawn", name: "Old crew", preview: "You left this group", unread: 0, participants: fixtureGroupMembers, group: { ...fixtureGroupNamed("Old crew", { state: "withdrawn", memberRevision: "4" }) }, messages: [
    { id: "message-group-withdrawn-1", revision: "1", sender: "other", senderAddress: "+15555550142", body: "Thanks everyone", timestamp: "1788434600000", transport: "rcs", attachments: [] },
  ] },
  { id: "conv-group-long-name", name: "Long group name for the header and details dialog", preview: "Long name", unread: 0, participants: fixtureGroupMembers, group: { ...fixtureGroupNamed("Long group name for the header and details dialog that keeps going well past the header width and wraps inside the dialog", { state: "live", memberRevision: "2" }) }, messages: [] },
] satisfies FixtureConversationInput[]).map(fixtureConversation));
fixtureSnapshot.conversations.find(conversation => conversation.id === "conv-group-numbers")!.group = { ...fixtureGroupDefaults, members: ["+18015551234", "+15555550199"], state: "unlinked", memberRevision: "1", canCreate: true, createNeedsConfirmation: false, notices: [] };
// RCS media UX states (incoming placeholders and outgoing send statuses); see rcsMediaFixtures.ts.
fixtureSnapshot.conversations.push(fixtureConversation({ id: "conv-rcs-media", name: "Google Messages media", preview: "Ten files from the trip", unread: 0, participants: ["+15555550142"], messages: fixtureRcsMediaMessages }));
// Send-again UX states (resend-ux spec, Fixtures). Chains link only through sentAgain; ids are fixture-only.
const fixtureResendParticipants = ["+15555550188"];
const fixtureResendMessages: MessageView[] = [
  { id: "fixture-resend-not-sent", revision: "1", sender: "self", body: "Running 10 minutes late", timestamp: "1788436000000", transport: "sms", participants: fixtureResendParticipants, status: "failed-before-submit", statusAt: "1788436030000", attachments: [], sendRecovery: { kind: "not-sent", canSendAgain: true } },
  { id: "fixture-resend-unconfirmed", revision: "1", sender: "self", body: "Can you bring the charger?", timestamp: "1788436060000", transport: "sms", participants: fixtureResendParticipants, status: "gateway-persisted", statusAt: "1788436090000", attachments: [], sendRecovery: { kind: "unconfirmed-removed", canSendAgain: true } },
  { id: "fixture-resend-pair-a", revision: "1", sender: "self", body: "Did the parcel arrive?", timestamp: "1788436120000", transport: "sms", participants: fixtureResendParticipants, status: "gateway-persisted", statusAt: "1788436150000", attachments: [], sendRecovery: { kind: "unconfirmed-removed", canSendAgain: false, sentAgain: { messageId: "fixture-resend-pair-b" } }, sentAgain: { messageId: "fixture-resend-pair-b" } },
  { id: "fixture-resend-pair-b", revision: "1", sender: "self", body: "Did the parcel arrive?", timestamp: "1788436180000", transport: "sms", participants: fixtureResendParticipants, status: "server-accepted", statusAt: "1788436200000", attachments: [] },
  { id: "fixture-resend-delivered-a", revision: "1", sender: "self", body: "Table for four at 7?", timestamp: "1788436240000", transport: "sms", participants: fixtureResendParticipants, status: "gateway-persisted", statusAt: "1788436270000", attachments: [], sendRecovery: { kind: "unconfirmed-removed", canSendAgain: false, sentAgain: { messageId: "fixture-resend-delivered-b" } }, sentAgain: { messageId: "fixture-resend-delivered-b" } },
  { id: "fixture-resend-delivered-b", revision: "1", sender: "self", body: "Table for four at 7?", timestamp: "1788436300000", transport: "sms", participants: fixtureResendParticipants, status: "delivery-confirmed", statusAt: "1788436330000", attachments: [] },
  { id: "fixture-resend-triple-a", revision: "1", sender: "self", body: "Bring the blue folder.", timestamp: "1788436360000", transport: "sms", participants: fixtureResendParticipants, status: "gateway-persisted", statusAt: "1788436390000", attachments: [], sendRecovery: { kind: "unconfirmed-removed", canSendAgain: false, sentAgain: { messageId: "fixture-resend-triple-b" } }, sentAgain: { messageId: "fixture-resend-triple-b" } },
  { id: "fixture-resend-triple-b", revision: "1", sender: "self", body: "Bring the blue folder.", timestamp: "1788436420000", transport: "sms", participants: fixtureResendParticipants, status: "failed-before-submit", statusAt: "1788436450000", attachments: [], sendRecovery: { kind: "not-sent", canSendAgain: false, sentAgain: { messageId: "fixture-resend-triple-c" } }, sentAgain: { messageId: "fixture-resend-triple-c" } },
  { id: "fixture-resend-triple-c", revision: "1", sender: "self", body: "Bring the blue folder.", timestamp: "1788436480000", transport: "sms", participants: fixtureResendParticipants, status: "failed-before-submit", statusAt: "1788436510000", attachments: [], sendRecovery: { kind: "not-sent", canSendAgain: true } },
  { id: "fixture-resend-gap-a", revision: "1", sender: "self", body: "Is the 3pm still on?", timestamp: "1788436540000", transport: "sms", participants: fixtureResendParticipants, status: "gateway-persisted", statusAt: "1788436570000", attachments: [], sendRecovery: { kind: "unconfirmed-removed", canSendAgain: false, sentAgain: { messageId: "fixture-resend-gap-copy" } }, sentAgain: { messageId: "fixture-resend-gap-copy" } },
  { id: "fixture-resend-gap-reply", revision: "1", sender: "other", senderAddress: "+15555550188", body: "Yes, see you then.", timestamp: "1788436600000", transport: "sms", attachments: [] },
  { id: "fixture-resend-gap-copy", revision: "1", sender: "self", body: "Is the 3pm still on?", timestamp: "1788436660000", transport: "sms", participants: fixtureResendParticipants, status: "server-accepted", statusAt: "1788436690000", attachments: [] },
];
fixtureSnapshot.conversations.push(fixtureConversation({ id: "conv-resend", name: "Resend states", preview: "Is the 3pm still on?", unread: 0, participants: fixtureResendParticipants, messages: fixtureResendMessages }));

/** Fixture drafts keyed by conversation ID; mirrors the native compose-draft save contract (session.rs). */
const fixtureDrafts = new Map<string, Draft>();
const fixtureDraftRedirects = new Map<string, string>();
/** The conversation each redirected draft ID was recorded under, so a pairing with another conversation is refused. */
const fixtureDraftRedirectSources = new Map<string, string>();
/** Merged-away conversation ID to its survivor; requests for the former resolve to the latter, as the core does. */
const fixtureRedirects = new Map<string, string>();
const fixtureToneOverrides = new Map<string, number>();
let fixtureCreated = 0;
let fixturePhoneApproved = false;
let fixtureMcpEnabled = false;
let fixtureMcpGeneration = 0;
const fixtureMcpGrants = [{ id: "11111111-1111-4111-8111-111111111111", clientName: "Fixture assistant", scopes: ["conversations:read" as const], createdAt: "Fixture", lastUsedAt: null }];
const fixtureWebhooks: WebhookView[] = [
  { id: "22222222-2222-4222-8222-222222222222", name: "Home Assistant", nameIsDerived: false, url: "https://home.example.com/peppy", events: ["message.received"], filterMode: "all", filter: [], paused: false, createdAt: "2026-11-01T12:00:00Z", lastDeliveryState: "delivered", lastDeliveryAt: "2026-11-07T12:00:00Z", lastStatusCode: 200, lastError: null, pendingDeliveries: 0 },
  { id: "33333333-3333-4333-8333-333333333333", name: "Zapier: Alice & Bob", nameIsDerived: false, url: "https://hooks.zapier.com/example", events: ["message.received"], filterMode: "only", filter: [{ address: "+12025550123", label: "Alice", contactId: null, bookId: null }, { address: "+12025550124", label: "Bob", contactId: null, bookId: null }], paused: false, createdAt: "2026-11-02T12:00:00Z", lastDeliveryState: "failed", lastDeliveryAt: "2026-11-07T12:00:00Z", lastStatusCode: 503, lastError: "http_503", pendingDeliveries: 1 },
  { id: "44444444-4444-4444-8444-444444444444", name: "n8n triage", nameIsDerived: false, url: "https://n8n.example.com/webhook/triage", events: ["message.received"], filterMode: "except", filter: [{ address: "+12025550125", label: "Mina", contactId: null, bookId: null }], paused: true, createdAt: "2026-11-03T12:00:00Z", lastDeliveryState: "never", lastDeliveryAt: null, lastStatusCode: null, lastError: null, pendingDeliveries: 0 },
];
let fixtureWebhookSequence = 4;
const fixtureWebhookSecrets = new Map(fixtureWebhooks.map((webhook) => [webhook.id, `whsec_fixture_${webhook.id.replaceAll("-", "")}`]));
const fixtureWebhook = (input: WebhookInput, id: string): WebhookView => ({ id, name: input.name?.trim() || new URL(input.url).hostname.replace(/^www\./, ""), nameIsDerived: !input.name?.trim(), url: input.url, events: [...input.events], filterMode: input.filterMode, filter: input.filter.map(entry => ({ ...entry })), paused: input.paused, createdAt: "2026-11-07T12:00:00Z", lastDeliveryState: "never", lastDeliveryAt: null, lastStatusCode: null, lastError: null, pendingDeliveries: 0 });
const fixtureError = (code: string, message: string): BridgeError => ({ code, message });
const FIXTURE_CONTACT_PAGE_SIZE = 200;
const FIXTURE_CONTACT_THROUGH_MAX = 2_000;
/** Browser-only pause so contact loading states show in screenshots; tests stay fast. */
const fixtureContactLatency = async () => {
  if (import.meta.env.MODE !== "test") await new Promise(resolve => setTimeout(resolve, 600));
};
const fixtureNamedContacts = (bookId: string): ContactView[] => [{ id: "contact-aurora", bookId, revision: "1", displayName: "Aurora Chen", givenName: "Aurora", familyName: "Chen", phones: [{ label: "mobile", number: "+12025550123" }], emails: [{ label: "work", address: "aurora@example.com" }], addresses: [], organization: "Northstar", title: "Director", notes: "Prefers SMS", pendingEditId: "edit-aurora", pendingEditState: "pending", pendingEditSummary: "Phone number update" }, { id: "contact-river", bookId, revision: "1", displayName: "River Park", givenName: "River", familyName: "Park", phones: [{ label: "mobile", number: "+12025550124" }], emails: [], addresses: [] }, { id: "contact-mina", bookId, revision: "1", displayName: "Mina Torres", givenName: "Mina", familyName: "Torres", phones: [{ label: "work", number: "+12025550125" }], emails: [], addresses: [] }];
const fixtureFirstNames = ["Ava", "Benjamin", "Chloe", "Diego", "Elena", "Farid", "Grace", "Hiroshi", "Isla", "Jamal", "Keiko", "Liam", "Maya", "Noah", "Olivia", "Priya", "Quentin", "Rosa", "Samir", "Tessa", "Uma", "Victor", "Wren", "Ximena", "Yusuf", "Zoe", "Émile", "Ingrid", "Mateo", "Ngozi"];
const fixtureLastNames = ["Abbott", "Bianchi", "Carver", "Delgado", "Eriksen", "Fontaine", "Gallagher", "Haddad", "Ishikawa", "Jensen", "Kowalski", "Lindqvist", "Moreau", "Nakamura", "Okafor", "Patel", "Quinn", "Rossi", "Schmidt", "Tanaka", "Underwood", "Vasquez", "Whitfield", "Yamamoto", "Zimmer", "Ångström", "Brandt", "Costa", "Dubois", "Fernandes"];
const fixtureNicknames = ["Coach", "Bean", "Sparky", "Mags", "Doc", "Juno"];
const fixtureOrganizations = ["Brightline Dental", "Northwind Plumbing", "Juniper Bakery", "Halcyon Gym", "Summit Auto Care", "Pinecrest Vet"];
const fixturePhotoColors = ["#4f7cff", "#e4572e", "#29a19c", "#f3a712", "#8e5ea2", "#17bebb"];
/** A tiny inline person silhouette on a coloured tile; `<img>` renders SVG data URLs. */
const fixturePhotoDataUrl = (index: number) => `data:image/svg+xml;utf8,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" fill="${fixturePhotoColors[index % fixturePhotoColors.length]}"/><circle cx="32" cy="25" r="11" fill="#fff" fill-opacity=".9"/><path d="M12 60c3-13 13-19 20-19s17 6 20 19z" fill="#fff" fill-opacity=".9"/></svg>`)}`;
const fixtureAsciiSlug = (value: string) => value.normalize("NFD").replace(/\p{Diacritic}/gu, "").toLowerCase();
/**
 * Deterministic generated contact `index` of a fixture book. Names are a pair walk over the two name arrays, so
 * every name pair is distinct; a few index classes become organization, nickname, team, or given-name-only contacts.
 */
const fixtureGeneratedContact = (bookId: string, index: number, phonePrefix: string): ContactView => {
  const id = `contact-${bookId.replace("book-", "")}-${String(index).padStart(3, "0")}`;
  const given = fixtureFirstNames[index % fixtureFirstNames.length];
  const family = fixtureLastNames[(index * 7 + Math.floor(index / fixtureFirstNames.length)) % fixtureLastNames.length];
  const phoneCount = [1, 1, 2, 1, 3, 1, 2, 1, 1, 4][index % 10];
  const phones = Array.from({ length: phoneCount }, (_, slot) => ({ label: ["mobile", "work", "home", "other"][slot], number: `${phonePrefix}${(slot + 1) * 1000 + index}` }));
  const shared: ContactView = { id, bookId, revision: "1", displayName: given, phones, emails: [], addresses: [], ...(index % 6 === 0 ? { photoDataUrl: fixturePhotoDataUrl(index) } : {}) };
  if (index % 17 === 4) {
    const organization = fixtureOrganizations[index % fixtureOrganizations.length];
    return { ...shared, displayName: organization, organization };
  }
  if (index % 19 === 6) {
    const nickname = fixtureNicknames[index % fixtureNicknames.length];
    return { ...shared, displayName: nickname, nickname };
  }
  if (index % 31 === 9) {
    const organization = fixtureOrganizations[(index + 1) % fixtureOrganizations.length];
    return { ...shared, displayName: `${organization} (Team)`, organization };
  }
  if (index % 11 === 3) return { ...shared, displayName: given, givenName: given };
  const organization = index % 6 === 1 ? fixtureOrganizations[index % fixtureOrganizations.length] : undefined;
  const emails = index % 5 === 0 ? [{ label: "work", address: `${fixtureAsciiSlug(given)}.${fixtureAsciiSlug(family)}@example.com` }] : [];
  return { ...shared, displayName: `${given} ${family}`, givenName: given, familyName: family, emails, ...(organization ? { organization } : {}) };
};
const fixtureContactRowsByBook = new Map<string, ContactView[]>([
  ["book-pixel8", [...fixtureNamedContacts("book-pixel8"), ...Array.from({ length: 427 }, (_, index) => fixtureGeneratedContact("book-pixel8", index, "+1801555"))]],
  ["book-phone-retired", Array.from({ length: 25 }, (_, index) => fixtureGeneratedContact("book-phone-retired", index, "+1206555"))],
  ["book-iphone-retired", Array.from({ length: 12 }, (_, index) => fixtureGeneratedContact("book-iphone-retired", index, "+1415555"))],
]);
const fixtureContactRows = (bookId: string): ContactView[] => fixtureContactRowsByBook.get(bookId) ?? [];
/** Removes a fixture book with its rows and lookup state; returns the removed book. */
const dropFixtureContactBook = (index: number): ContactBookView => {
  const [book] = fixtureContactBooks.splice(index, 1);
  fixtureContactRowsByBook.delete(book.id);
  fixtureLookupExcludedBookIds.delete(book.id);
  return book;
};
const fixtureContactBooks: ContactBookView[] = [{ id: "book-pixel8", deviceName: "Android phone", state: "active", capabilities: { canWrite: true, canDelete: true, canRestore: true, supportsNotes: true, supportsPhoto: true, supportsBirthday: true, canSync: true }, ownerDeviceId: "device-pixel8", contactCount: fixtureContactRows("book-pixel8").length, defaultAccountLabel: "Google, aurora@example.com", lastSyncAt: "Just now", pendingEditCount: 1 }, { id: "book-phone-retired", deviceName: "Phone", state: "retired", capabilities: { canWrite: false, canDelete: false, supportsNotes: false, supportsPhoto: true, canSync: false }, sourceRevoked: true, ownerDeviceId: "device-old-iphone", contactCount: fixtureContactRows("book-phone-retired").length, lastSyncAt: "3 days ago", pendingEditCount: 0 }, { id: "book-iphone-retired", deviceName: "iPhone", state: "retired", capabilities: { canWrite: false, canDelete: false, supportsNotes: false, supportsPhoto: true, canSync: false }, ownerDeviceId: "device-iphone", contactCount: fixtureContactRows("book-iphone-retired").length, lastSyncAt: "2 weeks ago", pendingEditCount: 0 }];
/** The fixture book's contacts in the requested order; `list_contacts` and `list_contacts_page` share it. */
const sortedFixtureContacts = (bookId: string, query: string, sort: ContactSort): ContactView[] => {
  const contacts = fixtureContactRows(bookId);
  const sortKey: "givenName" | "familyName" = sort.key === "given" ? "givenName" : "familyName";
  const otherSortKey: "givenName" | "familyName" = sort.key === "given" ? "familyName" : "givenName";
  const direction = sort.direction === "desc" ? -1 : 1;
  const compareText = (left: string, right: string) => left < right ? -1 : left > right ? 1 : 0;
  const sortParts = (contact: ContactView) => {
    const selected = (contact[sortKey] ?? "").trim().toLowerCase();
    const other = (contact[otherSortKey] ?? "").trim().toLowerCase();
    const display = contact.displayName.trim().toLowerCase();
    return { selected, other, display, primary: selected || other || display };
  };
  return contacts.filter(contact => !query || `${contact.displayName} ${contact.phones.map(phone => phone.number).join(" ")}`.toLowerCase().includes(query.toLowerCase())).sort((left, right) => {
    const leftParts = sortParts(left);
    const rightParts = sortParts(right);
    if (!leftParts.primary || !rightParts.primary) return !leftParts.primary && !rightParts.primary ? compareText(left.id, right.id) : !leftParts.primary ? 1 : -1;
    return direction * (compareText(leftParts.primary, rightParts.primary) || compareText(leftParts.other, rightParts.other) || compareText(leftParts.display, rightParts.display)) || compareText(left.id, right.id);
  });
};
/** Opaque to callers; the fixture encodes the row offset of the next page. */
const encodeFixtureContactCursor = (offset: number) => btoa(`fixture-offset:${offset}`);
const decodeFixtureContactCursor = (cursor: string | undefined): number => {
  if (cursor === undefined) return 0;
  const match = /^fixture-offset:(\d+)$/.exec(atob(cursor));
  if (!match) throw fixtureError("invalid-cursor", "The contact page cursor is invalid.");
  return Number(match[1]);
};
/** Every live fixture contact, for local contact search. */
const fixtureSearchContacts = () => [...fixtureContactRowsByBook].flatMap(([bookId, rows]) => rows.map(row => ({ id: row.id, bookId, title: row.displayName, phones: row.phones.map(phone => phone.number), organization: row.organization })));
const fixtureSearchContactHit = (contact: ReturnType<typeof fixtureSearchContacts>[number], query: string): LocalSearchHit & { kind: "contact" } => {
  const bookLabel = fixtureContactBooks.find(book => book.id === contact.bookId)?.deviceName;
  const matchSnippet = contact.phones.find(phone => phone.toLowerCase().includes(query));
  const phoneMatch = !contact.title.toLowerCase().includes(query) && matchSnippet !== undefined ? { matchField: "Phone", matchSnippet } : {};
  return {
    kind: "contact",
    bookId: contact.bookId,
    contactId: contact.id,
    title: contact.title,
    subtitle: contact.phones[0] ?? "",
    phones: contact.phones.slice(0, 3),
    phoneCount: contact.phones.length,
    ...(contact.organization ? { organization: contact.organization } : {}),
    ...(bookLabel ? { bookLabel } : {}),
    ...phoneMatch,
  };
};
const fixtureSearch = (input: LocalSearchRequest): LocalSearchPage => {
  const query = input.query.trim().toLocaleLowerCase();
  if (!query) return { query: input.query, items: [], indexState: "ready", hasMore: { conversation: false, message: false, contact: false } };
  const limit = Math.min(input.limit ?? 6, 50);
  const accepts = (kind: "conversation" | "message" | "contact") => !input.kind || input.kind === "all" || input.kind === kind;
  const conversations = fixtureSnapshot.conversations.filter(item => `${item.name} ${item.participants?.join(" ") ?? ""}`.toLocaleLowerCase().includes(query)).map(item => ({ kind: "conversation" as const, conversationId: item.id, title: item.name, subtitle: item.preview })).slice(0, limit);
  const messages = fixtureSnapshot.conversations.flatMap(conversation => conversation.messages.filter(message => `${message.body} ${message.subject ?? ""}`.toLocaleLowerCase().includes(query)).map(message => ({ kind: "message" as const, conversationId: conversation.id, messageId: message.id, title: conversation.name, snippet: message.body, timestamp: message.timestamp }))).slice(0, limit);
  const contacts = fixtureSearchContacts().filter(contact => `${contact.title} ${contact.phones.join(" ")}`.toLocaleLowerCase().includes(query)).map(contact => fixtureSearchContactHit(contact, query)).slice(0, limit);
  const items = [...(accepts("conversation") ? conversations : []), ...(accepts("message") ? messages : []), ...(accepts("contact") ? contacts : [])];
  return { query: input.query, items, indexState: "ready", hasMore: { conversation: false, message: false, contact: false } };
};
/** Listeners the app refreshes from. The fixture publishes after each reaction change, as the core does. */
const fixtureChangeListeners = new Set<() => void>();
const fixturePluginsChangedListeners = new Set<() => void>();
/** Fires the `peppy://plugins-changed` listeners, as a background update check does. */
export function emitFixturePluginsChangedForTests(): void {
  for (const listener of fixturePluginsChangedListeners) listener();
}
const publishFixtureChange = () => { fixtureChangeListeners.forEach(listener => listener()); };

const fixtureMessageWindow = (input: MessageWindowRequest): MessageWindow => {
  const conversation = fixtureSnapshot.conversations.find(item => item.id === input.conversationId);
  if (!conversation) throw fixtureError("not-found", "The requested stored item was not found.");
  if (input.direction === "refresh") return { conversationId: conversation.id, messages: conversation.messages.filter(message => input.messageIds.includes(message.id)), hasOlder: false, hasNewer: false };
  const anchor = conversation.messages.findIndex(message => message.id === input.messageId);
  if (anchor < 0) throw fixtureError("not-found", "The requested stored item was not found.");
  const start = input.direction === "older" ? Math.max(0, anchor - 50) : input.direction === "newer" ? anchor + 1 : Math.max(0, anchor - 24);
  const end = input.direction === "older" ? anchor : Math.min(conversation.messages.length, start + 50);
  return { conversationId: conversation.id, messages: conversation.messages.slice(start, end), hasOlder: start > 0, hasNewer: end < conversation.messages.length };
};
const canonicalRecipients = (recipientIds: string[]) => [...new Set(recipientIds.map(canonicalRecipientAddress).filter(Boolean))];
const recipientSetKey = (recipientIds: string[]) => canonicalRecipients(recipientIds).sort().join("\n");
const sameRecipientSet = (left: string[], right: string[]) => recipientSetKey(left) === recipientSetKey(right);
const isEstablishedFixtureConversation = (conversationId: string) => fixtureSnapshot.conversations.some((conversation) => conversation.id === conversationId);
/** Draft IDs whose draft carries a compose intent. A conversation row reports the flag of its own draft (load_state). */
const fixtureComposeIntentDraftIds = new Set<string>();
const FIXTURE_RECIPIENT_PATTERN = /^\+[1-9]\d{6,14}$/;
/** Compose intents and returns need an established conversation: listed, with stored history. */
const hasFixtureHistory = (conversationId: string) => (fixtureSnapshot.conversations.find((conversation) => conversation.id === conversationId)?.messages.length ?? 0) > 0;
const fixtureDraftHasIntent = (draft: Draft | undefined) => Boolean(draft && fixtureComposeIntentDraftIds.has(draft.id));
/** Canonical, de-duplicated recipients of a compose intent. An empty, oversized or malformed list is `invalid-request`. */
/** The stored vector of a compose intent, normalized as a save stores it; an empty, oversized or malformed list is `invalid-request`. */
const fixtureIntentRecipients = (recipientIds: string[]) => {
  const canonical = recipientIds.map(canonicalRecipientAddress);
  if (!canonical.length || canonical.length > 20 || !canonical.every(id => FIXTURE_RECIPIENT_PATTERN.test(id))) throw fixtureError("invalid-request", "Invalid compose intent.");
  return [...new Set(nativeFixtureRecipients(recipientIds))];
};
/** The latest message time of a conversation, for ordering matches; an unreadable time sorts as oldest. */
const fixtureLastActivity = (conversation: ConversationView) => Math.max(0, ...conversation.messages.map((message) => Number(message.timestamp) || 0));
/**
 * The conversation a recipient set lands on, in native order (conversation_for_compose_recipients): the newest conversation
 * with history whose participants match, unless that is the source; otherwise the newest stored draft elsewhere whose
 * recipients match. A listed row with no history is never chosen by its participants alone.
 */
const fixtureComposeDestination = (recipientIds: string[], sourceConversationId?: string) => {
  // Listed later means inserted later, so on an equal latest time the later-listed conversation is the newer one (native local_order).
  const newestHistory = [...fixtureSnapshot.conversations]
    .reverse()
    .filter((conversation) => conversation.messages.length > 0 && sameRecipientSet(conversation.participants ?? [], recipientIds))
    .sort((a, b) => fixtureLastActivity(b) - fixtureLastActivity(a))[0];
  if (newestHistory && newestHistory.id !== sourceConversationId) return newestHistory.id;
  return [...fixtureDrafts.values()]
    .reverse()
    .filter((draft) => draft.conversationId !== sourceConversationId && sameRecipientSet(draft.recipientIds, recipientIds))
    .sort((a, b) => (fixtureIssueOrder.get(b.id) ?? 0) - (fixtureIssueOrder.get(a.id) ?? 0))[0]?.conversationId;
};
/** The group name a draft keeps: only a draft to two or more recipients has one, and a blank name is no name. */
const fixtureDraftGroupName = (name: string | undefined, recipientCount: number) => (recipientCount > 1 && name?.trim() ? name : undefined);
/** Both texts one blank line apart when both are present, as merge_draft_text in crates/client-core/src/lib.rs joins them. */
const mergeDraftText = (target: string, incoming: string) => target && incoming ? `${target}\n\n${incoming}` : target + incoming;
/** The next revision, computed on the decimal string so a large revision keeps its precision. */
const nextRevision = (revision: string) => (BigInt(revision) + 1n).toString();
/** The recipients a draft stores, read as normalize_recipient does in crates/desktop-api/src/compose.rs; an invalid one is refused. */
const nativeFixtureRecipients = (recipientIds: string[]) => recipientIds.map((value) => {
  const compact = value.trim().replace(/[ \-().]/g, "");
  const plus = compact.startsWith("+");
  const digits = plus ? compact.slice(1) : compact;
  if (digits.length < 3 || digits.length > 15 || !/^\d+$/.test(digits)) throw fixtureError("invalid-recipient", "Recipients must be phone numbers (international +CC format, national digits, or a short code). Other address types are not supported.");
  return plus ? `+${digits}` : digits;
});
const mergeAttachmentIds = (target: string[], incoming: string[]) => [...new Set([...target, ...incoming])];
/** Every draft ID this fixture has issued, or retired by a move or discard: none is handed out again, seeded or not. */
const fixtureIssuedDraftIds = new Set<string>();
/** The issue sequence of each minted draft, the order native `local_order` gives. */
const fixtureIssueOrder = new Map<string, number>();
let fixtureIssues = 0;
/** The conversation's first draft is `draft-fixture-<conversation>`; a later one takes the smallest unused `-n` suffix. */
const mintFixtureDraftId = (conversationId: string) => {
  const base = `draft-fixture-${conversationId}`;
  const taken = (id: string) => fixtureIssuedDraftIds.has(id) || [...fixtureDrafts.values()].some((draft) => draft.id === id);
  let id = base;
  for (let suffix = 2; taken(id); suffix++) id = `${base}-${suffix}`;
  fixtureIssuedDraftIds.add(id);
  fixtureIssueOrder.set(id, ++fixtureIssues);
  return id;
};
const newFixtureDraft = (conversationId: string): Draft => ({
  id: mintFixtureDraftId(conversationId),
  conversationId,
  text: "",
  recipientIds: [],
  attachmentIds: [],
  revision: "0",
});
const fixtureMovedError = (target: Draft) => ({
  code: "draft-moved",
  message: "Draft moved to an existing unsent draft; its content was preserved.",
  conversationId: target.conversationId,
  draftId: target.id,
  currentRevision: target.revision,
  details: { conversationId: target.conversationId, draftId: target.id, currentRevision: target.revision },
});
const fixtureMovedDraft = (id: string): Draft | undefined => {
  const targetId = fixtureDraftRedirects.get(id);
  return targetId ? [...fixtureDrafts.values()].find(draft => draft.id === targetId) : undefined;
};
/**
 * A draft ID that is no longer live. Paired with a conversation other than the one it was recorded under, it is
 * invalid-draft (native validate_draft_source); otherwise a redirect is reported as draft-moved.
 */
const refuseFixtureMovedId = (id: string, conversationId: string) => {
  const source = fixtureDraftRedirectSources.get(id);
  if (source !== undefined && conversationId && conversationId !== source) throw fixtureError("invalid-draft", "The draft does not belong to this conversation.");
  const moved = fixtureMovedDraft(id);
  if (moved) throw fixtureMovedError(moved);
};
const fixtureAccount = (): HostedAccountView => ({ available: true, signedIn: false, accountLabel: null, classification: null, entitlement: null, access: null, hasVault: false, resumable: false, providers: ["apple", "google"] });
/** Display-only fixture views deliberately have no reducer or event transition logic. */
const cannedHostedView = (screen = "welcome", scenario = "new"): HostedPreviewView => ({
  scenario, screen, accountState: screen === "welcome" ? "anonymous" : "signed_in", entitlementState: screen === "lapsed" ? "expired" : "active", approvalState: screen === "approval" ? "pending" : "none", unlocked: screen === "settings", rejected: false,
  statusKey: screen === "subscription_verifying" ? "hosted_purchase_verifying" : screen === "purchase_pending" ? "hosted_purchase_pending" : null, localError: null, operationId: screen === "provisioning" ? "preview-operation" : null,
  fixture: { accountLabel: screen === "welcome" ? null : "Preview account", signInProvider: null, subscription: screen === "signin" || screen === "welcome" ? null : { displayPrice: "$4.99/month · Preview price", status: "active" }, approvalCode: screen === "join" || screen === "approval" ? "418 207" : null, hostedOrigin: screen === "welcome" || screen === "signin" ? null : "preview.peppy.pro (preview)" },
  scenarios: ["new", "store_unavailable", "provision_retry", "join", "lapsed"],
});
const fixtureConversationIds = () => [...fixtureSnapshot.conversations.map(c => c.id), ...fixtureDrafts.keys()];
/** Draft-only conversations are listed like the host lists them. */
const fixtureDraftConversations = (): ConversationView[] => [...fixtureDrafts.values()]
  .filter(draft => !fixtureSnapshot.conversations.some(c => c.id === draft.conversationId))
  .map(draft => fixtureConversation({ id: draft.conversationId, name: draft.recipientIds.join(", ") || "New message", preview: draft.text ? `Draft: ${draft.text.slice(0, 80)}` : "Draft", unread: 0, messages: [], draftOnly: true, composeIntent: true, recipientlessDraft: draft.recipientIds.length === 0 }));
/**
 * Empty draft ID: create the draft (or attach to the conversation's existing one); an empty
 * conversation ID also creates a new conversation. Saves are CAS on a numeric revision.
 */
const fixtureSave = (input: DraftInput): Draft => {
  if (!/^\d+$/.test(input.expectedRevision)) throw fixtureError("invalid-draft", "The draft revision is invalid.");
  const recipientIds = nativeFixtureRecipients(input.recipientIds);
  const source = input.id ? [...fixtureDrafts.values()].find((draft) => draft.id === input.id) : undefined;
  if (input.id && !source) {
    refuseFixtureMovedId(input.id, input.conversationId);
    throw fixtureError("not-found", "The requested stored item was not found.");
  }
  if (source && input.conversationId && input.conversationId !== source.conversationId) throw fixtureError("invalid-draft", "The draft does not belong to this conversation.");
  // The draft this save writes to: the ID's draft, or else the explicit conversation's own draft.
  const anchor = source ?? (input.conversationId ? fixtureDrafts.get(input.conversationId) : undefined);
  if (anchor && anchor.revision !== input.expectedRevision) throw fixtureError("stale-draft", `The draft changed elsewhere (current revision ${anchor.revision}); both versions were kept.`);
  if (Boolean(input.gatewayId) !== Boolean(input.simId)) throw fixtureError("invalid-route", "Select a gateway and SIM together.");
  return anchor ? saveAnchoredFixtureDraft(anchor, input, recipientIds) : saveNewFixtureDraft(input, recipientIds);
};

/** A save to a stored draft: a compose or history-less draft moves on a real recipient change; any other save stays put. */
const saveAnchoredFixtureDraft = (anchor: Draft, input: DraftInput, recipientIds: string[]): Draft => {
  const composing = fixtureDraftHasIntent(anchor) || !hasFixtureHistory(anchor.conversationId);
  if (composing && !recipientIds.length && anchor.recipientIds.length && fixtureOtherRecipientlessDraft(anchor.id)) {
    throw fixtureError("recipientless-draft-exists", "A recipientless draft already exists.");
  }
  const changed = composing && recipientIds.length > 0 && !sameRecipientSet(anchor.recipientIds, recipientIds);
  const destination = changed
    ? fixtureComposeDestination(recipientIds, anchor.conversationId) ?? (hasFixtureHistory(anchor.conversationId) ? `conv-fixture-new-${++fixtureCreated}` : undefined)
    : undefined;
  if (destination) {
    // A compose move carries the intent to its destination, as the native move sets draft_only.
    const moving = { text: input.text, attachmentIds: input.attachmentIds, recipientIds, gatewayId: input.gatewayId, simId: input.simId, groupName: fixtureDraftGroupName(input.groupName, recipientIds.length) };
    const moved = moveFixtureDraft(anchor, moving, destination);
    fixtureComposeIntentDraftIds.add(moved.id);
    return moved;
  }
  const saved: Draft = {
    id: anchor.id,
    conversationId: anchor.conversationId,
    text: input.text,
    recipientIds,
    attachmentIds: input.attachmentIds,
    gatewayId: input.gatewayId || anchor.gatewayId,
    simId: input.simId || anchor.simId,
    groupName: fixtureDraftGroupName(input.groupName, recipientIds.length),
    revision: nextRevision(anchor.revision),
  };
  fixtureDrafts.set(saved.conversationId, saved);
  if (!hasFixtureHistory(saved.conversationId)) fixtureComposeIntentDraftIds.add(saved.id);
  return saved;
};

/** A first save with no stored draft: an explicit conversation keeps it; otherwise the native create and reuse rules apply. */
const saveNewFixtureDraft = (input: DraftInput, recipientIds: string[]): Draft => {
  const matching = !input.conversationId && recipientIds.length ? fixtureComposeDestination(recipientIds) : undefined;
  if (!input.conversationId) {
    const reusable = recipientIds.length
      ? (matching ? fixtureDrafts.get(matching) : undefined)
      : [...fixtureDrafts.values()].find((draft) => !isEstablishedFixtureConversation(draft.conversationId) && !draft.recipientIds.length);
    if (reusable) {
      if (input.text || input.attachmentIds.length) throw fixtureMovedError(reusable);
      return recipientIds.length ? establishFixtureIntent(reusable, recipientIds) : reusable;
    }
  }
  if (input.expectedRevision !== "0") throw fixtureError("stale-draft", "The draft changed elsewhere (current revision 0); both versions were kept.");
  const conversationId = input.conversationId || matching || `conv-fixture-new-${++fixtureCreated}`;
  const saved: Draft = {
    id: mintFixtureDraftId(conversationId),
    conversationId,
    text: input.text,
    recipientIds,
    attachmentIds: input.attachmentIds,
    gatewayId: input.gatewayId,
    simId: input.simId,
    groupName: fixtureDraftGroupName(input.groupName, recipientIds.length),
    revision: "1",
  };
  fixtureDrafts.set(conversationId, saved);
  // A compose that starts with no conversation carries the intent, even onto established history (native insert_initial_draft).
  if (!input.conversationId || !hasFixtureHistory(conversationId)) fixtureComposeIntentDraftIds.add(saved.id);
  return saved;
};

/** One move, for a recipient change or a return. An existing destination keeps its ID at its revision plus one; otherwise a fresh ID takes the source's revision plus one. */
const moveFixtureDraft = (source: Draft, moving: Pick<Draft, "text" | "attachmentIds" | "recipientIds" | "gatewayId" | "simId" | "groupName">, destinationConversationId: string): Draft => {
  const destination = fixtureDrafts.get(destinationConversationId);
  // The submitted name replaces the destination's, as native merge and move store it; a return passes none.
  const saved: Draft = destination
    ? {
        id: destination.id,
        conversationId: destinationConversationId,
        text: mergeDraftText(destination.text, moving.text),
        recipientIds: moving.recipientIds,
        attachmentIds: mergeAttachmentIds(destination.attachmentIds, moving.attachmentIds),
        gatewayId: moving.gatewayId || destination.gatewayId,
        simId: moving.simId || destination.simId,
        groupName: moving.groupName,
        revision: nextRevision(destination.revision),
      }
    : {
        id: mintFixtureDraftId(destinationConversationId),
        conversationId: destinationConversationId,
        text: moving.text,
        recipientIds: moving.recipientIds,
        attachmentIds: moving.attachmentIds,
        gatewayId: moving.gatewayId || source.gatewayId,
        simId: moving.simId || source.simId,
        groupName: moving.groupName,
        revision: nextRevision(source.revision),
      };
  fixtureDrafts.delete(source.conversationId);
  fixtureIssuedDraftIds.add(source.id);
  for (const [id, targetId] of fixtureDraftRedirects) {
    if (targetId === source.id) fixtureDraftRedirects.set(id, saved.id);
  }
  fixtureDraftRedirects.set(source.id, saved.id);
  fixtureDraftRedirectSources.set(source.id, source.conversationId);
  if (source.id !== saved.id) fixtureComposeIntentDraftIds.delete(source.id);
  fixtureDrafts.set(destinationConversationId, saved);
  return saved;
};

/** Native establish_addressed_intent: an intent that already holds this exact vector is kept; otherwise the vector is stored at the next revision. */
const establishFixtureIntent = (draft: Draft, recipientIds: string[]): Draft => {
  if (fixtureDraftHasIntent(draft) && JSON.stringify(draft.recipientIds) === JSON.stringify(recipientIds)) return draft;
  const saved: Draft = { ...draft, recipientIds, revision: nextRevision(draft.revision) };
  fixtureDrafts.set(saved.conversationId, saved);
  fixtureComposeIntentDraftIds.add(saved.id);
  return saved;
};

/** A history-less, recipientless draft other than this one: the native refusal's rival (recipientless_draft). */
const fixtureOtherRecipientlessDraft = (excludeId: string) => [...fixtureDrafts.values()].find((draft) => draft.id !== excludeId && !draft.recipientIds.length && !hasFixtureHistory(draft.conversationId));
let fixtureNotificationSound = false;
const FIXTURE_DIAGNOSTICS_LIMIT_BYTES = 4 * 1024 * 1024;
const FIXTURE_DIAGNOSTICS_GROWTH_BYTES = 64 * 1024;
const initialFixtureDiagnostics = (): DiagnosticsState => ({ enabled: false, retainedBytes: 1.5 * 1024 * 1024, limitBytes: FIXTURE_DIAGNOSTICS_LIMIT_BYTES, droppedEvents: 0, storageError: false, canSendReport: false, canAutoShare: false, autoShareEnabled: false });
let fixtureDiagnostics = initialFixtureDiagnostics();
/** Recording grows the retained log on each read, capped at the limit, as a real writer would. */
const readFixtureDiagnostics = (): DiagnosticsState => {
  if (fixtureDiagnostics.enabled) fixtureDiagnostics = { ...fixtureDiagnostics, retainedBytes: Math.min(fixtureDiagnostics.limitBytes, fixtureDiagnostics.retainedBytes + FIXTURE_DIAGNOSTICS_GROWTH_BYTES) };
  return { ...fixtureDiagnostics };
};
/** Restores the seeded fixture state; tests call it between cases. */
export function resetFixtureDiagnosticsForTests(): void {
  fixtureDiagnostics = initialFixtureDiagnostics();
}
let fixtureNotificationPersistence: NotificationPersistence = { seconds: 5 };
let fixtureNotificationQuickReply = false;
// Connected apps (ux.md §7–§8): a ready WhatsApp connector with one connected and one bad-credentials account.
const fixtureWhatsAppNetwork = { id: "whatsapp", name: "WhatsApp", sendSupported: false };
const fixtureConnectorDeviceId = "11111111-2222-4333-8444-555555555555";
const FIXTURE_WAITING_DEVICES = [
  { id: "22222222-3333-4444-8555-666666666661", name: "Pixel 8" },
  { id: "22222222-3333-4444-8555-666666666662", name: "Peppy MCP" },
];
/** Sign-in flows the fixture offers only for `?signin=choose`; the public status DTO has none yet. */
const FIXTURE_WHATSAPP_FLOWS: ConnectorLoginFlow[] = [
  { id: "qr", kind: "qr", label: "Scan a QR code" },
  { id: "code", kind: "code", label: "Use a pairing code" },
  { id: "input", kind: "input", label: "Phone and password" },
];
let fixtureConnectorAccounts: ConnectorAccount[] = [
  { network: "whatsapp", accountId: "wa-alex", displayName: "Alex Rivera", state: "connected" },
  { network: "whatsapp", accountId: "wa-rivera-bakery", displayName: "Rivera Bakery", state: "bad_credentials" },
];
let fixtureConnector: { enabled: boolean; registered: boolean } | undefined;
/** The consent-error and not-configured scenarios start with the connector off, so Turn on is what fails. Set on first use, not at import. */
const fixtureConnectorState = () => {
  if (!fixtureConnector) {
    const { connector } = currentFixtureScenario();
    const enabled = connector !== "consent-error" && connector !== "not-configured";
    fixtureConnector = { enabled, registered: enabled };
  }
  return fixtureConnector;
};
const fixtureConnectorStatus = (): ConnectorsStatusView => {
  const scenario = currentFixtureScenario().connector;
  const { enabled, registered } = fixtureConnectorState();
  return {
    available: scenario !== "not-configured",
    workerReachable: true,
    enabled,
    ...(enabled ? { deviceId: fixtureConnectorDeviceId } : {}),
    networks: [{ ...fixtureWhatsAppNetwork, loginFlows: currentFixtureScenario().signin === "choose" ? FIXTURE_WHATSAPP_FLOWS : [] }],
    status: scenario === "waiting" ? "waiting_for_devices" : scenario === "readonly" ? "paused" : "ready",
    waitingDevices: scenario === "waiting" ? FIXTURE_WAITING_DEVICES : [],
    registered,
  };
};

type FixtureLoginStep = { atMs: number; step: LoginStep };
type FixtureLogin = { network: string; startedAt: number; cancelled: boolean; awaitingInput: boolean; steps: FixtureLoginStep[] };
const fixtureLogins = new Map<string, FixtureLogin>();
let fixtureLoginCount = 0;
/** Which script a start plays: `?signin=` forces one; `choose` follows the flow picked; otherwise QR. */
const fixtureLoginKind = (flow: string): "qr" | "code" | "input" | "failed" => {
  const { signin } = currentFixtureScenario();
  if (signin && signin !== "choose") return signin;
  return flow === "code" || flow === "input" ? flow : "qr";
};
const FIXTURE_INPUT_FIELDS: LoginField[] = [{ id: "phone", label: "Phone number", kind: "phone", maxLength: 20, secret: false }];
/** Each step becomes visible at its `atMs` after the start; after a user-input step, the timing starts at the input. */
const fixtureLoginScript = (kind: "qr" | "code" | "input" | "failed", loginNumber: number): FixtureLoginStep[] => {
  const expiresAt = new Date(Date.now() + 60_000).toISOString();
  const finish: FixtureLoginStep[] = [
    { atMs: 1_500, step: { type: "wait" } },
    { atMs: 3_000, step: { type: "complete", accountId: `wa-morgan-${loginNumber}`, displayName: "Morgan Lee" } },
  ];
  switch (kind) {
    case "code": return [{ atMs: 0, step: { type: "display_code", code: "ABCD1234", expiresAt } }, ...finish];
    case "input": return [{ atMs: 0, step: { type: "user_input", fields: FIXTURE_INPUT_FIELDS, submitLabel: "Continue" } }, ...finish];
    case "failed": return [{ atMs: 0, step: { type: "failed", code: "expired" } }];
    case "qr": return [{ atMs: 0, step: { type: "display_qr", data: `fixture-whatsapp-login-${loginNumber}`, expiresAt } }, ...finish];
  }
};

const fixtureMessageTime = (minutes: number) => String(1788434000000 + minutes * 60_000);
/** WhatsApp conversations for fixture mode: a direct chat with a reaction and a reply, and a group with placeholders. */
export const fixtureWhatsAppConversations: ConversationView[] = [
  fixtureConversation({
    id: "conv-wa-ana",
    name: "Ana Ruiz",
    preview: "Perfect, I'll bring the flour.",
    unread: 2,
    source: { kind: "network", network: "whatsapp", accountId: "wa-alex", label: "WhatsApp", accountState: "connected", accountLabel: "Alex Rivera" },
    messages: [
      { id: "message-wa-ana-1", revision: "1", sender: "other", body: "Are we still on for Saturday?", timestamp: fixtureMessageTime(0), attachments: [], network: "whatsapp" },
      { id: "message-wa-ana-2", revision: "1", sender: "self", body: "Yes! Same place as last time.", timestamp: fixtureMessageTime(2), attachments: [], network: "whatsapp" },
      { id: "message-wa-ana-3", revision: "1", sender: "other", body: "Can you bring the flour this time?", timestamp: fixtureMessageTime(4), attachments: [], network: "whatsapp", reactions: [{ emoji: "👍", actors: [{ self: true }] }] },
      { id: "message-wa-ana-4", revision: "1", sender: "other", body: "Perfect, I'll bring the flour.", timestamp: fixtureMessageTime(6), attachments: [], network: "whatsapp", replyTo: { messageId: "message-wa-ana-2", sender: "self", excerpt: "Yes! Same place as last time.", available: true } },
    ],
  }),
  fixtureConversation({
    id: "conv-wa-weekend",
    name: "Weekend plans",
    preview: "I can bring them.",
    unread: 5,
    participants: ["Ben Okafor", "Mina Torres"],
    source: { kind: "network", network: "whatsapp", accountId: "wa-alex", label: "WhatsApp", accountState: "connected", accountLabel: "Alex Rivera" },
    messages: [
      { id: "message-wa-group-1", revision: "1", sender: "other", senderAddress: "wa-ben", senderName: "Ben Okafor", body: "Who has the folding chairs?", timestamp: fixtureMessageTime(10), attachments: [], network: "whatsapp" },
      { id: "message-wa-group-2", revision: "1", sender: "other", senderAddress: "wa-mina", senderName: "Mina Torres", body: "", timestamp: fixtureMessageTime(12), attachments: [], network: "whatsapp", networkPlaceholder: "disappearing" },
      { id: "message-wa-group-3", revision: "1", sender: "other", senderAddress: "wa-mina", senderName: "Mina Torres", body: "", timestamp: fixtureMessageTime(13), attachments: [], network: "whatsapp", networkPlaceholder: "view_once" },
      { id: "message-wa-group-4", revision: "1", sender: "self", body: "I can bring them.", timestamp: fixtureMessageTime(15), attachments: [], network: "whatsapp", replyTo: { messageId: "message-wa-group-1", sender: "other", senderAddress: "wa-ben", senderName: "Ben Okafor", excerpt: "Who has the folding chairs?", available: true } },
    ],
  }),
  fixtureConversation({
    id: "conv-wa-bakery",
    name: "Bakery orders",
    preview: "Thanks, see you Monday.",
    unread: 0,
    source: { kind: "network", network: "whatsapp", accountId: "wa-rivera-bakery", label: "WhatsApp", accountState: "bad_credentials", accountLabel: "Rivera Bakery" },
    messages: [
      { id: "message-wa-bakery-1", revision: "1", sender: "other", body: "Can you confirm Monday's order?", timestamp: fixtureMessageTime(20), attachments: [], network: "whatsapp" },
      { id: "message-wa-bakery-2", revision: "1", sender: "self", body: "Thanks, see you Monday.", timestamp: fixtureMessageTime(22), attachments: [], network: "whatsapp" },
    ],
  }),
];

// Merged after the carrier conversations; the UI orders the list by activity, as it does for carrier rows.
/** Puts each WhatsApp row after an anchor carrier row, so the inbox reads in native order (Ana second). */
const placeAfter = (anchorId: string, conversation: ConversationView) => {
  const index = fixtureSnapshot.conversations.findIndex(item => item.id === anchorId);
  fixtureSnapshot.conversations.splice(index + 1, 0, conversation);
};
const [fixtureWhatsAppAna, fixtureWhatsAppWeekend, fixtureWhatsAppBakery] = fixtureWhatsAppConversations;
placeAfter("conv-aurora", fixtureWhatsAppAna!);
placeAfter("conv-group-numbers", fixtureWhatsAppWeekend!);
placeAfter("conv-rcs-media", fixtureWhatsAppBakery!);

/** The WhatsApp plugin's GitHub link, in the canonical form the native side stores. */
const FIXTURE_WHATSAPP_LINK_URL = "https://github.com/mattv8/peppy-plugins#whatsapp";
// Sample plugins for fixture mode: one of each surface, one stopped, one off, one that needs approval (ux.md §13 item 6).
const FIXTURE_PLUGIN_TIME = "2026-11-03T12:00:00Z";
const fixturePluginHash = (digit: string) => digit.repeat(64);
/** Tree hashes for the WhatsApp releases the links resolve to: the newer version, and the one that adds an origin. Each is distinct from the installed tree. */
const FIXTURE_WHATSAPP_RELEASE_TREE = fixturePluginHash("b");
const FIXTURE_WHATSAPP_CONSENT_TREE = fixturePluginHash("c");
const fixturePlugin = (overrides: Partial<PluginSummary> & Pick<PluginSummary, "id" | "name" | "version">): PluginSummary => ({
  state: "enabled",
  permissions: [],
  origins: [],
  contributes: {},
  source: { kind: "file" },
  installedAt: FIXTURE_PLUGIN_TIME,
  updatedAt: FIXTURE_PLUGIN_TIME,
  treeHash: fixturePluginHash("0"),
  ...overrides,
});
const fixturePlugins: PluginSummary[] = [
  fixturePlugin({
    id: "com.example.notes",
    name: "Conversation notes",
    version: "1.2.0",
    author: "Example Labs",
    iconDataUrl: FIXTURE_PLUGIN_ICONS.notes,
    description: "Keep private notes and reply templates for each conversation.",
    permissions: ["conversations:list", "messages:read:open", "storage"],
    origins: ["https://api.notes.example"],
    contributes: {
      views: [{ id: "inbox", title: "All notes", icon: "notebook-pen" }],
      conversationTabs: [{ id: "notes", title: "Notes" }],
      composerActions: [{ id: "templates", title: "Templates", icon: "file-text" }],
      settings: { title: "Conversation notes" },
    },
    treeHash: fixturePluginHash("1"),
  }),
  fixturePlugin({
    id: "com.example.translate",
    name: "Translate",
    version: "0.5.0",
    description: "Translate a message into your language.",
    iconDataUrl: FIXTURE_PLUGIN_ICONS.translate,
    origins: ["https://translate.example"],
    contributes: { messageActions: [{ id: "translate", title: "Translate", icon: "languages" }] },
    treeHash: fixturePluginHash("2"),
  }),
  fixturePlugin({
    id: "pro.peppy.whatsapp",
    name: "Chats from WhatsApp",
    version: "0.1.0",
    author: "Peppy",
    description: "Lists your WhatsApp conversations and shows chat info for them.",
    iconDataUrl: FIXTURE_PLUGIN_ICONS.whatsapp,
    permissions: ["conversations:list", "messages:read:open"],
    contributes: {
      views: [{ id: "whatsapp", title: "WhatsApp", icon: "message-circle" }],
      conversationTabs: [{ id: "chat-info", title: "Chat info", networks: ["whatsapp"] }],
    },
    source: { kind: "link", url: FIXTURE_WHATSAPP_LINK_URL, checkUpdates: true },
    updateAvailable: { version: "0.3.0", tag: "whatsapp-v0.3.0" },
    treeHash: fixturePluginHash("3"),
  }),
  fixturePlugin({
    id: "org.sample.digest",
    name: "Weekly digest",
    version: "2.0.1",
    author: "Sample Org",
    iconDataUrl: FIXTURE_PLUGIN_ICONS.digest,
    state: "stopped",
    stopReason: "timeout",
    permissions: ["messages:read:all"],
    contributes: { views: [{ id: "digest", title: "Digest", icon: "calendar" }] },
    treeHash: fixturePluginHash("4"),
  }),
  fixturePlugin({
    id: "org.sample.quickreplies",
    name: "Quick replies",
    version: "0.9.0",
    description: "Short answers you can add to a message with one click.",
    iconDataUrl: FIXTURE_PLUGIN_ICONS.quickReplies,
    state: "disabled",
    treeHash: fixturePluginHash("5"),
  }),
  fixturePlugin({
    id: "org.sample.contacts",
    name: "Contact import",
    version: "0.3.0",
    description: "Imports contacts from a CSV file.",
    iconDataUrl: FIXTURE_PLUGIN_ICONS.contacts,
    state: "needs_approval",
    permissions: ["contacts:read"],
    treeHash: fixturePluginHash("6"),
  }),
];
/** The WhatsApp plugin as the fixture first lists it: the release that `#whatsapp` and `#slow` resolve to. */
const fixtureWhatsAppRelease: PluginSummary = { ...structuredClone(fixturePlugins.find(plugin => plugin.id === "pro.peppy.whatsapp")!), treeHash: FIXTURE_WHATSAPP_RELEASE_TREE };
const clonePlugin = (plugin: PluginSummary): PluginSummary => structuredClone(plugin);

const fixturePluginPackage = (plugin: PluginSummary, kind: InstallPreview["kind"], overrides: Partial<InstallPreview> = {}): InstallPreview => ({
  previewId: "",
  kind,
  manifest: { id: plugin.id, name: plugin.name, version: plugin.version, apiVersion: 1, author: plugin.author, description: plugin.description, main: "main.js", permissions: plugin.permissions, origins: plugin.origins, contributes: plugin.contributes },
  fileCount: 4,
  byteSize: 48_000,
  treeHash: plugin.treeHash,
  added: { permissions: [], origins: [], contributions: [] },
  removed: { permissions: [], origins: [], contributions: [] },
  requiresApproval: kind === "new",
  warnings: ["unsigned"],
  ...overrides,
});
const fixtureNewTables = fixturePlugin({ id: "org.sample.tables", name: "Table tools", version: "1.0.0", author: "Sample Org", description: "Sort and total tables that appear in messages.", permissions: ["messages:read:open"], contributes: { views: [{ id: "tables", title: "Tables" }] }, treeHash: fixturePluginHash("7") });
const fixtureNotesUpdate = fixturePlugin({ ...fixturePlugins[0], version: "1.3.0", permissions: [...fixturePlugins[0].permissions, "media:read"], treeHash: fixturePluginHash("8") });
/** A package chosen as a ZIP file; folder picks never return it. */
const fixtureZipPackage = fixturePluginPackage(fixturePlugin({ id: "org.sample.archive", name: "Archive tools", version: "0.4.0", author: "Sample Org", description: "Browse and export archived conversations.", permissions: ["conversations:list"], treeHash: fixturePluginHash("9") }), "new", { fileCount: 6 });
const fixturePickCycle = [
  (): InstallPreview => fixturePluginPackage(fixtureNewTables, "new"),
  (): InstallPreview => fixturePluginPackage(fixtureNotesUpdate, "update", {
    requiresApproval: true,
    current: { version: fixturePlugins[0].version, permissions: fixturePlugins[0].permissions, origins: fixturePlugins[0].origins, contributes: fixturePlugins[0].contributes },
    added: { permissions: ["media:read"], origins: [], contributions: [] },
  }),
  (): InstallPreview => fixturePluginPackage(fixturePlugins[0], "same", { current: { version: fixturePlugins[0].version, permissions: fixturePlugins[0].permissions, origins: fixturePlugins[0].origins, contributes: fixturePlugins[0].contributes } }),
];
let fixturePickIndex = 0;
/** Unsigned developer folders stay off until the reviewer turns them on for this session. */
let fixtureDeveloperFolders = false;
const fixturePendingPreviews = new Map<string, InstallPreview>();
let fixturePreviewSequence = 0;

const fixtureTree = (root: UiNode): UiTree => ({ version: 1, root });
const fixtureFindPlugin = (id: string): PluginSummary => {
  const plugin = fixturePlugins.find(candidate => candidate.id === id);
  if (!plugin) throw fixtureError("plugin-not-found", "Plugin not found.");
  return plugin;
};

type FixturePluginFailure = Exclude<PluginRenderResult, { status: "ok" }>;
/** The plugins that the `?plugins=` scenarios break. */
const FIXTURE_BROKEN_PLUGIN_IDS: ReadonlySet<string> = new Set(["com.example.notes", "com.example.translate"]);
/** The failure a `?plugins=` scenario gives a render or action call, or undefined when the call should work. */
function fixturePluginScenarioFailure(pluginId: string): FixturePluginFailure | undefined {
  const { plugins } = currentFixtureScenario();
  if (!plugins || !FIXTURE_BROKEN_PLUGIN_IDS.has(pluginId)) return undefined;
  if (plugins === "stopped") return { status: "stopped", reason: "timeout" };
  return { status: "error", code: "handler_threw", message: "The plugin stopped with an error." };
}

/** Chat info as the WhatsApp companion draws it: the trees were captured from its main.js. */
function fixtureWhatsAppChatInfoTree(conversationId: string | undefined): UiTree {
  if (conversationId === undefined) return FIXTURE_WHATSAPP_NO_CONVERSATION_TREE;
  return FIXTURE_WHATSAPP_CHAT_INFO_TREES[conversationId] ?? FIXTURE_WHATSAPP_NOT_WHATSAPP_TREE;
}

function fixturePluginRender(request: PluginSurfaceRequest): PluginRenderResult {
  const plugin = fixturePlugins.find(candidate => candidate.id === request.pluginId);
  if (!plugin) return { status: "error", code: "not_found", message: "" };
  if (plugin.state === "disabled" || plugin.state === "needs_approval") return { status: "error", code: "not_enabled", message: "" };
  if (plugin.state === "stopped") return { status: "stopped", reason: plugin.stopReason ?? "timeout" };
  const scenarioFailure = fixturePluginScenarioFailure(plugin.id);
  if (scenarioFailure) return scenarioFailure;
  const key = `${request.surface.kind}:${request.surface.id}`;
  switch (`${plugin.id}|${key}`) {
    case "com.example.notes|view:inbox":
      return { status: "ok", tree: fixtureTree({ type: "stack", gap: "medium", children: [
        { type: "heading", level: 2, text: "All notes" },
        { type: "text", text: "14 notes saved in your conversations.", muted: true },
        { type: "list", items: [{ id: "note-pickup", title: "Pickup times", subtitle: "Aurora", trailing: "Today" }, { id: "note-gate", title: "Gate code", subtitle: "Sam", trailing: "Mon" }] },
        { type: "button", id: "new-note", label: "New note", variant: "primary" },
      ] }) };
    case "com.example.notes|conversationTab:notes":
      return { status: "ok", tree: fixtureTree({ type: "stack", children: [
        { type: "textInput", id: "note-body", label: "New note", value: "Allergic to peanuts. Prefers texts after 5pm.", placeholder: "Only you can see notes.", multiline: true },
        { type: "row", gap: "small", children: [
          { type: "button", id: "save-note", label: "Save note", variant: "primary" },
          { type: "button", id: "clear-note", label: "Clear", variant: "secondary" },
        ] },
        { type: "divider" },
        { type: "heading", level: 3, text: "Saved notes" },
        { type: "list", items: [{ id: "note-birthday", title: "Birthday is March 14", subtitle: "Added Nov 2" }, { id: "note-lucia", title: "Works at Lucia's on weekends", subtitle: "Added Oct 19" }] },
      ] }) };
    case "com.example.notes|composerAction:templates":
      return { status: "ok", tree: fixtureTree({ type: "stack", children: [
        { type: "list", items: [
          { id: "template-running-late", title: "Running late", subtitle: "I'm running about 10 minutes late, sorry!", actionId: "insert-template" },
          { id: "template-address", title: "Address", subtitle: "Lucia's, 418 Harbor Street, Suite 2", actionId: "insert-template" },
          { id: "template-call", title: "Call later", subtitle: "Can't talk right now. I'll call you after 6.", actionId: "insert-template" },
        ] },
        { type: "text", text: "Choosing a template adds it to your message. You still press Send.", muted: true },
      ] }) };
    case "com.example.notes|settings:settings":
      return { status: "ok", tree: fixtureTree({ type: "stack", gap: "small", children: [
        { type: "switch", id: "show-count", label: "Show note count on the Notes tab", checked: true },
        { type: "select", id: "sort", label: "Sort notes", value: "newest", options: [{ value: "newest", label: "Newest first" }, { value: "oldest", label: "Oldest first" }] },
        { type: "text", text: "Notes stay on this computer. 14 notes saved.", muted: true },
      ] }) };
    case "pro.peppy.whatsapp|view:whatsapp":
      return { status: "ok", tree: structuredClone(FIXTURE_WHATSAPP_VIEW_TREE) };
    case "pro.peppy.whatsapp|conversationTab:chat-info":
      return { status: "ok", tree: structuredClone(fixtureWhatsAppChatInfoTree(request.conversationId)) };
    case "org.sample.digest|view:digest":
      return { status: "ok", tree: fixtureTree({ type: "text", text: "Digest" }) };
    default:
      return { status: "error", code: "not_found", message: "" };
  }
}

/** The translate action shows the message it was opened on: its body, its language pair and a fixture translation. */
function fixtureTranslateResult(messageId: string | undefined, copy: boolean): PluginActionResult {
  const translation = messageId === undefined ? undefined : FIXTURE_TRANSLATIONS[messageId];
  const body = fixtureSnapshot.conversations.flatMap(conversation => conversation.messages).find(message => message.id === messageId)?.body;
  if (!translation || body === undefined) return { status: "ok", result: { kind: "notice", tone: "info", text: "This message can't be translated in the fixture." } };
  if (copy) return { status: "ok", result: { kind: "copy", text: translation.text } };
  return { status: "ok", result: { kind: "render", tree: fixtureTree({ type: "stack", children: [
    { type: "text", text: `${translation.from} to ${translation.to}`, muted: true },
    { type: "text", text: body, muted: true },
    { type: "text", text: translation.text },
    { type: "row", children: [{ type: "button", id: "copy", label: "Copy", variant: "secondary" }] },
  ] }) } };
}

function fixturePluginAction(request: PluginActionRequest): PluginActionResult {
  const failure = fixturePluginScenarioFailure(request.pluginId);
  if (failure) return failure;
  const key = `${request.pluginId}|${request.surface.kind}:${request.surface.id}`;
  const click = request.event?.type === "click" ? request.event : undefined;
  const itemId = click?.itemId;
  if (key === "com.example.notes|composerAction:templates" && itemId === "template-running-late") return { status: "ok", result: { kind: "insert", text: "I'm running about 10 minutes late, sorry!" } };
  if (key === "com.example.notes|composerAction:templates" && itemId === "template-address") return { status: "ok", result: { kind: "insert", text: "Lucia's, 418 Harbor Street, Suite 2" } };
  if (key === "com.example.notes|composerAction:templates" && itemId === "template-call") return { status: "ok", result: { kind: "insert", text: "Can't talk right now. I'll call you after 6." } };
  if (key === "com.example.notes|conversationTab:notes") return { status: "ok", result: { kind: "notice", tone: "info", text: "Note saved." } };
  if (key === "com.example.translate|messageAction:translate") return fixtureTranslateResult(request.messageId, click?.id === "copy");
  // The WhatsApp view opens a conversation the way the companion does: only one it still lists as WhatsApp.
  if (key === "pro.peppy.whatsapp|view:whatsapp" && click?.id === "open-conversation" && itemId !== undefined) {
    if (fixtureWhatsAppConversations.some(conversation => conversation.id === itemId)) return { status: "ok", result: { kind: "open", conversationId: itemId } };
    return { status: "ok", result: { kind: "notice", tone: "warning", text: "That WhatsApp conversation is no longer available." } };
  }
  return { status: "ok", result: { kind: "none" } };
}

function fixturePluginInstall(previewId: string): PluginSummary {
  const preview = fixturePendingPreviews.get(previewId);
  if (!preview) throw fixtureError("plugin-preview-expired", "This preview expired.");
  fixturePendingPreviews.delete(previewId);
  const { manifest } = preview;
  const index = fixturePlugins.findIndex(plugin => plugin.id === manifest.id);
  if (preview.kind === "same") return clonePlugin(fixturePlugins[index]);
  const prior = index === -1 ? undefined : fixturePlugins[index];
  // A link preview records its link; a folder or ZIP install keeps the link that was there.
  const source: PluginSource = preview.link
    ? { kind: "link", url: preview.link.url, checkUpdates: prior?.source.kind === "link" ? prior.source.checkUpdates : true }
    : prior?.source ?? { kind: "file" };
  const installed = fixturePlugin({ id: manifest.id, name: manifest.name, version: manifest.version, author: manifest.author, description: manifest.description, permissions: manifest.permissions, origins: manifest.origins, contributes: manifest.contributes, treeHash: preview.treeHash, state: prior === undefined ? "enabled" : prior.state, source });
  if (prior === undefined) {
    fixturePlugins.push(installed);
    return clonePlugin(installed);
  }
  const next = { ...prior, ...installed, installedAt: prior.installedAt };
  delete next.updateAvailable;
  fixturePlugins[fixturePlugins.indexOf(prior)] = next;
  return clonePlugin(next);
}

/** Stores a preview for `plugin_install` and returns the copy the renderer receives. */
function fixtureStorePreview(preview: InstallPreview): InstallPreview {
  const previewId = `fixture-plugin-preview-${++fixturePreviewSequence}`;
  const withId = { ...preview, previewId };
  fixturePendingPreviews.set(previewId, withId);
  return structuredClone(withId);
}

/** Link downloads in flight, by request id. Cancelling one ends its wait with `false`. */
const fixtureDownloads = new Map<string, () => void>();
let fixtureSlowLinkMs = 1_500;
/** Sets how long `#slow` links and plugin updates take to answer; tests shorten it, or cancel them. */
export function setFixtureSlowLinkDelayForTests(ms: number): void {
  fixtureSlowLinkMs = ms;
}
/** Waits `ms` unless `plugin_cancel_download` ends the wait first. Resolves `false` when cancelled. */
const fixtureDownloadWait = (requestId: string, ms: number): Promise<boolean> =>
  new Promise(resolve => {
    const timer = setTimeout(() => {
      fixtureDownloads.delete(requestId);
      resolve(true);
    }, ms);
    fixtureDownloads.set(requestId, () => {
      clearTimeout(timer);
      fixtureDownloads.delete(requestId);
      resolve(false);
    });
  });

/** Link fragments that stand for a failed release, each with the native error it gives. */
const FIXTURE_LINK_FAILURES: Readonly<Record<string, string>> = {
  missing: "plugin-release-not-found",
  noasset: "plugin-release-asset-missing",
  badsum: "plugin-checksum-mismatch",
  huge: "plugin-limit",
  offline: "plugin-download-failed",
  ratelimited: "plugin-rate-limited",
};
const FIXTURE_LINK_PATTERN = /^https:\/\/github\.com\/[^/#]+\/[^/#]+#([a-z][a-z0-9-]*)$/;

/**
 * A preview for a release from a link, measured against the installed plugin with the same id (none: a new install).
 * Kind and approval follow from three facts, each checked on its own: the tree, the version and the recorded source.
 * Granted access is compared separately, so a same-version release that adds access is never a source-only change.
 */
function fixtureReleasePreview(release: PluginSummary, link: InstallLink): InstallPreview {
  const installed = fixturePlugins.find(plugin => plugin.id === release.id);
  if (installed === undefined) return fixturePluginPackage(release, "new", { link });
  const current = { version: installed.version, permissions: installed.permissions, origins: installed.origins, contributes: installed.contributes };
  const sameVersion = release.version === installed.version;
  const sameTree = release.treeHash === installed.treeHash;
  const sourceChanged = installed.source.kind !== "link" || installed.source.url !== link.url;
  if (sameVersion && sameTree && !sourceChanged) return fixturePluginPackage(release, "same", { link, current });
  const added = {
    permissions: release.permissions.filter(permission => !installed.permissions.includes(permission)),
    origins: release.origins.filter(origin => !installed.origins.includes(origin)),
    contributions: [],
  };
  const addsAccess = added.permissions.length + added.origins.length > 0;
  // A source-only change keeps the files and the version. Any other change to the files, the version or the source needs approval.
  const sourceChangeOnly = sameVersion && sameTree && sourceChanged && !addsAccess;
  const requiresApproval = addsAccess || sourceChanged || (sameVersion && !sameTree);
  return fixturePluginPackage(release, "update", { link, current, added, requiresApproval, sourceChangeOnly });
}

/** The one origin `#whatsapp-more` adds, so its release asks for consent. */
const FIXTURE_CONSENT_ORIGIN = "https://api.example.com";
/**
 * Resolves a pasted link. `#whatsapp` (and `#slow`, which waits first) is the WhatsApp release; `#whatsapp-more` is a
 * release with the same version and a different tree that adds an origin. Any other owner and repository resolves the
 * same release from that source, so pasting another repository's link is a source change. The others fail as listed above.
 */
async function fixtureResolveLink(url: string, requestId: string): Promise<InstallPreview | null> {
  const name = FIXTURE_LINK_PATTERN.exec(url)?.[1];
  if (name === undefined) throw fixtureError("plugin-link-invalid", "This isn't a plugin link.");
  if (!(await fixtureDownloadWait(requestId, name === "slow" ? fixtureSlowLinkMs : 0))) return null;
  const failure = FIXTURE_LINK_FAILURES[name];
  if (failure !== undefined) throw fixtureError(failure, "The fixture link failed.");
  if (name === "whatsapp" || name === "slow" || name === "whatsapp-more") {
    // The release is the WhatsApp plugin as it first shipped in the fixture, so it resolves after a remove.
    const base = fixtureWhatsAppRelease;
    const newest: PluginSummary = { ...base, version: base.updateAvailable?.version ?? base.version };
    const release: PluginSummary = name === "whatsapp-more"
      ? { ...newest, origins: [...newest.origins, FIXTURE_CONSENT_ORIGIN], treeHash: FIXTURE_WHATSAPP_CONSENT_TREE }
      : newest;
    return fixtureStorePreview(fixtureReleasePreview(release, { url, tag: base.updateAvailable?.tag ?? `whatsapp-v${release.version}` }));
  }
  throw fixtureError("plugin-release-not-found", "This repository has no release of this plugin.");
}

/** The link a plugin was added from. Update calls fail for plugins added from a folder or ZIP file. */
function fixtureLinkSource(id: string): Extract<PluginSource, { kind: "link" }> {
  const { source } = fixtureFindPlugin(id);
  if (source.kind !== "link") throw fixtureError("plugin-not-link", "This plugin wasn't added from a link.");
  return source;
}

/**
 * The newest release of a link plugin, measured against the installed one by tree and version. A release with the
 * installed tree is `same`; the release that is offered is the newer WhatsApp tree.
 */
async function fixtureFetchUpdate(id: string, requestId: string): Promise<InstallPreview | null> {
  const source = fixtureLinkSource(id);
  if (!(await fixtureDownloadWait(requestId, fixtureSlowLinkMs))) return null;
  const plugin = fixtureFindPlugin(id);
  const release: PluginSummary = plugin.updateAvailable
    ? { ...plugin, version: plugin.updateAvailable.version, treeHash: FIXTURE_WHATSAPP_RELEASE_TREE }
    : plugin;
  const tag = plugin.updateAvailable?.tag ?? `${source.url.split("#")[1]}-v${plugin.version}`;
  return fixtureStorePreview(fixtureReleasePreview(release, { url: source.url, tag }));
}

export const fixtureBridge: DesktopBridge = {
  begin_compose_intent: async ({ conversationId, recipientIds }) => {
    const recipients = fixtureIntentRecipients(recipientIds);
    if (!hasFixtureHistory(conversationId)) throw fixtureError("invalid-request", "Only a conversation with history can open a compose intent.");
    const current = fixtureDrafts.get(conversationId) ?? newFixtureDraft(conversationId);
    if (fixtureComposeIntentDraftIds.has(current.id) && sameRecipientSet(current.recipientIds, recipients)) return current;
    const saved = { ...current, recipientIds: recipients, revision: nextRevision(current.revision) };
    fixtureDrafts.set(conversationId, saved);
    fixtureComposeIntentDraftIds.add(saved.id);
    return saved;
  },
  end_compose_intent: async ({ id, conversationId, expectedRevision, returnToConversationId }) => {
    const current = fixtureDrafts.get(conversationId);
    if (!current || current.id !== id) {
      if ([...fixtureDrafts.values()].some(draft => draft.id === id)) throw fixtureError("invalid-draft", "The draft does not belong to this conversation.");
      refuseFixtureMovedId(id, conversationId);
      throw fixtureError("draft-moved", "Draft moved.");
    }
    if (current.revision !== expectedRevision) throw fixtureError("stale-draft", "Draft changed.");
    if (!returnToConversationId) {
      if (!hasFixtureHistory(conversationId)) throw fixtureError("invalid-request", "Only a conversation with history can end a compose intent.");
      fixtureComposeIntentDraftIds.delete(current.id);
      return current;
    }
    if (hasFixtureHistory(conversationId) || !hasFixtureHistory(returnToConversationId)) throw fixtureError("invalid-request", "Invalid return.");
    // A return hands the draft back to its origin without the intent, as the native return clears draft_only.
    const returned = moveFixtureDraft(current, { text: current.text, attachmentIds: current.attachmentIds, recipientIds: [], gatewayId: current.gatewayId, simId: current.simId, groupName: undefined }, returnToConversationId);
    fixtureComposeIntentDraftIds.delete(returned.id);
    return returned;
  },
  request_group_member_change: async (input) => {
    const group = fixtureGroupOf(input.conversationId);
    if (!group) return { accepted: false, reason: "group_unavailable" };
    return requestMemberChange(group, input, `fixture-member-change-${++fixtureMemberChangeCount}`);
  },
  dismiss_group_member_change: async (requestId) => {
    const group = fixtureGroupWithChange(requestId);
    if (group) dismissMemberChange(group, requestId);
  },
  request_group_name_change: async (input) => {
    const group = fixtureGroupOf(input.conversationId);
    if (!group) return { accepted: false, reason: "group_unavailable" };
    return requestGroupNameChange(group, input.name, `fixture-name-change-${++fixtureNameChangeCount}`);
  },
  dismiss_group_name_change: async (requestId) => {
    const group = fixtureGroupWithNameChange(requestId);
    if (group) dismissGroupNameChange(group, requestId);
  },
  load_state: async (conversationId, historyFromMessageId, options) => {
    const redirectedTo = conversationId ? fixtureRedirects.get(conversationId) : undefined;
    if (options?.conversationOnly) {
      if (!conversationId) throw fixtureError("not-found", "The requested stored item was not found.");
      const targetId = redirectedTo ?? conversationId;
      if (!fixtureConversationIds().includes(targetId)) {
        throw fixtureError("not-found", "The requested stored item was not found.");
      }
      const requestedRedirect = redirectedTo ? { from: conversationId, to: redirectedTo } : undefined;
      const stored = fixtureSnapshot.conversations.find(candidate => candidate.id === targetId);
      const draft = fixtureDrafts.get(targetId);
      const scopedConversation = stored
        ? (() => {
            const composeIntent = fixtureDraftHasIntent(draft);
            const conversation = { ...stored, composeIntent, draftOnly: composeIntent && stored.messages.length === 0 };
            if (options?.metadataOnly) return { ...conversation, messages: [] };
            const anchorIndex = historyFromMessageId === undefined ? -1 : conversation.messages.findIndex(message => message.id === historyFromMessageId);
            const messages = historyFromMessageId === undefined || anchorIndex < 0
              ? conversation.messages.slice(-50)
              : conversation.messages.slice(anchorIndex);
            const hasOlderMessages = historyFromMessageId === undefined || anchorIndex < 0
              ? conversation.messages.length > messages.length
              : anchorIndex > 0;
            return { ...conversation, messages, hasOlderMessages };
          })()
        : fixtureDraftConversations().find(candidate => candidate.id === targetId)!;
      const scopedAddresses = new Set<string>([
        scopedConversation.name,
        ...(scopedConversation.participants ?? []),
        ...(draft?.recipientIds ?? []),
      ]);
      const scopedResolution = fixtureSnapshot.contactResolution
        ? Object.fromEntries(
            Object.entries(fixtureSnapshot.contactResolution).filter(([address]) => scopedAddresses.has(address)),
          )
        : undefined;
      const scopedConflicts = fixtureSnapshot.contactNameConflicts?.filter(address => scopedAddresses.has(address));
      const { contactBooks: _books, contactsPendingCount: _pending, contactSync: _sync, ...baseSnapshot } = fixtureSnapshot;
      return {
        ...baseSnapshot,
        conversations: [scopedConversation],
        notifications: [],
        appFilters: [],
        notificationDismissalBlocks: [],
        contactResolution: scopedResolution,
        ...(scopedConflicts ? { contactNameConflicts: scopedConflicts } : {}),
        activeConversationId: targetId,
        draft,
        ...(requestedRedirect ? { requestedRedirect } : {}),
      };
    }
    const active = redirectedTo ?? (conversationId && fixtureConversationIds().includes(conversationId) ? conversationId : fixtureSnapshot.activeConversationId!);
    const requestedRedirect = redirectedTo && conversationId ? { from: conversationId, to: redirectedTo } : undefined;
    const conversations = fixtureSnapshot.conversations.map(stored => {
      // Derived from the conversation's own draft, as the host reports it; draft-only means no stored history.
      const composeIntent = fixtureDraftHasIntent(fixtureDrafts.get(stored.id));
      const conversation = { ...stored, composeIntent, draftOnly: composeIntent && stored.messages.length === 0 };
      if (conversation.id !== active || options?.metadataOnly) return { ...conversation, messages: [] };
      const anchorIndex = historyFromMessageId === undefined ? -1 : conversation.messages.findIndex(message => message.id === historyFromMessageId);
      const messages = historyFromMessageId === undefined || anchorIndex < 0 ? conversation.messages.slice(-50) : conversation.messages.slice(anchorIndex);
      return { ...conversation, messages, hasOlderMessages: historyFromMessageId === undefined || anchorIndex < 0 ? conversation.messages.length > messages.length : anchorIndex > 0 };
    });
    return { ...fixtureSnapshot, conversations: [...conversations, ...fixtureDraftConversations()], activeConversationId: active, draft: fixtureDrafts.get(active), ...(requestedRedirect ? { requestedRedirect } : {}) };
  },
  search_local: async input => fixtureSearch(input),
  advance_search_index: async (): Promise<SearchIndexProgress> => ({ indexState: "ready", processed: 0, remaining: 0 }),
  // No private history source exists in fixtures: report unsupported, never fake activity.
  get_history_search: async (): Promise<HistorySearchSnapshot> => ({ state: "idle", canSearchFurther: false, progressVersion: "0", indexVersion: "0" }),
  start_history_search: async (): Promise<HistorySearchSnapshot> => ({ state: "blocked", reason: "unsupported", canSearchFurther: false, progressVersion: "0", indexVersion: "0" }),
  cancel_history_search: async (): Promise<HistorySearchSnapshot> => ({ state: "cancelled", canSearchFurther: false, progressVersion: "0", indexVersion: "0" }),
  load_message_window: async input => fixtureMessageWindow(input),
  cancel_send: async ({ messageId }) => {
    for (const conversation of fixtureSnapshot.conversations) {
      const index = conversation.messages.findIndex(message => message.id === messageId);
      if (index < 0) continue;
      const message = conversation.messages[index];
      if (!message.sendCancellation?.canCancel) return message.sendCancellation ?? { state: "unknown", canCancel: false, requiresGatewayUpdate: false };
      const sendCancellation = { ...message.sendCancellation, state: "requested" as const, canCancel: false };
      conversation.messages[index] = { ...message, sendCancellation };
      return sendCancellation;
    }
    return { state: "unknown", canCancel: false, requiresGatewayUpdate: false };
  },
  send_again: async ({ messageId }) => {
    for (const conversation of fixtureSnapshot.conversations) {
      const index = conversation.messages.findIndex(message => message.id === messageId);
      if (index < 0) continue;
      const original = conversation.messages[index];
      if (!original.sendRecovery) throw fixtureError("invalid-request", "This message can't be sent again.");
      if (original.sendRecovery.sentAgain) throw fixtureError("already-sent-again", "This message was already sent again.");
      if (!original.sendRecovery.canSendAgain) throw fixtureError("invalid-request", "This message can't be sent again.");
      const newMessageId = `${messageId}-sent-again`;
      conversation.messages[index] = { ...original, sendRecovery: { ...original.sendRecovery, canSendAgain: false, sentAgain: { messageId: newMessageId } }, sentAgain: { messageId: newMessageId } };
      const timestamp = String(Date.now());
      conversation.messages.push({ id: newMessageId, revision: "1", sender: "self", body: original.body, timestamp, status: "queued-local", statusAt: timestamp, attachments: original.attachments, transport: original.transport, subject: original.subject, participants: original.participants });
      return { messageId: newMessageId };
    }
    throw fixtureError("not-found", "The requested stored item was not found.");
  },
  react_to_message: async ({ messageId, emoji }) => {
    for (const conversation of fixtureSnapshot.conversations) {
      const index = conversation.messages.findIndex(message => message.id === messageId);
      if (index < 0) continue;
      const message = conversation.messages[index];
      const gateway = fixtureSnapshot.gateways.find(candidate => candidate.id === conversation.reactionGatewayId);
      if (conversation.reactionGatewayId && gateway?.online !== true) return { accepted: false, reason: "offline" };
      if (conversation.reactionSupport === "needs_phone_update" && !message.reactable) return { accepted: false, reason: "needs_phone_update" };
      const route = message.reactable;
      if (!route) return { accepted: false, reason: "not_reactable" };
      if (route === "text") {
        if (!emoji) return { accepted: false, reason: "invalid_emoji" };
        conversation.messages.push({ id: `fixture-reaction-${Date.now()}`, revision: "1", sender: "self", body: composeFixtureReactionText(message.body, emoji), timestamp: String(Date.now()), attachments: [], transport: "sms", status: "sent" });
        publishFixtureChange();
        return { accepted: true, route };
      }
      if (message.ownReactionRequest?.state === "sending" || message.ownReactionRequest?.state === "unknown") return { accepted: false, reason: "busy" };
      const previousEmoji = message.reactions?.find(reaction => reaction.actors.some(actor => actor.self))?.emoji ?? undefined;
      const requestId = `fixture-request-${Date.now()}`;
      conversation.messages[index] = { ...message, ownReactionRequest: { requestId, emoji, previousEmoji, state: "sending" } };
      publishFixtureChange();
      setTimeout(() => {
        const current = conversation.messages[index];
        const others = (current.reactions ?? []).map(reaction => ({ emoji: reaction.emoji, actors: reaction.actors.filter(actor => !actor.self) })).filter(reaction => reaction.actors.length);
        conversation.messages[index] = { ...current, reactions: emoji ? [...others, { emoji, actors: [{ self: true }] }] : others, ownReactionRequest: undefined };
        publishFixtureChange();
      }, 1_000);
      return { accepted: true, requestId, route: "native" };
    }
    return { accepted: false, reason: "not_reactable" };
  },
  dismiss_reaction_request: async ({ requestId }) => {
    fixtureSnapshot.conversations.forEach(conversation => {
      conversation.messages = conversation.messages.map(message => message.ownReactionRequest?.requestId === requestId ? { ...message, ownReactionRequest: undefined } : message);
    });
    publishFixtureChange();
  },
  open_external_url: async url => { if (!/^(https?:\/\/|cursor:\/\/anysphere\.cursor-deeplink\/mcp\/install\?)/.test(url)) throw fixtureError("invalid-request", "The URL is invalid."); },
  open_mcp_oauth_redirect: async url => { if (!/^(?:https?:\/\/|(?:vscode|vscode-insiders|cursor|windsurf|jetbrains):\/\/[^/?#@]+(?:[/?]|$))/.test(url)) throw fixtureError("invalid-request", "The URL is invalid."); },
  load_history: async (conversationId, beforeMessageId) => {
    const conversation = fixtureSnapshot.conversations.find(item => item.id === conversationId);
    const anchorIndex = conversation?.messages.findIndex(message => message.id === beforeMessageId) ?? -1;
    if (!conversation || anchorIndex < 0) throw fixtureError("not-found", "The requested stored item was not found.");
    const start = Math.max(0, anchorIndex - 50);
    return { conversationId, messages: conversation.messages.slice(start, anchorIndex), hasMore: start > 0 };
  },
  configure_server: async () => undefined,
  unlock_sync: async () => undefined,
  get_app_lock_status: async () => ({ enabled: false, locked: false, storageAvailable: true, pending: false }),
  retry_app_lock_check: async () => ({ enabled: false, locked: false, storageAvailable: true, pending: false }),
  set_app_lock: async () => true,
  unlock_app: async () => true,
  save_draft: async input => fixtureSave(input),
  discard_draft: async input => {
    const moved = fixtureMovedDraft(input.id);
    if (moved) throw fixtureMovedError(moved);
    const draft = fixtureDrafts.get(input.conversationId);
    if (!draft) return;
    if (draft.id !== input.id || draft.revision !== input.expectedRevision) throw fixtureError("stale-draft", "The draft changed elsewhere; reload before deleting it.");
    if (draft.recipientIds.length || fixtureSnapshot.conversations.some(conversation => conversation.id === draft.conversationId && conversation.messages.length)) throw fixtureError("draft-not-discardable", "Only an empty recipientless draft can be deleted.");
    fixtureComposeIntentDraftIds.delete(draft.id);
    fixtureDrafts.delete(input.conversationId);
    fixtureIssuedDraftIds.add(draft.id);
  },
  send_draft: async input => {
    const conversation = fixtureSnapshot.conversations.find(item => item.id === input.conversationId);
    // Only a reply is stored; every other fixture send keeps the offline refusal, so existing fixture states hold.
    if (!input.replyTo || !conversation) return { accepted: false, status: "failed-before-submit", reason: "Fixture gateway is offline; the draft was preserved." };
    // Like the host's `reply-unavailable` refusal: a target that is not in this conversation is refused and the draft kept.
    const target = conversation.messages.find(message => message.id === input.replyTo);
    if (!target) throw fixtureError("reply-unavailable", "The message you're replying to is no longer available.");
    const timestamp = String(Date.now());
    const reply: MessageView = { id: `fixture-reply-${timestamp}`, revision: "1", sender: "self", body: input.text, timestamp, status: "queued-local", statusAt: timestamp, attachments: [], replyTo: fixtureReplyContext(target) };
    conversation.messages.push(reply);
    // A sent draft has its history now, so the intent it carried ends with the send.
    const sent = fixtureDrafts.get(input.conversationId);
    if (sent) fixtureComposeIntentDraftIds.delete(sent.id);
    publishFixtureChange();
    return { accepted: true, status: "queued-local", revision: "1" };
  },
  mark_seen: async () => undefined,
  copy_one_time_code: async (target: OneTimeCodeTarget) => {
    if (target.kind === "message") {
      const conversation = fixtureSnapshot.conversations.find(candidate => candidate.messages.some(message => message.id === target.messageId));
      if (conversation && !fixtureSeenMessageIds.has(target.messageId)) {
        fixtureSeenMessageIds.add(target.messageId);
        conversation.unread = Math.max(0, conversation.unread - 1);
      }
      return;
    }
    fixtureSnapshot.notifications.forEach(notification => {
      if (notification.target.sourceDeviceId === target.target.sourceDeviceId && notification.target.notificationKey === target.target.notificationKey && notification.target.lifetime === target.target.lifetime) notification.seen = true;
    });
  },
  mark_all_read: async () => {
    const unread = fixtureSnapshot.conversations.reduce((total, conversation) => total + conversation.unread, 0);
    if (unread) fixtureSnapshot.conversations.forEach(conversation => { conversation.unread = 0; });
    return String(unread);
  },
  set_conversation_pinned: async (conversationId, pinned) => {
    const conversation = fixtureSnapshot.conversations.find(item => item.id === conversationId);
    if (!conversation) throw fixtureError("not-found", "The requested stored item was not found.");
    conversation.pinned = pinned;
  },
  set_conversation_nickname: async (conversationId, nickname) => {
    const conversation = fixtureSnapshot.conversations.find(item => item.id === conversationId);
    if (!conversation) throw fixtureError("not-found", "The requested stored item was not found.");
    const normalized = nickname === null ? "" : normalizeConversationName(nickname);
    if (!normalized) {
      delete conversation.nickname;
      return;
    }
    if (!isWithinNameLimits(normalized)) throw fixtureError("invalid-request", "The conversation nickname is invalid.");
    conversation.nickname = normalized;
  },
  set_conversation_folder: async (conversationId, folder) => {
    const conversation = fixtureSnapshot.conversations.find(item => item.id === conversationId);
    if (!conversation) throw fixtureError("not-found", "The requested stored item was not found.");
    conversation.folder = folder;
  },
  request_sender_unblock: async conversationId => {
    const conversation = fixtureSnapshot.conversations.find(item => item.id === conversationId);
    if (!conversation) throw fixtureError("not-found", "The requested stored item was not found.");
    conversation.folder = "inbox";
    conversation.unblock = "pending";
  },
  set_conversation_tone: async (seed, paletteIndex) => {
    if (!seed || (paletteIndex !== null && (!Number.isInteger(paletteIndex) || paletteIndex < 0 || paletteIndex > 119))) {
      throw fixtureError("invalid-request", "The request is invalid.");
    }
    if (paletteIndex === null) fixtureToneOverrides.delete(seed);
    else fixtureToneOverrides.set(seed, paletteIndex);
    fixtureSnapshot.toneOverrides = Object.fromEntries(fixtureToneOverrides);
  },
  dismiss_notifications: async targets => {
    if (targets.length > 100) throw { code: "invalid-request", message: "too many notification targets" };
    return targets.map(target => {
      const item = fixtureSnapshot.notifications.find(notification => notification.target.sourceDeviceId === target.sourceDeviceId && notification.target.notificationKey === target.notificationKey && notification.target.lifetime === target.lifetime);
      if (!item) return { target, outcome: "gone" as const };
      if (fixtureSnapshot.appFilters.some(filter => filter.sourceDeviceId === item.target.sourceDeviceId && filter.packageName === item.packageName && filter.muted)) return { target, outcome: "muted" as const };
      if (!item.dismissible) return { target, outcome: "notDismissible" as const };
      if (item.dismissalPending) return { target, outcome: "alreadyRecorded" as const };
      item.dismissalPending = true;
      return { target, outcome: "recorded" as const };
    });
  },
  set_app_muted: async (sourceDeviceId, packageName, appName, muted) => { const index = fixtureSnapshot.appFilters.findIndex(filter => filter.sourceDeviceId === sourceDeviceId && filter.packageName === packageName); const filter = { sourceDeviceId, packageName, appName, muted }; if (index < 0) fixtureSnapshot.appFilters.push(filter); else fixtureSnapshot.appFilters[index] = filter; },
  mark_notifications_seen: async targets => { fixtureSnapshot.notifications.forEach(notification => { if (targets.some(target => target.sourceDeviceId === notification.target.sourceDeviceId && target.notificationKey === notification.target.notificationKey && target.lifetime === notification.target.lifetime)) notification.seen = true; }); },
  set_notification_preferences: async preferences => { fixtureSnapshot.notificationPreferences = preferences; },
  set_notification_context: async () => undefined,
  request_notification_permission: async () => ({ status: "granted", testSent: true, canOpenSettings: false }),
  open_notification_settings: async () => undefined,
  pick_attachments: async () => [{ id: `attachment-fixture-${Date.now()}`, name: "fixture-image.png", mediaType: "image/png", byteSize: 2400, state: "ready", previewUrl: "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" }],
  prepare_pasted_attachments: async files => ({ views: files.map((file, index) => ({ id: `attachment-fixture-pasted-${Date.now()}-${index}`, name: file.name, mediaType: file.mediaType, byteSize: file.bytes.byteLength, state: "ready" as const, draftState: "local" as const, previewUrl: "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" })), failures: [] }),
  resolve_draft_conflict: async () => { throw fixtureError("not-available", "Draft conflict resolution is not available yet."); },
  acknowledge_draft_notice: async () => { throw fixtureError("not-available", "Draft notices are not available yet."); },
  retry_attachment: async () => undefined,
  retry_snapshot_import: async () => undefined,
  retryRcsMediaDownload: async () => undefined,
  save_attachment: async () => false,
  request_attachment_download: async () => undefined,
  media_sync_request: async attachmentIds => {
    if (attachmentIds.length < 1 || attachmentIds.length > 32) throw fixtureError("invalid-request", "Choose between one and 32 attachments to sync.");
    const attachments = fixtureSnapshot.conversations.flatMap(conversation => conversation.messages).flatMap(message => message.attachments);
    if (attachmentIds.some(id => !attachments.some(attachment => attachment.id === id))) throw fixtureError("not-found", "The requested stored item was not found.");
    attachments.forEach(attachment => { if (attachmentIds.includes(attachment.id) && attachment.mediaHold === "held") attachment.mediaHold = "requested"; });
  },
  media_page: async (conversationId, cursor) => {
    const conversation = fixtureSnapshot.conversations.find(item => item.id === conversationId);
    if (!conversation || cursor) return { items: [] };
    return { items: conversation.messages.flatMap((message) => message.attachments.map((attachment, attachmentPosition) => ({ messageId: message.id, senderAddress: message.senderAddress, timestamp: message.timestamp, attachment, cursor: { sortAtMs: message.timestamp, localOrder: message.revision, messageId: message.id, attachmentPosition } }))).reverse() };
  },
  media_page_around: async (conversationId, attachmentId, messageId) => {
    const conversation = fixtureSnapshot.conversations.find(item => item.id === conversationId);
    const target = conversation?.messages.flatMap(message => message.attachments.map((attachment, attachmentPosition) => ({ messageId: message.id, senderAddress: message.senderAddress, timestamp: message.timestamp, attachment, cursor: { sortAtMs: message.timestamp, localOrder: message.revision, messageId: message.id, attachmentPosition } }))).find(item => item.attachment.id === attachmentId && (!messageId || item.messageId === messageId));
    if (!target) throw fixtureError("not-found", "The media item was not found.");
    return { target, newer: [], older: [] };
  },
  media_page_newer: async () => ({ items: [] }),
  open_media: async id => {
    const attachment = fixtureSnapshot.conversations.flatMap(conversation => conversation.messages).flatMap(message => message.attachments).find(item => item.id === id);
    return attachment?.previewUrl ? { state: "ready" as const, url: attachment.previewUrl, mediaType: attachment.mediaType, byteSize: attachment.byteSize } : { state: "pending" as const };
  },
  close_media: async () => undefined,
  load_media: async id => fixtureBridge.open_media(id),
  publish_attachment: async () => null,
  open_composer: async () => undefined,
  set_start_at_login: async enabled => { fixtureSnapshot.desktop = { trayAvailable: true, startAtLogin: enabled, startupSupported: true, background: false }; },
  startup_status: async () => ({ state: fixtureSnapshot.desktop?.startAtLogin ? "on" : "off", background: fixtureSnapshot.desktop?.background ?? false }),
  set_open_in_background: async enabled => { fixtureSnapshot.desktop = { trayAvailable: true, startAtLogin: fixtureSnapshot.desktop?.startAtLogin ?? false, startupSupported: true, background: enabled }; },
  open_login_items: async () => undefined,
  get_notification_sound: async () => fixtureNotificationSound,
  set_notification_sound: async enabled => { fixtureNotificationSound = enabled; },
  get_notification_persistence: async () => ({ ...fixtureNotificationPersistence, supported: true, platform: "linux" }),
  set_notification_persistence: async value => { fixtureNotificationPersistence = value; },
  get_notification_quick_reply: async () => ({ enabled: fixtureNotificationQuickReply, supported: true }),
  set_notification_quick_reply: async enabled => { fixtureNotificationQuickReply = enabled; },
  notification_reply_recoveries: async () => ({ sessionGeneration: "fixture", items: [] }),
  claim_notification_reply_restore: async () => false,
  release_notification_reply_restore: async () => undefined,
  ack_notification_reply_restore: async () => undefined,
  discard_notification_reply: async () => undefined,
  popout_conversation: async conversationId => {
    if (!fixtureConversationIds().includes(conversationId)) throw fixtureError("not-found", "The requested conversation was not found.");
    fixtureSnapshot.head = { ...fixtureSnapshot.head, enabled: true, capability: "unconfirmed", pinnedConversationIds: [...new Set([...(fixtureSnapshot.head.pinnedConversationIds ?? []), conversationId])] };
    return { headCreated: true, warning: "Simulated fixture only; native floating input is not available." };
  },
  hide_head: async conversationId => { fixtureSnapshot.head = { ...fixtureSnapshot.head, pinnedConversationIds: fixtureSnapshot.head.pinnedConversationIds?.filter(id => id !== conversationId) }; }, close_composer: async () => undefined, close_head_panel: async () => undefined, set_maximize_button_region: async () => undefined,
  subscribe: listener => {
    fixtureChangeListeners.add(listener);
    return () => { fixtureChangeListeners.delete(listener); };
  },
  subscribe_maximize_button_hover: () => () => undefined,
  subscribe_drafts: () => () => undefined,
  send_typing: async () => undefined,
  set_typing_sharing: async () => undefined,
  get_diagnostics_state: async () => readFixtureDiagnostics(),
  send_diagnostics_report: async () => ({ reportId: "PEPPY-23456789", receivedEvents: 1 }),
  set_diagnostics_auto_share: async ({ enabled }) => {
    fixtureDiagnostics = { ...fixtureDiagnostics, autoShareEnabled: enabled, enabled };
    return { ...fixtureDiagnostics };
  },
  set_diagnostics_enabled: async ({ enabled }) => {
    fixtureDiagnostics = { ...fixtureDiagnostics, enabled };
    return { ...fixtureDiagnostics };
  },
  export_diagnostics_log: async (): Promise<DiagnosticsExportResult> => ({ outcome: fixtureDiagnostics.retainedBytes > 0 ? "saved" : "cancelled" }),
  clear_diagnostics_log: async () => {
    fixtureDiagnostics = { ...fixtureDiagnostics, retainedBytes: 0, storageError: false, enabled: fixtureDiagnostics.autoShareEnabled ? false : fixtureDiagnostics.enabled, autoShareEnabled: false };
    return { ...fixtureDiagnostics };
  },
  subscribe_typing: () => () => undefined,
  subscribe_lifecycle: () => () => undefined,
  subscribe_lifecycle_finished: () => () => undefined,
  acknowledge_lifecycle: async () => undefined,
  window: async () => undefined,
  list_devices: async () => ({ currentDeviceId: "device-desktop", devices: fixtureDevices.map(device => ({ ...device, ...(currentFixtureScenario().connector === "not-owner" && device.id === "device-desktop" ? { role: "device" } : {}) })) }),
  rename_device: async (deviceId, name) => {
    const device = fixtureDevices.find(item => item.id === deviceId);
    if (!device) throw fixtureError("device_not_found", "This device is no longer enrolled.");
    if (device.revoked) throw fixtureError("device_already_revoked", "This device was already removed.");
    device.name = name.trim();
  },
  revoke_device: async deviceId => {
    const device = fixtureDevices.find(item => item.id === deviceId);
    if (!device) throw fixtureError("device_not_found", "This device is no longer enrolled.");
    if (device.revoked) throw fixtureError("device_already_revoked", "This device was already removed.");
    if (device.id === "device-desktop") throw fixtureError("current_device", "This device cannot remove itself here.");
    device.revoked = true;
    if (device.id.startsWith("fixture-mcp-device-")) { fixtureMcpEnabled = false; fixtureMcpGrants.splice(0); }
  },
  mcp_status: async () => ({ vaultId: "11111111-1111-4111-8111-111111111111", available: true, serverOrigin: "https://push.example.com", hosted: true, device: fixtureMcpEnabled ? { deviceId: `fixture-mcp-device-${fixtureMcpGeneration}`, name: "Peppy MCP", state: "online" as const, lastSyncedAt: "Fixture", cleanupPending: false } : null }),
  mcp_enable: async () => { fixtureMcpEnabled = true; fixtureMcpGeneration += 1; fixtureDevices.push({ id: `fixture-mcp-device-${fixtureMcpGeneration}`, name: "Peppy MCP", kind: "desktop", role: "device", revoked: false }); return fixtureBridge.mcp_status(); },
  mcp_grants: async () => fixtureMcpGrants.map(grant => ({ ...grant })),
  mcp_revoke_grant: async id => { const index = fixtureMcpGrants.findIndex(grant => grant.id === id); if (index >= 0) fixtureMcpGrants.splice(index, 1); },
  webhooks_list: async (): Promise<WebhookList> => ({ available: true, webhooks: fixtureWebhooks.map(webhook => ({ ...webhook, filter: webhook.filter.map(entry => ({ ...entry })) })) }),
  webhook_create: async (input): Promise<WebhookCreated> => { const id = `00000000-0000-4000-8000-${String(++fixtureWebhookSequence).padStart(12, "0")}`; const webhook = fixtureWebhook(input, id); const secret = `whsec_fixture_${id.replaceAll("-", "")}`; fixtureWebhooks.push(webhook); fixtureWebhookSecrets.set(id, secret); return { webhook: { ...webhook }, secret }; },
  webhook_update: async (id, input) => { const index = fixtureWebhooks.findIndex(webhook => webhook.id === id); if (index < 0) throw fixtureError("webhook_not_found", "Webhook not found."); const current = fixtureWebhooks[index]; const webhook = { ...fixtureWebhook(input, id), createdAt: current.createdAt, lastDeliveryState: current.lastDeliveryState, lastDeliveryAt: current.lastDeliveryAt, lastStatusCode: current.lastStatusCode, lastError: current.lastError, pendingDeliveries: current.pendingDeliveries }; fixtureWebhooks[index] = webhook; return { ...webhook }; },
  webhook_delete: async id => { const index = fixtureWebhooks.findIndex(webhook => webhook.id === id); if (index < 0) throw fixtureError("webhook_not_found", "Webhook not found."); fixtureWebhooks.splice(index, 1); fixtureWebhookSecrets.delete(id); },
  webhook_reveal_secret: async id => { const secret = fixtureWebhookSecrets.get(id); if (!secret) throw fixtureError("webhook_not_found", "Webhook not found."); return { id, secret }; },
  webhook_rotate_secret: async id => { if (!fixtureWebhooks.some((webhook) => webhook.id === id)) throw fixtureError("webhook_not_found", "Webhook not found."); const secret = `whsec_fixture_${id.replaceAll("-", "")}_${++fixtureWebhookSequence}`; fixtureWebhookSecrets.set(id, secret); return { id, secret }; },
  webhook_test: async (): Promise<WebhookTestResult> => ({ ok: true, statusCode: 200, durationMs: 142, error: null }),
  mcp_authorization: async () => { throw fixtureError("unsupported", "MCP authorization is unavailable."); },
  mcp_approve_authorization: async () => { throw fixtureError("unsupported", "MCP authorization is unavailable."); },
  mcp_deny_authorization: async () => { throw fixtureError("unsupported", "MCP authorization is unavailable."); },
  list_contact_books: async () => fixtureContactBooks.map(book => ({ ...book, lookupExcluded: fixtureLookupExcludedBookIds.has(book.id) })),
  forget_contact_book: async bookId => {
    const index = fixtureContactBooks.findIndex(book => book.id === bookId);
    if (index < 0) throw fixtureError("not-found", "Contact book not found.");
    dropFixtureContactBook(index);
  },
  delete_contact_book: async bookId => {
    const index = fixtureContactBooks.findIndex(book => book.id === bookId);
    if (fixtureContactDeleteGate === "offline") throw fixtureError("offline", "Connect to the server to delete this book for all devices.");
    if (fixtureContactDeleteGate === "sync-not-current") throw fixtureError("sync-not-current", "Finish syncing to delete this book for all devices.");
    if (index < 0 || (!fixtureContactBooks[index].sourceRevoked && fixtureContactBooks[index].state !== "retired")) throw fixtureError("contact-book-not-deletable", "This contact book can't be deleted for all devices.");
    const book = dropFixtureContactBook(index);
    return { bookId, contacts: book.contactCount };
  },
  set_contact_book_lookup: async (bookId, enabled) => {
    if (!fixtureContactBooks.some(book => book.id === bookId)) throw fixtureError("not-found", "Contact book not found.");
    if (enabled) fixtureLookupExcludedBookIds.delete(bookId);
    else fixtureLookupExcludedBookIds.add(bookId);
  },
  list_contact_name_candidates: async address => {
    const candidates = fixtureNameCandidatesFor(address);
    const pin = fixtureNamePins.get(address);
    const pinned = pin && candidates.some(candidate => candidate.bookId === pin.bookId && candidate.contactId === pin.contactId) ? pin : null;
    return { candidates, pinned, moreIndexing: false };
  },
  set_contact_name_pin: async (address, bookId, contactId) => {
    if (!fixtureNameCandidatesFor(address).some(candidate => candidate.bookId === bookId && candidate.contactId === contactId)) throw fixtureError("not-found", "Contact not found.");
    fixtureNamePins.set(address, { bookId, contactId });
  },
  clear_contact_name_pin: async address => { fixtureNamePins.delete(address); },
  list_contacts: async (bookId, query = "", offset = 0, sort = { key: "family" as const, direction: "asc" as const }) => {
    await fixtureContactLatency();
    return sortedFixtureContacts(bookId, query, sort).slice(offset, offset + FIXTURE_CONTACT_PAGE_SIZE);
  },
  list_contacts_page: async (bookId, request) => {
    await fixtureContactLatency();
    const sorted = sortedFixtureContacts(bookId, request.query?.trim() ?? "", request.sort ?? { key: "family", direction: "asc" });
    const start = decodeFixtureContactCursor(request.cursor);
    // Mirrors core: `through` extends the page to include the target, at most 2,000 rows from the start.
    const throughIndex = request.through === undefined ? -1 : sorted.findIndex(contact => contact.id === request.through);
    const found = throughIndex >= start && throughIndex - start < FIXTURE_CONTACT_THROUGH_MAX;
    const count = found ? Math.max(FIXTURE_CONTACT_PAGE_SIZE, throughIndex - start + 1) : FIXTURE_CONTACT_PAGE_SIZE;
    const pageEnd = Math.min(sorted.length, start + count);
    return {
      contacts: sorted.slice(start, pageEnd),
      total: sorted.length,
      ...(pageEnd < sorted.length ? { nextCursor: encodeFixtureContactCursor(pageEnd) } : {}),
      ...(request.through === undefined ? {} : { throughFound: found }),
    };
  },
  submit_contact_edit: async () => ({ state: "pending", requestId: `fixture-${Date.now()}` }),
  list_contact_edits: async bookId => [{ requestId: "edit-aurora", bookId: bookId ?? "book-pixel8", state: "pending" }],
  search_contact_recipients: async query => {
    const needle = query.trim().toLowerCase();
    if (!needle) return [];
    const people = [
      { contactId: "contact-aurora", name: "Aurora Chen", phones: [{ id: "p-aurora", label: "mobile", number: "+12025550123" }] },
      { contactId: "contact-sol", name: "Sol Rivera", phones: [{ id: "p-sol-1", label: "mobile", number: "+12025550160" }, { id: "p-sol-2", label: "work", number: "+12025550161" }] },
    ];
    const digits = needle.replace(/\D/g, "");
    return people.flatMap(person => person.phones
      .filter(phone => person.name.toLowerCase().includes(needle) || (digits.length >= 2 && phone.number.includes(digits)))
      .map(phone => ({ address: phone.number, bookId: "book-pixel8", displayName: person.name, number: phone.number, label: phone.label, normalized: true, contactId: person.contactId, phoneId: phone.id })));
  },
  request_contact_repair: async () => ({ repairRequired: true }),
  request_contact_sync: async bookId => {
    const status: ContactScanStatus = { requestId: `scan-${bookId}`, bookId, state: "waiting", expiresAt: Math.floor(Date.now() / 1000) + 604800 };
    fixtureScanStatuses.set(bookId, status);
    return status;
  },
  get_contact_sync_request: async bookId => fixtureScanStatuses.get(bookId) ?? null,
  pick_contact_photo: async () => ({ dataUrl: "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==", naturalWidth: 1, naturalHeight: 1 }),
  list_restorable_contacts: async bookId => [{ id: "contact-deleted", bookId, displayName: "Casey Rowan", deletedAt: "Yesterday" }],
  restore_contact: async () => ({ state: "pending", requestId: `fixture-restore-${Date.now()}` }),
  hosted_account: async () => fixtureAccount(),
  attachment_retention_status: async () => ({ kind: "unsupported" }),
  account_access: async () => ({ kind: "unsupported" }),
  attachment_retention_state: async () => ({ remote: "available", localAvailable: false }),
  hosted_origin_url: async () => "https://peppy.pro",
  hosted_sign_in: async () => ({ ...fixtureAccount(), signedIn: true, accountLabel: "Fixture account", classification: "new" }),
  hosted_sign_out: async () => undefined,
  hosted_delete_account: async () => "deleted",
  hosted_deletion_status: async () => ({ executeAfter: null, cancellable: false }),
  hosted_cancel_account_deletion: async () => undefined,
  hosted_open_billing: async () => undefined,
  hosted_provision: async () => undefined,
  billing_summary: async () => ({ provider: "none", manageableIn: "website", planActive: false, storagePacks: 0, storageRenewsWithoutPlan: false, deletionPending: false }),
  purchase_options: async () => ({ appStore: false, website: true }),
  store_products: async () => [
    { id: "org.peppy.desktop.plan.monthly", kind: "plan", displayName: "Peppy Hosted Monthly", displayPrice: "$4.99", period: "month" },
    { id: "org.peppy.desktop.storage.packs.1", kind: "storage", displayName: "Extra storage", displayPrice: "$0.99", period: "month", storageBytes: 5 * 1024 * 1024 * 1024 },
  ],
  store_purchase: async () => "purchased",
  store_restore: async () => undefined,
  open_store_subscriptions: async () => undefined,
  open_play_subscriptions: async () => undefined,
  enrollment_discover: async origin => ({ mode: "community", stage: "server", origin }),
  enrollment_start_over: async () => ({ mode: "community", stage: "setup" }),
  enrollment_create_owner: async () => ({ mode: "community", stage: "ready", owner: true }),
  enrollment_sign_in: async () => ({ mode: "community", stage: "locked" }),
  enrollment_connect_shared_secret: async () => ({ mode: "community", stage: "waiting_phone" }),
  enrollment_begin_vault_request: async input => ({ mode: "community", stage: "invite_waiting", displayName: input.displayName }),
  enrollment_vault_request_status: async () => ({ mode: "community", stage: "invite_waiting" }),
  enrollment_create_vault: async () => ({ mode: "community", stage: "ready", owner: true }),
  enrollment_add_phone: async () => ({ mode: "community", stage: "waiting_phone" }),
  enrollment_rotate_phone: async () => ({ mode: "community", stage: "waiting_phone" }),
  enrollment_cancel_phone: async () => ({ mode: "community", stage: "ready", owner: true }),
  reveal_vault_secret: async () => undefined,
  enrollment_status: async () => fixturePhoneApproved
    ? ({ mode: "community", stage: "phone_connected", owner: true })
    : ({ mode: "community", stage: "server" }),
  enrollment_approve: async () => {
    fixturePhoneApproved = true;
    return { mode: "community", stage: "phone_approved", owner: true };
  },
  enrollment_cancel: async () => undefined,
  enrollment_sign_out: async () => undefined,
  enrollment_connect_computer: async () => ({ stage: "computer_waiting", qrPayload: "fixture-computer-qr", awaitingOwner: true, computerClaimant: true }),
  enrollment_computer_status: async () => ({ stage: "computer_waiting", qrPayload: "fixture-computer-qr", awaitingOwner: true, computerClaimant: true }),
  enrollment_confirm_computer: async () => ({ stage: "computer_finishing", awaitingOwner: false, computerClaimant: true }),
  enrollment_cancel_computer: async () => undefined,
  plugins_list: async () => fixturePlugins.map(clonePlugin),
  plugin_phone_rules: async () => [],
  plugin_pick_package: async source => {
    const preview = source === "zip" ? structuredClone(fixtureZipPackage) : fixturePickCycle[fixturePickIndex++ % fixturePickCycle.length]();
    return fixtureStorePreview(preview);
  },
  plugins_developer_folders_status: async () => fixtureDeveloperFolders,
  plugins_set_developer_folders: async enabled => {
    fixtureDeveloperFolders = enabled;
    return fixtureDeveloperFolders;
  },
  plugin_install: async previewId => fixturePluginInstall(previewId),
  plugin_set_enabled: async (id, enabled) => {
    const plugin = fixtureFindPlugin(id);
    if (plugin.state !== "needs_approval") plugin.state = enabled ? (plugin.state === "disabled" ? "enabled" : plugin.state) : "disabled";
    return clonePlugin(plugin);
  },
  plugin_reload: async id => {
    const plugin = fixtureFindPlugin(id);
    if (plugin.state === "stopped") {
      plugin.state = "enabled";
      delete plugin.stopReason;
    }
    return clonePlugin(plugin);
  },
  plugin_remove: async id => {
    const index = fixturePlugins.findIndex(plugin => plugin.id === id);
    if (index < 0) throw fixtureError("plugin-not-found", "Plugin not found.");
    fixturePlugins.splice(index, 1);
  },
  plugin_render: async request => fixturePluginRender(request),
  plugin_action: async request => fixturePluginAction(request),
  plugin_resolve_link: (url, requestId) => fixtureResolveLink(url, requestId),
  plugin_fetch_update: (id, requestId) => fixtureFetchUpdate(id, requestId),
  plugin_cancel_download: async requestId => {
    fixtureDownloads.get(requestId)?.();
  },
  plugin_check_updates: async id => {
    const source = fixtureLinkSource(id);
    if (source.checkUpdates) source.lastCheckedAt = new Date().toISOString();
    return clonePlugin(fixtureFindPlugin(id));
  },
  plugin_set_update_checks: async (id, enabled) => {
    const plugin = fixtureFindPlugin(id);
    const source = fixtureLinkSource(id);
    source.checkUpdates = enabled;
    if (enabled) source.lastCheckedAt = new Date().toISOString();
    else delete plugin.updateAvailable;
    return clonePlugin(plugin);
  },
  subscribe_plugins_changed: listener => {
    fixturePluginsChangedListeners.add(listener);
    return () => {
      fixturePluginsChangedListeners.delete(listener);
    };
  },
  connectors_status: async () => {
    if (currentFixtureScenario().connector === "load-error") throw fixtureError("connector-unavailable", "Connected apps can't be checked right now.");
    return fixtureConnectorStatus();
  },
  connector_enable: async () => {
    if (currentFixtureScenario().connector === "consent-error") throw fixtureError("connector-enable-failed", "Connected apps couldn't be turned on.");
    Object.assign(fixtureConnectorState(), { enabled: true, registered: true });
    return fixtureConnectorStatus();
  },
  connector_disable: async () => { Object.assign(fixtureConnectorState(), { enabled: false, registered: false }); return fixtureConnectorStatus(); },
  connector_login_start: async ({ network, flow }) => {
    if (network !== fixtureWhatsAppNetwork.id) throw fixtureError("connector-unknown-network", "That network isn't available.");
    if ([...fixtureLogins.values()].some(login => !login.cancelled)) throw fixtureError("login_active", "A sign-in is already open.");
    fixtureLoginCount += 1;
    const loginId = `fixture-login-${fixtureLoginCount}`;
    const steps = fixtureLoginScript(fixtureLoginKind(flow), fixtureLoginCount);
    fixtureLogins.set(loginId, { network, startedAt: Date.now(), cancelled: false, awaitingInput: steps.some(entry => entry.step.type === "user_input"), steps });
    return { loginId };
  },
  connector_login_input: async ({ loginId }) => {
    const login = fixtureLogins.get(loginId);
    if (!login) throw fixtureError("login-not-found", "This sign-in has ended.");
    login.awaitingInput = false;
    login.startedAt = Date.now();
  },
  connector_login_cancel: async ({ loginId }) => { const login = fixtureLogins.get(loginId); if (login) login.cancelled = true; },
  connector_login_steps: async ({ loginId, after }) => {
    const login = fixtureLogins.get(loginId);
    if (!login) throw fixtureError("login-not-found", "This sign-in has ended.");
    await new Promise(resolve => setTimeout(resolve, 250));
    if (login.cancelled) return { steps: [{ seq: login.steps.length + 1, step: { type: "cancelled" } }] };
    const elapsed = Date.now() - login.startedAt;
    const numbered = login.steps.map((entry, index) => ({ seq: index + 1, ...entry })).filter(entry => entry.seq > after && entry.atMs <= elapsed);
    // While the person owes input, only the input step itself is released.
    const ready = login.awaitingInput ? numbered.filter(entry => entry.step.type === "user_input") : numbered;
    for (const entry of ready) {
      if (entry.step.type !== "complete") continue;
      const { accountId, displayName } = entry.step;
      fixtureConnectorAccounts = [...fixtureConnectorAccounts.filter(account => account.accountId !== accountId), { network: login.network, accountId, displayName, state: "connected" }];
    }
    return { steps: ready.map(({ seq, step }) => ({ seq, step })) };
  },
  connector_accounts: async () => ({ accounts: fixtureConnectorAccounts.map(account => ({ ...account })) }),
  connector_logout: async ({ accountId }) => {
    if (currentFixtureScenario().connector === "logout-error") throw fixtureError("connector-logout-failed", "Couldn't sign out.");
    fixtureConnectorAccounts = fixtureConnectorAccounts.map(account => account.accountId === accountId ? { ...account, state: "logged_out" } : account);
  },


};
