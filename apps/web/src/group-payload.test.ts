import { describe, expect, it } from "vitest";
import type { ConversationView, DesktopSnapshot, LocalSearchPage, MessageView, MessageWindow } from "@peppy/desktop-ui/bridge-contracts";
import { groupDraftFields, normalizeGroupSnapshot, normalizeLocalSearchPage, normalizeMessageWindow, parseConversationSource, parseGroupView, parseSendResult, parseTypingSignal } from "./group-payload";
import { conversationWireDefaults } from "../../desktop/src/test-support/conversationWireDefaults";

/** Change-permission and request fields every group view carries; no request is in flight in these fixtures. */
const changeFields = { canChangeMembers: false, canChangeName: false, memberChanges: [], memberChangeSettling: false };

/** Wire fixtures, one per UX state in ux-spec §12 and contracts §6. */
const fixtures = {
  liveNamed: { name: "Weekend crew", members: ["+15551230001", "+15551230002"], state: "live", memberRevision: "4", canCreate: false, createNeedsConfirmation: false, ...changeFields },
  liveUnnamed: { members: ["+15551230001", "+15551230002", "+15551230003"], state: "live", memberRevision: "1", canCreate: false, createNeedsConfirmation: false, ...changeFields },
  paused: { name: "Weekend crew", members: ["+15551230001", "+15551230002"], state: "paused", memberRevision: "5", canCreate: false, createNeedsConfirmation: false, ...changeFields },
  mms: { members: ["+18015551234", "+15555550199"], state: "unlinked", memberRevision: "2", canCreate: true, createNeedsConfirmation: false, ...changeFields },
  proving: { members: ["+18015551234", "+15555550199"], state: "proving", memberRevision: "2", canCreate: false, createNeedsConfirmation: false, ...changeFields },
  withdrawn: { members: ["+15551230001"], state: "withdrawn", memberRevision: "9", canCreate: false, createNeedsConfirmation: false, ...changeFields },
  createUnconfirmed: { members: ["+15551230001", "+15551230002"], state: "unlinked", memberRevision: "1", canCreate: false, createNeedsConfirmation: true, ...changeFields },
  longName: { name: "Ünïcode 🌊 ".repeat(9), members: ["+15551230001"], state: "live", memberRevision: "3", canCreate: false, createNeedsConfirmation: false, ...changeFields },
};

const conversation = (group?: unknown): ConversationView => ({ ...conversationWireDefaults, composeIntent: false, id: "conv-group", name: "Weekend crew", preview: "", unread: 0, messages: [], participants: ["+15551230001", "+15551230002"], ...(group === undefined ? {} : { group }) }) as ConversationView;
const snapshot = (conversations: ConversationView[]): DesktopSnapshot => ({ version: "1", mode: "browser", conversations } as unknown as DesktopSnapshot);

