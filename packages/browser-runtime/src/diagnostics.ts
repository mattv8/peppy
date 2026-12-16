export type DiagnosticCategory = "sending" | "receiving" | "rcs_link" | "typing" | "contacts" | "notifications" | "sync_performance" | "other";

export type DiagnosticsReportResult = { reportId: string; receivedEvents: number };

export type DiagnosticsState = {
  retainedBytes: number;
  limitBytes: number;
  droppedEvents: number;
  storageError: boolean;
  canSendReport: boolean;
  ingestHost?: string;
  canAutoShare: boolean;
  autoShareEnabled: boolean;
  autoShareExpiresAtMs?: number;
  /** Wall-clock time of the oldest retained line, or null when it cannot be anchored. */
  oldestEventAtMs?: number | null;
  /** Wall-clock time of the newest retained line, or null when it cannot be anchored. */
  newestEventAtMs?: number | null;
};

export type DiagnosticsGrantWireResponse = { grant_token: string; expires_at: number; daily_bytes: number; ingest_url: string };

export type DiagnosticsStoredGrant = { grantToken: string; expiresAtMs: number; streamId: string; ingestUrl: string };

/**
 * `enabled` is the Auto-share consent marker, not a logging setting: new writes set it true only alongside a grant.
 * Legacy records used it as the Verbose marker; a grant is honoured only when the marker is exactly true.
 */
export type DiagnosticsPersistedRecord = { enabled: boolean; current: string; previous: string; grant: DiagnosticsStoredGrant | null };

type Span = { firstMs: number | null; lastMs: number | null };

/** `diagnostics-revocation-unpersisted`: a failed cleanup whose Auto-share revocation could not be recorded, so stored consent may resume after restart. */
export class BrowserDiagnosticsError extends Error {
  readonly code: "diagnostics-storage" | "diagnostics-upload" | "diagnostics-auto-share" | "diagnostics-revocation-unpersisted";

  constructor(code: "diagnostics-storage" | "diagnostics-upload" | "diagnostics-auto-share" | "diagnostics-revocation-unpersisted", message: string) {
    super(message);
    this.name = "BrowserDiagnosticsError";
    this.code = code;
  }
}

export const WEB_DIAGNOSTIC_EVENTS = {
  DIAGNOSTIC_STATE: 24,
  LIVE_TYPING: 29,
  LIVE_SOCKET: 30,
  TYPING_SEND: 31,
  TYPING_INBOUND: 32,
  HEAD_TYPING: 33,
  DATABASE_FAULT: 36,
  DRAFT: 37,
  SESSION_START: 38,
} as const;

export const WEB_DIAGNOSTIC_FIELDS = {
  DELAY_MS: 4,
  ATTEMPT: 5,
  COUNT: 19,
  OUTCOME: 28,
  REASON: 29,
  DROPPED: 34,
  ENABLED: 35,
  SQLITE_CODE: 70,
  SITE: 71,
  LINE: 72,
  AGE_MS: 73,
  DRAFT_STAGE: 74,
  WALL_CLOCK_MS: 75,
} as const;

export const WEB_TYPING_SEND_OUTCOMES = {
  SEALED: 1,
  NOT_SEALED: 2,
  NO_TARGET: 3,
  TRANSMIT_REFUSED: 4,
  NOT_CURRENT: 5,
} as const;

export const WEB_TYPING_INBOUND_OUTCOMES = {
  DISPLAY_STARTED: 1,
  DISPLAY_STOPPED: 2,
  REPLY_SENT: 3,
  FOLLOW_UPS_SENT: 4,
  NOTHING: 5,
  NOT_CURRENT: 6,
  REPLY_REFUSED: 7,
} as const;

export interface DiagnosticsBackingStore {
  read(): Promise<DiagnosticsPersistedRecord | null>;
  write(record: DiagnosticsPersistedRecord): Promise<void>;
  deleteAll(): Promise<void>;
}

/** Durable record of Auto-share grants whose wipe failed completely, so a restart cannot resurrect them. */
export interface DiagnosticsRevocationStore {
  isRevoked(streamId: string): Promise<boolean>;
  markRevoked(streamId: string): Promise<void>;
  clear(streamId: string): Promise<void>;
}

export type BrowserDiagnosticsControllerOptions = {
  store?: DiagnosticsBackingStore;
  revocationStore?: DiagnosticsRevocationStore;
  appVersion?: string;
  environment?: "production" | "development";
  configuredIngestUrl?: string;
  isHostedSession?: () => boolean;
  mintGrant?: (signal: AbortSignal) => Promise<DiagnosticsGrantWireResponse>;
  fetchImpl?: typeof fetch;
  nowMs?: () => number;
  monotonicMs?: () => number;
  periodicIntervalMs?: number;
};

type IngestEndpoint = { host: string; baseUrl: string };

type SpoolEntry = { line: string; bytes: number };

type ParsedLine = { event: number; session: number; timestampMs: number; trace: number; fields: Array<[number, number]> };

type OtlpAnyValue = { stringValue: string } | { intValue: string };

type OtlpKeyValue = { key: string; value: OtlpAnyValue };

type OtlpLogRecord = { timeUnixNano: string; body: { stringValue: string }; attributes: OtlpKeyValue[] };

type UploadKind = { type: "report"; reportId: string; category: DiagnosticCategory } | { type: "continuous"; streamId: string };

const MAX_LINE_BYTES = 512;
const MAX_REPORT_BODY_BYTES = 4 * 1024 * 1024;
const ROTATE_BYTES = 2 * 1024 * 1024;
const LIMIT_BYTES = 4 * 1024 * 1024;
const EXPORT_BYTES = 4 * 1024 * 1024;
const SPOOL_BYTES = 512 * 1024;
// OTLP JSON expands raw lines roughly 8-10x, so report and batch line budgets keep decompressed bodies under 4 MiB.
const REPORT_MAX_BYTES = 320 * 1024;
const REPORT_MAX_LINES = 3_000;
const CONTINUOUS_BATCH_MAX_LINES = 2_000;
const CONTINUOUS_BATCH_MAX_BYTES = 256 * 1024;
const DEFAULT_PERIODIC_INTERVAL_MS = 10 * 60_000;
// Recorded lines persist at most this long after the first unsaved line; one snapshot write covers the whole batch.
const PERSIST_DELAY_MS = 1_000;
const EMPTY_SPAN: Span = { firstMs: null, lastMs: null };
const BACKOFF_MS = [60_000, 120_000, 240_000, 480_000, 900_000] as const;
const DEFAULT_DB_NAME = "peppy-diagnostics-v1";
const REVOCATION_DB_NAME = "peppy-diagnostics-revoked";
const DEVICE_WIPE_MARKER = "device-wipe-pending";
const MAX_GRANT_LIFETIME_MS = (604800 + 300) * 1000;
const CLEANUP_FAILED_MESSAGE = "Could not clear diagnostics storage.";
const CLEANUP_REVOKED_MESSAGE = "Could not clear diagnostics storage; Auto-share was revoked and the revocation was recorded.";
const CLEANUP_UNRECORDED_MESSAGE = "Could not clear diagnostics storage, and the Auto-share revocation could not be recorded; stored consent may remain on disk.";
const IDB_RECORDS_STORE = "records";
const IDB_RECORD_KEY = "diagnostics";
const REPORT_ID_ALPHABET = "23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const LINE_PATTERN = /^event=([0-9]+) session=([0-9]+) timestamp_ms=([0-9]+) trace=([0-9]+)((?: [0-9]+=-?[0-9]+)*)$/;
const EVENT_NAMES = new Map<number, string>(Object.entries(WEB_DIAGNOSTIC_EVENTS).map(([name, code]): [number, string] => [code, name.toLowerCase()]));
const FIELD_NAMES = new Map<number, string>(Object.entries(WEB_DIAGNOSTIC_FIELDS).map(([name, code]): [number, string] => [code, name.toLowerCase()]));

