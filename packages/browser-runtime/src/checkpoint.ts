import { BrowserCoreError, CoreRejectedError } from "./core.js";
import { isRecord } from "./validation.js";

const DATABASE_FILE = "client.db";
const CIPHER_PREFIX = "client.db.media/cipher/";
const CANONICAL_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.ppss$/;
const SQLITE_HEADER = new TextEncoder().encode("SQLite format 3\0");
const MAX_WRAPPED_CREDENTIALS = 64 * 1024;
const MANIFEST_KEY = "manifest";
const ARCHIVE_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const MAX_ARCHIVES = 8;
const MAX_ARCHIVE_SIZE = 33 * 1024 * 1024;
const MAX_ARCHIVE_TOTAL = 128 * 1024 * 1024;
const archiveKey = (id: string): string => `plugin-archive:${id}`;

export interface PluginArchiveMetadata {
  id: string;
  size: number;
}

export interface CheckpointFile {
  path: string;
  bytes: Uint8Array;
}

export interface CheckpointInput {
  expectedGeneration: number;
  files: readonly CheckpointFile[];
  wrappedCredentials: Uint8Array;
  /** Existing immutable ciphertext files not hydrated into the worker's filesystem. */
  retainedCipherPaths?: readonly string[];
  pluginArchives?: {
    added: readonly { id: string; ciphertext: Uint8Array }[];
    retainedIds: readonly string[];
  };
}

export interface CheckpointManifest {
  version: 1 | 2;
  generation: number;
  files: readonly string[];
  wrappedCredentials: Uint8Array;
  pluginArchives?: readonly PluginArchiveMetadata[];
}

export interface LoadedCheckpoint {
  manifest: CheckpointManifest;
  database: Uint8Array;
  readCipher(path: string): Promise<Uint8Array>;
}

export type CheckpointLoad = { kind: "absent" } | { kind: "present"; checkpoint: LoadedCheckpoint };

export class CheckpointError extends Error {
  public constructor(public readonly code: "storage-conflict" | "storage-unavailable" | "invalid-checkpoint") {
    super(code);
  }
}

interface StoredManifest {
  version: 1 | 2;
  generation: number;
  files: string[];
  wrappedCredentials: ArrayBuffer;
  pluginArchives?: PluginArchiveMetadata[];
}

interface ValidatedStoredManifest extends StoredManifest {
  readonly filePaths: ReadonlySet<string>;
}

const copy = (bytes: Uint8Array): Uint8Array => new Uint8Array(bytes);
const copyBuffer = (bytes: Uint8Array): ArrayBuffer => Uint8Array.from(bytes).buffer;

function request<T>(value: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    value.onsuccess = () => resolve(value.result);
    value.onerror = () => reject(value.error);
  });
}

function transactionDone(transaction: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onabort = () => reject(transaction.error);
    transaction.onerror = () => reject(transaction.error);
  });
}

function validPath(path: string): boolean {
  return path === DATABASE_FILE || (
    path.startsWith(CIPHER_PREFIX) && CANONICAL_UUID.test(path.slice(CIPHER_PREFIX.length))
  );
}

function isPlainSqlite(bytes: Uint8Array): boolean {
  return SQLITE_HEADER.every((byte, index) => bytes[index] === byte);
}

function validGeneration(generation: unknown, minimum = 0): generation is number {
  return typeof generation === "number" && Number.isSafeInteger(generation) && generation >= minimum;
}

