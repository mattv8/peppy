import { useCallback, useLayoutEffect, useRef, useState } from "react";

export type VisibleReactionBadge = { key: string; reactionIds: readonly string[] };

export type SeenBadgeObservation = {
  root: HTMLElement | null;
  obscuredBottom: number | null;
  enabled: boolean;
  /** The caller decides whether the user's attention permits recording. */
  canRecord(): boolean;
  badges: readonly VisibleReactionBadge[];
  prepaintOwnTextBadges?: readonly VisibleReactionBadge[];
  onSeen(reactionIds: readonly string[]): void;
};

const MIN_VISIBLE_RATIO = 0.5;
const SCROLL_SETTLE_MS = 150;

export function ownTextChipKey(targetId: string, emoji: string): string {
  return JSON.stringify(["own-text", targetId, emoji]);
}

export function useSeenBadges(input: SeenBadgeObservation): {
  register: (key: string, node: HTMLElement | null) => void;
  visibleOwnTextReactionIds: ReadonlySet<string>;
} {
  const nodes = useRef(new Map<string, HTMLElement>());
  const delivered = useRef(new Set<string>());
  const decided = useRef(new Set<string>());
  const [visibleOwnTextReactionIds, setVisibleOwnTextReactionIds] = useState<ReadonlySet<string>>(() => new Set());
  const refresh = useRef<() => void>(() => {});
  const register = useCallback((key: string, node: HTMLElement | null) => {
    if (nodes.current.get(key) === node || (!node && !nodes.current.has(key))) return;
    if (node) nodes.current.set(key, node);
    else nodes.current.delete(key);
    refresh.current();
  }, []);

  useLayoutEffect(() => {
    const { root, obscuredBottom, enabled, prepaintOwnTextBadges } = input;
    if (!prepaintOwnTextBadges?.some((badge) => badge.reactionIds.some((id) => !decided.current.has(id)))
      || !root || obscuredBottom === null || !Number.isFinite(obscuredBottom) || obscuredBottom < 0
      || !enabled || document.visibilityState !== "visible" || !input.canRecord()) return;

    let rootRect: DOMRect | undefined;
    const visible = new Set<string>();
    for (const badge of prepaintOwnTextBadges) {
      const pending = badge.reactionIds.filter((id) => !decided.current.has(id));
      if (!pending.length) continue;
      const node = nodes.current.get(badge.key);
      if (!node || !root.contains(node)) continue;
      rootRect ??= root.getBoundingClientRect();
      const rect = node.getBoundingClientRect();
      const width = Math.max(0, Math.min(rect.right, rootRect.right, window.innerWidth) - Math.max(rect.left, rootRect.left, 0));
      const height = Math.max(0, Math.min(rect.bottom, rootRect.bottom - obscuredBottom, window.innerHeight) - Math.max(rect.top, rootRect.top, 0));
      pending.forEach((id) => decided.current.add(id));
      if (rect.width > 0 && rect.height > 0 && width * height >= rect.width * rect.height * MIN_VISIBLE_RATIO) {
        pending.forEach((id) => visible.add(id));
      }
    }
    if (visible.size) setVisibleOwnTextReactionIds((previous) => new Set([...previous, ...visible]));
  });

  // Each committed render is an observation generation, including a caller's
  // transaction-gate release. Never reuse pre-update chip geometry.
  useLayoutEffect(() => {
    let dispose = () => {};
    const reobserve = () => {
      dispose();
      const { root, obscuredBottom, enabled, badges } = input;
      if (!root || obscuredBottom === null || !Number.isFinite(obscuredBottom)
        || obscuredBottom < 0 || !enabled || typeof IntersectionObserver === "undefined") return;

      const represented = new Map<Element, readonly string[]>();
      for (const badge of badges) {
        const node = nodes.current.get(badge.key);
        if (node) represented.set(node, [...badge.reactionIds]);
      }
      let current = true;
      const observer = new IntersectionObserver((entries) => {
        if (!current || document.visibilityState !== "visible" || !input.canRecord()) return;
        const seen = new Set<string>();
        for (const entry of entries) {
          if (!entry.isIntersecting || entry.intersectionRatio < MIN_VISIBLE_RATIO
            || entry.boundingClientRect.width <= 0 || entry.boundingClientRect.height <= 0) continue;
          for (const id of represented.get(entry.target) ?? []) {
            if (!delivered.current.has(id)) seen.add(id);
          }
        }
        if (!seen.size) return;
        seen.forEach((id) => delivered.current.add(id));
        input.onSeen([...seen]);
      }, { root, rootMargin: `0px 0px -${obscuredBottom}px 0px`, threshold: [0, MIN_VISIBLE_RATIO] });
      represented.forEach((_, node) => observer.observe(node));
      dispose = () => {
        current = false;
        represented.forEach((_, node) => observer.unobserve(node));
        observer.disconnect();
      };
    };
    refresh.current = reobserve;
    reobserve();
    let scrollTimer: ReturnType<typeof setTimeout> | undefined;
    const onScroll = () => {
      clearTimeout(scrollTimer);
      scrollTimer = setTimeout(reobserve, SCROLL_SETTLE_MS);
    };
    input.root?.addEventListener("scroll", onScroll, { passive: true });
    window.addEventListener("focus", reobserve);
    window.addEventListener("blur", reobserve);
    document.addEventListener("visibilitychange", reobserve);
    return () => {
      refresh.current = () => {};
      dispose();
      clearTimeout(scrollTimer);
      input.root?.removeEventListener("scroll", onScroll);
      window.removeEventListener("focus", reobserve);
      window.removeEventListener("blur", reobserve);
      document.removeEventListener("visibilitychange", reobserve);
    };
  });

  return { register, visibleOwnTextReactionIds };
}
