import { expect, test, vi } from "vitest";

async function harness(factory: () => Promise<{
  HEAPU8: Uint8Array;
  _peppy_plugin_browser_prepare(control: number, archive: number): number;
  _peppy_plugin_browser_archive_ptr(): number;
  _peppy_plugin_browser_dispatch(): number;
  _peppy_plugin_browser_response_len(): number;
  _peppy_plugin_browser_clear_buffers(): void;
}>) {
  vi.resetModules();
  const listeners: Array<(event: MessageEvent) => void> = [];
  const scope = {
    addEventListener: vi.fn((_type: string, listener: (event: MessageEvent) => void) => listeners.push(listener)),
    removeEventListener: vi.fn(),
    close: vi.fn(),
  };
  vi.stubGlobal("self", scope);
  const { installPluginWorker } = await import("./plugin-worker");
  installPluginWorker(scope as unknown as DedicatedWorkerGlobalScope, factory);
  const channel = new MessageChannel();
  vi.spyOn(channel.port1, "close");
  listeners.at(-1)?.({ data: { kind: "attach" }, ports: [channel.port1] } as unknown as MessageEvent);
  return {
    scope,
    port: channel.port1,
    client: channel.port2,
    call: (request: unknown, transfer: Transferable[] = []) => new Promise<unknown>(resolve => {
      channel.port2.onmessage = event => resolve(event.data);
      channel.port2.postMessage(request, transfer);
    }),
    close: () => { channel.port1.close(); channel.port2.close(); vi.unstubAllGlobals(); },
  };
}

test("rejects transferred ports on a private request before module loading", async () => {
  const factory = vi.fn(async () => abi(new Uint8Array()));
  const worker = await harness(factory);
  const extra = new MessageChannel();
  expect(await worker.call({ requestId: 1, command: { op: "activate" } }, [extra.port1]))
    .toEqual({ requestId: 1, response: { ok: false, error: { code: "invalid_request" } } });
  expect(factory).not.toHaveBeenCalled();
  extra.port2.close();
  worker.close();
});

test("discards staged candidate when a later request envelope is rejected", async () => {
  const result = new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}');
  const instance = abi(result);
  const worker = await harness(async () => instance);
  await worker.call({ requestId: 1, command: { op: "discard_stage" } });
  expect(await worker.call({ requestId: 2, command: {}, extra: true }))
    .toEqual({ requestId: 2, response: { ok: false, error: { code: "invalid_request" } } });
  expect(instance._peppy_plugin_browser_dispatch).toHaveBeenCalledTimes(2);
  expect(new TextDecoder().decode(instance.HEAPU8.slice(8, 30))).toBe('{"op":"discard_stage"}');
  worker.close();
});

test("terminates if candidate discard is not acknowledged", async () => {
  const instance = abi(new TextEncoder().encode('{"ok":false,"error":{"code":"stale"}}'));
  const worker = await harness(async () => instance);
  await worker.call({ requestId: 1, command: { op: "discard_stage" } });
  expect(await worker.call({ requestId: 2, command: {}, extra: true }))
    .toEqual({ requestId: 2, response: { ok: false, error: { code: "worker_failed" } } });
  expect(worker.scope.close).toHaveBeenCalledOnce();
  worker.close();
});

function abi(bytes: Uint8Array) {
  const heap = new Uint8Array(4096);
  heap.set(bytes, 1000);
  return {
    HEAPU8: heap,
    _peppy_plugin_browser_prepare: vi.fn((_control: number, _archive: number) => 8),
    _peppy_plugin_browser_archive_ptr: vi.fn(() => 200),
    _peppy_plugin_browser_dispatch: vi.fn(() => 1000),
    _peppy_plugin_browser_response_len: vi.fn(() => bytes.length),
    _peppy_plugin_browser_clear_buffers: vi.fn(),
  };
}

