import { vi } from "vitest";
import { canonicalRecipientAddress } from "@peppy/desktop-ui";
import { conversationWireDefaults } from "./conversationWireDefaults";
import { bridge, type ContactBookView, type ConversationView, type DesktopSnapshot, type Draft, type DraftInput, type GatewayView, type SendDraftInput } from "../bridge/bridge";
import type { GroupView } from "@peppy/desktop-ui/bridge-contracts";
import { dismissMemberChange, type MemberChangeOutcome, requestMemberChange, settleMemberChange, setRoster } from "../bridge/fixtureGroupMemberChanges";
import { dismissGroupNameChange, type GroupNameChangeOutcome, requestGroupNameChange, settleGroupNameChange } from "../bridge/fixtureGroupNameChanges";
import type { MemberChangeRequest, MemberChangeResult } from "../group/memberChangeTypes";

const APP_HOST_RECIPIENT_PATTERN = /^\+[1-9]\d{6,14}$/;

export type HostError = { code: string; message: string };

export const SMS_ONLY: GatewayView = {
  id: "gw-phone",
  name: "Phone",
  simId: "sim-1",
  online: false,
  simulated: false,
  supportsSms: true,
  supportsMms: false,
  availability: "unknown",
  settingUp: false,
  wakeRoute: false,
};
export const MMS_SIM: GatewayView = { ...SMS_ONLY, simId: "sim-2", supportsMms: true, mmsContentVersion: 2 };

/**
 * In-memory stand-in for the native host contract (apps/desktop/src-tauri/src/session.rs):
 * an empty draft ID asks the host to create the draft (and, with an empty conversation ID, a new
 * conversation); saves are CAS on `expectedRevision`; sends use the STORED draft and clear its
 * message fields while retaining its identity, route, and recipients.
 */
/**
 * The host's draft map. Every draft ID that enters it is registered as issued, whichever path wrote it, so a seeded or
 * directly written ID is never minted again after it is removed.
 */
class IssuedDraftMap extends Map<string, Draft> {
  constructor(private readonly issuedIds: Set<string>) {
    super();
  }
  override set(conversationId: string, draft: Draft): this {
    this.issuedIds.add(draft.id);
    return super.set(conversationId, draft);
  }
}