function validateInput(input: CheckpointInput): void {
  if (!validGeneration(input.expectedGeneration) || input.wrappedCredentials.byteLength === 0 ||
    input.wrappedCredentials.byteLength > MAX_WRAPPED_CREDENTIALS) {
    throw new CheckpointError("invalid-checkpoint");
  }
  const paths = new Set<string>();
  for (const file of input.files) {
    if (!validPath(file.path) || file.bytes.byteLength === 0 || paths.has(file.path)) {
      throw new CheckpointError("invalid-checkpoint");
    }
    paths.add(file.path);
  }
  for (const path of input.retainedCipherPaths ?? []) {
    if (!validPath(path) || path === DATABASE_FILE || paths.has(path)) {
      throw new CheckpointError("invalid-checkpoint");
    }
    paths.add(path);
  }
  const database = input.files.find((file) => file.path === DATABASE_FILE)?.bytes;
  if (!database || isPlainSqlite(database)) throw new CheckpointError("invalid-checkpoint");
  if (input.pluginArchives !== undefined) {
    if (typeof input.pluginArchives !== "object" || input.pluginArchives === null ||
      !Array.isArray(input.pluginArchives.added) || !Array.isArray(input.pluginArchives.retainedIds)) {
      throw new CheckpointError("invalid-checkpoint");
    }
    const ids = new Set<string>();
    let total = 0;
    for (const archive of input.pluginArchives.added) {
      if (!archive || typeof archive.id !== "string" || !ARCHIVE_ID.test(archive.id) || ids.has(archive.id) || !(archive.ciphertext instanceof Uint8Array) ||
        archive.ciphertext.byteLength === 0 || archive.ciphertext.byteLength > MAX_ARCHIVE_SIZE) {
        throw new CheckpointError("invalid-checkpoint");
      }
      ids.add(archive.id);
      total += archive.ciphertext.byteLength;
    }
    for (const id of input.pluginArchives.retainedIds) {
      if (typeof id !== "string" || !ARCHIVE_ID.test(id) || ids.has(id)) throw new CheckpointError("invalid-checkpoint");
      ids.add(id);
    }
    if (ids.size > MAX_ARCHIVES || total > MAX_ARCHIVE_TOTAL) throw new CheckpointError("invalid-checkpoint");
  }
}

function validateStoredManifest(value: unknown): ValidatedStoredManifest {
  if (!isRecord(value)) {
    throw new CheckpointError("invalid-checkpoint");
  }
  const manifest = value as Partial<StoredManifest>;
  if ((manifest.version !== 1 && manifest.version !== 2) || !validGeneration(manifest.generation, 1) ||
    !Array.isArray(manifest.files) || !(manifest.wrappedCredentials instanceof ArrayBuffer) ||
    manifest.wrappedCredentials.byteLength === 0 || manifest.wrappedCredentials.byteLength > MAX_WRAPPED_CREDENTIALS) {
    throw new CheckpointError("invalid-checkpoint");
  }
  const paths = new Set<string>();
  for (const path of manifest.files) {
    if (typeof path !== "string" || !validPath(path) || paths.has(path)) throw new CheckpointError("invalid-checkpoint");
    paths.add(path);
  }
  if (!paths.has(DATABASE_FILE)) throw new CheckpointError("invalid-checkpoint");
  const allowed = manifest.version === 1
    ? ["version", "generation", "files", "wrappedCredentials"]
    : ["version", "generation", "files", "wrappedCredentials", "pluginArchives"];
  if (Object.keys(value).some(key => !allowed.includes(key)) ||
    (manifest.version === 1 && "pluginArchives" in value) ||
    (manifest.version === 2 && !Array.isArray(manifest.pluginArchives))) {
    throw new CheckpointError("invalid-checkpoint");
  }
  const archives: PluginArchiveMetadata[] = [];
  const archiveIds = new Set<string>();
  let total = 0;
  for (const archive of manifest.pluginArchives ?? []) {
    if (!archive || typeof archive !== "object" || Object.keys(archive).length !== 2 ||
      typeof archive.id !== "string" || !ARCHIVE_ID.test(archive.id) || archiveIds.has(archive.id) ||
      !Number.isSafeInteger(archive.size) || archive.size <= 0 || archive.size > MAX_ARCHIVE_SIZE) {
      throw new CheckpointError("invalid-checkpoint");
    }
    archiveIds.add(archive.id);
    total += archive.size;
    archives.push({ id: archive.id, size: archive.size });
  }
  if (archives.length > MAX_ARCHIVES || total > MAX_ARCHIVE_TOTAL) throw new CheckpointError("invalid-checkpoint");
  return {
    version: manifest.version,
    generation: manifest.generation,
    files: [...manifest.files],
    wrappedCredentials: manifest.wrappedCredentials.slice(0),
    ...(manifest.version === 2 ? { pluginArchives: archives } : {}),
    filePaths: paths,
  };
}

async function abortAndSettle(transaction: IDBTransaction, completion: Promise<void>): Promise<void> {
  try {
    transaction.abort();
  } catch {
    // A transaction that already settled needs no further cancellation.
  }
  await completion.catch(() => undefined);
}

export class IndexedDbCheckpointStore {
  private connection?: IDBDatabase;
  private opening?: Promise<IDBDatabase>;