test.each([
  ["undefined object value", { op: "retire", instance: undefined }],
  ["undefined array value", { op: "run", context: { values: [undefined] } }],
  ["sparse array", { op: "run", context: { values: Array(2) } }],
  ["nonfinite number", { op: "run", context: { value: NaN } }],
  ["infinity", { op: "run", context: { value: Infinity } }],
  ["date", { op: "run", context: { value: new Date(0) } }],
  ["map", { op: "run", context: { value: new Map() } }],
  ["typed array", { op: "run", context: { value: new Uint8Array([1]) } }],
  ["bigint", { op: "run", context: { value: 1n } }],
  ["cycle", (() => { const value: { self?: unknown } = {}; value.self = value; return { op: "run", context: value }; })()],
  ["array extra property", { op: "run", context: { values: Object.assign([1], { extra: true }) } }],
])("rejects non-JSON %s before Rust dispatch", async (_name, command) => {
  const instance = abi(new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}'));
  const factory = vi.fn(async () => instance);
  const worker = await harness(factory);
  expect(await worker.call({ requestId: 1, command }))
    .toEqual({ requestId: 1, response: { ok: false, error: { code: "invalid_request" } } });
  expect(factory).not.toHaveBeenCalled();
  expect(instance._peppy_plugin_browser_dispatch).not.toHaveBeenCalled();
  worker.close();
});

test.each([
  { op: "stage", signature: "x".repeat(8192) },
  { op: "run", context: { value: "x".repeat(2 * 1024 * 1024) } },
])("bounds control serialization before loading Rust", async command => {
  const instance = abi(new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}'));
  const factory = vi.fn(async () => instance);
  const worker = await harness(factory);
  expect(await worker.call({ requestId: 1, command }))
    .toEqual({ requestId: 1, response: { ok: false, error: { code: "limit" } } });
  expect(factory).not.toHaveBeenCalled();
  expect(instance._peppy_plugin_browser_dispatch).not.toHaveBeenCalled();
  worker.close();
});

test("preserves JSON values and escaped strings in control bytes", async () => {
  const instance = abi(new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}'));
  const worker = await harness(async () => instance);
  const command = { op: "run", context: { value: [null, true, 42, "é\n\ud800"] } };
  await worker.call({ requestId: 1, command });
  const length = new TextEncoder().encode(JSON.stringify(command)).byteLength;
  expect(new TextDecoder().decode(instance.HEAPU8.slice(8, 8 + length))).toBe(JSON.stringify(command));
  worker.close();
});

test("preserves negative zero in a storage reply's serialized control bytes", async () => {
  const instance = abi(new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}'));
  const worker = await harness(async () => instance);
  const command = { op: "resume_storage_get", instance: "1", generation: "2", nonce: "3",
    reply: { kind: "value", value: { nested: [-0, 0] } } };
  expect(await worker.call({ requestId: 1, command }))
    .toEqual({ requestId: 1, response: { ok: true, value: { kind: "discarded" } } });
  const expected = '{"op":"resume_storage_get","instance":"1","generation":"2","nonce":"3","reply":{"kind":"value","value":{"nested":[-0,0]}}}';
  expect(new TextDecoder().decode(instance.HEAPU8.slice(8, 8 + new TextEncoder().encode(expected).length))).toBe(expected);
  expect(instance._peppy_plugin_browser_dispatch).toHaveBeenCalledOnce();
  worker.close();
});

test("malformed serialization after staging dispatches only an acknowledged discard", async () => {
  const staged = { ok: true, value: { kind: "staged", manifest: validManifest, signer: "a".repeat(64), digest: "b".repeat(64) } };
  const stagedBytes = new TextEncoder().encode(JSON.stringify(staged));
  const discarded = new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}');
  const instance = abi(stagedBytes);
  const controls: string[] = [];
  let responseBytes = stagedBytes;
  instance._peppy_plugin_browser_dispatch.mockImplementation(() => {
    const control = new TextDecoder().decode(instance.HEAPU8.slice(8, 8 + controlLength));
    controls.push(control);
    responseBytes = controls.length === 1 ? stagedBytes : discarded;
    instance.HEAPU8.set(responseBytes, 1000);
    return 1000;
  });
  let controlLength = 0;
  instance._peppy_plugin_browser_prepare.mockImplementation((length: number) => { controlLength = length; return 8; });
  instance._peppy_plugin_browser_response_len.mockImplementation(() => responseBytes.length);
  const worker = await harness(async () => instance);
  expect(await worker.call({ requestId: 1, command: { op: "stage", signature: "signature" }, archive: new ArrayBuffer(1) }))
    .toEqual({ requestId: 1, response: staged });
  expect(await worker.call({ requestId: 2, command: { op: "activate", extra: undefined } }))
    .toEqual({ requestId: 2, response: { ok: false, error: { code: "invalid_request" } } });
  expect(controls).toEqual(['{"op":"stage","signature":"signature"}', '{"op":"discard_stage"}']);
  worker.close();
});

