import type { AttachmentView, ConversationView, DesktopSnapshot, GroupNameChangeUnavailableReason, GroupNameChangeView, GroupNoticeView, GroupView, LocalSearchPage, MessageStatus, MessageView, MessageWindow, SendDraftInput, SendResultView, TypingSignal } from "@peppy/desktop-ui/bridge-contracts";
type ConversationSource = NonNullable<ConversationView["source"]>;
type NetworkAccountState = NonNullable<ConversationSource["accountState"]>;
const NETWORK_ACCOUNT_STATES: readonly NetworkAccountState[] = ["connected", "connecting", "logged_out", "bad_credentials", "paused"];

/**
 * Boundary checks for the group fields the browser worker sends back. Each parser returns a value
 * the UI can rely on, or undefined (or throws, for send results) when the payload is malformed.
 * Unknown fields are dropped, never passed through.
 */

const GROUP_NAME_MAX_LENGTH = 100;
const GROUP_STATES: readonly GroupView["state"][] = ["unlinked", "proving", "live", "paused", "withdrawn"];
const SEND_REASONS: readonly NonNullable<SendResultView["reason"]>[] = ["members_changed", "update_required", "withdrawn", "create_unconfirmed", "create_not_rcs"];
const SEND_STATUSES: readonly MessageStatus[] = ["queued-local", "server-accepted", "gateway-persisted", "preparing", "submitted", "sent", "delivery-confirmed", "failed-before-submit", "failed-confirmed", "unknown", "read"];
const DECIMAL = /^(0|[1-9]\d*)$/;
const CANONICAL_E164 = /^\+[1-9]\d{6,14}$/;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

const isAddress = (value: unknown): value is string => typeof value === "string" && CANONICAL_E164.test(value);
const isDecimal = (value: unknown): value is string => typeof value === "string" && DECIMAL.test(value);
const NOTICE_KINDS: readonly GroupNoticeView["kind"][] = ["renamed", "added", "removed"];

function isGroupState(value: unknown): value is GroupView["state"] {
  return GROUP_STATES.some((state) => state === value);
}

function isSendReason(value: unknown): value is NonNullable<SendResultView["reason"]> {
  return SEND_REASONS.some((reason) => reason === value);
}

function isSendStatus(value: unknown): value is MessageStatus {
  return SEND_STATUSES.some((status) => status === value);
}

/** Parses a conversation's group projection. Returns undefined when any required field is malformed. */
export function parseGroupView(value: unknown): GroupView | undefined {
  if (!isRecord(value)) return undefined;
  const { name, members, state, memberRevision, canCreate, createNeedsConfirmation, canChangeMembers, memberChanges, memberChangeSettling, canChangeName, nameChangeUnavailableReason, nameChange, notices } = value;
  if (name !== undefined && typeof name !== "string") return undefined;
  if (!Array.isArray(members) || !members.every(isAddress)) return undefined;
  if (!isGroupState(state) || !isDecimal(memberRevision)) return undefined;
  if (typeof canCreate !== "boolean" || typeof createNeedsConfirmation !== "boolean") return undefined;
  // An omitted member-change field comes from an older worker and takes its default; a present malformed value rejects the group.
  const permission = canChangeMembers === undefined ? false : canChangeMembers;
  const settling = memberChangeSettling === undefined ? false : memberChangeSettling;
  const changes = memberChanges === undefined ? [] : memberChanges;
  if (typeof permission !== "boolean" || typeof settling !== "boolean" || !Array.isArray(changes)) return undefined;
  // The same default rule applies to the name permission; a malformed name permission rejects the group.
  const namePermission = canChangeName === undefined ? false : canChangeName;
  if (typeof namePermission !== "boolean") return undefined;
  const unavailableReason = parseNameChangeUnavailableReason(nameChangeUnavailableReason);
  const parsedNameChange = parseGroupNameChange(nameChange);
  return {
    ...(name === undefined ? {} : { name }),
    members: [...members],
    state,
    memberRevision,
    canCreate,
    createNeedsConfirmation,
    canChangeMembers: permission,
    memberChanges: changes.flatMap(parseGroupMemberChange),
    memberChangeSettling: settling,
    canChangeName: namePermission,
    ...(unavailableReason === undefined ? {} : { nameChangeUnavailableReason: unavailableReason }),
    ...(parsedNameChange === undefined ? {} : { nameChange: parsedNameChange }),
    notices: Array.isArray(notices) ? notices.flatMap(parseGroupNotice) : [],
  };
}

