import { useEffect, useRef, type KeyboardEvent, type RefCallback } from "react";
import { CircleAlert, CircleHelp, ContactAvatar, Loader2, UserMinus, formatPhoneNumber, incomingToneSeed } from "@peppy/desktop-ui";
import { peppyCopy } from "../generated/peppyCopy";
import { fillCopy } from "./groupCopy";
import { memberChangeBadge } from "./memberChangeCopy";
import { changeDetailText, type MemberRow, type MemberRowChange } from "./memberChangeRows";
import type { Announcement } from "./useMemberChangeAnnouncements";
import type { MemberChangeRef } from "./memberChangeTypes";

/** The change a row's Dismiss acts on: a `not_done` or `unknown` change with its request. */
const dismissTarget = (address: string, change: MemberRowChange | undefined): MemberChangeRef | undefined =>
  change?.requestId && (change.state === "not_done" || change.state === "unknown")
    ? { requestId: change.requestId, action: change.action, member: address }
    : undefined;

export const badgeId = (address: string) => `group-member-change-badge-${address}`;
export const detailId = (address: string) => `group-member-change-detail-${address}`;
/** A control's description: the change's badge, and its detail line when there is one. */
const describedByChange = (address: string, hasDetail: boolean) => [badgeId(address), hasDetail ? detailId(address) : undefined].filter(Boolean).join(" ");

/** The badge icon per state: a spinner while in flight, a warning for a refusal, a question for an unknown outcome. */
const BADGE_ICON = { sending: Loader2, settling: Loader2, not_done: CircleAlert, unknown: CircleHelp } as const;

/** A change's badge: the text names the state, and the icon carries it too, so colour is never the only cue. */
export function ChangeBadge({ id, action, state }: { id: string; action: MemberChangeRef["action"]; state: MemberRowChange["state"] }) {
  const Icon = BADGE_ICON[state];
  const text = state === "settling" ? peppyCopy.group_member_change_settling : memberChangeBadge(action, state);
  const spinning = state === "sending" || state === "settling";
  return <span id={id} className="group-member-change-badge" data-member-change-state={state}>
    <Icon size={12} aria-hidden className={spinning ? "group-member-change-spinner" : undefined} data-motion={spinning ? "live" : undefined} />
    <span>{text}</span>
  </span>;
}

/** Dismisses a `not_done` or `unknown` change: a text link whose name is its visible text; the change is its description. */
export function ChangeDismiss({ target, describedBy, dismissing, onDismiss }: { target: MemberChangeRef; describedBy?: string; dismissing?: boolean; onDismiss(target: MemberChangeRef, control: HTMLButtonElement): void }) {
  return <button type="button" className="link-button" data-member-change-dismiss={target.requestId} aria-describedby={describedBy} aria-disabled={dismissing || undefined} onClick={(event) => { if (!dismissing) onDismiss(target, event.currentTarget); }}>
    {peppyCopy.help_dismiss}
  </button>;
}

/** A change for an address that is not on the roster yet: a pending add, shown where the member will sit. */
export function PendingRow({ row, displayName, toneSeed, dismissing, onDismiss }: { row: MemberRow; displayName: string; toneSeed: string; dismissing?: boolean; onDismiss(target: MemberChangeRef, control: HTMLButtonElement): void }) {
  const change = row.change;
  if (!change) return null;
  const detail = changeDetailText(change, displayName);
  const hasDetail = detail !== "";
  const target = dismissTarget(row.member, change);
  return <li id={`group-member-pending-${row.member}`} data-member-change={change.action} data-member-change-state={change.state} aria-busy={change.state === "sending" || change.state === "settling" || undefined}>
    <div className="group-member-line">
      <div className="group-member-row" data-static="true">
        <ContactAvatar seed={incomingToneSeed(toneSeed, row.member)} name={displayName} size={24} className="group-member-avatar" />
        <span className="group-member-text"><bdi>{displayName}</bdi></span>
      </div>
      <ChangeBadge id={badgeId(row.member)} action={change.action} state={change.state} />
    </div>
    {hasDetail && <div className="group-member-detail">
      <small id={detailId(row.member)}>{detail}</small>
      {target && <ChangeDismiss target={target} describedBy={describedByChange(row.member, true)} dismissing={dismissing} onDismiss={onDismiss} />}
    </div>}
  </li>;
}

/** The row's controls while the group has member changes to show; without them a row is only its contact button. */
export type RowControls = {
  groupLabel: string;
  /** Remove buttons render only on a group that can change members. */
  canRemove: boolean;
  removeDisabled: boolean;
  /** The note that explains a disabled control, when one applies. */
  describedBy?: string;
  confirmingMember?: string;
  removeRef(member: string): RefCallback<HTMLButtonElement>;
  /** The open-contact button: where focus goes when a row's remove button is gone. */
  openRef(member: string): RefCallback<HTMLButtonElement>;
  onRemove(member: string): void;
  onCancel(member: string): void;
  onConfirm(member: string): void;
  onDismiss(target: MemberChangeRef, control: HTMLButtonElement): void;
  dismissingMembers: ReadonlySet<string>;
};