test.each([
  { ok: false, error: { code: ["stale"] } },
  { ok: false, error: { code: "stopped", reason: ["timeout"] } },
  { ok: true, value: { kind: "rendered", result: { status: "stopped", reason: ["timeout"] } } },
  { ok: true, value: { kind: "rendered", result: { status: "error", code: ["handler_threw"], message: "Plugin execution failed" } } },
])("terminates on non-string error discriminator %#", async response => {
  const instance = abi(new TextEncoder().encode(JSON.stringify(response)));
  const worker = await harness(async () => instance);
  expect(await worker.call({ requestId: 1, command: { op: "discard_stage" } }))
    .toEqual({ requestId: 1, response: { ok: false, error: { code: "worker_failed" } } });
  expect(worker.scope.close).toHaveBeenCalledOnce();
  worker.close();
});

test("closes an invalid initial attach without binding or loading", async () => {
  vi.resetModules();
  const listeners: Array<(event: MessageEvent) => void> = [];
  const scope = {
    addEventListener: vi.fn((_type: string, listener: (event: MessageEvent) => void) => listeners.push(listener)),
    removeEventListener: vi.fn(),
    close: vi.fn(),
  };
  vi.stubGlobal("self", scope);
  const { installPluginWorker } = await import("./plugin-worker");
  const factory = vi.fn(async () => abi(new Uint8Array()));
  installPluginWorker(scope as unknown as DedicatedWorkerGlobalScope, factory);
  const port = { close: vi.fn() };
  const attach = listeners.at(-1)!;
  attach({ data: { kind: "attach", extra: true }, ports: [port] } as unknown as MessageEvent);
  expect(scope.removeEventListener).toHaveBeenCalledWith("message", attach);
  expect(port.close).toHaveBeenCalledOnce();
  expect(scope.close).toHaveBeenCalledOnce();
  expect(factory).not.toHaveBeenCalled();
  vi.unstubAllGlobals();
});

test.each([
  { ok: true, value: { kind: "initialized" } },
  { ok: true, value: { kind: "expired" } },
  { ok: true, value: { kind: "retired" } },
  { ok: true, value: { kind: "discarded" } },
  { ok: true, value: { kind: "rendered", result: { status: "ok", tree: { version: 1, root: { type: "divider" } } } } },
  { ok: true, value: { kind: "action_completed", result: { status: "ok", result: { kind: "none" } } } },
  { ok: true, value: { kind: "storage_get", instance: "1", generation: "1", nonce: "1", key: "k", remainingMs: 1 } },
  { ok: false, error: { code: "stopped", reason: "timeout" } },
  { ok: false, error: { code: "stale" } },
])("accepts typed response %#", async response => {
  const instance = abi(new TextEncoder().encode(JSON.stringify(response)));
  const worker = await harness(async () => instance);
  expect(await worker.call({ requestId: 1, command: { op: "discard_stage" } })).toEqual({ requestId: 1, response });
  expect(worker.scope.close).not.toHaveBeenCalled();
  worker.close();
});