describe("parseGroupView", () => {
  it.each(Object.entries(fixtures))("accepts the %s group fixture", (_, fixture) => {
    expect(parseGroupView(fixture)).toEqual({ ...fixture, notices: [] });
  });

  it("drops fields the contract does not define", () => {
    expect(parseGroupView({ ...fixtures.liveNamed, secret: "x" })).toEqual({ ...fixtures.liveNamed, notices: [] });
  });

  it("keeps the core's notices and drops only the notices it cannot describe", () => {
    const parsed = parseGroupView({
      ...fixtures.liveNamed,
      notices: [
        { kind: "added", member: "+15551230002", atMs: "1730000000000" },
        { kind: "renamed", name: "Sunday crew", atMs: "1730000001000" },
        { kind: "renamed", atMs: "1730000002000" },
        { kind: "added", atMs: "1730000003000" },
        { kind: "removed", member: "not-a-number", atMs: "1" },
        { kind: "moved", member: "+15551230002", atMs: "1" },
        { kind: "removed", member: "+15551230002", atMs: "-1" },
      ],
    });
    expect(parsed?.notices).toEqual([
      { kind: "added", member: "+15551230002", atMs: "1730000000000" },
      { kind: "renamed", name: "Sunday crew", atMs: "1730000001000" },
      { kind: "renamed", atMs: "1730000002000" },
    ]);
  });

  it("defaults missing or non-array notices to an empty list", () => {
    expect(parseGroupView(fixtures.liveNamed)?.notices).toEqual([]);
    expect(parseGroupView({ ...fixtures.liveNamed, notices: "invalid" })?.notices).toEqual([]);
  });

  it("omits an absent name instead of inventing one", () => {
    expect(parseGroupView(fixtures.liveUnnamed)).not.toHaveProperty("name");
  });

  it("passes the member-change permission and settling flags through", () => {
    expect(parseGroupView({ ...fixtures.liveNamed, canChangeMembers: true, memberChangeSettling: true }))
      .toMatchObject({ canChangeMembers: true, memberChangeSettling: true });
  });

  it("keeps the core's member changes and drops only those it cannot describe", () => {
    const parsed = parseGroupView({
      ...fixtures.liveNamed,
      canChangeMembers: true,
      memberChanges: [
        { requestId: "request-1", action: "add", member: "+15551230003", state: "sending" },
        { requestId: "request-2", action: "remove", member: "+15551230002", state: "not_done", reason: "members_changed" },
        { requestId: "request-3", action: "remove", member: "+15551230001", state: "unknown", reason: "unknown-reason" },
        { requestId: "", action: "add", member: "+15551230003", state: "sending" },
        { requestId: "request-4", action: "move", member: "+15551230003", state: "sending" },
        { requestId: "request-5", action: "add", member: "(801) 555-0100", state: "sending" },
        { requestId: "request-6", action: "add", member: "+15551230003", state: "done" },
      ],
    });
    expect(parsed?.memberChanges).toEqual([
      { requestId: "request-1", action: "add", member: "+15551230003", state: "sending" },
      { requestId: "request-2", action: "remove", member: "+15551230002", state: "not_done", reason: "members_changed" },
      { requestId: "request-3", action: "remove", member: "+15551230001", state: "unknown" },
    ]);
  });

  it("defaults omitted member-change fields so a payload from an older worker still parses", () => {
    const { canChangeMembers: _permission, memberChanges: _changes, memberChangeSettling: _settling, ...withoutFields } = fixtures.liveNamed;
    expect(parseGroupView(withoutFields)).toEqual({ ...withoutFields, canChangeMembers: false, memberChanges: [], memberChangeSettling: false, notices: [] });
  });

  it("rejects a member-change list that is present but not an array", () => {
    expect(parseGroupView({ ...fixtures.liveNamed, memberChanges: "invalid" })).toBeUndefined();
    expect(parseGroupView({ ...fixtures.liveNamed, memberChanges: null })).toBeUndefined();
  });

  it("defaults an omitted name permission to false and passes a present one through", () => {
    const { canChangeName: _permission, ...withoutPermission } = fixtures.liveNamed;
    expect(parseGroupView(withoutPermission)).toMatchObject({ canChangeName: false });
    expect(parseGroupView({ ...fixtures.liveNamed, canChangeName: true })).toMatchObject({ canChangeName: true });
  });

  it("keeps a known name-change unavailable reason and drops an unknown one alone", () => {
    expect(parseGroupView({ ...fixtures.liveNamed, nameChangeUnavailableReason: "offline" })).toMatchObject({ nameChangeUnavailableReason: "offline" });
    const parsed = parseGroupView({ ...fixtures.liveNamed, nameChangeUnavailableReason: "later" });
    expect(parsed).toBeDefined();
    expect(parsed).not.toHaveProperty("nameChangeUnavailableReason");
  });

  it("keeps a sending, unknown, or refused shared-name change with its reason", () => {
    expect(parseGroupView({ ...fixtures.liveNamed, nameChange: { requestId: "r-1", name: "Sunday crew", state: "sending" } }))
      .toMatchObject({ nameChange: { requestId: "r-1", name: "Sunday crew", state: "sending" } });
    expect(parseGroupView({ ...fixtures.liveNamed, nameChange: { requestId: "r-2", name: "Sunday crew", state: "not_done", reason: "rejected" } }))
      .toMatchObject({ nameChange: { state: "not_done", reason: "rejected" } });
    expect(parseGroupView({ ...fixtures.liveNamed, nameChange: { requestId: "r-3", name: "Sunday crew", state: "unknown" } }))
      .toMatchObject({ nameChange: { state: "unknown" } });
  });

  it("drops a malformed name change or reason alone and keeps the group", () => {
    const malformed = parseGroupView({ ...fixtures.liveNamed, nameChange: { requestId: "", name: "Sunday crew", state: "sending" } });
    expect(malformed).toBeDefined();
    expect(malformed).not.toHaveProperty("nameChange");
    const badReason = parseGroupView({ ...fixtures.liveNamed, nameChange: { requestId: "r-4", name: "Sunday crew", state: "not_done", reason: "moved" } });
    expect(badReason?.nameChange).toEqual({ requestId: "r-4", name: "Sunday crew", state: "not_done" });
  });

  it.each([
    ["an unknown state", { ...fixtures.liveNamed, state: "left" }],
    ["a non-canonical member", { ...fixtures.liveNamed, members: ["(801) 555-0100"] }],
    ["a member that is not an array", { ...fixtures.liveNamed, members: "+15551230001" }],
    ["a revision that is not decimal", { ...fixtures.liveNamed, memberRevision: "4.0" }],
    ["a numeric revision", { ...fixtures.liveNamed, memberRevision: 4 }],
    ["a missing canCreate", { ...fixtures.mms, canCreate: undefined }],
    ["a non-string name", { ...fixtures.liveNamed, name: 7 }],
    ["a non-boolean canChangeMembers", { ...fixtures.liveNamed, canChangeMembers: "yes" }],
    ["a non-boolean canChangeName", { ...fixtures.liveNamed, canChangeName: "yes" }],
    ["a null memberChangeSettling", { ...fixtures.liveNamed, memberChangeSettling: null }],
    ["null", null],
  ])("rejects %s", (_, value) => {
    expect(parseGroupView(value)).toBeUndefined();
  });
});