  public constructor(private readonly name: string, private readonly indexedDB: IDBFactory = globalThis.indexedDB) {}

  public async commit(input: CheckpointInput): Promise<number> {
    const expectedGeneration = input.expectedGeneration;
    validateInput(input);
    const files = input.files.map((file) => ({ path: file.path, bytes: copy(file.bytes) }));
    const retainedCipherPaths = [...(input.retainedCipherPaths ?? [])];
    const wrappedCredentials = copy(input.wrappedCredentials);
    const archiveUpdate = input.pluginArchives === undefined ? undefined : {
      added: input.pluginArchives.added.map(archive => ({ id: archive.id, ciphertext: new Uint8Array(archive.ciphertext) })),
      retainedIds: [...input.pluginArchives.retainedIds],
    };
    try {
      const database = await this.open();
      const transaction = database.transaction("checkpoint", "readwrite", { durability: "strict" });
      const completion = transactionDone(transaction);
      try {
        const store = transaction.objectStore("checkpoint");
        const stored = await request(store.get(MANIFEST_KEY));
        if (stored === undefined && await request(store.count()) !== 0) {
          throw new CheckpointError("invalid-checkpoint");
        }
        const previous = stored === undefined ? undefined : validateStoredManifest(stored);
        const generation = previous?.generation ?? 0;
        if (generation !== expectedGeneration || generation === Number.MAX_SAFE_INTEGER) {
          await abortAndSettle(transaction, completion);
          throw new CheckpointError(generation !== expectedGeneration ? "storage-conflict" : "invalid-checkpoint");
        }
        const paths = new Set([...files.map((file) => file.path), ...retainedCipherPaths]);
        if (retainedCipherPaths.some(path => !previous?.filePaths.has(path))) {
          throw new CheckpointError("invalid-checkpoint");
        }
        const retainedKeys = await Promise.all(retainedCipherPaths.map(path => request(store.getKey(`file:${path}`))));
        if (retainedKeys.some(key => key === undefined)) {
          throw new CheckpointError("invalid-checkpoint");
        }
        const oldArchives = previous?.pluginArchives ?? [];
        let archives = oldArchives;
        if (archiveUpdate) {
          const byId = new Map(oldArchives.map(archive => [archive.id, archive]));
          const retained = archiveUpdate.retainedIds.map(id => {
            const archive = byId.get(id);
            if (!archive) throw new CheckpointError("invalid-checkpoint");
            return archive;
          });
          if (archiveUpdate.added.some(archive => byId.has(archive.id))) throw new CheckpointError("invalid-checkpoint");
          const [retainedArchiveKeys, newArchiveKeys] = await Promise.all([
            Promise.all(archiveUpdate.retainedIds.map(id => request(store.getKey(archiveKey(id))))),
            Promise.all(archiveUpdate.added.map(archive => request(store.getKey(archiveKey(archive.id))))),
          ]);
          if (retainedArchiveKeys.some(key => key === undefined) ||
            newArchiveKeys.some(key => key !== undefined)) throw new CheckpointError("invalid-checkpoint");
          archives = [
            ...retained,
            ...archiveUpdate.added.map(archive => ({ id: archive.id, size: archive.ciphertext.byteLength })),
          ];
          if (archives.reduce((sum, archive) => sum + archive.size, 0) > MAX_ARCHIVE_TOTAL) {
            throw new CheckpointError("invalid-checkpoint");
          }
          for (const archive of archiveUpdate.added) store.put(new Blob([archive.ciphertext]), archiveKey(archive.id));
          const ids = new Set(archives.map(archive => archive.id));
          for (const archive of oldArchives) if (!ids.has(archive.id)) store.delete(archiveKey(archive.id));
        }
        for (const file of files) store.put(new Blob([copyBuffer(file.bytes)]), `file:${file.path}`);
        const version = previous?.version === 2 || archives.length > 0 ? 2 : 1;
        store.put({ version, generation: generation + 1, files: [...paths], wrappedCredentials: copyBuffer(wrappedCredentials),
          ...(version === 2 ? { pluginArchives: archives } : {}) } satisfies StoredManifest, MANIFEST_KEY);
        if (previous) for (const path of previous.files) if (!paths.has(path)) store.delete(`file:${path}`);
        await completion;
        return generation + 1;
      } catch (error: unknown) {
        await abortAndSettle(transaction, completion);
        if (error instanceof CheckpointError) throw error;
        throw new CheckpointError("storage-unavailable");
      }
    } finally {
      wrappedCredentials.fill(0);
      files.forEach((file) => file.bytes.fill(0));
      archiveUpdate?.added.forEach(archive => archive.ciphertext.fill(0));
    }
  }

