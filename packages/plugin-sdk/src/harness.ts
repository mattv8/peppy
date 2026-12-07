// Node test harness for plugin authors. It runs main.js in a node:vm context that has only
// the `peppy` global. It is a convenience for unit tests, not the security boundary: the desktop
// app's sandbox is stricter (its own engine, memory and CPU limits, no host realm at all).
// Fetch checks here are static only: DNS/address pinning and network effects belong to the host.
// Media membership and surface-specific broker rules likewise require a real host.

import * as vm from "node:vm";
import type {
  ActionResult,
  HostErrorCode,
  Json,
  Permission,
  PluginManifest,
  PluginMessage,
  RenderContext,
  StopReason,
  SurfaceRef,
  Theme,
  UiEvent,
  UiTree,
} from "../types/peppy.js";
import { GUEST_PRELUDE } from "./guest-prelude.js";
import { ui } from "./ui.js";
import { LIMITS, validateActionResult, validateUiTree } from "./validate.js";

/** Answers a host method call. Throw `HostCallError` to fail the call. Return undefined for `{}`. */
export type HostHandler = (method: string, args: Json) => Json | undefined;

/** Thrown by a host handler to make the call fail the way the desktop host does. */
export class HostCallError extends Error {
  readonly code: HostErrorCode;

  constructor(code: HostErrorCode, message: string) {
    super(message);
    this.name = "HostCallError";
    this.code = code;
  }
}

export type HarnessErrorCode =
  | "load_failed"
  | "register_missing"
  | "register_twice"
  | "handler_missing"
  | "handler_threw"
  | "invalid_return"
  | "invalid_output"
  | "invalid_request"
  | "not_found"
  | "stopped";

/** A guest error, an invalid result or a stop, reported the way the runtime reports it. */
export class PluginHarnessError extends Error {
  readonly code: HarnessErrorCode;
  readonly stopReason?: StopReason;

  constructor(code: HarnessErrorCode, message: string, stopReason?: StopReason) {
    super(message);
    this.name = "PluginHarnessError";
    this.code = code;
    this.stopReason = stopReason;
  }
}

export interface ContextOptions {
  conversationId?: string;
  messageId?: string;
  message?: PluginMessage;
  locale?: string;
  theme?: Theme;
}

export interface HarnessOptions {
  manifest: PluginManifest;
  /** The text of main.js. */
  source: string;
  /** Serves host.call, storage and fetch. Without it every host call fails with `unavailable`. */
  host?: HostHandler;
  /** Wall-time limit per call, in milliseconds. Defaults to the runtime's 2 s. */
  timeoutMs?: number;
}

export interface RegisteredIds {
  views: string[];
  conversationTabs: string[];
  messageActions: string[];
  composerActions: string[];
  settings: boolean;
}

export interface PluginHarness {
  /** The handler ids main.js registered. */
  readonly registered: RegisteredIds;
  /** Calls `render` on a view, conversation tab, composer action or settings surface. */
  render(surface: SurfaceRef, options?: ContextOptions): UiTree;
  /**
   * Calls `action` on a view, conversation tab, composer action or settings surface. On a message action it
   * is allowed only while the popover is open for `options.messageId`, after `run` returned a `render` result.
   */
  action(surface: SurfaceRef, event: UiEvent, options?: ContextOptions): ActionResult;
  /** Calls `run` on a message action. A `render` result opens the popover; any other result closes it. */
  run(surface: SurfaceRef, options?: ContextOptions): ActionResult;
}

interface InvokeFailure {
  ok: false;
  error: { code: string; message: string };
}

interface InvokeSuccess {
  ok: true;
  value: unknown;
}

interface HostResponse {
  ok: boolean;
  value?: Json;
  error?: { code: HostErrorCode; message: string };
}

const KNOWN_HOST_METHODS = new Set([
  "context.current",
  "conversations.list",
  "messages.page",
  "contacts.search",
  "media.read",
  "storage.get",
  "storage.set",
  "storage.remove",
  "storage.keys",
  "fetch.request",
  "phone.gateways",
  "phone.rules.get",
  "phone.rules.set",
  "phone.rules.clear",
  "phone.matches.page",
]);