export function createMemoryDiagnosticsStore(): DiagnosticsBackingStore {
  let stored: DiagnosticsPersistedRecord | null = null;
  return {
    async read() {
      return stored ? structuredClone(stored) : null;
    },
    async write(record) {
      stored = structuredClone(record);
    },
    async deleteAll() {
      stored = null;
    },
  };
}

export function createIndexedDbDiagnosticsStore(options: { indexedDB?: IDBFactory; dbName?: string } = {}): DiagnosticsBackingStore {
  const database = createIndexedDbKeyValue<DiagnosticsPersistedRecord>({ indexedDB: options.indexedDB, dbName: options.dbName ?? DEFAULT_DB_NAME });
  return {
    read: () => database.get(IDB_RECORD_KEY),
    write: (record) => database.put(IDB_RECORD_KEY, record),
    deleteAll: () => database.deleteDatabase(),
  };
}

export function createIndexedDbRevocationStore(options: { indexedDB?: IDBFactory; dbName?: string } = {}): DiagnosticsRevocationStore {
  const database = createIndexedDbKeyValue<true>({ indexedDB: options.indexedDB, dbName: options.dbName ?? REVOCATION_DB_NAME });
  return {
    async isRevoked(streamId) {
      return (await database.get(streamId)) !== null;
    },
    async markRevoked(streamId) {
      await database.put(streamId, true);
    },
    async clear(streamId) {
      await database.remove(streamId);
    },
  };
}

export function createMemoryDiagnosticsRevocationStore(): DiagnosticsRevocationStore {
  const revoked = new Set<string>();
  return {
    async isRevoked(streamId) {
      return revoked.has(streamId);
    },
    async markRevoked(streamId) {
      revoked.add(streamId);
    },
    async clear(streamId) {
      revoked.delete(streamId);
    },
  };
}

type IndexedDbKeyValue<T> = {
  get(key: string): Promise<T | null>;
  put(key: string, value: T): Promise<void>;
  remove(key: string): Promise<void>;
  deleteDatabase(): Promise<void>;
};

// Reads never create the database: absence is detected before any open when the factory can list databases.
function createIndexedDbKeyValue<T>(options: { indexedDB?: IDBFactory; dbName: string }): IndexedDbKeyValue<T> {
  const dbName = options.dbName;
  const factory = (): IDBFactory | undefined => options.indexedDB ?? globalThis.indexedDB;
  let connection: Promise<IDBDatabase> | null = null;

  function openDatabase(idb: IDBFactory): Promise<IDBDatabase> {
    if (connection) return connection;
    const pending = new Promise<IDBDatabase>((resolve, reject) => {
      const request = idb.open(dbName, 1);
      request.onupgradeneeded = () => {
        request.result.createObjectStore(IDB_RECORDS_STORE);
      };
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    connection = pending;
    pending.catch(() => {
      connection = null;
    });
    return pending;
  }

  async function openExistingDatabase(idb: IDBFactory): Promise<IDBDatabase | null> {
    if (typeof idb.databases === "function") {
      const databases = await idb.databases();
      if (!databases.some((database) => database.name === dbName)) return null;
      return openDatabase(idb);
    }
    if (connection) return connection;
    return new Promise((resolve, reject) => {
      const request = idb.open(dbName, 1);
      let absent = false;
      request.onupgradeneeded = (event) => {
        if (event.oldVersion === 0) {
          absent = true;
          request.transaction?.abort();
        }
      };
      request.onsuccess = () => {
        connection = Promise.resolve(request.result);
        resolve(request.result);
      };
      request.onerror = () => absent && request.error?.name === "AbortError" ? resolve(null) : reject(request.error);
    });
  }

  return {
    async get(key) {
      const idb = factory();
      if (!idb) return null;
      const database = await openExistingDatabase(idb);
      if (!database) return null;
      const transaction = database.transaction(IDB_RECORDS_STORE, "readonly");
      const value = await requestValue<T | undefined>(transaction.objectStore(IDB_RECORDS_STORE).get(key));
      return value ?? null;
    },
    async put(key, value) {
      const idb = factory();
      if (!idb) throw new Error("IndexedDB is unavailable.");
      const database = await openDatabase(idb);
      const transaction = database.transaction(IDB_RECORDS_STORE, "readwrite");
      transaction.objectStore(IDB_RECORDS_STORE).put(value, key);
      await transactionDone(transaction);
    },
    async remove(key) {
      const idb = factory();
      if (!idb) return;
      const database = await openExistingDatabase(idb);
      if (!database) return;
      const transaction = database.transaction(IDB_RECORDS_STORE, "readwrite");
      transaction.objectStore(IDB_RECORDS_STORE).delete(key);
      await transactionDone(transaction);
    },
    async deleteDatabase() {
      const idb = factory();
      if (!idb) return;
      const open = connection;
      connection = null;
      if (open) (await open.catch(() => null))?.close();
      await new Promise<void>((resolve, reject) => {
        const request = idb.deleteDatabase(dbName);
        request.onsuccess = () => resolve();
        request.onerror = () => reject(request.error);
        request.onblocked = () => reject(new Error("IndexedDB deletion blocked."));
      });
    },
  };
}

function requestValue<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

function transactionDone(transaction: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onerror = () => reject(transaction.error);
    transaction.onabort = () => reject(transaction.error);
  });
}

export function generateReportId(): string {
  const bytes = new Uint8Array(8);
  crypto.getRandomValues(bytes);
  // 32 divides 256, so taking each byte modulo 32 is unbiased.
  let suffix = "";
  for (const byte of bytes) suffix += REPORT_ID_ALPHABET[byte % REPORT_ID_ALPHABET.length];
  return `PEPPY-${suffix}`;
}