  public async load(expectedGeneration?: number): Promise<CheckpointLoad> {
    const database = await this.open();
    let completion: Promise<void> | undefined;
    try {
      const transaction = database.transaction("checkpoint", "readonly");
      completion = transactionDone(transaction);
      const store = transaction.objectStore("checkpoint");
      const stored = await request(store.get(MANIFEST_KEY));
      if (stored === undefined) {
        if (await request(store.count()) !== 0) throw new CheckpointError("invalid-checkpoint");
        await completion;
        return { kind: "absent" };
      }
      const manifest = validateStoredManifest(stored);
      if (expectedGeneration !== undefined && manifest.generation !== expectedGeneration) {
        throw new CheckpointError("storage-conflict");
      }
      const databaseBlob = await request(store.get(`file:${DATABASE_FILE}`)) as Blob | undefined;
      await completion;
      if (!(databaseBlob instanceof Blob)) throw new CheckpointError("invalid-checkpoint");
      const databaseBytes = new Uint8Array(await databaseBlob.arrayBuffer());
      if (databaseBytes.byteLength === 0 || isPlainSqlite(databaseBytes)) throw new CheckpointError("invalid-checkpoint");
      const publicManifest: CheckpointManifest = {
        version: manifest.version,
        generation: manifest.generation,
        files: [...manifest.files],
        wrappedCredentials: new Uint8Array(manifest.wrappedCredentials.slice(0)),
        ...(manifest.version === 2 ? { pluginArchives: manifest.pluginArchives!.map(archive => ({ ...archive })) } : {}),
      };
      return {
        kind: "present",
        checkpoint: {
          manifest: publicManifest,
          database: copy(databaseBytes),
          readCipher: (path) => this.readCipher(path, manifest.generation),
        },
      };
    } catch (error: unknown) {
      await completion?.catch(() => undefined);
      if (error instanceof CheckpointError) throw error;
      throw new CheckpointError("storage-unavailable");
    }
  }

  public close(): void {
    this.connection?.close();
    this.connection = undefined;
  }

  public async readPluginArchive(id: string, expectedGeneration: number): Promise<Uint8Array> {
    if (typeof id !== "string" || !ARCHIVE_ID.test(id) || !validGeneration(expectedGeneration, 1)) throw new CheckpointError("invalid-checkpoint");
    let completion: Promise<void> | undefined;
    try {
      const database = await this.open();
      const transaction = database.transaction("checkpoint", "readonly");
      completion = transactionDone(transaction);
      const store = transaction.objectStore("checkpoint");
      const current = validateStoredManifest(await request(store.get(MANIFEST_KEY)));
      if (current.generation !== expectedGeneration) throw new CheckpointError("storage-conflict");
      const archive = current.pluginArchives?.find(item => item.id === id);
      if (!archive) throw new CheckpointError("invalid-checkpoint");
      const blob = await request(store.get(archiveKey(id)));
      await completion;
      if (!(blob instanceof Blob) || blob.size !== archive.size) throw new CheckpointError("invalid-checkpoint");
      return new Uint8Array(await blob.arrayBuffer());
    } catch (error: unknown) {
      await completion?.catch(() => undefined);
      if (error instanceof CheckpointError) throw error;
      throw new CheckpointError("storage-unavailable");
    }
  }

  public async readCipher(path: string, expectedGeneration: number): Promise<Uint8Array> {
    if (!validPath(path) || path === DATABASE_FILE || !validGeneration(expectedGeneration, 1)) {
      throw new CheckpointError("invalid-checkpoint");
    }
    let completion: Promise<void> | undefined;
    try {
      const database = await this.open();
      const transaction = database.transaction("checkpoint", "readonly");
      completion = transactionDone(transaction);
      const store = transaction.objectStore("checkpoint");
      const stored = await request(store.get(MANIFEST_KEY));
      const current = validateStoredManifest(stored);
      if (current.generation !== expectedGeneration) throw new CheckpointError("storage-conflict");
      if (!current.filePaths.has(path)) throw new CheckpointError("invalid-checkpoint");
      const blob = await request(store.get(`file:${path}`)) as Blob | undefined;
      await completion;
      if (!(blob instanceof Blob)) throw new CheckpointError("invalid-checkpoint");
      return new Uint8Array(await blob.arrayBuffer());
    } catch (error: unknown) {
      await completion?.catch(() => undefined);
      if (error instanceof CheckpointError) throw error;
      throw new CheckpointError("storage-unavailable");
    }
  }

