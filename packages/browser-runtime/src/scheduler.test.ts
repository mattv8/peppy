import { afterEach, describe, expect, it, vi } from "vitest";
import { BrowserScheduler } from "./scheduler.js";
import { transferMedia } from "./scheduler-media.js";
import { CoreRejectedError } from "./core.js";
import { OriginTransport, TransportError } from "./transport.js";

describe("BrowserScheduler", () => {
  it("negotiates before producer work and advertises readiness only after replay", async () => {
    const calls: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        calls.push(`query:${command}`);
        if (command === "pending_uploads" || command === "pending_downloads") return [];
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "sync_work_status") return {};
        return [];
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    const transport = {
      json: async (path: string) => { calls.push(`http:${path}`); return { events: [] }; },
      upload: async () => undefined, download: async () => new Uint8Array(),
    };
    const retention = {
      prepareRound: async () => { calls.push("retention:negotiate"); return { negotiationResolved: true, protocolEnabled: true, dueExhausted: true }; },
      reconcile: async () => { calls.push("retention:reconcile"); return true; },
    };

    await new BrowserScheduler(session, transport, { retention: retention as never }).poll();

    expect(calls).toEqual(expect.arrayContaining(["retention:negotiate", "query:pending_outbox", "retention:reconcile", "http:/v1/events?after=0&limit=100"]));
    expect(calls.indexOf("retention:negotiate")).toBeLessThan(calls.indexOf("query:pending_outbox"));
    expect(calls.indexOf("retention:reconcile")).toBeGreaterThan(calls.indexOf("http:/v1/events?after=0&limit=100"));
  });

  it("acknowledges an outbox envelope only after its byte-identical upload succeeds", async () => {
    const calls: string[] = [];
    const envelope = { envelope_id: "envelope-1", purpose: "event", body: { ciphertext: "AQI=" } };
    const session = {
      query: async (command: string) => command === "pending_outbox" ? { envelopes: calls.includes("ack") ? [] : [envelope] } : { cursor: "0" },
      mutate: async (command: string) => { calls.push(command === "ack_outbox" ? "ack" : command); return { applied: 0, quarantined: 0, drained: 0 }; },
      hydrate: async () => undefined,
    };
    const sent: unknown[] = [];
    let releaseUpload!: () => void;
    let uploadStarted!: () => void;
    const uploadPending = new Promise<void>(resolve => { releaseUpload = resolve; });
    const started = new Promise<void>(resolve => { uploadStarted = resolve; });
    const transport = {
      json: async (_path: string, request: { body?: unknown }) => {
        if (request.body) {
          sent.push(request.body);
          uploadStarted();
          await uploadPending;
        }
        return { events: [] };
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    };
    const polling = new BrowserScheduler(session, transport).poll();
    await Promise.race([started, polling]);
    expect(sent).toEqual([envelope]);
    expect(calls).not.toContain("ack");
    releaseUpload();
    await polling;
    expect(calls).toContain("ack");
  });

  it("finishes an empty compacted snapshot without requesting a record page", async () => {
    const mutations: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "snapshot_progress") return { progress: null };
        throw new Error(command);
      },
      mutate: async (command: string) => {
        mutations.push(command);
        if (command === "begin_snapshot") return { generation: "7", highWater: "9", expectedRecords: "0", receivedRecords: "0", lastCursor: "0", serverCompactionGeneration: "3" };
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    const paths: string[] = [];
    const transport = {
      json: async (path: string) => {
        paths.push(path);
        if (path.startsWith("/v1/events")) throw new (await import("./transport.js")).TransportError("status", 409, "resync_required");
        return { high_water_cursor: "9", record_count: "0", compaction_supported: true, compaction_generation: "3" };
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    };
    await new BrowserScheduler(session, transport).poll();
    expect(mutations).toContain("finish_snapshot");
    expect(paths.some(path => path.startsWith("/v1/snapshot/records"))).toBe(false);
  });

  it("uploads only ciphertext and checkpoints the committed remote attachment", async () => {
    const mutations: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_uploads") return [{ id: "a", ciphertextBytes: 3 }];
        if (command === "_worker_attachment_retention_upload_classification") return { retentionClass: "protected", referenceTracking: false };
        if (command === "cipher_file") return { file: "client.db.media/cipher/a.ppss", ciphertextSha256: "abc" };
        if (command === "contact_photo_transfer_state") return { uploads: [] };
        return [];
      },
      mutate: async (command: string, args: unknown) => { mutations.push([command, args]); return {}; },
    };
    const uploads: Uint8Array[] = [];
    await transferMedia(session, {
      json: async (path: string) => path.endsWith("reserve") ? { attachment_id: "a" } : { attachment_id: "a", duplicate: false },
      upload: async (_path, bytes) => { uploads.push(bytes); },
      download: async () => new Uint8Array(),
    }, {
      readCiphertext: async () => new Uint8Array([1, 2, 3]),
      stageDownload: async () => "unused",
    }, new AbortController().signal);
    expect(uploads).toEqual([new Uint8Array([1, 2, 3])]);
    expect(mutations).toContainEqual(["mark_attachment_uploaded", { id: "a", remoteObjectId: "a" }]);
  });

  it("passes complete server roster and capability responses to the worker-only context command", async () => {
    const contexts: unknown[] = [];
    const devices = { devices: [{ device_id: "1d52c752-817c-4d92-a8d5-8ca7f361ab1a", role: "gateway", revoked: false }] };
    const capabilities = { capabilities: [{ device_id: "1d52c752-817c-4d92-a8d5-8ca7f361ab1a", simulator: false, capabilities: { sims: [{ subscription_id: "sim-1", sms: "available", mms: "available", mms_content_version: 2 }] } }] };
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        throw new Error(command);
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    const transport = {
      json: async (path: string) => path === "/v1/devices" ? devices : path === "/v1/capabilities" ? capabilities : { events: [] },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    };
    await new BrowserScheduler(session, transport).poll();
    expect(contexts).toEqual([{ devices, capabilities, connection: "connected", outboxRejected: false, syncCurrent: false, ownerPromotionSupported: false }]);
  });

  it("publishes sync currency only while the last pull is at the server head with every row applied", async () => {
    const state = { target: "5", received: "5", processed: "5", waiting: "0", pending: false, headAhead: false };
    const contexts: Record<string, unknown>[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: state.received };
        if (command === "sync_progress") return { receivedThrough: state.received, processedThrough: state.processed, waitingForKeys: state.waiting };
        if (command === "sync_work_status") return { pendingApply: state.pending };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        return [];
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    const transport = {
      json: async (path: string) => {
        if (path === "/v1/devices" || path === "/v1/capabilities") return path === "/v1/devices" ? { devices: [] } : { capabilities: [] };
        return { events: [], high_water_cursor: state.headAhead ? "6" : state.target, next_after: null };
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    };
    const scheduler = new BrowserScheduler(session, transport);
    const lastSyncCurrent = () => contexts.at(-1)?.syncCurrent;

    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(true);

    state.processed = "4";
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(false);

    state.processed = "5";
    state.waiting = "1";
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(false);

    state.waiting = "0";
    state.pending = true;
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(false);

    state.pending = false;
    state.headAhead = true;
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(false);

    state.headAhead = false;
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(true);
  });

  it("keeps sync currency for intentionally withheld snapshot history, and refuses every other processed gap", async () => {
    const state: { processed: string; waiting: string; pending: boolean; historyBlock?: string } = {
      processed: "4",
      waiting: "0",
      pending: false,
      historyBlock: "withheld",
    };
    const contexts: Record<string, unknown>[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "5" };
        if (command === "sync_progress") {
          return { receivedThrough: "5", processedThrough: state.processed, waitingForKeys: state.waiting, historyBlock: state.historyBlock };
        }
        if (command === "sync_work_status") return { pendingApply: state.pending };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        return [];
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    const transport = {
      json: async (path: string) => {
        if (path === "/v1/devices" || path === "/v1/capabilities") return path === "/v1/devices" ? { devices: [] } : { capabilities: [] };
        return { events: [], high_water_cursor: "5", next_after: null };
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    };
    const scheduler = new BrowserScheduler(session, transport);
    const lastSyncCurrent = () => contexts.at(-1)?.syncCurrent;

    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(true);

    state.historyBlock = "repairing";
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(false);

    state.historyBlock = "failed";
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(false);

    state.historyBlock = undefined;
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(false);

    state.historyBlock = "withheld";
    state.waiting = "2";
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(false);

    state.waiting = "0";
    state.pending = true;
    await scheduler.poll();
    expect(lastSyncCurrent()).toBe(false);
  });

  it("never reports sync currency when the round cannot reach the server", async () => {
    const contexts: Record<string, unknown>[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "5" };
        if (command === "sync_progress") return { receivedThrough: "5", processedThrough: "5", waitingForKeys: "0" };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        return [];
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    const transport = {
      json: async (path: string) => {
        if (path.startsWith("/v1/events")) return { events: [], high_water_cursor: "5", next_after: null };
        throw new TransportError("offline");
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    };

    const status = await new BrowserScheduler(session, transport).poll();

    expect(status.connection).toBe("offline");
    expect(contexts.every(context => context.syncCurrent !== true)).toBe(true);
  });

  it("reports gateway HTTP failures as offline server context", async () => {
    const contexts: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        return { uploads: [] };
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
      const scheduler = new BrowserScheduler(session, {
      json: async (path: string) => {
        if (path.startsWith("/v1/events")) throw new TransportError("status", 503, "busy");
        return {};
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "offline" });
    expect(contexts).toEqual([{ devices: null, capabilities: null, connection: "offline" }]);
  });

  it("preserves the prior connection status when a stopped poll is cancelled", async () => {
    let started!: () => void;
    const requested = new Promise<void>(resolve => { started = resolve; });
    const scheduler = new BrowserScheduler({
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_outbox" ? { envelopes: [] } : command === "pending_uploads" || command === "pending_downloads" ? [] : command === "contact_photo_transfer_state" ? { uploads: [] } : { cursor: "0" },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    }, {
      json: async (_path, request) => {
        started();
        await new Promise<void>(resolve => request.signal?.addEventListener("abort", () => resolve(), { once: true }));
        throw new (await import("./transport.js")).TransportError("cancelled");
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });

    const polling = scheduler.poll();
    await requested;
    scheduler.stop();
    const cancelled = expect(polling).rejects.toMatchObject({ kind: "cancelled" });
    await cancelled;
    expect(scheduler.status).toEqual({ connection: "offline" });
  });

  it("stages only exact-size downloaded ciphertext before checkpointed install", async () => {
    const mutations: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_uploads" ? [] : command === "pending_downloads" ? [{ id: "a", ciphertextBytes: 3, remoteObjectId: "remote-id" }] : command === "contact_photo_transfer_state" ? { uploads: [] } : [],
      mutate: async (command: string, args: unknown) => { mutations.push([command, args]); return {}; },
    };
    const staged: Uint8Array[] = [];
    await transferMedia(session, {
      json: async () => ({}),
      upload: async () => undefined,
      download: async () => new Uint8Array([1, 2, 3]),
    }, {
      readCiphertext: async () => new Uint8Array(),
      stageDownload: async bytes => { staged.push(bytes); return "download-uuid"; },
    }, new AbortController().signal);
    expect(staged).toEqual([new Uint8Array([1, 2, 3])]);
    expect(mutations).toEqual([["install_downloaded_attachment", { id: "a", source: "download-uuid" }]]);
  });

  it("does not stage a download whose byte count fails the core contract", async () => {
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_uploads" ? [] : command === "contact_photo_transfer_state" ? { uploads: [] } : [{ id: "a", ciphertextBytes: 3, remoteObjectId: "remote-id" }],
      mutate: async () => ({}),
    };
    let staged = false;
    const result = await transferMedia(session, {
      json: async () => ({}), upload: async () => undefined, download: async () => new Uint8Array([1, 2]),
    }, {
      readCiphertext: async () => new Uint8Array(), stageDownload: async () => { staged = true; return "download-uuid"; },
    }, new AbortController().signal);
    expect(staged).toBe(false);
    expect(result.failedIds).toEqual(["a"]);
  });

  it("continues replay after a rejected outbox envelope without acknowledging it", async () => {
    const mutations: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_outbox" ? { envelopes: [{ envelope_id: "outbox-1", purpose: "event" }] } : command === "receive_cursor" ? { cursor: "0" } : { uploads: [] },
      mutate: async (command: string) => { mutations.push(command); return { applied: 0, quarantined: 0, drained: 0 }; },
    };
    let replayed = false;
    await new BrowserScheduler(session, {
      json: async (path: string) => {
        if (path === "/v1/events") throw new (await import("./transport.js")).TransportError("status", 400, "invalid_event");
        if (path.startsWith("/v1/events?")) return { events: [{ cursor: "1", envelope: {} }], next_after: null };
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    }).poll();
    replayed = mutations.includes("ingest_batch");
    expect(mutations).not.toContain("ack_outbox");
    expect(replayed).toBe(true);
  });

  it("treats an outbox 401 as fatal revocation without acknowledging or replaying", async () => {
    const mutations: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_outbox" ? { envelopes: [{ envelope_id: "outbox-1", purpose: "event" }] } : command === "receive_cursor" ? { cursor: "0" } : { uploads: [] },
      mutate: async (command: string) => { mutations.push(command); return { applied: 0, quarantined: 0, drained: 0 }; },
    };
      const scheduler = new BrowserScheduler(session, {
      json: async (path: string) => {
        if (path === "/v1/events") throw new TransportError("revoked");
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "revoked" });
    expect(mutations).not.toContain("ack_outbox");
    expect(mutations).not.toContain("ingest");
  });

  it.each([403, 502])("does not classify a bodiless %i proxy failure as revoked or acknowledge its envelope", async status => {
    const mutations: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_outbox" ? { envelopes: [{ envelope_id: "outbox-1", purpose: "event" }] } : command === "receive_cursor" ? { cursor: "0" } : { uploads: [] },
      mutate: async (command: string) => { mutations.push(command); return { applied: 0, quarantined: 0, drained: 0 }; },
    };
      const result = await new BrowserScheduler(session, {
      json: async (path: string) => {
        if (path === "/v1/events") throw new TransportError("status", status);
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    }).poll();

    expect(result.connection).not.toBe("revoked");
    expect(mutations).not.toContain("ack_outbox");
  });

  it.each([403, 409])("reports a coded %i outbox refusal as connected with a sanitized outbox-rejected flag", async status => {
    const mutations: Array<[string, Record<string, unknown>]> = [];
    const contexts: Record<string, unknown>[] = [];
    const events = [{ cursor: "1", envelope: {} }];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [{ envelope_id: "outbox-1", purpose: "event" }] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        return { uploads: [] };
      },
      mutate: async (command: string, args: Record<string, unknown>) => { mutations.push([command, args]); return { applied: 0, quarantined: 0, drained: 0 }; },
    };
      const result = await new BrowserScheduler(session, {
      json: async (path: string) => {
        if (path === "/v1/events") throw new TransportError("status", status, "blocked");
        if (path.startsWith("/v1/events?")) return { events, next_after: null };
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    }).poll();

    expect(result).toEqual({ connection: "connected" });
    expect(mutations.map(([command]) => command)).not.toContain("ack_outbox");
    expect(mutations).toContainEqual(["ingest_batch", { events }]);
    expect(contexts.at(-1)).toMatchObject({ connection: "connected", outboxRejected: true });
    expect(JSON.stringify(contexts)).not.toContain(String(status));
  });

  it("clears the outbox-rejected flag after the next pass delivers the envelope", async () => {
    let refusing = true;
    const acked: string[] = [];
    const contexts: Record<string, unknown>[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: acked.length > 0 ? [] : [{ envelope_id: "outbox-1", purpose: "event" }] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        return { uploads: [] };
      },
      mutate: async (command: string, args: Record<string, unknown>) => {
        if (command === "ack_outbox") acked.push(String(args.envelopeId));
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
      const scheduler = new BrowserScheduler(session, {
      json: async (path: string, request: { method: string }) => {
        if (path === "/v1/events" && request.method === "POST" && refusing) throw new TransportError("status", 403, "blocked");
        if (path === "/v1/events" && request.method === "POST") return {};
        if (path.startsWith("/v1/events?")) return { events: [], next_after: null };
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    });

    await scheduler.poll();
    expect(contexts.at(-1)).toMatchObject({ outboxRejected: true });
    refusing = false;
    await scheduler.poll();
    expect(acked).toEqual(["outbox-1"]);
    expect(contexts.at(-1)).toMatchObject({ connection: "connected", outboxRejected: false });
  });

  it("does not flag a code-less 403 proxy refusal as an outbox rejection", async () => {
    const contexts: Record<string, unknown>[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [{ envelope_id: "outbox-1", purpose: "event" }] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        return { uploads: [] };
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
      const result = await new BrowserScheduler(session, {
      json: async (path: string) => {
        if (path === "/v1/events") throw new TransportError("status", 403);
        if (path.startsWith("/v1/events?")) return { events: [], next_after: null };
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    }).poll();

    expect(result.connection).not.toBe("revoked");
    expect(contexts.at(-1)).toMatchObject({ outboxRejected: false });
  });

  it("keeps an outbox 401 fatal without publishing an outbox-rejected context", async () => {
    const contexts: Record<string, unknown>[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [{ envelope_id: "outbox-1", purpose: "event" }] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        return { uploads: [] };
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
      const result = await new BrowserScheduler(session, {
      json: async (path: string) => {
        if (path === "/v1/events") throw new TransportError("revoked");
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    }).poll();

    expect(result).toEqual({ connection: "revoked" });
    expect(contexts.some(context => context.outboxRejected === true)).toBe(false);
  });

  it("reports revoked to the settle hook for a directly requested poll", async () => {
    const onPollSettled = vi.fn();
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [{ envelope_id: "outbox-1", purpose: "event" }] };
        if (command === "receive_cursor") return { cursor: "0" };
        return { uploads: [] };
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    const fetch = vi.fn(async () => new Response(null, { status: 401 }));
    const transport = new OriginTransport({ origin: "https://peppy.test", deviceToken: () => "a".repeat(96), fetch });
    const scheduler = new BrowserScheduler(session, {
      json: transport.json.bind(transport), upload: async () => undefined, download: async () => new Uint8Array(),
    }, { onPollSettled });

    expect(await scheduler.poll()).toEqual({ connection: "revoked" });
    expect(fetch).toHaveBeenCalled();
    expect(onPollSettled).toHaveBeenCalledOnce();
    expect(onPollSettled).toHaveBeenCalledWith({ connection: "revoked" });
  });

  it("publishes a clean connected context when the outbox is empty", async () => {
    const contexts: Record<string, unknown>[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
        return { uploads: [] };
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    const result = await new BrowserScheduler(session, { json: async () => ({ events: [] }), upload: async () => undefined, download: async () => new Uint8Array() }).poll();

    expect(result).toEqual({ connection: "connected" });
    expect(contexts.at(-1)).toMatchObject({ connection: "connected", outboxRejected: false });
  });

  it("continues with later uploads after one attachment fails", async () => {
    const marked: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_uploads") return [{ id: "bad", ciphertextBytes: 1 }, { id: "good", ciphertextBytes: 1 }];
        if (command === "_worker_attachment_retention_upload_classification") return { retentionClass: "protected", referenceTracking: false };
        if (command === "contact_photo_transfer_state") return { uploads: [] };
        if (command === "cipher_file") return { file: String(args.id), ciphertextSha256: "hash" };
        return [];
      },
      mutate: async (command: string, args: Record<string, unknown>) => { if (command === "mark_attachment_uploaded") marked.push(String(args.id)); return {}; },
    };
    const result = await transferMedia(session, {
      json: async (path: string, request: { body?: unknown }) => {
        if (path.endsWith("reserve")) {
          const id = (request.body as { attachment_id: string }).attachment_id;
          if (id === "bad") throw new (await import("./transport.js")).TransportError("status", 400, "invalid");
          return { attachment_id: id };
        }
        return { attachment_id: "good", duplicate: false };
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    }, { readCiphertext: async () => new Uint8Array([1]), stageDownload: async () => "unused" }, new AbortController().signal);
    expect(result.failedIds).toEqual(["bad"]);
    expect(marked).toEqual(["good"]);
  });

  it("probes finalize after a reservation conflict and restores a lost upload checkpoint", async () => {
    const mutations: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_uploads" ? [{ id: "a", ciphertextBytes: 1 }] : command === "pending_downloads" ? [] : command === "contact_photo_transfer_state" ? { uploads: [] } : command === "_worker_attachment_retention_upload_classification" ? { retentionClass: "protected", referenceTracking: false } : { file: "a", ciphertextSha256: "hash" },
      mutate: async (command: string, args: Record<string, unknown>) => { mutations.push([command, args]); return {}; },
    };
    const paths: string[] = [];
    await transferMedia(session, {
      json: async (path: string) => {
        paths.push(path);
        if (path.endsWith("reserve")) throw new (await import("./transport.js")).TransportError("status", 409, "attachment_reservation_conflict");
        return { attachment_id: "a", duplicate: true };
      }, upload: async () => { throw new Error("must not re-upload"); }, download: async () => new Uint8Array(),
    }, { readCiphertext: async () => new Uint8Array([1]), stageDownload: async () => "unused" }, new AbortController().signal);
    expect(paths).toEqual(["/v1/attachments/reserve", "/v1/attachments/a/finalize"]);
    expect(mutations).toContainEqual(["mark_attachment_uploaded", { id: "a", remoteObjectId: "a" }]);
  });

  it("does not acknowledge an upload whose reservation response names another attachment", async () => {
    const mutations: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_uploads" ? [{ id: "a", ciphertextBytes: 1 }] : command === "pending_downloads" ? [] : command === "contact_photo_transfer_state" ? { uploads: [] } : command === "_worker_attachment_retention_upload_classification" ? { retentionClass: "protected", referenceTracking: false } : { file: "a", ciphertextSha256: "hash" },
      mutate: async (command: string) => { mutations.push(command); return {}; },
    };
    const result = await transferMedia(session, {
      json: async () => ({ attachment_id: "other" }), upload: async () => undefined, download: async () => new Uint8Array(),
    }, { readCiphertext: async () => new Uint8Array([1]), stageDownload: async () => "unused" }, new AbortController().signal);
    expect(result.failedIds).toEqual(["a"]);
    expect(mutations).not.toContain("mark_attachment_uploaded");
  });

  it("cleans a staged download when core installation rejects it", async () => {
    let cleaned: string | undefined;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_uploads" ? [] : command === "pending_downloads" ? [{ id: "a", ciphertextBytes: 1, remoteObjectId: "remote" }] : command === "contact_photo_transfer_state" ? { uploads: [] } : [],
      mutate: async () => { throw new Error("core rejected"); },
    };
    const result = await transferMedia(session, { json: async () => ({}), upload: async () => undefined, download: async () => new Uint8Array([1]) }, {
      readCiphertext: async () => new Uint8Array(), stageDownload: async () => "staged", cleanupStagedDownload: async source => { cleaned = source; },
    }, new AbortController().signal);
    expect(result.failedIds).toEqual(["a"]);
    expect(cleaned).toBe("staged");
  });

  it("does not issue media effects after cancellation", async () => {
    const controller = new AbortController();
    controller.abort();
    let queried = false;
    await expect(transferMedia({ query: async () => { queried = true; return []; }, mutate: async () => ({}), hydrate: async () => undefined }, {
      json: async () => ({}), upload: async () => undefined, download: async () => new Uint8Array(),
    }, { readCiphertext: async () => new Uint8Array(), stageDownload: async () => "unused" }, controller.signal)).rejects.toMatchObject({ kind: "cancelled" });
    expect(queried).toBe(false);
  });

  it("retries a deferred attachment only after retryAttachment clears its failure state", async () => {
    let attempts = 0;
    let uploaded = false;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "pending_uploads") return uploaded ? [] : [{ id: "a", ciphertextBytes: 1 }];
        if (command === "_worker_attachment_retention_upload_classification") return { retentionClass: "protected", referenceTracking: false };
        if (command === "pending_downloads") return [];
        if (command === "contact_photo_transfer_state") return { uploads: [] };
        if (command === "cipher_file") return { file: "a", ciphertextSha256: "hash" };
        if (command === "receive_cursor") return { cursor: "0" };
        return {};
      },
      mutate: async (command: string) => { if (command === "mark_attachment_uploaded") uploaded = true; return { applied: 0, quarantined: 0, drained: 0 }; },
    };
    const scheduler = new BrowserScheduler(session, {
      json: async (path: string) => {
        if (path.endsWith("reserve")) {
          attempts += 1;
          if (attempts === 1) throw new (await import("./transport.js")).TransportError("status", 503, "busy");
          return { attachment_id: "a" };
        }
        if (path.endsWith("finalize")) return { attachment_id: "a", duplicate: false };
        if (path.startsWith("/v1/events")) return { events: [] };
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    }, { media: { readCiphertext: async () => new Uint8Array([1]), stageDownload: async () => "unused" } });
    await scheduler.poll();
    await scheduler.poll();
    expect(attempts).toBe(1);
    scheduler.retryAttachment("a");
    await scheduler.poll();
    expect(attempts).toBe(2);
    expect(uploaded).toBe(true);
  });

  it("skips idle apply checkpoints until the protocol reports projection work", async () => {
    const mutations: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_outbox" ? { envelopes: [] } : command === "receive_cursor" ? { cursor: "0" } : { uploads: [] },
      mutate: async (command: string) => { mutations.push(command); return { applied: 0, quarantined: 0, drained: 0 }; },
    };
    await new BrowserScheduler(session, { json: async () => ({ events: [] }), upload: async () => undefined, download: async () => new Uint8Array() }).poll();
    expect(mutations).not.toContain("apply_pending");
  });

  it("captures trusted proof context immediately before replay and preserves explicit next_after presence", async () => {
    const calls: string[] = [];
    const attemptId = "018f2c5e-6a3b-7c4d-8e5f-0123456789ab";
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        calls.push(`query:${command}`);
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "_worker_history_search_sync_context") return { startedAtMs: 10, snapshotGeneration: 2 };
        if (command === "sync_work_status") return { pendingApply: false };
        return {};
      },
      mutate: async (command: string, args: Record<string, unknown>) => {
        calls.push(`mutate:${command}`);
        if (command === "_worker_history_search_work") return { kind: "wait" };
        if (command === "_worker_observe_history_search_sync") {
          expect(args).toEqual({ attemptId, facts: { proof: {
            context: { startedAtMs: 10, snapshotGeneration: 2 },
            highWaterCursor: "9", nextAfterPresent: true, terminalNextAfter: true,
          } } });
        }
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    const scheduler = new BrowserScheduler(session, {
      json: async path => {
        calls.push(`http:${path}`);
        if (path.startsWith("/v1/events")) return { events: [], high_water_cursor: "9", next_after: null };
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    });
    scheduler.trackHistorySearch(attemptId);
    await scheduler.poll();
    expect(calls.indexOf("query:_worker_history_search_sync_context")).toBeLessThan(calls.findIndex(call => call.startsWith("http:/v1/events")));
    expect(calls).toContain("mutate:_worker_observe_history_search_sync");
  });

  it("dispatches scheduler-driven advance_search_index without reading generation", async () => {
    const attemptId = "018f2c5e-6a3b-7c4d-8e5f-0123456789ab";
    let generation = 0;
    let workSteps = 0;
    const mutations: Array<[string, Record<string, unknown>]> = [];
    const session = {
      hydrate: async () => undefined,
      get generation() { throw new Error("scheduler must not read generation"); },
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        if (command === "_worker_history_search_sync_context") return { startedAtMs: 0, snapshotGeneration: 0 };
        return {};
      },
      mutate: async (command: string, args: Record<string, unknown>) => {
        mutations.push([command, args]);
        if (command === "_worker_history_search_work") {
          workSteps += 1;
          return workSteps <= 2 ? { kind: "advanceIndex", limit: 100 } : { kind: "wait" };
        }
        if (command === "advance_search_index") { generation += 1; return { indexState: "indexing" }; }
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    const scheduler = new BrowserScheduler(session as never, {
      json: async (path: string) => {
        if (path.startsWith("/v1/events")) return { events: [], high_water_cursor: "0", next_after: null };
        return {};
      }, upload: async () => undefined, download: async () => new Uint8Array(),
    });
    scheduler.trackHistorySearch(attemptId);
    await scheduler.poll();
    expect(mutations.filter(([command]) => command === "advance_search_index")).toEqual([
      ["advance_search_index", { budgetRows: 100 }],
      ["advance_search_index", { budgetRows: 100 }],
    ]);
    expect(generation).toBe(2);
  });

  it("keeps a server epoch manual, then rotates and wakes only after explicit success", async () => {
    let woke = 0;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "_worker_identity_metadata") return { vaultId: "vault", deviceId: "device" };
        if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
        if (command === "compaction_status") return { server_supported: false, server_active: false };
        if (command === "sync_work_status") return { pendingSeal: false, pendingApply: false, pendingSnapshot: false };
        if (command === "contact_photo_transfer_state") return { uploads: [], registrations: [], reclaims: [] };
        if (command === "contact_repair_status") return { repairRequired: false };
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        return {};
      },
      mutate: async () => ({ backfill_complete: true, processed: 0 }),
    };
    const transport = {
      discard: async () => undefined,
      json: async (path: string) => {
        if (path === "/v1/vault") return { vault_id: "vault", device_id: "device", key_epoch: 2, profile_fingerprint: "next", public_key_profile: { key_epoch: 2 }, encrypted_vault_check_header: btoa("{}") };
        if (path === "/v1/snapshot") return { compaction_supported: false };
        if (path.startsWith("/v1/events")) return { events: [] };
        return {};
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    };
    const scheduler = new BrowserScheduler(session, transport, {
      rotateEpoch: async profile => expect(profile).toEqual({ key_epoch: 2 }),
      onEpochUnlocked: () => { woke += 1; },
    });
    await scheduler.poll();
    expect(scheduler.epochStatus?.state).toBe("epoch-mismatch");
    await scheduler.unlockNewEpoch("manual-passphrase");
    expect(scheduler.epochStatus?.state).toBe("current");
    expect(woke).toBe(1);
  });

  it("checkpoints one 100-event replay page before applying it", async () => {
    const mutations: [string, Record<string, unknown>][] = [];
    const events = Array.from({ length: 100 }, (_, index) => ({ cursor: String(index + 1), envelope: { index } }));
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string, args: Record<string, unknown>) => {
        mutations.push([command, args]);
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events, next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }).poll();

    const ingest = mutations.filter(([command]) => command === "ingest_batch");
    expect(ingest).toEqual([["ingest_batch", { events }]]);
    expect(mutations.map(([command]) => command)).toContain("apply_pending");
    expect(mutations.findIndex(([command]) => command === "apply_pending")).toBeGreaterThan(mutations.findIndex(([command]) => command === "ingest_batch"));
  });

  it("continues replaying past the page cap until it receives a short page", async () => {
    let receiveCursor = "0";
    let replayRequests = 0;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: receiveCursor };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string, args: Record<string, unknown>) => {
        if (command === "ingest_batch") {
          const events = args.events as Array<{ cursor: string }>;
          receiveCursor = events.at(-1)!.cursor;
        }
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    await new BrowserScheduler(session, {
      json: async path => {
        if (!path.startsWith("/v1/events")) return {};
        replayRequests += 1;
        const eventCount = replayRequests <= 20 ? 100 : 1;
        const start = Number(receiveCursor);
        return {
          events: Array.from({ length: eventCount }, (_, index) => ({ cursor: String(start + index + 1), envelope: {} })),
          next_after: eventCount === 100 ? String(start + eventCount) : null,
        };
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }).poll();

    expect(replayRequests).toBe(21);
    expect(receiveCursor).toBe("2001");
  });

  it("stops replaying at the page cap when the receive cursor does not advance", async () => {
    let replayRequests = 0;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    await new BrowserScheduler(session, {
      json: async path => {
        if (!path.startsWith("/v1/events")) return {};
        replayRequests += 1;
        return {
          events: Array.from({ length: 100 }, (_, index) => ({ cursor: String(index + 1), envelope: {} })),
          next_after: "100",
        };
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }).poll();

    expect(replayRequests).toBe(20);
  });

  it("honors cancellation before starting another capped replay", async () => {
    let replayRequests = 0;
    let scheduler: BrowserScheduler;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: String(replayRequests * 100) };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    scheduler = new BrowserScheduler(session, {
      json: async path => {
        if (!path.startsWith("/v1/events")) return {};
        replayRequests += 1;
        if (replayRequests === 20) scheduler.stop();
        const start = (replayRequests - 1) * 100;
        return {
          events: Array.from({ length: 100 }, (_, index) => ({ cursor: String(start + index + 1), envelope: {} })),
          next_after: String(start + 100),
        };
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });

    await expect(scheduler.poll()).rejects.toMatchObject({ kind: "cancelled" });
    expect(replayRequests).toBe(20);
  });

  it("publishes exact replay cursors only after durable ingest and apply checkpoints", async () => {
    const mutations: string[] = [];
    const progress = [] as Array<{ phase: string; receivedThrough: string; processedThrough: string; targetHighWater?: string }>;
    let applied = false;
    let applySteps = 0;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "sync_progress") return applied
          ? { receivedThrough: "2", processedThrough: "2", waitingForKeys: "0" }
          : { receivedThrough: "2", processedThrough: "0", waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string) => {
        mutations.push(command);
        if (command === "apply_pending") {
          applySteps += 1;
          if (applySteps > 1) return { applied: 0, quarantined: 0, drained: 0 };
          applied = true;
          return { applied: 2, quarantined: 0, drained: 0 };
        }
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [{ cursor: "1", envelope: {} }, { cursor: "2", envelope: {} }], high_water_cursor: "2", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }, { onProgress: value => progress.push(value) }).poll();

    expect(mutations.slice(0, 3)).toEqual(["ingest_batch", "_worker_observe_replay_head", "apply_pending"]);
    expect(progress).toEqual([
      { phase: "receiving", receivedThrough: "2", processedThrough: "0", targetHighWater: "2" },
      { phase: "current", receivedThrough: "2", processedThrough: "2", targetHighWater: "2" },
    ]);
  });

  it("reports waiting-for-keys without claiming replay is current", async () => {
    const progress: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "sync_progress") return { receivedThrough: "1", processedThrough: "0", waitingForKeys: "1" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string) => command === "apply_pending"
        ? { applied: 0, quarantined: 0, drained: 0 }
        : { applied: 0, quarantined: 0, drained: 0 },
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [{ cursor: "1", envelope: {} }], high_water_cursor: "1", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }, { onProgress: value => progress.push(value.phase) }).poll();

    expect(progress).toEqual(["waitingForKeys"]);
  });

  it("settles an empty caught-up page to current instead of leaving receiving", async () => {
    const progress: string[] = [];
    const heads: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "5" };
        if (command === "sync_progress") return { receivedThrough: "5", processedThrough: "5", waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string, args: unknown) => {
        if (command === "_worker_observe_replay_head") heads.push(args);
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [], high_water_cursor: "5", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }, { onProgress: value => progress.push(value.phase) }).poll();

    expect(progress).toEqual(["current"]);
    expect(heads).toEqual([{ highWaterCursor: "5" }]);
  });

  it("settles a duplicates-only page to current after its ingest checkpoint", async () => {
    const mutations: string[] = [];
    const progress: Array<{ phase: string; receivedThrough: string; processedThrough: string }> = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "2" };
        if (command === "sync_progress") return { receivedThrough: "2", processedThrough: "2", waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string) => {
        mutations.push(command);
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [{ cursor: "1", envelope: {} }, { cursor: "2", envelope: {} }], high_water_cursor: "2", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }, { onProgress: value => progress.push(value) }).poll();

    expect(mutations).toContain("ingest_batch");
    expect(progress.map(value => value.phase)).toEqual(["receiving", "current"]);
    expect(progress.at(-1)).toEqual({ phase: "current", receivedThrough: "2", processedThrough: "2", targetHighWater: "2" });
  });

  it("settles a quarantine-only page to current once apply reports the work done", async () => {
    const progress: string[] = [];
    let applyCalls = 0;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "1" };
        if (command === "sync_progress") return { receivedThrough: "1", processedThrough: "1", waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string) => {
        if (command !== "apply_pending") return {};
        applyCalls += 1;
        return applyCalls === 1 ? { applied: 0, quarantined: 1, drained: 0 } : { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [{ cursor: "1", envelope: {} }], high_water_cursor: "1", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }, { onProgress: value => progress.push(value.phase) }).poll();

    expect(applyCalls).toBeGreaterThan(0);
    expect(progress.at(-1)).toBe("current");
  });

  it("continues draining after a superseded-only apply page", async () => {
    let applyCalls = 0;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "1" };
        if (command === "sync_progress") return { receivedThrough: "1", processedThrough: "1", waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string) => {
        if (command !== "apply_pending") return {};
        applyCalls += 1;
        return { applied: 0, quarantined: 0, drained: 0, superseded: applyCalls === 1 ? 1 : 0 };
      },
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [{ cursor: "1", envelope: {} }], high_water_cursor: "1", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }).poll();
    expect(applyCalls).toBeGreaterThanOrEqual(2);
  });

  it("keeps the page applying while pending apply work remains, even when frontiers match the target", async () => {
    const progress: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "2" };
        if (command === "sync_progress") return { receivedThrough: "2", processedThrough: "2", waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: true };
        return [];
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [{ cursor: "1", envelope: {} }, { cursor: "2", envelope: {} }], high_water_cursor: "2", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }, { onProgress: value => progress.push(value.phase) }).poll();

    expect(progress).toEqual(["receiving", "applying"]);
  });

  it("never publishes a post-checkpoint phase when apply fails after ingest", async () => {
    const progress: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "sync_progress") return { receivedThrough: "1", processedThrough: "1", waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string) => {
        if (command === "apply_pending") throw new Error("apply failed");
        return {};
      },
    };
    await expect(new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [{ cursor: "1", envelope: {} }], high_water_cursor: "1", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }, { onProgress: value => progress.push(value.phase) }).poll()).resolves.toEqual({ connection: "error" });

    expect(progress).toEqual(["receiving"]);
  });

  it("splits replay batches by encoded dispatch size without reordering events", async () => {
    const batches: unknown[][] = [];
    const events = Array.from({ length: 3 }, (_, index) => ({ cursor: String(index + 1), envelope: { payload: "x".repeat(3_000_000) } }));
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_outbox" ? { envelopes: [] } : command === "receive_cursor" ? { cursor: "0" } : command === "sync_work_status" ? { pendingApply: false } : [],
      mutate: async (command: string, args: Record<string, unknown>) => {
        if (command === "ingest_batch") batches.push(args.events as unknown[]);
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events, next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }).poll();

    expect(batches.map(batch => batch.length)).toEqual([2, 1]);
    expect(batches.flat().map(event => (event as { cursor: string }).cursor)).toEqual(["1", "2", "3"]);
    for (const batch of batches) {
      expect(new TextEncoder().encode(JSON.stringify({ command: "ingest_batch", args: { events: batch } })).byteLength).toBeLessThanOrEqual(8 * 1024 * 1024 - 64 * 1024);
    }
  });

  it.each([
    ["ASCII", (n: number) => "x".repeat(n)],
    ["multi-byte UTF-8", (n: number) => "é".repeat(Math.floor(n / 2)) + "x".repeat(n % 2)],
  ])("packs replay batches to the exact dispatch byte boundary (%s)", async (_label, payloadOf) => {
    const cap = 8 * 1024 * 1024 - 64 * 1024;
    const encoder = new TextEncoder();
    const dispatchBytes = (events: unknown[]) => encoder.encode(JSON.stringify({ command: "ingest_batch", args: { events } })).byteLength;
    const eventWithBytes = (cursor: string, target: number) => {
      const base = encoder.encode(JSON.stringify({ cursor, envelope: { payload: "" } })).byteLength;
      return { cursor, envelope: { payload: payloadOf(target - base) } };
    };
    const emptyBytes = dispatchBytes([]);
    const runWith = async (events: unknown[]) => {
      const batches: unknown[][] = [];
      const session = {
        hydrate: async () => undefined,
        query: async (command: string) => command === "pending_outbox" ? { envelopes: [] } : command === "receive_cursor" ? { cursor: "0" } : command === "sync_work_status" ? { pendingApply: false } : [],
        mutate: async (command: string, args: Record<string, unknown>) => {
          if (command === "ingest_batch") batches.push(args.events as unknown[]);
          return { applied: 0, quarantined: 0, drained: 0 };
        },
      };
      await new BrowserScheduler(session, {
        json: async path => path.startsWith("/v1/events") ? { events, next_after: null } : {},
        upload: async () => undefined,
        download: async () => new Uint8Array(),
      }).poll();
      return batches;
    };

    // Two events whose exact dispatch body (wrapper + events + one comma) lands precisely on the cap.
    const total = cap - emptyBytes;
    const first = eventWithBytes("1", Math.floor((total - 1) / 2));
    const second = eventWithBytes("2", total - 1 - Math.floor((total - 1) / 2));
    const fits = [first, second];
    const fitBatches = await runWith(fits);
    expect(fitBatches).toEqual([fits]);
    expect(dispatchBytes(fitBatches[0])).toBe(cap);

    // One byte more must split without reordering.
    const overBy = eventWithBytes("2", total - 1 - Math.floor((total - 1) / 2) + 1);
    const splitBatches = await runWith([first, overBy]);
    expect(splitBatches).toEqual([[first], [overBy]]);
    for (const batch of splitBatches) expect(dispatchBytes(batch)).toBeLessThanOrEqual(cap);
  });

  it("caps replay batches at 100 events even when bytes remain", async () => {
    const events = Array.from({ length: 101 }, (_, index) => ({ cursor: String(index + 1), envelope: { payload: "é" } }));
    const batches: unknown[][] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_outbox" ? { envelopes: [] } : command === "receive_cursor" ? { cursor: "0" } : command === "sync_work_status" ? { pendingApply: false } : [],
      mutate: async (command: string, args: Record<string, unknown>) => {
        if (command === "ingest_batch") batches.push(args.events as unknown[]);
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    await new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events, next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }).poll();

    expect(batches.map(batch => batch.length)).toEqual([100, 1]);
    expect(batches.flat()).toEqual(events);
  });

  it("rejects an oversized replay event before a checkpoint or apply", async () => {
    const mutations: string[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_outbox" ? { envelopes: [] } : command === "receive_cursor" ? { cursor: "0" } : [],
      mutate: async (command: string) => { mutations.push(command); return {}; },
    };
    const scheduler = new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [{ cursor: "1", envelope: { payload: "x".repeat(9_000_000) } }], next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "error" });
    expect(mutations).not.toContain("ingest_batch");
    expect(mutations).not.toContain("apply_pending");
  });

  it.each([new CoreRejectedError("core"), new Error("checkpoint failed")])("does not apply or observe history after a failed batch checkpoint", async failure => {
    const mutations: string[] = [];
    const progress: unknown[] = [];
    const attemptId = "018f2c5e-6a3b-7c4d-8e5f-0123456789ab";
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "_worker_history_search_sync_context") return {};
        return [];
      },
      mutate: async (command: string) => {
        mutations.push(command);
        if (command === "ingest_batch") throw failure;
        return {};
      },
    };
    const scheduler = new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [{ cursor: "1", envelope: {} }], high_water_cursor: "1", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    }, { onProgress: value => progress.push(value) });
    scheduler.trackHistorySearch(attemptId);

    await expect(scheduler.poll()).resolves.toEqual({ connection: "error" });
    expect(mutations).not.toContain("apply_pending");
    expect(mutations).not.toContain("_worker_observe_history_search_sync");
    expect(progress).toEqual([]);
  });
});

