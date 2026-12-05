import type { PluginActionRequest, PluginSurfaceRequest, Theme } from "@peppy/generated/plugins";

/** Locale and theme are supplied by the renderer on every plugin call (contracts-plugins.md §9). */
export type PluginRequestContext = { locale: string; theme: Theme };

/** A request as callers build it; the store adds the renderer's context. */
export type PluginSurfaceInput = Omit<PluginSurfaceRequest, "locale" | "theme">;
export type PluginActionInput = Omit<PluginActionRequest, "locale" | "theme">;

const LIGHT_QUERY = "(prefers-color-scheme: light)";

/**
 * The app's explicit theme class on the root when present, else the system preference. Without a
 * media query (a host that lacks one) the theme is light.
 */
export function resolvePluginTheme(): Theme {
  const root = document.documentElement;
  if (root.classList.contains("theme-dark")) return "dark";
  if (root.classList.contains("theme-light")) return "light";
  if (typeof window.matchMedia !== "function") return "light";
  return window.matchMedia(LIGHT_QUERY).matches ? "light" : "dark";
}

export function resolvePluginLocale(): string {
  return navigator.language;
}

export function pluginRequestContext(): PluginRequestContext {
  return { locale: resolvePluginLocale(), theme: resolvePluginTheme() };
}
