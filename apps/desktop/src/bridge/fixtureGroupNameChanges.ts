import type { GroupNameChangeReason, GroupView } from "@peppy/desktop-ui/bridge-contracts";
import { GROUP_NAME_MAX_LENGTH, GROUP_NAME_MAX_UTF8_BYTES, normalizeConversationInput } from "../group/groupNameChangeCopy";

export { normalizeConversationInput as normalizeConversationName };

export type GroupNameChangeOutcome = "done" | "unknown" | { state: "not_done"; reason?: GroupNameChangeReason };

/** Whether a normalized name fits the native limits: at most 100 code points and 256 UTF-8 bytes. */
export function isWithinNameLimits(name: string): boolean {
  return Array.from(name).length <= GROUP_NAME_MAX_LENGTH && new TextEncoder().encode(name).length <= GROUP_NAME_MAX_UTF8_BYTES;
}

/** The refusal the native core returns synchronously for a name the group cannot take, in its admission order. */
function refusalFor(group: GroupView, name: string): GroupNameChangeReason | undefined {
  if (group.state !== "live") return "group_unavailable";
  if (!group.canChangeName) {
    if (group.nameChangeUnavailableReason === "busy") return "busy";
    if (group.nameChangeUnavailableReason === "offline") return "link_unavailable";
    return "group_unavailable";
  }
  if (group.nameChange?.state === "sending") return "busy";
  const normalized = normalizeConversationInput(name);
  if (!normalized || !isWithinNameLimits(normalized)) return "rejected";
  return undefined;
}

/** Records a request the way the native core does: refusals come back without a row, an accepted request is a sending row. */
export function requestGroupNameChange(group: GroupView, name: string, requestId: string): { accepted: true; requestId: string } | { accepted: false; reason: GroupNameChangeReason } {
  const reason = refusalFor(group, name);
  if (reason) return { accepted: false, reason };
  group.nameChange = { requestId, name: normalizeConversationInput(name), state: "sending" };
  group.canChangeName = false;
  group.nameChangeUnavailableReason = "busy";
  return { accepted: true, requestId };
}

/** Drives a request's outcome. `done` applies the new name; `unknown` and `not_done` keep the row and restore the permission on a live group. */
export function settleGroupNameChange(group: GroupView, requestId: string, outcome: GroupNameChangeOutcome): void {
  const change = group.nameChange;
  if (!change || change.requestId !== requestId || change.state !== "sending") return;
  if (outcome === "done") {
    group.name = change.name;
    delete group.nameChange;
    group.canChangeName = group.state === "live";
    delete group.nameChangeUnavailableReason;
    return;
  }
  group.nameChange = outcome === "unknown"
    ? { ...change, state: "unknown" }
    : { ...change, state: "not_done", ...(outcome.reason ? { reason: outcome.reason } : {}) };
  if (group.state === "live") {
    group.canChangeName = true;
    delete group.nameChangeUnavailableReason;
  }
}

/**
 * Removes a `not_done` or `unknown` row. A `sending` row is refused, as the native dismiss refuses it
 * (`dismiss_group_name_change`: "request is sending"), and stays.
 */
export function dismissGroupNameChange(group: GroupView, requestId: string): void {
  if (group.nameChange?.requestId !== requestId) return;
  if (group.nameChange.state === "sending") throw new Error("request is sending");
  delete group.nameChange;
}
