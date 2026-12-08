import { useEffect, useRef, useState } from "react";
import { peppyCopy } from "../generated/peppyCopy";
import { fillCopy } from "./groupCopy";
import { memberChangeBadge, memberChangeReasonText, memberChangeUnknownText } from "./memberChangeCopy";
import type { MemberChange, MemberChangeAction } from "./memberChangeTypes";

/** One line for a live region. Each announcement has its own sequence, so a repeat is a new node. */
export type Announcement = { text: string; sequence: number };

const SILENT: Announcement = { text: "", sequence: 0 };
const ANNOUNCE_SENDING: Record<MemberChangeAction, string> = { add: peppyCopy.group_member_change_announce_sending_add, remove: peppyCopy.group_member_change_announce_sending_remove };
const ANNOUNCE_DONE: Record<MemberChangeAction, string> = { add: peppyCopy.group_member_change_announce_done_add, remove: peppyCopy.group_member_change_announce_done_remove };

type Seen = { state: MemberChange["state"]; action: MemberChangeAction; member: string };

/**
 * Announces the dialog's member changes, once per request and state, while the dialog is open. Entries
 * already there when the dialog opens are not news. A sent change is "done" when the roster shows it,
 * even if the roster catches up after the entry has gone.
 */
export function useMemberChangeAnnouncements({ memberChanges, members, settling, displayName }: {
  memberChanges: readonly MemberChange[];
  members: readonly string[];
  settling: boolean;
  displayName(address: string): string;
}) {
  const [status, setStatus] = useState<Announcement>(SILENT);
  const [alert, setAlert] = useState<Announcement>(SILENT);
  const seen = useRef<Map<string, Seen> | null>(null);
  const awaiting = useRef(new Map<string, MemberChangeAction>());
  const sayStatus = (text: string) => setStatus(previous => ({ text, sequence: previous.sequence + 1 }));
  const sayAlert = (text: string) => setAlert(previous => ({ text, sequence: previous.sequence + 1 }));

  useEffect(() => {
    if (!seen.current) {
      seen.current = new Map(memberChanges.map(change => [change.requestId, { state: change.state, action: change.action, member: change.member }]));
      return;
    }
    const known = seen.current;
    const reflected = (member: string, action: MemberChangeAction) => members.includes(member) === (action === "add");
    for (const change of memberChanges) {
      if (known.get(change.requestId)?.state === change.state) continue;
      known.set(change.requestId, { state: change.state, action: change.action, member: change.member });
      const name = displayName(change.member);
      if (change.state === "sending") sayStatus(fillCopy(ANNOUNCE_SENDING[change.action], { name }));
      else if (change.state === "unknown") sayAlert(`${memberChangeBadge(change.action, "unknown")}. ${memberChangeUnknownText(change.action, name)}`);
      else sayAlert(`${memberChangeBadge(change.action, change.state)}. ${memberChangeReasonText(change.reason, name)}`);
    }
    // A sent change that has left: done if the roster already shows it, otherwise it waits for the roster.
    for (const [requestId, previous] of known) {
      if (memberChanges.some(change => change.requestId === requestId)) continue;
      known.delete(requestId);
      if (previous.state !== "sending") continue;
      if (reflected(previous.member, previous.action)) sayStatus(fillCopy(ANNOUNCE_DONE[previous.action], { name: displayName(previous.member) }));
      else if (settling) awaiting.current.set(previous.member, previous.action);
    }
    for (const [member, action] of awaiting.current) {
      if (reflected(member, action)) {
        sayStatus(fillCopy(ANNOUNCE_DONE[action], { name: displayName(member) }));
        awaiting.current.delete(member);
      } else if (!settling) awaiting.current.delete(member);
    }
  });

  return { status, alert, announceAlert: sayAlert };
}
