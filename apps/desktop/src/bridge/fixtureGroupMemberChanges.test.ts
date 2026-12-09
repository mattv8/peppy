import { describe, expect, it } from "vitest";
import type { GroupView } from "@peppy/desktop-ui/bridge-contracts";
import { dismissMemberChange, requestMemberChange, settleMemberChange, setRoster } from "./fixtureGroupMemberChanges";

const MEMBERS = ["+15555550142", "+15555550199", "+15555550123"];
const NEW_MEMBER = "+15555550177";

const liveGroup = (overrides: Partial<GroupView> = {}): GroupView => ({
  name: "Weekend crew",
  members: [...MEMBERS],
  state: "live",
  memberRevision: "3",
  canCreate: false,
  createNeedsConfirmation: false,
  canChangeMembers: true,
  memberChanges: [],
  memberChangeSettling: false,
  notices: [],
  ...overrides,
});

const add = (member: string) => ({ action: "add" as const, member });
const remove = (member: string) => ({ action: "remove" as const, member });

describe("member change fixture: requester refusals", () => {
  it("refuses every change when the group cannot be changed", () => {
    expect(requestMemberChange(liveGroup({ canChangeMembers: false }), add(NEW_MEMBER), "r1")).toEqual({ accepted: false, reason: "group_unavailable" });
  });

  it("does not refuse on the group's state: the native admission gates on capability and owner only", () => {
    expect(requestMemberChange(liveGroup({ state: "paused" }), add(NEW_MEMBER), "r1")).toEqual({ accepted: true, requestId: "r1" });
  });

  it("refuses adding a roster member without recording a change", () => {
    const group = liveGroup();
    expect(requestMemberChange(group, add(MEMBERS[0]), "r1")).toEqual({ accepted: false, reason: "already_member" });
    expect(group.memberChanges).toEqual([]);
  });

  it("refuses removing someone who is not a member", () => {
    expect(requestMemberChange(liveGroup(), remove(NEW_MEMBER), "r1")).toEqual({ accepted: false, reason: "not_member" });
  });

  it("refuses a removal that would leave fewer than two other people", () => {
    const group = liveGroup({ members: [MEMBERS[0], MEMBERS[1]] });
    expect(requestMemberChange(group, remove(MEMBERS[0]), "r1")).toEqual({ accepted: false, reason: "rejected" });
  });

  it("refuses an add to a roster that already has twenty other people", () => {
    const twenty = Array.from({ length: 20 }, (_, index) => `+1555555${String(1000 + index)}`);
    expect(requestMemberChange(liveGroup({ members: twenty }), add(NEW_MEMBER), "r1")).toEqual({ accepted: false, reason: "rejected" });
  });

  it("refuses a second request while one is still sending with busy", () => {
    const group = liveGroup();
    requestMemberChange(group, add(NEW_MEMBER), "r1");
    expect(requestMemberChange(group, remove(MEMBERS[0]), "r2")).toEqual({ accepted: false, reason: "busy" });
  });
});