  private open(): Promise<IDBDatabase> {
    if (this.connection) return Promise.resolve(this.connection);
    this.opening ??= new Promise((resolve, reject) => {
      const open = this.indexedDB.open(this.name, 1);
      open.onupgradeneeded = () => open.result.createObjectStore("checkpoint");
      open.onsuccess = () => {
        const connection = open.result;
        connection.onversionchange = () => {
          if (this.connection === connection) this.close();
        };
        this.connection = connection;
        this.opening = undefined;
        resolve(connection);
      };
      open.onerror = () => {
        this.opening = undefined;
        reject(new CheckpointError("storage-unavailable"));
      };
    });
    return this.opening;
  }
}

export interface Mutation<T> {
  /** Read-only validation performed under the same fence before any mutation. */
  preflight?(): Promise<void>;
  invoke(): Promise<T>;
  capture(expectedGeneration: number): Promise<CheckpointInput>;
}

export interface MutationResult<T> {
  value: T;
  generation: number;
}

export class RuntimeCoreError extends Error {
  public constructor() {
    super("Core operation failed");
  }
}

export class SerializedRuntime {
  private tail: Promise<void> = Promise.resolve();
  private poisoned = false;
  private terminated = false;

  public constructor(
    private readonly checkpoint: Pick<IndexedDbCheckpointStore, "commit">,
    private readonly terminate: (cause: Error) => void,
    private generation = 0,
  ) {}

  public read<T>(operation: () => Promise<T>): Promise<T> {
    return this.schedule(async () => {
      try {
        return await operation();
      } catch (error: unknown) {
        if (error instanceof CoreRejectedError) throw error;
        const failure = error instanceof BrowserCoreError || error instanceof CheckpointError ? error : new RuntimeCoreError();
        this.poison(failure);
        throw failure;
      }
    });
  }

  public mutate<T>(mutation: Mutation<T>): Promise<MutationResult<T>> {
    return this.schedule(async () => {
      if (mutation.preflight) {
        try {
          await mutation.preflight();
        } catch (error: unknown) {
          if (error instanceof CoreRejectedError) throw error;
          const failure = error instanceof BrowserCoreError || error instanceof CheckpointError ? error : new RuntimeCoreError();
          this.poison(failure);
          throw failure;
        }
      }
      let value!: T;
      let coreFailure: Error | undefined;
      try {
        value = await mutation.invoke();
      } catch (error: unknown) {
        if (!(error instanceof CoreRejectedError)) {
          const failure = error instanceof BrowserCoreError ? error : new RuntimeCoreError();
          this.poison(failure);
          throw failure;
        }
        coreFailure = error;
      }
      try {
        const checkpoint = await mutation.capture(this.generation);
        const generation = await this.checkpoint.commit(checkpoint);
        this.generation = generation;
        if (coreFailure) throw coreFailure;
        return { value, generation };
      } catch (error: unknown) {
        if (error === coreFailure) throw error;
        const failure = error instanceof CheckpointError ? error : new CheckpointError("storage-unavailable");
        this.poison(failure);
        throw failure;
      }
    });
  }

  /** Waits for accepted work before a host releases its exclusive owner lock. */
  public drain(): Promise<void> { return this.tail; }

  private schedule<T>(operation: () => Promise<T>): Promise<T> {
    const run = this.tail.then(async () => {
      if (this.poisoned) throw new CheckpointError("storage-unavailable");
      return operation();
    });
    this.tail = run.then(() => undefined, () => undefined);
    return run;
  }

  private poison(cause: Error): void {
    this.poisoned = true;
    if (this.terminated) return;
    this.terminated = true;
    try {
      this.terminate(cause);
    } catch {
      // Termination is best-effort and must not hide the storage failure.
    }
  }
}