export async function serializeGzippedOtlp(params: {
  lines: readonly string[];
  appVersion: string;
  environment: "production" | "development";
  kind: UploadKind;
  nowEpochNanos: bigint;
}): Promise<{ payload: Uint8Array<ArrayBuffer>; eventCount: number; consumedLines: number }> {
  const parsed = params.lines.map((raw, index) => ({ line: parseLine(raw), index }))
    .filter((entry): entry is { line: ParsedLine; index: number } => entry.line !== null);

  const anchors = new Map<number, { wallClockMs: number; timestampMs: number }>();
  for (const { line } of parsed) {
    if (line.event !== WEB_DIAGNOSTIC_EVENTS.SESSION_START) continue;
    const wallClock = line.fields.find(([code]) => code === WEB_DIAGNOSTIC_FIELDS.WALL_CLOCK_MS);
    if (wallClock) anchors.set(line.session, { wallClockMs: wallClock[1], timestampMs: line.timestampMs });
  }

  const logRecords: OtlpLogRecord[] = [];
  const recordLines: number[] = [];
  const recordAnchors: boolean[] = [];
  for (const { line, index } of parsed) {
    const eventName = EVENT_NAMES.get(line.event);
    if (eventName === undefined) continue;
    const anchor = anchors.get(line.session);
    const estimatedWallClockMs = anchor ? anchor.wallClockMs + (line.timestampMs - anchor.timestampMs) : undefined;
    const fieldAttributes = line.fields.flatMap(([code, value]): OtlpKeyValue[] => {
      const name = FIELD_NAMES.get(code);
      return name === undefined ? [] : [intAttribute(`peppy.field.${name}`, value)];
    });
    logRecords.push({
      timeUnixNano: params.nowEpochNanos.toString(),
      body: { stringValue: "" },
      attributes: [
        stringAttribute("peppy.app_version", params.appVersion),
        ...identityAttributes(params.kind),
        intAttribute("peppy.session_token", line.session),
        intAttribute("peppy.client_timestamp_ms", line.timestampMs),
        intAttribute("peppy.event_code", line.event),
        stringAttribute("peppy.event_name", eventName),
        intAttribute("peppy.trace_seq", line.trace),
        ...fieldAttributes,
        ...(estimatedWallClockMs === undefined ? [] : [intAttribute("peppy.estimated_wall_clock_ms", estimatedWallClockMs)]),
      ],
    });
    recordLines.push(index);
    recordAnchors.push(line.event === WEB_DIAGNOSTIC_EVENTS.SESSION_START);
  }

  const body = {
    resourceLogs: [
      {
        resource: {
          attributes: [
            stringAttribute("service.namespace", "peppy"),
            stringAttribute("service.name", "peppy-client-diagnostics"),
            stringAttribute("deployment.environment", params.environment),
            stringAttribute("client.platform", "web"),
            stringAttribute("diagnostics.ingest_kind", params.kind.type),
          ],
        },
        scopeLogs: [{ scope: { name: "peppy.diagnostics", version: "1" }, logRecords }],
      },
    ],
  };
  let json = JSON.stringify(body);
  const encoder = new TextEncoder();
  let truncated = false;
  if (encoder.encode(json).byteLength > MAX_REPORT_BODY_BYTES) {
    const sizes = logRecords.map((record) => encoder.encode(JSON.stringify(record)).byteLength + 1);
    let bytes = encoder.encode(json).byteLength;
    if (params.kind.type === "continuous") {
      while (logRecords.length > 0 && bytes > MAX_REPORT_BODY_BYTES) {
        truncated = true;
        bytes -= sizes.pop() ?? 0;
        logRecords.pop();
        recordLines.pop();
      }
    } else {
      const removed = new Set<number>();
      for (const anchor of [false, true]) {
        for (let index = 0; index < logRecords.length && bytes > MAX_REPORT_BODY_BYTES; index++) {
          if (recordAnchors[index] !== anchor) continue;
          removed.add(index);
          bytes -= sizes[index];
        }
      }
      const kept = logRecords.filter((_, index) => !removed.has(index));
      logRecords.splice(0, logRecords.length, ...kept);
    }
    json = JSON.stringify(body);
  }
  if (encoder.encode(json).byteLength > MAX_REPORT_BODY_BYTES) {
    throw new BrowserDiagnosticsError("diagnostics-upload", "Diagnostics upload metadata exceeds the size limit.");
  }
  const consumedLines = params.kind.type === "continuous" && truncated
    ? Math.max(1, (recordLines.at(-1) ?? -1) + 1)
    : params.lines.length;
  return { payload: await gzip(json), eventCount: logRecords.length, consumedLines };
}

export class BrowserDiagnosticsController {
  private readonly store: DiagnosticsBackingStore;
  private readonly revocationStore: DiagnosticsRevocationStore;
  private readonly appVersion: string;
  private readonly environment: "production" | "development";
  private readonly ingest: IngestEndpoint | null;
  private readonly isHostedSession: () => boolean;
  private readonly mintGrant: ((signal: AbortSignal) => Promise<DiagnosticsGrantWireResponse>) | undefined;
  private readonly fetchImpl: typeof fetch;
  private readonly nowMsSource: () => number;
  private readonly monotonicMs: () => number;
  private readonly periodicIntervalMs: number;

  private hydration: Promise<void> | null = null;
  private recorderReady = false;
  private current = "";
  private currentBytes = 0;
  private currentSpan: Span = EMPTY_SPAN;
  private previous = "";
  private previousBytes = 0;
  private previousSpan: Span = EMPTY_SPAN;
  private droppedEvents = 0;
  private recordDirty = false;
  private recordTimer: ReturnType<typeof setTimeout> | null = null;
  private storageError = false;
  private grant: DiagnosticsStoredGrant | null = null;
  private knownStreamId: string | null = null;
  private autoShareEnabled = false;
  private spool: SpoolEntry[] = [];
  private spoolBytes = 0;
  private sessionToken = 0;
  private traceSeq = 0;
  private epoch = 0;
  private transitionEpoch = 0;
  private reportGeneration = 0;
  private cleanupsInProgress = 0;
  private inFlightMint: Promise<DiagnosticsState> | null = null;
  private persistChain: Promise<void> = Promise.resolve();
  private persistQueued = false;
  private flushInFlight: Promise<void> | null = null;
  private uploadAbort: AbortController | null = null;
  private mintAbort: AbortController | null = null;
  private flushTimer: ReturnType<typeof setInterval> | null = null;
  private failures = 0;
  private nextAllowedFlushMs = 0;

  constructor(options: BrowserDiagnosticsControllerOptions = {}) {
    this.store = options.store ?? createMemoryDiagnosticsStore();
    this.revocationStore = options.revocationStore ?? (options.store ? createIndexedDbRevocationStore() : createMemoryDiagnosticsRevocationStore());
    this.appVersion = options.appVersion ?? "unknown";
    this.environment = options.environment ?? "production";
    this.ingest = options.configuredIngestUrl === undefined ? null : parseIngestUrl(options.configuredIngestUrl);
    this.isHostedSession = options.isHostedSession ?? (() => false);
    this.mintGrant = options.mintGrant;
    this.fetchImpl = options.fetchImpl ?? ((input, init) => fetch(input, init));
    this.nowMsSource = options.nowMs ?? (() => Date.now());
    this.monotonicMs = options.monotonicMs ?? (() => performance.now());
    this.periodicIntervalMs = options.periodicIntervalMs ?? DEFAULT_PERIODIC_INTERVAL_MS;
    // No hydration here: the host starts recording explicitly, so an unused controller holds no store reads or timers.
  }

