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

  it("does not count phone permissions as on-computer reads", () => {
    expect(egressLevel({ ...base, permissions: ["phone:rules"] })).toBe("phone");
    expect(egressLevel({ ...base, permissions: ["phone:rules", "phone:sends"] })).toBe("phone");
    expect(egressLevel({ ...base, permissions: ["storage", "phone:rules"] })).toBe("phone");
    expect(egressLevel({ ...base, permissions: [] })).toBe("none");
  });

  it("reports connects, not sends, when phone permissions plus origins read nothing on this computer", () => {
    expect(egressLevel({ ...base, permissions: ["phone:rules", "phone:sends"], origins: ["https://api.example"] })).toBe("connects");
    expect(egressLevel({ ...base, permissions: ["phone:rules"], origins: ["https://api.example"] })).toBe("connects");
  });

  it("keeps phone permissions from inflating a reading plugin to sends or local", () => {
    expect(egressLevel({ ...base, permissions: ["messages:read:open", "phone:rules"], origins: ["https://api.example"] })).toBe("sends");
    expect(egressLevel({ ...base, permissions: ["messages:read:open", "phone:rules"] })).toBe("local");
  });
});

describe("grantLists phone group", () => {
  const base = { origins: [], contributes: {} };

  it("lists no phone rows without a phone permission", () => {
    expect(grantLists({ ...base, permissions: ["storage"] }).phone).toEqual([]);
  });

  it("lists rules then sends in their own group, and marks a newly added one", () => {
    const source = { ...base, permissions: ["phone:sends", "phone:rules"] as const };
    const phone = grantLists({ ...source, permissions: [...source.permissions] }, { permissions: ["phone:sends"], origins: [], contributions: [] }).phone;
    expect(phone.map(row => row.title)).toEqual(["Organize texts you receive", "Hold or refuse texts you send"]);
    expect(phone.map(row => row.isNew)).toEqual([false, true]);
  });

  it("says what each phone permission lets the plugin do", () => {
    const phone = grantLists({ ...base, permissions: ["phone:rules", "phone:sends"] }).phone;
    expect(phone.map(row => row.detail)).toEqual(["Archive, pin or mark them as read, and see when that happened.", "Hold them for up to 5 hours, or stop them so they're never sent."]);
  });
});

describe("grantLists", () => {
  it("describes restricted conversation kinds and marks network changes", () => {
    const source = { permissions: [], origins: [], contributes: { conversationTabs: [{ id: "info", title: "Chat info", networks: ["whatsapp"] }] } };
    expect(grantLists(source, { permissions: [], origins: [], contributions: ["conversationTabs:info:networks:whatsapp"] }).adds[0])
      .toMatchObject({ title: "A tab in WhatsApp conversations: Chat info", isNew: true });
    source.contributes.conversationTabs[0].networks = ["phone", "whatsapp", "signal"];
    expect(grantLists(source).adds[0].title).toBe("A tab in text, WhatsApp, and Signal conversations: Chat info");
    source.contributes.conversationTabs[0].networks = ["constructor", "text", "google-chat"];
    expect(grantLists(source).adds[0].title).toBe("A tab in Constructor, Text (text), and Google chat conversations: Chat info");
    source.contributes.conversationTabs[0].networks = ["phone", "text"];
    expect(grantLists(source).adds[0].title).toBe("A tab in text and Text (text) conversations: Chat info");
  });
  it("distinguishes unknown network names when normalization loses hyphens", () => {
    const source = { permissions: [], origins: [], contributes: { conversationTabs: [{ id: "info", title: "Info", networks: ["google-chat", "google--chat", "google-chat-"] }] } };
    expect(grantLists(source).adds[0].title).toBe("A tab in Google chat, Google chat (google--chat), and Google chat (google-chat-) conversations: Info");
    source.contributes.conversationTabs[0].networks = ["google-chat"];
    expect(grantLists(source).adds[0].title).toBe("A tab in Google chat conversations: Info");
  });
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
      ["A tab in all conversations: Notes", false],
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
    expect(pluginErrorText({ code: "plugin-limit", message: "raw" }, "fallback")).toBe("This plugin is too large. A plugin ZIP can be up to 128 MB, and the files Peppy uses up to 40 MB, with up to 500 files.");
    expect(pluginErrorText({ code: "locked" }, "fallback")).toBe("Unlock Peppy to add plugins.");
  });

  it("uses the fallback for unknown codes and errors without a code", () => {
    expect(pluginErrorText({ code: "plugin-unknown" }, "fallback")).toBe("fallback");
    expect(pluginErrorText(new Error("boom"), "fallback")).toBe("fallback");
  });

  it.each([
    ["plugin-link-invalid", "This isn't a plugin link. Use https://github.com/owner/repo#plugin."],
    ["plugin-repo-not-found", "Peppy couldn't find this repository. Check the link, and that the repository is public."],
    ["plugin-release-not-found", "This repository has no release of this plugin. Check the name after #."],
    ["plugin-release-asset-missing", "The newest release doesn't include the plugin's ZIP file. Ask the plugin's author to fix the release."],
    ["plugin-release-signature-missing", "This release doesn't provide a usable plugin signature (.sig). Ask the plugin's author to fix the release."],
    ["plugin-checksum-mismatch", "The download didn't match the checksum in the release, so Peppy didn't use it. Try again later, or tell the plugin's author."],
    ["plugin-download-failed", "Couldn't reach GitHub. Check your connection and try again."],
    ["plugin-rate-limited", "GitHub is limiting requests from this network. Try again in an hour."],
    ["plugin-id-mismatch", "The newest release is a different plugin, so Peppy kept the version you have. Tell the plugin's author."],
    ["plugin-version-mismatch", "The newest release's version doesn't match its tag, so Peppy kept the version you have. Tell the plugin's author."],
  ])("maps %s to its exact copy", (code, copy) => {
    expect(pluginErrorText({ code, message: "raw" }, "fallback")).toBe(copy);
  });

  it("uses the link variant only when the context is link", () => {
    const error = { code: "plugin-invalid-package", message: "raw" };
    expect(pluginErrorText(error, "fallback", "link")).toBe("This release isn't a Peppy plugin. It has no peppy-plugin.json file.");
    expect(pluginErrorText(error, "fallback")).toBe("This isn't a Peppy plugin. Choose a folder or ZIP file with a peppy-plugin.json file in it.");
    expect(pluginErrorText({ code: "plugin-limit" }, "fallback", "link")).toBe(pluginErrorText({ code: "plugin-limit" }, "fallback"));
  });

  it("falls back to the plain code for link context when no link variant exists", () => {
    expect(pluginErrorText({ code: "plugin-rate-limited" }, "fallback", "link")).toBe("GitHub is limiting requests from this network. Try again in an hour.");
    expect(pluginErrorText({ code: "plugin-unknown" }, "fallback", "link")).toBe("fallback");
  });
});