describe("normalizeGroupSnapshot", () => {
  it("returns the snapshot unchanged when no conversation carries a group", () => {
    const input = snapshot([conversation()]);
    expect(normalizeGroupSnapshot(input)).toBe(input);
  });

  it("maps every valid group and keeps the conversation when its group is malformed", () => {
    const result = normalizeGroupSnapshot(snapshot([
      conversation(fixtures.liveNamed),
      { ...conversation(), id: "conv-bad", group: { state: "live" } } as ConversationView,
      { ...conversation(), id: "conv-plain" },
    ]));
    expect(result.conversations.map((item) => item.id)).toEqual(["conv-group", "conv-bad", "conv-plain"]);
    expect(result.conversations[0].group).toEqual({ ...fixtures.liveNamed, notices: [] });
    expect(result.conversations[1]).not.toHaveProperty("group");
    expect(result.conversations[2]).not.toHaveProperty("group");
  });

  it("keeps a string nickname and drops a malformed one alone, never touching the name", () => {
    const result = normalizeGroupSnapshot(snapshot([
      { ...conversation(), nickname: "Mom" } as ConversationView,
      { ...conversation(), id: "conv-bad-nickname", nickname: 7 } as unknown as ConversationView,
    ]));
    expect(result.conversations[0]).toMatchObject({ name: "Weekend crew", nickname: "Mom" });
    expect(result.conversations[1]).not.toHaveProperty("nickname");
    expect(result.conversations[1].name).toBe("Weekend crew");
  });
});

/** A Peppy-sent RCS message at `read`: the gateway clears its statusAt, so only orderedAt places it in a burst. */
const peppyOrderedAt = "1788434460000";
const peppyReadText = { id: "msg-read-text", timestamp: "", orderedAt: peppyOrderedAt, status: "read", body: "On my way" } as unknown as MessageView;
const peppyReadImage = {
  id: "msg-read-image",
  timestamp: "",
  orderedAt: peppyOrderedAt,
  status: "read",
  body: "",
  attachments: [{ id: "att-1", name: "photo.jpg", mediaType: "image/jpeg", byteSize: 1, state: "ready", rcsSendStatus: "sent", index: 0 }],
} as unknown as MessageView;

describe("Peppy-sent RCS read messages", () => {
  it("keeps orderedAt and leaves statusAt absent through normalizeGroupSnapshot", () => {
    const result = normalizeGroupSnapshot(snapshot([{ ...conversation(), messages: [peppyReadText, peppyReadImage] } as ConversationView]));
    const [text, image] = result.conversations[0].messages;
    expect(text).toMatchObject({ orderedAt: peppyOrderedAt, status: "read" });
    expect(text).not.toHaveProperty("statusAt");
    expect(image).toMatchObject({ orderedAt: peppyOrderedAt, status: "read" });
    expect(image).not.toHaveProperty("statusAt");
  });

  it("keeps orderedAt and leaves statusAt absent through normalizeMessageWindow", () => {
    const window = normalizeMessageWindow({ conversationId: "conv-group", messages: [peppyReadText, peppyReadImage], hasOlder: false, hasNewer: false } as MessageWindow);
    const [text, image] = window.messages;
    expect(text).toMatchObject({ orderedAt: peppyOrderedAt, status: "read" });
    expect(text).not.toHaveProperty("statusAt");
    expect(image).toMatchObject({ orderedAt: peppyOrderedAt, status: "read" });
    expect(image).not.toHaveProperty("statusAt");
  });
});