it.each([true, undefined])("forwards owner promotion support %s while replaying after a photo reference request fails", async ownerPromotion => {
  const mutations: string[] = [];
  const contexts: Record<string, unknown>[] = [];
  let photoStateCalls = 0;
  const session = {
    hydrate: async () => undefined,
    query: async (command: string, args: Record<string, unknown>) => {
      if (command === "_worker_identity_metadata") return { vaultId: "vault", deviceId: "device" };
      if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
      if (command === "compaction_status") return { server_supported: true, server_active: true, backfill_complete: true };
      if (command === "sync_work_status") return { pendingSeal: false, pendingApply: false, pendingSnapshot: false };
      if (command === "contact_photo_transfer_state") return photoStateCalls++ === 1
        ? { uploads: [], registrations: [{ attachment_id: "photo", envelope_id: "envelope", producer_device_id: "producer", producer_sequence: "1" }], reclaims: [] }
        : { uploads: [], registrations: [], reclaims: [] };
      if (command === "contact_repair_status") return { repairRequired: false };
      if (command === "pending_outbox") return { envelopes: [] };
      if (command === "_worker_draft_review_scan_candidates") return { candidates: [] };
      if (command === "_worker_draft_bootstrap_required") return { required: false };
      if (command === "_worker_draft_sync_cursor") return { cursor: "0" };
      if (command === "_worker_draft_pending_uploads") return { uploads: [] };
      if (command === "_worker_draft_pending_pushes") return { pushes: [] };
      if (command === "_worker_draft_pending_discards") return { draftIds: [] };
      if (command === "receive_cursor") return { cursor: "0" };
      if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
      throw new Error(command);
    },
    mutate: async (command: string) => {
      mutations.push(command);
      if (command === "_worker_draft_apply_changes") return { more: false, nextAfter: "0" };
      return command === "apply_pending" ? { applied: mutations.filter(value => value === "apply_pending").length === 1 ? 1 : 0, quarantined: 0, drained: 0 } : {};
    },
  };
  const transport = {
    discard: async (path: string) => {
      if (path.endsWith("/references")) throw new (await import("./transport.js")).TransportError("status", 503, "busy");
    },
    json: async (path: string) => {
      if (path === "/v1/vault") return { vault_id: "vault", device_id: "device", key_epoch: 1, profile_fingerprint: "fingerprint", ...(ownerPromotion === undefined ? {} : { owner_promotion: ownerPromotion }) };
      if (path === "/v1/snapshot") return { compaction_supported: true, compaction_active: true, compaction_generation: "1" };
      if (path.startsWith("/v1/events")) return { events: [{ cursor: "1", envelope: {} }], next_after: null };
      if (path === "/v1/devices") return { devices: [] };
      if (path.startsWith("/v1/drafts")) return { changes: [], next_after: "0", more: false };
      return { capabilities: [] };
    },
    upload: async () => undefined,
    download: async () => new Uint8Array(),
  };

  await expect(new BrowserScheduler(session, transport).poll()).resolves.toEqual({ connection: "connected" });
  expect(mutations).toContain("ingest_batch");
  expect(mutations).toContain("apply_pending");
  expect(contexts.at(-1)).toMatchObject({ ownerPromotionSupported: ownerPromotion === true });
});

