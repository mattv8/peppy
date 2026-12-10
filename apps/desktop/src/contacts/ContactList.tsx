import { memo, useCallback, useEffect, useRef, useState, type FocusEvent, type KeyboardEvent } from "react";
import { ContactAvatar, Loader2, Users, contactSeed, formatPhoneNumber } from "@peppy/desktop-ui";
import type { ContactView } from "../bridge/bridge";
import { editStateLabel } from "./contact-labels";
import { SearchNoMatch } from "../search/SearchNoMatch";
import { formatContactName, type ContactNameFormat } from "./contact-name-format";

const SKELETON_ROWS = 10;
/** PageUp and PageDown move the roving focus this many rows. */
const PAGE_STEP = 10;
/** Starts loading the next page while the sentinel is still this far below the visible list. */
const LOAD_MORE_ROOT_MARGIN = "0px 0px 600px 0px";
const countFormat = new Intl.NumberFormat();
const NO_BOOKS_ANNOUNCEMENT = "No contact books.";

export type ContactListProps = {
  contacts: ContactView[];
  /** The first page of the current list, or the book list, is still loading. */
  loading: boolean;
  loadingMore: boolean;
  loadMoreError: string;
  hasMore: boolean;
  /** The first page failed and no rows are shown: the empty list offers a retry instead of "no contacts". */
  loadFailed: boolean;
  contactCount?: number;
  deviceName?: string;
  /** The selected book's label from `bookLabels`, adding its ID when another book shares the device name. */
  deviceLabel?: string;
  canWrite: boolean;
  /** The local projection is failed or waiting for repair; the empty list says so. */
  emptyFailed: boolean;
  /** No contact book exists at all: the list area explains that instead of showing an empty book. */
  noBooks: boolean;
  nameFormat: ContactNameFormat;
  selectedId?: string;
  /** The search text the rows answer; an empty list under a search says nothing matched. */
  query: string;
  onSelect(contact: ContactView): void;
  onLoadMore(): void;
  onRetryLoadMore(): void;
  onRetryFirstPage(): void;
  onClearQuery(): void;
};

function rowButtons(list: HTMLElement | null): HTMLButtonElement[] {
  return Array.from(list?.querySelectorAll<HTMLButtonElement>("button[data-contact-id]") ?? []);
}

function loadedAnnouncement(loaded: number, total: number): string {
  return `${countFormat.format(loaded)} of ${countFormat.format(Math.max(loaded, total))} contacts loaded.`;
}

function emptyCopy({ emptyFailed, deviceName, canWrite }: Pick<ContactListProps, "emptyFailed" | "deviceName" | "canWrite">): string {
  if (emptyFailed) return "Contacts couldn't be loaded yet.";
  if (!deviceName) return "No contacts in this book.";
  return canWrite ? `No contacts in ${deviceName}. Add one with New contact.` : `No contacts in ${deviceName}.`;
}

/** Shown instead of the list when no contact book exists; styled like the search no-match state, without actions. */
function NoContactBooks() {
  return (
    <div id="contacts-no-books" className="search-no-match" data-empty-reason="no-books">
      <Users size={32} aria-hidden />
      <h2 tabIndex={-1}>No contact books yet</h2>
      <p>Contacts appear here after a phone shares its contacts with Peppy.</p>
    </div>
  );
}

/** The one row that takes Tab: the focused row, else the selected row, else the first row. */
function rovingTabStop(contacts: ContactView[], focusedId: string | undefined, selectedId: string | undefined): string | undefined {
  const isListed = (id: string | undefined) => id !== undefined && contacts.some(contact => contact.id === id);
  if (isListed(focusedId)) return focusedId;
  if (isListed(selectedId)) return selectedId;
  return contacts[0]?.id;
}

/** Row index a navigation key moves to, or `undefined` when the key does not move focus. */
function nextRowIndex(key: string, index: number, last: number): number | undefined {
  switch (key) {
    case "ArrowDown": return Math.min(last, index + 1);
    case "ArrowUp": return Math.max(0, index - 1);
    case "Home": return 0;
    case "End": return last;
    case "PageDown": return Math.min(last, index + PAGE_STEP);
    case "PageUp": return Math.max(0, index - PAGE_STEP);
    default: return undefined;
  }
}