/** The handler a call is running in, and the surface and message it runs for. */
interface CurrentCall {
  surface: SurfaceRef;
  conversationId?: string;
  messageId?: string;
  op: HandlerOp;
}

type HandlerOp = "render" | "action" | "run";

const GUEST_ERROR_CODES = new Set<HarnessErrorCode>([
  "register_twice",
  "invalid_return",
  "handler_missing",
  "handler_threw",
]);

export function createHarness(options: HarnessOptions): PluginHarness {
  const { manifest, source } = options;
  const timeoutMs = options.timeoutMs ?? 2000;
  if (Buffer.byteLength(source, "utf8") > LIMITS.sourceBytes) {
    throw new PluginHarnessError("load_failed", "main.js is larger than 1 MiB");
  }

  const declared = declaredIds(manifest);
  const allowedOrigins = new Set((manifest.origins ?? []).map((origin) => new URL(origin).origin));
  const granted = new Set<Permission>(manifest.permissions);
  // `as` keeps TypeScript from narrowing these to null after their closures assign them.
  let current = null as CurrentCall | null;
  let registrations = 0;
  let duplicateRegistration = false;
  let registered = null as RegisteredIds | null;
  let stopped = null as StopReason | null;
  /** Message-action popovers opened by a `render` result from `run` (or a later `action`). */
  const openPopovers = new Set<string>();

  const sandbox: Record<string, unknown> = {};
  const context = vm.createContext(sandbox);

  function callHost(method: string, args: Json): Json | undefined {
    if (!KNOWN_HOST_METHODS.has(method)) {
      throw new HostCallError("invalid_args", `unknown host method ${method}`);
    }
    assertGranted(method, args);
    assertWithinLimits(method, args);
    if (method === "context.current") {
      const snapshot = { surface: current?.surface, conversationId: current?.conversationId, messageId: current?.messageId };
      return JSON.parse(JSON.stringify(snapshot)) as Json;
    }
    if (!options.host) {
      throw new HostCallError("unavailable", "no host is connected to this harness");
    }
    const value = options.host(method, args);
    if (method === "fetch.request" && isJsonRecord(value) && textBytes(value.bodyText) > LIMITS.fetchResponseBytes) {
      throw new HostCallError("limit_exceeded", "fetch response body is larger than 1 MiB");
    }
    return value;
  }

  /** The §8 byte caps on what a plugin sends to the host. */
  function assertWithinLimits(method: string, args: Json): void {
    if (jsonBytes(args) > LIMITS.hostRequestBytes) {
      throw new HostCallError("limit_exceeded", "host call request is larger than 512 KiB");
    }
    if (method === "storage.set" && isJsonRecord(args) && jsonBytes(args.value) > LIMITS.storageValueBytes) {
      throw new HostCallError("limit_exceeded", "storage value is larger than 64 KiB");
    }
    if (method === "fetch.request" && isJsonRecord(args) && textBytes(args.body) > LIMITS.fetchBodyBytes) {
      throw new HostCallError("limit_exceeded", "fetch body is larger than 256 KiB");
    }
  }

  function assertGranted(method: string, args: Json): void {
    const deny = (permission: string): never => {
      throw new HostCallError("permission_denied", `permission ${permission} is not granted`);
    };
    if (method === "context.current") {
      return;
    }
    if (method === "conversations.list") {
      return granted.has("conversations:list") ? undefined : deny("conversations:list");
    }
    if (method === "messages.page") {
      const conversationId = isJsonRecord(args) ? args.conversationId : undefined;
      const openConversation = current?.conversationId !== undefined && conversationId === current.conversationId;
      if (granted.has("messages:read:all") || (granted.has("messages:read:open") && openConversation)) {
        return;
      }
      return deny("messages:read:open");
    }
    if (method === "contacts.search") {
      return granted.has("contacts:read") ? undefined : deny("contacts:read");
    }
    if (method === "media.read") {
      if (!granted.has("media:read")) return deny("media:read");
      if (granted.has("messages:read:all") || (granted.has("messages:read:open") && current?.conversationId !== undefined)) return;
      return deny("messages:read:open");
    }
    if (method.startsWith("storage.")) {
      return granted.has("storage") ? undefined : deny("storage");
    }
    if (method.startsWith("phone.")) {
      if (current?.op === "render" && (method === "phone.rules.set" || method === "phone.rules.clear")) {
        throw new HostCallError("permission_denied", `${method} is not available during render`);
      }
      for (const permission of requiredPhonePermissions(method, args)) {
        if (!granted.has(permission)) return deny(permission);
      }
      return;
    }
    // fetch.request
    if (!isJsonRecord(args) ||
        Object.keys(args).some((key) => !["url", "method", "headers", "body"].includes(key)) ||
        (args.method != null && (typeof args.method !== "string" || !["GET", "POST", "PUT", "PATCH", "DELETE"].includes(args.method))) ||
        (args.body != null && typeof args.body !== "string")) {
      throw new HostCallError("invalid_args", "fetch request is invalid");
    }
    const url = isJsonRecord(args) && typeof args.url === "string" ? args.url : "";
    let parsed: URL;
    try {
      parsed = new URL(url);
    } catch {
      throw new HostCallError("invalid_args", "fetch url is not a valid URL");
    }
    if (Buffer.byteLength(url, "utf8") > 2048 || parsed.protocol !== "https:" || parsed.username || parsed.password ||
        /^\d+\.\d+\.\d+\.\d+$/.test(parsed.hostname) || parsed.hostname.startsWith("[")) {
      throw new HostCallError("invalid_args", "fetch url is not allowed");
    }
    if (!allowedOrigins.has(parsed.origin)) {
      throw new HostCallError("permission_denied", `origin ${parsed.origin} is not declared in origins`);
    }
    if (isJsonRecord(args) && args.headers !== undefined && args.headers !== null) {
      if (!isJsonRecord(args.headers)) throw new HostCallError("invalid_args", "fetch headers must be an object");
      const entries = Object.entries(args.headers);
      if (entries.length > 20) throw new HostCallError("limit_exceeded", "too many fetch headers");
      for (const [name, value] of entries) {
        if (!/^[!#$%&'*+.^_`|~0-9a-z-]+$/.test(name) ||
            /^(host|cookie|content-length|connection|transfer-encoding|upgrade|te)$/.test(name) || name.startsWith("trailer") ||
            name.startsWith("proxy-") || name.startsWith("sec-") || typeof value !== "string" ||
            /[\x00-\x08\x0a-\x1f\x7f]/.test(value)) {
          throw new HostCallError("invalid_args", "fetch header is not allowed");
        }
      }
    }
  }

  function dispatchHost(text: string): HostResponse {
    const request = JSON.parse(text) as { method: string; args: Json };
    try {
      const value = callHost(request.method, request.args);
      const response = value === undefined ? {} : (JSON.parse(JSON.stringify(value)) as Json);
      if (jsonBytes(response) > LIMITS.hostResponseBytes) {
        throw new HostCallError("limit_exceeded", "host call response is larger than 1.5 MiB");
      }
      return { ok: true, value: response };
    } catch (error) {
      if (error instanceof HostCallError) {
        return { ok: false, error: { code: error.code, message: error.message } };
      }
      return { ok: false, error: { code: "unavailable", message: "the host call failed" } };
    }
  }

  const native = {
    duplicateRegistration(): void {
      duplicateRegistration = true;
    },
    registered(json: string): void {
      registrations += 1;
      registered = JSON.parse(json) as RegisteredIds;
    },
    hostCall(text: string): string {
      return JSON.stringify(dispatchHost(text));
    },
    ui,
  };

  const install = new vm.Script(GUEST_PRELUDE, { filename: "peppy-prelude.js" }).runInContext(context) as (hooks: object) => void;
  install(native);

  const mainScript = new vm.Script(source, { filename: "main.js" });
  runGuest(() => mainScript.runInContext(context, { timeout: timeoutMs }), "load_failed");

  if (duplicateRegistration) {
    throw new PluginHarnessError("register_twice", "peppy.register must be called exactly once");
  }
  if (registrations === 0 || registered === null) {
    throw new PluginHarnessError("register_missing", "main.js must call peppy.register exactly once");
  }
  const mismatch = describeMismatch(declared, registered);
  if (mismatch) {
    throw new PluginHarnessError("invalid_output", `registered handlers do not match the manifest: ${mismatch}`);
  }
  const registeredIds = registered;

  const invokeScript = new vm.Script("__peppyHarnessInvoke(__peppyHarnessArgs)", { filename: "peppy-invoke.js" });

  function runGuest<T>(run: () => T, fallback: HarnessErrorCode): T {
    if (stopped) {
      throw new PluginHarnessError("stopped", `the plugin has stopped (${stopped})`, stopped);
    }
    try {
      return run();
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (isTimeout(error)) {
        stopped = "timeout";
        throw new PluginHarnessError("stopped", `main.js exceeded ${timeoutMs} ms`, "timeout");
      }
      const code = (error as { code?: unknown }).code;
      if (typeof code === "string" && GUEST_ERROR_CODES.has(code as HarnessErrorCode)) {
        throw new PluginHarnessError(code as HarnessErrorCode, message);
      }
      throw new PluginHarnessError(fallback, message);
    }
  }

  function invoke(
    op: "render" | "action" | "run",
    surface: SurfaceRef,
    contextOptions: ContextOptions,
    event?: UiEvent,
  ): unknown {
    assertDeclared(surface);
    const renderContext: RenderContext = {
      surface,
      conversationId: contextOptions.conversationId,
      messageId: contextOptions.messageId,
      message: contextOptions.message,
      locale: contextOptions.locale ?? "en-US",
      theme: contextOptions.theme ?? "light",
    };
    const request = JSON.stringify({ op, surface, ctx: renderContext, event });
    current = { surface, conversationId: contextOptions.conversationId, messageId: contextOptions.messageId, op };
    sandbox.__peppyHarnessArgs = request;
    let text: string;
    try {
      text = runGuest(() => invokeScript.runInContext(context, { timeout: timeoutMs }) as string, "handler_threw");
    } finally {
      delete sandbox.__peppyHarnessArgs;
      current = null;
    }
    const response = JSON.parse(text) as InvokeSuccess | InvokeFailure;
    if (!response.ok) {
      const code = response.error.code as HarnessErrorCode;
      throw new PluginHarnessError(code, response.error.message);
    }
    const issues = op === "render" ? validateUiTree(response.value) : validateActionResult(response.value);
    if (issues.length > 0) {
      throw new PluginHarnessError("invalid_output", issues.join("; "));
    }
    return response.value;
  }

  function assertDeclared(surface: SurfaceRef): void {
    const ok =
      (surface.kind === "view" && declared.views.includes(surface.id)) ||
      (surface.kind === "conversationTab" && declared.conversationTabs.includes(surface.id)) ||
      (surface.kind === "messageAction" && declared.messageActions.includes(surface.id)) ||
      (surface.kind === "composerAction" && declared.composerActions.includes(surface.id)) ||
      (surface.kind === "settings" && surface.id === "settings" && declared.settings);
    if (!ok) {
      throw new PluginHarnessError("not_found", `${surface.kind} ${surface.id} is not in the manifest`);
    }
  }

  function assertNotMessageAction(surface: SurfaceRef, method: string): void {
    if (surface.kind === "messageAction") {
      throw new PluginHarnessError("invalid_request", `${method} is not available on a message action; use run`);
    }
  }

  /** Keeps the popover state in step with a result: a `render` result opens the popover, any other closes it. */
  function settlePopover(surface: SurfaceRef, options: ContextOptions, result: ActionResult): ActionResult {
    const key = popoverKey(surface, options.messageId);
    if (result.kind === "render") {
      openPopovers.add(key);
    } else {
      openPopovers.delete(key);
    }
    return result;
  }

  return {
    registered: registeredIds,
    render(surface, options = {}) {
      assertNotMessageAction(surface, "render");
      return invoke("render", surface, options) as UiTree;
    },
    action(surface, event, options = {}) {
      if (surface.kind !== "messageAction") {
        return invoke("action", surface, options, event) as ActionResult;
      }
      if (!openPopovers.has(popoverKey(surface, options.messageId))) {
        throw new PluginHarnessError("invalid_request", "a message action takes events only while its popover is open, after run returns a render result");
      }
      return settlePopover(surface, options, invoke("action", surface, options, event) as ActionResult);
    },
    run(surface, options = {}) {
      if (surface.kind !== "messageAction") {
        throw new PluginHarnessError("invalid_request", "run is only available on a message action");
      }
      openPopovers.delete(popoverKey(surface, options.messageId));
      return settlePopover(surface, options, invoke("run", surface, options) as ActionResult);
    },
  };
}

/**
 * The permissions a `phone.*` call needs, checked the way the desktop broker checks them. The harness
 * reads only the actions and conditions that decide the permissions; the host validates the rules.
 */
function requiredPhonePermissions(method: string, args: Json): Permission[] {
  const required: Permission[] = ["phone:rules"];
  if (method === "phone.matches.page") {
    required.push("messages:read:all");
  }
  if (method === "phone.rules.set") {
    const rules = isJsonRecord(args) ? args.rules : undefined;
    if (!Array.isArray(rules)) {
      throw new HostCallError("invalid_args", "phone.rules.set needs a rules array");
    }
    const needs = phoneRuleNeeds(rules);
    if (needs.sends) required.push("phone:sends");
    if (needs.reads) required.push("messages:read:all");
  }
  return required;
}

/** Whether any rule holds or refuses sends, or reads message content. Entries that are not objects add nothing. */
function phoneRuleNeeds(rules: Json[]): { sends: boolean; reads: boolean } {
  let sends = false;
  let reads = false;
  for (const rule of rules) {
    if (!isJsonRecord(rule)) continue;
    const actions = Array.isArray(rule.actions) ? rule.actions : [];
    const conditions = Array.isArray(rule.conditions) ? rule.conditions : [];
    sends ||= actions.some((action) => action === "holdSend" || action === "refuseSend");
    reads ||=
      actions.includes("recordMatch") ||
      conditions.some((condition) => isJsonRecord(condition) && (condition.type === "address" || condition.type === "bodyContains"));
  }
  return { sends, reads };
}

/** Identifies one message action's popover: the action and the message it was opened for. */
function popoverKey(surface: SurfaceRef, messageId: string | undefined): string {
  return `${surface.id}\u0000${messageId ?? ""}`;
}

function declaredIds(manifest: PluginManifest): RegisteredIds {
  const contributes = manifest.contributes ?? {};
  return {
    views: (contributes.views ?? []).map((entry) => entry.id),
    conversationTabs: (contributes.conversationTabs ?? []).map((entry) => entry.id),
    messageActions: (contributes.messageActions ?? []).map((entry) => entry.id),
    composerActions: (contributes.composerActions ?? []).map((entry) => entry.id),
    settings: contributes.settings !== undefined,
  };
}

function describeMismatch(expected: RegisteredIds, actual: RegisteredIds): string | undefined {
  const problems: string[] = [];
  for (const key of ["views", "conversationTabs", "messageActions", "composerActions"] as const) {
    const want = [...expected[key]].sort().join(",");
    const got = [...actual[key]].sort().join(",");
    if (want !== got) {
      problems.push(`${key} expected [${want}] but registered [${got}]`);
    }
  }
  if (expected.settings !== actual.settings) {
    problems.push(`settings expected ${expected.settings} but registered ${actual.settings}`);
  }
  return problems.length > 0 ? problems.join("; ") : undefined;
}

function isTimeout(error: unknown): boolean {
  const code = (error as { code?: unknown } | null)?.code;
  const message = error instanceof Error ? error.message : "";
  return code === "ERR_SCRIPT_EXECUTION_TIMEOUT" || message.includes("Script execution timed out");
}

function isJsonRecord(value: unknown): value is { [key: string]: Json } {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

/** Serialized size of a JSON value; an absent value counts as null. */
function jsonBytes(value: unknown): number {
  return Buffer.byteLength(JSON.stringify(value ?? null), "utf8");
}

/** UTF-8 size of a string field; anything that is not a string counts as empty. */
function textBytes(value: unknown): number {
  return typeof value === "string" ? Buffer.byteLength(value, "utf8") : 0;
}
