import { useEffect, useRef, useState } from "react";
import type { RefObject } from "react";
import type { HistorySearchSnapshot, LocalSearchHit, LocalSearchPage, LocalSearchRequest } from "./bridge-contracts";
import type { CategoryKind, ContactHit } from "./OmniSearchHelpers";
import { appendUnique } from "./OmniSearchHelpers";
import type { OmniContactNumber, OmniSearchScope } from "./OmniSearch";

const SEARCH_DEBOUNCE_MS = 100;
const INDEXING_REFRESH_INTERVAL_MS = 1_000;
const INITIAL_GROUP_LIMIT = 6;
const MAX_CATEGORY_PAGE_LIMIT = 50;

type SearchRef = RefObject<(request: LocalSearchRequest) => Promise<LocalSearchPage>>;
type LoadMoreOptions = {
  category: CategoryKind | null;
  onSearchRef: SearchRef;
  resultsScope: boolean;
  trimmedQuery: string;
};

export function useOmniSearchQuery(refreshKey: number | undefined, historyIndexVersion: HistorySearchSnapshot["indexVersion"] | undefined) {
  const requestSequenceRef = useRef(0);
  const requestPendingRef = useRef(false);
  const pendingRefreshRef = useRef(false);
  const backgroundRefreshRef = useRef(false);
  const backgroundRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const userRequestScheduledRef = useRef(false);
  const lastRequestCompletedAtRef = useRef(0);
  const requestedPrefixRef = useRef(INITIAL_GROUP_LIMIT);
  const rebaseAttemptsRef = useRef(0);
  const refreshKeyRef = useRef(refreshKey);
  const historyIndexVersionRef = useRef(historyIndexVersion);
  const [page, setPage] = useState<LocalSearchPage | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState(false);
  const [retry, setRetry] = useState(0);
  const [refreshEpoch, setRefreshEpoch] = useState(0);

  const clearBackgroundRefresh = () => {
    if (backgroundRefreshTimerRef.current === undefined) return;
    clearTimeout(backgroundRefreshTimerRef.current);
    backgroundRefreshTimerRef.current = undefined;
  };
  const scheduleBackgroundRefresh = () => {
    if (backgroundRefreshTimerRef.current !== undefined) return;
    const elapsed = Date.now() - lastRequestCompletedAtRef.current;
    const delay = Math.max(0, INDEXING_REFRESH_INTERVAL_MS - elapsed);
    backgroundRefreshTimerRef.current = setTimeout(() => {
      backgroundRefreshTimerRef.current = undefined;
      if (requestPendingRef.current || userRequestScheduledRef.current) {
        pendingRefreshRef.current = true;
        return;
      }
      backgroundRefreshRef.current = true;
      setRefreshEpoch((value) => value + 1);
    }, delay);
  };
  const abortQuery = () => {
    requestSequenceRef.current += 1;
    requestPendingRef.current = false;
    pendingRefreshRef.current = false;
    backgroundRefreshRef.current = false;
    userRequestScheduledRef.current = false;
    clearBackgroundRefresh();
  };
  const resetQueryState = () => {
    abortQuery();
    requestedPrefixRef.current = INITIAL_GROUP_LIMIT;
    rebaseAttemptsRef.current = 0;
  };
  const clearQueryResults = () => { setPage(null); setLoading(false); setError(false); };
  const loadMore = ({ category, onSearchRef, resultsScope, trimmedQuery }: LoadMoreOptions) => {
    if (!category || !page?.nextCursor || loading) return;
    clearBackgroundRefresh();
    pendingRefreshRef.current = false;
    const sequence = ++requestSequenceRef.current;
    requestPendingRef.current = true;
    setLoading(true); setError(false);
    let completedPage: LocalSearchPage | undefined;
    void onSearchRef.current({ query: trimmedQuery, kind: category, cursor: page.nextCursor, limit: INITIAL_GROUP_LIMIT }).then((next) => {
      completedPage = next;
      if (sequence !== requestSequenceRef.current || next.query !== trimmedQuery) return;
      const mergedItems = appendUnique(page.items, resultsScope ? next.items.filter((hit) => hit.kind !== "contact") : next.items);
      requestedPrefixRef.current = Math.max(requestedPrefixRef.current, mergedItems.length);
      setPage({ ...next, items: mergedItems });
      if (next.indexState === "ready") {
        pendingRefreshRef.current = false;
        clearBackgroundRefresh();
      }
    }).catch((failure: unknown) => {
      const code = typeof failure === "object" && failure !== null && "code" in failure ? failure.code : undefined;
      if (sequence !== requestSequenceRef.current) return;
      if (code === "invalid-request" && rebaseAttemptsRef.current === 0) {
        rebaseAttemptsRef.current += 1;
        requestedPrefixRef.current = page.items.length + INITIAL_GROUP_LIMIT;
        pendingRefreshRef.current = false;
        setRefreshEpoch((value) => value + 1);
        return;
      }
      setError(true);
    }).finally(() => {
      if (sequence !== requestSequenceRef.current) return;
      requestPendingRef.current = false;
      lastRequestCompletedAtRef.current = Date.now();
      setLoading(false);
      const refreshRequested = pendingRefreshRef.current;
      pendingRefreshRef.current = false;
      if (refreshRequested && completedPage?.indexState === "indexing") scheduleBackgroundRefresh();
    });
  };
  return { page, loading, error, retry, setRetry, refreshEpoch, requestSequenceRef, requestPendingRef, pendingRefreshRef, backgroundRefreshRef, userRequestScheduledRef, lastRequestCompletedAtRef, requestedPrefixRef, rebaseAttemptsRef, refreshKeyRef, historyIndexVersionRef, setPage, setLoading, setError, clearBackgroundRefresh, scheduleBackgroundRefresh, abortQuery, resetQueryState, clearQueryResults, loadMore };
}