it("replays and applies server events when a photo release proof requests resync", async () => {
  const mutations: string[] = [];
  const session = {
    hydrate: async () => undefined,
    query: async (command: string) => {
      if (command === "_worker_identity_metadata") return { vaultId: "vault", deviceId: "device" };
      if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
      if (command === "compaction_status") return { server_supported: true, server_active: true, backfill_complete: true };
      if (command === "sync_work_status") return { pendingSeal: false, pendingApply: false, pendingSnapshot: false };
      if (command === "contact_photo_transfer_state") return { uploads: [], registrations: [], reclaims: [{ attachment_id: "photo", remote_object_id: "remote", release_after_cursor: "1" }] };
      if (command === "contact_repair_status") return { repairRequired: false };
      if (command === "pending_outbox") return { envelopes: [] };
      if (command === "_worker_draft_review_scan_candidates") return { candidates: [] };
      if (command === "_worker_draft_bootstrap_required") return { required: false };
      if (command === "_worker_draft_sync_cursor") return { cursor: "0" };
      if (command === "_worker_draft_pending_uploads") return { uploads: [] };
      if (command === "_worker_draft_pending_pushes") return { pushes: [] };
      if (command === "_worker_draft_pending_discards") return { draftIds: [] };
      if (command === "receive_cursor") return { cursor: "0" };
      if (command === "_worker_apply_server_context") return {};
      throw new Error(command);
    },
    mutate: async (command: string) => { mutations.push(command); if (command === "_worker_draft_apply_changes") return { more: false, nextAfter: "0" }; return command === "apply_pending" ? { applied: 0, quarantined: 0, drained: 0 } : {}; },
  };
  let eventRequests = 0;
  const transport = {
    discard: async () => undefined,
    json: async (path: string) => {
      if (path === "/v1/vault") return { vault_id: "vault", device_id: "device", key_epoch: 1, profile_fingerprint: "fingerprint" };
      if (path === "/v1/snapshot") return { compaction_supported: true, compaction_active: true, compaction_generation: "1" };
      if (path.startsWith("/v1/events")) {
        eventRequests += 1;
        if (eventRequests === 1) throw new (await import("./transport.js")).TransportError("status", 409, "resync_required");
        return { events: [{ cursor: "1", envelope: {} }], next_after: null };
      }
      if (path === "/v1/devices") return { devices: [] };
      if (path.startsWith("/v1/drafts")) return { changes: [], next_after: "0", more: false };
      return { capabilities: [] };
    },
    upload: async () => undefined,
    download: async () => new Uint8Array(),
  };

  await expect(new BrowserScheduler(session, transport).poll()).resolves.toEqual({ connection: "connected" });
  expect(mutations).toContain("ingest_batch");
  expect(mutations).toContain("apply_pending");
});

it("starts one contact repair and drains its remaining apply work across later polls", async () => {
  let remainingApply = 0;
  let snapshotStarts = 0;
  const session = {
    hydrate: async () => undefined,
    query: async (command: string) => {
      if (command === "_worker_identity_metadata") return { vaultId: "vault", deviceId: "device" };
      if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
      if (command === "compaction_status") return { server_supported: true, server_active: true, backfill_complete: true };
      if (command === "sync_work_status") return { pendingSeal: false, pendingApply: remainingApply > 0, pendingSnapshot: false };
      if (command === "contact_photo_transfer_state") return { uploads: [], registrations: [], reclaims: [] };
      if (command === "contact_repair_status") return { repairRequired: true };
      if (command === "snapshot_progress") return { progress: null };
      if (command === "pending_outbox") return { envelopes: [] };
      if (command === "_worker_draft_review_scan_candidates") return { candidates: [] };
      if (command === "_worker_draft_bootstrap_required") return { required: false };
      if (command === "_worker_draft_sync_cursor") return { cursor: "0" };
      if (command === "_worker_draft_pending_uploads") return { uploads: [] };
      if (command === "_worker_draft_pending_pushes") return { pushes: [] };
      if (command === "_worker_draft_pending_discards") return { draftIds: [] };
      if (command === "receive_cursor") return { cursor: "0" };
      if (command === "_worker_apply_server_context") return {};
      throw new Error(command);
    },
    mutate: async (command: string) => {
      if (command === "_worker_draft_apply_changes") return { more: false, nextAfter: "0" };
      if (command === "begin_snapshot") { snapshotStarts += 1; return { generation: "1", highWater: "1", expectedRecords: "0", receivedRecords: "0", lastCursor: "0" }; }
      if (command === "finish_snapshot") { remainingApply = 20; return {}; }
      if (command === "apply_pending") { const applied = remainingApply > 0 ? 1 : 0; remainingApply -= applied; return { applied, quarantined: 0, drained: 0 }; }
      return {};
    },
  };
  const transport = {
    discard: async () => undefined,
    json: async (path: string) => {
      if (path === "/v1/vault") return { vault_id: "vault", device_id: "device", key_epoch: 1, profile_fingerprint: "fingerprint" };
      if (path === "/v1/snapshot") return { compaction_supported: true, compaction_active: true, compaction_generation: "1", high_water_cursor: "1", record_count: "0" };
      if (path.startsWith("/v1/events")) return { events: [] };
      if (path === "/v1/devices") return { devices: [] };
      if (path.startsWith("/v1/drafts")) return { changes: [], next_after: "0", more: false };
      return { capabilities: [] };
    },
    upload: async () => undefined,
    download: async () => new Uint8Array(),
  };
  const scheduler = new BrowserScheduler(session, transport);

  await scheduler.poll();
  await scheduler.poll();
  await scheduler.poll();

  expect(snapshotStarts).toBe(1);
  expect(remainingApply).toBe(0);
});

it("uses core upload classification in reservation instead of a host default", async () => {
    let reservedBody: unknown;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_uploads") return [{ id: "a", ciphertextBytes: 3 }];
        if (command === "cipher_file") return { file: "cipher", ciphertextSha256: "hash" };
        if (command === "contact_photo_transfer_state") return { uploads: [] };
        if (command === "_worker_attachment_retention_upload_classification") return { retentionClass: "message_media", referenceTracking: true };
        if (command === "pending_downloads") return [];
        throw new Error(command);
      },
      mutate: async () => ({}),
    };
    await transferMedia(session, {
      json: async (path: string, request: { body?: unknown }) => { if (path.endsWith("reserve")) { reservedBody = request.body; return { attachment_id: "a" }; } return { attachment_id: "a" }; },
      upload: async () => undefined, download: async () => new Uint8Array(),
    }, { readCiphertext: async () => new Uint8Array([1, 2, 3]), stageDownload: async () => "unused" }, new AbortController().signal);

    expect(reservedBody).toMatchObject({ retention_class: "message_media", reference_tracking: true });
  });

it("checkpoints exact download removal while preserving local storage and ignores generic 410", async () => {
    const mutations: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_uploads") return [];
        if (command === "pending_downloads") return [{ id: "a", ciphertextBytes: 3, remoteObjectId: "remote" }];
        if (command === "contact_photo_transfer_state") return { uploads: [] };
        throw new Error(command);
      },
      mutate: async (command: string, args: unknown) => { mutations.push([command, args]); return {}; },
    };
    const policyRemoved = new (await import("./transport.js")).TransportError("status", 410, "attachment_removed_by_storage_policy");
    await transferMedia(session, {
      json: async () => ({}), upload: async () => undefined, download: async () => { throw policyRemoved; },
    }, { readCiphertext: async () => new Uint8Array(), stageDownload: async () => "must-not-stage" }, new AbortController().signal);

    expect(mutations).toContainEqual(["_worker_attachment_retention_report_removed", { attachmentId: "a" }]);
    expect(mutations.some(value => Array.isArray(value) && value[0] === "install_downloaded_attachment")).toBe(false);
  });

