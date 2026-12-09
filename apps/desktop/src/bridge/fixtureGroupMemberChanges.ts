import type { GroupView } from "@peppy/desktop-ui/bridge-contracts";
import { MAX_OTHER_MEMBERS, MIN_OTHER_MEMBERS } from "../group/memberChangeRows";
import type { MemberChangeReason, MemberChangeRequest, MemberChangeResult } from "../group/memberChangeTypes";

export type MemberChangeOutcome = "done" | "unknown" | { state: "not_done"; reason?: MemberChangeReason };

/**
 * The requester-side refusals the native core returns synchronously, in its admission order. Admission
 * gates on the capability and the owner (`supported_gateway`), not on the group's state. The fixture does
 * not know the user's own address, so the self refusal is not modelled.
 */
function refusalFor(group: GroupView, request: MemberChangeRequest): MemberChangeReason | undefined {
  if (!group.canChangeMembers) return "group_unavailable";
  const isMember = group.members.includes(request.member);
  if (request.action === "add" && isMember) return "already_member";
  if (request.action === "remove" && !isMember) return "not_member";
  if (request.action === "add" && group.members.length >= MAX_OTHER_MEMBERS) return "rejected";
  if (request.action === "remove" && group.members.length - 1 < MIN_OTHER_MEMBERS) return "rejected";
  if (group.memberChanges.some((change) => change.state === "sending")) return "busy";
  return undefined;
}

/** Records a request the way the native core does: refusals come back without a row, an accepted request is a sending row. */
export function requestMemberChange(group: GroupView, request: MemberChangeRequest, requestId: string): MemberChangeResult {
  const reason = refusalFor(group, request);
  if (reason) return { accepted: false, reason };
  group.memberChanges = [...group.memberChanges, { requestId, action: request.action, member: request.member, state: "sending" }];
  group.memberChangeSettling = true;
  return { accepted: true, requestId };
}

/**
 * Drives a request's outcome. `done` drops the row; the roster only changes through `setRoster`.
 * `unknown` keeps the row and settling. A `not_done` keeps the row with its reason; nothing is pending any more.
 */
export function settleMemberChange(group: GroupView, requestId: string, outcome: MemberChangeOutcome): void {
  const change = group.memberChanges.find((entry) => entry.requestId === requestId);
  if (!change || change.state !== "sending") return;
  if (outcome === "done") {
    group.memberChanges = group.memberChanges.filter((entry) => entry.requestId !== requestId);
    return;
  }
  if (outcome === "unknown") {
    group.memberChanges = group.memberChanges.map((entry) => entry.requestId === requestId ? { ...entry, state: "unknown" } : entry);
    return;
  }
  group.memberChanges = group.memberChanges.map((entry) => entry.requestId === requestId
    ? { ...entry, state: "not_done", ...(outcome.reason ? { reason: outcome.reason } : {}) }
    : entry);
  group.memberChangeSettling = group.memberChanges.some((entry) => entry.state === "sending");
}

/**
 * Removes a `not_done` or `unknown` row. A `sending` row is refused, as the native dismiss refuses it
 * (`dismiss_group_member_change`: "request is sending"), and stays.
 */
export function dismissMemberChange(group: GroupView, requestId: string): void {
  if (group.memberChanges.some((entry) => entry.requestId === requestId && entry.state === "sending")) throw new Error("request is sending");
  group.memberChanges = group.memberChanges.filter((entry) => entry.requestId !== requestId);
  group.memberChangeSettling = group.memberChanges.some((entry) => entry.state === "sending");
}

/**
 * A roster snapshot. An `unknown` change the roster now proves (an add the member is on, a removal they are off)
 * stops being listed, as the native requester view does (`effective_state` in client-core's group_member_change.rs).
 * Settling ends with the roster it was waiting for, unless another request is still sending.
 */
export function setRoster(group: GroupView, members: string[], memberRevision: string): void {
  group.members = [...members];
  group.memberRevision = memberRevision;
  group.memberChanges = group.memberChanges.filter((entry) => !(entry.state === "unknown" && (entry.action === "add") === members.includes(entry.member)));
  group.memberChangeSettling = group.memberChanges.some((entry) => entry.state === "sending");
}