/** The same Peppy-sent read messages after the desktop projection adds a read-time fallback (Wave 1). */
const fallbackReadText = { ...peppyReadText, timeFallback: { at: "1788434465000", kind: "delivered" } } as unknown as MessageView;
const fallbackReadImage = { ...peppyReadImage, timeFallback: { at: "1788434462000", kind: "received-by-phone" } } as unknown as MessageView;

describe("Peppy-sent RCS read messages with a time fallback", () => {
  it("keeps timeFallback, orderedAt, and an absent statusAt through normalizeGroupSnapshot", () => {
    const result = normalizeGroupSnapshot(snapshot([{ ...conversation(), messages: [fallbackReadText, fallbackReadImage] } as ConversationView]));
    const [text, image] = result.conversations[0].messages;
    expect(text).toMatchObject({ orderedAt: peppyOrderedAt, status: "read", timeFallback: { at: "1788434465000", kind: "delivered" } });
    expect(text).not.toHaveProperty("statusAt");
    expect(image).toMatchObject({ orderedAt: peppyOrderedAt, status: "read", timeFallback: { at: "1788434462000", kind: "received-by-phone" } });
    expect(image).not.toHaveProperty("statusAt");
  });

  it("keeps timeFallback, orderedAt, and an absent statusAt through normalizeMessageWindow", () => {
    const window = normalizeMessageWindow({ conversationId: "conv-group", messages: [fallbackReadText, fallbackReadImage], hasOlder: false, hasNewer: false } as MessageWindow);
    const [text, image] = window.messages;
    expect(text).toMatchObject({ orderedAt: peppyOrderedAt, status: "read", timeFallback: { at: "1788434465000", kind: "delivered" } });
    expect(text).not.toHaveProperty("statusAt");
    expect(image).toMatchObject({ orderedAt: peppyOrderedAt, status: "read", timeFallback: { at: "1788434462000", kind: "received-by-phone" } });
    expect(image).not.toHaveProperty("statusAt");
  });

  it("keeps the fallback object exactly as sent, with no extra or dropped keys", () => {
    const window = normalizeMessageWindow({ conversationId: "conv-group", messages: [fallbackReadText], hasOlder: false, hasNewer: false } as MessageWindow);
    expect(window.messages[0].timeFallback).toEqual({ at: "1788434465000", kind: "delivered" });
  });
});

describe("parseSendResult", () => {
  it("preserves a non-empty destination conversation", () => {
    expect(parseSendResult({ accepted: true, status: "sent", conversationId: "rcs" }).conversationId).toBe("rcs");
  });

  it.each([undefined, "", null, 3])("omits an invalid destination conversation %s", (conversationId) => {
    expect(parseSendResult({ accepted: true, status: "sent", conversationId })).not.toHaveProperty("conversationId");
  });

  it("keeps the members-changed refusal with the list the user must review", () => {
    expect(parseSendResult({ accepted: false, status: "failed-before-submit", reason: "members_changed", group: { members: ["+15551230001", "+15551230003"], memberRevision: "6" } })).toEqual({
      accepted: false,
      status: "failed-before-submit",
      reason: "members_changed",
      group: { members: ["+15551230001", "+15551230003"], memberRevision: "6" },
    });
  });

  it.each(["update_required", "withdrawn", "create_unconfirmed", "create_not_rcs"] as const)("keeps the %s reason", (reason) => {
    expect(parseSendResult({ accepted: false, status: "failed-before-submit", reason })).toMatchObject({ reason });
  });

  it("drops an unknown reason and a malformed group rather than passing them to the UI", () => {
    const result = parseSendResult({ accepted: false, status: "failed-before-submit", reason: "something_new", group: { members: ["bad"], memberRevision: "1" } });
    expect(result).not.toHaveProperty("reason");
    expect(result).not.toHaveProperty("group");
  });

  it("throws on a malformed envelope so the composer never guesses the outcome", () => {
    expect(() => parseSendResult({ accepted: "no", status: "sent" })).toThrow("Invalid send result.");
    expect(() => parseSendResult({ accepted: true, status: "bogus" })).toThrow("Invalid send result.");
  });

  it("keeps the revision and parts that the existing send result carries", () => {
    expect(parseSendResult({ accepted: true, status: "sent", revision: "3", parts: 2 })).toEqual({ accepted: true, status: "sent", revision: "3", parts: 2 });
  });
});

