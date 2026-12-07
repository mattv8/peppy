import type { PluginManifest } from "@peppy/generated/plugins";

const MAX_CONTROL = 2 * 1024 * 1024;
const MAX_ARCHIVE = 32 * 1024 * 1024;
const MAX_STAGE_CONTROL = 8 * 1024;
const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

interface PluginModule {
  HEAPU8: Uint8Array;
  _peppy_plugin_browser_prepare(control: number, archive: number): number;
  _peppy_plugin_browser_archive_ptr(): number;
  _peppy_plugin_browser_dispatch(): number;
  _peppy_plugin_browser_response_len(): number;
  _peppy_plugin_browser_clear_buffers(): void;
}

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function exactKeys(value: Record<string, unknown>, required: string[], optional: string[] = []): boolean {
  return required.every(key => Object.hasOwn(value, key)) &&
    Object.keys(value).every(key => required.includes(key) || optional.includes(key));
}

function oneOf(value: unknown, options: readonly string[]): boolean {
  return typeof value === "string" && options.includes(value);
}

class ControlLimit extends Error {}

function serializeControl(value: unknown, limit: number): Uint8Array {
  const parts: string[] = [];
  const ancestors = new Set<object>();
  let bytes = 0;
  const append = (part: string) => {
    bytes += encoder.encode(part).byteLength;
    if (bytes > limit) throw new ControlLimit();
    parts.push(part);
  };
  const string = (text: string) => {
    if (text.length > limit) throw new ControlLimit();
    append(JSON.stringify(text));
  };
  const write = (item: unknown, depth: number): void => {
    if (depth > 128) throw new Error();
    if (item === null) { append("null"); return; }
    if (typeof item === "string") { string(item); return; }
    if (typeof item === "boolean") { append(item ? "true" : "false"); return; }
    if (typeof item === "number") {
      if (!Number.isFinite(item)) throw new Error();
      append(Object.is(item, -0) ? "-0" : JSON.stringify(item));
      return;
    }
    if (typeof item !== "object" || ancestors.has(item)) throw new Error();
    if (!Array.isArray(item) && Object.getPrototypeOf(item) !== Object.prototype &&
        Object.getPrototypeOf(item) !== null) throw new Error();
    ancestors.add(item);
    if (Array.isArray(item)) {
      if (item.length > limit) throw new ControlLimit();
      let count = 0;
      for (const key in item) {
        if (!Object.hasOwn(item, key) || key !== String(count++)) throw new Error();
      }
      if (count !== item.length) throw new Error();
      append("[");
      for (let index = 0; index < item.length; index++) {
        if (index) append(",");
        write(item[index], depth + 1);
      }
      append("]");
    } else {
      append("{");
      let first = true;
      for (const key in item) {
        if (!Object.hasOwn(item, key)) throw new Error();
        if (!first) append(",");
        first = false;
        string(key);
        append(":");
        write((item as Record<string, unknown>)[key], depth + 1);
      }
      append("}");
    }
    ancestors.delete(item);
  };
  write(value, 0);
  return encoder.encode(parts.join(""));
}

function tree(value: unknown): boolean {
  return object(value) && exactKeys(value, ["version", "root"]) && value.version === 1 &&
    object(value.root) && typeof value.root.type === "string";
}

const MANIFEST_REQUIRED = ["id", "name", "version", "apiVersion", "main", "permissions", "origins", "contributes"] satisfies readonly (keyof PluginManifest)[];
const MANIFEST_OPTIONAL = ["description", "author", "homepage", "icon"] satisfies readonly (keyof PluginManifest)[];

function manifest(value: unknown): boolean {
  return object(value) &&
    exactKeys(value, MANIFEST_REQUIRED, MANIFEST_OPTIONAL) &&
    [value.id, value.name, value.version, value.main].every(item => typeof item === "string" && item.length > 0) &&
    value.apiVersion === 1 && Array.isArray(value.permissions) && value.permissions.every(item => typeof item === "string") &&
    Array.isArray(value.origins) && value.origins.every(item => typeof item === "string") && object(value.contributes) &&
    MANIFEST_OPTIONAL.every(key => !Object.hasOwn(value, key) || typeof value[key] === "string");
}

