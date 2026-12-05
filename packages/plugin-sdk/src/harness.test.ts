import { describe, expect, it } from "vitest";
import type { Json, PluginManifest } from "../types/peppy.js";
import { createHarness, HostCallError, PluginHarnessError } from "./harness.js";

const manifest: PluginManifest = {
  id: "dev.example.test",
  name: "Test",
  version: "1.0.0",
  apiVersion: 1,
  main: "main.js",
  permissions: ["storage"],
  origins: ["https://api.example.com"],
  contributes: {
    views: [{ id: "inbox", title: "Inbox" }],
  },
};

function harnessFor(source: string, overrides: { host?: (method: string, args: Json) => Json | undefined; timeoutMs?: number } = {}) {
  return createHarness({ manifest, source, ...overrides });
}

/** Asserts that `run` throws a PluginHarnessError with the given code. */
function expectCode(run: () => unknown, code: string): void {
  let thrown: unknown;
  try {
    run();
  } catch (error) {
    thrown = error;
  }
  expect(thrown).toBeInstanceOf(PluginHarnessError);
  expect((thrown as PluginHarnessError).code).toBe(code);
}

const registerView = `peppy.register({ views: { inbox: {
  render() { return peppy.ui.tree(peppy.ui.text("hi")); },
  action(ctx, event) { return { kind: "none" }; }
} } });`;

describe("createHarness", () => {
  it("runs render and action and returns the handler values", () => {
    const harness = harnessFor(registerView);
    expect(harness.render({ kind: "view", id: "inbox" })).toEqual({ version: 1, root: { type: "text", text: "hi" } });
    expect(harness.action({ kind: "view", id: "inbox" }, { type: "click", id: "x" })).toEqual({ kind: "none" });
  });

  it("refuses a source that does not call register", () => {
    expectCode(() => harnessFor("var x = 1;"), "register_missing");
  });

  it("refuses a second register call", () => {
    expectCode(() => harnessFor(registerView + "\npeppy.register({});"), "register_twice");
  });

  it("refuses handler ids that differ from the manifest", () => {
    const source = `peppy.register({ views: { other: { render() { return { version: 1, root: { type: "divider" } }; }, action() { return { kind: "none" }; } } } });`;
    expectCode(() => harnessFor(source), "invalid_output");
  });

  it("reports a thrown handler as handler_threw", () => {
    const source = `peppy.register({ views: { inbox: { render() { throw new Error("boom"); }, action() { return { kind: "none" }; } } } });`;
    expectCode(() => harnessFor(source).render({ kind: "view", id: "inbox" }), "handler_threw");
  });

  it("rejects a tree that breaks the limits", () => {
    const source = `peppy.register({ views: { inbox: { render() { return { version: 1, root: { type: "heading", level: 4, text: "x" } }; }, action() { return { kind: "none" }; } } } });`;
    expectCode(() => harnessFor(source).render({ kind: "view", id: "inbox" }), "invalid_output");
  });

  it("rejects an asynchronous handler", () => {
    const source = `peppy.register({ views: { inbox: { render: async function () { return { version: 1, root: { type: "divider" } }; }, action() { return { kind: "none" }; } } } });`;
    expectCode(() => harnessFor(source).render({ kind: "view", id: "inbox" }), "invalid_return");
  });

  it("stops a handler that runs past the time limit", () => {
    const source = `peppy.register({ views: { inbox: { render() { while (true) {} }, action() { return { kind: "none" }; } } } });`;
    try {
      harnessFor(source, { timeoutMs: 50 }).render({ kind: "view", id: "inbox" });
      expect.unreachable();
    } catch (error) {
      expect(error).toBeInstanceOf(PluginHarnessError);
      expect((error as PluginHarnessError).stopReason).toBe("timeout");
    }
  });

  it("exposes only the peppy global to the plugin", () => {
    const source = `peppy.register({ views: { inbox: { render() {
      return { version: 1, root: { type: "text", text: [typeof require, typeof process, typeof setTimeout].join(",") } };
    }, action() { return { kind: "none" }; } } } });`;
    const tree = harnessFor(source).render({ kind: "view", id: "inbox" }) as { root: { text: string } };
    expect(tree.root.text).toBe("undefined,undefined,undefined");
  });

  it("answers host calls through the host handler and maps host errors to PeppyHostError", () => {
    const source = `peppy.register({ views: { inbox: { render() {
      try { peppy.host.call("contacts.search", { query: "a" }); return { version: 1, root: { type: "text", text: "ok" } }; }
      catch (error) { return { version: 1, root: { type: "text", text: error instanceof PeppyHostError ? error.code : "other" } }; }
    }, action() { return { kind: "none" }; } } } });`;
    const tree = harnessFor(source).render({ kind: "view", id: "inbox" }) as { root: { text: string } };
    expect(tree.root.text).toBe("permission_denied");
  });

  it("passes storage calls to the host and returns the value", () => {
    const stored = new Map<string, Json>();
    const host = (method: string, args: Json): Json | undefined => {
      const input = args as { [key: string]: Json };
      if (method === "storage.set") {
        stored.set(input.key as string, input.value as Json);
        return {};
      }
      if (method === "storage.get") {
        return { value: stored.get(input.key as string) ?? null };
      }
      return undefined;
    };
    const source = `peppy.register({ views: { inbox: { render() {
      peppy.storage.set("count", 3);
      return { version: 1, root: { type: "text", text: String(peppy.storage.get("count")) } };
    }, action() { return { kind: "none" }; } } } });`;
    const tree = harnessFor(source, { host }).render({ kind: "view", id: "inbox" }) as { root: { text: string } };
    expect(tree.root.text).toBe("3");
  });

  it("denies fetch to an origin the manifest does not declare", () => {
    const source = `peppy.register({ views: { inbox: { render() {
      try { peppy.fetch("https://evil.example.org/x"); return { version: 1, root: { type: "text", text: "sent" } }; }
      catch (error) { return { version: 1, root: { type: "text", text: error.code } }; }
    }, action() { return { kind: "none" }; } } } });`;
    const tree = harnessFor(source, { host: () => ({ status: 200, headers: {}, bodyText: "" }) }).render({ kind: "view", id: "inbox" }) as {
      root: { text: string };
    };
    expect(tree.root.text).toBe("permission_denied");
  });

  it("calls a declared origin through the host", () => {
    const seen: Json[] = [];
    const host = (method: string, args: Json): Json | undefined => {
      seen.push(args);
      return { status: 200, headers: {}, bodyText: "pong" };
    };
    const source = `peppy.register({ views: { inbox: { render() {
      var response = peppy.fetch("https://api.example.com/ping", { method: "GET" });
      return { version: 1, root: { type: "text", text: response.bodyText } };
    }, action() { return { kind: "none" }; } } } });`;
    const tree = harnessFor(source, { host }).render({ kind: "view", id: "inbox" }) as { root: { text: string } };
    expect(tree.root.text).toBe("pong");
    expect(seen[0]).toEqual({ url: "https://api.example.com/ping", method: "GET" });
  });

  it("reports a host call with no host connected as unavailable", () => {
    const source = `peppy.register({ views: { inbox: { render() {
      try { peppy.host.call("conversations.list", {}); return { version: 1, root: { type: "text", text: "ok" } }; }
      catch (error) { return { version: 1, root: { type: "text", text: error.code } }; }
    }, action() { return { kind: "none" }; } } } });`;
    const tree = harnessFor(source).render({ kind: "view", id: "inbox" }) as { root: { text: string } };
    expect(tree.root.text).toBe("permission_denied");
  });

  it("passes a host failure through to the plugin with its code", () => {
    const source = `peppy.register({ views: { inbox: { render() {
      try { peppy.host.call("storage.keys", {}); return { version: 1, root: { type: "text", text: "ok" } }; }
      catch (error) { return { version: 1, root: { type: "text", text: error.code + ":" + error.message } }; }
    }, action() { return { kind: "none" }; } } } });`;
    const host = () => {
      throw new HostCallError("unavailable", "down");
    };
    const tree = harnessFor(source, { host }).render({ kind: "view", id: "inbox" }) as { root: { text: string } };
    expect(tree.root.text).toBe("unavailable:down");
  });

  it("rejects a surface the manifest does not declare", () => {
    expectCode(() => harnessFor(registerView).render({ kind: "view", id: "missing" }), "not_found");
  });
});

