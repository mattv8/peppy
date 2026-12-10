import { CoreRejectedError, type CoreResult } from "./core.js";
import { BrowserSessionError } from "./session.js";
import { errorFor, type HostSession, type RpcRequest, type RpcResponse } from "./rpc-allowlist.js";
import { isRecord } from "./validation.js";

const SEARCH_INDEX_DELAY_MS = 1_000;
const SEARCH_INDEX_MAX_RETRIES = 3;
const SEARCH_INDEX_IDLE_RETRY_MS = 100;

export function isIndexing(value: unknown): boolean {
  return isRecord(value) && value.indexState === "indexing";
}

function isSearchIndexState(value: unknown): value is { indexState: "indexing" | "ready" } {
  return isRecord(value) && (value.indexState === "indexing" || value.indexState === "ready");
}

/** Only handled core rejections and busy sessions retry; poisoned or corrupt runtime failures stop maintenance. */
function isTransientSearchIndexError(error: unknown): boolean {
  return error instanceof BrowserSessionError && error.code === "busy"
    || error instanceof CoreRejectedError && error.code === "unavailable";
}


/** Host state the controller reads, passed as callbacks so the controller never reaches into the worker host. */
interface SearchIndexHost {
  session(): HostSession | undefined;
  stopping(): boolean;
  dispatchesInFlight(): number;
  changed(): void;
}

/** Background and explicit search-index maintenance: pacing, retries, cancellation, and index-state change signals. */
export class SearchIndexController {
  private timer?: ReturnType<typeof setTimeout>;
  private inFlight = false;
  private lastCompletedAt?: number;
  private lastMutationDurationMs = 0;
  private retries = 0;
  private state?: "indexing" | "ready";
  /** Generation commits made by index-only maintenance; subtracted so they never look like visible changes. */
  private commitCount = 0;

  public constructor(private readonly host: SearchIndexHost) {}

  /** Generation commits made by index-only maintenance, excluded from user-visible generation comparisons. */
  public get commits(): number {
    return this.commitCount;
  }

  /** Reads index metadata first so an already-indexed unlock writes no maintenance checkpoint. */
  public async startWhenReady(): Promise<void> {
    const session = this.host.session();
    if (!session || session.phase !== "ready" || this.host.stopping()) return;
    this.lastCompletedAt ??= Date.now();
    this.retries = 0;
    const state = await this.readState(session);
    if (this.host.session() !== session || session.phase !== "ready" || this.host.stopping()) return;
    this.recordState(state);
    if (!(isSearchIndexState(state) && state.indexState === "ready")) this.schedule();
  }

  public schedule(retryDelay = 0): void {
    const session = this.host.session();
    if (this.timer || this.inFlight || !session || this.host.stopping() || session.phase !== "ready") return;
    const nextAllowedAt = (this.lastCompletedAt ?? Date.now()) + this.delayMs();
    const delay = Math.max(retryDelay, nextAllowedAt - Date.now(), 0);
    this.timer = setTimeout(() => {
      this.timer = undefined;
      void this.advance();
    }, delay);
  }

  public cancel(): void {
    if (this.timer) clearTimeout(this.timer);
    this.timer = undefined;
    this.retries = 0;
  }

  public async explicitAdvance(request: RpcRequest): Promise<RpcResponse> {
    const session = this.host.session();
    if (!session || this.host.stopping() || session.phase !== "ready") {
      const code = session?.phase === "locked" ? "locked" : "not-ready";
      return { id: request.id, ok: false, error: { code, message: "Search indexing is unavailable." } };
    }
    if (this.inFlight || this.timer || this.host.dispatchesInFlight() > 0 || !this.rateAllowsNow()) {
      return { id: request.id, ok: false, error: { code: "busy", message: "Search indexing is already scheduled." } };
    }
    this.inFlight = true;
    let continueIndexing = false;
    try {
      const startedAt = Date.now();
      const progress = await this.mutate(session, request.args);
      this.lastMutationDurationMs = Date.now() - startedAt;
      this.lastCompletedAt = Date.now();
      this.retries = 0;
      this.recordState(progress);
      continueIndexing = isIndexing(progress);
      return { id: request.id, ok: true, value: progress };
    } catch (error: unknown) {
      this.lastCompletedAt = Date.now();
      if (session.phase !== "ready" || this.host.stopping()) this.cancel();
      return { id: request.id, ok: false, error: errorFor(error) };
    } finally {
      this.inFlight = false;
      if (continueIndexing) this.schedule();
    }
  }

  public recordState(value: unknown): void {
    if (!isSearchIndexState(value)) return;
    const changed = this.state !== undefined && this.state !== value.indexState;
    this.state = value.indexState;
    if (changed) this.host.changed();
  }

  private async readState(session: HostSession): Promise<unknown> {
    try {
      return await session.query("search_local", { query: "" });
    } catch {
      return undefined;
    }
  }

  private async advance(): Promise<void> {
    const session = this.host.session();
    if (!session || this.inFlight || this.host.stopping() || session.phase !== "ready") return;
    if (this.host.dispatchesInFlight() > 0) {
      this.schedule(SEARCH_INDEX_IDLE_RETRY_MS);
      return;
    }
    this.inFlight = true;
    let continueIndexing = false;
    let retryDelay: number | undefined;
    try {
      const startedAt = Date.now();
      const progress = await this.mutate(session, {});
      this.lastMutationDurationMs = Date.now() - startedAt;
      this.lastCompletedAt = Date.now();
      this.retries = 0;
      this.recordState(progress);
      continueIndexing = isIndexing(progress);
    } catch (error: unknown) {
      this.lastCompletedAt = Date.now();
      if (session.phase !== "ready" || this.host.stopping()) {
        this.cancel();
        return;
      }
      if (isTransientSearchIndexError(error) && this.retries < SEARCH_INDEX_MAX_RETRIES) {
        this.retries += 1;
        retryDelay = SEARCH_INDEX_DELAY_MS * 2 ** (this.retries - 1);
      } else {
        this.cancel();
      }
    } finally {
      this.inFlight = false;
      if (continueIndexing) this.schedule();
      else if (retryDelay !== undefined) this.schedule(retryDelay);
    }
  }

  /** Counts exactly the generations this maintenance commit added, including commits followed by a handled rejection. */
  private async mutate(session: HostSession, args: Record<string, unknown>): Promise<CoreResult> {
    const before = session.generation ?? 0;
    try {
      return await session.mutate("advance_search_index", args);
    } finally {
      this.commitCount += (session.generation ?? 0) - before;
    }
  }

  private rateAllowsNow(): boolean {
    return this.lastCompletedAt === undefined || Date.now() - this.lastCompletedAt >= this.delayMs();
  }

  private delayMs(): number {
    return Math.max(SEARCH_INDEX_DELAY_MS, this.lastMutationDurationMs * 3);
  }
}
