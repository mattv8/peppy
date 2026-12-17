/**
 * Scrolls `#settings-content` to bring `target` into view without calling
 * `scrollIntoView` (which can scroll outer shell containers) or `window.scrollTo`.
 */
export function scrollSettingsSection(target: string | Element): void {
  const section = typeof target === "string" ? document.getElementById(target) : target;
  const content = section?.closest<HTMLElement>("#settings-content") ?? document.getElementById("settings-content");
  if (!content || !section) return;
  const margin = Number.parseFloat(getComputedStyle(section).scrollMarginTop) || 0;
  content.scrollTo?.({
    top: content.scrollTop + section.getBoundingClientRect().top - content.getBoundingClientRect().top - content.clientTop - margin,
    behavior: window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ? "instant" : "smooth",
  });
}