it("checkpoints exact policy removal from reserve upload and finalize while generic 404 and 410 remain retryable", async () => {
  const run = async (stage: "reserve" | "upload" | "finalize", error: TransportError) => {
    const mutations: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_uploads") return [{ id: "a", ciphertextBytes: 1 }];
        if (command === "pending_downloads") return [];
        if (command === "_worker_attachment_retention_upload_classification") return { retentionClass: "message_media", referenceTracking: false };
        if (command === "cipher_file") return { file: "cipher", ciphertextSha256: "hash" };
        throw new Error(command);
      },
      mutate: async (command: string, args: unknown) => { mutations.push([command, args]); return {}; },
    };
    const result = await transferMedia(session, {
      json: async (path: string) => {
        if (stage === "reserve" && path.endsWith("reserve") || stage === "finalize" && path.endsWith("finalize")) throw error;
        return { attachment_id: "a" };
      },
      upload: async () => { if (stage === "upload") throw error; },
      download: async () => new Uint8Array(),
    }, { readCiphertext: async () => new Uint8Array([1]), stageDownload: async () => "unused" }, new AbortController().signal);
    return { mutations, result };
  };

  for (const stage of ["reserve", "upload", "finalize"] as const) {
    const exact = await run(stage, new TransportError("status", 410, "attachment_removed_by_storage_policy"));
    expect(exact.mutations).toContainEqual(["_worker_attachment_retention_report_removed", { attachmentId: "a" }]);
    expect(exact.result.failedIds).toEqual([]);
  }
  for (const error of [new TransportError("status", 404), new TransportError("status", 410, "gone")]) {
    const generic = await run("reserve", error);
    expect(generic.mutations).not.toContainEqual(["_worker_attachment_retention_report_removed", { attachmentId: "a" }]);
    expect(generic.result.failedIds).toEqual(["a"]);
  }
});

it("defers producers on transient negotiation then registers before reserve after the next successful poll", async () => {
  const calls: string[] = [];
  let attempt = 0;
  let uploaded = false;
  const session = {
    hydrate: async () => undefined,
    query: async (command: string) => {
      calls.push(`query:${command}`);
      if (command === "pending_uploads") return uploaded ? [] : [{ id: "a", ciphertextBytes: 1 }];
      if (command === "pending_downloads") return [];
      if (command === "_worker_attachment_retention_upload_classification") return { retentionClass: "message_media", referenceTracking: false };
      if (command === "cipher_file") return { file: "cipher", ciphertextSha256: "hash" };
      if (command === "pending_outbox") return { envelopes: [] };
      if (command === "receive_cursor") return { cursor: "0" };
      if (command === "sync_work_status") return {};
      return [];
    },
    mutate: async (command: string) => { if (command === "mark_attachment_uploaded") uploaded = true; if (command === "ingest_batch") calls.push("incoming-media-use"); return { applied: 0, quarantined: 0, drained: 0 }; },
  };
  const transport = {
    json: async (path: string) => { calls.push(`http:${path}`); if (path.endsWith("reserve") || path.endsWith("finalize")) return { attachment_id: "a" }; return path.startsWith("/v1/events") && attempt > 1 ? { events: [{ cursor: "1", envelope: {} }], next_after: null } : { events: [] }; },
    upload: async () => undefined,
    download: async () => new Uint8Array(),
  };
  const retention = {
    prepareRound: async () => { attempt += 1; if (attempt === 1) return { negotiationResolved: false, protocolEnabled: false, dueExhausted: false }; calls.push("retention:registered"); return { negotiationResolved: true, protocolEnabled: true, dueExhausted: true }; },
    reconcile: async () => { calls.push("retention:post-replay-use-drained"); return true; },
  };
  const scheduler = new BrowserScheduler(session, transport, {
    retention: retention as never,
    media: { readCiphertext: async () => new Uint8Array([1]), stageDownload: async () => "unused" },
  });

  await scheduler.poll();
  expect(calls).not.toContain("query:pending_uploads");
  expect(calls).not.toContain("http:/v1/events?after=0&limit=100");
  await scheduler.poll();
  expect(calls.indexOf("retention:registered")).toBeLessThan(calls.indexOf("http:/v1/attachments/reserve"));
  expect(calls).toContain("incoming-media-use");
  expect(calls.indexOf("incoming-media-use")).toBeLessThan(calls.indexOf("retention:post-replay-use-drained"));
});

it("seals and sends text through the real protocol while retention backlog defers uploads", async () => {
  const calls: string[] = [];
  const sent: unknown[] = [];
  const envelope = { envelope_id: "text-envelope", purpose: "event", body: { ciphertext: "text-only" } };
  let sealed = false;
  let acknowledged = false;
  const session = {
    hydrate: async () => undefined,
    query: async (command: string) => {
      calls.push(`query:${command}`);
      if (command === "_worker_identity_metadata") return { vaultId: "vault", deviceId: "device" };
      if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
      if (command === "compaction_status") return { server_supported: false, server_active: false, backfill_complete: true };
      if (command === "contact_photo_transfer_state") return { uploads: [{ attachment_id: "photo" }], registrations: [], reclaims: [] };
      if (command === "sync_work_status") return { pendingSeal: !sealed, pendingApply: false, pendingSnapshot: false };
      if (command === "contact_repair_status") return { repairRequired: false };
      if (command === "pending_uploads") return [{ id: "photo", ciphertextBytes: 1 }];
      if (command === "pending_downloads") return [];
      if (command === "pending_outbox") return { envelopes: sealed && !acknowledged ? [envelope] : [] };
      if (command === "_worker_draft_review_scan_candidates") return { candidates: [] };
      if (command === "_worker_draft_bootstrap_required") return { required: false };
      if (command === "_worker_draft_sync_cursor") return { cursor: "0" };
      if (command === "_worker_draft_pending_uploads") return { uploads: [] };
      if (command === "_worker_draft_pending_pushes") return { pushes: [] };
      if (command === "_worker_draft_pending_discards") return { draftIds: [] };
      if (command === "receive_cursor") return { cursor: "0" };
      return {};
    },
    mutate: async (command: string) => {
      calls.push(`mutate:${command}`);
      if (command === "_worker_draft_apply_changes") return { more: false, nextAfter: "0" };
      if (command === "seal_pending") {
        if (sealed) return { sealed: 0 };
        sealed = true;
        return { sealed: 1 };
      }
      if (command === "ack_outbox") acknowledged = true;
      return { applied: 0, quarantined: 0, drained: 0 };
    },
  };
  const transport = {
    discard: async () => undefined,
    json: async (path: string, request: { method: string; body?: unknown }) => {
      if (path === "/v1/vault") return { vault_id: "vault", device_id: "device", key_epoch: 1, profile_fingerprint: "fingerprint" };
      if (path === "/v1/snapshot") return { compaction_supported: false };
      if (path.startsWith("/v1/events") && request.method === "GET") return { events: [] };
      if (path.startsWith("/v1/drafts")) return { changes: [], next_after: "0", more: false };
      if (request.method === "POST" && request.body) sent.push(request.body);
      return {};
    },
    upload: async () => { calls.push("upload"); },
    download: async () => new Uint8Array(),
  };
  const retention = {
    prepareRound: async () => ({ negotiationResolved: true, protocolEnabled: true, dueExhausted: false }),
    reconcile: async () => false,
  };

  await new BrowserScheduler(session, transport, { retention: retention as never }).poll();

  expect(calls).toContain("mutate:seal_pending");
  expect(sent).toContainEqual(envelope);
  expect(calls).not.toContain("upload");
});

it("retention backlog blocks quota upload only while unrelated outbox and GET downloads continue", async () => {
  const calls: string[] = [];
  const session = {
    hydrate: async () => undefined,
    query: async (command: string) => {
      if (command === "pending_uploads") return [{ id: "upload", ciphertextBytes: 1 }];
      if (command === "pending_downloads") return [{ id: "download", ciphertextBytes: 1, remoteObjectId: "remote" }];
      if (command === "pending_outbox") return calls.includes("outbox") ? { envelopes: [] } : { envelopes: [{ envelope_id: "e", purpose: "event" }] };
      if (command === "receive_cursor") return { cursor: "0" };
      if (command === "sync_work_status") return {};
      return [];
    },
    mutate: async (command: string) => { calls.push(command === "ack_outbox" ? "outbox" : command); return { applied: 0, quarantined: 0, drained: 0 }; },
  };
  const transport = {
    json: async (path: string) => { calls.push(path); return path.startsWith("/v1/events") ? { events: [] } : {}; },
    upload: async () => { calls.push("upload"); },
    download: async () => { calls.push("download"); return new Uint8Array([1]); },
  };
  const retention = {
    prepareRound: async () => ({ negotiationResolved: true, protocolEnabled: true, dueExhausted: false }),
    reconcile: async () => false,
  };

  await new BrowserScheduler(session, transport, {
    retention: retention as never,
    media: { readCiphertext: async () => new Uint8Array([1]), stageDownload: async () => "stage" },
  }).poll();

  expect(calls.some(call => call.startsWith("/v1/events"))).toBe(true);
  expect(calls).toContain("download");
  expect(calls).toContain("outbox");
  expect(calls).not.toContain("upload");
});

it("generic download 404 and non-policy 410 remain retryable without tombstones", async () => {
  for (const error of [new TransportError("status", 404), new TransportError("status", 410, "gone")]) {
    const mutations: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => command === "pending_uploads" ? [] : command === "pending_downloads" ? [{ id: "a", ciphertextBytes: 1, remoteObjectId: "remote" }] : [],
      mutate: async (command: string, args: unknown) => { mutations.push([command, args]); return {}; },
    };
    const result = await transferMedia(session, {
      json: async () => ({}), upload: async () => undefined, download: async () => { throw error; },
    }, { readCiphertext: async () => new Uint8Array(), stageDownload: async () => "unused" }, new AbortController().signal);
    expect(result.failedIds).toEqual(["a"]);
    expect(mutations).not.toContainEqual(["_worker_attachment_retention_report_removed", { attachmentId: "a" }]);
  }
});

const DRAFT_ID = "00000000-0000-0000-0000-000000000001";
const REVISION_ID = "00000000-0000-0000-0000-000000000002";
const SCAN_FENCE = "0123456789abcdef".repeat(4);
const reviewHead = (seq: number, branch: string, draft = DRAFT_ID, record = "AQ") => ({
  kind: "head", seq: String(seq), draft_id: draft, branch_id: branch, revision_id: REVISION_ID,
  parent_revision_id: null, producer_device_id: DRAFT_ID, sealed_record: record, attachment_ids: [],
  expires_at: "2026-12-01T00:00:00Z", accepted_at: "2026-12-01T00:00:00Z",
});
const reviewId = (n: number) => `00000000-0000-0000-0000-${String(n).padStart(12, "0")}`;

it("accepts four intermediate heads followed by a close", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  let calls = 0;
  const changes = [1, 2, 3, 4].map(n => reviewHead(n, reviewId(n)));
  const close = { kind: "branch_closed", seq: "5", draft_id: DRAFT_ID, branch_id: reviewId(4), reason: "expired" };
  const fixture = draftSyncFixture({ candidates: [candidate], draftJson: async () => ++calls === 1
    ? { changes: [], next_after: "0", more: false }
    : { changes: [...changes, close], next_after: "5", more: false } });
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_finish_review_scan", { candidates: [candidate], heads: changes.slice(0, 3) }]);
});

it.each([
  { changes: [reviewHead(1, DRAFT_ID, DRAFT_ID, "AB")], next_after: "1", more: false },
  { changes: [{ ...reviewHead(1, DRAFT_ID), seq: "9223372036854775808" }], next_after: "9223372036854775808", more: false },
  { changes: [{ kind: "terminal", seq: "1", draft_id: DRAFT_ID, reason: "invalid", command_id: null, terminated_at: "2026-12-01T00:00:00Z" }], next_after: "1", more: false },
])("never finishes a malformed final review page", async page => {
  let calls = 0;
  const fixture = draftSyncFixture({ candidates: [{ draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE }],
    draftJson: async () => ++calls === 1 ? { changes: [], next_after: "0", more: false } : page });
  await fixture.scheduler.poll();
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_review_scan")).toBe(false);
});

it("keeps an oversized candidate blocked without poisoning another candidate or discard", async () => {
  const candidates = [DRAFT_ID, reviewId(9)].map(draftId => ({ draftId, branchId: draftId, revisionId: REVISION_ID, scanFence: SCAN_FENCE }));
  const record = "A".repeat(349_528);
  const changes = Array.from({ length: 25 }, (_, i) => reviewHead(i + 1, reviewId(i + 100), DRAFT_ID, record));
  changes.push(reviewHead(26, reviewId(9), reviewId(9)));
  let calls = 0;
  const fixture = draftSyncFixture({ candidates, pendingDiscards: [DRAFT_ID], draftJson: async () => {
    if (calls++ === 0) return { changes: [], next_after: "0", more: false };
    const offset = (calls - 2) * 2;
    const page = changes.slice(offset, offset + 2);
    return { changes: page, next_after: page.at(-1)!.seq, more: offset + page.length < changes.length };
  } });
  const mutate = fixture.session.mutate;
  fixture.session.mutate = async (command, args) => {
    if (command === "_worker_draft_finish_review_scan") {
      expect(new TextEncoder().encode(JSON.stringify({ command, args })).length).toBeLessThanOrEqual(8 * 1024 * 1024);
    }
    return mutate(command, args);
  };
  await fixture.scheduler.poll();
  const finished = fixture.mutations.filter(([command]) => command === "_worker_draft_finish_review_scan");
  expect(finished).toEqual([["_worker_draft_finish_review_scan", { candidates: [candidates[1]], heads: [changes.at(-1)] }]]);
  expect(fixture.calls).toContain(`discard:bound-transport:/v1/drafts/${DRAFT_ID}/discard`);
});

it("finishes a near-cap candidate with the complete command envelope under the ABI limit", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  const changes = Array.from({ length: 23 }, (_, i) => reviewHead(i + 1, reviewId(i + 100), DRAFT_ID, "A".repeat(349_528)));
  let calls = 0;
  const fixture = draftSyncFixture({ candidates: [candidate], draftJson: async () => {
    if (calls++ === 0) return { changes: [], next_after: "0", more: false };
    const offset = (calls - 2) * 2;
    const page = changes.slice(offset, offset + 2);
    return { changes: page, next_after: page.at(-1)!.seq, more: offset + page.length < changes.length };
  } });
  await fixture.scheduler.poll();
  const finish = fixture.mutations.find(([command]) => command === "_worker_draft_finish_review_scan");
  expect(finish?.[1].heads).toHaveLength(23);
  const size = new TextEncoder().encode(JSON.stringify({ command: finish![0], args: finish![1] })).length;
  expect(size).toBeGreaterThan(7 * 1024 * 1024);
  expect(size).toBeLessThanOrEqual(8 * 1024 * 1024);
});

it("keeps latest heads across pages and removes a terminal draft", async () => {
  const candidates = [DRAFT_ID, reviewId(9)].map(draftId => ({ draftId, branchId: draftId, revisionId: REVISION_ID, scanFence: SCAN_FENCE }));
  const latest = reviewHead(3, DRAFT_ID);
  const terminal = { kind: "terminal", seq: "4", draft_id: reviewId(9), reason: "sent", command_id: null, terminated_at: "2026-12-01T00:00:00Z" };
  let calls = 0;
  const fixture = draftSyncFixture({ candidates, draftJson: async () => {
    if (++calls === 1) return { changes: [], next_after: "0", more: false };
    if (calls === 2) return { changes: [reviewHead(1, DRAFT_ID), reviewHead(2, reviewId(9), reviewId(9))], next_after: "2", more: true };
    return { changes: [latest, terminal], next_after: "4", more: false };
  } });
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_finish_review_scan", { candidates: [candidates[0]], heads: [latest] }]);
  expect(fixture.mutations).toContainEqual(["_worker_draft_finish_review_scan", { candidates: [candidates[1]], heads: [] }]);
});

it.each(["0", "2026-02-30T00:00:00Z", "2026-12-01T24:00:00Z"])("does not finish any candidate after a later malformed timestamp %s", async timestamp => {
  const candidates = [DRAFT_ID, reviewId(9)].map(draftId => ({ draftId, branchId: draftId, revisionId: REVISION_ID, scanFence: SCAN_FENCE }));
  let calls = 0;
  const fixture = draftSyncFixture({ candidates, draftJson: async () => {
    if (++calls === 1) return { changes: [], next_after: "0", more: false };
    if (calls === 2) return { changes: [reviewHead(1, DRAFT_ID)], next_after: "1", more: true };
    return { changes: [{ ...reviewHead(2, reviewId(9), reviewId(9)), expires_at: timestamp }], next_after: "2", more: false };
  } });
  await fixture.scheduler.poll();
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_review_scan")).toBe(false);
});

it("continues other candidate finishes and discard after a candidate-local core rejection", async () => {
  const candidates = [DRAFT_ID, reviewId(9)].map(draftId => ({ draftId, branchId: draftId, revisionId: REVISION_ID, scanFence: SCAN_FENCE }));
  const fixture = draftSyncFixture({ candidates, pendingDiscards: [DRAFT_ID], draftJson: async () => ({ changes: [], next_after: "0", more: false }) });
  const mutate = fixture.session.mutate;
  fixture.session.mutate = async (command, args) => {
    if (command === "_worker_draft_finish_review_scan" && (args.candidates as typeof candidates)[0].draftId === DRAFT_ID) throw new CoreRejectedError("core");
    return mutate(command, args);
  };
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_finish_review_scan", { candidates: [candidates[1]], heads: [] }]);
  expect(fixture.calls).toContain(`discard:bound-transport:/v1/drafts/${DRAFT_ID}/discard`);
  expect(fixture.scheduler.status.connection).toBe("error");
});

it("rejects malformed terminal timestamps and accepts a valid leap-day head", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  let malformed = true;
  let calls = 0;
  const head = { ...reviewHead(1, DRAFT_ID), accepted_at: "2024-02-29T23:59:59.123456Z" };
  const fixture = draftSyncFixture({ candidates: [candidate], draftJson: async () => {
    if (++calls % 2 === 1) return { changes: [], next_after: "0", more: false };
    return malformed
      ? { changes: [{ kind: "terminal", seq: "1", draft_id: DRAFT_ID, reason: "sent", command_id: null, terminated_at: "2023-02-29T00:00:00Z" }], next_after: "1", more: false }
      : { changes: [head], next_after: "1", more: false };
  } });
  await fixture.scheduler.poll();
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_review_scan")).toBe(false);
  malformed = false;
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_finish_review_scan", { candidates: [candidate], heads: [head] }]);
});