function action(value: unknown): boolean {
  if (!object(value)) return false;
  switch (value.kind) {
    case "none": return exactKeys(value, ["kind"]);
    case "render": return exactKeys(value, ["kind", "tree"]) && tree(value.tree);
    case "insert": case "copy": return exactKeys(value, ["kind", "text"]) && typeof value.text === "string";
    case "open": return exactKeys(value, ["kind", "conversationId"]) && typeof value.conversationId === "string";
    case "notice": return exactKeys(value, ["kind", "tone", "text"]) &&
      typeof value.tone === "string" && ["info", "warning", "error"].includes(value.tone) && typeof value.text === "string";
    case "attach": return exactKeys(value, ["kind", "name", "mediaType", "bytesBase64"]) &&
      typeof value.name === "string" && typeof value.mediaType === "string" &&
      ["image/png", "image/jpeg", "image/webp"].includes(value.mediaType) && typeof value.bytesBase64 === "string";
    default: return false;
  }
}

function executionResult(value: unknown, successField: "tree" | "result"): boolean {
  if (!object(value)) return false;
  if (value.status === "ok") return exactKeys(value, ["status", successField]) &&
    (successField === "tree" ? tree(value.tree) : action(value.result));
  if (value.status === "stopped") return exactKeys(value, ["status", "reason"]) &&
    oneOf(value.reason, ["timeout", "memory", "trap", "too_many_timeouts", "invalid_output"]);
  return value.status === "error" && exactKeys(value, ["status", "code", "message"]) &&
    value.message === "Plugin execution failed" && oneOf(value.code, ["not_found", "not_enabled", "invalid_request", "invalid_output", "permission_denied", "unavailable", "locked", "handler_missing", "handler_threw"]);
}

function responseValid(value: unknown): boolean {
  if (!object(value)) return false;
  if (value.ok === false && exactKeys(value, ["ok", "error"]) && object(value.error)) {
    const error = value.error;
    if (error.code === "stopped") return exactKeys(error, ["code", "reason"]) &&
      oneOf(error.reason, ["timeout", "memory", "trap", "too_many_timeouts", "invalid_output"]);
    return exactKeys(error, ["code"]) && oneOf(error.code, ["invalid_request", "limit", "invalid_package", "busy", "candidate_mismatch", "stale", "runtime_error"]);
  }
  if (value.ok !== true || !exactKeys(value, ["ok", "value"]) || !object(value.value)) return false;
  const result = value.value;
  switch (result.kind) {
    case "initialized": case "expired": case "retired": case "discarded":
      return exactKeys(result, ["kind"]);
    case "staged":
      return exactKeys(result, ["kind", "manifest", "signer", "digest"]) && manifest(result.manifest) &&
        typeof result.signer === "string" && /^[0-9a-f]{64}$/.test(result.signer) &&
        typeof result.digest === "string" && /^[0-9a-f]{64}$/.test(result.digest);
    case "rendered":
      return exactKeys(result, ["kind", "result"]) && executionResult(result.result, "tree");
    case "action_completed":
      return exactKeys(result, ["kind", "result"]) && executionResult(result.result, "result");
    case "storage_get":
      return exactKeys(result, ["kind", "instance", "generation", "nonce", "key", "remainingMs"]) &&
        [result.instance, result.generation, result.nonce].every(id => typeof id === "string" &&
          /^[1-9][0-9]{0,19}$/.test(id) && BigInt(id) <= 18446744073709551615n) &&
        typeof result.key === "string" && Number.isInteger(result.remainingMs) &&
        (result.remainingMs as number) >= 0 && (result.remainingMs as number) <= 5000;
    default: return false;
  }
}

function heapRange(module: PluginModule, pointer: number, length: number): Uint8Array {
  const heap = module.HEAPU8;
  if (!(heap instanceof Uint8Array) || heap.byteOffset !== 0 || heap.byteLength !== heap.buffer.byteLength ||
      !Number.isSafeInteger(pointer) || pointer <= 0 || !Number.isSafeInteger(length) || length <= 0 ||
      pointer > heap.byteLength || length > heap.byteLength - pointer) throw new Error();
  return heap;
}

async function loadModule(): Promise<PluginModule> {
  const entry = "/core/peppy-plugin-browser.js";
  const imported = await import(/* @vite-ignore */ entry) as { default: (options: { locateFile(file: string): string }) => Promise<PluginModule> };
  return imported.default({ locateFile: file => {
    if (file !== "peppy_plugin_browser.wasm") throw new Error();
    return "/core/peppy_plugin_browser.wasm";
  } });
}