export function createHost() {
  let created = 0;
  let memberChangeCount = 0;
  let nameChangeCount = 0;
  /** Every draft ID this host has issued, or seen enter its draft map: none is handed out again. */
  const issuedDraftIds = new Set<string>();
  /** The issue sequence of each minted draft, the order native `local_order` gives; a seeded draft has none. */
  const issueOrder = new Map<string, number>();
  let issues = 0;
  /** The conversation's first draft is `draft-<conversation>`; a later one takes the smallest unused `-n` suffix. */
  const mintDraftId = (conversationId: string) => {
    const base = `draft-${conversationId}`;
    const taken = (id: string) => issuedDraftIds.has(id);
    let id = base;
    for (let suffix = 2; taken(id); suffix++) id = `${base}-${suffix}`;
    issuedDraftIds.add(id);
    issueOrder.set(id, ++issues);
    return id;
  };
  const host = {
    gateways: [SMS_ONLY, MMS_SIM] as GatewayView[],
    connection: {
      state: "connected",
      origin: "https://example.test",
    } as DesktopSnapshot["connection"],
    encryption: { state: "unlocked" } as DesktopSnapshot["encryption"],
    desktop: { trayAvailable: true, startAtLogin: false, startupSupported: true, background: false } as NonNullable<DesktopSnapshot["desktop"]>,
    head: { enabled: false, capability: "unsupported" } as DesktopSnapshot["head"],
    conversations: [
      {
        id: "aurora",
        name: "Aurora",
        preview: "Hello",
        unread: 1,
        messages: [
          {
            id: "m-aurora",
            revision: "1",
            sender: "other",
            body: "Hello from Aurora",
            timestamp: "now",
            attachments: [
              {
                id: "photo-1",
                name: "photo.png",
                mediaType: "image/png",
                byteSize: 10,
                state: "ready",
                transfer: "download",
                retryable: true,
              },
            ],
          },
        ],
      },
      {
        id: "river",
        name: "River",
        preview: "Hi",
        unread: 0,
        messages: [
          {
            id: "m-river",
            revision: "1",
            sender: "other",
            body: "Hello from River",
            timestamp: "now",
            attachments: [],
          },
        ],
      },
    ] as ConversationView[],
    drafts: new IssuedDraftMap(issuedDraftIds),
    /** Draft IDs whose draft carries a compose intent; a row's composeIntent is derived from its own draft. */
    composeIntentDraftIds: new Set<string>(),
    /** Draft IDs a return moved, mapped to the draft that replaced them; a stale save is answered with draft-moved. */
    draftRedirects: new Map<string, string>(),
    /** The conversation each redirected draft ID was recorded under, so a pairing with another conversation is refused. */
    draftRedirectSources: new Map<string, string>(),
    failSaves: undefined as HostError | undefined,
    contactResolution: undefined as DesktopSnapshot["contactResolution"],
    contactBooks: [] as ContactBookView[],
    notifications: [] as DesktopSnapshot["notifications"],
    appFilters: [] as DesktopSnapshot["appFilters"],
    sent: [] as Draft[],
    memberChangeRequests: [] as Parameters<typeof bridge.request_group_member_change>[0][],
    dismissedMemberChanges: [] as string[],
    nameChangeRequests: [] as Parameters<typeof bridge.request_group_name_change>[0][],
    dismissedNameChanges: [] as string[],
    nicknameUpdates: [] as Array<{ conversationId: string; nickname: string | null }>,
    load(conversationId?: string): DesktopSnapshot {
      const known = [
        ...host.conversations.map((c) => c.id),
        ...host.drafts.keys(),
      ];
      const active =
        conversationId && known.includes(conversationId)
          ? conversationId
          : known[0];
      // Derived from each conversation's own draft, as the host reports it; draft-only means no stored history.
      const listed = host.conversations.map((c) => {
        const own = host.drafts.get(c.id);
        const composeIntent = Boolean(own && host.composeIntentDraftIds.has(own.id));
        return {
          ...c,
          composeIntent,
          draftOnly: composeIntent && c.messages.length === 0,
          messages: c.id === active ? c.messages : [],
        };
      });
      const draftOnly = [...host.drafts.values()]
        .filter(
          (d) => !host.conversations.some((c) => c.id === d.conversationId),
        )
        .map((d) => ({
          ...conversationWireDefaults,
          id: d.conversationId,
          name: d.recipientIds.join(", ") || "New message",
          preview: "Draft",
          unread: 0,
          messages: [],
          draftOnly: true,
          composeIntent: true,
          recipientlessDraft: d.recipientIds.length === 0,
        }));
      return {
        writesPaused: false, version: "1",
        mode: "native",
        connection: host.connection,
        encryption: host.encryption,
        gateways: host.gateways,
        conversations: [...listed, ...draftOnly],
        activeConversationId: active,
        draft: active ? host.drafts.get(active) : undefined,
        desktop: host.desktop,
        head: host.head,
        pendingCount: 0,
        quarantineCount: 0,
        notifications: host.notifications,
        contactResolution: host.contactResolution,
        contactBooks: host.contactBooks,
        appFilters: host.appFilters,
        notificationPreferences: {
          messageBanners: true,
          mirroredBanners: true,
          preview: "full",
        },
      };
    },
    /** Group member changes: refusals come back synchronously; an accepted request is a sending row (see groupMemberChanges.ts). */
    requestGroupMemberChange(input: MemberChangeRequest & { conversationId: string }): MemberChangeResult {
      host.memberChangeRequests.push(input);
      const group = host.groupOf(input.conversationId);
      if (!group) return { accepted: false, reason: "group_unavailable" };
      return requestMemberChange(group, input, `member-change-${++memberChangeCount}`);
    },
    /** Drives an outcome the native core would report later; the roster is not touched. */
    settleGroupMemberChange(requestId: string, outcome: MemberChangeOutcome): void {
      const group = host.groupWithChange(requestId);
      if (group) settleMemberChange(group, requestId, outcome);
    },
    dismissGroupMemberChange(requestId: string): void {
      host.dismissedMemberChanges.push(requestId);
      const group = host.groupWithChange(requestId);
      if (group) dismissMemberChange(group, requestId);
    },
    /** A roster snapshot for the conversation, with its member revision. */
    setGroupRoster(conversationId: string, members: string[], memberRevision: string): void {
      const group = host.groupOf(conversationId);
      if (group) setRoster(group, members, memberRevision);
    },
    setGroupCanChangeMembers(conversationId: string, canChangeMembers: boolean): void {
      const group = host.groupOf(conversationId);
      if (group) group.canChangeMembers = canChangeMembers;
    },
    /** A group name change: refusals come back synchronously; an accepted request is a sending name (see fixtureGroupNameChanges.ts). */
    requestGroupNameChange(input: Parameters<typeof bridge.request_group_name_change>[0]): ReturnType<typeof requestGroupNameChange> {
      host.nameChangeRequests.push(input);
      const group = host.groupOf(input.conversationId);
      if (!group) return { accepted: false, reason: "group_unavailable" };
      return requestGroupNameChange(group, input.name, `name-change-${++nameChangeCount}`);
    },
    /** Drives an outcome the native core would report later. `done` applies the name to the group. */
    settleGroupNameChange(requestId: string, outcome: GroupNameChangeOutcome): void {
      const group = host.groupWithNameChange(requestId);
      if (group) settleGroupNameChange(group, requestId, outcome);
    },
    dismissGroupNameChange(requestId: string): void {
      host.dismissedNameChanges.push(requestId);
      const group = host.groupWithNameChange(requestId);
      if (group) dismissGroupNameChange(group, requestId);
    },
    /** Sets the shared group name, as a roster or rename snapshot would. */
    setGroupName(conversationId: string, name: string): void {
      const group = host.groupOf(conversationId);
      if (group) group.name = name;
    },
    /** Sets the group's name permission; a reason explains why it is unavailable. */
    setGroupCanChangeName(conversationId: string, canChangeName: boolean, reason?: GroupView["nameChangeUnavailableReason"]): void {
      const group = host.groupOf(conversationId);
      if (!group) return;
      group.canChangeName = canChangeName;
      if (reason === undefined) delete group.nameChangeUnavailableReason;
      else group.nameChangeUnavailableReason = reason;
    },
    /** Records and applies a personal nickname; `null` clears it, as `set_conversation_nickname` does. */
    setConversationNickname(conversationId: string, nickname: string | null): void {
      host.nicknameUpdates.push({ conversationId, nickname });
      const conversation = host.conversations.find((item) => item.id === conversationId);
      if (!conversation) return;
      if (nickname === null) delete conversation.nickname;
      else conversation.nickname = nickname;
    },
    groupOf(conversationId: string): GroupView | undefined {
      return host.conversations.find((conversation) => conversation.id === conversationId)?.group;
    },
    groupWithChange(requestId: string): GroupView | undefined {
      return host.conversations.map((conversation) => conversation.group).find((group) => group?.memberChanges.some((change) => change.requestId === requestId));
    },
    groupWithNameChange(requestId: string): GroupView | undefined {
      return host.conversations.map((conversation) => conversation.group).find((group) => group?.nameChange?.requestId === requestId);
    },
    save(input: DraftInput): Draft {
      if (host.failSaves) throw host.failSaves;
      let source: Draft | undefined;
      if (input.id) {
        source = [...host.drafts.values()].find((d) => d.id === input.id);
        if (!source) {
          host.refuseMovedId(input.id, input.conversationId);
          throw {
            code: "not-found",
            message: "The requested stored item was not found.",
          } satisfies HostError;
        }
      }
      if (source && input.conversationId && input.conversationId !== source.conversationId)
        throw {
          code: "invalid-draft",
          message: "The draft does not belong to this conversation.",
        } satisfies HostError;
      // The draft this save writes to: the ID's draft, or else the explicit conversation's own draft.
      const anchor = source ?? (input.conversationId ? host.drafts.get(input.conversationId) : undefined);
      if (anchor && anchor.revision !== input.expectedRevision)
        throw {
          code: "stale-draft",
          message: `The draft changed elsewhere (current revision ${anchor.revision}); both versions were kept.`,
        } satisfies HostError;
      const recipientIds = wireRecipients(input.recipientIds);
      return anchor ? host.saveAnchored(anchor, input, recipientIds) : host.saveNew(input, recipientIds);
    },
    /** A save to a stored draft: a compose or history-less draft moves on a real recipient change; any other save stays put. */
    saveAnchored(anchor: Draft, input: DraftInput, recipientIds: string[]): Draft {
      const composing = host.composeIntentDraftIds.has(anchor.id) || !host.hasHistory(anchor.conversationId);
      if (composing && !recipientIds.length && anchor.recipientIds.length && host.otherRecipientlessDraft(anchor.id))
        throw { code: "recipientless-draft-exists", message: "A recipientless draft already exists." } satisfies HostError;
      const changed = composing && recipientIds.length > 0 && !sameRecipientSet(anchor.recipientIds, recipientIds);
      const destination = changed
        ? host.composeDestination(recipientIds, anchor.conversationId) ?? (host.hasHistory(anchor.conversationId) ? `conv-new-${++created}` : undefined)
        : undefined;
      if (destination) {
        // A compose move carries the intent to its destination, as the native move sets draft_only.
        const moving = { text: input.text, attachmentIds: input.attachmentIds, recipientIds, gatewayId: input.gatewayId, simId: input.simId, groupName: draftGroupName(input.groupName, recipientIds.length) };
        const moved = host.moveDraft(anchor, moving, destination);
        host.composeIntentDraftIds.add(moved.id);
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
        groupName: draftGroupName(input.groupName, recipientIds.length),
        revision: nextRevision(anchor.revision),
      };
      host.drafts.set(saved.conversationId, saved);
      if (!host.hasHistory(saved.conversationId)) host.composeIntentDraftIds.add(saved.id);
      return saved;
    },
    /** A first save with no stored draft: an explicit conversation keeps it; otherwise the native create and reuse rules apply. */
    saveNew(input: DraftInput, recipientIds: string[]): Draft {
      const matching = !input.conversationId && recipientIds.length ? host.composeDestination(recipientIds) : undefined;
      if (!input.conversationId) {
        const reusable = recipientIds.length
          ? (matching ? host.drafts.get(matching) : undefined)
          : [...host.drafts.values()].find((d) => !host.isListed(d.conversationId) && !d.recipientIds.length);
        if (reusable) {
          if (input.text || input.attachmentIds.length) throw movedDraftError(reusable);
          return recipientIds.length ? host.establishIntent(reusable, recipientIds) : reusable;
        }
      }
      if (input.expectedRevision !== "0")
        throw {
          code: "stale-draft",
          message: "The draft changed elsewhere (current revision 0); both versions were kept.",
        } satisfies HostError;
      const conversationId = input.conversationId || matching || `conv-new-${++created}`;
      const saved: Draft = {
        id: mintDraftId(conversationId),
        conversationId,
        text: input.text,
        recipientIds,
        attachmentIds: input.attachmentIds,
        gatewayId: input.gatewayId,
        simId: input.simId,
        groupName: draftGroupName(input.groupName, recipientIds.length),
        revision: "1",
      };
      host.drafts.set(conversationId, saved);
      // A compose that starts with no conversation carries the intent, even onto established history (native insert_initial_draft).
      if (!input.conversationId || !host.hasHistory(conversationId)) host.composeIntentDraftIds.add(saved.id);
      return saved;
    },
    /** One move, for a recipient change or a return. An existing destination keeps its ID at its revision plus one; otherwise a fresh ID takes the source's revision plus one. */
    moveDraft(source: Draft, moving: MovingDraft, destinationConversationId: string): Draft {
      const destination = host.drafts.get(destinationConversationId);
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
            id: mintDraftId(destinationConversationId),
            conversationId: destinationConversationId,
            text: moving.text,
            recipientIds: moving.recipientIds,
            attachmentIds: moving.attachmentIds,
            gatewayId: moving.gatewayId || source.gatewayId,
            simId: moving.simId || source.simId,
            groupName: moving.groupName,
            revision: nextRevision(source.revision),
          };
      host.drafts.delete(source.conversationId);
      for (const [id, targetId] of host.draftRedirects) {
        if (targetId === source.id) host.draftRedirects.set(id, saved.id);
      }
      host.draftRedirects.set(source.id, saved.id);
      host.draftRedirectSources.set(source.id, source.conversationId);
      if (source.id !== saved.id) host.composeIntentDraftIds.delete(source.id);
      host.drafts.set(destinationConversationId, saved);
      return saved;
    },
    /** Native establish_addressed_intent: an intent that already holds this exact vector is kept; otherwise the vector is stored at the next revision. */
    establishIntent(draft: Draft, recipientIds: string[]): Draft {
      if (host.composeIntentDraftIds.has(draft.id) && JSON.stringify(draft.recipientIds) === JSON.stringify(recipientIds)) return draft;
      const saved: Draft = { ...draft, recipientIds, revision: nextRevision(draft.revision) };
      host.drafts.set(saved.conversationId, saved);
      host.composeIntentDraftIds.add(saved.id);
      return saved;
    },
    /** A history-less, recipientless draft other than this one: the native refusal's rival (recipientless_draft). */
    otherRecipientlessDraft(excludeId: string): Draft | undefined {
      return [...host.drafts.values()].find((d) => d.id !== excludeId && !d.recipientIds.length && !host.hasHistory(d.conversationId));
    },
    isListed(conversationId: string): boolean {
      return host.conversations.some((c) => c.id === conversationId);
    },
    send(input: SendDraftInput) {
      const stored = [...host.drafts.values()].find((d) => d.id === input.id);
      if (!stored)
        throw {
          code: "not-found",
          message: "The requested stored item was not found.",
        } satisfies HostError;
      if (stored.revision !== input.expectedRevision)
        throw {
          code: "stale-draft",
          message: "The draft changed elsewhere; both versions were kept.",
        } satisfies HostError;
      host.sent.push({
        ...stored,
        gatewayId: input.gatewayId,
        simId: input.simId,
      });
      const cleared: Draft = {
        ...stored,
        text: "",
        attachmentIds: [],
        revision: nextRevision(stored.revision),
      };
      host.drafts.set(cleared.conversationId, cleared);
      host.composeIntentDraftIds.delete(stored.id);
      return {
        accepted: true,
        status: "queued-local" as const,
        revision: cleared.revision,
      };
    },
    discard(input: { id: string; conversationId: string; expectedRevision: string }) {
      const draft = host.drafts.get(input.conversationId);
      if (!draft || draft.id !== input.id || draft.revision !== input.expectedRevision) throw { code: "stale-draft", message: "The draft changed elsewhere." } satisfies HostError;
      if (draft.recipientIds.length) throw { code: "draft-not-discardable", message: "Only recipientless drafts can be deleted." } satisfies HostError;
      host.composeIntentDraftIds.delete(draft.id);
      host.drafts.delete(input.conversationId);
    },
    /** Established conversations only: listed, with stored history. */
    hasHistory(conversationId: string): boolean {
      return host.conversations.some((c) => c.id === conversationId && c.messages.length > 0);
    },
    /**
     * The conversation a recipient set lands on, in native order (conversation_for_compose_recipients): the newest
     * conversation with history whose participants match, unless that is the source; otherwise the newest stored draft
     * elsewhere whose recipients match. A listed row with no history is never chosen by its participants alone.
     */
    composeDestination(recipientIds: string[], sourceConversationId?: string): string | undefined {
      // Listed later means inserted later, so on an equal latest time the later-listed conversation is the newer one (native local_order).
      const newestHistory = [...host.conversations]
        .reverse()
        .filter((c) => c.messages.length > 0 && sameRecipientSet(c.participants ?? [], recipientIds))
        .sort((a, b) => lastActivity(b) - lastActivity(a))[0];
      if (newestHistory && newestHistory.id !== sourceConversationId) return newestHistory.id;
      return [...host.drafts.values()]
        .reverse()
        .filter((d) => d.conversationId !== sourceConversationId && sameRecipientSet(d.recipientIds, recipientIds))
        .sort((a, b) => (issueOrder.get(b.id) ?? 0) - (issueOrder.get(a.id) ?? 0))[0]?.conversationId;
    },
    movedDraft(id: string): Draft | undefined {
      const targetId = host.draftRedirects.get(id);
      return targetId ? [...host.drafts.values()].find((d) => d.id === targetId) : undefined;
    },
    /**
     * A draft ID that is no longer live. Paired with a conversation other than the one it was recorded under, it is
     * invalid-draft (native validate_draft_source); otherwise a redirect is reported as draft-moved.
     */
    refuseMovedId(id: string, conversationId: string): void {
      const source = host.draftRedirectSources.get(id);
      if (source !== undefined && conversationId && conversationId !== source)
        throw { code: "invalid-draft", message: "The draft does not belong to this conversation." } satisfies HostError;
      const moved = host.movedDraft(id);
      if (moved) throw movedDraftError(moved);
    },
    beginComposeIntent(input: Parameters<typeof bridge.begin_compose_intent>[0]): Draft {
      const recipientIds = validatedIntentRecipients(input.recipientIds);
      if (!host.hasHistory(input.conversationId)) throw { code: "invalid-request", message: "Only a conversation with history can open a compose intent." };
      const current = host.drafts.get(input.conversationId) ?? {
        id: mintDraftId(input.conversationId), conversationId: input.conversationId,
        text: "", recipientIds: [], attachmentIds: [], revision: "0",
      };
      return host.establishIntent(current, recipientIds);
    },
    endComposeIntent(input: Parameters<typeof bridge.end_compose_intent>[0]): Draft {
      const current = host.drafts.get(input.conversationId);
      if (!current || current.id !== input.id) {
        if ([...host.drafts.values()].some((d) => d.id === input.id))
          throw { code: "invalid-draft", message: "The draft does not belong to this conversation." } satisfies HostError;
        host.refuseMovedId(input.id, input.conversationId);
        throw { code: "draft-moved", message: "Draft moved." };
      }
      if (current.revision !== input.expectedRevision) throw { code: "stale-draft", message: "Draft changed." };
      if (!input.returnToConversationId) {
        if (!host.hasHistory(input.conversationId)) throw { code: "invalid-request", message: "Only a conversation with history can end a compose intent." };
        host.composeIntentDraftIds.delete(current.id);
        return current;
      }
      if (host.hasHistory(input.conversationId) || !host.hasHistory(input.returnToConversationId))
        throw { code: "invalid-request", message: "Invalid return." };
      // A return hands the draft back to its origin without the intent, as the native return clears draft_only.
      const returned = host.moveDraft(
        current,
        { text: current.text, attachmentIds: current.attachmentIds, recipientIds: [], gatewayId: current.gatewayId, simId: current.simId, groupName: undefined },
        input.returnToConversationId,
      );
      host.composeIntentDraftIds.delete(returned.id);
      return returned;
    },
  };
  return host;
}

