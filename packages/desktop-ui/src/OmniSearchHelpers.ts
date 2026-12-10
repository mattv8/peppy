import type { HistorySearchSnapshot, HistorySearchState, LocalSearchHit, LocalSearchPage, SearchKind } from "./bridge-contracts";
import { contactSeed } from "./avatar";
import { formatDateTime } from "./datetime";
import { formatPhoneNumber } from "./phone";

export type OmniTextSegment = { text: string; match: boolean };

export type OmniNotificationHit = {
  key: string;
  appName: string;
  sourceName?: string;
  iconPngBase64?: string;
  title: OmniTextSegment[];
  snippet: OmniTextSegment[];
  timeLabel?: string;
  timeTitle?: string;
};

export type ContactHit = Extract<LocalSearchHit, { kind: "contact" }>;

export type ContactRow = {
  title: string;
  seed: string;
  photoDataUrl?: string;
  phone?: string;
  moreCount: number;
  organization?: string;
  book?: string;
  match?: { field: string; snippet: string; segments: OmniTextSegment[] };
};

export type CategoryKind = Exclude<SearchKind, "all">;
export type SearchAction =
  | { kind: "more"; category: CategoryKind }
  | { kind: "retry" }
  | { kind: "return" }
  | { kind: "retry-start" }
  | { kind: "retry-contact" }
  | { kind: "return-chooser" }
  | { kind: "history"; intent: HistoryIntent };
export type SelectableItem =
  | { kind: "hit"; hit: LocalSearchHit }
  | { kind: "contact-action"; hit: ContactHit }
  | { kind: "candidate"; address: string }
  | { kind: "action"; action: SearchAction }
  | { kind: "notification"; hit: OmniNotificationHit }
  | { kind: "notifications-all" };

export const categories: CategoryKind[] = ["conversation", "message", "contact"];

export type HistoryIntent = "search" | "cancel" | "retry";
export type HistoryPresentation = { status: string; intent: HistoryIntent | null; state: HistorySearchState };
export const historyActionCopy: Record<HistoryIntent, { label: string; ariaLabel?: string }> = {
  search: { label: "Search further back" },
  cancel: { label: "Cancel", ariaLabel: "Cancel searching further back" },
  retry: { label: "Retry", ariaLabel: "Retry loading history" },
};
export type HistoryPresentationInput = {
  snapshot: HistorySearchSnapshot;
  indexing: boolean;
  hasMatches: boolean;
  queryCurrent: boolean;
  hasCancel: boolean;
  startFailed: boolean;
};

export function historyPresentation({ snapshot, indexing, hasMatches, queryCurrent, hasCancel, startFailed }: HistoryPresentationInput): HistoryPresentation | null {
  const retry = snapshot.canSearchFurther ? "retry" : null;
  const search = snapshot.canSearchFurther ? "search" : null;
  if (startFailed) return { status: "Couldn't load history", intent: search ? "retry" : null, state: "failed" };
  if (snapshot.state === "catchingUp") return { status: "Loading older history…", intent: hasCancel ? "cancel" : null, state: snapshot.state };
  if (snapshot.state === "waitingForPhone") return { status: "Waiting for phone…", intent: hasCancel ? "cancel" : null, state: snapshot.state };
  if (snapshot.state === "indexing") return { status: "Indexing…", intent: hasCancel ? "cancel" : null, state: snapshot.state };
  if (snapshot.state === "blocked" || snapshot.state === "failed") {
    if (snapshot.reason === "unsupported") return hasMatches || !queryCurrent ? null : { status: "No matches", intent: search, state: snapshot.state };
    if (snapshot.reason === "permission") return { status: "Phone needs permission", intent: retry, state: snapshot.state };
    if (snapshot.reason === "capacity" || snapshot.reason === "needsUnlock") return { status: "History paused", intent: retry, state: snapshot.state };
    if (snapshot.reason === "offline" || snapshot.reason === "timeout") return { status: "Phone offline", intent: retry, state: snapshot.state };
    return { status: "Couldn't load history", intent: retry, state: snapshot.state };
  }
  if (!queryCurrent || hasMatches) return snapshot.state === "idle" && indexing ? { status: "Indexing…", intent: null, state: snapshot.state } : null;
  if (snapshot.state === "partial") return { status: "No matches yet", intent: search, state: snapshot.state };
  if (snapshot.state === "cancelled") return { status: "Search stopped", intent: search, state: snapshot.state };
  if (snapshot.state === "completed") return { status: "No matches found", intent: search, state: snapshot.state };
  if (indexing) return { status: "Indexing…", intent: null, state: snapshot.state };
  return { status: "No matches", intent: search, state: snapshot.state };
}

export function hitKey(hit: LocalSearchHit): string {
  return hit.kind === "conversation" ? `conversation-${hit.conversationId}` : hit.kind === "message" ? `message-${hit.conversationId}-${hit.messageId}` : `contact-${hit.bookId}-${hit.contactId}`;
}

export function categoryLabel(category: CategoryKind): string {
  return category === "conversation" ? "Conversations" : category === "message" ? "Messages" : "Contacts";
}