it("rotates bounded candidate batches across rounds", async () => {
  const candidates = Array.from({ length: 6 }, (_, i) => ({ draftId: reviewId(i + 10), branchId: reviewId(i + 10), revisionId: REVISION_ID, scanFence: SCAN_FENCE }));
  const fixture = draftSyncFixture({ candidates, draftJson: async () => ({ changes: [], next_after: "0", more: false }) });
  await fixture.scheduler.poll();
  await fixture.scheduler.poll();
  const finished = fixture.mutations.filter(([command]) => command === "_worker_draft_finish_review_scan");
  const processed = finished.flatMap(([, args]) => args.candidates as typeof candidates);
  expect(processed.slice(0, 4)).toEqual(candidates.slice(0, 4));
  expect(processed.slice(4, 6)).toEqual(candidates.slice(4));
});

it("rejects a later exact head after a paginated terminal without finishing", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  let calls = 0;
  const fixture = draftSyncFixture({ candidates: [candidate], draftJson: async () => {
    if (++calls === 1) return { changes: [], next_after: "0", more: false };
    if (calls === 2) return { changes: [{ kind: "terminal", seq: "1", draft_id: DRAFT_ID, reason: "sent", command_id: null, terminated_at: "2026-12-01T00:00:00Z" }], next_after: "1", more: true };
    return { changes: [reviewHead(2, DRAFT_ID)], next_after: "2", more: false };
  } });
  await fixture.scheduler.poll();
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_review_scan")).toBe(false);
});

it("rejects a mixed-case terminal then exact lowercase head without finishing", async () => {
  const lettered = "0000000a-0000-0000-0000-00000000000b";
  const candidate = { draftId: lettered, branchId: lettered, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  let calls = 0;
  const fixture = draftSyncFixture({ candidates: [candidate], draftJson: async () => {
    if (++calls === 1) return { changes: [], next_after: "0", more: false };
    if (calls === 2) return { changes: [{ kind: "terminal", seq: "1", draft_id: lettered.toUpperCase(), reason: "sent", command_id: null, terminated_at: "2026-12-01T00:00:00Z" }], next_after: "1", more: true };
    return { changes: [reviewHead(2, lettered, lettered)], next_after: "2", more: false };
  } });
  await fixture.scheduler.poll();
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_review_scan")).toBe(false);
});

it("accepts a paginated terminal followed by a close for the same draft", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  let calls = 0;
  const fixture = draftSyncFixture({ candidates: [candidate], draftJson: async () => {
    if (++calls === 1) return { changes: [], next_after: "0", more: false };
    if (calls === 2) return { changes: [{ kind: "terminal", seq: "1", draft_id: DRAFT_ID, reason: "sent", command_id: null, terminated_at: "2026-12-01T00:00:00Z" }], next_after: "1", more: true };
    return { changes: [{ kind: "branch_closed", seq: "2", draft_id: DRAFT_ID, branch_id: DRAFT_ID, reason: "superseded" }], next_after: "2", more: false };
  } });
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_finish_review_scan", { candidates: [candidate], heads: [] }]);
});

it("forwards the scan fence unchanged in the private finish DTO", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  const fixture = draftSyncFixture({ candidates: [candidate], draftJson: async () => ({ changes: [], next_after: "0", more: false }) });
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_finish_review_scan", { candidates: [candidate], heads: [] }]);
});

it.each([
  { label: "missing", value: undefined },
  { label: "uppercase", value: SCAN_FENCE.toUpperCase() },
  { label: "short", value: SCAN_FENCE.slice(1) },
  { label: "long", value: `${SCAN_FENCE}0` },
  { label: "non-hex", value: `${SCAN_FENCE.slice(1)}g` },
  { label: "legacy decimal cursor", value: "0" },
])("never finishes a candidate with a $label scan fence", async ({ value }) => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: value };
  const fixture = draftSyncFixture({ candidates: [candidate], draftJson: async () => ({ changes: [], next_after: "0", more: false }) });
  await fixture.scheduler.poll();
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_review_scan")).toBe(false);
});

it("forwards duplicate receipts and the original non-null base", async () => {
  const push = { ...pendingDraftPush, request: { ...pendingDraftPush.request, base_revision_id: DRAFT_ID } };
  const fixture = draftSyncFixture({
    pendingPushes: [push],
    draftJson: async (path, request) => request.method === "PUT"
      ? { revision_id: REVISION_ID, branch_id: DRAFT_ID, expires_at: "2026-12-01T00:00:00Z", conflict: false, duplicate: true }
      : acceptedDraftPush(path, request),
  });
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_record_push", expect.objectContaining({ baseRevisionId: DRAFT_ID, outcome: expect.objectContaining({ revisionId: REVISION_ID, duplicate: true }) })]);
});

function draftSyncFixture(overrides: {
  draftJson: (path: string, request: { method: string; body?: unknown; signal?: AbortSignal; limit?: number }) => Promise<unknown>;
  pendingUploads?: unknown[];
  pendingPushes?: unknown[];
  pendingDiscards?: unknown[];
  pendingOutbox?: unknown[];
  candidates?: unknown[];
  cursor?: string;
  media?: { readCiphertext(file: string, expectedBytes: number, signal: AbortSignal): Promise<Uint8Array>; stageDownload(bytes: Uint8Array, signal: AbortSignal): Promise<string> };
}) {
  const calls: string[] = [];
  const draftLimits: Array<number | undefined> = [];
  const mutations: Array<[string, Record<string, unknown>]> = [];
  const contexts: Record<string, unknown>[] = [];
  let pendingOutbox = overrides.pendingOutbox ?? [];
  const session = {
    hydrate: async (id: string) => { calls.push(`hydrate:${id}`); },
    query: async (command: string, args: Record<string, unknown>) => {
      calls.push(`query:${command}`);
      if (command === "_worker_identity_metadata") return { vaultId: "vault", deviceId: "device" };
      if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
      if (command === "compaction_status") return { server_supported: false, server_active: false, backfill_complete: true };
      if (command === "contact_photo_transfer_state") return { uploads: [], registrations: [], reclaims: [] };
      if (command === "sync_work_status") return { pendingSeal: false, pendingApply: false, pendingSnapshot: false };
      if (command === "contact_repair_status") return { repairRequired: false };
      if (command === "pending_outbox") return { envelopes: pendingOutbox };
      if (command === "_worker_draft_bootstrap_required") return { required: overrides.cursor === undefined };
      if (command === "_worker_draft_sync_cursor") return { cursor: overrides.cursor };
      if (command === "_worker_draft_review_scan_candidates") return { candidates: overrides.candidates ?? [] };
      if (command === "_worker_draft_pending_uploads") return { uploads: overrides.pendingUploads ?? [] };
      if (command === "_worker_draft_pending_pushes") return { pushes: overrides.pendingPushes ?? [] };
      if (command === "_worker_draft_pending_discards") return { draftIds: overrides.pendingDiscards ?? [] };
      if (command === "_worker_attachment_retention_upload_classification") return { retentionClass: "protected", referenceTracking: false };
      if (command === "cipher_file") return { file: "draft-cipher", ciphertextSha256: "hash" };
      if (command === "receive_cursor") return { cursor: "0" };
      if (command === "_worker_apply_server_context") { contexts.push(args); return {}; }
      throw new Error(`${command}:${JSON.stringify(args)}`);
    },
    mutate: async (command: string, args: Record<string, unknown>) => {
      calls.push(`mutate:${command}`);
      mutations.push([command, args]);
      if (command === "_worker_draft_apply_changes") {
        const changes = args as { more: boolean; next_after: string };
        return { more: changes.more, nextAfter: changes.next_after };
      }
      if (command === "_worker_draft_mark_push_attempt") return { attempted: true };
      if (command === "ack_outbox") pendingOutbox = [];
      if (command === "apply_pending") return { applied: 0, quarantined: 0, drained: 0 };
      return {};
    },
  };
  const transport = {
    request: "bound-transport",
    json: async function (this: { request: string }, path: string, request: { method: string; body?: unknown; signal?: AbortSignal; limit?: number }) {
      calls.push(`http:${path}`);
      if (path.startsWith("/v1/drafts")) {
        draftLimits.push(request.limit);
        return overrides.draftJson(path, request);
      }
      if (path === "/v1/vault") return { vault_id: "vault", device_id: "device", key_epoch: 1, profile_fingerprint: "fingerprint" };
      if (path === "/v1/snapshot") return { compaction_supported: false };
      if (path.startsWith("/v1/events")) return { events: [] };
      if (path === "/v1/devices") return { devices: [] };
      if (path.endsWith("/reserve") || path.endsWith("/finalize")) return { attachment_id: "attachment" };
      return { capabilities: [] };
    },
    upload: async (path: string) => { calls.push(`upload:${path}`); },
    download: async () => new Uint8Array(),
    discard: async function (this: { request: string }, path: string) {
      calls.push(`discard:${this.request}:${path}`);
    },
  };
  return { calls, contexts, draftLimits, mutations, session, transport, scheduler: new BrowserScheduler(session, transport, { media: overrides.media }) };
}

const pendingDraftPush = {
  draftId: DRAFT_ID,
  revisionId: REVISION_ID,
  request: { base_revision_id: null, sealed_record: "record", attachment_ids: [], authored: true },
};

const acceptedDraftPush = async (_path: string, request: { method: string }) =>
  request.method === "GET"
    ? { changes: [], next_after: "0", more: false }
    : { revision_id: REVISION_ID, branch_id: DRAFT_ID, expires_at: "2026-12-01T00:00:00Z", conflict: false, duplicate: false };

it("passes push provenance to the worker", async () => {
  const fixture = draftSyncFixture({ draftJson: acceptedDraftPush, pendingPushes: [pendingDraftPush] });
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_record_push", expect.objectContaining({
    baseRevisionId: null, outcome: expect.objectContaining({ revisionId: REVISION_ID, duplicate: false }),
  })]);
});

it("finishes a complete review scan with only latest candidate heads", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  const head = { kind: "head", seq: "1", draft_id: DRAFT_ID, branch_id: DRAFT_ID, revision_id: REVISION_ID, parent_revision_id: null, producer_device_id: DRAFT_ID, sealed_record: "AQ", attachment_ids: [], expires_at: "2026-12-01T00:00:00Z", accepted_at: "2026-12-01T00:00:00Z" };
  let requests = 0;
  const fixture = draftSyncFixture({
    candidates: [candidate],
    draftJson: async () => ++requests === 1
      ? { changes: [], next_after: "0", more: false }
      : { changes: [head], next_after: "1", more: false },
  });
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_finish_review_scan", { candidates: [candidate], heads: [head] }]);
  expect(fixture.mutations.filter(([command]) => command === "_worker_draft_apply_changes")).toHaveLength(0);
});

it("does not finish an incomplete review scan and continues discards", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  let requests = 0;
  const fixture = draftSyncFixture({
    candidates: [candidate], pendingDiscards: [DRAFT_ID],
    draftJson: async () => ++requests === 1
      ? { changes: [], next_after: "0", more: false }
      : { changes: [], next_after: "0", more: true },
  });
  await fixture.scheduler.poll();
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_review_scan")).toBe(false);
  expect(fixture.calls).toContain(`discard:bound-transport:/v1/drafts/${DRAFT_ID}/discard`);
});

it("scans from zero without changing the incremental cursor and removes closed heads", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  const head = { kind: "head", seq: "1", draft_id: DRAFT_ID, branch_id: DRAFT_ID, revision_id: REVISION_ID, parent_revision_id: null, producer_device_id: DRAFT_ID, sealed_record: "AQ", attachment_ids: [], expires_at: "2026-12-01T00:00:00Z", accepted_at: "2026-12-01T00:00:00Z" };
  const fixture = draftSyncFixture({
    candidates: [candidate], cursor: "9",
    draftJson: async path => path.includes("after=9") ? { changes: [], next_after: "9", more: false }
      : path.includes("after=0") ? { changes: [head], next_after: "1", more: true }
      : { changes: [{ kind: "branch_closed", seq: "2", draft_id: DRAFT_ID, branch_id: DRAFT_ID, reason: "resolved" }], next_after: "2", more: false },
  });
  await fixture.scheduler.poll();
  expect(fixture.mutations).toContainEqual(["_worker_draft_finish_review_scan", { candidates: [candidate], heads: [] }]);
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_apply_changes" || command === "_worker_draft_finish_bootstrap")).toBe(false);
});

it("does not finish a cancelled review scan", async () => {
  const candidate = { draftId: DRAFT_ID, branchId: DRAFT_ID, revisionId: REVISION_ID, scanFence: SCAN_FENCE };
  let requests = 0;
  let fixture: ReturnType<typeof draftSyncFixture>;
  fixture = draftSyncFixture({
    candidates: [candidate],
    draftJson: async () => {
      if (++requests === 1) return { changes: [], next_after: "0", more: false };
      fixture.scheduler.stop();
      return { changes: [], next_after: "0", more: false };
    },
  });
  await expect(fixture.scheduler.poll()).rejects.toBeDefined();
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_review_scan")).toBe(false);
});

it("checkpoints a draft push attempt before its PUT", async () => {
  const fixture = draftSyncFixture({ draftJson: acceptedDraftPush, pendingPushes: [pendingDraftPush] });

  await fixture.scheduler.poll();

  const mark = fixture.calls.indexOf("mutate:_worker_draft_mark_push_attempt");
  const put = fixture.calls.findIndex(call => call === `http:/v1/drafts/${DRAFT_ID}/revisions/${REVISION_ID}`);
  expect(mark).toBeGreaterThan(-1);
  expect(mark).toBeLessThan(put);
});

it("skips a stale draft push attempt without a PUT", async () => {
  const fixture = draftSyncFixture({ draftJson: acceptedDraftPush, pendingPushes: [pendingDraftPush] });
  const mutate = fixture.session.mutate;
  fixture.session.mutate = async (command, args) => {
    if (command === "_worker_draft_mark_push_attempt") {
      fixture.mutations.push([command, args]);
      return { attempted: false };
    }
    return mutate(command, args);
  };

  await fixture.scheduler.poll();

  expect(fixture.mutations).toContainEqual(["_worker_draft_mark_push_attempt", { draftId: DRAFT_ID, revisionId: REVISION_ID }]);
  expect(fixture.calls).not.toContain(`http:/v1/drafts/${DRAFT_ID}/revisions/${REVISION_ID}`);
});

it("fails closed when the draft push checkpoint cannot commit", async () => {
  const fixture = draftSyncFixture({ draftJson: acceptedDraftPush, pendingPushes: [pendingDraftPush] });
  const mutate = fixture.session.mutate;
  fixture.session.mutate = async (command, args) => {
    if (command === "_worker_draft_mark_push_attempt") {
      fixture.mutations.push([command, args]);
      throw new Error("checkpoint failed");
    }
    return mutate(command, args);
  };

  expect(await fixture.scheduler.poll()).toEqual({ connection: "error" });
  expect(fixture.mutations).toContainEqual(["_worker_draft_mark_push_attempt", { draftId: DRAFT_ID, revisionId: REVISION_ID }]);
  expect(fixture.calls).not.toContain(`http:/v1/drafts/${DRAFT_ID}/revisions/${REVISION_ID}`);
});

it.each(["put", "record"])("surfaces a draft %s failure while continuing replay and clears it after reconciliation", async failure => {
  let shouldFail = true;
  const fixture = draftSyncFixture({
    draftJson: async (_path, request) => {
      if (request.method === "PUT" && shouldFail && failure === "put") throw new TransportError("status", 400, "invalid_draft");
      return acceptedDraftPush(_path, request);
    },
    pendingPushes: [pendingDraftPush],
  });
  const mutate = fixture.session.mutate;
  fixture.session.mutate = async (command, args) => {
    if (command === "_worker_draft_record_push" && shouldFail && failure === "record") throw new CoreRejectedError("core");
    return mutate(command, args);
  };

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "error" });
  expect(fixture.calls).toContain("http:/v1/events?after=0&limit=100");

  shouldFail = false;
  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });
});

it("retains a permanent draft failure through a transient PUT retry and clears it after reconciliation", async () => {
  let phase = 0;
  const fixture = draftSyncFixture({
    draftJson: async (path, request) => {
      if (request.method === "PUT" && phase === 0) throw new TransportError("status", 400, "invalid_draft");
      if (request.method === "PUT" && phase === 1) throw new TransportError("status", 503, "busy");
      return acceptedDraftPush(path, request);
    },
    pendingPushes: [pendingDraftPush],
  });

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "error" });
  expect(fixture.contexts.at(-1)).toMatchObject({ devices: { devices: [] }, capabilities: { capabilities: [] }, connection: "error" });
  expect(fixture.calls).toContain("http:/v1/events?after=0&limit=100");

  phase = 1;
  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "error" });
  expect(fixture.contexts.at(-1)).toMatchObject({ connection: "error" });

  phase = 2;
  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });
  expect(fixture.contexts.at(-1)).toMatchObject({ connection: "connected" });
});

it("retains a handled record failure through a transient PUT retry until the outcome records", async () => {
  let phase = 0;
  const fixture = draftSyncFixture({
    draftJson: async (path, request) => {
      if (request.method === "PUT" && phase === 1) throw new TransportError("status", 503, "busy");
      return acceptedDraftPush(path, request);
    },
    pendingPushes: [pendingDraftPush],
  });
  const mutate = fixture.session.mutate;
  fixture.session.mutate = async (command, args) => {
    if (command === "_worker_draft_record_push" && phase === 0) throw new CoreRejectedError("core");
    return mutate(command, args);
  };

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "error" });
  phase = 1;
  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "error" });
  phase = 2;
  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });
  expect(fixture.contexts.at(-1)).toMatchObject({ connection: "connected" });
});