  hydrate(): Promise<void> {
    this.hydration ??= this.loadPersisted();
    return this.hydration;
  }

  async getState(): Promise<DiagnosticsState> {
    await this.hydrate();
    return this.snapshotState();
  }

  /** Writes any unsaved recorded lines now. Callers use it at lifecycle boundaries such as page hide. */
  async flushPersistence(): Promise<void> {
    await this.hydrate();
    if (this.recordDirty) await this.persist();
    await this.persistChain;
  }

  record(event: number, fields: ReadonlyArray<readonly [number, number]> = [], trace?: number): void {
    // Readiness gate: lines recorded before the persisted state is loaded would otherwise be overwritten by it.
    if (!this.recorderReady) return;
    const timestamp = this.now();
    const traceSeq = trace ?? ++this.traceSeq;
    let line = `event=${event} session=${this.sessionToken} timestamp_ms=${timestamp} trace=${traceSeq}`;
    for (const [code, value] of fields) line += ` ${code}=${value}`;
    // The pattern admits only ASCII, so the string length equals the UTF-8 byte length.
    if (line.length > MAX_LINE_BYTES || !LINE_PATTERN.test(line)) {
      this.droppedEvents += 1;
      return;
    }
    this.appendLine(line, timestamp);
  }

  async exportLog(): Promise<string> {
    const generation = this.reportGeneration;
    if (this.cleanupsInProgress > 0) throw new BrowserDiagnosticsError("diagnostics-storage", "Diagnostics cleanup is in progress.");
    await this.hydrate();
    if (this.cleanupsInProgress > 0 || generation !== this.reportGeneration) throw new BrowserDiagnosticsError("diagnostics-storage", "Diagnostics export was cancelled.");
    const events = [...EVENT_NAMES].map(([code, name]) => `${name}:${code}`).join(",");
    const fields = [...FIELD_NAMES].map(([code, name]) => `${name}:${code}`).join(",");
    const header = `schema=1 platform=web version=${this.appVersion} events=${events} fields=${fields}\n`;
    const lines = boundTail(this.retainedLines(), EXPORT_BYTES);
    return header + lines.map((line) => `${line}\n`).join("");
  }

  /**
   * Removes retained records and ends Auto-share, discarding its pending uploads. Recording continues. A failed cleanup
   * throws diagnostics-storage: the message says whether the Auto-share revocation was recorded, or warns that stored
   * consent may remain on disk when it could not be recorded.
   */
  async clear(): Promise<DiagnosticsState> {
    this.cleanupsInProgress++;
    this.reportGeneration++;
    this.transitionEpoch++;
    this.mintAbort?.abort();
    try {
      await this.hydrate();
      await this.inFlightMint?.catch(() => {});
      await this.persistChain;
      const stored = await this.readStored();
      const autoShareActive = this.autoShareEnabled || this.grant !== null || stored.record?.grant != null;
      const streamId = this.grant?.streamId ?? stored.record?.grant?.streamId;
      this.endAutoShare();
      this.clearRetainedLines();
      if (autoShareActive || !stored.readable) {
        await this.deleteStore([streamId], !stored.readable && streamId === undefined);
      } else if (stored.record !== null) {
        await this.persistClearedLines();
      }
      return this.snapshotState();
    } finally {
      this.cleanupsInProgress--;
    }
  }

  /**
   * Destructive wipe for removal events (explicit unenroll, account deletion, device revocation, vault replacement):
   * fences in-flight work, ends Auto-share, deletes every retained record and the stored consent, then starts a fresh
   * session so recording resumes for the new context. A failed cleanup throws like `clear`.
   */
  async wipeOnDeviceRemoval(): Promise<void> {
    this.cleanupsInProgress++;
    this.reportGeneration++;
    this.transitionEpoch++;
    this.mintAbort?.abort();
    try {
      await this.hydrate();
      await this.inFlightMint?.catch(() => {});
      await this.persistChain;
      const stored = await this.readStored();
      const streamId = this.grant?.streamId ?? stored.record?.grant?.streamId;
      this.endAutoShare();
      this.clearRetainedLines();
      this.recorderReady = false;
      let markerWritten = false;
      try {
        await this.revocationStore.markRevoked(DEVICE_WIPE_MARKER);
        markerWritten = true;
      } catch {
        // Deletion can still succeed even when the independent marker store is unavailable.
      }
      await this.deleteStore([streamId], !stored.readable && streamId === undefined);
      if (markerWritten) {
        try {
          await this.revocationStore.clear(DEVICE_WIPE_MARKER);
        } catch {
          this.storageError = true;
          throw new BrowserDiagnosticsError("diagnostics-storage", "Could not complete diagnostics device wipe.");
        }
      }
      this.recorderReady = true;
      this.emitSessionStart();
    } finally {
      this.cleanupsInProgress--;
    }
  }