function ContactSkeleton() {
  return (
    <ul id="contacts-skeleton" aria-hidden="true">
      {Array.from({ length: SKELETON_ROWS }, (_, index) => (
        <li key={index} data-contact-skeleton>
          <span className="contacts-skeleton-avatar" />
          <span className="contacts-skeleton-copy">
            <span className="contacts-skeleton-line contacts-skeleton-line-long" />
            <span className="contacts-skeleton-line contacts-skeleton-line-short" />
          </span>
        </li>
      ))}
    </ul>
  );
}

const ContactRow = memo(function ContactRow({ contact, nameFormat, tabStop, selected, onSelect }: {
  contact: ContactView;
  nameFormat: ContactNameFormat;
  tabStop: boolean;
  selected: boolean;
  onSelect(contact: ContactView): void;
}) {
  const name = formatContactName(contact, nameFormat);
  const number = contact.phones[0]?.number;
  const formattedNumber = number ? formatPhoneNumber(number) : "";
  return (
    <li data-contact-row={contact.id}>
      <button
        data-contact-id={contact.id}
        className="contacts-row"
        tabIndex={tabStop ? 0 : -1}
        aria-label={[name, formattedNumber, contact.pendingEditState && editStateLabel(contact.pendingEditState)].filter(Boolean).join(", ")}
        aria-current={selected ? "location" : undefined}
        onClick={() => onSelect(contact)}
      >
        <ContactAvatar
          seed={contactSeed(contact.phones, contact.id)}
          name={contact.displayName}
          photoDataUrl={contact.photoDataUrl}
        />
        <span className="contacts-row-copy">
          <b>{name}</b>
          <small>{formattedNumber}</small>
        </span>
        {contact.pendingEditState && (
          <span className="contacts-row-state-badge" data-state={contact.pendingEditState}>
            <span className="sr-only">{editStateLabel(contact.pendingEditState)}</span>
          </span>
        )}
      </button>
    </li>
  );
});

/**
 * The contact rows of the list column: skeleton while the first page loads, infinite scroll through a sentinel,
 * a single tab stop with roving focus, and the polite announcer for loads the user triggers from the keyboard.
 */
