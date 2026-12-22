/**
 * Runs inside the vm context before main.js. It defines the `peppy` global and the
 * PeppyHostError class, and exposes `__peppyHarnessInvoke` for the harness to call
 * handlers. Everything crossing the realm boundary is a JSON string.
 * Written without template literals so it can sit in this TypeScript file verbatim.
 */
export const GUEST_PRELUDE = `(function (native) {
  "use strict";
  var NativePromise = Promise;
  var promiseThen = Promise.prototype.then;
  var objectSetPrototypeOf = Object.setPrototypeOf;
  var noop = function () {};
  var handlers = null;
  var registered = false;

  function hasOwn(object, key) {
    return Object.prototype.hasOwnProperty.call(object, key);
  }
  function lookup(map, id) {
    return map !== null && typeof map === "object" && hasOwn(map, id) ? map[id] : undefined;
  }
  function guestError(code, message) {
    var error = new Error(message);
    error.code = code;
    return error;
  }
  function messageOf(error) {
    return error !== null && typeof error === "object" && "message" in error ? String(error.message) : String(error);
  }
  function containRejection(promise) {
    try {
      promiseThen.call(promise, undefined, noop);
    } catch (_) {
      try {
        objectSetPrototypeOf(promise, NativePromise.prototype);
        promiseThen.call(promise, undefined, noop);
      } catch (_) {}
    }
  }
  function failure(code, message) {
    return JSON.stringify({ ok: false, error: { code: code, message: String(message).slice(0, 500) } });
  }
  function idsOf(map) {
    return map !== null && typeof map === "object" ? Object.keys(map) : [];
  }
  function validateEntries(spec, category) {
    var table = spec[category];
    if (table === undefined) return;
    if (table === null || typeof table !== "object") {
      throw guestError("handler_threw", "register: " + category + " must be an object");
    }
    Object.keys(table).forEach(function (id) {
      if (table[id] === null || typeof table[id] !== "object") {
        throw guestError("handler_threw", "register: " + category + "." + id + " must be an object");
      }
    });
  }

  class PeppyHostError extends Error {
    constructor(code, message) {
      super(message);
      this.name = "PeppyHostError";
      this.code = code;
    }
  }

  function hostCall(method, args) {
    var response = JSON.parse(native.hostCall(JSON.stringify({ method: method, args: args === undefined ? {} : args })));
    if (response.ok) {
      return response.value;
    }
    throw new PeppyHostError(response.error.code, response.error.message);
  }

  var peppy = Object.freeze({
    register: function register(next) {
      if (registered) {
        native.duplicateRegistration();
        throw guestError("register_twice", "peppy.register must be called exactly once");
      }
      if (next === null || typeof next !== "object") {
        throw guestError("invalid_return", "peppy.register expects an object");
      }
      registered = true;
      ["views", "conversationTabs", "messageActions", "composerActions"].forEach(function (category) {
        validateEntries(next, category);
      });
      if (next.settings !== undefined && (next.settings === null || typeof next.settings !== "object")) {
        throw guestError("handler_threw", "register: settings must be an object");
      }
      handlers = next;
      native.registered(JSON.stringify({
        views: idsOf(next.views),
        conversationTabs: idsOf(next.conversationTabs),
        messageActions: idsOf(next.messageActions),
        composerActions: idsOf(next.composerActions),
        settings: next.settings !== undefined && next.settings !== null
      }));
    },
    host: Object.freeze({
      call: function call(method, args) {
        return hostCall(String(method), args);
      }
    }),
    fetch: function fetch(url, init) {
      var options = init || {};
      return hostCall("fetch.request", { url: url, method: options.method, headers: options.headers, body: options.body });
    },
    storage: Object.freeze({
      get: function get(key) {
        return hostCall("storage.get", { key: key }).value;
      },
      set: function set(key, value) {
        hostCall("storage.set", { key: key, value: value });
      },
      remove: function remove(key) {
        hostCall("storage.remove", { key: key });
      },
      keys: function keys() {
        return hostCall("storage.keys", {}).keys;
      }
    }),
    ui: native.ui
  });

  function handlerFor(surface) {
    if (handlers === null) {
      return undefined;
    }
    switch (surface.kind) {
      case "view": return lookup(handlers.views, surface.id);
      case "conversationTab": return lookup(handlers.conversationTabs, surface.id);
      case "messageAction": return lookup(handlers.messageActions, surface.id);
      case "composerAction": return lookup(handlers.composerActions, surface.id);
      case "settings": return handlers.settings;
      default: return undefined;
    }
  }

  globalThis.peppy = peppy;
  globalThis.PeppyHostError = PeppyHostError;
  globalThis.__peppyHarnessInvoke = function (text) {
    var request = JSON.parse(text);
    var handler = handlerFor(request.surface);
    var method = request.op === "render" ? "render" : request.op === "action" ? "action" : "run";
    if (handler === undefined || handler === null || typeof handler[method] !== "function") {
      return failure("handler_missing", request.surface.kind + " " + request.surface.id + " has no " + method + " handler");
    }
    var value;
    try {
      value = request.op === "action" ? handler[method](request.ctx, request.event) : handler[method](request.ctx);
    } catch (error) {
      return failure("handler_threw", messageOf(error));
    }
    var isNativePromise = false;
    var isThenable = false;
    try {
      isNativePromise = value instanceof NativePromise;
      isThenable = !isNativePromise && value !== null && typeof value === "object" && typeof value.then === "function";
    } catch (_) {
      isThenable = true;
    }
    if (value === undefined || isNativePromise || isThenable) {
      if (isNativePromise) {
        containRejection(value);
      }
      return failure("invalid_return", "handlers must return a value synchronously");
    }
    return JSON.stringify({ ok: true, value: value });
  };
})`;
