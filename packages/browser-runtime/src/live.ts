import { OriginTransport, TransportError } from "./transport.js";
import { CoreRejectedError } from "./core.js";
import { WEB_DIAGNOSTIC_EVENTS, WEB_DIAGNOSTIC_FIELDS, WEB_TYPING_SEND_OUTCOMES, WEB_TYPING_INBOUND_OUTCOMES } from "./diagnostics.js";

const TICKET_PATH = "/v1/live/tickets";
const LIVE_PATH = "/v1/live";
const SESSION_BYTES = 16;
const BACKOFF_MIN_MS = 1_000;
const BACKOFF_MAX_MS = 30_000;
const INITIAL_BACKOFF_MAX_MS = 300_000;
const HELLO_TIMEOUT_MS = 10_000;
const LIVE_REASON = { connecting: 1, helloOk: 2, helloRejected: 3, connectFailed: 4, closed: 5, backoff: 6 } as const;

export type LiveSocket = Pick<WebSocket, "close" | "send" | "protocol" | "readyState"> & {
  onopen: ((event: Event) => void) | null;
  onmessage: ((event: MessageEvent<unknown>) => void) | null;
  onclose: ((event: CloseEvent) => void) | null;
  onerror: ((event: Event) => void) | null;
};

export interface LiveSupervisorOptions {
  transport: OriginTransport;
  origin: string;
  socket: (url: string, protocol: string) => LiveSocket;
  randomBytes?: (bytes: Uint8Array) => Uint8Array;
  schedule?: (work: () => void, delayMs: number) => unknown;
  cancel?: (handle: unknown) => void;
  onFrame?: (frameJson: string) => void;
  onReady?: () => void;
  onClosed?: () => void;
  onDiagnostic?: (reason: number, fields?: Record<string, number>) => void;
}

export interface LiveCore {
  invoke(command: string, args: Record<string, unknown>): Promise<unknown>;
}

export type TypingDisplayEvent = {
  event: "typing";
  peerDeviceId: string;
  conversationId: string;
  /** Canonical E.164 group member; absent for 1:1 typing. */
  participant?: string;
  state: "started" | "stopped";
  deadlineMono: string;
};

/** Core-only typing bridge. Rust derives the trusted context. */
export class LiveTypingEngine {
  private generation: string | undefined;
  private incarnation = Symbol("disabled");
  private readonly peerSessions = new Map<string, PeerPublicationState>();

  public constructor(
    private readonly core: LiveCore,
    private readonly transport: Pick<LiveSupervisor, "transmit">,
    private readonly clock: () => { wallMs: number; monoMs: number },
    private readonly display: (event: TypingDisplayEvent) => void,
    private readonly onDiagnostic?: (event: number, fields: ReadonlyArray<readonly [number, number]>) => void,
  ) {}

  public async enable(): Promise<void> {
    const incarnation = this.retire();
    const value = record(await this.core.invoke("_worker_typing_enable", { clock: this.clock() }));
    if (incarnation !== this.incarnation) return;
    this.generation = decimal(value.generation);
  }

  public async disable(): Promise<void> {
    this.retire();
    await this.core.invoke("_worker_typing_disable", {});
  }

  /** The core commits the sharing transition; it remains the OD-1 admission authority. */
  public async setSharing(sharing: boolean): Promise<void> {
    await this.core.invoke("_worker_typing_set_sharing", { sharing });
  }