const NAME_CHANGE_UNAVAILABLE_REASONS: readonly GroupNameChangeUnavailableReason[] = ["paused", "needs_phone_update", "offline", "busy"];
const NAME_CHANGE_STATES: readonly GroupNameChangeView["state"][] = ["sending", "not_done", "unknown"];
const NAME_CHANGE_REASONS: readonly NonNullable<GroupNameChangeView["reason"]>[] = ["expired", "group_unavailable", "link_unavailable", "rejected", "busy"];

/** An unknown unavailable reason is dropped; the permission it explains is still reported. */
function parseNameChangeUnavailableReason(value: unknown): GroupNameChangeUnavailableReason | undefined {
  return NAME_CHANGE_UNAVAILABLE_REASONS.find((reason) => reason === value);
}

/** A shared-name change this device still shows. A malformed change is dropped alone; a malformed reason is dropped with only that field. */
function parseGroupNameChange(value: unknown): GroupNameChangeView | undefined {
  if (!isRecord(value)) return undefined;
  const { requestId, name, state, reason } = value;
  if (typeof requestId !== "string" || requestId.length === 0) return undefined;
  if (typeof name !== "string" || name.length === 0) return undefined;
  const parsedState = NAME_CHANGE_STATES.find((item) => item === state);
  if (parsedState === undefined) return undefined;
  const parsedReason = NAME_CHANGE_REASONS.find((item) => item === reason);
  return {
    requestId,
    name,
    state: parsedState,
    ...(parsedReason === undefined ? {} : { reason: parsedReason }),
  };
}

type GroupMemberChangeItem = GroupView["memberChanges"][number];
const MEMBER_CHANGE_STATES: readonly GroupMemberChangeItem["state"][] = ["sending", "not_done", "unknown"];
const MEMBER_CHANGE_REASONS: readonly NonNullable<GroupMemberChangeItem["reason"]>[] = ["expired", "members_changed", "already_member", "not_member", "group_unavailable", "link_unavailable", "rejected", "busy"];

/** A member-change request this device still shows. A malformed request is dropped alone; a malformed reason is dropped with only that field. */
function parseGroupMemberChange(value: unknown): GroupMemberChangeItem[] {
  if (!isRecord(value)) return [];
  const { requestId, action, member, state, reason } = value;
  if (typeof requestId !== "string" || requestId.length === 0) return [];
  if (action !== "add" && action !== "remove") return [];
  if (!isAddress(member)) return [];
  const parsedState = MEMBER_CHANGE_STATES.find((item) => item === state);
  if (parsedState === undefined) return [];
  const parsedReason = MEMBER_CHANGE_REASONS.find((item) => item === reason);
  return [{
    requestId,
    action,
    member,
    state: parsedState,
    ...(parsedReason === undefined ? {} : { reason: parsedReason }),
  }];
}

/** A notice the core could not describe is dropped alone; the others still show. */
function parseGroupNotice(value: unknown): GroupNoticeView[] {
  if (!isRecord(value) || !NOTICE_KINDS.some((kind) => kind === value.kind) || !isDecimal(value.atMs)) return [];
  if (value.name !== undefined && typeof value.name !== "string") return [];
  if (value.member !== undefined && !isAddress(value.member)) return [];
  if (value.kind !== "renamed" && value.member === undefined) return [];
  return [{
    kind: value.kind as GroupNoticeView["kind"],
    atMs: value.atMs,
    ...(value.name === undefined ? {} : { name: value.name }),
    ...(value.member === undefined ? {} : { member: value.member }),
  } as GroupNoticeView];
}

const RCS_STATES: readonly NonNullable<AttachmentView["rcsState"]>[] = ["downloading", "stored", "too_large", "quota_full", "failed", "expired"];
const RCS_SEND_STATUSES: readonly NonNullable<AttachmentView["rcsSendStatus"]>[] = ["sending", "sent", "not_sent", "send_failed", "outcome_unknown", "members_changed"];

