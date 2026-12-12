import { useEffect, useRef, useState } from "react";
import type { GroupNameChangeView } from "@peppy/desktop-ui/bridge-contracts";
import { displayGroupName } from "./groupName";
import { groupNameTransitionAnnouncement, type PendingGroupNameRequest } from "./groupNameChangeCopy";
import type { Announcement } from "./useMemberChangeAnnouncements";

export function useGroupNameChangeAnnouncements({ nameChange, groupName, nickname, pendingRequest }: {
  nameChange?: GroupNameChangeView;
  groupName?: string | null;
  nickname?: string;
  /** The request the user made, until a snapshot shows the change settled or in flight. */
  pendingRequest?: PendingGroupNameRequest;
}) {
  const [status, setStatus] = useState<Announcement>({ text: "", sequence: 0 });
  const [alert, setAlert] = useState<Announcement>({ text: "", sequence: 0 });
  const previous = useRef<{ change?: GroupNameChangeView; name?: string } | null>(null);
  const announceStatus = (text: string) => setStatus(current => ({ text, sequence: current.sequence + 1 }));
  const announceAlert = (text: string) => setAlert(current => ({ text, sequence: current.sequence + 1 }));

  useEffect(() => {
    const prior = previous.current;
    previous.current = { change: nameChange, name: displayGroupName(groupName) };
    if (!prior) return;
    const announcement = groupNameTransitionAnnouncement(prior.change, nameChange, groupName, nickname, prior.name, pendingRequest);
    if (announcement?.kind === "alert") announceAlert(announcement.text);
    else if (announcement) announceStatus(announcement.text);
  });

  return { status, alert, announceStatus, announceAlert };
}