it("does not let a transient discard hide an actionable draft push failure", async () => {
  let recovered = false;
  const fixture = draftSyncFixture({
    draftJson: acceptedDraftPush,
    pendingPushes: [pendingDraftPush],
    pendingDiscards: [DRAFT_ID],
  });
  const mutate = fixture.session.mutate;
  fixture.session.mutate = async (command, args) => {
    if (command === "_worker_draft_record_push" && !recovered) throw new CoreRejectedError("core");
    return mutate(command, args);
  };
  fixture.transport.discard = async () => {
    if (!recovered) throw new TransportError("offline");
  };

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "error" });
  expect(fixture.contexts.at(-1)).toMatchObject({ connection: "error" });
  expect(fixture.calls).toContain("http:/v1/events?after=0&limit=100");

  recovered = true;
  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });
  expect(fixture.contexts.at(-1)).toMatchObject({ connection: "connected" });
});

it("bootstraps every draft page before finishing and records a discard with its bound transport", async () => {
  const fixture = draftSyncFixture({
    draftJson: async path => path.includes("after=0")
      ? { changes: [{ draft_id: DRAFT_ID }], next_after: "1", more: true }
      : { changes: [{ draft_id: REVISION_ID }], next_after: "2", more: false },
    pendingDiscards: [DRAFT_ID],
  });

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });

  expect(fixture.calls.filter(call => call.startsWith("http:/v1/drafts?"))).toEqual([
    "http:/v1/drafts?after=0&limit=2",
    "http:/v1/drafts?after=1&limit=2",
  ]);
  expect(fixture.mutations.filter(([command]) => command === "_worker_draft_apply_changes").map(([, args]) => args.next_after)).toEqual(["1", "2"]);
  const finish = fixture.mutations.find(([command]) => command === "_worker_draft_finish_bootstrap");
  expect(finish).toEqual(["_worker_draft_finish_bootstrap", { draftIds: [DRAFT_ID, REVISION_ID] }]);
  expect(fixture.calls.indexOf("mutate:_worker_draft_finish_bootstrap")).toBeGreaterThan(fixture.calls.indexOf("http:/v1/drafts?after=1&limit=2"));
  expect(fixture.calls).toContain(`discard:bound-transport:/v1/drafts/${DRAFT_ID}/discard`);
  expect(fixture.mutations).toContainEqual(["_worker_draft_record_discard", { draftId: DRAFT_ID }]);
});

it("pages two large valid draft records through the bounded transport", async () => {
  const sealedRecord = "a".repeat(350 * 1024);
  const fixture = draftSyncFixture({
    draftJson: async path => path.includes("after=0")
      ? { changes: [{ draft_id: DRAFT_ID, sealed_record: sealedRecord }, { draft_id: REVISION_ID, sealed_record: sealedRecord }], next_after: "2", more: true }
      : { changes: [], next_after: "2", more: false },
  });

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });

  expect(fixture.mutations.filter(([command]) => command === "_worker_draft_apply_changes").map(([, args]) => args.next_after)).toEqual(["2"]);
  expect(fixture.calls.filter(call => call.startsWith("http:/v1/drafts?"))).toEqual([
    "http:/v1/drafts?after=0&limit=2",
    "http:/v1/drafts?after=2&limit=2",
  ]);
  expect(fixture.draftLimits).toEqual([1024 * 1024, 1024 * 1024]);
});

it("restarts a failed draft bootstrap from zero without finishing the partial checkpoint", async () => {
  let requests = 0;
  const fixture = draftSyncFixture({
    draftJson: async path => {
      requests += 1;
      if (requests === 2) throw new TransportError("offline");
      return path.includes("after=0")
        ? { changes: [{ draft_id: DRAFT_ID }], next_after: "1", more: requests === 1 }
        : { changes: [], next_after: "1", more: false };
    },
  });

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_bootstrap")).toBe(false);
  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });

  expect(fixture.calls.filter(call => call === "http:/v1/drafts?after=0&limit=2")).toHaveLength(2);
  expect(fixture.mutations.filter(([command]) => command === "_worker_draft_finish_bootstrap")).toHaveLength(1);
});

it.each([
  [new TransportError("status", 503), "connected"],
  [new TransportError("status", 403, "forbidden", "json"), "error"],
] as const)("keeps ordinary outbox and replay moving when draft sync fails (%s)", async (error, connection) => {
  const fixture = draftSyncFixture({
    draftJson: async () => { throw error; },
    pendingOutbox: [{ purpose: "event", envelope_id: "outbox-1" }],
  });

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection });

  expect(fixture.mutations).toContainEqual(["ack_outbox", { envelopeId: "outbox-1" }]);
  expect(fixture.calls).toContain("http:/v1/events");
  expect(fixture.calls).toContain("http:/v1/events?after=0&limit=100");
});

it("recognizes only documented draft-route fallbacks after authenticated evidence", async () => {
  const unsupported = async (error: TransportError, probeFails = false) => {
    const fixture = draftSyncFixture({ draftJson: async () => { throw error; } });
    if (probeFails) {
      const json = fixture.transport.json;
      let vaultRequests = 0;
      fixture.transport.json = async function (this: { request: string }, path, request) {
        if (path === "/v1/vault" && ++vaultRequests > 1) throw new TransportError("offline");
        return json.call(this, path, request);
      };
    }
    return fixture;
  };

  for (const error of [
    new TransportError("status", 404, "not_found", "json"),
    new TransportError("status", 405, "method_not_allowed", "json"),
    new TransportError("status", 404, undefined, "empty"),
  ]) {
    const fixture = await unsupported(error);
    await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(fixture.mutations).toContainEqual(["_worker_draft_sync_supported", { supported: false }]);
    expect(fixture.scheduler.isDraftSyncEnabled).toBe(false);
  }

  for (const [error, probeFails] of [
    [new TransportError("status", 405, undefined, "other"), false],
    [new TransportError("status", 404, undefined, "other"), false],
    [new TransportError("status", 404, undefined, "empty"), true],
  ] as const) {
    const fixture = await unsupported(error, probeFails);
    await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(fixture.mutations).not.toContainEqual(["_worker_draft_sync_supported", { supported: false }]);
  }
});

it("skips unchanged empty draft pages after the initial support checkpoint", async () => {
  const fixture = draftSyncFixture({
    draftJson: async () => ({ changes: [], next_after: "0", more: false }),
  });

  await fixture.scheduler.poll();
  fixture.mutations.length = 0;
  fixture.calls.length = 0;
  await fixture.scheduler.poll();

  expect(fixture.mutations).not.toContainEqual(["_worker_draft_sync_supported", { supported: true }]);
  expect(fixture.mutations.some(([command]) => command === "_worker_draft_apply_changes")).toBe(false);
  expect(fixture.calls.some(call => call.startsWith("hydrate:"))).toBe(false);
});

it("reprobes drafts after an unsupported route instead of permanently latching local-only mode", async () => {
  let calls = 0;
  const fixture = draftSyncFixture({
    draftJson: async () => {
      calls += 1;
      if (calls === 1) throw new TransportError("status", 404, "not_found", "json");
      return { changes: [], next_after: "0", more: false };
    },
  });

  await fixture.scheduler.poll();
  await fixture.scheduler.poll();

  expect(calls).toBe(2);
  expect(fixture.scheduler.isDraftSyncEnabled).toBe(true);
  expect(fixture.mutations).toContainEqual(["_worker_draft_sync_supported", { supported: true }]);
});

it("records draft download failures durably while leaving ordinary media retries unchanged", async () => {
  const mutations: unknown[] = [];
  const session = {
    hydrate: async () => undefined,
    query: async (command: string) => command === "pending_uploads" ? [] : command === "pending_downloads"
      ? [{ id: "draft", draftId: DRAFT_ID, ciphertextBytes: 1, remoteObjectId: "remote" }, { id: "ordinary", ciphertextBytes: 1, remoteObjectId: "ordinary" }]
      : [],
    mutate: async (command: string, args: unknown) => { mutations.push([command, args]); return {}; },
  };

  await transferMedia(session, {
    json: async () => ({}), upload: async () => undefined, download: async () => { throw new TransportError("status", 503); },
  }, { readCiphertext: async () => new Uint8Array(), stageDownload: async () => "unused" }, new AbortController().signal);

  expect(mutations).toContainEqual(["_worker_draft_attachment_transfer_failure", { attachmentId: "draft", direction: "download" }]);
  expect(mutations).not.toContainEqual(["_worker_draft_attachment_transfer_failure", { attachmentId: "ordinary", direction: "download" }]);
});

it("does not finish a draft bootstrap when cancellation interrupts its next page", async () => {
  let secondPageRequested!: () => void;
  const secondPage = new Promise<void>(resolve => { secondPageRequested = resolve; });
  const fixture = draftSyncFixture({
    draftJson: async (path, request) => {
      if (path.includes("after=0")) return { changes: [{ draft_id: DRAFT_ID }], next_after: "1", more: true };
      secondPageRequested();
      return new Promise((_, reject) => request.signal?.addEventListener("abort", () => reject(new TransportError("cancelled")), { once: true }));
    },
  });

  const poll = fixture.scheduler.poll();
  await secondPage;
  fixture.scheduler.stop();
  await expect(poll).rejects.toMatchObject({ kind: "cancelled" });

  expect(fixture.mutations.some(([command]) => command === "_worker_draft_finish_bootstrap")).toBe(false);
});

it("propagates a revoked draft credential", async () => {
  const fixture = draftSyncFixture({ draftJson: async () => { throw new TransportError("revoked"); } });

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "revoked" });
  expect(fixture.calls).not.toContain("query:pending_outbox");
});

it("does not continue after a 401 draft credential rejection", async () => {
  const fixture = draftSyncFixture({ draftJson: async () => { throw new TransportError("status", 401, "device_revoked", "json"); } });

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "error" });
  expect(fixture.calls).not.toContain("query:pending_outbox");
});

it("uploads and checkpoints draft attachments before pushing their draft revision", async () => {
  const events: string[] = [];
  const fixture = draftSyncFixture({
    draftJson: async path => path.includes("after=0")
      ? { changes: [], next_after: "0", more: false }
      : { branch_id: REVISION_ID, expires_at: "2025-01-01T00:00:00.000Z", conflict: false },
    pendingUploads: [{ attachmentId: "attachment", ciphertextBytes: 3, draftId: DRAFT_ID }],
    pendingPushes: [{ draftId: DRAFT_ID, revisionId: REVISION_ID, request: {} }],
    media: {
      readCiphertext: async () => { events.push("read"); return new Uint8Array([1, 2, 3]); },
      stageDownload: async () => "unused",
    },
  });
  const originalJson = fixture.transport.json;
  fixture.transport.json = async function (this: { request: string }, path, request) {
    if (path.endsWith("/reserve")) events.push(`reserve:${JSON.stringify(request.body)}`);
    if (path.includes("/revisions/")) events.push("push");
    return originalJson.call(this, path, request);
  };
  fixture.transport.upload = async path => { events.push(`upload:${path}`); };

  await expect(fixture.scheduler.poll()).resolves.toEqual({ connection: "connected" });

  expect(events).toEqual(expect.arrayContaining([
    `reserve:${JSON.stringify({ attachment_id: "attachment", declared_ciphertext_bytes: 3, declared_ciphertext_sha256: "hash", retention_class: "protected", reference_tracking: false, draft_id: DRAFT_ID })}`,
    "upload:/v1/attachments/attachment/upload",
    "push",
  ]));
  expect(fixture.mutations).toContainEqual(["_worker_draft_attachment_transfer_clear", { attachmentId: "attachment" }]);
  expect(events.indexOf("push")).toBeGreaterThan(events.findIndex(event => event.startsWith("upload:")));
});
type FakeSnapshotProgress = {
  generation: string;
  highWater: string;
  expectedRecords: string;
  receivedRecords: string;
  lastCursor: string;
  manifest?: boolean;
  serverCompactionGeneration?: string;
};
type ManifestEntry = { cursor: string; digest: string; flags: number };
type SnapshotFixtureOptions = {
  manifest?: boolean;
  fenced?: boolean;
  serverCount?: number;
  held?: string[];
  flags?: Record<string, number>;
  existing?: FakeSnapshotProgress;
  manifestFailures?: unknown[];
  recordFailures?: unknown[];
  emptyManifest?: boolean;
};

/** Server holds cursors 1 to `serverCount`; the device journal holds `held`. The fake core verifies manifest entries against `held`. */
function snapshotFixture(options: SnapshotFixtureOptions = {}) {
  const calls: string[] = [];
  const manifestAppends: ManifestEntry[][] = [];
  const serverCount = options.serverCount ?? 5;
  const serverCursors = Array.from({ length: serverCount }, (_, index) => String(index + 1));
  const held = new Set(options.held ?? []);
  const flags = options.flags ?? {};
  const manifestFailures = [...(options.manifestFailures ?? [])];
  const recordFailures = [...(options.recordFailures ?? [])];
  let progress: FakeSnapshotProgress | null = options.existing ?? null;
  let generations = 0;
  let eventRequests = 0;
  const session = {
    hydrate: async () => undefined,
    query: async (command: string) => {
      if (command === "snapshot_progress") return { progress };
      if (command === "receive_cursor") return { cursor: "0" };
      if (command === "pending_outbox") return { envelopes: [] };
      if (command === "sync_work_status") return {};
      if (command === "_worker_apply_server_context") return {};
      return [];
    },
    mutate: async (command: string, args: Record<string, unknown>) => {
      if (command === "begin_snapshot" || command === "begin_snapshot_manifest") {
        calls.push(`core:${command}`);
        generations += 1;
        progress = {
          generation: String(generations),
          highWater: String(serverCount),
          expectedRecords: String(serverCount),
          receivedRecords: "0",
          lastCursor: "0",
          manifest: command === "begin_snapshot_manifest",
          serverCompactionGeneration: typeof args.serverCompactionGeneration === "string" ? args.serverCompactionGeneration : undefined,
        };
        return progress;
      }
      if (command === "append_snapshot_manifest") {
        const entries = args.entries as ManifestEntry[];
        calls.push(`core:append_snapshot_manifest ${cursorList(entries)}`);
        manifestAppends.push(entries);
        const current = progress as FakeSnapshotProgress;
        let verified = 0;
        while (verified < entries.length && held.has(entries[verified].cursor)) verified += 1;
        let missing = 0;
        while (verified + missing < entries.length && !held.has(entries[verified + missing].cursor)) missing += 1;
        progress = {
          ...current,
          receivedRecords: String(Number(current.receivedRecords) + verified),
          lastCursor: verified > 0 ? entries[verified - 1].cursor : current.lastCursor,
        };
        return { progress, missing };
      }
      if (command === "append_snapshot_page") {
        const records = args.records as { cursor: string }[];
        calls.push(`core:append_snapshot_page ${cursorList(records)}`);
        const current = progress as FakeSnapshotProgress;
        progress = {
          ...current,
          receivedRecords: String(Number(current.receivedRecords) + records.length),
          lastCursor: records[records.length - 1].cursor,
        };
        return progress;
      }
      if (command === "finish_snapshot") calls.push("core:finish_snapshot");
      return command === "apply_pending" ? { applied: 0, quarantined: 0, drained: 0 } : {};
    },
  };
  const transport = {
    json: async (path: string) => {
      calls.push(`http:${path}`);
      if (path.startsWith("/v1/events")) {
        eventRequests += 1;
        if (eventRequests === 1) throw new TransportError("status", 409, "resync_required");
        return { events: [], next_after: null, high_water_cursor: String(serverCount) };
      }
      if (path === "/v1/snapshot") {
        return {
          high_water_cursor: String(serverCount),
          record_count: String(serverCount),
          ...(options.manifest === false ? {} : { manifest_supported: true, max_manifest_page_size: 5000 }),
          ...(options.fenced ? { compaction_supported: true, compaction_generation: "3" } : {}),
        };
      }
      if (path.startsWith("/v1/snapshot/manifest")) {
        const failure = manifestFailures.shift();
        if (failure) throw failure;
        const query = new URL(path, "http://vault.test").searchParams;
        if (options.emptyManifest) return { high_water_cursor: String(serverCount), compaction_generation: "0", next_after: null, entries: [] };
        const after = Number(query.get("after"));
        const limit = Number(query.get("limit"));
        const entries = serverCursors
          .filter(cursor => Number(cursor) > after)
          .slice(0, limit)
          .map(cursor => ({ cursor, digest: "0".repeat(64), flags: flags[cursor] ?? 0 }));
        return { high_water_cursor: String(serverCount), compaction_generation: "0", next_after: null, entries };
      }
      if (path.startsWith("/v1/snapshot/records")) {
        const failure = recordFailures.shift();
        if (failure) throw failure;
        const query = new URL(path, "http://vault.test").searchParams;
        const after = Number(query.get("after"));
        const limit = Number(query.get("limit"));
        const records = serverCursors
          .filter(cursor => Number(cursor) > after)
          .slice(0, limit)
          .map(cursor => ({ cursor, envelope: {} }));
        return { records, next_after: null };
      }
      if (path === "/v1/devices") return { devices: [] };
      if (path === "/v1/capabilities") return { capabilities: [] };
      throw new Error(path);
    },
    upload: async () => undefined,
    download: async () => new Uint8Array(),
  };
  return { scheduler: new BrowserScheduler(session, transport), calls, manifestAppends };
}

/** Snapshot-cut calls only: /v1/snapshot requests and the begin, append and finish core commands. */
function snapshotCalls(calls: string[]): string[] {
  return calls.filter(call => call.startsWith("http:/v1/snapshot") || /^core:(begin_snapshot|append_snapshot|finish_snapshot)/.test(call));
}

/** Cursors as a list, or a range with its count once the list is longer than five. */
function cursorList(items: { cursor: string }[]): string {
  const cursors = items.map(item => item.cursor);
  return cursors.length > 5 ? `${cursors[0]}..${cursors[cursors.length - 1]} (${cursors.length})` : cursors.join(",");
}