/** Keeps only the RCS fields the UI understands. A malformed field is dropped alone, the attachment stays. */
export function parseRcsAttachmentFields(value: Record<string, unknown>): Pick<AttachmentView, "rcsState" | "rcsSendStatus" | "index"> {
  const rcsState = RCS_STATES.find((state) => state === value.rcsState);
  const rcsSendStatus = RCS_SEND_STATUSES.find((status) => status === value.rcsSendStatus);
  const index = typeof value.index === "number" && Number.isSafeInteger(value.index) && value.index >= 0 ? value.index : undefined;
  return {
    ...(rcsState === undefined ? {} : { rcsState }),
    ...(rcsSendStatus === undefined ? {} : { rcsSendStatus }),
    ...(index === undefined ? {} : { index }),
  };
}

function normalizeAttachment(value: AttachmentView): AttachmentView {
  const { rcsState: _state, rcsSendStatus: _status, index: _index, ...rest } = value;
  return { ...rest, ...parseRcsAttachmentFields(value) };
}

function normalizeRcsMessage(message: MessageView): MessageView {
  return Array.isArray(message.attachments)
    ? { ...message, attachments: message.attachments.map(normalizeAttachment) }
    : message;
}

function normalizeRcsMessages(snapshot: DesktopSnapshot): DesktopSnapshot {
  if (!Array.isArray(snapshot.conversations) || !snapshot.conversations.some((conversation) => Array.isArray(conversation.messages) && conversation.messages.some((message) => Array.isArray(message.attachments) && message.attachments.length > 0))) return snapshot;
  return {
    ...snapshot,
    conversations: snapshot.conversations.map((conversation) => Array.isArray(conversation.messages)
      ? { ...conversation, messages: conversation.messages.map(normalizeRcsMessage) }
      : conversation),
  };
}

/** Normalizes RCS attachment fields from a paged message response as well as snapshots. */
export function normalizeMessageWindow(window: MessageWindow): MessageWindow {
  return { ...window, messages: window.messages.map(normalizeRcsMessage) };
}

/** Parses a network conversation's source. Returns undefined for anything that is not a complete network source. */
export function parseConversationSource(value: unknown): ConversationSource | undefined {
  if (!isRecord(value) || value.kind !== "network") return undefined;
  const { network, accountId, label, accountState, accountLabel } = value;
  if (typeof network !== "string" || typeof accountId !== "string" || typeof label !== "string") return undefined;
  const state = NETWORK_ACCOUNT_STATES.find((item) => item === accountState);
  return {
    kind: "network",
    network,
    accountId,
    label,
    ...(state === undefined ? {} : { accountState: state }),
    ...(typeof accountLabel === "string" ? { accountLabel } : {}),
  };
}

/** Keeps a valid `source`, drops a malformed one alone. Carrier items carry no `source` and stay so. */
function normalizeSource<T extends object>(item: T): T {
  if (!("source" in item)) return item;
  const { source, ...rest } = item as T & { source: unknown };
  const parsed = parseConversationSource(source);
  return (parsed ? { ...rest, source: parsed } : rest) as T;
}

/** Keeps a string nickname and drops any other value alone; the conversation name is never changed. */
function normalizeNickname<T extends object>(item: T): T {
  if (!("nickname" in item) || typeof (item as { nickname: unknown }).nickname === "string") return item;
  const { nickname: _dropped, ...rest } = item as T & { nickname: unknown };
  return rest as T;
}

/** Keeps every conversation; drops only a malformed `group`, `source`, or `nickname` so one bad projection cannot blank the list. Also checks RCS attachment fields. */
export function normalizeGroupSnapshot(snapshot: DesktopSnapshot): DesktopSnapshot {
  const checked = normalizeRcsMessages(snapshot);
  if (!Array.isArray(checked.conversations) || !checked.conversations.some((conversation) => "group" in conversation || "source" in conversation || "nickname" in conversation)) return checked;
  return { ...checked, conversations: checked.conversations.map((conversation) => normalizeNickname(normalizeSource(normalizeConversationGroup(conversation)))) };
}