  async sendReport(category: DiagnosticCategory): Promise<DiagnosticsReportResult> {
    const generation = this.reportGeneration;
    if (this.cleanupsInProgress > 0) throw new BrowserDiagnosticsError("diagnostics-upload", "Diagnostics cleanup is in progress.");
    await this.hydrate();
    if (this.cleanupsInProgress > 0 || generation !== this.reportGeneration) throw new BrowserDiagnosticsError("diagnostics-upload", "Diagnostics report was cancelled.");
    if (!this.ingest) throw new BrowserDiagnosticsError("diagnostics-upload", "Diagnostics upload is not configured.");
    if (this.currentBytes + this.previousBytes === 0) throw new BrowserDiagnosticsError("diagnostics-upload", "There are no diagnostics to send.");
    const reportId = generateReportId();
    const { payload, eventCount } = await serializeGzippedOtlp({
      lines: boundReportLines(this.retainedLines(), REPORT_MAX_BYTES, REPORT_MAX_LINES),
      appVersion: this.appVersion,
      environment: this.environment,
      kind: { type: "report", reportId, category },
      nowEpochNanos: this.nowEpochNanos(),
    });
    if (this.cleanupsInProgress > 0 || generation !== this.reportGeneration) throw new BrowserDiagnosticsError("diagnostics-upload", "Diagnostics report was cancelled.");
    let response: Response;
    try {
      response = await this.fetchImpl(`${this.ingest.baseUrl}/report/v1/logs`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "Content-Encoding": "gzip" },
        body: payload,
        credentials: "omit",
        cache: "no-store",
        redirect: "error",
      });
    } catch {
      throw new BrowserDiagnosticsError("diagnostics-upload", "Diagnostics report upload failed.");
    }
    if (!response.ok) throw new BrowserDiagnosticsError("diagnostics-upload", `Diagnostics report upload failed with status ${response.status}.`);
    return { reportId, receivedEvents: eventCount };
  }

  /**
   * Turns Auto-share on or off. Turning it off ends the grant durably. A failed cleanup throws diagnostics-storage:
   * the message says whether the Auto-share revocation was recorded, or warns that stored consent may remain on disk
   * when it could not be recorded.
   */
  async setAutoShare(enabled: boolean): Promise<DiagnosticsState> {
    const requestedEpoch = this.transitionEpoch;
    if (!enabled) {
      this.transitionEpoch++;
      await this.releaseAutoShare();
      return this.snapshotState();
    }
    await this.hydrate();
    if (requestedEpoch !== this.transitionEpoch) throw new BrowserDiagnosticsError("diagnostics-auto-share", "Auto-share was cancelled.");
    if (this.autoShareEnabled) return this.snapshotState();
    if (this.inFlightMint) return this.inFlightMint;
    if (!this.snapshotState().canAutoShare || !this.mintGrant) {
      throw new BrowserDiagnosticsError("diagnostics-auto-share", "Auto-share is available only in hosted sessions.");
    }
    const epoch = this.transitionEpoch;
    const mint = this.mintGrant;
    const task = this.activateAutoShare(mint, epoch);
    this.inFlightMint = task;
    try {
      return await task;
    } finally {
      if (this.inFlightMint === task) this.inFlightMint = null;
    }
  }

  private async activateAutoShare(mint: (signal: AbortSignal) => Promise<DiagnosticsGrantWireResponse>, epoch: number): Promise<DiagnosticsState> {
    const grant = await this.mintAutoShareGrant(mint);
    if (epoch !== this.transitionEpoch) throw new BrowserDiagnosticsError("diagnostics-auto-share", "Auto-share was cancelled.");
    await this.persistChain;
    if (epoch !== this.transitionEpoch) throw new BrowserDiagnosticsError("diagnostics-auto-share", "Auto-share was cancelled.");
    try {
      await this.store.write(this.snapshotRecord(grant));
      this.storageError = false;
    } catch {
      this.storageError = true;
      await this.wipeStore(grant.streamId).catch(() => {});
      throw new BrowserDiagnosticsError("diagnostics-storage", "Could not store Auto-share grant.");
    }
    if (epoch !== this.transitionEpoch) {
      // The minted stream is passed so a rollback can revoke it even if the primary store cannot be read or deleted.
      await this.wipeStore(grant.streamId).catch(() => {});
      throw new BrowserDiagnosticsError("diagnostics-auto-share", "Auto-share was cancelled.");
    }
    this.grant = grant;
    this.autoShareEnabled = true;
    this.knownStreamId = grant.streamId;
    this.startPeriodicFlush();
    // A new stream begins with its own session anchor; earlier retained lines are never backfilled into it.
    this.emitSessionStart();
    await this.persist();
    return this.snapshotState();
  }

  flushSpoolOnce(): Promise<void> {
    this.flushInFlight ??= this.runFlush().finally(() => {
      this.flushInFlight = null;
    });
    return this.flushInFlight;
  }

  /**
   * Ends Auto-share at lifecycle end (sign-out, expiry of the session). Retained records are kept. A failed cleanup
   * throws diagnostics-storage: the message says whether the revocation was recorded, or warns that stored consent
   * may remain on disk when it could not be recorded.
   */
  async wipeOnLifecycleEnd(): Promise<void> {
    this.transitionEpoch++;
    await this.releaseAutoShare();
  }

  /** Clean worker shutdown: stops the periodic flush and in-flight requests, keeping persisted grant and logs. Callers flush persistence separately. */
  stopTimer(): void {
    this.stopPeriodicFlush();
    this.uploadAbort?.abort();
    this.uploadAbort = null;
    this.mintAbort?.abort();
    this.mintAbort = null;
  }

  private async loadPersisted(): Promise<void> {
    try {
      if (await this.revocationStore.isRevoked(DEVICE_WIPE_MARKER)) {
        await this.store.deleteAll();
        await this.revocationStore.clear(DEVICE_WIPE_MARKER);
      }
    } catch {
      this.storageError = true;
      return;
    }
    let record: DiagnosticsPersistedRecord | null = null;
    try {
      record = await this.store.read();
    } catch {
      this.storageError = true;
    }
    if (record) {
      this.current = typeof record.current === "string" ? record.current : "";
      this.currentBytes = utf8Length(this.current);
      this.currentSpan = spanOf(this.current);
      this.previous = typeof record.previous === "string" ? record.previous : "";
      this.previousBytes = utf8Length(this.previous);
      this.previousSpan = spanOf(this.previous);
    }
    this.startRecorder();
    if (!record) return;

    // Fail closed: only an exact legacy-or-current consent marker with a usable, unrevoked grant resumes Auto-share.
    const candidate = record.enabled === true ? record.grant ?? null : null;
    const grant = candidate && (await this.isUsableStoredGrant(candidate)) ? candidate : null;
    if (record.grant !== null && record.grant !== undefined && grant === null) {
      await this.wipeStore().catch(() => {});
      return;
    }
    if (grant) {
      this.grant = grant;
      this.knownStreamId = grant.streamId;
      this.autoShareEnabled = true;
      this.startPeriodicFlush();
    }
  }

  private startRecorder(): void {
    this.recorderReady = true;
    this.emitSessionStart();
  }

  private async isUsableStoredGrant(grant: DiagnosticsStoredGrant): Promise<boolean> {
    if (!this.isHostedSession()) return false;
    const grantIngest = typeof grant.ingestUrl === "string" ? parseIngestUrl(grant.ingestUrl) : null;
    if (!this.ingest || !grantIngest || !sameHost(grantIngest, this.ingest)) return false;
    if (typeof grant.grantToken !== "string" || !grant.grantToken || typeof grant.streamId !== "string" || !grant.streamId) return false;
    if (!Number.isSafeInteger(grant.expiresAtMs) || grant.expiresAtMs <= this.now() || grant.expiresAtMs > this.now() + MAX_GRANT_LIFETIME_MS) return false;
    return !(await this.isRevoked(grant.streamId)) && this.isHostedSession();
  }

  private async isRevoked(streamId: string): Promise<boolean> {
    try {
      return await this.revocationStore.isRevoked(streamId);
    } catch {
      // Fail closed: an unreadable revocation record must not resurrect Auto-share.
      return true;
    }
  }

  private snapshotState(): DiagnosticsState {
    return {
      retainedBytes: this.currentBytes + this.previousBytes,
      limitBytes: LIMIT_BYTES,
      droppedEvents: this.droppedEvents,
      storageError: this.storageError,
      canSendReport: this.ingest !== null,
      ingestHost: this.ingest?.host,
      canAutoShare: this.ingest !== null && this.isHostedSession(),
      autoShareEnabled: this.autoShareEnabled,
      autoShareExpiresAtMs: this.autoShareEnabled ? this.grant?.expiresAtMs : undefined,
      oldestEventAtMs: this.oldestRetainedMs(),
      newestEventAtMs: this.newestRetainedMs(),
    };
  }

  // Cached per segment, including clock rollbacks; unknown coverage propagates across segments.
  private oldestRetainedMs(): number | null {
    const spans = [this.previousBytes > 0 ? this.previousSpan : null, this.currentBytes > 0 ? this.currentSpan : null].filter((span): span is Span => span !== null);
    return spans.length === 0 || spans.some(span => span.firstMs === null) ? null : Math.min(...spans.map(span => span.firstMs!));
  }

  private newestRetainedMs(): number | null {
    const spans = [this.previousBytes > 0 ? this.previousSpan : null, this.currentBytes > 0 ? this.currentSpan : null].filter((span): span is Span => span !== null);
    return spans.length === 0 || spans.some(span => span.lastMs === null) ? null : Math.max(...spans.map(span => span.lastMs!));
  }

  private now(): number {
    return Math.trunc(this.nowMsSource());
  }

  private nowEpochNanos(): bigint {
    return BigInt(this.now()) * 1_000_000n;
  }

  private emitSessionStart(): void {
    this.sessionToken = randomSessionToken();
    this.record(WEB_DIAGNOSTIC_EVENTS.SESSION_START, [[WEB_DIAGNOSTIC_FIELDS.WALL_CLOCK_MS, this.now()]]);
  }

  private appendLine(line: string, timestamp: number): void {
    const bytes = line.length + 1;
    if (this.currentBytes + bytes > ROTATE_BYTES) this.rotate();
    const wasEmpty = this.currentBytes === 0;
    this.current += `${line}\n`;
    this.currentBytes += bytes;
    this.currentSpan = includeTimestamp(this.currentSpan, timestamp, wasEmpty);
    if (this.autoShareEnabled) this.pushSpool(line, bytes);
    this.markRecordDirty();
  }

  private rotate(): void {
    this.previous = this.current;
    this.previousBytes = this.currentBytes;
    this.previousSpan = this.currentSpan;
    this.current = "";
    this.currentBytes = 0;
    this.currentSpan = EMPTY_SPAN;
  }

  private clearRetainedLines(): void {
    this.current = "";
    this.currentBytes = 0;
    this.currentSpan = EMPTY_SPAN;
    this.previous = "";
    this.previousBytes = 0;
    this.previousSpan = EMPTY_SPAN;
    this.droppedEvents = 0;
    this.cancelRecordTimer();
  }

  // Lines recorded within the delay share one pending write instead of rewriting the store per event.
  private markRecordDirty(): void {
    this.recordDirty = true;
    if (this.recordTimer !== null) return;
    const timer = setTimeout(() => {
      this.recordTimer = null;
      if (this.recordDirty) void this.persist();
    }, PERSIST_DELAY_MS);
    (timer as unknown as { unref?: () => void }).unref?.();
    this.recordTimer = timer;
  }

  private cancelRecordTimer(): void {
    if (this.recordTimer !== null) clearTimeout(this.recordTimer);
    this.recordTimer = null;
    this.recordDirty = false;
  }

  private pushSpool(line: string, bytes: number): void {
    this.spool.push({ line, bytes });
    this.spoolBytes += bytes;
    while (this.spoolBytes > SPOOL_BYTES && this.spool.length > 0) {
      const evicted = this.spool.shift();
      this.spoolBytes -= evicted?.bytes ?? 0;
    }
  }

  private retainedLines(): string[] {
    return [...splitLines(this.previous), ...splitLines(this.current)];
  }

  private async mintAutoShareGrant(mint: (signal: AbortSignal) => Promise<DiagnosticsGrantWireResponse>): Promise<DiagnosticsStoredGrant> {
    const epoch = this.epoch;
    const abort = new AbortController();
    this.mintAbort = abort;
    let wire: DiagnosticsGrantWireResponse;
    try {
      wire = await mint(abort.signal);
    } catch {
      throw new BrowserDiagnosticsError("diagnostics-auto-share", "Could not start Auto-share.");
    } finally {
      if (this.mintAbort === abort) this.mintAbort = null;
    }
    if (!wire || typeof wire !== "object" || Array.isArray(wire) ||
      typeof wire.ingest_url !== "string" || typeof wire.expires_at !== "number" ||
      !Number.isInteger(wire.expires_at)) {
      throw new BrowserDiagnosticsError("diagnostics-auto-share", "Auto-share grant was rejected.");
    }
    const ingestUrl = parseIngestUrl(wire.ingest_url);
    const expiresAtMs = wire.expires_at * 1000;
    if (!ingestUrl || !this.ingest || !sameHost(ingestUrl, this.ingest) ||
      typeof wire.grant_token !== "string" || wire.grant_token.length === 0 || !Number.isSafeInteger(expiresAtMs) ||
      expiresAtMs <= this.now() || expiresAtMs > this.now() + MAX_GRANT_LIFETIME_MS || epoch !== this.epoch) {
      throw new BrowserDiagnosticsError("diagnostics-auto-share", "Auto-share grant was rejected.");
    }
    return { grantToken: wire.grant_token, expiresAtMs, streamId: crypto.randomUUID(), ingestUrl: ingestUrl.baseUrl };
  }

  // Ends the stream and discards queued uploads only; recording continues.
  private endAutoShare(): void {
    this.epoch += 1;
    this.uploadAbort?.abort();
    this.uploadAbort = null;
    this.mintAbort?.abort();
    this.mintAbort = null;
    this.stopPeriodicFlush();
    this.grant = null;
    this.spool = [];
    this.spoolBytes = 0;
    this.autoShareEnabled = false;
    this.failures = 0;
    this.nextAllowedFlushMs = 0;
  }

  private startPeriodicFlush(): void {
    if (this.flushTimer !== null) return;
    const timer = setInterval(() => {
      void this.flushSpoolOnce();
    }, this.periodicIntervalMs);
    // Never keep a Node test process or background host alive for diagnostics uploads.
    (timer as unknown as { unref?: () => void }).unref?.();
    this.flushTimer = timer;
  }

  private stopPeriodicFlush(): void {
    if (this.flushTimer !== null) clearInterval(this.flushTimer);
    this.flushTimer = null;
  }

  private async runFlush(): Promise<void> {
    await this.hydrate();
    const grant = this.grant;
    if (!this.autoShareEnabled || !grant) return;
    if (!this.isHostedSession() || this.now() >= grant.expiresAtMs) {
      this.endAutoShare();
      await this.wipeStore(grant.streamId).catch(() => {});
      return;
    }
    if (this.spool.length === 0 || this.monotonicMs() < this.nextAllowedFlushMs) return;

    const batch = takeContinuousBatch(this.spool);
    const epoch = this.epoch;
    const abort = new AbortController();
    this.uploadAbort = abort;
    let status: number;
    try {
      const { payload, consumedLines, eventCount } = await serializeGzippedOtlp({
        lines: batch.map((entry) => entry.line),
        appVersion: this.appVersion,
        environment: this.environment,
        kind: { type: "continuous", streamId: grant.streamId },
        nowEpochNanos: this.nowEpochNanos(),
      });
      if (epoch !== this.epoch) return;
      if (!this.isHostedSession() || this.now() >= grant.expiresAtMs) {
        this.endAutoShare();
        await this.wipeStore(grant.streamId).catch(() => {});
        return;
      }
      if (eventCount === 0) {
        this.dropBatch(batch.slice(0, consumedLines));
        return;
      }
      batch.splice(consumedLines);
      const response = await this.fetchImpl(`${grant.ingestUrl}/v1/logs`, {
        method: "POST",
        headers: { "Content-Type": "application/json", "Content-Encoding": "gzip", Authorization: `Bearer ${grant.grantToken}` },
        body: payload,
        credentials: "omit",
        cache: "no-store",
        redirect: "error",
        signal: abort.signal,
      });
      status = response.status;
    } catch {
      if (epoch === this.epoch) this.scheduleBackoff();
      return;
    } finally {
      if (this.uploadAbort === abort) this.uploadAbort = null;
    }
    if (epoch !== this.epoch) return;

    if (status >= 200 && status < 300) {
      this.dropBatch(batch);
      this.failures = 0;
      this.nextAllowedFlushMs = 0;
    } else if (status === 401 || status === 403) {
      this.endAutoShare();
      await this.wipeStore(grant.streamId).catch(() => {});
    } else if (status >= 400 && status < 500) {
      this.dropBatch(batch);
      this.failures = 0;
    } else {
      this.scheduleBackoff();
    }
  }

  private dropBatch(batch: readonly SpoolEntry[]): void {
    const sent = new Set(batch);
    this.spool = this.spool.filter((entry) => !sent.has(entry));
    this.spoolBytes = this.spool.reduce((total, entry) => total + entry.bytes, 0);
  }

  private scheduleBackoff(): void {
    this.failures += 1;
    const delay = BACKOFF_MS[Math.min(this.failures - 1, BACKOFF_MS.length - 1)];
    this.nextAllowedFlushMs = this.monotonicMs() + delay;
  }

  // Taking a snapshot captures every unsaved line, so it also settles the pending delayed write.
  private snapshotRecord(grant: DiagnosticsStoredGrant | null = this.grant): DiagnosticsPersistedRecord {
    this.cancelRecordTimer();
    return {
      enabled: grant !== null,
      current: this.current,
      previous: this.previous,
      grant: grant ? { ...grant } : null,
    };
  }

  // Writes are coalesced: at most one pending snapshot waits in the chain, and it captures state when it runs.
  private persist(): Promise<void> {
    if (!this.persistQueued) {
      this.persistQueued = true;
      this.persistChain = this.persistChain.then(() => this.writeSnapshot());
    }
    return this.persistChain;
  }

  private async writeSnapshot(): Promise<void> {
    this.persistQueued = false;
    try {
      await this.store.write(this.snapshotRecord());
      this.storageError = false;
    } catch {
      this.storageError = true;
    }
  }

  private deleteStore(streamIds: ReadonlyArray<string | undefined> = [], consentUnknown = false): Promise<void> {
    this.persistQueued = false;
    this.cancelRecordTimer();
    const operation = this.persistChain.then(async () => {
      try {
        await this.store.deleteAll();
        this.storageError = false;
      } catch {
        throw await this.cleanupFailure(streamIds, consentUnknown);
      }
    });
    this.persistChain = operation.catch(() => {});
    return operation;
  }

  private async releaseAutoShare(): Promise<void> {
    this.mintAbort?.abort();
    const activeStreamId = this.grant?.streamId;
    this.endAutoShare();
    await this.hydrate();
    await this.inFlightMint?.catch(() => {});
    await this.wipeStore(activeStreamId);
  }

  /** Ends Auto-share durably, keeping retained lines. With no Auto-share state anywhere, it makes no writes. */
  private wipeStore(activeStreamId?: string): Promise<void> {
    const operation = this.persistChain.then(async () => {
      const stored = await this.readStored();
      const storedGrant = stored.record?.grant ?? null;
      if (stored.readable && storedGrant === null && !this.autoShareEnabled && this.grant === null) return;
      this.endAutoShare();
      if (!stored.readable) {
        await this.deleteUnreadableStorage(activeStreamId);
        return;
      }
      await this.writeWipedOrDelete([activeStreamId, storedGrant?.streamId]);
    });
    this.persistChain = operation.catch(() => {});
    return operation;
  }

  private async writeWipedOrDelete(streamIds: ReadonlyArray<string | undefined>): Promise<void> {
    try {
      await this.store.write(this.snapshotRecord());
      this.storageError = false;
      return;
    } catch {
      // Fall back to deletion below.
    }
    try {
      await this.store.deleteAll();
      this.storageError = false;
    } catch {
      throw await this.cleanupFailure(streamIds, false);
    }
  }

  /** The primary snapshot could not be read, so a stored grant is known only from the in-memory stream, if any. */
  private async deleteUnreadableStorage(activeStreamId: string | undefined): Promise<void> {
    try {
      await this.store.deleteAll();
      this.storageError = false;
    } catch {
      throw await this.cleanupFailure([activeStreamId, this.knownStreamId], activeStreamId === undefined);
    }
  }

  /**
   * Revokes the given streams after a failed primary cleanup and returns the storage error to throw.
   * - `diagnostics-storage` with `CLEANUP_FAILED_MESSAGE` when nothing is known to revoke and consent is not in doubt.
   * - `diagnostics-storage` with `CLEANUP_REVOKED_MESSAGE` when the revocation is recorded.
   * - `diagnostics-revocation-unpersisted` with `CLEANUP_UNRECORDED_MESSAGE` when stored consent may remain: the
   *   revocation-store write failed, or consent is in doubt and no revocable stream is known.
   */
  private async cleanupFailure(streamIds: ReadonlyArray<string | null | undefined>, consentUnknown: boolean): Promise<BrowserDiagnosticsError> {
    this.storageError = true;
    const unpersisted = () => new BrowserDiagnosticsError("diagnostics-revocation-unpersisted", CLEANUP_UNRECORDED_MESSAGE);
    const ids = [...new Set(streamIds)].filter((id): id is string => typeof id === "string" && id.length > 0);
    if (ids.length === 0) {
      return consentUnknown ? unpersisted() : new BrowserDiagnosticsError("diagnostics-storage", CLEANUP_FAILED_MESSAGE);
    }
    try {
      for (const id of ids) await this.revocationStore.markRevoked(id);
    } catch {
      return unpersisted();
    }
    return consentUnknown ? unpersisted() : new BrowserDiagnosticsError("diagnostics-storage", CLEANUP_REVOKED_MESSAGE);
  }

  private persistClearedLines(): Promise<void> {
    const operation = this.persistChain.then(async () => {
      try {
        await this.store.write(this.snapshotRecord());
        this.storageError = false;
      } catch {
        this.storageError = true;
        throw new BrowserDiagnosticsError("diagnostics-storage", "Could not clear diagnostics storage.");
      }
    });
    this.persistChain = operation.catch(() => {});
    return operation;
  }

  private async readStored(): Promise<{ readable: boolean; record: DiagnosticsPersistedRecord | null }> {
    try {
      return { readable: true, record: await this.store.read() };
    } catch {
      return { readable: false, record: null };
    }
  }
}

