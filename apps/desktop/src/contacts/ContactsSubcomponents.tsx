import type { CSSProperties, KeyboardEvent, ReactNode, RefObject } from "react";
import { Check, Clock, ListFilter, RotateCw, UPDATE_ERROR, UserPlus, X } from "@peppy/desktop-ui";
import type { ContactSort } from "../bridge/bridge";
import type { ContactNameFormat } from "./contact-name-format";

const noBooksTitle = "Connect a phone to see its contacts.";
const selectBookTitle = "Select a contact book first.";
const closeDetailTitle = "Close the contact detail first.";

export function UnsavedChangesBanner({ busy, onKeepEditing, onDiscard }: { busy: boolean; onKeepEditing(): void; onDiscard(): void }) {
  return (
    <p id="contacts-unsaved-changes" role="status" data-banner-state="unsaved-changes">
      You have unsaved changes.
      <button type="button" data-action="keep-editing" className="secondary-button" onClick={onKeepEditing}>Keep editing</button>
      <button type="button" data-action="discard-changes" className="secondary-button" onClick={onDiscard} disabled={busy}>Discard</button>
    </p>
  );
}

export function ContactsNoticeBanner({ notice, onDismiss }: { notice: ReactNode; onDismiss(): void }) {
  return (
    <p id="contacts-notice" role="status" data-banner-state="notice">
      {notice}
      <button aria-label="Dismiss" onClick={onDismiss}>
        <X size={12} />
      </button>
    </p>
  );
}

export function ContactsErrorBanner({ message, onDismiss }: { message: string; onDismiss(): void }) {
  return <p id="contacts-error" role={message === UPDATE_ERROR ? "status" : "alert"} data-banner-state={message === UPDATE_ERROR ? "warning" : "error"}>{message}<button aria-label="Dismiss" onClick={onDismiss}><X size={12} /></button></p>;
}

export function ContactsTargetError({ message }: { message: string }) {
  return <p id="contacts-target-error" role="status" data-target-state="error">{message}</p>;
}

export function ContactsTargetLoading({ onCancel }: { onCancel(): void }) {
  return (
    <p id="contacts-target-status" role="status" data-target-state="loading">
      Finding requested contact… <button type="button" className="secondary-button" onClick={onCancel}>Cancel</button>
    </p>
  );
}

export function ContactsSortMenu({ menuRef, position, sort, nameFormat, onKeyDown, onSelectSort, onSelectNameFormat }: {
  menuRef: RefObject<HTMLDivElement | null>;
  position?: CSSProperties;
  sort: ContactSort;
  nameFormat: ContactNameFormat;
  onKeyDown(event: KeyboardEvent<HTMLDivElement>): void;
  onSelectSort(next: ContactSort): void;
  onSelectNameFormat(next: ContactNameFormat): void;
}) {
  return (
    <div ref={menuRef} id="contacts-sort-menu" role="menu" aria-label="Sort contacts" style={position} onKeyDown={onKeyDown}>
      <div role="group" aria-label="Sort by"><div role="presentation" className="contacts-sort-heading">Sort by</div>{(["family", "given"] as const).map(key => <button id={`contacts-sort-key-${key}`} type="button" role="menuitemradio" aria-checked={sort.key === key} key={key} onClick={() => onSelectSort({ ...sort, key })}><span className="contacts-sort-check" aria-hidden="true">{sort.key === key && <Check size={14} aria-hidden />}</span><span className="contacts-sort-label">{key === "family" ? "Last name" : "First name"}</span></button>)}</div>
      <div role="group" aria-label="Order"><div role="presentation" className="contacts-sort-heading">Order</div>{(["asc", "desc"] as const).map(direction => <button id={`contacts-sort-direction-${direction}`} type="button" role="menuitemradio" aria-checked={sort.direction === direction} key={direction} onClick={() => onSelectSort({ ...sort, direction })}><span className="contacts-sort-check" aria-hidden="true">{sort.direction === direction && <Check size={14} aria-hidden />}</span><span className="contacts-sort-label">{direction === "asc" ? "Ascending" : "Descending"}</span></button>)}</div>
      <div role="group" aria-label="Show names as">
        <div role="presentation" className="contacts-sort-heading">Show names as</div>
        <button id="contacts-name-format-first-last" type="button" role="menuitemradio" aria-checked={nameFormat === "first-last"} onClick={() => onSelectNameFormat("first-last")}><span className="contacts-sort-check" aria-hidden="true">{nameFormat === "first-last" && <Check size={14} aria-hidden />}</span><span className="contacts-sort-label">First Last<small className="contacts-sort-example">Ada Lovelace</small></span></button>
        <button id="contacts-name-format-last-first" type="button" role="menuitemradio" aria-checked={nameFormat === "last-first"} onClick={() => onSelectNameFormat("last-first")}><span className="contacts-sort-check" aria-hidden="true">{nameFormat === "last-first" && <Check size={14} aria-hidden />}</span><span className="contacts-sort-label">Last, First<small className="contacts-sort-example">Lovelace, Ada</small></span></button>
      </div>
    </div>
  );
}