type QueryEffectsOptions = {
  query: ReturnType<typeof useOmniSearchQuery>;
  onSearchRef: SearchRef;
  open: boolean;
  disabled: boolean;
  composing: boolean;
  trimmedQuery: string;
  category: CategoryKind | null;
  filterScope: OmniSearchScope | undefined;
  resultsScope: boolean;
  scope: OmniSearchScope | undefined;
  refreshKey: number | undefined;
  historyEnabled: boolean;
  historySearch: HistorySearchSnapshot | undefined;
  chooserRef: RefObject<OmniContactNumber[] | null>;
  pendingHistoryIndexRefreshRef: RefObject<boolean>;
  reset(): void;
  onPageSettled(page: LocalSearchPage): void;
  candidate: string | null;
  queryRevision: number;
  retryAddress: string | null;
  retryContact: ContactHit | null;
  sessionKey: string;
  supportsContactActions: boolean;
};

export function useOmniSearchQueryEffects({ query, onSearchRef, open, disabled, composing, trimmedQuery, category, filterScope, resultsScope, scope, refreshKey, historyEnabled, historySearch, chooserRef, pendingHistoryIndexRefreshRef, reset, onPageSettled, candidate, queryRevision, retryAddress, retryContact, sessionKey, supportsContactActions }: QueryEffectsOptions) {
  const { page, retry, refreshEpoch, requestSequenceRef, requestPendingRef, pendingRefreshRef, backgroundRefreshRef, userRequestScheduledRef, lastRequestCompletedAtRef, requestedPrefixRef, rebaseAttemptsRef, refreshKeyRef, historyIndexVersionRef, setPage, setLoading, setError, clearBackgroundRefresh, scheduleBackgroundRefresh } = query;
  useEffect(() => {
    if (filterScope || !open || disabled || composing || !trimmedQuery) { reset(); return; }
    const sequence = ++requestSequenceRef.current;
    const backgroundRefresh = backgroundRefreshRef.current;
    backgroundRefreshRef.current = false;
    const startRequest = () => {
      userRequestScheduledRef.current = false;
      if (sequence !== requestSequenceRef.current) return;
      requestPendingRef.current = true;
      if (!backgroundRefresh) { setLoading(true); setError(false); }
      let completedPage: LocalSearchPage | undefined;
      const loadPrefix = async () => {
        const requestedPrefix = category ? requestedPrefixRef.current : INITIAL_GROUP_LIMIT;
        let remaining = requestedPrefix;
        let cursor: string | undefined;
        let prefix: LocalSearchHit[] = [];
        let next: LocalSearchPage;
        do {
          next = await onSearchRef.current({ query: trimmedQuery, kind: category ?? "all", cursor, limit: Math.min(MAX_CATEGORY_PAGE_LIMIT, remaining) });
          if (sequence !== requestSequenceRef.current || next.query !== trimmedQuery) return;
          prefix = appendUnique(prefix, next.items);
          remaining -= next.items.length;
          cursor = next.nextCursor;
        } while (category && requestedPrefix > MAX_CATEGORY_PAGE_LIMIT && remaining > 0 && cursor);
        if (sequence !== requestSequenceRef.current) return;
        const received = category ? { ...next!, items: prefix } : next!;
        const merged = resultsScope ? { ...received, items: received.items.filter((hit) => hit.kind !== "contact"), hasMore: { ...received.hasMore, contact: false } } : received;
        completedPage = merged;
        rebaseAttemptsRef.current = 0;
        setPage(merged);
        if (merged.indexState === "ready" && !pendingHistoryIndexRefreshRef.current) {
          pendingRefreshRef.current = false;
          clearBackgroundRefresh();
        }
        if (chooserRef.current) return;
        onPageSettled(merged);
      };
      void loadPrefix().catch(() => {
        if (!backgroundRefresh && sequence === requestSequenceRef.current) setError(true);
      }).finally(() => {
        if (sequence !== requestSequenceRef.current) return;
        requestPendingRef.current = false;
        lastRequestCompletedAtRef.current = Date.now();
        if (!backgroundRefresh) setLoading(false);
        const refreshRequested = pendingRefreshRef.current;
        pendingRefreshRef.current = false;
        if (refreshRequested && (completedPage?.indexState === "indexing" || pendingHistoryIndexRefreshRef.current)) {
          pendingHistoryIndexRefreshRef.current = false;
          scheduleBackgroundRefresh();
        }
      });
    };
    if (backgroundRefresh) {
      startRequest();
      return;
    }
    clearBackgroundRefresh();
    userRequestScheduledRef.current = true;
    const timer = setTimeout(startRequest, SEARCH_DEBOUNCE_MS);
    return () => {
      clearTimeout(timer);
      userRequestScheduledRef.current = false;
    };
  }, [candidate, category, composing, disabled, open, queryRevision, refreshEpoch, retry, retryAddress, retryContact, scope, sessionKey, supportsContactActions, trimmedQuery]);

  useEffect(() => {
    const refreshChanged = refreshKeyRef.current !== refreshKey;
    refreshKeyRef.current = refreshKey;
    const indexVersionChanged = historyEnabled && historyIndexVersionRef.current !== historySearch?.indexVersion;
    historyIndexVersionRef.current = historySearch?.indexVersion;
    if (!refreshChanged && !indexVersionChanged) return;
    if (filterScope || !open || disabled || composing || !trimmedQuery) return;
    if (indexVersionChanged) {
      if (requestPendingRef.current) {
        pendingHistoryIndexRefreshRef.current = true;
        pendingRefreshRef.current = true;
        return;
      }
      if (category && page) requestedPrefixRef.current = Math.max(requestedPrefixRef.current, page.items.length);
      scheduleBackgroundRefresh();
      return;
    }
    if (page?.indexState === "ready") {
      pendingRefreshRef.current = false;
      clearBackgroundRefresh();
      return;
    }
    if (requestPendingRef.current) {
      pendingRefreshRef.current = true;
      return;
    }
    if (page?.indexState !== "indexing") return;
    if (category) requestedPrefixRef.current = Math.max(requestedPrefixRef.current, page.items.length);
    scheduleBackgroundRefresh();
  }, [composing, disabled, historyEnabled, historySearch?.indexVersion, open, page, refreshKey, scope, trimmedQuery]);
}
