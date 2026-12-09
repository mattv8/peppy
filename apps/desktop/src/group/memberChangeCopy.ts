import { peppyCopy } from "../generated/peppyCopy";
import { fillCopy } from "./groupCopy";
import type { MemberChangeAction, MemberChangeReason, MemberChangeState } from "./memberChangeTypes";

/** The badge text for a change: what is in flight, or how it ended. */
export function memberChangeBadge(action: MemberChangeAction, state: MemberChangeState): string {
  if (state === "unknown") return peppyCopy.group_member_change_unknown;
  if (state === "not_done") return action === "add" ? peppyCopy.group_member_change_not_added : peppyCopy.group_member_change_not_removed;
  return action === "add" ? peppyCopy.group_member_change_adding : peppyCopy.group_member_change_removing;
}

/** The detail line for a `not_done` change: the refusal's own sentence, or the generic one when none came back. */
export function memberChangeReasonText(reason: MemberChangeReason | undefined, name: string): string {
  switch (reason) {
    case "expired": return peppyCopy.group_member_change_reason_expired;
    case "members_changed": return peppyCopy.group_member_change_reason_members_changed;
    case "already_member": return fillCopy(peppyCopy.group_member_change_reason_already_member, { name });
    case "not_member": return fillCopy(peppyCopy.group_member_change_reason_not_member, { name });
    case "group_unavailable": return peppyCopy.group_member_change_reason_group_unavailable;
    case "link_unavailable": return peppyCopy.group_member_change_reason_link_unavailable;
    case "rejected": return peppyCopy.group_member_change_reason_rejected;
    case "busy": return peppyCopy.group_member_change_reason_busy;
    default: return peppyCopy.group_member_change_reason_none;
  }
}

/** The detail line for an `unknown` change: the phone could not confirm, and nothing retries by itself. */
export function memberChangeUnknownText(action: MemberChangeAction, name: string): string {
  return fillCopy(action === "add" ? peppyCopy.group_member_change_unknown_detail_add : peppyCopy.group_member_change_unknown_detail_remove, { name });
}