  public async send(conversationId: string, state: "started" | "stopped"): Promise<boolean> {
    const expectedGeneration = this.generation;
    const incarnation = this.incarnation;
    if (!expectedGeneration) { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_SEND, WEB_TYPING_SEND_OUTCOMES.NOT_CURRENT); return false; }
    let value: unknown;
    try {
      value = await this.core.invoke("_worker_typing_seal", {
        conversationId,
        origin: "vault_device",
        state,
        clock: this.clock(),
      });
    } catch (error) {
      if (error instanceof CoreRejectedError) {
        this.diagnostic(
          WEB_DIAGNOSTIC_EVENTS.TYPING_SEND,
          this.isCurrent(incarnation, expectedGeneration)
            ? WEB_TYPING_SEND_OUTCOMES.NOT_SEALED
            : WEB_TYPING_SEND_OUTCOMES.NOT_CURRENT,
        );
      }
      throw error;
    }
    if (!this.isCurrent(incarnation, expectedGeneration)) { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_SEND, WEB_TYPING_SEND_OUTCOMES.NOT_CURRENT); return false; }
    if (value === null) { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_SEND, WEB_TYPING_SEND_OUTCOMES.NOT_SEALED); return false; }
    const sealed = record(value);
    if (sealed.outcome === "no_target") { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_SEND, WEB_TYPING_SEND_OUTCOMES.NO_TARGET); return false; }
    if (sealed.outcome === "not_sealed") { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_SEND, WEB_TYPING_SEND_OUTCOMES.NOT_SEALED); return false; }
    if (decimal(sealed.generation) !== expectedGeneration || !this.isCurrent(incarnation, expectedGeneration)) { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_SEND, WEB_TYPING_SEND_OUTCOMES.NOT_CURRENT); return false; }
    if (typeof sealed.frameJson !== "string") return false;
    const sent = this.transport.transmit(sealed.frameJson);
    this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_SEND, sent ? WEB_TYPING_SEND_OUTCOMES.SEALED : WEB_TYPING_SEND_OUTCOMES.TRANSMIT_REFUSED);
    return sent;
  }

  public async receive(frameJson: string): Promise<void> {
    const expectedGeneration = this.generation;
    const incarnation = this.incarnation;
    if (!expectedGeneration) { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, WEB_TYPING_INBOUND_OUTCOMES.NOT_CURRENT); return; }
    let value: unknown;
    try {
      value = await this.core.invoke("_worker_typing_open", { frameJson, clock: this.clock() });
    } catch (error) {
      if (error instanceof CoreRejectedError) this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, WEB_TYPING_INBOUND_OUTCOMES.NOTHING);
      throw error;
    }
    const outcome = record(value);
    if (!this.isCurrent(incarnation, expectedGeneration) || decimal(outcome.generation) !== expectedGeneration) { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, WEB_TYPING_INBOUND_OUTCOMES.NOT_CURRENT); return; }
    this.applySessionUpdate(outcome.sessionUpdate);
    const publishedState = this.publishAction(outcome.action, incarnation, expectedGeneration);
    if (publishedState === "started") this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, WEB_TYPING_INBOUND_OUTCOMES.DISPLAY_STARTED);
    else if (publishedState === "stopped") this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, WEB_TYPING_INBOUND_OUTCOMES.DISPLAY_STOPPED);
    if (typeof outcome.replyFrameJson === "string") {
      if (!this.isCurrent(incarnation, expectedGeneration)) { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, WEB_TYPING_INBOUND_OUTCOMES.NOT_CURRENT); return; }
      if (!this.transport.transmit(outcome.replyFrameJson)) { this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, WEB_TYPING_INBOUND_OUTCOMES.REPLY_REFUSED); return; }
      this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, WEB_TYPING_INBOUND_OUTCOMES.REPLY_SENT);
    } else if (publishedState === null) {
      this.diagnostic(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, WEB_TYPING_INBOUND_OUTCOMES.NOTHING);
    }
    let count = 0;
    if (Array.isArray(outcome.followUpFramesJson)) {
      for (const frame of outcome.followUpFramesJson) {
        if (typeof frame !== "string") continue;
        if (!this.isCurrent(incarnation, expectedGeneration) || !this.transport.transmit(frame)) break;
        count++;
      }
    }
    if (typeof outcome.replyFrameJson === "string" && Array.isArray(outcome.followUpFramesJson) && outcome.followUpFramesJson.length > 0) {
      this.onDiagnostic?.(WEB_DIAGNOSTIC_EVENTS.TYPING_INBOUND, [[WEB_DIAGNOSTIC_FIELDS.OUTCOME, WEB_TYPING_INBOUND_OUTCOMES.FOLLOW_UPS_SENT], [WEB_DIAGNOSTIC_FIELDS.COUNT, count]]);
    }
  }

  private diagnostic(event: number, outcome: number): void {
    this.onDiagnostic?.(event, [[WEB_DIAGNOSTIC_FIELDS.OUTCOME, outcome]]);
  }

  private retire(): symbol {
    const incarnation = Symbol("live");
    this.incarnation = incarnation;
    this.generation = undefined;
    this.peerSessions.clear();
    return incarnation;
  }

  private isCurrent(incarnation: symbol, generation: string): boolean {
    return incarnation === this.incarnation && generation === this.generation;
  }

  private applySessionUpdate(value: unknown): void {
    if (value === undefined || value === null) return;
    const update = record(value);
    if (typeof update.peerDeviceId !== "string") throw new TransportError("invalid");
    const sessionToken = decimal(update.currentSessionToken);
    const validationRevision = BigInt(decimal(update.validationRevision));
    const current = this.peerSessions.get(update.peerDeviceId);
    if (current && validationRevision <= current.validationRevision) return;
    this.peerSessions.set(update.peerDeviceId, {
      sessionToken,
      validationRevision,
      sequences: current?.sessionToken === sessionToken ? current.sequences : new Map(),
    });
  }

  private publishAction(value: unknown, incarnation: symbol, generation: string): "started" | "stopped" | null {
    if (value === undefined || value === null) return null;
    const action = record(value);
    if (action.kind !== "display" || typeof action.peerDeviceId !== "string" || typeof action.conversationId !== "string"
      || (action.state !== "started" && action.state !== "stopped")) return null;
    const sessionToken = decimal(action.sessionToken);
    const sequence = BigInt(decimal(action.sequence));
    const deadlineMono = decimal(action.deadlineMono);
    const peer = this.peerSessions.get(action.peerDeviceId);
    if (!peer || peer.sessionToken !== sessionToken) return null;
    // Typing is keyed by conversation and group participant; a 1:1 signal carries no participant (null or absent).
    const participant = typeof action.participant === "string" ? action.participant : undefined;
    const key = participant === undefined ? action.conversationId : `${action.conversationId}\n${participant}`;
    const priorSequence = peer.sequences.get(key);
    if (priorSequence !== undefined && sequence <= priorSequence) return null;
    if (!this.isCurrent(incarnation, generation) || BigInt(deadlineMono) <= monotonic(this.clock().monoMs)) return null;
    peer.sequences.set(key, sequence);
    if (!this.isCurrent(incarnation, generation)) return null;
    this.display({
      event: "typing",
      peerDeviceId: action.peerDeviceId,
      conversationId: action.conversationId,
      ...(participant === undefined ? {} : { participant }),
      state: action.state,
      deadlineMono,
    });
    return action.state;
  }
}