describe("member change hosts", () => {
  it("answers the app host's request from its own conversation's group", async () => {
    const { createHost } = await import("../test-support/appHost");
    const host = createHost();
    host.conversations.push({ ...host.conversations[0], id: "conv-capable", group: liveGroup() } as (typeof host.conversations)[number]);
    host.setGroupCanChangeMembers("conv-capable", true);
    expect(host.requestGroupMemberChange({ conversationId: "conv-capable", action: "add", member: NEW_MEMBER })).toEqual({ accepted: true, requestId: "member-change-1" });
    expect(host.memberChangeRequests).toEqual([{ conversationId: "conv-capable", action: "add", member: NEW_MEMBER }]);
    expect(host.groupOf("conv-capable")?.memberChangeSettling).toBe(true);
    host.settleGroupMemberChange("member-change-1", { state: "not_done", reason: "busy" });
    host.dismissGroupMemberChange("member-change-1");
    expect(host.dismissedMemberChanges).toEqual(["member-change-1"]);
  });

  it("refuses to dismiss a sending entry, as the native dismiss does, and keeps the row", () => {
    const group = liveGroup();
    requestMemberChange(group, add(NEW_MEMBER), "r1");
    expect(() => dismissMemberChange(group, "r1")).toThrow(/request is sending/);
    expect(group.memberChanges).toEqual([{ requestId: "r1", action: "add", member: NEW_MEMBER, state: "sending" }]);
  });

  it("drops an unknown entry once the roster proves the change, as the native requester view does", () => {
    const group = liveGroup();
    requestMemberChange(group, add(NEW_MEMBER), "r1");
    settleMemberChange(group, "r1", "unknown");
    setRoster(group, [...MEMBERS, NEW_MEMBER], "4");
    expect(group.memberChanges).toEqual([]);
  });

  it("keeps an unknown entry the roster does not prove", () => {
    const group = liveGroup();
    requestMemberChange(group, add(NEW_MEMBER), "r1");
    settleMemberChange(group, "r1", "unknown");
    setRoster(group, [...MEMBERS], "4");
    expect(group.memberChanges).toEqual([{ requestId: "r1", action: "add", member: NEW_MEMBER, state: "unknown" }]);
  });

  it("refuses a request the fixture bridge cannot route to a capable group", async () => {
    const { fixtureBridge } = await import("./fixtureBridge");
    await expect(fixtureBridge.request_group_member_change({ conversationId: "conv-group-live", action: "add", member: NEW_MEMBER }))
      .resolves.toEqual({ accepted: false, reason: "group_unavailable" });
  });
});

describe("member change fixture: lifecycle", () => {
  it("records an accepted request as sending and marks the group settling", () => {
    const group = liveGroup();
    expect(requestMemberChange(group, add(NEW_MEMBER), "r1")).toEqual({ accepted: true, requestId: "r1" });
    expect(group.memberChanges).toEqual([{ requestId: "r1", action: "add", member: NEW_MEMBER, state: "sending" }]);
    expect(group.memberChangeSettling).toBe(true);
  });

  it("keeps settling after done until a roster with a new revision arrives", () => {
    const group = liveGroup();
    requestMemberChange(group, add(NEW_MEMBER), "r1");
    settleMemberChange(group, "r1", "done");
    expect(group.memberChanges).toEqual([]);
    expect(group.memberChangeSettling).toBe(true);
    setRoster(group, [...MEMBERS, NEW_MEMBER], "4");
    expect(group.memberChangeSettling).toBe(false);
    expect(group.members).toContain(NEW_MEMBER);
  });

  it("keeps a not_done entry with its reason and stops settling", () => {
    const group = liveGroup();
    requestMemberChange(group, add(NEW_MEMBER), "r1");
    settleMemberChange(group, "r1", { state: "not_done", reason: "rejected" });
    expect(group.memberChanges).toEqual([{ requestId: "r1", action: "add", member: NEW_MEMBER, state: "not_done", reason: "rejected" }]);
    expect(group.memberChangeSettling).toBe(false);
  });

  it("keeps an unknown entry and keeps settling until the roster shows the outcome", () => {
    const group = liveGroup();
    requestMemberChange(group, remove(MEMBERS[0]), "r1");
    settleMemberChange(group, "r1", "unknown");
    expect(group.memberChanges).toEqual([{ requestId: "r1", action: "remove", member: MEMBERS[0], state: "unknown" }]);
    expect(group.memberChangeSettling).toBe(true);
  });

  it("removes a dismissed entry", () => {
    const group = liveGroup();
    requestMemberChange(group, add(NEW_MEMBER), "r1");
    settleMemberChange(group, "r1", { state: "not_done", reason: "busy" });
    dismissMemberChange(group, "r1");
    expect(group.memberChanges).toEqual([]);
  });
});