function parseLine(line: string): ParsedLine | null {
  const match = LINE_PATTERN.exec(line);
  if (!match) return null;
  const fields: Array<[number, number]> = [];
  for (const token of match[5].split(" ")) {
    if (token === "") continue;
    const [code, value] = token.split("=");
    fields.push([Number(code), Number(value)]);
  }
  return { event: Number(match[1]), session: Number(match[2]), timestampMs: Number(match[3]), trace: Number(match[4]), fields };
}

function identityAttributes(kind: UploadKind): OtlpKeyValue[] {
  return kind.type === "report"
    ? [stringAttribute("peppy.report_id", kind.reportId), stringAttribute("peppy.category", kind.category)]
    : [stringAttribute("peppy.stream_id", kind.streamId)];
}

function stringAttribute(key: string, value: string): OtlpKeyValue {
  return { key, value: { stringValue: value } };
}

function intAttribute(key: string, value: number): OtlpKeyValue {
  return { key, value: { intValue: String(value) } };
}

async function gzip(text: string): Promise<Uint8Array<ArrayBuffer>> {
  const source = new Blob([text]).stream().pipeThrough(new CompressionStream("gzip"));
  return new Uint8Array(await new Response(source).arrayBuffer());
}

function splitLines(text: string): string[] {
  return text.split("\n").filter((line) => line.length > 0);
}

