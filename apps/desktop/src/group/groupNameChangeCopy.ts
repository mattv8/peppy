import type { ConversationRenameStatus } from "@peppy/desktop-ui";
import type { GroupNameChangeReason, GroupNameChangeUnavailableReason, GroupNameChangeView } from "@peppy/desktop-ui/bridge-contracts";
import { peppyCopy } from "../generated/peppyCopy";
import { fillCopy } from "./groupCopy";
import { GROUP_NAME_MAX_LENGTH, displayGroupName } from "./groupName";

export { GROUP_NAME_MAX_LENGTH };
export const GROUP_NAME_MAX_UTF8_BYTES = 256;

const HIDDEN_CHARACTERS = /[\u0000-\u001f\u007f-\u009f\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g;

/** Normalizes a user-entered conversation or group name the way the native core does (`normalize_name_input`). An empty result means "no name". */
export function normalizeConversationInput(value: string): string {
  return value.replace(/[\t\n\r]/g, " ").replace(HIDDEN_CHARACTERS, "").replace(/\s+/g, " ").trim();
}

export function limitByCodePoints(value: string): string {
  return Array.from(value).slice(0, GROUP_NAME_MAX_LENGTH).join("");
}

export function groupNameChangeUnavailableText(reason?: GroupNameChangeUnavailableReason): string | undefined {
  switch (reason) {
    case "paused": return peppyCopy.conversation_rename_unavailable_paused;
    case "needs_phone_update": return peppyCopy.conversation_rename_unavailable_update;
    case "offline": return peppyCopy.conversation_rename_unavailable_offline;
    case "busy": return peppyCopy.conversation_rename_unavailable_busy;
  }
}

export function groupNameChangeReasonText(reason?: GroupNameChangeReason): string {
  switch (reason) {
    case "expired": return peppyCopy.group_member_change_reason_expired;
    case "group_unavailable": return peppyCopy.group_member_change_reason_group_unavailable;
    case "link_unavailable": return peppyCopy.group_member_change_reason_link_unavailable;
    case "rejected": return peppyCopy.group_member_change_reason_rejected;
    case "busy": return peppyCopy.group_member_change_reason_busy;
    default: return peppyCopy.group_member_change_reason_none;
  }
}

export function groupNameChangeStatus(change?: GroupNameChangeView): ConversationRenameStatus | undefined {
  if (!change) return undefined;
  if (change.state === "sending") return { state: "sending", message: fillCopy(peppyCopy.conversation_rename_pending, { name: change.name }) };
  if (change.state === "not_done") return { state: "not_done", message: peppyCopy.conversation_rename_failed_everyone };
  return { state: "unknown", message: peppyCopy.conversation_rename_unknown_everyone };
}

export type GroupNameTransitionAnnouncement = { kind: "status" | "alert"; text: string };

/** A group name change the user asked for and the app has not seen settle yet. `priorRequestId` is the row that was showing when the request went out. */
export type PendingGroupNameRequest = {
  name: string;
  priorRequestId?: string;
  requestId?: string;
};

/** Whether the row is the one this pending request produced, not the older row it may have left behind. */
export function isNewPendingGroupNameRow(
  change: GroupNameChangeView | undefined,
  pending: PendingGroupNameRequest | undefined,
): boolean {
  if (!change || !pending) return false;
  if (change.requestId === pending.priorRequestId) return false;
  return !pending.requestId || change.requestId === pending.requestId;
}

/**
 * The announcement for a group name-change state change, shared by the sidebar and the group details dialog.
 * A request that leaves no row counts as done only when the group name moved or already reads as the requested name;
 * `previousGroupName` is the name before this change.
 */
export function groupNameTransitionAnnouncement(
  prev: GroupNameChangeView | undefined,
  next: GroupNameChangeView | undefined,
  groupName: string | null | undefined,
  nickname?: string,
  previousGroupName?: string | null,
  pendingRequest?: PendingGroupNameRequest,
): GroupNameTransitionAnnouncement | undefined {
  const currentName = displayGroupName(groupName);
  const nextIsPriorChange = Boolean(next && pendingRequest && next.requestId === pendingRequest.priorRequestId);
  if (next?.state === "sending" && (prev?.requestId !== next.requestId || prev?.state !== "sending")) {
    return { kind: "status", text: peppyCopy.conversation_rename_started_everyone_announce };
  }
  const doneText = nickname ? fillCopy(peppyCopy.conversation_rename_done_with_nickname_announce, { nickname }) : peppyCopy.conversation_rename_done_everyone_announce;
  const renamed = Boolean(currentName) && currentName !== displayGroupName(previousGroupName);
  if (!next || nextIsPriorChange) {
    if (prev?.state === "sending") {
      // Settled after `sending`, to nothing or to the older row: the group name moved, so the request completed.
      return renamed || currentName === prev.name ? { kind: "status", text: doneText } : undefined;
    }
    // A rename that completed before React rendered its `sending` snapshot: the requested name is the only sign it happened.
    if (pendingRequest && currentName === pendingRequest.name && renamed) return { kind: "status", text: doneText };
    // The older row the request left behind is not a new result; never re-announce it.
    if (nextIsPriorChange) return undefined;
  }
  if (next && (prev?.requestId !== next.requestId || prev?.state !== next.state)) {
    if (next.state === "not_done") return { kind: "alert", text: `${peppyCopy.conversation_rename_failed_everyone}. ${groupNameChangeReasonText(next.reason)}` };
    if (next.state === "unknown") return { kind: "alert", text: peppyCopy.conversation_rename_unknown_everyone };
  }
  return undefined;
}
