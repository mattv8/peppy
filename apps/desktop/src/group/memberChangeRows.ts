import { memberChangeReasonText, memberChangeUnknownText } from "./memberChangeCopy";
import type { MemberChange, MemberChangeAction, MemberChangeReason } from "./memberChangeTypes";

/** Other members a group may hold; at this count an add is refused (the core's MAX_DRAFT_RECIPIENTS). */
export const MAX_OTHER_MEMBERS = 20;
/** Other members a group must keep; a removal from this roster is refused. */
export const MIN_OTHER_MEMBERS = 2;
/** Identity of a refusal the bridge answered on the spot, or a failed call. It has no request, so it dismisses locally. */
export const LOCAL_REFUSAL_ID = "local-refusal";

/** A change as a row shows it: what the request is doing, or the roster update it waits for. */
export type MemberRowChange = { requestId?: string; action: MemberChangeAction; state: "sending" | "settling" | "not_done" | "unknown"; reason?: MemberChangeReason; detail?: string };
export type MemberRow = { member: string; pending: boolean; change?: MemberRowChange };
export type SettlingMember = { member: string; action: MemberChangeAction };
/** A refusal shown as a row: its detail is already the sentence to show. */
export type LocalRefusal = { member: string; action: MemberChangeAction; detail: string };

export type MemberRowsInput = {
  /** The roster, in display order. */
  members: readonly string[];
  memberChanges: readonly MemberChange[];
  /** The change whose roster update is settling, when the host reports settling. */
  settling?: SettlingMember;
  refusal?: LocalRefusal | null;
};

const rowChange = (change: MemberChange): MemberRowChange => ({
  requestId: change.requestId,
  action: change.action,
  state: change.state,
  ...(change.reason ? { reason: change.reason } : {}),
});

/** The change a member's row shows: a sending change over older results; otherwise the newest result. */
function chooseChange(entries: readonly { member: string; change: MemberRowChange }[], member: string): MemberRowChange {
  const forMember = entries.filter(entry => entry.member === member);
  return (forMember.find(entry => entry.change.state === "sending") ?? forMember[forMember.length - 1]).change;
}

/**
 * The member list's rows: pending adds first, in request order, then the roster. A change for a roster
 * member sits on that member's row; a settling add waits as a pending row until the roster has it.
 */
export function memberRows({ members, memberChanges, settling, refusal }: MemberRowsInput): MemberRow[] {
  const onRoster = (member: string) => members.includes(member);
  const entries = memberChanges.map(change => ({ member: change.member, action: change.action, change: rowChange(change) }));
  // A change now in flight for the member outranks the refusal: the snapshot is the truth.
  const inFlight = (member: string) => memberChanges.some(change => change.member === member && change.state === "sending");
  if (refusal && !inFlight(refusal.member)) entries.push({ member: refusal.member, action: refusal.action, change: { requestId: LOCAL_REFUSAL_ID, action: refusal.action, state: "not_done", detail: refusal.detail } });
  // One row per member: several results for one member (a request repeated after a refusal) show as one row, so ids stay unique.
  const pendingMembers = [...new Set(entries.filter(entry => entry.action === "add" && !onRoster(entry.member)).map(entry => entry.member))];
  const pending: MemberRow[] = pendingMembers.map(member => ({ member, pending: true, change: chooseChange(entries.filter(entry => entry.action === "add"), member) }));
  const settlingPending: MemberRow[] = settling && settling.action === "add" && !onRoster(settling.member) && !entries.some(entry => entry.member === settling.member)
    ? [{ member: settling.member, pending: true, change: { action: "add", state: "settling" } }]
    : [];
  const roster = members.map((member): MemberRow => {
    if (entries.some(entry => entry.member === member)) return { member, pending: false, change: chooseChange(entries, member) };
    if (settling && settling.action === "remove" && settling.member === member) return { member, pending: false, change: { action: "remove", state: "settling" } };
    return { member, pending: false };
  });
  return [...pending, ...settlingPending, ...roster];
}

/** The detail line under a row: the refusal's own sentence, the reason, or the unknown copy. Empty while in flight. */
export function changeDetailText(change: MemberRowChange, name: string): string {
  if (change.detail !== undefined) return change.detail;
  if (change.state === "not_done") return memberChangeReasonText(change.reason, name);
  if (change.state === "unknown") return memberChangeUnknownText(change.action, name);
  return "";
}

export type MemberChangeGate = { writesPaused: boolean; linkUnhealthy: boolean; busy: boolean; others: number };
export type MemberChangeNote = "paused" | "link" | "wait" | "full" | "minimum";

/** The first reason that disables the member controls, in the order the note shows them. */
export function memberChangeNote(gate: MemberChangeGate): MemberChangeNote | undefined {
  if (gate.writesPaused) return "paused";
  if (gate.linkUnhealthy) return "link";
  if (gate.busy) return "wait";
  if (gate.others >= MAX_OTHER_MEMBERS) return "full";
  if (gate.others <= MIN_OTHER_MEMBERS) return "minimum";
  return undefined;
}