describe("verified resync through the server manifest", () => {
  it("downloads only the records the manifest reports missing", async () => {
    const { scheduler, calls } = snapshotFixture({ held: ["1", "2", "3"] });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot",
      "core:begin_snapshot_manifest",
      "http:/v1/snapshot/manifest?high_water=5&after=0&limit=5000",
      "core:append_snapshot_manifest 1,2,3,4,5",
      "http:/v1/snapshot/records?high_water=5&after=3&limit=2",
      "core:append_snapshot_page 4,5",
      "core:finish_snapshot",
    ]);
  });

  it("keeps the full record import when the server does not advertise the manifest", async () => {
    const { scheduler, calls } = snapshotFixture({ manifest: false });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot",
      "core:begin_snapshot",
      "http:/v1/snapshot/records?high_water=5&after=0&limit=100",
      "core:append_snapshot_page 1,2,3,4,5",
      "core:finish_snapshot",
    ]);
  });

  it("restarts the cut from a fresh snapshot when the manifest request reports resync", async () => {
    const { scheduler, calls } = snapshotFixture({
      held: ["1", "2", "3"],
      manifestFailures: [new TransportError("status", 409, "resync_required")],
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot",
      "core:begin_snapshot_manifest",
      "http:/v1/snapshot/manifest?high_water=5&after=0&limit=5000",
      "http:/v1/snapshot",
      "core:begin_snapshot_manifest",
      "http:/v1/snapshot/manifest?high_water=5&after=0&limit=5000",
      "core:append_snapshot_manifest 1,2,3,4,5",
      "http:/v1/snapshot/records?high_water=5&after=3&limit=2",
      "core:append_snapshot_page 4,5",
      "core:finish_snapshot",
    ]);
  });

  it("continues a resumed manifest generation with the manifest from its last cursor", async () => {
    const { scheduler, calls } = snapshotFixture({
      held: ["1", "2", "3"],
      existing: { generation: "7", highWater: "5", expectedRecords: "5", receivedRecords: "3", lastCursor: "3", manifest: true },
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot/manifest?high_water=5&after=3&limit=5000",
      "core:append_snapshot_manifest 4,5",
      "http:/v1/snapshot/records?high_water=5&after=3&limit=2",
      "core:append_snapshot_page 4,5",
      "core:finish_snapshot",
    ]);
  });

  it("restarts with the full import when a resumed manifest generation meets a server without the manifest route", async () => {
    const { scheduler, calls } = snapshotFixture({
      existing: { generation: "7", highWater: "5", expectedRecords: "5", receivedRecords: "3", lastCursor: "3", manifest: true },
      manifestFailures: [new TransportError("status", 404)],
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot/manifest?high_water=5&after=3&limit=5000",
      "http:/v1/snapshot",
      "core:begin_snapshot",
      "http:/v1/snapshot/records?high_water=5&after=0&limit=100",
      "core:append_snapshot_page 1,2,3,4,5",
      "core:finish_snapshot",
    ]);
  });

  it("fails the attempt when a manifest page has no entries and nothing is missing", async () => {
    const { scheduler, calls } = snapshotFixture({ emptyManifest: true });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "error" });

    const attempt = [
      "http:/v1/snapshot",
      "core:begin_snapshot_manifest",
      "http:/v1/snapshot/manifest?high_water=5&after=0&limit=5000",
    ];
    expect(snapshotCalls(calls)).toEqual([...attempt, ...attempt, ...attempt]);
  });

  it("carries the compaction generation on manifest and records requests of a fenced cut", async () => {
    const { scheduler, calls } = snapshotFixture({ fenced: true, held: ["1", "2", "3"] });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot",
      "core:begin_snapshot_manifest",
      "http:/v1/snapshot/manifest?high_water=5&after=0&limit=5000&compaction_generation=3",
      "core:append_snapshot_manifest 1,2,3,4,5",
      "http:/v1/snapshot/records?high_water=5&after=3&limit=2&compaction_generation=3",
      "core:append_snapshot_page 4,5",
      "core:finish_snapshot",
    ]);
  });

  it("continues a multi-page manifest when the missing run ends at the first page boundary", async () => {
    const { scheduler, calls } = snapshotFixture({
      serverCount: 5002,
      held: Array.from({ length: 4998 }, (_, index) => String(index + 1)),
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot",
      "core:begin_snapshot_manifest",
      "http:/v1/snapshot/manifest?high_water=5002&after=0&limit=5000",
      "core:append_snapshot_manifest 1..5000 (5000)",
      "http:/v1/snapshot/records?high_water=5002&after=4998&limit=2",
      "core:append_snapshot_page 4999,5000",
      "http:/v1/snapshot/manifest?high_water=5002&after=5000&limit=5000",
      "core:append_snapshot_manifest 5001,5002",
      "http:/v1/snapshot/records?high_water=5002&after=5000&limit=2",
      "core:append_snapshot_page 5001,5002",
      "core:finish_snapshot",
    ]);
  });

  it("downloads a missing run longer than the records page limit in bounded records requests", async () => {
    const { scheduler, calls } = snapshotFixture({ serverCount: 250 });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot",
      "core:begin_snapshot_manifest",
      "http:/v1/snapshot/manifest?high_water=250&after=0&limit=5000",
      "core:append_snapshot_manifest 1..250 (250)",
      "http:/v1/snapshot/records?high_water=250&after=0&limit=100",
      "core:append_snapshot_page 1..100 (100)",
      "http:/v1/snapshot/records?high_water=250&after=100&limit=100",
      "core:append_snapshot_page 101..200 (100)",
      "http:/v1/snapshot/records?high_water=250&after=200&limit=50",
      "core:append_snapshot_page 201..250 (50)",
      "core:finish_snapshot",
    ]);
  });

  it("passes manifest flags to the core unchanged", async () => {
    const { scheduler, manifestAppends } = snapshotFixture({ flags: { "2": 1, "3": 2, "4": 3 } });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(manifestAppends[0]).toEqual([
      { cursor: "1", digest: "0".repeat(64), flags: 0 },
      { cursor: "2", digest: "0".repeat(64), flags: 1 },
      { cursor: "3", digest: "0".repeat(64), flags: 2 },
      { cursor: "4", digest: "0".repeat(64), flags: 3 },
      { cursor: "5", digest: "0".repeat(64), flags: 0 },
    ]);
  });

  it("completes a fresh manifest generation that gets 404 with the full import without spending a resync attempt", async () => {
    const { scheduler, calls } = snapshotFixture({
      manifestFailures: [new TransportError("status", 404)],
      recordFailures: [new TransportError("status", 409, "resync_required"), new TransportError("status", 409, "resync_required")],
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot",
      "core:begin_snapshot_manifest",
      "http:/v1/snapshot/manifest?high_water=5&after=0&limit=5000",
      "http:/v1/snapshot",
      "core:begin_snapshot",
      "http:/v1/snapshot/records?high_water=5&after=0&limit=100",
      "http:/v1/snapshot",
      "core:begin_snapshot",
      "http:/v1/snapshot/records?high_water=5&after=0&limit=100",
      "http:/v1/snapshot",
      "core:begin_snapshot",
      "http:/v1/snapshot/records?high_water=5&after=0&limit=100",
      "core:append_snapshot_page 1,2,3,4,5",
      "core:finish_snapshot",
    ]);
  });

  it("keeps a resumed non-manifest generation on the full import when the server advertises the manifest", async () => {
    const { scheduler, calls } = snapshotFixture({
      existing: { generation: "7", highWater: "5", expectedRecords: "5", receivedRecords: "3", lastCursor: "3", manifest: false },
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });

    expect(snapshotCalls(calls)).toEqual([
      "http:/v1/snapshot/records?high_water=5&after=3&limit=100",
      "core:append_snapshot_page 4,5",
      "core:finish_snapshot",
    ]);
  });
});

describe("snapshot-too-large retry gate", () => {
  const SIX_HOURS_MS = 6 * 60 * 60 * 1000;

  afterEach(() => {
    vi.useRealTimers();
  });

  /** Resync every time until a begin succeeds; `beginFailure` decides each begin's outcome. */
  function tooLargeFixture(beginFailure: () => Error | undefined) {
    const snapshotRequests: string[] = [];
    const contexts: Record<string, unknown>[] = [];
    let mustResync = true;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args?: Record<string, unknown>) => {
        if (command === "_worker_apply_server_context") contexts.push(args ?? {});
        if (command === "snapshot_progress") return { progress: null };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "sync_work_status") return {};
        return [];
      },
      mutate: async (command: string) => {
        if (command === "begin_snapshot") {
          const failure = beginFailure();
          if (failure) throw failure;
          mustResync = false;
          return { generation: "1", highWater: "0", expectedRecords: "0", receivedRecords: "0", lastCursor: "0", manifest: false };
        }
        return command === "apply_pending" ? { applied: 0, quarantined: 0, drained: 0 } : {};
      },
    };
    const transport = {
      json: async (path: string) => {
        if (path.startsWith("/v1/events")) {
          if (mustResync) throw new TransportError("status", 409, "resync_required");
          return { events: [], next_after: null, high_water_cursor: "0" };
        }
        if (path === "/v1/snapshot") {
          snapshotRequests.push(path);
          return { high_water_cursor: "0", record_count: "0" };
        }
        if (path === "/v1/devices") return { devices: [] };
        if (path === "/v1/capabilities") return { capabilities: [] };
        throw new Error(path);
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    };
    return {
      scheduler: new BrowserScheduler(session, transport),
      snapshotRequests,
      contexts,
      resync: () => { mustResync = true; },
    };
  }

  it("stays connected, does not retry at once, and retries exactly after six hours", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date("2026-01-01T00:00:00Z") });
    const fixture = tooLargeFixture(() => new CoreRejectedError("snapshot-too-large"));

    expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });
    expect(fixture.snapshotRequests).toHaveLength(1);
    // Flush the fire-and-forget context refresh. A real timer, not vi.waitFor: waitFor advances fake timers.
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(fixture.contexts.at(-1)).toMatchObject({ connection: "connected", snapshotTooLarge: true });

    expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });
    expect(fixture.snapshotRequests).toHaveLength(1);

    vi.setSystemTime(Date.now() + SIX_HOURS_MS - 1);
    await fixture.scheduler.poll();
    expect(fixture.snapshotRequests).toHaveLength(1);

    vi.setSystemTime(Date.now() + 1);
    expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });
    expect(fixture.snapshotRequests).toHaveLength(2);
  });

  it("clears the block when a retry begins, so a later too-large begin is attempted at once", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date("2026-01-01T00:00:00Z") });
    let fail = true;
    const fixture = tooLargeFixture(() => (fail ? new CoreRejectedError("snapshot-too-large") : undefined));

    await fixture.scheduler.poll();
    expect(fixture.snapshotRequests).toHaveLength(1);

    vi.setSystemTime(Date.now() + SIX_HOURS_MS);
    fail = false;
    expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });
    expect(fixture.snapshotRequests).toHaveLength(2);

    fixture.resync();
    fail = true;
    await fixture.scheduler.poll();
    expect(fixture.snapshotRequests).toHaveLength(3);
  });

  it("reports other snapshot failures as the generic error and retries at once", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date("2026-01-01T00:00:00Z") });
    const fixture = tooLargeFixture(() => new CoreRejectedError("core"));

    expect(await fixture.scheduler.poll()).toEqual({ connection: "error" });
    expect(await fixture.scheduler.poll()).toEqual({ connection: "error" });
    expect(fixture.snapshotRequests).toHaveLength(2);
    expect(fixture.contexts.some(context => context.snapshotTooLarge === true)).toBe(false);
  });
});

describe("snapshot-too-large review fixes", () => {
  const SIX_HOURS_MS = 6 * 60 * 60 * 1000;

  afterEach(() => {
    vi.useRealTimers();
  });

  /** Begins are refused while `refuse` is set. `repair` makes the server latch contact repair. */
  function refusedImportFixture(options: { repair?: boolean } = {}) {
    const begins: string[] = [];
    const snapshotRequests: string[] = [];
    const eventRequests: string[] = [];
    const requests: string[] = [];
    const applies: string[] = [];
    const contexts: Record<string, unknown>[] = [];
    let refuse = true;
    let mustResync = options.repair !== true;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args?: Record<string, unknown>) => {
        if (command === "_worker_apply_server_context") contexts.push(args ?? {});
        if (command === "snapshot_progress") return { progress: null };
        if (command === "receive_cursor") return { cursor: "0" };
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "sync_work_status") return {};
        if (command === "contact_repair_status") return { repairRequired: options.repair === true };
        return [];
      },
      mutate: async (command: string) => {
        if (command === "apply_pending") applies.push(command);
        if (command === "begin_snapshot") {
          begins.push(command);
          if (refuse) throw new CoreRejectedError("snapshot-too-large");
          mustResync = false;
          return { generation: "1", highWater: "0", expectedRecords: "0", receivedRecords: "0", lastCursor: "0", manifest: false };
        }
        return command === "apply_pending" ? { applied: 0, quarantined: 0, drained: 0 } : {};
      },
    };
    const transport = {
      json: async (path: string) => {
        requests.push(path);
        if (path.startsWith("/v1/events")) {
          eventRequests.push(path);
          if (mustResync) throw new TransportError("status", 409, "resync_required");
          return { events: [], next_after: null, high_water_cursor: "0" };
        }
        if (path === "/v1/snapshot") {
          snapshotRequests.push(path);
          return { high_water_cursor: "0", record_count: "0", compaction_supported: options.repair === true, compaction_generation: "1" };
        }
        if (path === "/v1/devices") return { devices: [] };
        if (path === "/v1/capabilities") return { capabilities: [] };
        throw new Error(path);
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
      // The protocol round runs only with discard; it is needed for the repair case alone.
      ...(options.repair === true ? { discard: async () => undefined } : {}),
    };
    return {
      scheduler: new BrowserScheduler(session, transport),
      begins,
      snapshotRequests,
      eventRequests,
      requests,
      applies,
      contexts,
      allowBegins: () => { refuse = false; },
    };
  }

  it("refuses again after a second rejection without a retry on the next poll", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date("2026-01-01T00:00:00Z") });
    const fixture = refusedImportFixture();

    await fixture.scheduler.poll();
    expect(fixture.begins).toHaveLength(1);

    vi.setSystemTime(Date.now() + SIX_HOURS_MS);
    await fixture.scheduler.poll();
    expect(fixture.begins).toHaveLength(2);

    await fixture.scheduler.poll();
    expect(fixture.begins).toHaveLength(2);

    vi.setSystemTime(Date.now() + SIX_HOURS_MS - 1);
    await fixture.scheduler.poll();
    expect(fixture.begins).toHaveLength(2);

    vi.setSystemTime(Date.now() + 1);
    await fixture.scheduler.poll();
    expect(fixture.begins).toHaveLength(3);
  });


  it("lets one user-requested import attempt run before the window ends", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date("2026-01-01T00:00:00Z") });
    const fixture = refusedImportFixture();
    await fixture.scheduler.poll();
    expect(fixture.begins).toHaveLength(1);

    fixture.scheduler.retrySnapshotImport();
    fixture.allowBegins();
    await fixture.scheduler.poll();
    expect(fixture.begins).toHaveLength(2);
    // A cleared window omits the flag; the host reads an absent flag as not too large.
    expect(fixture.contexts.at(-1)?.snapshotTooLarge).toBeUndefined();
    vi.useRealTimers();
  });
});

/** Exact requests of one gated poll inside the refusal window (metadata reads only; no begin, no pages). */
const EXPECTED_GATED_REQUESTS: string[] = [
  "GET /v1/vault",
  "POST /v1/compaction/capability",
  "GET /v1/snapshot",
  "GET /v1/snapshot",
  "GET /v1/events?after=0&limit=1",
  "GET /v1/events?after=0&limit=100",
];

/** Production-shaped transport: discard, compaction, reclamation and repair reads, as the scheduler runs them. */
function productionRefusedFixture(options: { repairRequired: boolean; reclaim?: boolean; resync?: boolean; events?: (poll: number) => unknown[] }) {
  const requests: string[] = [];
  const begins: string[] = [];
  const ingested: string[] = [];
  const contexts: Record<string, unknown>[] = [];
  let acknowledged = false;
  let polls = 0;
  let mustResync = options.resync !== false;
  const session = {
    hydrate: async () => undefined,
    query: async (command: string, args?: Record<string, unknown>) => {
      if (command === "_worker_apply_server_context") contexts.push(args ?? {});
      if (command === "_worker_identity_metadata") return { vaultId: "vault", deviceId: "device" };
      if (command === "snapshot_progress") return { progress: null };
      if (command === "receive_cursor") return { cursor: "0" };
      if (command === "pending_outbox") return { envelopes: [] };
      if (command === "sync_work_status") return { pendingSeal: false, pendingApply: false, pendingSnapshot: false };
      if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
      if (command === "compaction_status") return { server_supported: false, server_active: false };
      if (command === "contact_repair_status") return { repairRequired: options.repairRequired };
      if (command === "contact_photo_transfer_state") {
        const reclaims = options.reclaim === true && !acknowledged ? [{ attachment_id: "a1", remote_object_id: "r1", release_after_cursor: "0" }] : [];
        return { uploads: [], registrations: [], reclaims };
      }
      return [];
    },
    mutate: async (command: string, args?: Record<string, unknown>) => {
      if (command === "begin_snapshot" || command === "begin_snapshot_manifest") {
        begins.push(command);
        throw new CoreRejectedError("snapshot-too-large");
      }
      if (command === "ingest_batch") {
        for (const event of args?.events as { cursor: string }[]) ingested.push(event.cursor);
        return {};
      }
      if (command === "acknowledge_contact_photo_reclaim") acknowledged = true;
      if (command === "apply_pending") return { applied: 0, quarantined: 0, drained: 0 };
      return { sealed: 0, backfill_complete: true, processed: 0 };
    },
  };
  const transport = {
    json: async (path: string, request?: { method?: string }) => {
      requests.push(`${request?.method ?? "GET"} ${path}`);
      if (path === "/v1/vault") return { vault_id: "vault", device_id: "device", key_epoch: 1, profile_fingerprint: "fingerprint", public_key_profile: {}, encrypted_vault_check_header: btoa("{}") };
      if (path === "/v1/snapshot") return { high_water_cursor: "0", record_count: "0", compaction_supported: true, compaction_active: true, compaction_generation: "3" };
      if (path.startsWith("/v1/events")) {
        polls += 1;
        if (mustResync) throw new TransportError("status", 409, "resync_required");
        return { events: options.events?.(polls) ?? [], next_after: null, high_water_cursor: "0", replay_floor_cursor: "0" };
      }
      if (path === "/v1/devices") return { devices: [] };
      if (path === "/v1/capabilities") return { capabilities: [] };
      throw new Error(path);
    },
    discard: async (path: string, request: { method: string }) => {
      requests.push(`${request.method} ${path}`);
    },
    upload: async () => undefined,
    download: async () => new Uint8Array(),
  };
  return {
    scheduler: new BrowserScheduler(session, transport),
    requests,
    begins,
    ingested,
    contexts,
    allowBegins: () => { mustResync = false; },
  };
}