test.each(["loader", "trap", "pointer", "archive", "empty", "length", "utf8", "json", "heap"])(
  "terminates and sanitizes %s failures",
  async failure => {
    const bytes = new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}');
    const instance = abi(bytes);
    if (failure === "trap") instance._peppy_plugin_browser_dispatch.mockImplementation(() => { throw new Error("private trap"); });
    if (failure === "pointer") instance._peppy_plugin_browser_prepare.mockReturnValue(4095);
    if (failure === "archive") instance._peppy_plugin_browser_archive_ptr.mockReturnValue(4095);
    if (failure === "empty") instance._peppy_plugin_browser_response_len.mockReturnValue(0);
    if (failure === "length") instance._peppy_plugin_browser_response_len.mockReturnValue(2 * 1024 * 1024 + 1);
    if (failure === "utf8") instance.HEAPU8.set([0xff], 1000);
    if (failure === "json") instance.HEAPU8.set(new TextEncoder().encode("not json"), 1000);
    if (failure === "heap") instance.HEAPU8 = new Uint8Array(instance.HEAPU8.buffer, 1);
    const worker = await harness(async () => {
      if (failure === "loader") throw new Error("private loader failure");
      return instance;
    });
    const request = failure === "archive"
      ? { requestId: 7, command: { op: "stage", signature: "x" }, archive: new ArrayBuffer(2) }
      : { requestId: 7, command: { op: "discard_stage" } };
    expect(await worker.call(request))
      .toEqual({ requestId: 7, response: { ok: false, error: { code: "worker_failed" } } });
    expect(worker.scope.close).toHaveBeenCalledOnce();
    expect(worker.port.close).toHaveBeenCalledOnce();
    if (failure !== "loader") expect(instance._peppy_plugin_browser_clear_buffers).toHaveBeenCalledOnce();
    worker.close();
  },
);

test("uses the current heap after allocation and dispatch grow memory", async () => {
  const bytes = new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}');
  const instance = abi(bytes);
  instance._peppy_plugin_browser_prepare.mockImplementation(() => {
    instance.HEAPU8 = new Uint8Array(8192);
    return 8;
  });
  instance._peppy_plugin_browser_dispatch.mockImplementation(() => {
    expect(new TextDecoder().decode(instance.HEAPU8.slice(8, 30))).toBe('{"op":"discard_stage"}');
    instance.HEAPU8 = new Uint8Array(16384);
    instance.HEAPU8.set(bytes, 1000);
    return 1000;
  });
  const worker = await harness(async () => instance);
  expect(await worker.call({ requestId: 1, command: { op: "discard_stage" } }))
    .toEqual({ requestId: 1, response: { ok: true, value: { kind: "discarded" } } });
  worker.close();
});

test("loads once and queues requests in arrival order during initialization", async () => {
  const bytes = new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}');
  const instance = abi(bytes);
  let ready!: (module: typeof instance) => void;
  const factory = vi.fn(() => new Promise<typeof instance>(resolve => { ready = resolve; }));
  const worker = await harness(factory);
  const replies = new Promise<unknown[]>(resolve => {
    const values: unknown[] = [];
    worker.client.onmessage = event => { values.push(event.data); if (values.length === 2) resolve(values); };
  });
  worker.client.postMessage({ requestId: 1, command: { op: "discard_stage" } });
  worker.client.postMessage({ requestId: 2, command: { op: "discard_stage" } });
  await vi.waitFor(() => expect(factory).toHaveBeenCalledOnce());
  expect(instance._peppy_plugin_browser_dispatch).not.toHaveBeenCalled();
  ready(instance);
  expect(await replies).toMatchObject([{ requestId: 1 }, { requestId: 2 }]);
  expect(factory).toHaveBeenCalledOnce();
  expect(instance._peppy_plugin_browser_dispatch).toHaveBeenCalledTimes(2);
  worker.close();
});

