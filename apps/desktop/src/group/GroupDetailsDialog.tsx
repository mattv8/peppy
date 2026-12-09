import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type RefCallback, type RefObject } from "react";
import { Modal, RecipientChipInput, UPDATE_PAUSED_DESCRIPTION, formatPhoneNumber, type RecipientChip, type RecipientSuggestion } from "@peppy/desktop-ui";
import type { GroupView } from "@peppy/desktop-ui/bridge-contracts";
import { peppyCopy } from "../generated/peppyCopy";
import { fillCopy } from "./groupCopy";
import { displayGroupName } from "./groupName";
import { groupTitle } from "./groupTitle";
import { memberChangeBadge, memberChangeReasonText } from "./memberChangeCopy";
import { LOCAL_REFUSAL_ID, memberChangeNote, memberRows, type LocalRefusal, type MemberChangeNote, type MemberRow, type SettlingMember } from "./memberChangeRows";
import { LiveRegion, MemberRowItem, PendingRow, type RowControls } from "./GroupMemberRows";
import { useMemberChangeAnnouncements } from "./useMemberChangeAnnouncements";
import type { MemberChangeAction, MemberChangeRef, MemberChangeRequest, MemberChangeResult } from "./memberChangeTypes";

export type GroupDetailsState = Pick<GroupView, "name" | "members" | "state">;

/** The member-change side of the dialog: entries and Dismiss whenever the group has any, the controls only where it can change members. */
export type GroupMemberChangeControls = {
  memberChanges: GroupView["memberChanges"];
  /** The host's `memberChangeSettling`: a roster update for a change is still on its way. */
  settling: boolean;
  /** The change whose row shows "Updating…" while settling; the App remembers it. */
  settlingMember?: SettlingMember;
  /** The group can change members: the add form and the remove buttons render. */
  canChange: boolean;
  writesPaused: boolean;
  /** The phone link is known to be unhealthy for this group. */
  linkUnhealthy: boolean;
  searchContacts?(query: string): Promise<RecipientSuggestion[]>;
  /** Rejects when the call itself fails; a refusal the core returns resolves as `accepted: false`. */
  onRequest(request: MemberChangeRequest): Promise<MemberChangeResult>;
  onDismiss(requestId: string): Promise<void>;
};

export type GroupDetailsDialogProps = {
  group: GroupDetailsState;
  /** Contact name for a canonical address, or undefined when no contact matches. */
  contactName: (address: string) => string | undefined;
  /** Seed for member avatars, the same one the conversation's bubbles use. */
  toneSeed: string;
  /** Called after the dialog closes; opens the member's contact (or the add-contact flow). */
  onOpenContact(address: string): void;
  onDismiss(): void;
  opener?: RefObject<HTMLElement | null>;
  /** Present when the group has member changes to show or can change members; absent, the dialog renders exactly as before. */
  changes?: GroupMemberChangeControls;
  /** Opened from the add-people menu item: focus goes to the add field. */
  focusAddField?: boolean;
};

/** How the group is delivered, as the details dialog describes it. `withdrawn` reads as "left" (contracts §7). */
export function groupConnection(state: GroupDetailsState["state"]): "rcs" | "paused" | "mms" | "left" {
  if (state === "live") return "rcs";
  if (state === "paused") return "paused";
  if (state === "withdrawn") return "left";
  return "mms";
}

const connectionCopy = {
  rcs: peppyCopy.group_details_connection_rcs,
  paused: peppyCopy.group_details_connection_paused,
  mms: peppyCopy.group_details_connection_mms,
  left: peppyCopy.group_details_connection_left,
};

const NOTE_COPY: Record<MemberChangeNote, string> = {
  paused: UPDATE_PAUSED_DESCRIPTION,
  link: peppyCopy.group_member_change_link_note,
  wait: peppyCopy.group_member_change_wait,
  full: peppyCopy.group_member_add_full_note,
  minimum: peppyCopy.group_member_remove_min_note,
};
/** Notes that stop the add field's submit; `minimum` concerns removal only. */
const ADD_STOPPING_NOTES: ReadonlySet<MemberChangeNote> = new Set(["paused", "link", "wait", "full"]);
const REMOVE_STOPPING_NOTES: ReadonlySet<MemberChangeNote> = new Set(["paused", "link", "wait", "minimum"]);
const NOTE_ID = "group-member-change-note";
const NO_CHANGES: GroupView["memberChanges"] = [];

/** Where focus goes after the render an action causes. */
type FocusTarget = { kind: "add" } | { kind: "submit" } | { kind: "remove"; member: string };
/** A request's outcome: the core's answer, a failed call, or undefined when another call was already pending. */
type Attempt = MemberChangeResult | "failed" | undefined;

/**
 * Sorts members by contact name, A to Z, then unresolved numbers by number. The order is stable
 * and there is no reorder control.
 */