/** Checks each search hit's network source; a malformed source is dropped and the hit stays. */
export function normalizeLocalSearchPage(page: LocalSearchPage): LocalSearchPage {
  if (!Array.isArray(page.items)) return page;
  return { ...page, items: page.items.map(normalizeSource) };
}

function normalizeConversationGroup(conversation: ConversationView): ConversationView {
  if (!("group" in conversation)) return conversation;
  const group = parseGroupView(conversation.group);
  const { group: _dropped, ...rest } = conversation;
  return group ? { ...rest, group } : rest;
}

/**
 * Parses a send result. Throws on a malformed envelope, because the composer cannot tell whether
 * the message went out. Group refusal fields are checked and dropped when they are malformed.
 */
export function parseSendResult(value: unknown): SendResultView {
  if (!isRecord(value) || typeof value.accepted !== "boolean" || !isSendStatus(value.status)) throw new Error("Invalid send result.");
  const reason = isSendReason(value.reason) ? value.reason : undefined;
  const group = parseRefusedGroup(value.group);
  const refusedAttachmentIds = Array.isArray(value.refusedAttachmentIds) && value.refusedAttachmentIds.every((id) => typeof id === "string") ? [...value.refusedAttachmentIds] : undefined;
  return {
    accepted: value.accepted,
    status: value.status,
    ...(typeof value.conversationId === "string" && value.conversationId.length > 0 ? { conversationId: value.conversationId } : {}),
    ...(reason === undefined ? {} : { reason }),
    ...(refusedAttachmentIds === undefined ? {} : { refusedAttachmentIds }),
    ...(typeof value.revision === "string" ? { revision: value.revision } : {}),
    ...(typeof value.parts === "number" && Number.isSafeInteger(value.parts) ? { parts: value.parts } : {}),
    ...(group === undefined ? {} : { group }),
  };
}

function parseRefusedGroup(value: unknown): SendResultView["group"] | undefined {
  if (!isRecord(value) || !Array.isArray(value.members) || !value.members.every(isAddress) || !isDecimal(value.memberRevision)) return undefined;
  return { members: [...value.members], memberRevision: value.memberRevision };
}

/** Parses a typing signal; `participant` is required to attribute a group signal and must be canonical. */
export function parseTypingSignal(value: unknown): TypingSignal | undefined {
  if (!isRecord(value) || typeof value.conversationId !== "string") return undefined;
  if (value.state !== "started" && value.state !== "stopped") return undefined;
  if (value.expiresAtMs !== undefined && !isDecimal(value.expiresAtMs)) return undefined;
  if (value.participant !== undefined && !isAddress(value.participant)) return undefined;
  return {
    conversationId: value.conversationId,
    state: value.state,
    ...(value.expiresAtMs === undefined ? {} : { expiresAtMs: value.expiresAtMs }),
    ...(value.participant === undefined ? {} : { participant: value.participant }),
  };
}

type GroupDraftFields = Pick<SendDraftInput, "groupName" | "expectedMemberRevision" | "groupCreateConfirmDuplicate">;

/** Validates the outgoing group fields before they reach the worker. Throws on an invalid value. */
export function groupDraftFields(input: GroupDraftFields): GroupDraftFields {
  if (input.groupName !== undefined && (typeof input.groupName !== "string" || Array.from(input.groupName).length > GROUP_NAME_MAX_LENGTH)) throw new Error("Invalid group name.");
  if (input.expectedMemberRevision !== undefined && !isDecimal(input.expectedMemberRevision)) throw new Error("Invalid member revision.");
  if (input.groupCreateConfirmDuplicate !== undefined && typeof input.groupCreateConfirmDuplicate !== "boolean") throw new Error("Invalid group create confirmation.");
  return {
    ...(input.groupName === undefined ? {} : { groupName: input.groupName }),
    ...(input.expectedMemberRevision === undefined ? {} : { expectedMemberRevision: input.expectedMemberRevision }),
    ...(input.groupCreateConfirmDuplicate === undefined ? {} : { groupCreateConfirmDuplicate: input.groupCreateConfirmDuplicate }),
  };
}