function boundTail(lines: readonly string[], maxBytes: number): string[] {
  let total = 0;
  let start = lines.length;
  while (start > 0 && total + lines[start - 1].length + 1 <= maxBytes) {
    start -= 1;
    total += lines[start].length + 1;
  }
  return lines.slice(start);
}

/**
 * Newest lines within both budgets, plus the latest session_start anchor of each session in that tail
 * (so estimated wall-clock stays reconstructible). Anchors count against the budgets.
 */
function boundReportLines(lines: readonly string[], maxBytes: number, maxLines: number): string[] {
  const latestSessionStart = new Map<number, number>();
  lines.forEach((line, index) => {
    const parsed = parseLine(line);
    if (parsed?.event === WEB_DIAGNOSTIC_EVENTS.SESSION_START) latestSessionStart.set(parsed.session, index);
  });
  let lineBudget = maxLines;
  let byteBudget = maxBytes;
  for (;;) {
    const tail = boundTail(lineBudget > 0 ? lines.slice(-lineBudget) : [], byteBudget);
    const tailStart = lines.length - tail.length;
    const anchorIndexes = new Set<number>();
    for (const line of tail) {
      const session = parseLine(line)?.session;
      const anchor = session === undefined ? undefined : latestSessionStart.get(session);
      if (anchor !== undefined && anchor < tailStart) anchorIndexes.add(anchor);
    }
    const anchors = [...anchorIndexes].sort((left, right) => left - right).map((index) => lines[index]);
    const anchorBytes = lineBytes(anchors);
    if (anchors.length + tail.length <= maxLines && anchorBytes + lineBytes(tail) <= maxBytes) return [...anchors, ...tail];
    // Shrinking budgets only ever moves the loop toward a fit, so it terminates within a few passes.
    lineBudget = Math.min(lineBudget, maxLines - anchors.length);
    byteBudget = Math.min(byteBudget, maxBytes - anchorBytes);
    if (lineBudget <= 0 || byteBudget <= 0) return [];
  }
}

