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

/**
 * Runs `work` and asserts it does not leak a host `unhandledRejection`. The guest prelude runs in a
 * `node:vm` context that shares the host's V8 isolate and event loop, so a dangling rejected promise
 * surfaces as a host `unhandledRejection` one macrotask later; this drains microtasks/macrotasks to detect it.
 */
async function expectNoUnhandledRejection(work: () => void): Promise<void> {
  const rejections: unknown[] = [];
  const listener = (reason: unknown): void => { rejections.push(reason); };
  process.on("unhandledRejection", listener);
  try {
    work();
    await new Promise<void>((resolve) => setImmediate(() => resolve()));
    await new Promise<void>((resolve) => setTimeout(() => resolve(), 10));
  } finally {
    process.off("unhandledRejection", listener);
  }
  expect(rejections).toEqual([]);
}

const registerView = `peppy.register({ views: { inbox: {
  render() { return peppy.ui.tree(peppy.ui.text("hi")); },
  action(ctx, event) { return { kind: "none" }; }
} } });`;

describe("createHarness", () => {
  it("rejects a duplicate registration even when the guest catches the error", () => {
    const source = `${registerView}
      try { peppy.register({}); } catch (error) {
        if (error.code !== "register_twice") throw error;
      }`;
    expectCode(() => harnessFor(source), "register_twice");
  });

  it.each([
    "views: null", "views: 1", "views: { inbox: null }", "views: { inbox: 1 }",
    "views: { inbox: () => {} }", "views: { inbox: {} }, settings: null",
    "views: { inbox: {} }, settings: 1", "views: { inbox: {} }, conversationTabs: false",
    "views: { inbox: {} }, messageActions: { bad: null }", "views: { inbox: {} }, composerActions: 0",
  ])("rejects invalid registration shape: %s", (entries) => {
    expect(() => harnessFor(`peppy.register({ ${entries} });`)).toThrow();
  });

  it("accepts object entries, including arrays, without requiring handlers", () => {
    const harness = harnessFor("peppy.register({ views: { inbox: [] } });");
    expect(harness.registered.views).toEqual(["inbox"]);
  });

  it("rejects a valid registration following a caught invalid registration", () => {
    expect(() => harnessFor(`try { peppy.register({ views: null }); } catch (e) {}
      peppy.register({ views: { inbox: {} } });`)).toThrow();
  });

  it("blocks media without readable message scope before reaching the host", () => {
    let calls = 0;
    const source = `peppy.register({ views: { inbox: { render() {
      try { peppy.host.call("media.read", { attachmentId: "a" }); }
      catch (e) { return peppy.ui.tree(peppy.ui.text(e.code)); }
      return peppy.ui.tree(peppy.ui.text("allowed"));
    } } } });`;
    const harness = createHarness({ manifest: { ...manifest, permissions: ["media:read"] }, source, host: () => { calls++; return {}; } });
    expect(harness.render({ kind: "view", id: "inbox" }).root).toEqual({ type: "text", text: "permission_denied" });
    expect(calls).toBe(0);
  });

  it.each([
    [["media:read", "messages:read:all"], undefined, true],
    [["media:read", "messages:read:open"], "c1", true],
    [["media:read", "messages:read:open"], undefined, false],
    [["messages:read:all"], "c1", false],
  ] as const)("applies media scopes for %j and conversation %s", (permissions, conversationId, allowed) => {
    let calls = 0;
    const source = `peppy.register({ views: { inbox: { render() {
      try { peppy.host.call("media.read", {}); } catch (e) {}
      return peppy.ui.tree(peppy.ui.text("done"));
    } } } });`;
    const harness = createHarness({ manifest: { ...manifest, permissions: [...permissions] }, source, host: () => { calls++; return {}; } });
    harness.render({ kind: "view", id: "inbox" }, { conversationId });
    expect(calls).toBe(allowed ? 1 : 0);
  });

  it.each([
    ["https://user@api.example.com/path", {}],
    ["https://api.example.com/path", { Cookie: "x" }],
    ["https://api.example.com/path", { cookie: "x" }],
    ["https://api.example.com/" + "x".repeat(2048), {}],
  ])("blocks invalid fetch %s before the host", (url, headers) => {
    let calls = 0;
    const source = `peppy.register({ views: { inbox: { render() {
      try { peppy.fetch(${JSON.stringify(url)}, { headers: ${JSON.stringify(headers)} }); }
      catch (e) { return peppy.ui.tree(peppy.ui.text(e.code)); }
      return peppy.ui.tree(peppy.ui.text("allowed"));
    } } } });`;
    const harness = harnessFor(source, { host: () => { calls++; return {}; } });
    expect(harness.render({ kind: "view", id: "inbox" }).root).not.toEqual({ type: "text", text: "allowed" });
    expect(calls).toBe(0);
  });

  it("allows ordinary lowercase headers whose names begin with a forbidden name", () => {
    let calls = 0;
    const source = `peppy.register({ views: { inbox: { render() {
      peppy.fetch("https://api.example.com/", { headers: { "hosted": "yes", "x-label": "日本" } });
      return peppy.ui.tree(peppy.ui.text("ok"));
    } } } });`;
    harnessFor(source, { host: () => { calls++; return {}; } }).render({ kind: "view", id: "inbox" });
    expect(calls).toBe(1);
  });

  it.each([
    { url: "https://api.example.com/", method: "TRACE" },
    { url: "https://api.example.com/", body: 12 },
    { url: "https://api.example.com/", headers: Object.fromEntries(Array.from({ length: 21 }, (_, i) => [`x-${i}`, "a"])) },
    { url: "https://api.example.com/", extra: true },
  ])("rejects malformed fetch requests before the host", (args) => {
    let calls = 0;
    const source = `peppy.register({ views: { inbox: { render() {
      try { peppy.host.call("fetch.request", ${JSON.stringify(args)}); } catch (e) {}
      return peppy.ui.tree(peppy.ui.text("done"));
    } } } });`;
    harnessFor(source, { host: () => { calls++; return {}; } }).render({ kind: "view", id: "inbox" });
    expect(calls).toBe(0);
  });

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

  it("contains a rejected promise returned by a handler without an unhandledRejection", async () => {
    const source = `peppy.register({ views: { inbox: { render() { return Promise.reject(new Error("boom")); }, action() { return { kind: "none" }; } } } });`;
    await expectNoUnhandledRejection(() => {
      expectCode(() => harnessFor(source).render({ kind: "view", id: "inbox" }), "invalid_return");
    });
  });

  it("contains an async handler that throws without an unhandledRejection", async () => {
    const source = `peppy.register({ views: { inbox: { render: async function () { throw new Error("async boom"); }, action() { return { kind: "none" }; } } } });`;
    await expectNoUnhandledRejection(() => {
      expectCode(() => harnessFor(source).render({ kind: "view", id: "inbox" }), "invalid_return");
    });
  });

  it("contains a rejected promise returned by an action handler without an unhandledRejection", async () => {
    const source = `peppy.register({ views: { inbox: { render() { return peppy.ui.tree(peppy.ui.text("hi")); }, action() { return Promise.reject(new Error("boom")); } } } });`;
    await expectNoUnhandledRejection(() => {
      expectCode(() => harnessFor(source).action({ kind: "view", id: "inbox" }, { type: "click", id: "x" }), "invalid_return");
    });
  });

  it("contains a rejected promise returned by a message-action run without an unhandledRejection", async () => {
    const messageManifest: PluginManifest = { ...manifest, contributes: { messageActions: [{ id: "translate", title: "Translate" }] } };
    const source = `peppy.register({ messageActions: { translate: { run() { return Promise.reject(new Error("boom")); } } } });`;
    const harness = createHarness({ manifest: messageManifest, source });
    await expectNoUnhandledRejection(() => {
      expectCode(() => harness.run({ kind: "messageAction", id: "translate" }, { messageId: "m1" }), "invalid_return");
    });
  });

  it("rejects a plain thenable return without an unhandledRejection", async () => {
    const source = `peppy.register({ views: { inbox: { render() { return { then: function () {} }; }, action() { return { kind: "none" }; } } } });`;
    await expectNoUnhandledRejection(() => {
      expectCode(() => harnessFor(source).render({ kind: "view", id: "inbox" }), "invalid_return");
    });
  });

  it("does not throw when a thenable's catch accessor throws", async () => {
    const source = `peppy.register({ views: { inbox: { render() { return { then: function () {}, get catch() { throw new Error("nope"); } }; }, action() { return { kind: "none" }; } } } });`;
    await expectNoUnhandledRejection(() => {
      expectCode(() => harnessFor(source).render({ kind: "view", id: "inbox" }), "invalid_return");
    });
  });

  it.each([
    ["a catch that throws", `class Sub extends Promise { catch() { throw new Error("nope"); } }`, `Sub.reject(new Error("boom"))`],
    ["a deleted catch", `class Sub extends Promise {} Sub.prototype.catch = undefined;`, `Sub.reject(new Error("boom"))`],
    ["a catch accessor that throws", `class Sub extends Promise {} Object.defineProperty(Sub.prototype, "catch", { get() { throw new Error("nope"); } });`, `Sub.reject(new Error("boom"))`],
  ])("contains a rejected promise subclass with %s without an unhandledRejection", async (_name, declarations, value) => {
    const source = `${declarations}
      peppy.register({ views: { inbox: { render() { return ${value}; }, action() { return { kind: "none" }; } } } });`;
    await expectNoUnhandledRejection(() => {
      expectCode(() => harnessFor(source).render({ kind: "view", id: "inbox" }), "invalid_return");
    });
  });

  it("never calls a plain thenable's catch or then", () => {
    const touched: string[] = [];
    const source = `peppy.register({ views: { inbox: {
      render() {
        return {
          then: function () { peppy.storage.set("then", 1); },
          catch: function () { peppy.storage.set("catch", 1); }
        };
      },
      action() { return { kind: "none" }; }
    } } });`;
    const harness = harnessFor(source, { host: (_method, args) => { touched.push((args as { key: string }).key); return {}; } });
    expectCode(() => harness.render({ kind: "view", id: "inbox" }), "invalid_return");
    expect(touched).toEqual([]);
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
      try { peppy.host.call("storage.keys", {}); return { version: 1, root: { type: "text", text: "ok" } }; }
      catch (error) { return { version: 1, root: { type: "text", text: error.code } }; }
    }, action() { return { kind: "none" }; } } } });`;
    const tree = harnessFor(source).render({ kind: "view", id: "inbox" }) as { root: { text: string } };
    expect(tree.root.text).toBe("unavailable");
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

  it("dispatches message actions through run and action", () => {
    const source = `peppy.register({ messageActions: {
      interactive: {
        run: () => ({ kind: "render", tree: { version: 1, root: { type: "divider" } } }),
        action: () => ({ kind: "none" }),
      },
      simple: { run: () => ({ kind: "none" }) },
    } });`;
    const typedManifest: PluginManifest = { ...manifest, contributes: { messageActions: [
      { id: "interactive", title: "Interactive" }, { id: "simple", title: "Simple" },
    ] } };
    const harness = createHarness({ manifest: typedManifest, source });
    const target = { kind: "messageAction" as const, id: "interactive" };
    expect(harness.run(target, { messageId: "m1" })).toMatchObject({ kind: "render" });
    expect(harness.action(target, { type: "click", id: "x" }, { messageId: "m1" })).toEqual({ kind: "none" });
    expect(harness.run({ kind: "messageAction", id: "simple" }, { messageId: "m1" })).toEqual({ kind: "none" });
  });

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

describe("phone rules host calls", () => {
  const sendsRule = { id: "hold", trigger: "sendDispatch", conditions: [{ type: "timeWindow", startMinute: 0, endMinute: 300, weekdays: [] }], actions: ["holdSend"] };
  const refuseRule = { id: "refuse", trigger: "sendDispatch", conditions: [{ type: "transport", anyOf: ["sms"] }], actions: ["refuseSend"] };
  const addressRule = { id: "bank", trigger: "messageReceived", conditions: [{ type: "address", anyOf: ["My Bank"] }], actions: ["archive"] };
  const bodyRule = { id: "code", trigger: "messageReceived", conditions: [{ type: "bodyContains", anyOf: ["statement ready"] }], actions: ["pin"] };
  const recordRule = { id: "night", trigger: "messageReceived", conditions: [{ type: "timeWindow", startMinute: 0, endMinute: 60, weekdays: [] }], actions: ["recordMatch"] };
  const organiseRule = { id: "quiet", trigger: "messageReceived", conditions: [{ type: "timeWindow", startMinute: 1320, endMinute: 360, weekdays: [] }], actions: ["archive", "markSeen"] };

  /** A view whose render and action both try one host call and report its outcome. */
  function callSource(method: string, args: Json): string {
    return `function attempt() {
      try { peppy.host.call(${JSON.stringify(method)}, ${JSON.stringify(args)}); return "allowed"; }
      catch (error) { return error.code; }
    }
    peppy.register({ views: { inbox: {
      render() { return peppy.ui.tree(peppy.ui.text(attempt())); },
      action() { return { kind: "notice", tone: "info", text: attempt() }; }
    } } });`;
  }

  /** Runs one call from an action, where rule writes are allowed, and reports the outcome and host calls. */
  function outcome(permissions: string[], method: string, args: Json) {
    const calls: string[] = [];
    const harness = createHarness({
      manifest: { ...manifest, permissions: permissions as PluginManifest["permissions"] },
      source: callSource(method, args),
      host: (name) => {
        calls.push(name);
        return {};
      },
    });
    const result = harness.action({ kind: "view", id: "inbox" }, { type: "click", id: "try" });
    const text = result.kind === "notice" ? result.text : "";
    return { rendered: text, calls };
  }

  it.each<[string, Json]>([
    ["phone.gateways", {}],
    ["phone.rules.get", { gatewayId: "g" }],
    ["phone.rules.set", { gatewayId: "g", rules: [organiseRule] }],
    ["phone.rules.clear", { gatewayId: "g" }],
    ["phone.matches.page", { gatewayId: "g" }],
  ])("%s needs phone:rules", (method, args) => {
    expect(outcome([], method, args)).toEqual({ rendered: "permission_denied", calls: [] });
  });

  it("phone.matches.page also needs messages:read:all", () => {
    expect(outcome(["phone:rules"], "phone.matches.page", { gatewayId: "g" }).rendered).toBe("permission_denied");
    expect(outcome(["phone:rules", "messages:read:all"], "phone.matches.page", { gatewayId: "g" }).rendered).toBe("allowed");
  });

  it("an organising rule set needs phone:rules alone", () => {
    expect(outcome(["phone:rules"], "phone.rules.set", { gatewayId: "g", rules: [organiseRule] }).rendered).toBe("allowed");
  });

  it.each<[string, Json]>([
    ["holdSend", sendsRule],
    ["refuseSend", refuseRule],
  ])("a rule set that uses %s needs phone:sends", (_action, rule) => {
    const args = { gatewayId: "g", rules: [rule] };
    expect(outcome(["phone:rules"], "phone.rules.set", args).rendered).toBe("permission_denied");
    expect(outcome(["phone:rules", "phone:sends"], "phone.rules.set", args).rendered).toBe("allowed");
  });

  it.each<[string, Json]>([
    ["address", addressRule],
    ["bodyContains", bodyRule],
    ["recordMatch", recordRule],
  ])("a rule set with %s needs messages:read:all", (_kind, rule) => {
    const args = { gatewayId: "g", rules: [rule] };
    expect(outcome(["phone:rules"], "phone.rules.set", args).rendered).toBe("permission_denied");
    expect(outcome(["phone:rules", "messages:read:all"], "phone.rules.set", args).rendered).toBe("allowed");
  });

  it("refuses phone.rules.set and phone.rules.clear during render before the host", () => {
    const all: string[] = ["phone:rules", "phone:sends", "messages:read:all"];
    const args = { gatewayId: "g", rules: [sendsRule] };
    const render = (method: string, value: Json) => {
      const calls: string[] = [];
      const harness = createHarness({
        manifest: { ...manifest, permissions: all as PluginManifest["permissions"] },
        source: `peppy.register({ views: { inbox: { render() {
          try { peppy.host.call(${JSON.stringify(method)}, ${JSON.stringify(value)}); }
          catch (error) { return peppy.ui.tree(peppy.ui.text(error.code)); }
          return peppy.ui.tree(peppy.ui.text("allowed"));
        }, action() { return { kind: "none" }; } } } });`,
        host: (name) => {
          calls.push(name);
          return {};
        },
      });
      return { text: (harness.render({ kind: "view", id: "inbox" }).root as { text: string }).text, calls };
    };
    expect(render("phone.rules.set", args)).toEqual({ text: "permission_denied", calls: [] });
    expect(render("phone.rules.clear", { gatewayId: "g" })).toEqual({ text: "permission_denied", calls: [] });
    expect(render("phone.rules.get", { gatewayId: "g" })).toEqual({ text: "allowed", calls: ["phone.rules.get"] });
  });

  it("lets an action write rules, and passes the call to the host", () => {
    const args = { gatewayId: "g", rules: [sendsRule] };
    const calls: Array<{ method: string; args: Json }> = [];
    const harness = createHarness({
      manifest: { ...manifest, permissions: ["phone:rules", "phone:sends"] },
      source: callSource("phone.rules.set", args),
      host: (method, value) => {
        calls.push({ method, args: value });
        return { changed: true };
      },
    });
    expect(harness.action({ kind: "view", id: "inbox" }, { type: "click", id: "save" })).toEqual({ kind: "notice", tone: "info", text: "allowed" });
    expect(calls).toEqual([{ method: "phone.rules.set", args }]);
  });

  it("refuses rules that are not an array before the host", () => {
    expect(outcome(["phone:rules"], "phone.rules.set", { gatewayId: "g", rules: "hold" })).toEqual({ rendered: "invalid_args", calls: [] });
  });
});