export function ContactsHeaderActions({ sortButtonRef, restoreTriggerRef, newContactTriggerRef, sortOpen, viewLabel, noBooks, hasBook, detailOverlay, editorOpen, syncing, writesPaused, pausedTitle, pausedDescribedBy, syncDescribedBy, syncDisabledReason, onToggleSort, onOpenSort, onOpenRestore, onSync, onCreate }: {
  sortButtonRef: RefObject<HTMLButtonElement | null>;
  restoreTriggerRef: RefObject<HTMLButtonElement | null>;
  newContactTriggerRef: RefObject<HTMLButtonElement | null>;
  sortOpen: boolean;
  viewLabel: string;
  noBooks: boolean;
  hasBook: boolean;
  detailOverlay: boolean;
  editorOpen: boolean;
  syncing: boolean;
  writesPaused: boolean;
  pausedTitle?: string;
  pausedDescribedBy?: string;
  syncDescribedBy?: string;
  syncDisabledReason?: string;
  onToggleSort(): void;
  onOpenSort(): void;
  onOpenRestore(): void;
  onSync(): void;
  onCreate(): void;
}) {
  return (
    <div id="contacts-header-actions" role="toolbar" aria-label="Contact actions">
      <div className="contacts-sort-control">
        <button ref={sortButtonRef} id="contacts-sort-trigger" type="button" data-action="open-sort" aria-label={viewLabel} title={noBooks ? noBooksTitle : "View options"} disabled={noBooks} aria-haspopup="menu" aria-expanded={sortOpen} aria-controls="contacts-sort-menu" onClick={onToggleSort} onKeyDown={event => { if (event.key === "ArrowDown") { event.preventDefault(); onOpenSort(); } }}><ListFilter size={16} aria-hidden /></button>
      </div>
      <button ref={restoreTriggerRef} id="contacts-restore-trigger" type="button" data-action="open-restore" aria-label="Recently deleted contacts" title={noBooks ? noBooksTitle : !hasBook ? selectBookTitle : detailOverlay || editorOpen ? closeDetailTitle : "Recently deleted"} disabled={!hasBook || detailOverlay || editorOpen} onClick={onOpenRestore}><Clock size={16} aria-hidden /></button>
      <button id="contacts-sync-now" type="button" aria-label={syncing ? "Requesting…" : "Sync now"} title={noBooks ? noBooksTitle : pausedTitle ?? syncDisabledReason ?? "Sync now"} aria-busy={syncing} aria-describedby={syncDescribedBy} disabled={!hasBook || writesPaused || Boolean(syncDisabledReason) || syncing} onClick={onSync}><RotateCw className={syncing ? "contacts-sync-icon" : undefined} data-motion={syncing ? "live" : undefined} size={16} aria-hidden /></button>
      <button ref={newContactTriggerRef} type="button" data-action="create-contact" aria-label="New contact" title={noBooks ? noBooksTitle : pausedTitle ?? (hasBook ? "New contact" : selectBookTitle)} aria-describedby={pausedDescribedBy} disabled={!hasBook || writesPaused} onClick={onCreate}><UserPlus size={16} strokeWidth={1.75} aria-hidden /></button>
    </div>
  );
}
