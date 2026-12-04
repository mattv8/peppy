// Guest runtime for the `peppy` global (ABI v1, contracts-plugins.md §3–§5).
// Evaluates to a factory that receives the native host-call function and returns
// `{ init(text), call(text) }`. Each returns the JSON result text the host reads.
(function (nativeHostCall) {
  "use strict";
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const hasOwn = Object.prototype.hasOwnProperty;
  const indirectEval = eval;
  // Atomics.wait blocks the thread and is not reachable from plugins (no threads in the guest).
  delete globalThis.Atomics;
  const MAX_MESSAGE = 500;

  class PeppyHostError extends Error {
    constructor(code, message) {
      super(message);
      this.name = "PeppyHostError";
      this.code = code;
    }
  }

  // Exposed as a global so plugin code can use `err instanceof PeppyHostError`.
  Object.defineProperty(globalThis, "PeppyHostError", {
    value: PeppyHostError,
    writable: false,
    configurable: false,
  });

  // Internal signal for guest-level failures that carry a GuestError code.
  class GuestSignal extends Error {
    constructor(code, message) {
      super(message);
      this.guestCode = code;
    }
  }

  function truncate(text) {
    return text.length > MAX_MESSAGE ? text.slice(0, MAX_MESSAGE) : text;
  }

  function messageOf(error) {
    let text;
    try {
      text = error && typeof error.message === "string" ? error.message : String(error);
    } catch (_) {
      text = "unknown error";
    }
    return truncate(text);
  }

  function failure(code, message) {
    return stringify({ ok: false, error: { code, message: truncate(message) } });
  }

  function hostCall(method, args) {
    const request = stringify({ method, args: args === undefined ? {} : args });
    const response = parse(nativeHostCall(request));
    if (response.ok === true) {
      return response.value;
    }
    throw new PeppyHostError(response.error.code, response.error.message);
  }

  const ui = {
    tree: (root) => ({ version: 1, root }),
    stack: (children, gap) => ({ type: "stack", gap, children }),
    row: (children, options = {}) => ({
      type: "row",
      gap: options.gap,
      align: options.align,
      wrap: options.wrap,
      children,
    }),
    heading: (level, text) => ({ type: "heading", level, text }),
    text: (text, options = {}) => ({
      type: "text",
      text,
      tone: options.tone,
      muted: options.muted,
      monospace: options.monospace,
    }),
    list: (items) => ({ type: "list", items }),
    table: (columns, rows) => ({ type: "table", columns, rows }),
    keyValue: (items) => ({ type: "keyValue", items }),
    badge: (text, tone) => ({ type: "badge", text, tone }),
    button: (id, label, options = {}) => ({
      type: "button",
      id,
      label,
      variant: options.variant,
      disabled: options.disabled,
    }),
    link: (url, label) => ({ type: "link", url, label }),
    textInput: (id, label, options = {}) => ({
      type: "textInput",
      id,
      label,
      value: options.value,
      placeholder: options.placeholder,
      multiline: options.multiline,
      maxLength: options.maxLength,
    }),
    select: (id, label, options, value) => ({ type: "select", id, label, options, value }),
    switch: (id, label, checked, description) => ({ type: "switch", id, label, checked, description }),
    form: (id, submitLabel, children) => ({ type: "form", id, submitLabel, children }),
    divider: () => ({ type: "divider" }),
    empty: (title, text) => ({ type: "empty", title, text }),
    image: (src, alt, size = {}) => ({ type: "image", src, alt, width: size.width, height: size.height }),
  };

  const storage = {
    get: (key) => hostCall("storage.get", { key }).value,
    set: (key, value) => {
      hostCall("storage.set", { key, value });
    },
    remove: (key) => {
      hostCall("storage.remove", { key });
    },
    keys: () => hostCall("storage.keys", {}).keys,
  };

  const CATEGORIES = ["views", "conversationTabs", "messageActions", "composerActions"];
  const SURFACE_TABLES = {
    view: "views",
    conversationTab: "conversationTabs",
    messageAction: "messageActions",
    composerAction: "composerActions",
  };

  // Per-instance state, replaced by each `init`.
  let state = null;

  function validateEntries(spec, category) {
    const table = spec[category];
    if (table === undefined) {
      return {};
    }
    if (table === null || typeof table !== "object") {
      throw new GuestSignal("handler_threw", `register: ${category} must be an object`);
    }
    for (const id of Object.keys(table)) {
      const entry = table[id];
      if (entry === null || typeof entry !== "object") {
        throw new GuestSignal("handler_threw", `register: ${category}.${id} must be an object`);
      }
    }
    return table;
  }

  const peppy = {
    register(spec) {
      if (state === null) {
        throw new GuestSignal("handler_threw", "register called outside init");
      }
      if (state.registered) {
        state.twice = true;
        throw new GuestSignal("register_twice", "register() must be called exactly once");
      }
      if (spec === null || typeof spec !== "object") {
        throw new GuestSignal("handler_threw", "register expects an object");
      }
      state.registered = true;
      const handlers = {};
      for (const category of CATEGORIES) {
        handlers[category] = validateEntries(spec, category);
      }
      const settings = spec.settings;
      if (settings !== undefined && (settings === null || typeof settings !== "object")) {
        throw new GuestSignal("handler_threw", "register: settings must be an object");
      }
      handlers.settings = settings === undefined ? null : settings;
      state.handlers = handlers;
    },
    host: { call: hostCall },
    storage,
    fetch(url, options = {}) {
      return hostCall("fetch.request", {
        url,
        method: options.method,
        headers: options.headers,
        body: options.body,
      });
    },
    ui,
  };

  function lookupHandler(surface, method) {
    if (state === null || state.handlers === null) {
      return null;
    }
    let entry;
    if (surface.kind === "settings") {
      entry = state.handlers.settings;
    } else {
      const table = SURFACE_TABLES[surface.kind];
      if (table === undefined) {
        return null;
      }
      const tableEntries = state.handlers[table];
      entry = hasOwn.call(tableEntries, surface.id) ? tableEntries[surface.id] : undefined;
    }
    if (entry === null || entry === undefined || typeof entry[method] !== "function") {
      return null;
    }
    return entry;
  }

  function init(text) {
    const input = parse(text);
    state = { registered: false, twice: false, handlers: null };
    Object.defineProperty(globalThis, "peppy", { value: peppy, writable: false, configurable: false });
    try {
      indirectEval(input.source);
    } catch (error) {
      const code = error instanceof GuestSignal ? error.guestCode : "handler_threw";
      return failure(code, messageOf(error));
    }
    if (state.twice) {
      return failure("register_twice", "register() was called more than once");
    }
    if (!state.registered) {
      return failure("register_missing", "main.js did not call peppy.register()");
    }
    const handlers = state.handlers;
    return stringify({
      ok: true,
      handlers: {
        views: Object.keys(handlers.views),
        conversationTabs: Object.keys(handlers.conversationTabs),
        messageActions: Object.keys(handlers.messageActions),
        composerActions: Object.keys(handlers.composerActions),
        settings: handlers.settings !== null,
      },
    });
  }

  function call(text) {
    const input = parse(text);
    const method = input.op === "run" ? "run" : input.op === "action" ? "action" : "render";
    const entry = lookupHandler(input.surface, method);
    if (entry === null) {
      return failure("handler_missing", `no ${method} handler for ${input.surface.kind} ${input.surface.id}`);
    }
    let value;
    try {
      value = method === "action" ? entry[method](input.ctx, input.event) : entry[method](input.ctx);
    } catch (error) {
      const code = error instanceof GuestSignal ? error.guestCode : "handler_threw";
      return failure(code, messageOf(error));
    }
    if (value !== null && typeof value === "object" && typeof value.then === "function") {
      return failure("handler_threw", "async handlers are not supported");
    }
    try {
      return stringify({ ok: true, value: value === undefined ? null : value });
    } catch (error) {
      return failure("invalid_return", messageOf(error));
    }
  }

  return { init, call };
});