describe("message actions", () => {
  const messageManifest: PluginManifest = { ...manifest, contributes: { messageActions: [{ id: "translate", title: "Translate" }] } };
  const messageSource = `peppy.register({ messageActions: { translate: {
    run(ctx) {
      if (ctx.message.body === "show") return { kind: "render", tree: { version: 1, root: { type: "text", text: "open" } } };
      return { kind: "notice", tone: "info", text: "closed" };
    },
    action(ctx, event) { return { kind: "render", tree: { version: 1, root: { type: "text", text: "again" } } }; }
  } } });`;
  const message = { id: "m1", conversationId: "c1", direction: "incoming" as const, body: "show", sentAt: "2026-12-04T00:00:00Z", attachments: [] };
  const surface = { kind: "messageAction" as const, id: "translate" };

  it("takes events only while the popover opened by a render result is open", () => {
    const harness = createHarness({ manifest: messageManifest, source: messageSource });
    const event = { type: "click" as const, id: "more" };
    expectCode(() => harness.action(surface, event, { messageId: "m1", message }), "invalid_request");

    expect(harness.run(surface, { messageId: "m1", conversationId: "c1", message })).toMatchObject({ kind: "render" });
    expect(harness.action(surface, event, { messageId: "m1", conversationId: "c1", message })).toMatchObject({ kind: "render" });

    expectCode(() => harness.action(surface, event, { messageId: "m2", conversationId: "c1", message: { ...message, id: "m2" } }), "invalid_request");
  });

  it("closes the popover when run returns a result that is not render", () => {
    const harness = createHarness({ manifest: messageManifest, source: messageSource });
    const closed = { ...message, body: "hide" };
    harness.run(surface, { messageId: "m1", conversationId: "c1", message });
    expect(harness.run(surface, { messageId: "m1", conversationId: "c1", message: closed })).toEqual({ kind: "notice", tone: "info", text: "closed" });
    expectCode(() => harness.action(surface, { type: "click", id: "more" }, { messageId: "m1", conversationId: "c1", message }), "invalid_request");
  });
});

describe("host call limits (contracts-plugins.md §8)", () => {
  it("refuses a storage value above 64 KiB before it reaches the host", () => {
    const host = (): Json | undefined => {
      throw new Error("the host must not be reached");
    };
    const source = `peppy.register({ views: { inbox: {
      render() {
        try { peppy.storage.set("big", "x".repeat(70 * 1024)); return { version: 1, root: { type: "text", text: "stored" } }; }
        catch (error) { return { version: 1, root: { type: "text", text: error.code } }; }
      },
      action() { return { kind: "none" }; }
    } } });`;
    const tree = harnessFor(source, { host }).render({ kind: "view", id: "inbox" }) as { root: { text: string } };
    expect(tree.root.text).toBe("limit_exceeded");
  });
});