export function orderGroupMembers(addresses: readonly string[], contactName: (address: string) => string | undefined): string[] {
  return [...addresses].sort((a, b) => {
    const nameA = contactName(a);
    const nameB = contactName(b);
    if (nameA && nameB) return nameA.localeCompare(nameB, undefined, { sensitivity: "base" });
    if (nameA) return -1;
    if (nameB) return 1;
    return a.localeCompare(b, undefined, { numeric: true });
  });
}

export function GroupDetailsDialog({ group, contactName, toneSeed, onOpenContact, onDismiss, opener, changes, focusAddField = false }: GroupDetailsDialogProps) {
  const connection = groupConnection(group.state);
  const name = displayGroupName(group.name);
  const left = connection === "left";
  const members = orderGroupMembers(group.members, contactName);
  const showPointer = connection === "rcs" || connection === "paused";
  const displayName = (address: string) => contactName(address) ?? formatPhoneNumber(address);
  const memberChanges = changes?.memberChanges ?? NO_CHANGES;
  const canChange = Boolean(changes?.canChange) && !left;

  const addInputRef = useRef<HTMLInputElement>(null);
  const submitRef = useRef<HTMLButtonElement>(null);
  const removeButtons = useRef(new Map<string, HTMLButtonElement>());
  const openButtons = useRef(new Map<string, HTMLButtonElement>());
  const closeRef = useRef<HTMLButtonElement>(null);
  const pendingFocus = useRef<FocusTarget | null>(null);
  const inFlight = useRef(false);
  const mounted = useRef(false);
  const dismissingRef = useRef(new Set<string>());
  const [dismissingMembers, setDismissingMembers] = useState<ReadonlySet<string>>(new Set());
  const [dismissingIds, setDismissingIds] = useState<ReadonlySet<string>>(new Set());
  const [recipients, setRecipients] = useState<string[]>([]);
  const [addError, setAddError] = useState<{ text: string; member?: string } | null>(null);
  const [pendingCall, setPendingCall] = useState(false);
  const [refusal, setRefusal] = useState<LocalRefusal | null>(null);
  const [confirmingMember, setConfirmingMember] = useState<string | null>(null);
  const announcements = useMemberChangeAnnouncements({ memberChanges, members, settling: Boolean(changes?.settling), displayName });

  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  // Focus moves in the render the action caused, once the element it names is on the page.
  useLayoutEffect(() => {
    const target = pendingFocus.current;
    if (!target) return;
    pendingFocus.current = null;
    focusTarget(target);
  });

  // A confirmation closes silently once its removal is no longer allowed, and stays closed if the member returns.
  useEffect(() => {
    if (confirmingMember && (!canChange || !members.includes(confirmingMember))) setConfirmingMember(null);
  }, [confirmingMember, canChange, members]);

  // The snapshot wins: a failed call or a refusal for a member stops showing once a change for them is in flight.
  useEffect(() => {
    const inFlightFor = (member: string) => memberChanges.some(change => change.member === member && change.state === "sending");
    if (refusal && inFlightFor(refusal.member)) setRefusal(null);
    if (addError?.member && inFlightFor(addError.member)) setAddError(null);
  }, [refusal, addError, memberChanges]);

  /** Where focus goes for a target: a dismissed row without its remove button falls to its contact button, an add with no field to Close. */
  const focusTarget = (target: FocusTarget) => {
    if (target.kind === "add") (addInputRef.current ?? submitRef.current ?? closeRef.current)?.focus();
    else if (target.kind === "submit") submitRef.current?.focus();
    else (removeButtons.current.get(target.member) ?? openButtons.current.get(target.member) ?? closeRef.current)?.focus();
  };

  const busy = Boolean(changes) && (Boolean(changes?.settling) || pendingCall || memberChanges.some(change => change.state === "sending"));
  const note = canChange ? memberChangeNote({ writesPaused: Boolean(changes?.writesPaused), linkUnhealthy: Boolean(changes?.linkUnhealthy), busy, others: members.length }) : undefined;
  const addDisabled = Boolean(note && ADD_STOPPING_NOTES.has(note));
  const removeDisabled = Boolean(note && REMOVE_STOPPING_NOTES.has(note));
  const controlNote = note ? NOTE_ID : undefined;

  /** One request at a time: while a call is pending, further activations do nothing. */
  const attempt = async (request: MemberChangeRequest): Promise<Attempt> => {
    if (!changes || inFlight.current) return undefined;
    inFlight.current = true;
    setPendingCall(true);
    try {
      return await changes.onRequest(request);
    } catch {
      return "failed";
    } finally {
      inFlight.current = false;
      setPendingCall(false);
    }
  };

  const refuse = (member: string, action: MemberChangeAction, detail: string) => {
    setRefusal({ member, action, detail });
    announcements.announceAlert(`${memberChangeBadge(action, "not_done")}. ${detail}`);
  };

  const submitAdd = async () => {
    const member = recipients[0];
    if (!member || addDisabled) return;
    const outcome = await attempt({ action: "add", member });
    if (outcome === undefined) return;
    if (outcome === "failed") setAddError({ text: peppyCopy.group_member_change_not_sent, member });
    else if (outcome.accepted) {
      setRecipients([]);
      setRefusal(null);
      setAddError(null);
      pendingFocus.current = { kind: "add" };
    } else refuse(member, "add", memberChangeReasonText(outcome.reason, displayName(member)));
  };

  const removeMember = async (member: string) => {
    if (removeDisabled) return;
    setConfirmingMember(null);
    pendingFocus.current = { kind: "remove", member };
    const outcome = await attempt({ action: "remove", member });
    if (outcome === undefined) return;
    if (outcome === "failed") refuse(member, "remove", peppyCopy.group_member_change_not_sent);
    else if (outcome.accepted) setRefusal(current => current?.member === member ? null : current);
    else refuse(member, "remove", memberChangeReasonText(outcome.reason, displayName(member)));
  };

  const onCommit = (ids: string[]) => {
    if (ids.length === 0) {
      setRecipients([]);
      setAddError(null);
      return;
    }
    const member = ids[ids.length - 1];
    if (members.includes(member)) {
      setAddError({ text: fillCopy(peppyCopy.group_member_add_already, { name: displayName(member) }) });
      return;
    }
    if (memberChanges.some(change => change.action === "add" && change.member === member && change.state === "sending")) {
      setAddError({ text: fillCopy(peppyCopy.group_member_add_pending, { name: displayName(member) }) });
      return;
    }
    setAddError(null);
    setRecipients([member]);
    // Focus moves to Add only when the user committed from the field; a commit on blur leaves focus where the user put it.
    if (addInputRef.current === document.activeElement) pendingFocus.current = { kind: "submit" };
  };

  /** Enter with one chip and no typed text adds it. Enter on a button belongs to that button: the chip's ✕ must not add. */
  const onAddKeyDownCapture = (event: KeyboardEvent<HTMLFormElement>) => {
    if (event.key !== "Enter" || event.nativeEvent.isComposing || recipients.length !== 1) return;
    if (event.target instanceof HTMLButtonElement) return;
    if (addInputRef.current?.value.trim()) return;
    event.preventDefault();
    void submitAdd();
  };

  /** Dismiss: the refused person's own chip goes; focus moves to the control the row leaves behind. */
  const dismiss = (target: MemberChangeRef, control: HTMLButtonElement) => {
    if (dismissingRef.current.has(target.member)) return;
    const focus: FocusTarget = target.action === "add" ? { kind: "add" } : { kind: "remove", member: target.member };
    // Everything the row stands for goes: a local refusal shown for the member, and every server result the member has.
    // The row shows one of them, so none may stay hidden behind it.
    const refusedHere = refusal?.member === target.member;
    const results = memberChanges.filter(change => change.member === target.member && (change.state === "not_done" || change.state === "unknown"));
    if (refusedHere && refusal.action === "add") setRecipients(current => current[0] === target.member ? [] : current);
    const finish = () => {
      if (refusedHere) {
        setRefusal(current => current === refusal ? null : current);
        if (document.activeElement === control || (!control.isConnected && document.activeElement === document.body)) pendingFocus.current = focus;
      } else focusTarget(focus);
    };
    if (!refusedHere || results.length === 0) {
      for (const change of results) void changes?.onDismiss(change.requestId);
      finish();
      return;
    }
    dismissingRef.current.add(target.member);
    setDismissingMembers(new Set(dismissingRef.current));
    const ids = results.map(change => change.requestId);
    setDismissingIds(current => new Set([...current, ...ids]));
    void Promise.allSettled(results.map(change => changes!.onDismiss(change.requestId))).then(() => {
      if (!mounted.current) return;
      dismissingRef.current.delete(target.member);
      setDismissingMembers(new Set(dismissingRef.current));
      setDismissingIds(current => {
        const next = new Set(current);
        ids.forEach(id => next.delete(id));
        return next;
      });
      finish();
    });
  };

  const registerIn = (registry: Map<string, HTMLButtonElement>, member: string): RefCallback<HTMLButtonElement> => (element) => {
    if (element) registry.set(member, element);
    else registry.delete(member);
  };
  const removeRef = (member: string) => registerIn(removeButtons.current, member);
  const openRef = (member: string) => registerIn(openButtons.current, member);

  const rows: MemberRow[] = changes
    ? memberRows({ members, memberChanges: memberChanges.filter(change => !dismissingIds.has(change.requestId)), settling: changes.settling ? changes.settlingMember : undefined, refusal })
    : members.map(member => ({ member, pending: false }));

  const rowControls: RowControls | undefined = changes ? {
    groupLabel: groupTitle({ name: group.name, memberNames: members.map(displayName) }),
    canRemove: canChange,
    removeDisabled,
    describedBy: controlNote,
    confirmingMember: confirmingMember ?? undefined,
    removeRef,
    openRef,
    onRemove: setConfirmingMember,
    onCancel: (member) => {
      setConfirmingMember(null);
      pendingFocus.current = { kind: "remove", member };
    },
    onConfirm: (member) => { void removeMember(member); },
    onDismiss: dismiss,
    dismissingMembers,
  } : undefined;

  return <Modal id="group-details-dialog" title={peppyCopy.group_details_title} opener={opener} initialFocus={canChange && focusAddField ? addInputRef : undefined} onDismiss={onDismiss} actions={<button type="button" id="group-details-close" ref={closeRef} className="secondary-button" onClick={onDismiss}>{peppyCopy.help_dismiss}</button>}>
    <div id="group-details-body">
      <dl id="group-details-facts">
        <div data-group-fact="name">
          <dt>{peppyCopy.group_details_name_label}</dt>
          <dd>{name ? <bdi>{name}</bdi> : <span className="group-details-muted">{peppyCopy.group_details_name_none}</span>}</dd>
        </div>
        <div data-group-fact="connection" data-group-connection={connection}>
          <dt>{peppyCopy.group_details_connection_label}</dt>
          <dd>{connectionCopy[connection]}</dd>
        </div>
      </dl>
      {connection === "paused" && <p id="group-details-paused" role="status">{peppyCopy.group_notice_paused}</p>}
      {showPointer && <p id="group-details-google-pointer">{canChange ? peppyCopy.group_details_pointer_rename : peppyCopy.group_details_google_pointer}</p>}
      <h3 id="group-members-heading">{peppyCopy.group_details_members_heading} <span>{left ? members.length : members.length + 1}</span></h3>
      {canChange && <form id="group-member-add" onSubmit={(event) => { event.preventDefault(); void submitAdd(); }} onKeyDownCapture={onAddKeyDownCapture}>
        <label id="group-member-add-label" htmlFor="group-member-add-input" className="group-member-add-label">{peppyCopy.group_member_add_label}</label>
        <div className="group-member-add-row">
          <RecipientChipInput
            id="group-member-add-field"
            chipsId="group-member-add-chip"
            hintId="group-member-add-hint"
            errorId="group-member-add-error"
            recipients={recipients.map((id): RecipientChip => ({ id, label: displayName(id) }))}
            onCommit={onCommit}
            onLimit={() => setAddError({ text: peppyCopy.group_member_add_one_at_a_time })}
            maxRecipients={1}
            variant="standalone"
            inputRef={addInputRef}
            inputId="group-member-add-input"
            inputLabelledBy="group-member-add-label"
            inputLabel={peppyCopy.group_member_add_label}
            emptyPlaceholder={peppyCopy.group_member_add_placeholder}
            searchContacts={changes?.searchContacts}
            invalid={Boolean(addError)}
            describedBy={addError ? "group-member-add-error" : undefined}
          />
          <button type="submit" id="group-member-add-submit" ref={submitRef} className="primary-button" aria-disabled={addDisabled || undefined} aria-describedby={controlNote}>{peppyCopy.group_member_add_submit}</button>
        </div>
        {addError && <p id="group-member-add-error" className="recipient-error" role="alert">{addError.text}</p>}
      </form>}
      {note && canChange && <p id={NOTE_ID} className="group-member-change-note">{NOTE_COPY[note]}</p>}
      {changes && <>
        <LiveRegion id="group-member-change-status" role="status" announcement={announcements.status} />
        <LiveRegion id="group-member-change-alert" role="alert" announcement={announcements.alert} />
      </>}
      {rows.length === 0 && !left
        ? <p id="group-members-empty">{peppyCopy.group_details_members_empty}</p>
        : <ul id="group-members-list">
          {!left && <li id="group-member-self" data-member-self="true" className="group-member-self">{peppyCopy.group_details_you}</li>}
          {rows.map((row) => row.pending
            ? <PendingRow key={`pending-${row.member}`} row={row} displayName={displayName(row.member)} toneSeed={toneSeed} dismissing={dismissingMembers.has(row.member)} onDismiss={dismiss} />
            : <MemberRowItem
              key={row.member}
              address={row.member}
              row={row}
              contactName={contactName}
              displayName={displayName(row.member)}
              toneSeed={toneSeed}
              onOpenContact={() => { onDismiss(); onOpenContact(row.member); }}
              controls={rowControls}
            />)}
        </ul>}
    </div>
  </Modal>;
}