type PeerPublicationState = {
  sessionToken: string;
  validationRevision: bigint;
  sequences: Map<string, bigint>;
};

type TicketResponse = { ticket: string; expires_at_ms: number; lifetime_handle: string };
type LiveHello = { type: "hello"; protocol_version: 2; max_ttl_ms: 15_000; max_ciphertext_bytes: 5_400 };

/** Worker-private ticketed live transport. It deliberately exposes neither its ticket nor its socket to ports. */
export class LiveSupervisor {
  private sessionId: string;
  private lifetimeHandle: string | undefined;
  private socketValue: LiveSocket | undefined;
  private issueAbort: AbortController | undefined;
  private retryHandle: unknown;
  /** Settles only the attempt whose socket is current; each attempt owns its own hello deadline. */
  private cancelAttempt: (() => void) | undefined;
  private stopped = true;
  private backoffMs = BACKOFF_MIN_MS;
  private attempt = 0;
  private everReady = false;
  private ready = false;

  public constructor(private readonly options: LiveSupervisorOptions) {
    this.sessionId = this.newSessionId();
  }

  public start(): void {
    if (!this.stopped) return;
    this.stopped = false;
    void this.connect();
  }

  /** Retires live state before its owning BrowserSession clears the transport token. */
  public async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    if (this.ready) {
      this.ready = false;
      this.options.onClosed?.();
    }
    this.cancelRetry();
    this.issueAbort?.abort();
    this.issueAbort = undefined;
    const socket = this.socketValue;
    this.socketValue = undefined;
    this.cancelAttempt?.();
    this.cancelAttempt = undefined;
    socket?.close();
    const sessionId = this.sessionId;
    this.lifetimeHandle = undefined;
    try {
      await this.options.transport.discard(TICKET_PATH, {
        method: "DELETE",
        body: { session_id: sessionId },
        expectedSuccessStatus: 204,
      });
    } catch {
      // Lease expiry and server revalidation are the correctness fallback.
    }
  }

  /** Frames are admitted by the core before this transmit boundary. */
  public transmit(frameJson: string): boolean {
    const socket = this.socketValue;
    if (this.stopped || !socket || socket.readyState !== WebSocket.OPEN) return false;
    socket.send(frameJson);
    return true;
  }

  private async connect(): Promise<void> {
    if (this.stopped || this.issueAbort) return;
    this.attempt += 1;
    this.options.onDiagnostic?.(LIVE_REASON.connecting, { attempt: this.attempt });
    const controller = new AbortController();
    this.issueAbort = controller;
    let ticket: TicketResponse | undefined;
    try {
      ticket = await this.issueTicket(controller.signal);
      if (this.stopped || controller.signal.aborted) return;
      await this.open(ticket);
      this.backoffMs = BACKOFF_MIN_MS;
    } catch (error) {
      if (!this.stopped && !controller.signal.aborted) {
        this.options.onDiagnostic?.(LIVE_REASON.connectFailed, { attempt: this.attempt });
        this.retry(error);
      }
    } finally {
      ticket = undefined;
      if (this.issueAbort === controller) this.issueAbort = undefined;
    }
  }

  private async issueTicket(signal: AbortSignal): Promise<TicketResponse> {
    try {
      const response = await this.options.transport.json<TicketResponse>(TICKET_PATH, {
        method: "POST",
        body: this.lifetimeHandle === undefined
          ? { session_id: this.sessionId }
          : { session_id: this.sessionId, lifetime_handle: this.lifetimeHandle },
        signal,
        expectedSuccessStatus: 201,
      });
      if (!validTicket(response)) throw new TransportError("invalid");
      this.lifetimeHandle = response.lifetime_handle;
      return response;
    } catch (error) {
      if (isTerminalSession(error)) {
        this.sessionId = this.newSessionId();
        this.lifetimeHandle = undefined;
        return this.issueTicket(signal);
      }
      throw error;
    }
  }

  private open(ticket: TicketResponse): Promise<void> {
    const protocol = `peppy-live-v2.${this.sessionId}.${ticket.ticket}`;
    const socket = this.options.socket(liveUrl(this.options.origin), protocol);
    this.socketValue = socket;
    return new Promise((resolve, reject) => {
      // Timer and settlement state belong to this attempt only; a late event from an obsolete socket never touches a successor.
      let helloTimer: unknown;
      let helloReceived = false;
      let refused = false;
      const isCurrent = (): boolean => this.socketValue === socket;
      const cancelOwnHello = (): void => {
        if (helloTimer === undefined) return;
        (this.options.cancel ?? clearTimeout)(helloTimer as ReturnType<typeof setTimeout>);
        helloTimer = undefined;
      };
      const failAttempt = (error: TransportError): void => {
        cancelOwnHello();
        if (isCurrent()) this.socketValue = undefined;
        reject(error);
      };
      this.cancelAttempt = () => failAttempt(new TransportError("cancelled"));
      socket.onopen = () => {
        if (!isCurrent()) return;
        if (socket.protocol !== protocol) {
          socket.close();
          failAttempt(new TransportError("invalid"));
          return;
        }
        helloTimer = this.scheduleHelloTimeout(() => {
          helloTimer = undefined;
          if (helloReceived || !isCurrent()) return;
          failAttempt(new TransportError("offline"));
          socket.close();
        });
      };
      socket.onmessage = event => {
        if (refused || this.stopped || !isCurrent()) return;
        if (!helloReceived) {
          if (!typingCapability(event.data)) {
            refused = true;
            this.options.onDiagnostic?.(LIVE_REASON.helloRejected, { attempt: this.attempt });
            socket.close();
            failAttempt(new TransportError("invalid"));
            return;
          }
          helloReceived = true;
          this.options.onDiagnostic?.(LIVE_REASON.helloOk, { attempt: this.attempt });
          cancelOwnHello();
          this.everReady = true;
          this.ready = true;
          this.options.onReady?.();
          resolve();
          return;
        }
        if (typeof event.data === "string") this.options.onFrame?.(event.data);
      };
      socket.onerror = () => { if (!helloReceived && isCurrent()) failAttempt(new TransportError("offline")); };
      socket.onclose = () => {
        if (!isCurrent()) return;
        this.options.onDiagnostic?.(LIVE_REASON.closed, { attempt: this.attempt });
        this.socketValue = undefined;
        if (!helloReceived) failAttempt(new TransportError("offline"));
        else {
          if (this.ready) {
            this.ready = false;
            this.options.onClosed?.();
          }
          if (!this.stopped) this.retry();
        }
      };
    });
  }

  private retry(_error?: unknown): void {
    if (this.stopped || this.retryHandle !== undefined) return;
    const delay = this.backoffMs;
    this.options.onDiagnostic?.(LIVE_REASON.backoff, { attempt: this.attempt, delay_ms: delay });
    this.backoffMs = Math.min(this.backoffMs * 2, this.everReady ? BACKOFF_MAX_MS : INITIAL_BACKOFF_MAX_MS);
    this.retryHandle = (this.options.schedule ?? ((work, wait) => setTimeout(work, wait)))(() => {
      this.retryHandle = undefined;
      void this.connect();
    }, delay);
  }

  private cancelRetry(): void {
    if (this.retryHandle === undefined) return;
    (this.options.cancel ?? clearTimeout)(this.retryHandle as ReturnType<typeof setTimeout>);
    this.retryHandle = undefined;
  }

  private scheduleHelloTimeout(work: () => void): unknown {
    return (this.options.schedule ?? ((callback, wait) => setTimeout(callback, wait)))(work, HELLO_TIMEOUT_MS);
  }

  private newSessionId(): string {
    const bytes = new Uint8Array(SESSION_BYTES);
    const randomBytes = this.options.randomBytes;
    return base64url(randomBytes == null ? crypto.getRandomValues(bytes) : randomBytes(bytes));
  }
}