function dispatch(module: PluginModule, control: Uint8Array, archive?: ArrayBuffer): unknown {
  try {
    const controlPointer = module._peppy_plugin_browser_prepare(control.byteLength, archive?.byteLength ?? 0);
    heapRange(module, controlPointer, control.byteLength).set(control, controlPointer);
    if (archive && archive.byteLength) {
      const archivePointer = module._peppy_plugin_browser_archive_ptr();
      heapRange(module, archivePointer, archive.byteLength).set(new Uint8Array(archive), archivePointer);
    }
    const pointer = module._peppy_plugin_browser_dispatch();
    const length = module._peppy_plugin_browser_response_len();
    if (length > MAX_CONTROL) throw new Error();
    const bytes = heapRange(module, pointer, length).slice(pointer, pointer + length);
    const response: unknown = JSON.parse(decoder.decode(bytes));
    if (!responseValid(response)) throw new Error();
    return response;
  } finally {
    module._peppy_plugin_browser_clear_buffers();
  }
}

function discardStage(module: PluginModule): void {
  const response = dispatch(module, encoder.encode('{"op":"discard_stage"}'));
  if (!object(response) || response.ok !== true || !object(response.value) || response.value.kind !== "discarded") throw new Error();
}

export function installPluginWorker(scope: DedicatedWorkerGlobalScope, factory: () => Promise<PluginModule>): void {
function attach(event: MessageEvent): void {
  scope.removeEventListener("message", attach);
  if (!object(event.data) || !exactKeys(event.data, ["kind"]) || event.data.kind !== "attach" || event.ports.length !== 1) {
    for (const port of event.ports) port.close();
    scope.close();
    return;
  }
  const port = event.ports[0];
  let modulePromise: Promise<PluginModule> | undefined;
  let queue = Promise.resolve();
  let failed = false;
  port.onmessage = event => {
    queue = queue.then(async () => {
      if (failed) return;
      const request: unknown = event.data;
      const requestId = object(request) ? request.requestId : undefined;
      try {
        if (event.ports.length) for (const extraPort of event.ports) extraPort.close();
        if (!Number.isSafeInteger(requestId) || (requestId as number) <= 0) {
          if (modulePromise) {
            const module = await modulePromise;
            if (!failed) discardStage(module);
          }
          return;
        }
        const reject = async (code: "invalid_request" | "limit") => {
          if (modulePromise) {
            const module = await modulePromise;
            if (failed) return;
            discardStage(module);
          }
          port.postMessage({ requestId, response: { ok: false, error: { code } } });
        };
        if (event.ports.length !== 0 || !object(request) || !exactKeys(request, ["requestId", "command"], ["archive"]) ||
            !object(request.command) || (Object.hasOwn(request, "archive") &&
            (!(request.archive instanceof ArrayBuffer) || request.command.op !== "stage"))) {
          await reject("invalid_request");
          return;
        }
        let control: Uint8Array;
        if (request.archive instanceof ArrayBuffer && request.archive.byteLength > MAX_ARCHIVE) {
          await reject("limit");
          return;
        }
        try { control = serializeControl(request.command, request.command.op === "stage" ? MAX_STAGE_CONTROL : MAX_CONTROL); }
        catch (error) { await reject(error instanceof ControlLimit ? "limit" : "invalid_request"); return; }
        modulePromise ??= factory();
        const module = await modulePromise;
        if (failed) return;
        port.postMessage({ requestId, response: dispatch(module, control, request.archive as ArrayBuffer | undefined) });
      } catch {
        if (failed) return;
        failed = true;
        try { port.postMessage({ requestId, response: { ok: false, error: { code: "worker_failed" } } }); }
        finally { port.close(); scope.close(); }
      }
    });
  };
  port.onmessageerror = () => {
    if (failed) return;
    failed = true;
    try { port.postMessage({ response: { ok: false, error: { code: "worker_failed" } } }); }
    finally { port.close(); scope.close(); }
  };
  port.start();
}
scope.addEventListener("message", attach);
}
installPluginWorker(self as unknown as DedicatedWorkerGlobalScope, loadModule);