export function subtitle(hit: LocalSearchHit): string {
  if (hit.kind !== "message") return hit.subtitle;
  const timestamp = formatDateTime(hit.timestamp);
  return timestamp ? `${hit.snippet} · ${timestamp}` : hit.snippet;
}

export function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

export function highlightSegments(text: string, query: string): OmniTextSegment[] {
  if (!query) return [{ text, match: false }];
  return text.split(new RegExp(`(${escapeRegExp(query)})`, "giu"))
    .map((part, index) => ({ text: part, match: index % 2 === 1 }))
    .filter((segment) => segment.text.length > 0);
}

export function moreNumbersText(count: number): string {
  return `and ${count} more ${count === 1 ? "number" : "numbers"}`;
}

function contactPresentationFacts(hit: ContactHit) {
  const organization = hit.organization?.trim() || undefined;
  const firstPhone = hit.phones[0] ? formatPhoneNumber(hit.phones[0]) : undefined;
  const title = hit.title.trim() || organization || firstPhone || "Unnamed contact";
  return { organization, firstPhone, title };
}

export function contactDisplayTitle(hit: ContactHit): string {
  return contactPresentationFacts(hit).title;
}

export function contactRow(hit: ContactHit, query: string, showContactBook: boolean): ContactRow {
  const { organization, firstPhone, title } = contactPresentationFacts(hit);
  const match = hit.matchField ? { field: hit.matchField, snippet: hit.matchSnippet ?? "" } : undefined;
  return {
    title,
    seed: contactSeed(hit.phones.map((number) => ({ number })), hit.contactId),
    photoDataUrl: hit.avatarUrl,
    phone: firstPhone && firstPhone !== title ? firstPhone : undefined,
    moreCount: match ? 0 : Math.max(0, hit.phoneCount - 1),
    organization: !match && organization !== title ? organization : undefined,
    book: showContactBook ? hit.bookLabel : undefined,
    match: match && { ...match, segments: highlightSegments(match.snippet, query) },
  };
}

export function contactAccessibleName(row: ContactRow): string {
  const moreNumbers = row.moreCount > 0 ? moreNumbersText(row.moreCount) : undefined;
  const match = row.match ? `${row.match.field}: ${row.match.snippet}` : undefined;
  return [row.title, row.phone, moreNumbers, match, row.organization, row.book].filter(Boolean).join(", ");
}



export function appendUnique(items: LocalSearchHit[], additions: LocalSearchHit[]): LocalSearchHit[] {
  const seen = new Set(items.map(hitKey));
  return [...items, ...additions.filter((item) => !seen.has(hitKey(item)))];
}

export function selectableKey(item: SelectableItem): string {
  if (item.kind === "hit") return hitKey(item.hit);
  if (item.kind === "contact-action") return `start-${hitKey(item.hit)}`;
  if (item.kind === "candidate") return `candidate-${item.address}`;
  if (item.kind === "notification") return `notification-${encodeURIComponent(item.hit.key)}`;
  if (item.kind === "notifications-all") return "notifications-all";
  return item.action.kind === "more" ? `more-${item.action.category}` : item.action.kind;
}

export function addressId(address: string): string {
  return encodeURIComponent(address);
}

export function selectableItems(page: LocalSearchPage | null, category: CategoryKind | null, error: boolean, candidate: string | null, supportsContactActions: boolean, hasRetryStart: boolean, hasRetryContact: boolean, historyIntent: HistoryIntent | null, notifications: { hits: OmniNotificationHit[]; total: number } | null): SelectableItem[] {
  const items: SelectableItem[] = [];
  if (!category && candidate) items.push({ kind: "candidate", address: candidate });
  if (page) {
    if (category) {
      page.items.forEach((hit) => {
        items.push({ kind: "hit", hit });
        if (supportsContactActions && hit.kind === "contact") items.push({ kind: "contact-action", hit });
      });
      if (page.hasMore[category]) items.push({ kind: "action", action: { kind: "more", category } });
      items.push({ kind: "action", action: { kind: "return" } });
    } else {
      categories.forEach((kind) => {
        page.items.filter((hit) => hit.kind === kind).forEach((hit) => {
          items.push({ kind: "hit", hit });
          if (supportsContactActions && hit.kind === "contact") items.push({ kind: "contact-action", hit });
        });
        if (page.hasMore[kind]) items.push({ kind: "action", action: { kind: "more", category: kind } });
      });
    }
  }
  if (!category && notifications?.hits.length) {
    notifications.hits.slice(0, 3).forEach((hit) => items.push({ kind: "notification", hit }));
    items.push({ kind: "notifications-all" });
  }
  if (historyIntent) items.push({ kind: "action", action: { kind: "history", intent: historyIntent } });
  if (error) items.push({ kind: "action", action: { kind: "retry" } });
  if (hasRetryStart) items.push({ kind: "action", action: { kind: "retry-start" } });
  if (hasRetryContact) items.push({ kind: "action", action: { kind: "retry-contact" } });
  return items;
}