export function ContactList({
  contacts, loading, loadingMore, loadMoreError, hasMore, loadFailed, contactCount, deviceName, deviceLabel, canWrite, emptyFailed, noBooks,
  nameFormat, selectedId, query, onSelect, onLoadMore, onRetryLoadMore, onRetryFirstPage, onClearQuery,
}: ContactListProps) {
  const searchedBook = deviceLabel ?? deviceName ?? "this book";
  const listRef = useRef<HTMLUListElement>(null);
  const onSelectRef = useRef(onSelect);
  onSelectRef.current = onSelect;
  const selectContact = useCallback((contact: ContactView) => onSelectRef.current(contact), []);
  const sentinelRef = useRef<HTMLLIElement>(null);
  const pendingFocusIndex = useRef<number | undefined>(undefined);
  const wasLoading = useRef(loading);
  const [focusedId, setFocusedId] = useState<string>();
  const [announcement, setAnnouncement] = useState("");
  const loadedCount = contacts.length;
  const total = contactCount ?? 0;
  const tabStopId = rovingTabStop(contacts, focusedId, selectedId);

  useEffect(() => {
    if (loading) {
      pendingFocusIndex.current = undefined;
      setAnnouncement("Loading contacts.");
    } else if (wasLoading.current) {
      setAnnouncement(noBooks ? NO_BOOKS_ANNOUNCEMENT : loadedAnnouncement(loadedCount, total));
    }
    wasLoading.current = loading;
  }, [loading, loadedCount, total, noBooks]);

  // A load started from the keyboard moves focus to its first new row once that row exists.
  useEffect(() => {
    const index = pendingFocusIndex.current;
    if (index === undefined || loadedCount <= index) return;
    pendingFocusIndex.current = undefined;
    rowButtons(listRef.current)[index]?.focus();
    setAnnouncement(loadedAnnouncement(loadedCount, total));
  }, [loadedCount, total]);

  // A keyboard load that can no longer deliver rows must not move focus later, when some other load adds them.
  useEffect(() => {
    if (!hasMore || loadMoreError) pendingFocusIndex.current = undefined;
  }, [hasMore, loadMoreError]);

  // Rebuilt after every change to the rows: a refresh swaps them in, and a sentinel still in view then reports again.
  useEffect(() => {
    const sentinel = sentinelRef.current;
    if (!sentinel || typeof IntersectionObserver === "undefined" || !hasMore || loadingMore || loadMoreError) return;
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) onLoadMore();
    }, { root: listRef.current, rootMargin: LOAD_MORE_ROOT_MARGIN });
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [contacts, hasMore, loadingMore, loadMoreError, onLoadMore]);

  const handleKeyDown = (event: KeyboardEvent<HTMLUListElement>) => {
    const rows = rowButtons(listRef.current);
    const index = rows.indexOf(event.target as HTMLButtonElement);
    if (index < 0) return;
    if (event.key === "ArrowDown" && index === rows.length - 1) {
      event.preventDefault();
      if (hasMore && !loadMoreError) {
        pendingFocusIndex.current = rows.length;
        onLoadMore();
      }
      return;
    }
    const next = nextRowIndex(event.key, index, rows.length - 1);
    if (next === undefined) return;
    event.preventDefault();
    rows[next].focus();
  };

  const handleFocus = (event: FocusEvent<HTMLUListElement>) => {
    const id = (event.target as HTMLElement).dataset.contactId;
    if (id) setFocusedId(id);
  };

  const announcer = <p id="contacts-announcer" className="visually-hidden" role="status" aria-live="polite">{announcement}</p>;
  if (noBooks) {
    return (
      <>
        <NoContactBooks />
        {announcer}
      </>
    );
  }

  return (
    <>
      {loading && <ContactSkeleton />}
      <ul
        id="contacts-list"
        ref={listRef}
        tabIndex={-1}
        aria-label={deviceName ? `Contacts in ${deviceName}` : "Contacts"}
        aria-busy={loading}
        onKeyDown={handleKeyDown}
        onFocus={handleFocus}
      >
        {contacts.map(contact => (
          <ContactRow key={contact.id} contact={contact} nameFormat={nameFormat} tabStop={contact.id === tabStopId} selected={selectedId === contact.id} onSelect={selectContact} />
        ))}
        {!loading && contacts.length === 0 && (loadFailed ? (
          <li id="contacts-empty-state" data-empty-reason="load-failed">
            <span>Couldn't load contacts.</span>
            <button type="button" data-action="retry-first-page" onClick={onRetryFirstPage}>Try again</button>
          </li>
        ) : query ? null : (
          <li id="contacts-empty-state" data-empty-reason={emptyFailed ? "failed" : "none"}>
            {emptyCopy({ emptyFailed, deviceName, canWrite })}
          </li>
        ))}
        {loadingMore && (
          <li id="contacts-list-more" data-more-state="loading">
            <Loader2 className="busy-indicator-icon" data-motion="live" size={14} aria-hidden />
            <span>Loading more contacts…</span>
          </li>
        )}
        {loadMoreError && (
          <li id="contacts-list-more" data-more-state="error" role="alert">
            <span>Couldn't load more contacts.</span>
            <button type="button" data-action="retry-load-more" onClick={onRetryLoadMore}>Try again</button>
          </li>
        )}
        <li id="contacts-list-sentinel" ref={sentinelRef} aria-hidden="true" />
      </ul>
      {!loading && contacts.length === 0 && !loadFailed && query && (
        <SearchNoMatch id="contacts-no-match" noun="contacts" query={query} hint={`Searching ${searchedBook} only. Search covers names, phone numbers, email addresses and organizations.`} onClearQuery={onClearQuery} />
      )}
      {announcer}
    </>
  );
}
