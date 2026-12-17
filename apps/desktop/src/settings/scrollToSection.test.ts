import { afterEach, describe, expect, it, vi } from "vitest";
import { scrollSettingsSection } from "./scrollToSection";

describe("scrollSettingsSection", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  function setupSettingsDom(reducedMotion: boolean) {
    vi.stubGlobal(
      "matchMedia",
      vi.fn((query: string) => ({
        matches: reducedMotion && query === "(prefers-reduced-motion: reduce)",
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      })),
    );

    const content = document.createElement("div");
    content.id = "settings-content";
    const section = document.createElement("section");
    section.id = "settings-account-billing";
    content.append(section);
    document.body.append(content);

    content.scrollTop = 80;
    Object.defineProperty(content, "clientTop", { configurable: true, value: 2 });
    vi.spyOn(content, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 120, 500, 400));
    vi.spyOn(section, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 820, 500, 160));
    section.style.scrollMarginTop = "8px";

    const scrollContent = vi.fn();
    const scrollIntoView = vi.fn();
    const scrollWindow = vi.spyOn(window, "scrollTo").mockImplementation(() => {});
    content.scrollTo = scrollContent;
    section.scrollIntoView = scrollIntoView;

    return { content, section, scrollContent, scrollIntoView, scrollWindow };
  }

  it.each([false, true])(
    "scrolls #settings-content for a string ID target with exact arithmetic (reduced motion: %s)",
    (reducedMotion) => {
      const { content, scrollContent, scrollIntoView, scrollWindow } = setupSettingsDom(reducedMotion);

      scrollSettingsSection("settings-account-billing");

      // 80 + 820 - 120 - 2 - 8 = 770
      expect(scrollContent).toHaveBeenCalledTimes(1);
      expect(scrollContent).toHaveBeenCalledWith({
        top: 770,
        behavior: reducedMotion ? "instant" : "smooth",
      });
      expect(scrollContent.mock.contexts[0]).toBe(content);
      expect(scrollIntoView).not.toHaveBeenCalled();
      expect(scrollWindow).not.toHaveBeenCalled();
    },
  );

  it.each([false, true])(
    "scrolls #settings-content for an Element target with exact arithmetic (reduced motion: %s)",
    (reducedMotion) => {
      const { content, section, scrollContent, scrollIntoView, scrollWindow } = setupSettingsDom(reducedMotion);
      section.style.scrollMarginTop = "12px";
      content.scrollTop = 100;

      scrollSettingsSection(section);

      // 100 + 820 - 120 - 2 - 12 = 786
      expect(scrollContent).toHaveBeenCalledTimes(1);
      expect(scrollContent).toHaveBeenCalledWith({
        top: 786,
        behavior: reducedMotion ? "instant" : "smooth",
      });
      expect(scrollContent.mock.contexts[0]).toBe(content);
      expect(scrollIntoView).not.toHaveBeenCalled();
      expect(scrollWindow).not.toHaveBeenCalled();
    },
  );

  it("defaults scrollMarginTop to 0 and behavior to smooth when matchMedia is absent", () => {
    const content = document.createElement("div");
    content.id = "settings-content";
    const section = document.createElement("section");
    section.id = "settings-devices";
    content.append(section);
    document.body.append(content);

    content.scrollTop = 10;
    Object.defineProperty(content, "clientTop", { configurable: true, value: 4 });
    vi.spyOn(content, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 50, 500, 400));
    vi.spyOn(section, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 250, 500, 120));

    const scrollContent = vi.fn();
    const scrollIntoView = vi.fn();
    const scrollWindow = vi.spyOn(window, "scrollTo").mockImplementation(() => {});
    content.scrollTo = scrollContent;
    section.scrollIntoView = scrollIntoView;
    vi.stubGlobal("matchMedia", undefined);

    scrollSettingsSection(section);

    // 10 + 250 - 50 - 4 - 0 = 206
    expect(scrollContent).toHaveBeenCalledWith({ top: 206, behavior: "smooth" });
    expect(scrollIntoView).not.toHaveBeenCalled();
    expect(scrollWindow).not.toHaveBeenCalled();
  });

  it("resolves #settings-content by ID when an Element target is not inside it", () => {
    const content = document.createElement("div");
    content.id = "settings-content";
    const externalSection = document.createElement("section");
    document.body.append(content, externalSection);

    content.scrollTop = 0;
    Object.defineProperty(content, "clientTop", { configurable: true, value: 0 });
    vi.spyOn(content, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 40, 500, 400));
    vi.spyOn(externalSection, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 140, 500, 100));

    const scrollContent = vi.fn();
    const scrollIntoView = vi.fn();
    const scrollWindow = vi.spyOn(window, "scrollTo").mockImplementation(() => {});
    content.scrollTo = scrollContent;
    externalSection.scrollIntoView = scrollIntoView;

    scrollSettingsSection(externalSection);

    expect(scrollContent).toHaveBeenCalledWith({ top: 100, behavior: "smooth" });
    expect(scrollIntoView).not.toHaveBeenCalled();
    expect(scrollWindow).not.toHaveBeenCalled();
  });

  it("no-ops safely when the target section is missing", () => {
    const content = document.createElement("div");
    content.id = "settings-content";
    document.body.append(content);
    const scrollContent = vi.fn();
    const scrollWindow = vi.spyOn(window, "scrollTo").mockImplementation(() => {});
    content.scrollTo = scrollContent;

    expect(() => scrollSettingsSection("does-not-exist")).not.toThrow();
    expect(scrollContent).not.toHaveBeenCalled();
    expect(scrollWindow).not.toHaveBeenCalled();
  });

  it("no-ops safely when #settings-content is missing", () => {
    const section = document.createElement("section");
    section.id = "settings-server";
    document.body.append(section);
    const scrollIntoView = vi.fn();
    const scrollWindow = vi.spyOn(window, "scrollTo").mockImplementation(() => {});
    section.scrollIntoView = scrollIntoView;

    expect(() => scrollSettingsSection(section)).not.toThrow();
    expect(() => scrollSettingsSection("settings-server")).not.toThrow();
    expect(scrollIntoView).not.toHaveBeenCalled();
    expect(scrollWindow).not.toHaveBeenCalled();
  });
});
