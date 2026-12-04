import { describe, expect, it } from "vitest";
import { settingsSections } from "./settingsSections";

describe("settingsSections", () => {
  it("inserts extra sections before Advanced without disturbing built-in order", () => {
    const sections = settingsSections({
      startupSupported: true,
      showUpdates: true,
      browserHost: false,
      hasAccount: true,
      hasTypingShare: true,
      hasDiagnostics: true,
      extraSections: [{ id: "plugin-example", label: "Example" }],
    });
    expect(sections.map(({ id }) => id)).toEqual([
      "server", "sync", "devices", "notifications", "messages", "theme", "startup",
      "updates", "app-lock", "account-billing", "rcs-features", "plugin-example",
      "advanced", "diagnostics",
    ]);
  });

  it("omits unavailable sections", () => {
    expect(settingsSections({
      startupSupported: false, showUpdates: false, browserHost: true,
      hasAccount: false, hasTypingShare: false, hasDiagnostics: false,
    }).map(({ id }) => id)).toEqual([
      "server", "sync", "devices", "notifications", "messages", "theme", "advanced",
    ]);
  });
});
