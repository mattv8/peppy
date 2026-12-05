import { afterEach, describe, expect, it, vi } from "vitest";
import { pluginRequestContext, resolvePluginLocale, resolvePluginTheme } from "./requestContext";

const prefersLight = (light: boolean) =>
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === "(prefers-color-scheme: light)" ? light : false, media: query }));

afterEach(() => {
  document.documentElement.className = "";
  document.body.className = "";
  vi.unstubAllGlobals();
});

describe("resolvePluginTheme", () => {
  it("uses the root theme-dark class when present, whatever the media query says", () => {
    prefersLight(true);
    document.documentElement.classList.add("theme-dark");
    expect(resolvePluginTheme()).toBe("dark");
  });

  it("uses the root theme-light class when present", () => {
    prefersLight(false);
    document.documentElement.classList.add("theme-light");
    expect(resolvePluginTheme()).toBe("light");
  });

  it("falls back to prefers-color-scheme when the root has no explicit theme class", () => {
    document.documentElement.classList.add("theme-system");
    prefersLight(true);
    expect(resolvePluginTheme()).toBe("light");
    prefersLight(false);
    expect(resolvePluginTheme()).toBe("dark");
  });
});

describe("resolvePluginLocale", () => {
  it("is navigator.language", () => {
    vi.stubGlobal("navigator", { language: "de-DE" });
    expect(resolvePluginLocale()).toBe("de-DE");
  });
});

describe("pluginRequestContext", () => {
  it("returns the locale and theme the renderer resolves for one call", () => {
    vi.stubGlobal("navigator", { language: "fr-CA" });
    prefersLight(false);
    document.documentElement.classList.add("theme-light");
    expect(pluginRequestContext()).toEqual({ locale: "fr-CA", theme: "light" });
  });
});
