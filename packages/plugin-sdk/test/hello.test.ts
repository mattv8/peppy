import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import type { Json, PluginManifest } from "../types/peppy.js";
import { createHarness, HostCallError, PluginHarnessError } from "../src/harness.js";
import { checkPackage } from "../src/package.js";
import { validateManifest } from "../src/validate.js";

const dir = fileURLToPath(new URL("../examples/hello/", import.meta.url));
const manifest = JSON.parse(readFileSync(`${dir}peppy-plugin.json`, "utf8")) as PluginManifest;
const source = readFileSync(`${dir}main.js`, "utf8");

interface HostState {
  conversations: Json[];
  messages: Json[];
  storage: Map<string, Json>;
}

function fakeHost(state: HostState) {
  return (method: string, args: Json): Json => {
    const input = args as { [key: string]: Json };
    switch (method) {
      case "conversations.list":
        return { items: state.conversations };
      case "messages.page":
        return { items: state.messages };
      case "storage.get":
        return { value: state.storage.get(input.key as string) ?? null };
      case "storage.set":
        state.storage.set(input.key as string, input.value as Json);
        return {};
      default:
        throw new HostCallError("not_found", `no fake for ${method}`);
    }
  };
}

function newState(overrides: Partial<HostState> = {}): HostState {
  return {
    conversations: [
      { id: "c1", title: "Alex", unread: 2, group: false },
      { id: "c2", title: "Family", unread: 0, group: true },
    ],
    messages: [{ id: "m1" }, { id: "m2" }],
    storage: new Map(),
    ...overrides,
  };
}

function load(state: HostState = newState()) {
  return createHarness({ manifest, source, host: fakeHost(state) });
}

describe("hello example", () => {
  it("has a valid manifest", () => {
    expect(validateManifest(manifest)).toEqual([]);
  });

  it("registers exactly the manifest's handlers", () => {
    const harness = load();
    expect(harness.registered).toEqual({
      views: ["hello"],
      conversationTabs: ["notes"],
      messageActions: [],
      composerActions: ["greet"],
      settings: true,
    });
  });

  it("renders the view from the conversation list", () => {
    const tree = load().render({ kind: "view", id: "hello" });
    expect(tree.version).toBe(1);
    const list = JSON.stringify(tree);
    expect(list).toContain('"title":"Alex"');
    expect(list).toContain('"actionId":"open-conversation"');
    expect(list).toContain('"trailing":"2"');
  });

  it("shows an empty state when there are no conversations", () => {
    const tree = load(newState({ conversations: [] })).render({ kind: "view", id: "hello" });
    expect(JSON.stringify(tree)).toContain("No conversations");
  });

  it("opens a conversation when its list item is clicked", () => {
    const result = load().action({ kind: "view", id: "hello" }, { type: "click", id: "open-conversation", itemId: "c2" });
    expect(result).toEqual({ kind: "open", conversationId: "c2" });
  });

  it("counts the messages of the open conversation in the tab", () => {
    const tree = load().render({ kind: "conversationTab", id: "notes" }, { conversationId: "c1" });
    expect(JSON.stringify(tree)).toContain('"value":"2"');
  });

  it("shows an empty tab when no conversation is open", () => {
    const tree = load().render({ kind: "conversationTab", id: "notes" });
    expect(JSON.stringify(tree)).toContain("No conversation open");
  });

  it("inserts a greeting with the saved name into the composer", () => {
    const state = newState();
    state.storage.set("name", "Sam");
    const result = load(state).action({ kind: "composerAction", id: "greet" }, { type: "click", id: "greet-hello" }, {
      conversationId: "c1",
    });
    expect(result).toEqual({ kind: "insert", text: "Hello Sam!" });
  });

  it("saves the name from the settings form and confirms", () => {
    const state = newState();
    const harness = load(state);
    const result = harness.action({ kind: "settings", id: "settings" }, {
      type: "submit",
      id: "save-name",
      values: { name: "  Alex  " },
    });
    expect(result).toEqual({ kind: "notice", tone: "info", text: "Saved." });
    expect(state.storage.get("name")).toBe("Alex");
  });

  it("refuses an empty name without saving", () => {
    const state = newState();
    const result = load(state).action({ kind: "settings", id: "settings" }, {
      type: "submit",
      id: "save-name",
      values: { name: "   " },
    });
    expect(result).toEqual({ kind: "notice", tone: "warning", text: "Enter a name first." });
    expect(state.storage.has("name")).toBe(false);
  });

  it("reports a host refusal as a plugin error", () => {
    const harness = createHarness({
      manifest,
      source,
      host: () => {
        throw new HostCallError("permission_denied", "denied");
      },
    });
    expect(() => harness.render({ kind: "view", id: "hello" })).toThrow(PluginHarnessError);
  });
});

/** The file names in a ZIP's central directory. */
function zipEntryNames(zip: Buffer): string[] {
  const END_OF_CENTRAL_DIRECTORY = 0x06054b50;
  let end = zip.length - 22;
  while (end >= 0 && zip.readUInt32LE(end) !== END_OF_CENTRAL_DIRECTORY) {
    end -= 1;
  }
  const count = zip.readUInt16LE(end + 10);
  let offset = zip.readUInt32LE(end + 16);
  const names: string[] = [];
  for (let index = 0; index < count; index += 1) {
    const nameLength = zip.readUInt16LE(offset + 28);
    const extraLength = zip.readUInt16LE(offset + 30);
    const commentLength = zip.readUInt16LE(offset + 32);
    names.push(zip.subarray(offset + 46, offset + 46 + nameLength).toString("utf8"));
    offset += 46 + nameLength + extraLength + commentLength;
  }
  return names;
}

describe("the hello package", () => {
  it("keeps tests out of the plugin folder", () => {
    expect(readdirSync(dir).sort()).toEqual(["main.js", "peppy-plugin.json"]);
  });

  it("packs only peppy-plugin.json, main.js and the declared icon and assets", () => {
    const result = checkPackage(dir);
    expect(result.issues).toEqual([]);
    expect(result.zip).toBeDefined();
    const declared = ["peppy-plugin.json", manifest.main, manifest.icon].filter((name): name is string => name !== undefined);
    expect(zipEntryNames(result.zip as Buffer).sort()).toEqual(declared.sort());
  });
});