function liveUrl(origin: string): string {
  const url = new URL(origin);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  url.pathname = LIVE_PATH;
  url.search = "";
  url.hash = "";
  return url.toString();
}

function validTicket(value: TicketResponse): boolean {
  return typeof value.ticket === "string" && /^[A-Za-z0-9_-]{43}$/.test(value.ticket)
    && Number.isSafeInteger(value.expires_at_ms) && value.expires_at_ms > 0
    && typeof value.lifetime_handle === "string" && /^[A-Za-z0-9_-]{11}$/.test(value.lifetime_handle);
}

function isTerminalSession(error: unknown): boolean {
  return error instanceof TransportError && error.kind === "status" && error.status === 409
    && (error.code === "live_ticket_session_terminal" || error.code === "live_ticket_lifetime_refused");
}

function typingCapability(value: unknown): value is LiveHello {
  if (typeof value !== "string") return false;
  try {
    const hello = JSON.parse(value) as Partial<LiveHello>;
    return hello.type === "hello" && hello.protocol_version === 2 && hello.max_ttl_ms === 15_000
      && hello.max_ciphertext_bytes === 5_400;
  } catch {
    return false;
  }
}

function base64url(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "");
}

function record(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new TransportError("invalid");
  return value as Record<string, unknown>;
}

function decimal(value: unknown): string {
  if (typeof value !== "string" || !/^(0|[1-9][0-9]*)$/.test(value)) throw new TransportError("invalid");
  return value;
}

function monotonic(value: number): bigint {
  if (!Number.isSafeInteger(value) || value < 0) throw new TransportError("invalid");
  return BigInt(value);
}