function takeContinuousBatch(spool: readonly SpoolEntry[]): SpoolEntry[] {
  const batch: SpoolEntry[] = [];
  let bytes = 0;
  for (const entry of spool) {
    if (batch.length > 0 && (batch.length >= CONTINUOUS_BATCH_MAX_LINES || bytes + entry.bytes > CONTINUOUS_BATCH_MAX_BYTES)) break;
    batch.push(entry);
    bytes += entry.bytes;
  }
  return batch;
}

function lineBytes(lines: readonly string[]): number {
  return lines.reduce((total, line) => total + line.length + 1, 0);
}

function utf8Length(text: string): number {
  return new TextEncoder().encode(text).byteLength;
}

// Scan once on hydration, never on state polling.
function spanOf(text: string): Span {
  if (text.length === 0) return EMPTY_SPAN;
  const lines = splitLines(text);
  let span = EMPTY_SPAN;
  for (let index = 0; index < lines.length; index++) {
    span = includeTimestamp(span, parseLine(lines[index])?.timestampMs ?? NaN, index === 0);
  }
  return span;
}

function includeTimestamp(span: Span, timestamp: number, empty: boolean): Span {
  if (!Number.isSafeInteger(timestamp) || Math.abs(timestamp) > 8_640_000_000_000_000) return EMPTY_SPAN;
  if (empty) return { firstMs: timestamp, lastMs: timestamp };
  if (span.firstMs === null || span.lastMs === null) return EMPTY_SPAN;
  return { firstMs: Math.min(span.firstMs, timestamp), lastMs: Math.max(span.lastMs, timestamp) };
}

function randomSessionToken(): number {
  const words = new Uint32Array(1);
  crypto.getRandomValues(words);
  return words[0] >>> 1;
}

function parseIngestUrl(raw: string): IngestEndpoint | null {
  if (!raw || /[\s\u0000-\u001f\u007f-\u009f]/.test(raw) || raw.includes("?") || raw.includes("#")) return null;
  const input = new TextEncoder().encode(raw);
  const bytes: number[] = [];
  for (let i = 0; i < input.length; i++) {
    if (input[i] !== 37) {
      bytes.push(input[i]);
      continue;
    }
    const hex = String.fromCharCode(input[i + 1] ?? 0, input[i + 2] ?? 0);
    if (!/^[0-9a-fA-F]{2}$/.test(hex)) return null;
    const value = parseInt(hex, 16);
    if (value <= 0x1f || value === 0x7f) return null;
    bytes.push(value);
    i += 2;
  }
  try {
    if (/[\u0000-\u001f\u007f-\u009f]/.test(new TextDecoder("utf-8", { fatal: true }).decode(new Uint8Array(bytes)))) return null;
  } catch {
    return null;
  }
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (url.protocol !== "https:" || url.username !== "" || url.password !== "") return null;
  const host = url.hostname;
  if (host.startsWith("[") || !(isIpv4(host) || isDnsName(host))) return null;
  const path = url.pathname.replace(/\/+$/, "");
  return { host: url.host, baseUrl: `https://${url.host}${path}` };
}

// Grants may carry a different path under the same origin; the host (with effective port) is the trust boundary.
function sameHost(left: IngestEndpoint, right: IngestEndpoint): boolean {
  return left.host.toLowerCase() === right.host.toLowerCase();
}

function isIpv4(host: string): boolean {
  const octet = "(25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])";
  return new RegExp(`^${octet}\\.${octet}\\.${octet}\\.${octet}$`).test(host);
}

function isDnsName(host: string): boolean {
  if (host.length === 0 || host.length > 253) return false;
  return host.split(".").every((label) => !label.startsWith("-") && !label.endsWith("-") && /^[A-Za-z0-9-]{1,63}$/.test(label));
}