/** A phone number once formatting is stripped: an optional "+" and 3 to 15 digits. */
const PHONE_SHAPE = /^\+?\d{3,15}$/;

/**
 * The recipients a draft stores. A phone-shaped value is stored with its formatting stripped; any other value is stored
 * exactly as given (validation is deferred). Set matching compares canonical numbers instead (`canonicalRecipients`).
 */
const wireRecipients = (recipientIds: string[]) =>
  recipientIds.map((id) => {
    const compact = id.replace(/[ \-().]/g, "");
    return PHONE_SHAPE.test(compact) ? compact : id;
  });

/** Canonical, de-duplicated recipients, used only to decide whether two recipient sets are the same. */
function canonicalRecipients(recipientIds: string[]): string[] {
  return [...new Set(recipientIds.map((id) => canonicalRecipientAddress(id)).filter(Boolean))];
}

const sameRecipientSet = (left: string[], right: string[]) =>
  canonicalRecipients(left).sort().join("\n") === canonicalRecipients(right).sort().join("\n");

/** The next revision, computed on the decimal string so a large revision keeps its precision. */
const nextRevision = (revision: string) => (BigInt(revision) + 1n).toString();

/** Both texts one blank line apart when both are present, otherwise the one that is; the native merge_draft_text. */
const mergeDraftText = (destination: string, incoming: string) => (destination && incoming ? `${destination}\n\n${incoming}` : destination + incoming);