describe("parseTypingSignal", () => {
  it("accepts a group signal with its canonical participant", () => {
    expect(parseTypingSignal({ conversationId: "conv-group", state: "started", expiresAtMs: "1730000005000", participant: "+15551230001" })).toEqual({
      conversationId: "conv-group",
      state: "started",
      expiresAtMs: "1730000005000",
      participant: "+15551230001",
    });
  });

  it("accepts a one-to-one signal without a participant", () => {
    expect(parseTypingSignal({ conversationId: "conv-1", state: "stopped" })).toEqual({ conversationId: "conv-1", state: "stopped" });
  });

  it.each([
    ["a non-canonical participant", { conversationId: "c", state: "started", participant: "Alex" }],
    ["a numeric expiry", { conversationId: "c", state: "started", expiresAtMs: 5 }],
    ["an unknown state", { conversationId: "c", state: "typing" }],
  ])("rejects %s", (_, value) => {
    expect(parseTypingSignal(value)).toBeUndefined();
  });
});

describe("groupDraftFields", () => {
  it("passes a name up to 100 characters and a decimal revision", () => {
    expect(groupDraftFields({ groupName: "a".repeat(100), expectedMemberRevision: "12" })).toEqual({ groupName: "a".repeat(100), expectedMemberRevision: "12" });
  });

  it("counts characters, not UTF-16 units, when limiting the name", () => {
    expect(groupDraftFields({ groupName: "🌊".repeat(100) })).toEqual({ groupName: "🌊".repeat(100) });
    expect(() => groupDraftFields({ groupName: "🌊".repeat(101) })).toThrow("Invalid group name.");
  });

  it("omits fields that are absent", () => {
    expect(groupDraftFields({})).toEqual({});
  });

  it("passes a duplicate-create confirmation only as a boolean", () => {
    expect(groupDraftFields({ groupCreateConfirmDuplicate: true })).toEqual({ groupCreateConfirmDuplicate: true });
    expect(() => groupDraftFields({ groupCreateConfirmDuplicate: "yes" as unknown as boolean })).toThrow("Invalid group create confirmation.");
  });

  it("rejects a non-decimal revision", () => {
    expect(() => groupDraftFields({ expectedMemberRevision: "-1" })).toThrow("Invalid member revision.");
  });
});

const networkSource = { kind: "network", network: "whatsapp", accountId: "acct-1", label: "WhatsApp" };

describe("network conversation source", () => {
  it("accepts a complete network source and rejects anything else", () => {
    expect(parseConversationSource(networkSource)).toEqual(networkSource);
    expect(parseConversationSource({ ...networkSource, accountState: "paused", accountLabel: "+1 555" })).toEqual({ ...networkSource, accountState: "paused", accountLabel: "+1 555" });
    expect(parseConversationSource({ ...networkSource, accountState: "bogus" })).toEqual(networkSource);
    expect(parseConversationSource({ ...networkSource, kind: "carrier" })).toBeUndefined();
    expect(parseConversationSource({ ...networkSource, label: 3 })).toBeUndefined();
    expect(parseConversationSource({ kind: "network", network: "whatsapp" })).toBeUndefined();
    expect(parseConversationSource("whatsapp")).toBeUndefined();
  });

  it("keeps a valid source and drops only a malformed one", () => {
    const result = normalizeGroupSnapshot(snapshot([
      { ...conversation(), id: "conv-net", source: networkSource } as ConversationView,
      { ...conversation(), id: "conv-bad", source: { kind: "network" } } as unknown as ConversationView,
    ]));
    expect(result.conversations.map((item) => item.id)).toEqual(["conv-net", "conv-bad"]);
    expect(result.conversations[0].source).toEqual(networkSource);
    expect(result.conversations[1]).not.toHaveProperty("source");
  });

  it("labels search hits from their source and drops a malformed source alone", () => {
    const page = normalizeLocalSearchPage({
      query: "alice",
      indexState: "ready",
      hasMore: { conversation: false, message: false, contact: false },
      items: [
        { kind: "conversation", conversationId: "conv-net", title: "Alice", subtitle: "", timestamp: "", source: networkSource },
        { kind: "conversation", conversationId: "conv-bad", title: "Bob", subtitle: "", timestamp: "", source: { kind: "network" } },
        { kind: "conversation", conversationId: "conv-carrier", title: "Carol", subtitle: "", timestamp: "" },
      ],
    } as unknown as LocalSearchPage);
    expect(page.items[0]).toMatchObject({ conversationId: "conv-net", source: networkSource });
    expect(page.items[1]).not.toHaveProperty("source");
    expect(page.items[2]).not.toHaveProperty("source");
  });
});
