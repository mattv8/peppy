import type { ChangeEvent, CSSProperties, KeyboardEvent } from "react";
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ArrowRight, MessageSquarePlus, X } from "lucide-react";
import type { HistorySearchSnapshot, LocalSearchHit, LocalSearchPage, LocalSearchRequest } from "./bridge-contracts";
import { formatPhoneNumber, normalizePhoneNumber } from "./phone";
import type { CategoryKind, ContactHit, HistoryIntent, OmniNotificationHit, SearchAction, SelectableItem } from "./OmniSearchHelpers";
import { addressId, categories, categoryLabel, contactAccessibleName, contactDisplayTitle, contactRow, historyActionCopy, historyPresentation, hitKey, selectableItems, selectableKey, subtitle } from "./OmniSearchHelpers";
import { ContactHitCopy, NotificationHitContent } from "./OmniSearchRows";
import { useContactStartFlow } from "./useContactStartFlow";
import { useOmniSearchQuery, useOmniSearchQueryEffects } from "./useOmniSearchQuery";

export type { HistoryIntent, HistoryPresentation, OmniNotificationHit, OmniTextSegment } from "./OmniSearchHelpers";
export { historyPresentation } from "./OmniSearchHelpers";

export type OmniContactNumber = { address: string; display: string; label?: string };
export type OmniConversationStartOutcome = boolean | "deferred";

export type OmniSearchScope = {
  label: string;
  placeholder: string;
  onExit(): void;
} & ({ mode?: "filter"; query: string; onQueryChange(query: string): void } | { mode: "results" });

export type OmniNotificationResults = {
  search(query: string): { hits: OmniNotificationHit[]; total: number };
  onActivate(key: string): void;
  onShowAll(query: string): void;
};

export type OmniSearchProps = {
  onSearch(request: LocalSearchRequest): Promise<LocalSearchPage>;
  onActivate(hit: LocalSearchHit): void;
  sessionKey: string;
  disabled?: boolean;
  keyboardShortcut?: boolean;
  refreshKey?: number;
  resolveContactNumbers?: (hit: ContactHit, signal: AbortSignal) => Promise<OmniContactNumber[]>;
  onStartConversation?: (address: string, signal: AbortSignal) => Promise<OmniConversationStartOutcome>;
  historySearch?: HistorySearchSnapshot;
  onSearchFurtherBack?: () => Promise<void>;
  onCancelHistorySearch?: () => Promise<void>;
  onOpenChange?: (open: boolean) => void;
  scope?: OmniSearchScope;
  notificationResults?: OmniNotificationResults;
  showContactBook?: boolean;
};