/** The attachments of a merged draft: the destination's, then the incoming ones not already present, in order. */
const mergeAttachmentIds = (destination: string[], incoming: string[]) => [...new Set([...destination, ...incoming])];

/** The content a move carries from its source; the destination, when there is one, keeps its ID. */
type MovingDraft = Pick<Draft, "text" | "attachmentIds" | "recipientIds" | "gatewayId" | "simId" | "groupName">;

/** The group name a draft keeps: only a draft to two or more recipients has one, and a blank name is no name. */
const draftGroupName = (name: string | undefined, recipientCount: number) => (recipientCount > 1 && name?.trim() ? name : undefined);

/** The latest message time of a conversation, for ordering matches; an unreadable time sorts as oldest. */
const lastActivity = (conversation: ConversationView) => Math.max(0, ...conversation.messages.map((m) => Number(m.timestamp) || 0));

/** The stored vector of a compose intent; an empty, oversized or malformed list is refused like the host. */
function validatedIntentRecipients(recipientIds: string[]): string[] {
  const canonical = recipientIds.map((id) => canonicalRecipientAddress(id));
  if (!canonical.length || canonical.length > 20 || !canonical.every((id) => APP_HOST_RECIPIENT_PATTERN.test(id)))
    throw { code: "invalid-request", message: "Invalid compose intent." } satisfies HostError;
  return [...new Set(wireRecipients(recipientIds))];
}