test("does not dispatch a pending request after a port deserialization failure", async () => {
  const instance = abi(new TextEncoder().encode('{"ok":true,"value":{"kind":"discarded"}}'));
  let ready!: (module: typeof instance) => void;
  const factory = vi.fn(() => new Promise<typeof instance>(resolve => { ready = resolve; }));
  const worker = await harness(factory);
  const failed = worker.call({ requestId: 1, command: { op: "discard_stage" } });
  await vi.waitFor(() => expect(factory).toHaveBeenCalledOnce());
  worker.port.onmessageerror?.(new MessageEvent("messageerror"));
  expect(await failed).toEqual({ response: { ok: false, error: { code: "worker_failed" } } });
  ready(instance);
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(instance._peppy_plugin_browser_dispatch).not.toHaveBeenCalled();
  expect(worker.scope.close).toHaveBeenCalledOnce();
  worker.close();
});

test.each([
  { kind: "staged", manifest: { id: "x" }, signer: "a".repeat(64), digest: "b".repeat(64) },
  { kind: "rendered", result: { status: "ok", tree: {} } },
  { kind: "action_completed", result: { status: "ok", result: { kind: "arbitrary" } } },
  { kind: "rendered", result: { status: "error", code: "handler_threw", message: "private error" } },
  { kind: "storage_get", instance: "18446744073709551616", generation: "1", nonce: "1", key: "k", remainingMs: 1 },
])("terminates on malformed nested response $kind", async value => {
  const instance = abi(new TextEncoder().encode(JSON.stringify({ ok: true, value })));
  const worker = await harness(async () => instance);
  expect(await worker.call({ requestId: 1, command: { op: "discard_stage" } }))
    .toEqual({ requestId: 1, response: { ok: false, error: { code: "worker_failed" } } });
  expect(worker.scope.close).toHaveBeenCalledOnce();
  worker.close();
});

const validManifest = { id: "com.example.notes", name: "Notes", version: "1.0.0", apiVersion: 1,
  main: "main.js", permissions: [], origins: [], contributes: {} };

test.each([
  ["signer", "", "b".repeat(64)],
  ["digest", "a".repeat(64), ""],
])("rejects malformed staged %s independently", async (_field, signer, digest) => {
  const value = { kind: "staged", manifest: validManifest, signer, digest };
  const instance = abi(new TextEncoder().encode(JSON.stringify({ ok: true, value })));
  const worker = await harness(async () => instance);
  expect(await worker.call({ requestId: 1, command: { op: "discard_stage" } }))
    .toEqual({ requestId: 1, response: { ok: false, error: { code: "worker_failed" } } });
  expect(worker.scope.close).toHaveBeenCalledOnce();
  worker.close();
});

test("accepts staged response with both valid identities", async () => {
  const response = { ok: true, value: { kind: "staged", manifest: validManifest, signer: "a".repeat(64), digest: "b".repeat(64) } };
  const instance = abi(new TextEncoder().encode(JSON.stringify(response)));
  const worker = await harness(async () => instance);
  expect(await worker.call({ requestId: 1, command: { op: "discard_stage" } })).toEqual({ requestId: 1, response });
  worker.close();
});

test("rejects an invalid private request without loading the module", async () => {
  vi.resetModules();
  let attach: ((event: MessageEvent) => void) | undefined;
  const scope = {
    addEventListener: vi.fn((_type: string, listener: (event: MessageEvent) => void) => { attach = listener; }),
    removeEventListener: vi.fn(),
    close: vi.fn(),
  };
  vi.stubGlobal("self", scope);
  await import("./plugin-worker");
  const channel = new MessageChannel();
  attach?.({ data: { kind: "attach" }, ports: [channel.port1] } as unknown as MessageEvent);
  const reply = new Promise(resolve => { channel.port2.onmessage = event => resolve(event.data); });
  channel.port2.postMessage({ requestId: 1, command: {}, unexpected: true });
  expect(await reply).toEqual({ requestId: 1, response: { ok: false, error: { code: "invalid_request" } } });
  const archiveReply = new Promise(resolve => { channel.port2.onmessage = event => resolve(event.data); });
  channel.port2.postMessage({ requestId: 2, command: { op: "activate" }, archive: new ArrayBuffer(0) });
  expect(await archiveReply).toEqual({ requestId: 2, response: { ok: false, error: { code: "invalid_request" } } });
  channel.port1.close();
  channel.port2.close();
  vi.unstubAllGlobals();
});