export function MemberRowItem({ address, row, contactName, displayName, toneSeed, onOpenContact, controls }: {
  address: string;
  row: MemberRow;
  contactName: (address: string) => string | undefined;
  displayName: string;
  toneSeed: string;
  onOpenContact(): void;
  controls?: RowControls;
}) {
  const name = contactName(address);
  const number = formatPhoneNumber(address);
  const label = name ? fillCopy(peppyCopy.group_member_open_contact, { name }) : fillCopy(peppyCopy.group_member_add_contact, { name: number });
  const change = row.change;
  const detail = change ? changeDetailText(change, displayName) : "";
  const hasDetail = detail !== "";
  const openButton = <button type="button" className="group-member-row" ref={controls?.openRef(address)} aria-label={label} aria-describedby={change ? describedByChange(address, hasDetail) : undefined} onClick={onOpenContact}>
    <ContactAvatar seed={incomingToneSeed(toneSeed, address)} name={name ?? number} size={24} className="group-member-avatar" />
    <span className="group-member-text">
      <bdi>{name ?? number}</bdi>
      {name && <small>{number}</small>}
    </span>
  </button>;
  // Without controls the row is its contact button alone. The line wrapper stays, so a row keeps its button when its
  // last change is dismissed and the controls go: a focused Dismiss hands focus to a button that is still there.
  if (!controls) return <li id={`group-member-${address}`} data-member-address={address}><div className="group-member-line">{openButton}</div></li>;

  const removeLabel = fillCopy(peppyCopy.group_member_remove_label, { name: displayName });
  const target = dismissTarget(address, change);
  const removeDescribedBy = [change ? describedByChange(address, hasDetail) : undefined, controls.describedBy].filter(Boolean).join(" ") || undefined;
  return <li id={`group-member-${address}`} data-member-address={address} data-confirming={controls.confirmingMember === address ? "remove" : undefined} data-member-change={change?.action} data-member-change-state={change?.state} aria-busy={change?.state === "sending" || change?.state === "settling" || undefined}>
    <div className="group-member-line">
      {openButton}
      {change && <ChangeBadge id={badgeId(address)} action={change.action} state={change.state} />}
      {controls.canRemove && <button type="button" className="group-member-remove" ref={controls.removeRef(address)} data-member-remove={address} aria-label={removeLabel} title={removeLabel} aria-disabled={controls.removeDisabled || undefined} aria-describedby={removeDescribedBy} onClick={() => { if (!controls.removeDisabled) controls.onRemove(address); }}>
        <UserMinus size={14} aria-hidden />
      </button>}
    </div>
    {hasDetail && <div className="group-member-detail">
      <small id={detailId(address)}>{detail}</small>
      {target && <ChangeDismiss target={target} describedBy={describedByChange(address, true)} dismissing={controls.dismissingMembers.has(address)} onDismiss={controls.onDismiss} />}
    </div>}
    {controls.confirmingMember === address && <ConfirmRemoval address={address} displayName={displayName} groupLabel={controls.groupLabel} disabled={controls.removeDisabled} onCancel={() => controls.onCancel(address)} onConfirm={() => controls.onConfirm(address)} />}
  </li>;
}

/** The inline removal confirmation. Cancel has focus when it opens; Escape here closes only this, not the dialog. */
export function ConfirmRemoval({ address, displayName, groupLabel, disabled, onCancel, onConfirm }: { address: string; displayName: string; groupLabel: string; disabled: boolean; onCancel(): void; onConfirm(): void }) {
  const cancelRef = useRef<HTMLButtonElement>(null);
  useEffect(() => { cancelRef.current?.focus(); }, []);
  const onKeyDownCapture = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "Escape") return;
    // Capture phase: the dialog's own Escape handling must not see this key.
    event.preventDefault();
    event.stopPropagation();
    onCancel();
  };
  return <div id="group-member-remove-confirmation" className="group-member-remove-confirmation" role="group" aria-labelledby="group-member-remove-confirmation-text" data-member-address={address} onKeyDownCapture={onKeyDownCapture}>
    <p id="group-member-remove-confirmation-text">{fillCopy(peppyCopy.group_member_remove_confirm_body, { name: displayName, group: groupLabel })}</p>
    <div className="group-member-remove-actions">
      <button type="button" id="group-member-remove-confirm" className="destructive-button" aria-disabled={disabled || undefined} onClick={() => { if (!disabled) onConfirm(); }}>{peppyCopy.group_member_remove_confirm}</button>
      <button type="button" id="group-member-remove-cancel" ref={cancelRef} className="secondary-button" onClick={onCancel}>{peppyCopy.group_member_remove_cancel}</button>
    </div>
  </div>;
}

/**
 * A live region that announces each change as a new node, keyed by its sequence: a repeated line is a
 * new change to assistive technology, not a text that happens to match.
 */
export function LiveRegion({ id, role, announcement }: { id: string; role: "status" | "alert"; announcement: Announcement }) {
  return <div id={id} className="sr-only" role={role}>
    {announcement.text && <span key={announcement.sequence}>{announcement.text}</span>}
  </div>;
}