describe("refused import in production-shaped rounds", () => {
  const SIX_HOURS_MS = 6 * 60 * 60 * 1000;

  afterEach(() => {
    vi.useRealTimers();
  });

  it("makes only metadata reads on gated polls: no import begin, no snapshot page or manifest request", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date("2026-01-01T00:00:00Z") });
    const fixture = productionRefusedFixture({ repairRequired: true, reclaim: true });

    await fixture.scheduler.poll();
    expect(fixture.begins).toHaveLength(1);

    const gated: string[][] = [];
    for (let poll = 0; poll < 3; poll += 1) {
      const before = fixture.requests.length;
      expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });
      gated.push(fixture.requests.slice(before));
    }

    expect(fixture.begins).toHaveLength(1);
    for (const requests of gated) {
      expect(requests.some(request => request.includes("/v1/snapshot/records") || request.includes("/v1/snapshot/manifest"))).toBe(false);
    }
    expect(gated[1]).toEqual(gated[0]);
    expect(gated[2]).toEqual(gated[0]);
    expect(gated[0]).toEqual(EXPECTED_GATED_REQUESTS);
    // The refusal is restored by a status-only write, which the Rust binding accepts without a roster.
    expect(fixture.contexts.some(context => context.devices === null && context.connection === "connected" && context.snapshotTooLarge === true)).toBe(true);
  });

  it("keeps ingesting new replay events while only the optional repair is refused", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date("2026-01-01T00:00:00Z") });
    const fixture = productionRefusedFixture({
      repairRequired: true,
      resync: false,
      events: poll => [{ cursor: String(poll), envelope: {} }],
    });

    expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });
    expect(fixture.begins).toHaveLength(1);
    expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });
    expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });

    expect(fixture.begins).toHaveLength(1);
    expect(fixture.ingested).toEqual(["1", "2", "3"]);
    expect(fixture.contexts.at(-1)).toMatchObject({ connection: "connected", snapshotTooLarge: true });
  });
});

/** A repair import whose begin is accepted and whose append (records or manifest page) is refused as too large. */
function appendRefusalFixture(refused: "page" | "manifest") {
  const requests: string[] = [];
  const begins: string[] = [];
  const appends: string[] = [];
  const contexts: Record<string, unknown>[] = [];
  const progress = (manifest: boolean, receivedRecords = "0") => ({ generation: "1", highWater: "2", expectedRecords: "2", receivedRecords, lastCursor: "0", manifest });
  const session = {
    hydrate: async () => undefined,
    query: async (command: string, args?: Record<string, unknown>) => {
      if (command === "_worker_apply_server_context") contexts.push(args ?? {});
      if (command === "_worker_identity_metadata") return { vaultId: "vault", deviceId: "device" };
      if (command === "snapshot_progress") return { progress: null };
      if (command === "receive_cursor") return { cursor: "0" };
      if (command === "pending_outbox") return { envelopes: [] };
      if (command === "sync_work_status") return { pendingSeal: false, pendingApply: false, pendingSnapshot: false };
      if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
      if (command === "compaction_status") return { server_supported: false, server_active: false };
      if (command === "contact_repair_status") return { repairRequired: true };
      if (command === "contact_photo_transfer_state") return { uploads: [], registrations: [], reclaims: [] };
      return [];
    },
    mutate: async (command: string) => {
      if (command === "begin_snapshot" || command === "begin_snapshot_manifest") {
        begins.push(command);
        return progress(command === "begin_snapshot_manifest");
      }
      if (command === "append_snapshot_manifest") {
        appends.push(command);
        if (refused === "manifest") throw new CoreRejectedError("snapshot-too-large");
        return { progress: progress(true), missing: 2 };
      }
      if (command === "append_snapshot_page") {
        appends.push(command);
        if (refused === "page") throw new CoreRejectedError("snapshot-too-large");
        return progress(true, "2");
      }
      return { sealed: 0, backfill_complete: true, processed: 0, applied: 0, quarantined: 0, drained: 0 };
    },
  };
  const transport = {
    json: async (path: string, request?: { method?: string }) => {
      requests.push(`${request?.method ?? "GET"} ${path}`);
      if (path === "/v1/vault") return { vault_id: "vault", device_id: "device", key_epoch: 1, profile_fingerprint: "fingerprint", public_key_profile: {}, encrypted_vault_check_header: btoa("{}") };
      if (path === "/v1/snapshot") return { high_water_cursor: "2", record_count: "2", manifest_supported: true, max_manifest_page_size: 5000, compaction_supported: true, compaction_generation: "3" };
      if (path.startsWith("/v1/snapshot/manifest")) return { high_water_cursor: "2", compaction_generation: "3", next_after: null, entries: [{ cursor: "1", digest: "0".repeat(64), flags: 0 }, { cursor: "2", digest: "0".repeat(64), flags: 0 }] };
      if (path.startsWith("/v1/snapshot/records")) return { high_water_cursor: "2", records: [{ cursor: "1", envelope: {} }, { cursor: "2", envelope: {} }], next_after: null };
      if (path.startsWith("/v1/events")) throw new TransportError("status", 409, "resync_required");
      if (path === "/v1/devices") return { devices: [] };
      if (path === "/v1/capabilities") return { capabilities: [] };
      throw new Error(path);
    },
    discard: async (path: string, request: { method: string }) => { requests.push(`${request.method} ${path}`); },
    upload: async () => undefined,
    download: async () => new Uint8Array(),
  };
  return { scheduler: new BrowserScheduler(session, transport), requests, begins, appends, contexts };
}

describe("refused append inside a repair import marks the window", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it.each(["page", "manifest"] as const)("defers the repair and stops further import reads after a refused %s append", async refused => {
    vi.useFakeTimers({ toFake: ["Date"], now: new Date("2026-01-01T00:00:00Z") });
    const fixture = appendRefusalFixture(refused);

    expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });
    expect(fixture.begins).toHaveLength(1);
    // The page case first appends the manifest, then the refused records page; the manifest case stops at its refusal.
    expect(fixture.appends.at(-1)).toBe(refused === "page" ? "append_snapshot_page" : "append_snapshot_manifest");
    const appendsBeforeWindow = fixture.appends.length;
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(fixture.contexts.at(-1)).toMatchObject({ connection: "connected", snapshotTooLarge: true });

    const before = fixture.requests.length;
    expect(await fixture.scheduler.poll()).toEqual({ connection: "connected" });
    const inWindow = fixture.requests.slice(before);
    expect(fixture.begins).toHaveLength(1);
    expect(fixture.appends).toHaveLength(appendsBeforeWindow);
    expect(inWindow.some(request => request.includes("/v1/snapshot/records") || request.includes("/v1/snapshot/manifest"))).toBe(false);
  });
});

describe("idle poll replay head observation", () => {
  it("skips redundant _worker_observe_replay_head mutations on unchanged empty polls and observes when high_water_cursor advances", async () => {
    let highWaterCursor = "42";
    const mutations: Array<{ command: string; args: Record<string, unknown> }> = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: highWaterCursor };
        if (command === "sync_progress") return { receivedThrough: highWaterCursor, processedThrough: highWaterCursor, waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string, args: Record<string, unknown>) => {
        mutations.push({ command, args });
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    const scheduler = new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [], high_water_cursor: highWaterCursor, next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(mutations).toEqual([{ command: "_worker_observe_replay_head", args: { highWaterCursor: "42" } }]);

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(mutations).toHaveLength(1);

    highWaterCursor = "43";
    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(mutations).toEqual([
      { command: "_worker_observe_replay_head", args: { highWaterCursor: "42" } },
      { command: "_worker_observe_replay_head", args: { highWaterCursor: "43" } },
    ]);
  });

  it("retries _worker_observe_replay_head on the next empty poll when the mutation rejects", async () => {
    let failFirst = true;
    const observedHeads: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "42" };
        if (command === "sync_progress") return { receivedThrough: "42", processedThrough: "42", waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        return [];
      },
      mutate: async (command: string, args: Record<string, unknown>) => {
        if (command === "_worker_observe_replay_head") {
          observedHeads.push(args);
          if (failFirst) {
            failFirst = false;
            throw new CoreRejectedError("core");
          }
        }
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    const scheduler = new BrowserScheduler(session, {
      json: async path => path.startsWith("/v1/events") ? { events: [], high_water_cursor: "42", next_after: null } : {},
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "error" });
    expect(observedHeads).toEqual([{ highWaterCursor: "42" }]);

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(observedHeads).toEqual([{ highWaterCursor: "42" }, { highWaterCursor: "42" }]);

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(observedHeads).toHaveLength(2);
  });

  it("records the replay head observed on a non-empty replay page and clears it on stop and snapshot resync", async () => {
    let mode: "nonEmpty" | "idle" | "resync" = "nonEmpty";
    const observedHeads: unknown[] = [];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor: "42" };
        if (command === "sync_progress") return { receivedThrough: "42", processedThrough: "42", waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        if (command === "snapshot_progress") return { progress: null };
        return [];
      },
      mutate: async (command: string, args: Record<string, unknown>) => {
        if (command === "_worker_observe_replay_head") observedHeads.push(args);
        if (command === "begin_snapshot") return { generation: "1", highWater: "42", expectedRecords: "0", receivedRecords: "0", lastCursor: "0" };
        return { applied: 0, quarantined: 0, drained: 0 };
      },
    };
    const scheduler = new BrowserScheduler(session, {
      json: async path => {
        if (path.startsWith("/v1/events")) {
          if (mode === "resync") {
            mode = "idle";
            throw new TransportError("status", 409, "resync_required");
          }
          if (mode === "nonEmpty") {
            mode = "idle";
            return { events: [{ cursor: "42", envelope: {} }], high_water_cursor: "42", next_after: null };
          }
          return { events: [], high_water_cursor: "42", next_after: null };
        }
        if (path === "/v1/snapshot") return { high_water_cursor: "42", record_count: "0" };
        return {};
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });

    await scheduler.poll();
    expect(observedHeads).toEqual([{ highWaterCursor: "42" }]);

    await scheduler.poll();
    expect(observedHeads).toHaveLength(1);

    scheduler.stop();
    await scheduler.poll();
    expect(observedHeads).toHaveLength(2);

    mode = "resync";
    await scheduler.poll();
    expect(observedHeads).toHaveLength(3);
  });

  it("keeps observableStatusKey unchanged for ticking presence ages while changing immediately when a non-gateway peer transitions to non-null revoked_at", async () => {
    const initialAgeSeconds = 5;
    const nextAgeSeconds = 25;
    const postRevokeAgeSeconds = 30;
    const peerOffsetSeconds = 10;
    const cursor = "42";
    let presenceAgeSeconds = initialAgeSeconds;
    let peerRevokedAt: string | null = null;
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor };
        if (command === "sync_progress") return { receivedThrough: cursor, processedThrough: cursor, waitingForKeys: "0" };
        if (command === "sync_work_status") return { pendingApply: false };
        if (command === "_worker_apply_server_context") {
          return {
            connection: args.connection,
            deviceRole: "device",
            gateways: [
              {
                id: "22222222-2222-4222-8222-222222222222",
                availability: "Delayed",
                presence: {
                  state: "seen",
                  last_seen_age_seconds: presenceAgeSeconds,
                  lastSeenAgeSeconds: presenceAgeSeconds,
                },
              },
            ],
          };
        }
        return [];
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    const scheduler = new BrowserScheduler(session, {
      json: async path => {
        if (path === "/v1/devices") {
          return {
            devices: [
              {
                device_id: "11111111-1111-4111-8111-111111111111",
                role: "device",
                revoked: false,
                revoked_at: null,
                presence: {
                  state: "connected",
                  last_seen_age_seconds: presenceAgeSeconds,
                  lastSeenAgeSeconds: presenceAgeSeconds,
                },
              },
              {
                device_id: "22222222-2222-4222-8222-222222222222",
                role: "gateway",
                revoked: false,
                revoked_at: null,
                presence: {
                  state: "seen",
                  last_seen_age_seconds: presenceAgeSeconds,
                  lastSeenAgeSeconds: presenceAgeSeconds,
                },
              },
              {
                device_id: "33333333-3333-4333-8333-333333333333",
                role: "device",
                revoked: false,
                revoked_at: peerRevokedAt,
                presence: {
                  state: "seen",
                  last_seen_age_seconds: presenceAgeSeconds + peerOffsetSeconds,
                  lastSeenAgeSeconds: presenceAgeSeconds + peerOffsetSeconds,
                },
              },
            ],
          };
        }
        if (path === "/v1/capabilities") return { capabilities: [] };
        if (path.startsWith("/v1/events")) return { events: [], high_water_cursor: cursor, next_after: null };
        return {};
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    const baselineMutations = scheduler.mutationAttemptCount;
    const baselineKey = scheduler.observableStatusKey();

    presenceAgeSeconds = nextAgeSeconds;
    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(scheduler.mutationAttemptCount).toBe(baselineMutations);
    expect(scheduler.observableStatusKey()).toBe(baselineKey);

    presenceAgeSeconds = 60;
    await scheduler.poll();
    expect(scheduler.observableStatusKey()).not.toBe(baselineKey);

    presenceAgeSeconds = postRevokeAgeSeconds;
    peerRevokedAt = "2026-12-09T21:00:00Z";
    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(scheduler.mutationAttemptCount).toBe(baselineMutations);
    expect(scheduler.observableStatusKey()).not.toBe(baselineKey);
  });

  it("changes observableStatusKey when devices transitions between null and an array under connection: error", async () => {
    const cursor = "42";
    const badRequestStatus = 400;
    const serverErrorStatus = 500;
    let draftSyncFailing = false;
    let replayFailing = false;
    let ownerPromotion = false;
    const contexts: Record<string, unknown>[] = [];
    const rosterDevices = [
      {
        device_id: "11111111-1111-4111-8111-111111111111",
        role: "device",
        revoked: false,
        revoked_at: null,
      },
    ];
    const session = {
      hydrate: async () => undefined,
      query: async (command: string, args: Record<string, unknown>) => {
        if (command === "_worker_identity_metadata") return { vaultId: "vault-1", deviceId: "11111111-1111-4111-8111-111111111111" };
        if (command === "key_status") return { activeEpoch: "1", unlockedEpochs: ["1"] };
        if (command === "compaction_status") return { server_supported: false, server_active: false, backfill_complete: true };
        if (command === "contact_photo_transfer_state") return { uploads: [], registrations: [], reclaims: [] };
        if (command === "sync_work_status") return { pendingSeal: false, pendingApply: false, pendingSnapshot: false };
        if (command === "contact_repair_status") return { repairRequired: false };
        if (command === "_worker_draft_bootstrap_required") return { required: false };
        if (command === "_worker_draft_sync_cursor") return { cursor: "1" };
        if (command === "_worker_draft_review_scan_candidates") return { candidates: [] };
        if (command === "_worker_draft_pending_pushes") return { pushes: [] };
        if (command === "_worker_draft_pending_discards") return { draftIds: [] };
        if (command === "pending_outbox") return { envelopes: [] };
        if (command === "receive_cursor") return { cursor };
        if (command === "sync_progress") return { receivedThrough: cursor, processedThrough: cursor, waitingForKeys: "0" };
        if (command === "_worker_apply_server_context") {
          contexts.push(args);
          return { connection: args.connection, deviceRole: "device", gateways: [] };
        }
        return [];
      },
      mutate: async () => ({ applied: 0, quarantined: 0, drained: 0 }),
    };
    const scheduler = new BrowserScheduler(session, {
      discard: async () => undefined,
      json: async path => {
        if (path === "/v1/vault") {
          return {
            vault_id: "vault-1",
            device_id: "11111111-1111-4111-8111-111111111111",
            key_epoch: 1,
            profile_fingerprint: "fp-1",
            owner_promotion: ownerPromotion,
            public_key_profile: { key_epoch: 1 },
            encrypted_vault_check_header: btoa("{}"),
          };
        }
        if (path === "/v1/snapshot") return { compaction_supported: false };
        if (path.startsWith("/v1/drafts?")) {
          if (draftSyncFailing) throw new TransportError("status", badRequestStatus, "draft_invalid");
          return { changes: [], next_after: "1", more: false };
        }
        if (path.startsWith("/v1/events")) {
          if (replayFailing) throw new TransportError("status", serverErrorStatus, "internal");
          return { events: [], high_water_cursor: cursor, next_after: null };
        }
        if (path === "/v1/devices") return rosterDevices;
        if (path === "/v1/capabilities") return [];
        return {};
      },
      upload: async () => undefined,
      download: async () => new Uint8Array(),
    });

    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    const baselineMutations = scheduler.mutationAttemptCount;
    const baselineKey = scheduler.observableStatusKey();
    ownerPromotion = true;
    await expect(scheduler.poll()).resolves.toEqual({ connection: "connected" });
    expect(scheduler.mutationAttemptCount).toBe(baselineMutations);
    expect(scheduler.observableStatusKey()).not.toBe(baselineKey);

    draftSyncFailing = true;
    await expect(scheduler.poll()).resolves.toEqual({ connection: "error" });
    expect(contexts.at(-1)).toMatchObject({ connection: "error", devices: rosterDevices });
    expect(scheduler.mutationAttemptCount).toBe(baselineMutations);
    const errorWithRosterKey = scheduler.observableStatusKey();

    replayFailing = true;
    await expect(scheduler.poll()).resolves.toEqual({ connection: "error" });
    expect(contexts.at(-1)).toMatchObject({ connection: "error", devices: null });
    expect(scheduler.mutationAttemptCount).toBe(baselineMutations);
    const errorWithoutRosterKey = scheduler.observableStatusKey();
    expect(errorWithoutRosterKey).not.toBe(errorWithRosterKey);

    replayFailing = false;
    await expect(scheduler.poll()).resolves.toEqual({ connection: "error" });
    expect(contexts.at(-1)).toMatchObject({ connection: "error", devices: rosterDevices });
    expect(scheduler.mutationAttemptCount).toBe(baselineMutations);
    const restoredRosterKey = scheduler.observableStatusKey();
    expect(restoredRosterKey).not.toBe(errorWithoutRosterKey);
    expect(restoredRosterKey).toBe(errorWithRosterKey);
  });
});
