import { describe, expect, it } from "vitest";
import { stopReasonText } from "@peppy/desktop-ui/plugin-ui";
import { egressLevel, grantLists, pluginErrorText } from "./pluginDisplay";

describe("stopReasonText", () => {
  it("maps each runtime stop reason to the ux copy", () => {
    expect(stopReasonText("timeout")).toBe("It took too long to respond.");
    expect(stopReasonText("too_many_timeouts")).toBe("It took too long to respond.");
    expect(stopReasonText("memory")).toBe("It used too much memory.");
    expect(stopReasonText("trap")).toBe("It ran into an error.");
    expect(stopReasonText("invalid_output")).toBe("It sent something Peppy can't show.");
    expect(stopReasonText(undefined)).toBe("It ran into an error.");
  });
});

describe("egressLevel", () => {
  const base = { permissions: [], origins: [], contributes: {} };

  it("reports sends when it reads data and can connect", () => {
    expect(egressLevel({ ...base, permissions: ["messages:read:open"], origins: ["https://api.example"] })).toBe("sends");
  });

  it("reports connects when it only connects", () => {
    expect(egressLevel({ ...base, origins: ["https://api.example"] })).toBe("connects");
  });

  it("reports local when it reads but cannot connect, counting message actions as reads", () => {
    expect(egressLevel({ ...base, permissions: ["contacts:read"] })).toBe("local");
    expect(egressLevel({ ...base, contributes: { messageActions: [{ id: "translate", title: "Translate" }] } })).toBe("local");
  });

  it("does not count storage as reading messages", () => {
    expect(egressLevel({ ...base, permissions: ["storage"] })).toBe("none");
  });
});

describe("grantLists", () => {
  it("orders reads, origins and additions and marks only the new ones", () => {
    const lists = grantLists(
      {
        permissions: ["storage", "messages:read:open"],
        origins: ["https://api.notes.example"],
        contributes: { views: [{ id: "inbox", title: "All notes" }], conversationTabs: [{ id: "notes", title: "Notes" }], settings: { title: "Notes" } },
      },
      { permissions: ["messages:read:open"], origins: [], contributions: ["views:inbox"] },
    );
    expect(lists.reads.map(({ key, isNew }) => [key, isNew])).toEqual([["messages:read:open", true], ["storage", false]]);
    expect(lists.origins.map(({ title }) => title)).toEqual(["https://api.notes.example"]);
    expect(lists.adds.map(({ title, isNew }) => [title, isNew])).toEqual([
      ["A tab in conversations: Notes", false],
      ["A view in the navigation: All notes", true],
      ["A section in Settings", false],
    ]);
  });

  it("describes a message action by its first title", () => {
    const lists = grantLists({ permissions: [], origins: [], contributes: { messageActions: [{ id: "a", title: "Translate" }, { id: "b", title: "Copy" }] } });
    expect(lists.reads.map(({ title, detail }) => [title, detail])).toEqual([
      ["A message when you use Translate on it", "Only that one message."],
    ]);
  });
});

describe("pluginErrorText", () => {
  it("maps known bridge codes to host copy and never shows the raw message", () => {
    expect(pluginErrorText(Object.assign(new Error("raw validator text"), { code: "plugin-invalid-package" }), "fallback"))
      .toBe("This isn't a Peppy plugin. Choose a folder or ZIP file with a peppy-plugin.json file in it.");
    expect(pluginErrorText({ code: "plugin-limit", message: "raw" }, "fallback")).toBe("This plugin is too large. Plugins can be up to 20 MB as a ZIP and 40 MB unpacked, with up to 500 files.");
    expect(pluginErrorText({ code: "locked" }, "fallback")).toBe("Unlock Peppy to add plugins.");
  });

  it("uses the fallback for unknown codes and errors without a code", () => {
    expect(pluginErrorText({ code: "plugin-unknown" }, "fallback")).toBe("fallback");
    expect(pluginErrorText(new Error("boom"), "fallback")).toBe("fallback");
  });
});