export function OmniSearch({ onSearch, onActivate, sessionKey, disabled = false, keyboardShortcut = true, refreshKey, resolveContactNumbers, onStartConversation, historySearch, onSearchFurtherBack, onCancelHistorySearch, onOpenChange, scope, notificationResults, showContactBook = false }: OmniSearchProps) {
  const inputRef = useRef<HTMLInputElement>(null);
  const rootRef = useRef<HTMLElement>(null);
  const openerRef = useRef<HTMLElement | null>(null);
  const onSearchRef = useRef(onSearch);
  const onActivateRef = useRef(onActivate);
  const onOpenChangeRef = useRef(onOpenChange);
  const reportedOpenRef = useRef(false);
  const historyIntentRef = useRef<HistoryIntent | null>(null);
  const historyActionPendingRef = useRef(false);
  const historyActionSequenceRef = useRef(0);
  const pendingHistoryIndexRefreshRef = useRef(false);
  const selectedItemKeyRef = useRef<string | undefined>(undefined);
  const compositionRef = useRef(false);
  const filterScope = scope?.mode !== "results" ? scope : undefined;
  const resultsScope = scope?.mode === "results";
  const wasScopedRef = useRef(Boolean(scope));
  const wasResultsScopeRef = useRef(resultsScope);
  const lastScopedQueryRef = useRef(filterScope?.query ?? "");
  onSearchRef.current = onSearch;
  onActivateRef.current = onActivate;
  onOpenChangeRef.current = onOpenChange;
  if (filterScope) lastScopedQueryRef.current = filterScope.query;
  const componentId = useId();
  const listId = `omni-search-results-${componentId}`;
  const [query, setQuery] = useState("");
  const search = useOmniSearchQuery(refreshKey, historySearch?.indexVersion);
  const { page, loading, error, setRetry, abortQuery, resetQueryState, clearQueryResults, loadMore } = search;
  const [category, setCategory] = useState<CategoryKind | null>(null);
  const [queryRevision, setQueryRevision] = useState(0);
  const [activeIndex, setActiveIndex] = useState(0);
  const [open, setOpen] = useState(false);
  const [composing, setComposing] = useState(false);
  const [popoverStyle, setPopoverStyle] = useState<CSSProperties>();
  const { chooser, chooserRef, chooserContact, recipientPending, recipientError, retryAddress, retryContact, abortPendingStart, abortCleanup, cancelPendingStart, clearChooser, resetContactFlow, resetRecipientPending, startConversation, startContactConversation } = useContactStartFlow({
    resolveContactNumbers, onStartConversation,
    onConversationStarted: () => { setQuery(""); setCategory(null); close(); },
    onChooserOpened: () => setActiveIndex(0),
  });
  const [historyActionPending, setHistoryActionPending] = useState(false);
  const [startFailed, setStartFailed] = useState(false);
  const [failedNotificationIcons, setFailedNotificationIcons] = useState<ReadonlySet<string>>(() => new Set());
  const searchQuery = filterScope ? filterScope.query : query;
  const trimmedQuery = searchQuery.trim();
  const notificationSearch = useMemo(
    () => !scope && notificationResults && category === null && trimmedQuery && !disabled && !composing && !chooser
      ? notificationResults.search(trimmedQuery)
      : null,
    [category, chooser, composing, disabled, notificationResults, scope, trimmedQuery],
  );
  const resultsRef = useRef<HTMLDivElement>(null);
  const notificationSearchRef = useRef(notificationSearch);
  notificationSearchRef.current = notificationSearch;
  const candidate = onStartConversation ? normalizePhoneNumber(trimmedQuery) : null;
  const supportsContactActions = Boolean(resolveContactNumbers && onStartConversation);
  const historyEnabled = Boolean(historySearch && onSearchFurtherBack);
  const history = historyEnabled && historySearch && page && !chooser && trimmedQuery && !composing && !error
    ? historyPresentation({
      snapshot: historySearch,
      indexing: page.indexState === "indexing",
      hasMatches: page.items.length > 0,
      queryCurrent: page.query === trimmedQuery,
      hasCancel: Boolean(onCancelHistorySearch),
      startFailed,
    })
    : null;
  historyIntentRef.current = history?.intent ?? null;

  const reset = () => {
    abortPendingStart();
    resetQueryState();
    historyActionSequenceRef.current += 1;
    historyActionPendingRef.current = false;
    pendingHistoryIndexRefreshRef.current = false;
    resetRecipientPending();
    clearQueryResults(); setActiveIndex(0); resetContactFlow(); setHistoryActionPending(false); setStartFailed(false);
  };
  useEffect(() => () => {
    abortCleanup();
    abortQuery();
  }, []);
  useEffect(() => {
    reset(); setCategory(null); openerRef.current = null;
    if (!filterScope) { setQuery(""); setOpen(false); }
  }, [disabled, sessionKey]);

  useEffect(() => {
    const wasScoped = wasScopedRef.current;
    const wasResultsScope = wasResultsScopeRef.current;
    wasScopedRef.current = Boolean(scope);
    wasResultsScopeRef.current = resultsScope;
    if (scope) {
      reset();
      setCategory(null);
      setOpen(false);
      if (resultsScope && !wasResultsScope) setQuery("");
      return;
    }
    if (wasResultsScope) setCategory(null);
    if (wasScoped && document.activeElement === inputRef.current) {
      if (!wasResultsScope) setQuery(lastScopedQueryRef.current);
      setQueryRevision((value) => value + 1);
      setOpen(true);
    }
    else if (wasScoped && !wasResultsScope) setQuery("");
  }, [Boolean(scope), resultsScope]);

  useEffect(() => {
    setStartFailed(false);
  }, [historySearch?.progressVersion]);

  useEffect(() => {
    if (reportedOpenRef.current === open) return;
    reportedOpenRef.current = open;
    onOpenChangeRef.current?.(open);
  }, [open]);

  useOmniSearchQueryEffects({
    query: search, onSearchRef, open, disabled, composing, trimmedQuery, category, filterScope, resultsScope, scope, refreshKey, historyEnabled, historySearch, chooserRef, pendingHistoryIndexRefreshRef, reset,
    candidate, queryRevision, retryAddress, retryContact, sessionKey, supportsContactActions,
    onPageSettled: (merged) => {
      const selectedItemKey = page ? selectedItemKeyRef.current : undefined;
      const selectedIndex = selectedItemKey
        ? selectableItems(merged, category, false, candidate, supportsContactActions, Boolean(retryAddress), Boolean(retryContact), historyIntentRef.current, notificationSearchRef.current).findIndex((item) => selectableKey(item) === selectedItemKey)
        : -1;
      setActiveIndex(selectedIndex < 0 ? 0 : selectedIndex);
    },
  });

  useEffect(() => {
    if (!keyboardShortcut || disabled) return;
    const shortcut = (event: globalThis.KeyboardEvent) => {
      if (event.defaultPrevented || event.altKey || event.shiftKey || !(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== "k") return;
      const target = event.target instanceof HTMLElement ? event.target : null;
      if (target?.closest("[role=dialog], input[type=password], input[autocomplete=current-password], input[autocomplete=new-password], [data-secure-input]")) return;
      event.preventDefault();
      const activeElement = document.activeElement;
      if (activeElement instanceof HTMLElement && activeElement !== inputRef.current) openerRef.current = activeElement;
      inputRef.current?.focus(); inputRef.current?.select(); if (!filterScope) setOpen(true);
    };
    document.addEventListener("keydown", shortcut);
    return () => document.removeEventListener("keydown", shortcut);
  }, [disabled, keyboardShortcut, scope]);

  useEffect(() => {
    if (!open) return;
    const closeOutside = (event: globalThis.PointerEvent) => {
      if (event.target instanceof Node && !rootRef.current?.contains(event.target)) close();
    };
    document.addEventListener("pointerdown", closeOutside);
    return () => document.removeEventListener("pointerdown", closeOutside);
  }, [open]);

  useLayoutEffect(() => {
    if (!open || !inputRef.current) return;
    const updatePopoverPosition = () => {
      const rect = inputRef.current?.getBoundingClientRect();
      if (!rect) return;
      const width = Math.min(520, Math.max(0, window.innerWidth - 16));
      const candidate = rect.left + rect.width / 2 - width / 2;
      const left = Math.min(Math.max(candidate, 8), Math.max(8, window.innerWidth - width - 8));
      const next = { left, top: rect.bottom + 4, width };
      setPopoverStyle((current) => current?.left === next.left && current.top === next.top && current.width === next.width ? current : next);
    };
    updatePopoverPosition();
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(updatePopoverPosition);
    observer?.observe(inputRef.current);
    window.addEventListener("resize", updatePopoverPosition);
    window.addEventListener("scroll", updatePopoverPosition, true);
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", updatePopoverPosition);
      window.removeEventListener("scroll", updatePopoverPosition, true);
    };
  }, [open]);

  const items = chooser
    ? [...chooser.map((number) => ({ kind: "candidate" as const, address: number.address })), { kind: "action" as const, action: { kind: "return-chooser" as const } }, ...(retryAddress ? [{ kind: "action" as const, action: { kind: "retry-start" as const } }] : [])]
    : selectableItems(page, category, error, candidate, supportsContactActions, Boolean(retryAddress), Boolean(retryContact), history?.intent ?? null, notificationSearch);
  selectedItemKeyRef.current = items[activeIndex] ? selectableKey(items[activeIndex]) : undefined;

  useLayoutEffect(() => {
    if (activeIndex >= items.length) setActiveIndex(Math.max(0, items.length - 1));
  }, [activeIndex, items.length]);

  // A new scope or query starts its results at the top; active-option changes never reach this effect.
  useLayoutEffect(() => {
    if (resultsRef.current) resultsRef.current.scrollTop = 0;
  }, [Boolean(scope), resultsScope, trimmedQuery]);

  const close = (restoreFocus = false) => {
    reset();
    setOpen(false);
    if (restoreFocus) openerRef.current?.focus();
    openerRef.current = null;
  };
  const returnToSearchResults = () => {
    const originKey = chooserContact && hitKey(chooserContact);
    const searchItems = selectableItems(page, category, error, candidate, supportsContactActions, Boolean(retryAddress), Boolean(retryContact), history?.intent ?? null, notificationSearch);
    clearChooser();
    setActiveIndex(originKey ? Math.max(0, searchItems.findIndex((item) => item.kind === "contact-action" && hitKey(item.hit) === originKey)) : 0);
  };
  const activateAction = (action: SearchAction) => {
    if (action.kind === "history") {
      if (historyActionPendingRef.current) return;
      const callback = action.intent === "cancel" ? onCancelHistorySearch : onSearchFurtherBack;
      if (!callback) return;
      const sequence = ++historyActionSequenceRef.current;
      if (action.intent !== "cancel") setStartFailed(false);
      historyActionPendingRef.current = true;
      setHistoryActionPending(true);
      void Promise.resolve().then(callback).catch(() => {
        if (sequence === historyActionSequenceRef.current && action.intent !== "cancel") setStartFailed(true);
      }).finally(() => {
        if (sequence !== historyActionSequenceRef.current) return;
        historyActionPendingRef.current = false;
        setHistoryActionPending(false);
      });
      return;
    }
    if (action.kind === "return-chooser") { returnToSearchResults(); return; }
    if (action.kind === "retry-start") { if (retryAddress) startConversation(retryAddress); return; }
    if (action.kind === "retry-contact") { if (retryContact) startContactConversation(retryContact); return; }
    if (action.kind === "return") { reset(); setCategory(null); return; }
    if (action.kind === "retry") { reset(); setRetry((value) => value + 1); return; }
    if (!category) { reset(); setCategory(action.category); return; }
    loadMore({ category, onSearchRef, resultsScope, trimmedQuery });
  };
  const activate = (item: SelectableItem) => {
    if (item.kind === "notification") {
      close();
      notificationResults?.onActivate(item.hit.key);
      return;
    }
    if (item.kind === "notifications-all") {
      close();
      notificationResults?.onShowAll(trimmedQuery);
      return;
    }
    if (item.kind === "action") { activateAction(item.action); return; }
    if (item.kind === "candidate") { startConversation(item.address); return; }
    if (item.kind === "contact-action") { startContactConversation(item.hit); return; }
    if (page?.query !== trimmedQuery) return;
    onActivateRef.current(item.hit); close();
  };
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229 || compositionRef.current) return;
    if (filterScope) {
      if (event.key === "Escape") {
        if (filterScope.query) filterScope.onQueryChange("");
        else openerRef.current?.focus();
      }
      else if (event.key === "Backspace" && !filterScope.query && event.currentTarget.selectionStart === 0) filterScope.onExit();
      return;
    }
    if (resultsScope && event.key === "Backspace" && !query && event.currentTarget.selectionStart === 0) { scope.onExit(); return; }
    if (!open && (event.key === "Enter" || event.key === "ArrowDown")) { event.preventDefault(); setOpen(true); }
    else if (event.key === "ArrowDown" || event.key === "ArrowUp") { if (!items.length) return; event.preventDefault(); setActiveIndex((value) => Math.max(0, Math.min(items.length - 1, value + (event.key === "ArrowDown" ? 1 : -1)))); }
    else if (open && event.key === "Home") { event.preventDefault(); setActiveIndex(0); }
    else if (open && event.key === "End") { event.preventDefault(); setActiveIndex(Math.max(0, items.length - 1)); }
    else if (open && event.key === "Enter" && items[activeIndex]) { event.preventDefault(); activate(items[activeIndex]); }
    else if (event.key === "Escape") {
      event.preventDefault();
      if (chooser) {
        cancelPendingStart();
        returnToSearchResults();
      }
      else close(true);
    }
    else if (event.key === "Tab") close();
  };
  const clearQuery = () => {
    compositionRef.current = false;
    setComposing(false);
    if (filterScope) {
      filterScope.onQueryChange("");
      inputRef.current?.focus();
      return;
    }
    reset(); setQuery(""); setCategory(null); setOpen(true); inputRef.current?.focus();
  };
  const change = (event: ChangeEvent<HTMLInputElement>) => {
    const nextQuery = Array.from(event.target.value).slice(0, 128).join("");
    if (filterScope) {
      filterScope.onQueryChange(nextQuery);
      return;
    }
    reset(); setCategory(null); setQuery(nextQuery); setQueryRevision((value) => value + 1); setOpen(true);
  };
  // A results scope has no contact hits, so a number candidate row is the only other row it can show.
  const emptyResultsText = resultsScope && candidate && !category ? "No conversations or messages match." : "No matches.";
  const actionId = (action: SearchAction) => action.kind === "more" ? `more-${action.category}` : action.kind === "retry" ? "retry-search" : action.kind === "return" ? "back-all" : action.kind;
  const selectedId = items[activeIndex]?.kind === "hit" ? `${componentId}-${hitKey(items[activeIndex].hit)}`
    : items[activeIndex]?.kind === "contact-action" ? `${componentId}-start-${hitKey(items[activeIndex].hit)}`
      : items[activeIndex]?.kind === "candidate" ? `${componentId}-candidate-${addressId(items[activeIndex].address)}`
        : items[activeIndex]?.kind === "notification" ? `${componentId}-notification-${encodeURIComponent(items[activeIndex].hit.key)}`
          : items[activeIndex]?.kind === "notifications-all" ? `${componentId}-notifications-all`
            : items[activeIndex]?.kind === "action" ? `${componentId}-${actionId(items[activeIndex].action)}` : undefined;

  return <section
    ref={rootRef}
    id="titlebar-search"
    className="omni-search"
    aria-label="Search Peppy"
    onPointerDownCapture={() => {
      if (document.activeElement !== inputRef.current) openerRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    }}
    onBlur={(event) => {
      if (!filterScope && !(event.relatedTarget instanceof Node && rootRef.current?.contains(event.relatedTarget))) close();
    }}
  >
    {scope && <button
      type="button"
      className="omni-search-scope"
      data-omni-scope
      aria-label={`Search everything, not just ${scope.label}`}
      onMouseDown={(event) => event.preventDefault()}
      onClick={() => {
        scope.onExit();
        inputRef.current?.focus();
      }}
    >{scope.label}<X size={12} strokeWidth={1.75} aria-hidden /></button>}
    <input
      ref={inputRef}
      role={filterScope ? "searchbox" : "combobox"}
      aria-label="Search Peppy"
      aria-autocomplete={filterScope ? undefined : "list"}
      aria-expanded={filterScope ? undefined : open}
      aria-controls={filterScope ? undefined : listId}
      aria-activedescendant={filterScope ? undefined : selectedId}
      autoComplete="off"
      autoCorrect="off"
      spellCheck={false}
      disabled={disabled}
      value={searchQuery}
      placeholder={scope?.placeholder ?? (notificationResults ? "Search messages, conversations, contacts, notifications" : "Search messages, conversations, contacts")}
      onChange={change}
      onFocus={(event) => {
        if (event.relatedTarget instanceof HTMLElement && !rootRef.current?.contains(event.relatedTarget)) openerRef.current = event.relatedTarget;
        if (!filterScope) setOpen(true);
      }}
      onCompositionStart={() => {
        compositionRef.current = true;
        setComposing(true);
      }}
      onCompositionEnd={() => {
        compositionRef.current = false;
        setComposing(false);
      }}
      onKeyDown={onKeyDown}
    />
    {(scope || query.length > 0) && <button
      id="omni-search-clear"
      type="button"
      aria-label="Clear search"
      title="Clear search"
      disabled={disabled || searchQuery.length === 0}
      onMouseDown={(event) => event.preventDefault()}
      onClick={clearQuery}
    ><X size={12} strokeWidth={1.75} aria-hidden /></button>}
    {open && !filterScope && <div
      ref={resultsRef}
      className="omni-search-results"
      data-omni-search-results
      style={popoverStyle}
      onMouseDown={(event) => event.preventDefault()}
    >
      {!trimmedQuery && <p className="omni-search-hint">{resultsScope ? "Search locally synced conversations and messages." : notificationResults ? "Search locally synced conversations, messages, contacts, and notifications." : "Search locally synced conversations, messages, and contacts."}</p>}
      {loading && <p>Searching…</p>}
      {recipientPending && <p role="status">Starting conversation…</p>}
      {recipientError && <p role="alert">{recipientError}</p>}
      {!historyEnabled && page?.indexState === "indexing" && <p>Search index is updating; results may be incomplete.</p>}
      {error && <p>Search could not be completed. Choose Retry search.</p>}
      {!historyEnabled && !loading && !error && (!candidate || category || resultsScope) && trimmedQuery && page && !page.items.length && (notificationSearch?.hits.length ?? 0) === 0 && <p>{emptyResultsText}</p>}
      <div
        id={listId}
        role="listbox"
        aria-label={chooserContact ? `Choose a number for ${contactDisplayTitle(chooserContact)}` : "Search results"}
        aria-busy={recipientPending}
      >
        {chooser ? <div
          role="group"
          aria-label={`Choose a number for ${chooserContact ? contactDisplayTitle(chooserContact) : "contact"}`}
          data-omni-number-chooser
        >
          <div role="presentation" className="omni-search-group-label">Choose a number for {chooserContact ? contactDisplayTitle(chooserContact) : "contact"}</div>
          {chooser.map((number) => <div
            key={number.address}
            id={`${componentId}-candidate-${addressId(number.address)}`}
            role="option"
            aria-label={number.label ? `${number.display}, ${number.label}` : number.display}
            aria-selected={selectedId === `${componentId}-candidate-${addressId(number.address)}`}
            data-omni-number-choice
            onClick={() => startConversation(number.address)}
          ><b>{number.display}</b>{number.label && <span>{number.label}</span>}</div>)}
          {items.filter((item) => item.kind === "action").map((item) => item.kind === "action" && <div
            key={actionId(item.action)}
            id={`${componentId}-${actionId(item.action)}`}
            role="option"
            aria-selected={selectedId === `${componentId}-${actionId(item.action)}`}
            data-search-action={item.action.kind}
            onClick={() => activate(item)}
          >{item.action.kind === "return-chooser" ? "Return to search results" : "Retry starting conversation"}</div>)}
        </div> : <>
          {!category && candidate && <div
            id={`${componentId}-candidate-${addressId(candidate)}`}
            role="option"
            aria-selected={selectedId === `${componentId}-candidate-${addressId(candidate)}`}
            data-omni-number-candidate
            title={`Start conversation with ${formatPhoneNumber(candidate)}`}
            onClick={() => startConversation(candidate)}
          ><span><b>Start conversation with {formatPhoneNumber(candidate)}</b><small>{candidate}</small></span><MessageSquarePlus size={16} aria-hidden /></div>}
          {categories.map((kind) => {
            const group = page?.items.filter((hit) => hit.kind === kind) ?? [];
            const more = items.find((item): item is { kind: "action"; action: Extract<SearchAction, { kind: "more" }> } => item.kind === "action" && item.action.kind === "more" && item.action.category === kind);
            if ((!category && !group.length) || (category && category !== kind)) return null;
            return <div
              key={kind}
              role="group"
              aria-label={categoryLabel(kind)}
              data-search-group={kind}
            >
              <div role="presentation" className="omni-search-group-label">{categoryLabel(kind)}</div>
              {group.map((hit) => {
                const row = hit.kind === "contact" ? contactRow(hit, trimmedQuery, showContactBook) : null;
                const contactName = row ? contactAccessibleName(row) : undefined;
                return <div key={hitKey(hit)} className="omni-search-hit-row">
                <div
                  id={`${componentId}-${hitKey(hit)}`}
                  role="option"
                  aria-selected={selectedId === `${componentId}-${hitKey(hit)}`}
                  aria-label={contactName}
                  data-search-hit={hitKey(hit)}
                  data-omni-contact-hit={row ? "" : undefined}
                  onClick={() => activate({ kind: "hit", hit })}
                  title={contactName ?? `${hit.title} — ${subtitle(hit)}`}
                >{row ? <ContactHitCopy row={row} /> : <><b>{hit.title}</b><span>{subtitle(hit)}</span></>}</div>
                {hit.kind === "contact" && resolveContactNumbers && onStartConversation && <div
                  id={`${componentId}-start-${hitKey(hit)}`}
                  role="option"
                  aria-label={`Start conversation with ${contactDisplayTitle(hit)}`}
                  aria-selected={selectedId === `${componentId}-start-${hitKey(hit)}`}
                  data-omni-contact-action
                  title={`Start conversation with ${contactDisplayTitle(hit)}`}
                  onClick={() => startContactConversation(hit)}
                ><MessageSquarePlus size={16} aria-hidden /></div>}
              </div>;
              })}
              {more && <div
                id={`${componentId}-${actionId(more.action)}`}
                role="option"
                aria-selected={selectedId === `${componentId}-${actionId(more.action)}`}
                data-search-action="more"
                onClick={() => activate(more)}
              >Show all {categoryLabel(kind).toLowerCase()}</div>}
            </div>;
          })}
          {notificationSearch && notificationSearch.hits.length > 0 && !category && <div
            role="group"
            aria-label="Notifications"
            data-search-group="notifications"
          >
            <div role="presentation" className="omni-search-group-label">Notifications</div>
            {notificationSearch.hits.slice(0, 3).map((hit) => <div
              key={hit.key}
              id={`${componentId}-notification-${encodeURIComponent(hit.key)}`}
              role="option"
              aria-selected={selectedId === `${componentId}-notification-${encodeURIComponent(hit.key)}`}
              className="omni-search-notification"
              data-omni-notification-hit
              onClick={() => activate({ kind: "notification", hit })}
            >
              <NotificationHitContent hit={hit} iconFailed={failedNotificationIcons.has(hit.key)} onIconError={() => setFailedNotificationIcons((keys) => new Set(keys).add(hit.key))} />
            </div>)}
            <div
              id={`${componentId}-notifications-all`}
              role="option"
              aria-selected={selectedId === `${componentId}-notifications-all`}
              className="omni-search-notifications-all"
              data-omni-notifications-all
              onClick={() => activate({ kind: "notifications-all" })}
            >Show all {notificationSearch.total} in Notifications<ArrowRight size={14} aria-hidden /></div>
          </div>}
          {items.filter((item) => item.kind === "action" && item.action.kind === "return").map((item) => item.kind === "action" && <div
            key={actionId(item.action)}
            id={`${componentId}-${actionId(item.action)}`}
            role="option"
            aria-selected={selectedId === `${componentId}-${actionId(item.action)}`}
            data-search-action={item.action.kind}
            onClick={() => activate(item)}
          >Return to all results</div>)}
          {history && <div
            id="omni-search-history"
            role="group"
            aria-labelledby="omni-search-history-status"
            className="omni-search-history"
            data-omni-history
            data-history-state={history.state}
          >
            <div id="omni-search-history-status" role="presentation" className="omni-search-history-status">{history.status}</div>
            {history.intent && <div
              id={`${componentId}-history`}
              role="option"
              aria-label={historyActionCopy[history.intent].ariaLabel}
              aria-selected={selectedId === `${componentId}-history`}
              aria-disabled={historyActionPending || undefined}
              className="omni-search-history-action"
              data-search-action="history"
              data-history-intent={history.intent}
              onClick={() => activate({ kind: "action", action: { kind: "history", intent: history.intent! } })}
            >{historyActionCopy[history.intent].label}</div>}
          </div>}
          {items.filter((item) => item.kind === "action" && item.action.kind !== "more" && item.action.kind !== "return" && item.action.kind !== "history").map((item) => item.kind === "action" && <div
            key={actionId(item.action)}
            id={`${componentId}-${actionId(item.action)}`}
            role="option"
            aria-selected={selectedId === `${componentId}-${actionId(item.action)}`}
            data-search-action={item.action.kind}
            onClick={() => activate(item)}
          >{item.action.kind === "retry" ? "Retry search" : item.action.kind === "retry-start" ? "Retry starting conversation" : item.action.kind === "retry-contact" ? "Retry contact phone lookup" : "Return to all results"}</div>)}
        </>}
      </div>
    </div>}
    <span className="sr-only" role="status" aria-live="polite">{!loading && trimmedQuery && page ? `${page.items.length} search results` : ""}</span>
    {historyEnabled && open && <span className="sr-only" id="omni-search-history-announcement" role="status" aria-live="polite">{history?.status ?? ""}</span>}
  </section>;
}