/** The error a stale save or end gets after its draft was moved, naming the draft that replaced it. */
function movedDraftError(target: Draft) {
  return {
    code: "draft-moved",
    message: "Draft moved to an existing unsent draft; its content was preserved.",
    conversationId: target.conversationId,
    draftId: target.id,
    currentRevision: target.revision,
    details: { conversationId: target.conversationId, draftId: target.id, currentRevision: target.revision },
  };
}

export function installAppHost(
  host: ReturnType<typeof createHost>,
  listeners: {
    lifecycle: Parameters<typeof bridge.subscribe_lifecycle>[0];
    lifecycleFinished: Parameters<typeof bridge.subscribe_lifecycle_finished>[0];
    subscribe: () => void;
    drafts: (draft: Draft) => void;
    lifecycleDispose: () => void;
    lifecycleFinishedDispose: () => void;
    draftDispose: () => void;
    hintListeners: Set<() => void>;
  },
) {
  vi.spyOn(bridge, "load_state").mockImplementation(async (id) =>
    host.load(id),
  );
  vi.spyOn(bridge, "save_draft").mockImplementation(async (input) =>
    host.save(input),
  );
  vi.spyOn(bridge, "send_draft").mockImplementation(async (input) =>
    host.send(input),
  );
  vi.spyOn(bridge, "discard_draft").mockImplementation(async (input) => host.discard(input));
  vi.spyOn(bridge, "begin_compose_intent").mockImplementation(async input => host.beginComposeIntent(input));
  vi.spyOn(bridge, "end_compose_intent").mockImplementation(async input => host.endComposeIntent(input));
  vi.spyOn(bridge, "request_group_member_change").mockImplementation(async input => host.requestGroupMemberChange(input));
  vi.spyOn(bridge, "dismiss_group_member_change").mockImplementation(async requestId => host.dismissGroupMemberChange(requestId));
  vi.spyOn(bridge, "request_group_name_change").mockImplementation(async input => host.requestGroupNameChange(input));
  vi.spyOn(bridge, "dismiss_group_name_change").mockImplementation(async requestId => host.dismissGroupNameChange(requestId));
  vi.spyOn(bridge, "set_conversation_nickname").mockImplementation(async (conversationId, nickname) => host.setConversationNickname(conversationId, nickname));
  vi.spyOn(bridge, "pick_attachments").mockResolvedValue([
    {
      id: "file-1",
      name: "file.png",
      mediaType: "image/png",
      byteSize: 2,
      state: "ready",
    },
  ]);
  vi.spyOn(bridge, "retry_attachment").mockResolvedValue();
  vi.spyOn(bridge, "save_attachment").mockResolvedValue(true);
  vi.spyOn(bridge, "mark_seen").mockResolvedValue();
  vi.spyOn(bridge, "publish_attachment").mockResolvedValue(null);
  vi.spyOn(bridge, "open_composer").mockResolvedValue();
  vi.spyOn(bridge, "close_composer").mockResolvedValue();
  vi.spyOn(bridge, "close_head_panel").mockResolvedValue();
  vi.spyOn(bridge, "popout_conversation").mockResolvedValue({ headCreated: true });
  vi.spyOn(bridge, "set_start_at_login").mockResolvedValue();
  vi.spyOn(bridge, "acknowledge_lifecycle").mockResolvedValue();
  vi.spyOn(bridge, "subscribe_lifecycle").mockImplementation(listener => {
    listeners.lifecycle = listener;
    return listeners.lifecycleDispose;
  });
  vi.spyOn(bridge, "subscribe_lifecycle_finished").mockImplementation(listener => {
    listeners.lifecycleFinished = listener;
    return listeners.lifecycleFinishedDispose;
  });
  vi.spyOn(bridge, "subscribe").mockImplementation((listener) => {
    listeners.hintListeners.add(listener);
    listeners.subscribe();
    return () => { listeners.hintListeners.delete(listener); };
  });
  const draftBridge = bridge as typeof bridge & { subscribe_drafts(listener: (draft: Draft) => void): () => void };
  vi.spyOn(draftBridge, "subscribe_drafts").mockImplementation(listener => {
    listeners.drafts = listener;
    return listeners.draftDispose;
  });
}
