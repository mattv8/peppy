import { afterEach, describe, expect, it, vi } from "vitest";
import { MCP_COMPLETE_REQUEST_TIMEOUT_MS } from "@peppy/generated/mcp";
import { BrowserEnrollment, MCP_ENABLE_UNCONFIRMED_MESSAGE, type EnrollmentIdentity, type EnrollmentSession } from "./enrollment.js";
import { CheckpointError } from "./checkpoint.js";
import { BrowserCore, CoreRejectedError, type EmscriptenCoreModule } from "./core.js";
import { coreFake } from "./test-support/core.js";
import { deferred } from "./test-support/deferred.js";

const origin = "https://peppy.test";
const vaultId = "00000000-0000-0000-0000-000000000001";
const deviceId = "00000000-0000-0000-0000-000000000002";
const invitationId = "00000000-0000-0000-0000-000000000003";
const replacementInvitationId = "00000000-0000-0000-0000-000000000005";
const challengeId = "00000000-0000-0000-0000-000000000004";
const mcpVaultId = "550e8400-e29b-41d4-a716-446655440000";
const authorizationId = `${"A".repeat(42)}E`;
const authorizationIds = [..."AEIMQUYcgkosw048"].map(finalCharacter => `${"A".repeat(42)}${finalCharacter}`);

describe("owner promotion", () => {
  it("prepares locally and commits the server response", async () => {
    const session = new TestSession();
    const query = vi.fn().mockResolvedValue({ requestJson: '{"admission_signature":"proof"}' });
    const mutate = vi.fn().mockResolvedValue({ outcome: "promoted" });
    Object.assign(session, { query, mutate });
    const fetcher = vi.fn<typeof fetch>(async () => json({ role: "owner" }));
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, session, origin, fetcher);
    await expect(enrollment.promoteOwner("secret phrase")).resolves.toEqual({ outcome: "promoted" });
    expect(query).toHaveBeenCalledWith("_worker_prepare_owner_promotion", { passphrase: "secret phrase" });
    expect(query).toHaveBeenCalledWith("_worker_verify_owner_promotion_response", { responseJson: '{"role":"owner"}' });
    expect(mutate).toHaveBeenCalledWith("_worker_commit_owner_promotion", { responseJson: '{"role":"owner"}' });
    expect(query.mock.invocationCallOrder[1]).toBeLessThan(mutate.mock.invocationCallOrder[0]!);
  });

  it.each(["community", "hosted"] as const)("sends authenticated %s promotion without the phrase", async mode => {
    const session = new TestSession();
    const query = vi.fn().mockResolvedValue({ requestJson: '{"admission_signature":"proof"}' });
    const mutate = vi.fn().mockResolvedValue({ outcome: "already_owner" });
    const clearRememberedUnlock = vi.fn().mockResolvedValue(undefined);
    const remember = vi.fn();
    Object.assign(session, { query, mutate, clearRememberedUnlock, rememberedUnlock: { remember } });
    const fetcher = vi.fn<typeof fetch>(async input => {
      if (pathOf(input) === "/hosted/v1/enrollment/config") return json(instanceInfo(true, mode));
      if (pathOf(input) === "/hosted/v1/web/app-session") return json({ signed_in: false });
      return json({ role: "owner" });
    });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn().mockResolvedValue({}) }, session, origin, fetcher, "https://app.test", undefined, mode);
    if (mode === "hosted") {
      enrollment.setHostedCsrf("csrf-value");
    }
    fetcher.mockClear();
    await expect(enrollment.promoteOwner("secret phrase")).resolves.toEqual({ outcome: "already_owner" });
    const [url, request] = fetcher.mock.calls[0]!;
    expect(String(url)).toBe("https://app.test/v1/enrollment/promote-owner");
    expect(request?.credentials).toBe("include");
    expect(request?.headers).toMatchObject({ Authorization: "Bearer device-token", "Content-Type": "application/json", ...(mode === "hosted" ? { "X-Peppy-CSRF": "csrf-value" } : {}) });
    expect(JSON.stringify([url, request?.headers, request?.body])).not.toContain("secret phrase");
    expect(clearRememberedUnlock).toHaveBeenCalledOnce();
    expect(remember).not.toHaveBeenCalled();
    if (mode === "hosted") await expect(enrollment.status()).resolves.toMatchObject({ mode: "hosted", owner: true });
  });

  it.each([
    [403, "operation_not_permitted", "operation_not_permitted"],
    [403, "device_not_eligible", "device_not_eligible"],
    [403, "invalid_admission_proof", "wrong-passphrase"],
    [401, "enrollment_unauthorized", "hosted-session-required"],
    [401, "invalid_bearer", "revoked"],
    [409, "stale_device_epoch", "stale_device_epoch"],
    [409, "admission_key_unavailable", "admission_key_unavailable"],
    [429, "promotion_limited", "promotion_limited"],
  ])("aborts on HTTP %i %s", async (status, code, expected) => {
    const session = new TestSession();
    const query = vi.fn().mockResolvedValue({ requestJson: "{}" });
    const mutate = vi.fn();
    Object.assign(session, { query, mutate });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, session, origin, vi.fn(async () => json({ code }, { status })));
    await expect(enrollment.promoteOwner("secret")).rejects.toMatchObject({ code: expected });
    expect(query).toHaveBeenCalledWith("_worker_abort_owner_promotion", {});
    expect(mutate).not.toHaveBeenCalled();
  });

  it("does not contact the server when phrase verification fails", async () => {
    const session = new TestSession();
    Object.assign(session, { query: vi.fn().mockRejectedValue(new CoreRejectedError("wrong-passphrase")), mutate: vi.fn() });
    const fetcher = vi.fn<typeof fetch>();
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, session, origin, fetcher);
    await expect(enrollment.promoteOwner("wrong")).rejects.toMatchObject({ code: "wrong-passphrase" });
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("aborts after a network failure", async () => {
    const session = new TestSession();
    const query = vi.fn().mockResolvedValue({ requestJson: "{}" });
    const mutate = vi.fn();
    Object.assign(session, { query, mutate });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, session, origin, vi.fn(async () => { throw new TypeError("network"); }));
    await expect(enrollment.promoteOwner("secret")).rejects.toMatchObject({ code: "offline" });
    expect(query).toHaveBeenCalledWith("_worker_abort_owner_promotion", {});
    expect(mutate).not.toHaveBeenCalled();
  });

  it("aborts if the checkpoint commit fails", async () => {
    const session = new TestSession();
    const query = vi.fn().mockResolvedValue({ requestJson: "{}" });
    const mutate = vi.fn().mockRejectedValue(new CheckpointError("storage-unavailable"));
    Object.assign(session, { query, mutate });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, session, origin, vi.fn(async () => json({ role: "owner" })));
    await expect(enrollment.promoteOwner("secret")).rejects.toBeInstanceOf(CheckpointError);
    expect(query).toHaveBeenCalledWith("_worker_abort_owner_promotion", {});
  });

  it("aborts before checkpoint if response verification fails", async () => {
    const session = new TestSession();
    const query = vi.fn(async (command: string) => {
      if (command === "_worker_verify_owner_promotion_response") throw new CoreRejectedError("invalid-request");
      return { requestJson: "{}" };
    });
    const mutate = vi.fn();
    Object.assign(session, { query, mutate });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, session, origin, vi.fn(async () => new Response("not-json")));
    await expect(enrollment.promoteOwner("secret")).rejects.toMatchObject({ code: "invalid-request" });
    expect(query).toHaveBeenCalledWith("_worker_abort_owner_promotion", {});
    expect(mutate).not.toHaveBeenCalled();
  });

  it("preserves the raw response for verification and commit", async () => {
    const session = new TestSession();
    const query = vi.fn().mockResolvedValue({ requestJson: "{}" });
    const mutate = vi.fn().mockResolvedValue({ outcome: "promoted" });
    Object.assign(session, { query, mutate });
    const raw = '{ "role": "device", "role": "owner" }';
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, session, origin, vi.fn(async () => new Response(raw)));
    await enrollment.promoteOwner("secret");
    expect(query).toHaveBeenCalledWith("_worker_verify_owner_promotion_response", { responseJson: raw });
    expect(mutate).toHaveBeenCalledWith("_worker_commit_owner_promotion", { responseJson: raw });
  });

  it("rejects non-200 success responses before checkpoint", async () => {
    const session = new TestSession();
    const query = vi.fn().mockResolvedValue({ requestJson: "{}" });
    const mutate = vi.fn();
    Object.assign(session, { query, mutate });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, session, origin, vi.fn(async () => json({ role: "owner" }, { status: 202 })));
    await expect(enrollment.promoteOwner("secret")).rejects.toMatchObject({ code: "unavailable" });
    expect(query).toHaveBeenCalledWith("_worker_abort_owner_promotion", {});
    expect(mutate).not.toHaveBeenCalled();
  });

  it("updates the cached ready enrollment status after promotion", async () => {
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "device" };
    Object.assign(session, {
      query: vi.fn().mockResolvedValue({ requestJson: "{}" }),
      mutate: vi.fn().mockResolvedValue({ outcome: "promoted" }),
    });
    const fetcher = vi.fn<typeof fetch>(async input => {
      if (pathOf(input) === "/hosted/v1/enrollment/config") return json(instanceInfo(true));
      if (pathOf(input) === "/v1/instance/session") return json({ csrf_token: "csrf" });
      return json({ role: "owner" });
    });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn().mockResolvedValue({}) }, session, origin, fetcher);
    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "ready", owner: false });
    await enrollment.promoteOwner("secret");
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "ready", owner: true });
  });
});

afterEach(() => vi.useRealTimers());

describe("MCP server origin", () => {
  it.each(["https://x/$(id)", "javascript:alert(1)", "https://u:p@x", "https://x/?q", "http://127.evil.example"])("rejects %s", async serverOrigin => {
    const fetcher = vi.fn<typeof fetch>(async () => json({ vaultId: mcpVaultId, available: true, serverOrigin, hosted: false, device: null }));
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, new TestSession(), origin, fetcher);
    await expect(enrollment.mcpStatus()).rejects.toThrow("mcp-response");
  });
  it("canonicalizes a valid origin", async () => {
    const fetcher = vi.fn<typeof fetch>(async () => json({ vaultId: mcpVaultId, available: true, serverOrigin: "https://PEPPY.example:443/", hosted: false, device: null }));
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, new TestSession(), origin, fetcher);
    await expect(enrollment.mcpStatus()).resolves.toMatchObject({ serverOrigin: "https://peppy.example" });
  });
  it.each(["http://localhost:3000", "http://127.1", "http://[::1]:3000"])("accepts loopback %s", async serverOrigin => {
    const fetcher = vi.fn<typeof fetch>(async () => json({ vaultId: mcpVaultId, available: true, serverOrigin, hosted: false, device: null }));
    const enrollment = new BrowserEnrollment({ invoke: vi.fn() }, new TestSession(), origin, fetcher);
    await expect(enrollment.mcpStatus()).resolves.toMatchObject({ serverOrigin: new URL(serverOrigin).origin });
  });
});

class TestSession implements EnrollmentSession {
  public query?: (command: string, args: Record<string, unknown>) => Promise<unknown>;
  public mutate?: (command: string, args: Record<string, unknown>) => Promise<unknown>;
  public async commitOwnerPromotion(responseJson: string): Promise<unknown> {
    await this.query!("_worker_verify_owner_promotion_response", { responseJson });
    return this.mutate!("_worker_commit_owner_promotion", { responseJson });
  }
  public phase: "unenrolled" | "locked" | "ready" = "unenrolled";
  public identity?: EnrollmentIdentity;
  public readonly finishEnrollment = vi.fn(async (_command: "_worker_enrollment_finish_owner" | "_worker_enrollment_finish_manual", responseJson: string) => {
    const response = JSON.parse(responseJson) as Record<string, unknown>;
    this.phase = "ready";
    this.identity = { role: response.role === "gateway" ? "gateway" : response.role === "device" ? "device" : "owner" };
  });
  public readonly unlock = vi.fn(async () => {
    this.phase = "ready";
    this.identity = { role: "owner" };
  });
  public finishComputerEnrollment?: (responseJson: string) => Promise<void>;
  public tokenForTransport(): string { return "device-token"; }
  public publicIdentity(): EnrollmentIdentity | undefined { return this.identity; }
}

function instanceInfo(claimed: boolean, mode: "community" | "hosted" = "community", setupRequired = !claimed) {
  return { mode, claimed, setup_required: setupRequired, password_auth: true, qr_pairing: true, shared_secret_pairing: true };
}

function json(value: unknown, init?: ResponseInit): Response {
  return new Response(JSON.stringify(value), { headers: { "content-type": "application/json" }, ...init });
}

function pathOf(input: RequestInfo | URL): string { return new URL(String(input)).pathname; }

function deferredResponse(): { promise: Promise<Response>; resolve(response: Response): void } {
  return deferred<Response>();
}

class LifecycleCore {
  public state: "none" | "fresh" | "owner" | "owner-draft" | "owner-invitation" = "none";
  public readonly invoke = vi.fn(async ({ command, args }: { command: string; args: Record<string, unknown> }) => {
    if (command === "_worker_enrollment_new") {
      if (this.state !== "none") throw new Error("invalid-request");
      this.state = "fresh";
      return {};
    }
    if (command === "_worker_enrollment_create_owner") {
      if (this.state !== "fresh") throw new Error("unavailable");
      return { request: JSON.stringify({ operation_id: vaultId }) };
    }
    if (command === "_worker_enrollment_manual_challenge") {
      if (this.state !== "fresh") throw new Error("unavailable");
      return { request: JSON.stringify({ device: { device_id: deviceId } }) };
    }
    if (command === "_worker_enrollment_complete_manual_challenge") return { request: JSON.stringify({ admission_signature: "proof" }) };
    if (command === "_worker_enrollment_new_owner_from_identity") {
      this.state = "owner";
      return {};
    }
    if (command === "_worker_enrollment_create_phone_invitation") {
      if (this.state !== "owner") throw new Error("unavailable");
      this.state = "owner-draft";
      return { request: JSON.stringify({ method: "transfer", transfer_public_key: "key", invitation_token_digest: "digest" }) };
    }
    if (command === "_worker_enrollment_consume_created_phone_invitation") {
      if (this.state !== "owner-draft") throw new Error("unavailable");
      this.state = "owner-invitation";
      return {};
    }
    if (command === "_worker_enrollment_get_phone_qr") {
      if (this.state !== "owner-invitation") throw new Error("unavailable");
      return { qr: "local-secret-qr" };
    }
    if (command === "_worker_enrollment_approve_phone_invitation") return { request: JSON.stringify({ transcript_hash: "hash" }) };
    if (command === "_worker_enrollment_phone_status") {
      const status = JSON.parse(String(args.statusJson)) as { claim?: { device?: { device_id?: string } } };
      return { invitationId, sas: "123 456", claimDigest: status.claim?.device?.device_id === "phone-b" ? "claim-b" : "claim-a" };
    }
    if (command === "_worker_enrollment_pending_vault_request") return null;
    return {};
  });

  public clearAfterFinish(): void { this.state = "none"; }
}

function lifecycleFetcher(statuses: Array<Record<string, unknown>> = []) {
  return vi.fn<typeof fetch>(async (input, init) => {
    const path = pathOf(input);
    if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
    if (path === "/v1/instance") return json(instanceInfo(statuses.length > 0));
    if (path === "/v1/instance/session" && init?.method === "GET") return json({ code: "invalid_session" }, { status: 401 });
    if (path === "/v1/instance/claim") return json({ vault_id: vaultId, device_id: deviceId, replayed: false, session: { csrf_token: "csrf", expires_in_seconds: 43_200 } });
    if (path === "/v1/enrollment/challenges") return json({ enrollment_id: challengeId });
    if (path.endsWith("/complete")) return json({ vault_id: vaultId, device_id: deviceId, role: "owner", material: {} });
    if (path === "/v1/enrollment/invitations" && init?.method === "POST") return json({ invitation_id: invitationId, expires_in_seconds: 300 });
    if (path.endsWith("/approve")) return json({});
    if (path === `/v1/enrollment/invitations/${invitationId}` && init?.method === "DELETE") return new Response(null, { status: 204 });
    if (path === `/v1/enrollment/invitations/${invitationId}`) return json(statuses.shift() ?? { state: "waiting", expires_in_seconds: 300 });
    throw new Error(`unexpected ${path}`);
  });
}

function mcpEnrollment(complete: (init: RequestInit | undefined) => Response | Promise<Response>): { enrollment: BrowserEnrollment; fetcher: ReturnType<typeof vi.fn<typeof fetch>> } {
  const core = {
    invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_mcp_owner_begin") return {};
      if (command === "_worker_identity_metadata") return { vaultId: mcpVaultId };
      if (command === "_worker_mcp_owner_create") return { request: JSON.stringify({ claimant: "private" }) };
      if (command === "_worker_mcp_owner_created") return {};
      if (command === "_worker_mcp_owner_approve") return { request: JSON.stringify({ approval: "private" }) };
      throw new Error(`unexpected ${command}`);
    }),
  };
  const session = new TestSession();
  session.phase = "ready";
  session.identity = { role: "owner" };
  const fetcher = vi.fn<typeof fetch>(async (input, init) => {
    const path = pathOf(input);
    if (path === "/v1/instance/session") return json({ csrf_token: "csrf" });
    if (path === "/v1/mcp/device") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: false, device: null });
    if (path === "/v1/mcp/device/prepare") return json({ operation_id: invitationId, pairing: { invitation_id: invitationId } });
    if (path === "/v1/enrollment/computers") return json({ server_nonce: "nonce", expires_in_seconds: 60 });
    if (path.endsWith("/approve")) return json({ state: "approved" });
    if (path === "/v1/mcp/device/activate") return json({ confirm: { claimant_proof: "private" } });
    if (path.endsWith("/confirm")) return json({ vault_id: mcpVaultId, device_id: deviceId, role: "device" });
    if (path === "/v1/mcp/device/complete") return complete(init);
    throw new Error(`unexpected ${path}`);
  });
  return { enrollment: new BrowserEnrollment(core, session, origin, fetcher), fetcher };
}

describe("BrowserEnrollment", () => {
  it("replays an ambiguous complete timeout with the identical admission", async () => {
    let attempts = 0;
    vi.useFakeTimers();
    const { enrollment, fetcher } = mcpEnrollment(init => {
      attempts += 1;
      if (attempts === 2) return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: false, device: null });
      return new Promise((_resolve, reject) => {
        (init?.signal as AbortSignal).addEventListener("abort", () => reject(new TypeError("aborted")), { once: true });
      });
    });

    const enabling = enrollment.mcpEnable();
    await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(MCP_COMPLETE_REQUEST_TIMEOUT_MS);
    await expect(enabling).resolves.toMatchObject({ vaultId: mcpVaultId });
    const bodies = fetcher.mock.calls.filter(([input]) => pathOf(input) === "/v1/mcp/device/complete").map(([, init]) => init?.body);
    expect(bodies).toHaveLength(2);
    expect(bodies[1]).toBe(bodies[0]);
    vi.useRealTimers();
  });

  it("replays an unavailable MCP worker once", async () => {
    let attempts = 0;
    const { enrollment } = mcpEnrollment(() => attempts++ === 0
      ? json({ code: "mcp_worker_unavailable" }, { status: 503 })
      : json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: false, device: null }));

    await expect(enrollment.mcpEnable()).resolves.toMatchObject({ vaultId: mcpVaultId });
    expect(attempts).toBe(2);
  });

  it("replays a gateway timeout once", async () => {
    let attempts = 0;
    const { enrollment } = mcpEnrollment(() => attempts++ === 0
      ? json({}, { status: 504 })
      : json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: false, device: null }));

    await expect(enrollment.mcpEnable()).resolves.toMatchObject({ vaultId: mcpVaultId });
    expect(attempts).toBe(2);
  });

  it("reports unconfirmed after two ambiguous complete outcomes", async () => {
    const { enrollment } = mcpEnrollment(() => Promise.reject(new TypeError("network")));

    await expect(enrollment.mcpEnable()).rejects.toMatchObject({
      code: "mcp-enable-unconfirmed",
      message: MCP_ENABLE_UNCONFIRMED_MESSAGE,
    });
  });

  it("does not replay a definitive complete failure", async () => {
    const { enrollment, fetcher } = mcpEnrollment(() => json({ code: "mcp_operation_invalid" }, { status: 409 }));

    await expect(enrollment.mcpEnable()).rejects.toMatchObject({ status: 409, code: "mcp_operation_invalid" });
    expect(fetcher.mock.calls.filter(([input]) => pathOf(input) === "/v1/mcp/device/complete")).toHaveLength(1);
  });

  it("does not replay a rejected MCP worker", async () => {
    const { enrollment, fetcher } = mcpEnrollment(() => json({ code: "mcp_worker_rejected" }, { status: 502 }));

    await expect(enrollment.mcpEnable()).rejects.toMatchObject({ status: 502, code: "mcp_worker_rejected" });
    expect(fetcher.mock.calls.filter(([input]) => pathOf(input) === "/v1/mcp/device/complete")).toHaveLength(1);
  });

  it("gives complete the MCP worker deadline", async () => {
    vi.useFakeTimers();
    let completeAttempts = 0;
    const { enrollment } = mcpEnrollment(init => new Promise((_resolve, reject) => {
      completeAttempts += 1;
      (init?.signal as AbortSignal).addEventListener("abort", () => reject(new TypeError("aborted")), { once: true });
    }));
    const enabling = enrollment.mcpEnable();
    const rejection = expect(enabling).rejects.toMatchObject({ code: "mcp-enable-unconfirmed" });
    await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(25_000);
    expect(completeAttempts).toBe(1);
    await vi.advanceTimersByTimeAsync(MCP_COMPLETE_REQUEST_TIMEOUT_MS - 25_000);
    expect(completeAttempts).toBe(2);
    await vi.advanceTimersByTimeAsync(MCP_COMPLETE_REQUEST_TIMEOUT_MS);
    await rejection;
    vi.useRealTimers();
  });

  it("retries a failed create with a fresh owner flow and relays the canonical MCP activation wire", async () => {
    const mcpVaultId = "550e8400-e29b-41d4-a716-446655440000";
    const events: string[] = [];
    const core = {
      invoke: vi.fn(async ({ command }: { command: string }) => {
        events.push(command);
        if (command === "_worker_mcp_owner_begin") return {};
        if (command === "_worker_identity_metadata") return { vaultId: mcpVaultId };
        if (command === "_worker_mcp_owner_create") return { request: JSON.stringify({ claimant: "private" }) };
        if (command === "_worker_mcp_owner_created") return {};
        if (command === "_worker_mcp_owner_approve") return { request: JSON.stringify({ approval: "private" }) };
        throw new Error(`unexpected ${command}`);
      }),
    };
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let computerCreateAttempts = 0;
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      events.push(`${init?.method ?? "GET"} ${path}`);
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "csrf" });
      if (path === "/v1/mcp/device" && init?.method === "GET") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: false, device: null });
      if (path === "/v1/mcp/device/prepare") return json({ operation_id: invitationId, pairing: { invitation_id: invitationId } });
      if (path === "/v1/enrollment/computers") {
        if (computerCreateAttempts++ === 0) return json({ code: "database_unavailable" }, { status: 503 });
        return json({ server_nonce: "nonce", expires_in_seconds: 60 });
      }
      if (path === `/v1/enrollment/computers/${invitationId}/approve`) return json({ state: "approved" });
      if (path === "/v1/mcp/device/activate") return json({ confirm: { claimant_proof: "private" } });
      if (path === `/v1/enrollment/computers/${invitationId}/confirm`) return json({ vault_id: mcpVaultId, device_id: deviceId, role: "device" });
      if (path === "/v1/mcp/device/complete") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: false, device: null });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.mcpEnable()).rejects.toBeDefined();
    const [firstEnable, coalescedEnable] = await Promise.all([enrollment.mcpEnable(), enrollment.mcpEnable()]);
    expect(firstEnable).toMatchObject({ vaultId: mcpVaultId, available: true });
    expect(coalescedEnable).toMatchObject({ vaultId: mcpVaultId, available: true });
    await expect(enrollment.mcpEnable()).resolves.toMatchObject({ vaultId: mcpVaultId, available: true });
    expect(core.invoke.mock.calls.filter(([request]) => request.command === "_worker_mcp_owner_begin")).toHaveLength(3);
    const ownerFacadeCall = events.indexOf("_worker_mcp_owner_begin");
    const prepareCall = events.indexOf("POST /v1/mcp/device/prepare");
    expect(ownerFacadeCall).toBeGreaterThanOrEqual(0);
    expect(prepareCall).toBeGreaterThanOrEqual(0);
    expect(ownerFacadeCall).toBeLessThan(prepareCall);
    const prepareFetchCall = fetcher.mock.calls.findIndex(([input]) => pathOf(input) === "/v1/mcp/device/prepare");
    expect(fetcher.mock.calls[prepareFetchCall]?.[1]?.headers).toMatchObject({ "X-Peppy-CSRF-Token": "csrf" });
    expect(fetcher.mock.calls.map(([input]) => pathOf(input))).toContain(`/v1/enrollment/computers/${invitationId}/confirm`);
    expect(fetcher.mock.calls.map(([input]) => pathOf(input))).toContain("/v1/enrollment/computers");
    expect(fetcher.mock.calls.map(([input]) => pathOf(input))).not.toContain(`/v1/enrollment/computers/${invitationId}`);
    expect(fetcher.mock.calls.map(([input]) => pathOf(input))).toContain("/v1/mcp/device/complete");
  });

  it("does not prepare MCP enrollment when owner facade reconstruction fails", async () => {
    const core = coreFake(async ({ command }) => {
      if (command === "_worker_mcp_owner_begin") throw new Error("credentials-required");
      throw new Error(`unexpected ${command}`);
    });
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = vi.fn<typeof fetch>(async input => {
      throw new Error(`unexpected ${pathOf(input)}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.mcpEnable()).rejects.toThrow("credentials-required");
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("blocks a new MCP enable while sign-out is still pending", async () => {
    let finishDelete!: () => void;
    const core = { invoke: vi.fn(async () => ({})) };
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const enrollment = new BrowserEnrollment(core, session, origin, async (_input, init) => {
      if (init?.method === "DELETE") return await new Promise<Response>(resolve => { finishDelete = () => resolve(json({})); });
      throw new Error("unexpected request");
    });

    const signOut = enrollment.signOut();
    await expect(enrollment.mcpEnable()).rejects.toThrow("enrollment-cancelled");
    finishDelete();
    await signOut;
  });

  it.each([
    ["a replaced hosted session", (enrollment: BrowserEnrollment) => enrollment.setHostedCsrf("csrf-b")],
    ["a sign-out", (enrollment: BrowserEnrollment) => enrollment.signOut()],
  ])("stops an approved MCP attempt before activation after %s", async (_transition, invalidate) => {
    const approval = deferredResponse();
    const requestPaths: string[] = [];
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_mcp_owner_begin") return {};
      if (command === "_worker_identity_metadata") return { vaultId: mcpVaultId };
      if (command === "_worker_mcp_owner_create") return { request: JSON.stringify({ claimant: "private" }) };
      if (command === "_worker_mcp_owner_created") return {};
      if (command === "_worker_mcp_owner_approve") return { request: JSON.stringify({ approval: "private" }) };
      throw new Error(`unexpected ${command}`);
    }) };
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const enrollment = new BrowserEnrollment(core, session, origin, async (input, init) => {
      const path = pathOf(input);
      requestPaths.push(path);
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "csrf-a" });
      if (path === "/v1/instance/session" && init?.method === "DELETE") return json({});
      if (path === "/v1/mcp/device" && init?.method === "GET") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: false, device: null });
      if (path === "/v1/mcp/device/prepare") return json({ operation_id: invitationId, pairing: { invitation_id: invitationId } });
      if (path === "/v1/enrollment/computers") return json({});
      if (path.endsWith("/approve")) return approval.promise;
      throw new Error(`unexpected ${path}`);
    });

    await enrollment.discover();
    const enabling = enrollment.mcpEnable();
    await vi.waitFor(() => expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_mcp_owner_approve", args: {} }));
    await invalidate(enrollment);
    approval.resolve(json({ state: "approved" }));

    await expect(enabling).rejects.toThrow("enrollment-cancelled");
    expect(requestPaths).not.toContain("/v1/mcp/device/activate");
    expect(requestPaths).not.toContain(`/v1/enrollment/computers/${invitationId}/confirm`);
    expect(requestPaths).not.toContain("/v1/mcp/device/complete");
  });

  it("keeps a newer hosted session when a stale discovery succeeds", async () => {
    const staleSession = deferredResponse();
    const preparation = deferredResponse();
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_mcp_owner_begin") return {};
      if (command === "_worker_identity_metadata") return { vaultId: mcpVaultId };
      if (command === "_worker_mcp_owner_create") return { request: JSON.stringify({ claimant: "private" }) };
      if (command === "_worker_mcp_owner_created") return {};
      if (command === "_worker_mcp_owner_approve") return { request: JSON.stringify({ approval: "private" }) };
      throw new Error(`unexpected ${command}`);
    }) };
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let sessionReads = 0;
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({ mode: "hosted" });
      if (path === "/hosted/v1/web/app-session" && init?.method === "GET") {
        sessionReads += 1;
        return sessionReads === 1 ? staleSession.promise : json({ signed_in: true, csrf_token: "csrf-b" });
      }
      if (path === "/v1/mcp/device" && init?.method === "GET") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: true, device: null });
      if (path === "/v1/mcp/device/prepare") return preparation.promise;
      if (path === "/v1/enrollment/computers") return json({});
      if (path.endsWith("/approve")) return json({ state: "approved" });
      if (path === "/v1/mcp/device/activate") return json({ confirm: {} });
      if (path.endsWith("/confirm")) return json({});
      if (path === "/v1/mcp/device/complete") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: true, device: null });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher, origin, undefined, "hosted");

    const discovery = enrollment.discover();
    await vi.waitFor(() => expect(sessionReads).toBe(1));
    enrollment.setHostedCsrf("csrf-b");
    const enabling = enrollment.mcpEnable();
    await vi.waitFor(() => expect(fetcher.mock.calls.some(([input, init]) => pathOf(input) === "/v1/mcp/device/prepare" && init?.method === "POST")).toBe(true));
    staleSession.resolve(json({ signed_in: true, csrf_token: "csrf-a" }));
    await discovery;
    preparation.resolve(json({ operation_id: invitationId, pairing: { invitation_id: invitationId } }));

    await expect(enabling).resolves.toMatchObject({ vaultId: mcpVaultId, available: true });
    expect(fetcher.mock.calls.filter(([input]) => pathOf(input) === "/v1/mcp/device/prepare").at(-1)?.[1]?.headers).toMatchObject({ "X-Peppy-CSRF": "csrf-b" });
  });

  it("keeps a newer hosted session when a stale discovery reports 401", async () => {
    const staleSession = deferredResponse();
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_mcp_owner_begin") return {};
      if (command === "_worker_identity_metadata") return { vaultId: mcpVaultId };
      if (command === "_worker_mcp_owner_create") return { request: JSON.stringify({}) };
      if (command === "_worker_mcp_owner_created") return {};
      if (command === "_worker_mcp_owner_approve") return { request: JSON.stringify({}) };
      throw new Error(`unexpected ${command}`);
    }) };
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let sessionReads = 0;
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({ mode: "hosted" });
      if (path === "/hosted/v1/web/app-session" && init?.method === "GET") return ++sessionReads === 1 ? staleSession.promise : json({ signed_in: true, csrf_token: "csrf-b" });
      if (path === "/v1/mcp/device" && init?.method === "GET") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: true, device: null });
      if (path === "/v1/mcp/device/prepare") return json({ operation_id: invitationId, pairing: { invitation_id: invitationId } });
      if (path === "/v1/enrollment/computers") return json({});
      if (path.endsWith("/approve")) return json({});
      if (path === "/v1/mcp/device/activate") return json({ confirm: {} });
      if (path.endsWith("/confirm")) return json({});
      if (path === "/v1/mcp/device/complete") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: true, device: null });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher, origin, undefined, "hosted");

    const discovery = enrollment.discover();
    await vi.waitFor(() => expect(sessionReads).toBe(1));
    enrollment.setHostedCsrf("csrf-b");
    const enabling = enrollment.mcpEnable();
    staleSession.resolve(json({ code: "invalid_session" }, { status: 401 }));
    await discovery;

    await expect(enabling).resolves.toMatchObject({ vaultId: mcpVaultId, available: true });
    expect(fetcher.mock.calls.filter(([input]) => pathOf(input) === "/v1/mcp/device/prepare")[0]?.[1]?.headers).toMatchObject({ "X-Peppy-CSRF": "csrf-b" });
  });

  it.each([
    ["a hosted signed-out response", "hosted" as const],
    ["a community 401 response", "community" as const],
  ])("preserves the newer session and valid view after %s", async (_description, mode) => {
    const staleSession = deferredResponse();
    const preparation = deferredResponse();
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new_owner_from_identity" || command === "_worker_mcp_owner_begin" || command === "_worker_mcp_owner_created") return {};
      if (command === "_worker_enrollment_gateway_presence") return { hasGateway: false };
      if (command === "_worker_identity_metadata") return { vaultId: mcpVaultId };
      if (command === "_worker_mcp_owner_create" || command === "_worker_mcp_owner_approve") return { request: JSON.stringify({}) };
      throw new Error(`unexpected ${command}`);
    }) };
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let sessionReads = 0;
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      const sessionPath = mode === "hosted" ? "/hosted/v1/web/app-session" : "/v1/instance/session";
      if (path === "/hosted/v1/enrollment/config") return mode === "hosted" ? json({ mode }) : json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === sessionPath && init?.method === "GET") {
        sessionReads += 1;
        if (sessionReads === 2) return staleSession.promise;
        const csrf = sessionReads === 1 ? "csrf-a" : "csrf-b";
        return mode === "hosted" ? json({ signed_in: true, csrf_token: csrf }) : json({ csrf_token: csrf });
      }
      if (path === "/v1/mcp/device" && init?.method === "GET") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: mode === "hosted", device: null });
      if (path === "/v1/mcp/device/prepare") return preparation.promise;
      if (path === "/v1/enrollment/computers") return json({});
      if (path.endsWith("/approve")) return json({});
      if (path === "/v1/mcp/device/activate") return json({ confirm: {} });
      if (path.endsWith("/confirm")) return json({});
      if (path === "/v1/mcp/device/complete") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: mode === "hosted", device: null });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher, origin, undefined, mode);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "ready", mode });
    const staleDiscovery = enrollment.discover();
    await vi.waitFor(() => expect(sessionReads).toBe(2));
    enrollment.setHostedCsrf("csrf-b");
    const enabling = enrollment.mcpEnable();
    await vi.waitFor(() => expect(fetcher.mock.calls.some(([input]) => pathOf(input) === "/v1/mcp/device/prepare")).toBe(true));
    staleSession.resolve(mode === "hosted" ? json({ signed_in: false }) : json({ code: "invalid_session" }, { status: 401 }));

    await expect(staleDiscovery).resolves.toMatchObject({ stage: "ready", mode });
    preparation.resolve(json({ operation_id: invitationId, pairing: { invitation_id: invitationId } }));
    await expect(enabling).resolves.toMatchObject({ vaultId: mcpVaultId });
    const expectedHeader = mode === "hosted" ? "X-Peppy-CSRF" : "X-Peppy-CSRF-Token";
    expect(fetcher.mock.calls.filter(([input]) => pathOf(input) === "/v1/mcp/device/prepare")[0]?.[1]?.headers).toMatchObject({ [expectedHeader]: "csrf-b" });
  });

  it.each([
    ["a hosted replacement", "hosted" as const, json({ signed_in: true, csrf_token: "csrf-b" })],
    ["a hosted loss", "hosted" as const, json({ signed_in: false })],
    ["a community loss", "community" as const, json({ code: "invalid_session" }, { status: 401 })],
  ])("stops a pending approved MCP attempt after discovery observes %s", async (_description, mode, observedResponse) => {
    const approval = deferredResponse();
    const observedSession = deferredResponse();
    const requestPaths: string[] = [];
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new_owner_from_identity" || command === "_worker_mcp_owner_begin" || command === "_worker_mcp_owner_created") return {};
      if (command === "_worker_enrollment_gateway_presence") return { hasGateway: false };
      if (command === "_worker_identity_metadata") return { vaultId: mcpVaultId };
      if (command === "_worker_mcp_owner_create") return { request: JSON.stringify({}) };
      if (command === "_worker_mcp_owner_approve") return { request: JSON.stringify({}) };
      throw new Error(`unexpected ${command}`);
    }) };
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let sessionReads = 0;
    const enrollment = new BrowserEnrollment(core, session, origin, async (input, init) => {
      const path = pathOf(input);
      requestPaths.push(path);
      const sessionPath = mode === "hosted" ? "/hosted/v1/web/app-session" : "/v1/instance/session";
      if (path === "/hosted/v1/enrollment/config") return mode === "hosted" ? json({ mode }) : json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === sessionPath && init?.method === "GET") return ++sessionReads === 3 ? observedSession.promise : mode === "hosted" ? json({ signed_in: true, csrf_token: "csrf-a" }) : json({ csrf_token: "csrf-a" });
      if (path === "/v1/mcp/device" && init?.method === "GET") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: mode === "hosted", device: null });
      if (path === "/v1/mcp/device/prepare") return json({ operation_id: invitationId, pairing: { invitation_id: invitationId } });
      if (path === "/v1/enrollment/computers") return json({});
      if (path.endsWith("/approve")) return approval.promise;
      throw new Error(`unexpected ${path}`);
    });

    await enrollment.discover();
    const enabling = enrollment.mcpEnable();
    await vi.waitFor(() => expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_mcp_owner_approve", args: {} }));
    const discovery = enrollment.discover();
    await vi.waitFor(() => expect(sessionReads).toBe(3));
    observedSession.resolve(observedResponse);
    await discovery;
    approval.resolve(json({}));

    await expect(enabling).rejects.toThrow("enrollment-cancelled");
    expect(requestPaths).not.toContain("/v1/mcp/device/activate");
    expect(requestPaths).not.toContain(`/v1/enrollment/computers/${invitationId}/confirm`);
    expect(requestPaths).not.toContain("/v1/mcp/device/complete");
  });

  it("keeps MCP enable blocked until every concurrent sign-out settles", async () => {
    const deletes = [deferredResponse(), deferredResponse()];
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const core = { invoke: vi.fn(async () => ({})) };
    let deleteIndex = 0;
    const enrollment = new BrowserEnrollment(core, session, origin, async (_input, init) => {
      if (init?.method === "DELETE") return deletes[deleteIndex++]!.promise;
      throw new Error("unexpected request");
    });

    const first = enrollment.signOut();
    const second = enrollment.signOut();
    deletes[0]!.resolve(json({}));
    await first;
    await expect(enrollment.mcpEnable()).rejects.toThrow("enrollment-cancelled");
    deletes[1]!.resolve(json({ code: "session_expired" }, { status: 401 }));
    await expect(second).rejects.toBeDefined();
    await expect(enrollment.mcpEnable()).rejects.toThrow("unexpected request");
    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_mcp_owner_begin", args: { deviceName: "Peppy Browser" } });
  });

  it("does not let a stale enable finalizer clear a newer singleflight", async () => {
    const firstSession = deferredResponse();
    const secondPreparation = deferredResponse();
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_mcp_owner_begin") return {};
      if (command === "_worker_identity_metadata") return { vaultId: mcpVaultId };
      if (command === "_worker_mcp_owner_create") return { request: JSON.stringify({}) };
      if (command === "_worker_mcp_owner_created") return {};
      if (command === "_worker_mcp_owner_approve") return { request: JSON.stringify({}) };
      throw new Error(`unexpected ${command}`);
    }) };
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let sessionReads = 0;
    const enrollment = new BrowserEnrollment(core, session, origin, async (input, init) => {
      const path = pathOf(input);
      if (path === "/v1/instance/session" && init?.method === "GET") return ++sessionReads === 1 ? firstSession.promise : json({ csrf_token: "csrf-b" });
      if (path === "/v1/mcp/device" && init?.method === "GET") return json({ vaultId: mcpVaultId, available: true, serverOrigin: origin, hosted: false, device: null });
      if (path === "/v1/mcp/device/prepare") return secondPreparation.promise;
      throw new Error(`unexpected ${path}`);
    });

    const first = enrollment.mcpEnable();
    await vi.waitFor(() => expect(sessionReads).toBe(1));
    enrollment.setHostedCsrf("csrf-b");
    const second = enrollment.mcpEnable();
    await vi.waitFor(() => expect(core.invoke).toHaveBeenCalledTimes(3));
    firstSession.resolve(json({ csrf_token: "csrf-a" }));
    await expect(first).rejects.toThrow("enrollment-cancelled");
    const coalesced = enrollment.mcpEnable();

    expect(core.invoke.mock.calls.filter(([request]) => request.command === "_worker_mcp_owner_begin")).toHaveLength(2);
    secondPreparation.resolve(json({ operation_id: invitationId, pairing: { invitation_id: invitationId } }));
    await expect(second).rejects.toThrow("unexpected /v1/enrollment/computers");
    await expect(coalesced).rejects.toThrow("unexpected /v1/enrollment/computers");
  });

  it("rejects MCP enablement without posting when a restored community session expires", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let sessionRequests = 0;
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") {
        sessionRequests += 1;
        return sessionRequests === 1 ? json({ csrf_token: "stale-csrf" }) : json({ code: "invalid_session" }, { status: 401 });
      }
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await expect(enrollment.mcpEnable()).rejects.toThrow("session-expired");
    expect(sessionRequests).toBe(2);
    expect(fetcher.mock.calls.every(([, init]) => !init?.method || init.method === "GET")).toBe(true);
  });

  it("rejects MCP enablement without posting when the hosted session is signed out", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({ mode: "hosted" });
      if (path === "/hosted/v1/web/app-session" && init?.method === "GET") return json({ signed_in: false });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await expect(enrollment.mcpEnable()).rejects.toThrow("session-expired");
    expect(fetcher.mock.calls.every(([, init]) => !init?.method || init.method === "GET")).toBe(true);
  });

  it("accepts opaque authorization IDs and rejects unsafe path values", async () => {
    const core = { invoke: vi.fn() };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async input => {
      const authorizationPath = "/v1/mcp/authorizations/";
      if (pathOf(input).startsWith(authorizationPath) && !pathOf(input).endsWith("/approve") && !pathOf(input).endsWith("/deny")) {
        return json({ id: pathOf(input).slice(authorizationPath.length), clientName: "MCP client", clientId: "client-id", requestedScopes: ["conversations:read"], serverOrigin: origin, resource: "resource", redirectOrigin: "https://client.example", redirectIsLoopback: false });
      }
      if (pathOf(input) === `/v1/mcp/authorizations/${authorizationId}/approve` || pathOf(input) === `/v1/mcp/authorizations/${authorizationId}/deny`) {
        return json({ redirectUri: "https://client.example/callback" });
      }
      throw new Error(`unexpected ${pathOf(input)}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    for (const id of authorizationIds) {
      await expect(enrollment.mcpAuthorization(id)).resolves.toMatchObject({ id, clientId: "client-id", redirectOrigin: "https://client.example", redirectIsLoopback: false });
    }
    await expect(enrollment.mcpApproveAuthorization(authorizationId, ["conversations:read"])).resolves.toEqual({ redirectUri: "https://client.example/callback" });
    await expect(enrollment.mcpDenyAuthorization(authorizationId)).resolves.toEqual({ redirectUri: "https://client.example/callback" });
    for (const invalid of ["A".repeat(44), `${"A".repeat(42)}.`, `${"A".repeat(41)}/Q`]) {
      await expect(enrollment.mcpAuthorization(invalid)).rejects.toThrow("mcp-response");
    }
    expect(fetcher).toHaveBeenCalledTimes(18);
  });

  it("rejects malformed authorization client and redirect display fields", async () => {
    const core = { invoke: vi.fn() };
    const session = new TestSession();
    const response: Record<string, unknown> = { id: authorizationId, clientName: "MCP client", clientId: "client-id", requestedScopes: ["conversations:read"], serverOrigin: origin, resource: "resource", redirectOrigin: "https://client.example", redirectIsLoopback: false };
    const fetcher = vi.fn<typeof fetch>(async () => json(response));
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    for (const [field, value] of [["clientId", ""], ["clientId", "x".repeat(257)], ["redirectOrigin", "https://client.example/path"], ["redirectOrigin", "ftp://client.example"], ["redirectIsLoopback", "false"]] as const) {
      response[field] = value;
      await expect(enrollment.mcpAuthorization(authorizationId)).rejects.toThrow("mcp-response");
      response[field] = field === "redirectIsLoopback" ? false : field === "redirectOrigin" ? "https://client.example" : "client-id";
    }
    response.serverOrigin = "https://x/$(id)";
    await expect(enrollment.mcpAuthorization(authorizationId)).rejects.toThrow("mcp-response");
  });

  it("preserves the HTTPS requirement through the browser core boundary", async () => {
    const heap = new Uint8Array(256);
    const wasm: EmscriptenCoreModule = {
      HEAPU8: heap,
      UTF8ToString: () => JSON.stringify({ ok: false, error: { code: "https-required" } }),
      _peppy_browser_alloc: () => 8,
      _peppy_browser_dispatch: () => 100,
      _peppy_browser_free_request: () => undefined,
      _peppy_browser_free_response: () => undefined,
    };
    const core = new BrowserCore(async () => wasm);
    const fetcher = vi.fn<typeof fetch>(async input => {
      if (pathOf(input) === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (pathOf(input) === "/v1/instance") return json(instanceInfo(false));
      throw new Error(`unexpected ${pathOf(input)}`);
    });
    const enrollment = new BrowserEnrollment(core, new TestSession(), origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "error", errorCode: "https-required" });
  });

  it("accepts a bounded long redirect origin", async () => {
    const core = { invoke: vi.fn() };
    const session = new TestSession();
    const redirectOrigin = `https://${"a".repeat(300)}.example`;
    const fetcher = vi.fn<typeof fetch>(async () => json({ id: authorizationId, clientName: "MCP client", clientId: "client-id", requestedScopes: ["conversations:read"], serverOrigin: origin, resource: "resource", redirectOrigin, redirectIsLoopback: false }));
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.mcpAuthorization(authorizationId)).resolves.toMatchObject({ redirectOrigin });
  });

  it("keeps a computer claimant waiting on a status 404, then checkpoint-activates only after local confirmation", async () => {
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") return {};
      if (command === "_worker_enrollment_pending_vault_request") return null;
      if (command === "_worker_enrollment_begin_computer_claimant") return { qr: "computer-qr" };
      if (command === "_worker_enrollment_computer_status_request") return { request: JSON.stringify({ method: "POST", path: "/v1/enrollment/computers/00000000-0000-0000-0000-000000000003/status", body: { claim_token: "private" } }) };
      if (command === "_worker_enrollment_computer_awaiting_owner_view") return { awaitingOwner: true, state: "waiting", expiresInSeconds: 0 };
      if (command === "_worker_enrollment_computer_claimant_view") return { awaitingOwner: false, state: "approved", expiresInSeconds: 60, sas: "123 456" };
      if (command === "_worker_enrollment_confirm_computer") return { request: JSON.stringify({ claim_token: "private" }) };
      return {};
    }) };
    const session = new TestSession();
    session.finishComputerEnrollment = vi.fn(async () => { session.phase = "ready"; session.identity = { role: "device" }; });
    let statusCalls = 0;
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      if (path.endsWith("/status")) return statusCalls++ === 0 ? json({ code: "computer_enrollment_not_found" }, { status: 404 }) : json({ state: "approved", expires_in_seconds: 60 });
      if (path.endsWith("/confirm")) return json({ vault_id: vaultId, device_id: deviceId, role: "device", material: {} });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await expect(enrollment.connectComputer()).resolves.toMatchObject({ stage: "computer_waiting", computerClaimant: true, awaitingOwner: true, qrPayload: "computer-qr" });
    await expect(enrollment.computerStatus()).resolves.toMatchObject({ stage: "computer_waiting", awaitingOwner: true });
    await expect(enrollment.computerStatus()).resolves.toMatchObject({ stage: "computer_approved", verificationCode: "123 456", awaitingOwner: false });
    await expect(enrollment.confirmComputer()).resolves.toMatchObject({ stage: "computer_connected", computerClaimant: true });
    expect(session.finishComputerEnrollment).toHaveBeenCalledWith(expect.stringContaining('"role":"device"'));
    expect(core.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_finish_computer", args: expect.objectContaining({ passphrase: expect.anything() }) }));
  });

  it("keeps waiting after a transient status failure and retries the cached computer confirmation without another status request", async () => {
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") return {};
      if (command === "_worker_enrollment_pending_vault_request") return null;
      if (command === "_worker_enrollment_begin_computer_claimant") return { qr: "computer-qr" };
      if (command === "_worker_enrollment_computer_status_request") return { request: JSON.stringify({ method: "POST", path: `/v1/enrollment/computers/${invitationId}/status`, body: { claim_token: "private" } }) };
      if (command === "_worker_enrollment_computer_claimant_view") return { awaitingOwner: false, state: "approved", expiresInSeconds: 60, sas: "123 456" };
      if (command === "_worker_enrollment_confirm_computer") return { request: JSON.stringify({ claim_token: "private" }) };
      return {};
    }) };
    const session = new TestSession();
    session.finishComputerEnrollment = vi.fn()
      .mockRejectedValueOnce(new Error("checkpoint unavailable"))
      .mockImplementation(async () => { session.phase = "ready"; session.identity = { role: "device" }; });
    let statusRequests = 0;
    let confirmRequests = 0;
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      if (path.endsWith("/status")) {
        statusRequests += 1;
        if (statusRequests === 1) throw new TypeError("network down");
        return json({ state: "approved", expires_in_seconds: 60 });
      }
      if (path.endsWith("/confirm")) {
        confirmRequests += 1;
        if (confirmRequests === 1) throw new TypeError("connection lost");
        return json({ vault_id: vaultId, device_id: deviceId, role: "device", material: {} });
      }
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.connectComputer();
    await expect(enrollment.computerStatus()).resolves.toMatchObject({ stage: "computer_waiting" });
    await expect(enrollment.computerStatus()).resolves.toMatchObject({ stage: "computer_approved" });
    await expect(enrollment.confirmComputer()).resolves.toMatchObject({ stage: "computer_finishing" });
    expect(enrollment.view()).toMatchObject({ errorCode: "computer_transient" });
    await expect(enrollment.confirmComputer()).resolves.toMatchObject({ stage: "computer_finishing" });
    await expect(enrollment.confirmComputer()).resolves.toMatchObject({ stage: "computer_connected" });

    expect(statusRequests).toBe(3);
    expect(confirmRequests).toBe(2);
    expect(session.finishComputerEnrollment).toHaveBeenCalledTimes(2);
  });

  it("keeps computer enrollment retryable when a status request reaches its deadline", async () => {
    vi.useFakeTimers();
    try {
      const statusPath = `/v1/enrollment/computers/${invitationId}/status`;
      const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
        if (command === "_worker_enrollment_new") return {};
        if (command === "_worker_enrollment_pending_vault_request") return null;
        if (command === "_worker_enrollment_begin_computer_claimant") return { qr: "computer-qr" };
        if (command === "_worker_enrollment_computer_status_request") return { request: JSON.stringify({ method: "POST", path: statusPath, body: { claim_token: "private" } }) };
        if (command === "_worker_enrollment_computer_claimant_view") return { awaitingOwner: false, state: "approved", expiresInSeconds: 60, sas: "123 456" };
        return {};
      }) };
      let statusRequests = 0;
      const fetcher = vi.fn<typeof fetch>(async input => {
        const path = pathOf(input);
        if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
        if (path === "/v1/instance") return json(instanceInfo(true));
        if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
        if (path === statusPath) {
          statusRequests += 1;
          if (statusRequests === 1) return new Promise<Response>(() => undefined);
          if (statusRequests === 2) return json({ state: "approved", expires_in_seconds: 60 });
          return new Promise<Response>(() => undefined);
        }
        throw new Error(`unexpected ${path}`);
      });

      const waiting = new BrowserEnrollment(core, new TestSession(), origin, fetcher);
      await waiting.discover();
      await waiting.connectComputer();
      const stalledPoll = waiting.computerStatus();
      await vi.advanceTimersByTimeAsync(25_000);
      await expect(stalledPoll).resolves.toMatchObject({ stage: "computer_waiting", errorCode: "computer_transient" });

      const approved = new BrowserEnrollment(core, new TestSession(), origin, fetcher);
      await approved.discover();
      await approved.connectComputer();
      await expect(approved.computerStatus()).resolves.toMatchObject({ stage: "computer_approved" });
      const stalledConfirmation = approved.confirmComputer();
      await vi.advanceTimersByTimeAsync(25_000);
      await expect(stalledConfirmation).resolves.toMatchObject({ stage: "computer_approved", errorCode: "computer_transient" });
    } finally {
      vi.useRealTimers();
    }
  });

  it("starts a fresh claimant after expiry and restores the prior locked view on cancellation", async () => {
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") return {};
      if (command === "_worker_enrollment_pending_vault_request") return null;
      if (command === "_worker_enrollment_begin_computer_claimant") return { qr: "computer-qr" };
      if (command === "_worker_enrollment_computer_status_request") return { request: JSON.stringify({ method: "POST", path: `/v1/enrollment/computers/${invitationId}/status`, body: { claim_token: "private" } }) };
      if (command === "_worker_enrollment_computer_claimant_view") return { awaitingOwner: false, state: "expired", expiresInSeconds: 0 };
      return {};
    }) };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({ mode: "hosted" });
      if (path === "/hosted/v1/web/app-session") return json({ signed_in: true, csrf_token: "csrf" });
      if (path === "/hosted/v1/web/app-account") return json({ vault_id: vaultId });
      if (path.endsWith("/status")) return json({ state: "expired", expires_in_seconds: 0 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "locked" });
    await enrollment.connectComputer();
    await expect(enrollment.computerStatus()).resolves.toMatchObject({ stage: "computer_expired" });
    await expect(enrollment.connectComputer()).resolves.toMatchObject({ stage: "computer_waiting" });
    await expect(enrollment.cancelComputer()).resolves.toMatchObject({ stage: "locked" });
    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_cancel_computer_claimant", args: {} });
  });

  it("does not treat a remotely consumed claimant as locally connected", async () => {
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") return {};
      if (command === "_worker_enrollment_pending_vault_request") return null;
      if (command === "_worker_enrollment_begin_computer_claimant") return { qr: "computer-qr" };
      if (command === "_worker_enrollment_computer_status_request") return { request: JSON.stringify({ method: "POST", path: `/v1/enrollment/computers/${invitationId}/status`, body: { claim_token: "private" } }) };
      if (command === "_worker_enrollment_computer_claimant_view") return { awaitingOwner: false, state: "consumed", expiresInSeconds: 0 };
      return {};
    }) };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      if (path.endsWith("/status")) return json({ state: "consumed", expires_in_seconds: 0 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.connectComputer();
    await expect(enrollment.computerStatus()).resolves.toMatchObject({ stage: "computer_error", errorCode: "computer_remote_consumed" });
    expect(session.phase).toBe("unenrolled");
  });

  it("surfaces foreign-vault and failed owner-proof statuses as distinct terminal claimant errors", async () => {
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") return {};
      if (command === "_worker_enrollment_pending_vault_request") return null;
      if (command === "_worker_enrollment_begin_computer_claimant") return { qr: "computer-qr" };
      if (command === "_worker_enrollment_computer_status_request") return { request: JSON.stringify({ method: "POST", path: `/v1/enrollment/computers/${invitationId}/status`, body: { claim_token: "private" } }) };
      if (command === "_worker_enrollment_computer_claimant_view") throw new Error("invalid-request");
      return {};
    }) };
    const session = new TestSession();
    const foreignVault = new BrowserEnrollment(core, session, origin, async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      return json({ error: "foreign_vault" }, { status: 403 });
    });

    await foreignVault.discover();
    await foreignVault.connectComputer();
    await expect(foreignVault.computerStatus()).resolves.toMatchObject({ stage: "computer_error", errorCode: "foreign_vault" });

    const failedProof = new BrowserEnrollment(core, new TestSession(), origin, async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      return json({ state: "approved", expires_in_seconds: 60 });
    });
    await failedProof.discover();
    await failedProof.connectComputer();
    await expect(failedProof.computerStatus()).resolves.toMatchObject({ stage: "computer_error", errorCode: "computer_verification_failed" });
  });

  it.each([
    ["network TypeError", () => { throw new TypeError("network down"); }],
    ["408", () => json({ code: "timeout" }, { status: 408 })],
    ["429", () => json({ code: "rate_limited" }, { status: 429 })],
    ["503", () => json({ code: "unavailable" }, { status: 503 })],
  ])("keeps a valid approval after a transient %s during confirmation and retries the same invitation", async (_label, failure) => {
    const statusPath = `/v1/enrollment/computers/${invitationId}/status`;
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") return {};
      if (command === "_worker_enrollment_pending_vault_request") return null;
      if (command === "_worker_enrollment_begin_computer_claimant") return { qr: "computer-qr" };
      if (command === "_worker_enrollment_computer_status_request") return { request: JSON.stringify({ method: "POST", path: statusPath, body: { claim_token: "private" } }) };
      if (command === "_worker_enrollment_computer_claimant_view") return { awaitingOwner: false, state: "approved", expiresInSeconds: 60, sas: "123 456" };
      if (command === "_worker_enrollment_confirm_computer") return { request: JSON.stringify({ claim_token: "private" }) };
      return {};
    }) };
    const session = new TestSession();
    session.finishComputerEnrollment = vi.fn(async () => { session.phase = "ready"; session.identity = { role: "device" }; });
    const statusPaths: string[] = [];
    let confirmRequests = 0;
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      if (path.endsWith("/status")) {
        statusPaths.push(path);
        if (statusPaths.length === 2) return failure();
        return json({ state: "approved", expires_in_seconds: 60 });
      }
      if (path.endsWith("/confirm")) {
        confirmRequests += 1;
        return json({ vault_id: vaultId, device_id: deviceId, role: "device", material: {} });
      }
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.connectComputer();
    await expect(enrollment.computerStatus()).resolves.toMatchObject({ stage: "computer_approved", verificationCode: "123 456" });
    await expect(enrollment.confirmComputer()).resolves.toMatchObject({ stage: "computer_approved", errorCode: "computer_transient", verificationCode: "123 456" });
    expect(session.finishComputerEnrollment).not.toHaveBeenCalled();
    await expect(enrollment.confirmComputer()).resolves.toMatchObject({ stage: "computer_connected", computerClaimant: true });

    expect(statusPaths).toEqual([statusPath, statusPath, statusPath]);
    expect(confirmRequests).toBe(1);
    expect(session.finishComputerEnrollment).toHaveBeenCalledTimes(1);
  });

  it("keeps a bad-MAC approval a nontransient verification failure", async () => {
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") return {};
      if (command === "_worker_enrollment_pending_vault_request") return null;
      if (command === "_worker_enrollment_begin_computer_claimant") return { qr: "computer-qr" };
      if (command === "_worker_enrollment_computer_status_request") return { request: JSON.stringify({ method: "POST", path: `/v1/enrollment/computers/${invitationId}/status`, body: { claim_token: "private" } }) };
      if (command === "_worker_enrollment_computer_claimant_view") return { awaitingOwner: false, state: "approved", expiresInSeconds: 60, sas: "123 456" };
      if (command === "_worker_enrollment_confirm_computer") throw new CoreRejectedError("invalid-mac");
      return {};
    }) };
    const session = new TestSession();
    session.finishComputerEnrollment = vi.fn();
    const enrollment = new BrowserEnrollment(core, session, origin, async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      if (path.endsWith("/status")) return json({ state: "approved", expires_in_seconds: 60 });
      throw new Error(`unexpected ${path}`);
    });

    await enrollment.discover();
    await enrollment.connectComputer();
    await enrollment.computerStatus();
    await expect(enrollment.confirmComputer()).resolves.toMatchObject({ stage: "computer_error", errorCode: "computer_verification_failed" });
    expect(session.finishComputerEnrollment).not.toHaveBeenCalled();
  });

  it("requires reopening after a poisoned checkpoint instead of retrying activation", async () => {
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") return {};
      if (command === "_worker_enrollment_pending_vault_request") return null;
      if (command === "_worker_enrollment_begin_computer_claimant") return { qr: "computer-qr" };
      if (command === "_worker_enrollment_computer_status_request") return { request: JSON.stringify({ method: "POST", path: `/v1/enrollment/computers/${invitationId}/status`, body: { claim_token: "private" } }) };
      if (command === "_worker_enrollment_computer_claimant_view") return { awaitingOwner: false, state: "approved", expiresInSeconds: 60, sas: "123 456" };
      if (command === "_worker_enrollment_confirm_computer") return { request: JSON.stringify({ claim_token: "private" }) };
      return {};
    }) };
    const session = new TestSession();
    session.finishComputerEnrollment = vi.fn().mockRejectedValue(new CheckpointError("storage-unavailable"));
    const enrollment = new BrowserEnrollment(core, session, origin, async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      if (path.endsWith("/status")) return json({ state: "approved", expires_in_seconds: 60 });
      if (path.endsWith("/confirm")) return json({ vault_id: vaultId, device_id: deviceId, role: "device", material: {} });
      throw new Error(`unexpected ${path}`);
    });

    await enrollment.discover();
    await enrollment.connectComputer();
    await enrollment.computerStatus();
    await expect(enrollment.confirmComputer()).resolves.toMatchObject({ stage: "computer_error", errorCode: "computer_reopen_required" });
  });

  it("settles a locally stopped enrollment fetch without cancelling an invitation remotely", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    const controller = new AbortController();
    const fetcher = vi.fn<typeof fetch>(() => new Promise<Response>(() => undefined));
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher, origin, controller.signal);

    const discovery = enrollment.discover();
    controller.abort();
    await expect(discovery).resolves.toMatchObject({ stage: "error" });
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(fetcher.mock.calls[0][1]?.signal?.aborted).toBe(true);
  });

  it("pins the displayed verified claim and rejects a replacement before approval", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = lifecycleFetcher([
      { state: "claimed", expires_in_seconds: 300, claim: { device: { device_id: "phone-a" } } },
      { state: "claimed", expires_in_seconds: 299, claim: { device: { device_id: "phone-b" } } },
    ]);
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.addPhone("transfer");
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "verify_phone", verificationCode: "123 456" });
    await expect(enrollment.approve()).resolves.toMatchObject({ stage: "expired", errorCode: "phone_claim_changed" });

    expect(core.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_approve_phone_invitation" }));
    expect(fetcher.mock.calls.some(([input, init]) => pathOf(input) === `/v1/enrollment/invitations/${invitationId}/approve` && init?.method === "POST")).toBe(false);
  });

  it("never approves a claim before it has been displayed and pinned", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = lifecycleFetcher([{ state: "claimed", expires_in_seconds: 300, claim: { device: { device_id: "phone-a" } } }]);
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.addPhone("transfer");
    await expect(enrollment.approve()).resolves.toMatchObject({ stage: "error", errorCode: "enrollment-state" });
    expect(core.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_approve_phone_invitation" }));
    expect(fetcher.mock.calls.some(([input, init]) => pathOf(input) === `/v1/enrollment/invitations/${invitationId}/approve` && init?.method === "POST")).toBe(false);
  });

  it("restores community CSRF before a fresh worker sends a mutation", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "restored-csrf" });
      if (path === "/v1/instance/invites" && init?.method === "POST") return json({ invite_id: invitationId, invite_token: "invite", expires_in_seconds: 600 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "ready", owner: true });
    await enrollment.createInvite();

    expect(fetcher).toHaveBeenLastCalledWith(expect.any(URL), expect.objectContaining({
      method: "POST",
      headers: expect.objectContaining({ "X-Peppy-CSRF-Token": "restored-csrf", "Peppy-Attachment-Retention-Protocol": "1" }),
    }));
  });

  it("restores community CSRF while the local identity remains locked", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "locked";
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "restored-locked-csrf" });
      if (path === "/v1/instance/invites" && init?.method === "POST") return json({ invite_id: invitationId, invite_token: "invite", expires_in_seconds: 600 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "locked" });
    await enrollment.createInvite();

    expect(fetcher).toHaveBeenLastCalledWith(expect.any(URL), expect.objectContaining({
      method: "POST",
      headers: expect.objectContaining({ "X-Peppy-CSRF-Token": "restored-locked-csrf" }),
    }));
  });

  it("does not clear a completed vault request after importing its identity", async () => {
    const core = {
      invoke: vi.fn(async ({ command }: { command: string }) => {
        if (command === "_worker_enrollment_new") return {};
        if (command === "_worker_enrollment_create_vault") return { request: JSON.stringify({ request_id: "request" }) };
        return {};
      }),
    };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async (input) => {
      const path = pathOf(input);
      if (path === "/v1/instance/vaults") return json({ vault_id: vaultId, device_id: deviceId, role: "owner", session: {} });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.createVault("taylor", { adminPassword: "password-password", passphrase: "secret" })).resolves.toMatchObject({ stage: "ready" });
    expect(core.invoke).not.toHaveBeenCalledWith({ command: "_worker_enrollment_clear_vault_request", args: {} });
  });

  it("clears a rejected vault request but retains transient submission material", async () => {
    const core = {
      invoke: vi.fn(async ({ command }: { command: string }) => {
        if (command === "_worker_enrollment_parse_vault_invite_link") return { origin, inviteToken: "invite" };
        if (command === "_worker_enrollment_begin_vault_request") return { request: JSON.stringify({ request_id: "request" }) };
        return {};
      }),
    };
    const session = new TestSession();
    const rejected = new BrowserEnrollment(core, session, origin, async () => json({ code: "invite_invalid" }, { status: 400 }));
    await rejected.beginVaultRequest("https://peppy.test/#invite=invite", "Taylor");
    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_clear_vault_request", args: {} });

    core.invoke.mockClear();
    const unavailable = new BrowserEnrollment(core, session, origin, async () => new Response("temporary", { status: 503 }));
    await unavailable.beginVaultRequest("https://peppy.test/#invite=invite", "Taylor");
    expect(core.invoke).not.toHaveBeenCalledWith({ command: "_worker_enrollment_clear_vault_request", args: {} });
  });

  it("keeps an approved request available for a corrected username", async () => {
    const core = {
      invoke: vi.fn(async ({ command }: { command: string }) => {
        if (command === "_worker_enrollment_create_vault") return { request: JSON.stringify({ request_id: "request" }) };
        return {};
      }),
    };
    const session = new TestSession();
    const enrollment = new BrowserEnrollment(core, session, origin, async () => json({ code: "username_taken" }, { status: 409 }));

    await expect(enrollment.createVault("taken", { adminPassword: "password-password", passphrase: "secret" })).resolves.toMatchObject({ stage: "invite_approved", errorCode: "username_taken" });
    expect(core.invoke).toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_create_vault", args: expect.objectContaining({ username: "taken" }) }));
  });
  it("allows an explicitly open fresh claim without a setup token", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async (input) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(false, "community", false));
      if (path === "/v1/instance/claim") return json({ vault_id: vaultId, device_id: deviceId, role: "owner", session: { csrf_token: "csrf" } });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "setup", setupCodeRequired: false });
    await expect(enrollment.createOwner({ adminPassword: "password-password", passphrase: "secret" })).resolves.toMatchObject({ stage: "ready", owner: true });
    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_create_owner", args: { adminPassword: "password-password", passphrase: "secret", username: "" } });
  });

  it("retries an open claim after a transient error without adding a setup token", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    let claimAttempts = 0;
    const claimBodies: string[] = [];
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(false, "community", false));
      if (path === "/v1/instance/claim") {
        claimBodies.push(String(init?.body));
        claimAttempts += 1;
        return claimAttempts === 1
          ? new Response("temporarily unavailable", { status: 503 })
          : json({ vault_id: vaultId, device_id: deviceId, role: "owner", session: { csrf_token: "csrf" } });
      }
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await expect(enrollment.createOwner({ adminPassword: "password-password", passphrase: "secret" })).resolves.toMatchObject({ stage: "error" });
    await expect(enrollment.createOwner({ adminPassword: "password-password", passphrase: "secret" })).resolves.toMatchObject({ stage: "ready", owner: true });
    expect(claimBodies).toEqual([JSON.stringify({ operation_id: vaultId }), JSON.stringify({ operation_id: vaultId })]);
    expect(core.invoke.mock.calls.filter(([request]) => request.command === "_worker_enrollment_create_owner")).toHaveLength(2);
  });

  it("reports verified gateway presence only after the private worker knows the roster", async () => {
    let hasGateway: boolean | undefined;
    const core = { invoke: vi.fn(async ({ command }: { command: string }): Promise<unknown> => {
      if (command === "_worker_enrollment_new") return {};
      if (command === "_worker_enrollment_create_owner") return { request: JSON.stringify({ operation_id: vaultId }) };
      if (command === "_worker_enrollment_pending_vault_request") return null;
      if (command === "_worker_enrollment_gateway_presence") {
        return hasGateway === undefined ? {} : { hasGateway };
      }
      return {};
    }) };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(false));
      if (path === "/v1/instance/claim") return json({ vault_id: vaultId, device_id: deviceId, role: "owner", session: {} });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await expect(enrollment.createOwner({ setupToken: "setup", adminPassword: "password-password", passphrase: "secret" })).resolves.not.toHaveProperty("hasGateway");
    await expect(enrollment.status()).resolves.not.toHaveProperty("hasGateway");

    hasGateway = false;
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "ready", hasGateway: false });
    hasGateway = true;
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "ready", hasGateway: true });
    expect(fetcher.mock.calls.filter(([input]) => pathOf(input) === "/v1/enrollment/invitations")).toHaveLength(0);
  });

  it("keeps locked and non-owner gateway presence reads non-mutating", async () => {
    const lockedCore = { invoke: vi.fn(async () => ({ hasGateway: true })) };
    const lockedSession = new TestSession();
    lockedSession.phase = "locked";
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      throw new Error(`unexpected ${path}`);
    });
    const locked = new BrowserEnrollment(lockedCore, lockedSession, origin, fetcher);
    await expect(locked.discover()).resolves.toMatchObject({ stage: "locked" });
    expect(lockedCore.invoke).not.toHaveBeenCalledWith({ command: "_worker_enrollment_gateway_presence", args: {} });

    const nonOwnerCore = { invoke: vi.fn(async ({ command }: { command: string }) => command === "_worker_enrollment_gateway_presence" ? { hasGateway: true } : {}) };
    const nonOwnerSession = new TestSession();
    nonOwnerSession.phase = "ready";
    nonOwnerSession.identity = { role: "device" };
    const nonOwner = new BrowserEnrollment(nonOwnerCore, nonOwnerSession, origin, fetcher);
    await expect(nonOwner.discover()).resolves.toMatchObject({ stage: "ready", owner: false, hasGateway: true });
    await expect(nonOwner.addPhone("transfer")).resolves.toMatchObject({ stage: "error", errorCode: "enrollment-state" });
    expect(fetcher.mock.calls.some(([input]) => pathOf(input) === "/v1/enrollment/invitations")).toBe(false);
  });

  it("rejects malformed discovery instead of treating it as an open server", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async (input) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json({ mode: "community", setup_required: false });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "error", errorCode: "enrollment-response" });
    expect(enrollment.view()).not.toHaveProperty("setupCodeRequired");
  });

  it("surfaces only known JSON claim error codes", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async (input) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(false));
      if (path === "/v1/instance/claim") return json({ code: "invalid_setup_token" }, { status: 401 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await expect(enrollment.createOwner({ setupToken: "wrong", adminPassword: "password-password", passphrase: "secret" })).resolves.toMatchObject({ stage: "error", errorCode: "invalid_setup_token" });
    expect(enrollment.view()).not.toHaveProperty("setupCodeRequired");
  });

  it("keeps unrecognized claim failures generic", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async (input) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(false));
      if (path === "/v1/instance/claim") return new Response("unexpected server detail", { status: 401 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await expect(enrollment.createOwner({ setupToken: "wrong", adminPassword: "password-password", passphrase: "secret" })).resolves.toMatchObject({ stage: "error", errorCode: "http-401" });
  });

  it("completes the self-hosted owner and phone contract without trusting server QR material", async () => {
    const statuses = [
      { state: "claimed", expires_in_seconds: 290, claim: {}, transcript: {}, encrypted_key_package: null, transfer_nonce: null, profile: null },
      { state: "claimed", expires_in_seconds: 285, claim: {}, transcript: {}, encrypted_key_package: null, transfer_nonce: null, profile: null },
      { state: "approved", expires_in_seconds: 280, claim: null, transcript: {}, encrypted_key_package: "cipher", transfer_nonce: "nonce", profile: null },
      { state: "consumed", expires_in_seconds: 275, claim: null, transcript: {}, encrypted_key_package: "cipher", transfer_nonce: "nonce", profile: null },
    ];
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_create_owner") return { request: JSON.stringify({ operation_id: vaultId, setup_token: "opaque" }) };
      if (command === "_worker_enrollment_create_phone_invitation") return { request: JSON.stringify({ method: "transfer", transfer_public_key: "key", invitation_token_digest: "digest" }) };
      if (command === "_worker_enrollment_get_phone_qr") return { qr: "local-secret-qr" };
      if (command === "_worker_enrollment_phone_status") return { invitationId, sas: "123 456", claimDigest: "claim-a" };
      if (command === "_worker_enrollment_approve_phone_invitation") return { request: JSON.stringify({ transcript_hash: "hash", encrypted_key_package: "cipher", transfer_nonce: "nonce" }) };
      if (command === "_worker_enrollment_pending_vault_request") return null;
      return {};
    }) };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({ code: "not_found" }, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(false));
      if (path === "/v1/instance/claim") return json({ vault_id: vaultId, device_id: deviceId, replayed: false, session: { csrf_token: "claim-csrf", expires_in_seconds: 43_200 } });
      if (path === "/v1/enrollment/invitations" && init?.method === "POST") return json({ invitation_id: invitationId, expires_in_seconds: 300 });
      if (path.endsWith("/approve")) return json({});
      if (path === `/v1/enrollment/invitations/${invitationId}`) return json(statuses.shift());
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ mode: "community", stage: "setup" });
    await expect(enrollment.createOwner({ setupToken: "setup", adminPassword: "password-password", passphrase: "secret" })).resolves.toMatchObject({ stage: "ready", owner: true });
    await expect(enrollment.addPhone("transfer")).resolves.toMatchObject({ stage: "waiting_phone", qrPayload: "local-secret-qr", expiresInSeconds: 300 });
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "verify_phone", verificationCode: "123 456" });
    await expect(enrollment.approve()).resolves.toMatchObject({ stage: "phone_approved" });
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "phone_approved" });
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "phone_connected" });

    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_get_phone_qr", args: {} });
    expect(session.finishEnrollment).toHaveBeenCalledWith("_worker_enrollment_finish_owner", expect.stringContaining('"session"'), "secret");
    expect(core.invoke).toHaveBeenCalledWith({
      command: "_worker_enrollment_approve_phone_invitation",
      args: expect.objectContaining({ statusJson: expect.any(String) }),
    });
    expect(core.invoke).not.toHaveBeenCalledWith(expect.objectContaining({
      command: "_worker_enrollment_approve_phone_invitation",
      args: expect.objectContaining({ passphrase: expect.anything() }),
    }));
    const invitationCall = fetcher.mock.calls.find(([input, init]) => pathOf(input) === "/v1/enrollment/invitations" && init?.method === "POST");
    expect(invitationCall?.[1]).toMatchObject({ headers: expect.objectContaining({ Authorization: "Bearer device-token", "X-Peppy-CSRF-Token": "claim-csrf" }) });
  });

  it("does not seal or approve while cancellation is waiting to delete the invitation", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let releaseStatus!: () => void;
    const statusGate = new Promise<void>(resolve => { releaseStatus = resolve; });
    const fetcher = lifecycleFetcher();
    fetcher.mockImplementation(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "csrf" });
      if (path === "/v1/enrollment/invitations" && init?.method === "POST") return json({ invitation_id: invitationId, expires_in_seconds: 300 });
      if (path === `/v1/enrollment/invitations/${invitationId}` && init?.method === "DELETE") return new Response(null, { status: 204 });
      if (path === `/v1/enrollment/invitations/${invitationId}`) {
        await statusGate;
        return json({ state: "claimed", expires_in_seconds: 300 });
      }
      if (path.endsWith("/approve")) return json({});
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    const approval = enrollment.approve();
    const cancellation = enrollment.cancel();
    releaseStatus();
    await approval;
    await cancellation;

    expect(core.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_approve_phone_invitation" }));
    expect(fetcher.mock.calls.some(([input]) => pathOf(input).endsWith("/approve"))).toBe(false);
  });

  it("does not replace a new invitation view with an old approval error", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let rejectStatus!: (error: Error) => void;
    const statusGate = new Promise<void>((_resolve, reject) => { rejectStatus = reject; });
    let invitations = 0;
    const fetcher = lifecycleFetcher();
    fetcher.mockImplementation(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "csrf" });
      if (path === "/v1/enrollment/invitations" && init?.method === "POST") {
        invitations += 1;
        return json({ invitation_id: invitations === 1 ? invitationId : replacementInvitationId, expires_in_seconds: 300 });
      }
      if (path === `/v1/enrollment/invitations/${invitationId}` && init?.method === "DELETE") return new Response(null, { status: 204 });
      if (path === `/v1/enrollment/invitations/${invitationId}`) return statusGate.then(() => json({}));
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    const approval = enrollment.approve();
    const cancellation = enrollment.cancel();
    rejectStatus(new Error("old-status-failed"));
    await expect(cancellation).rejects.toThrow("old-status-failed");
    await enrollment.addPhone("transfer");
    await approval;

    expect(enrollment.view()).toMatchObject({ stage: "waiting_phone", qrPayload: "local-secret-qr" });
    expect(enrollment.view()).not.toHaveProperty("errorCode");
  });

  it("retains phone approval after a premature invitation expiry", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = lifecycleFetcher([
      { state: "claimed", expires_in_seconds: 300 },
      { state: "claimed", expires_in_seconds: 300 },
      { state: "expired", expires_in_seconds: 0 },
    ]);
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    await enrollment.status();
    await enrollment.approve();
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "phone_approved" });
    await expect(enrollment.addPhone("transfer")).resolves.toMatchObject({ stage: "phone_approved" });
    expect(fetcher.mock.calls.filter(([input, init]) => pathOf(input) === "/v1/enrollment/invitations" && init?.method === "POST")).toHaveLength(1);
  });

  it("does not regress an approved invitation to a waiting QR state", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const enrollment = new BrowserEnrollment(core, session, origin, lifecycleFetcher([
      { state: "claimed", expires_in_seconds: 300 },
      { state: "claimed", expires_in_seconds: 300 },
      { state: "waiting", expires_in_seconds: 299 },
    ]));

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    await enrollment.status();
    await enrollment.approve();
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "phone_approved" });
    expect(enrollment.view()).toMatchObject({ qrPayload: undefined });
  });

  it("retains approved state after a transient status failure", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const responses = [
      json({ state: "claimed", expires_in_seconds: 300 }),
      json({ state: "claimed", expires_in_seconds: 300 }),
      new Response("temporary", { status: 503 }),
      json({ state: "expired", expires_in_seconds: 0 }),
    ];
    const fetcher = lifecycleFetcher();
    fetcher.mockImplementation(async (input, init) => {
      const path = pathOf(input);
      if (path === `/v1/enrollment/invitations/${invitationId}` && init?.method === "GET") return responses.shift()!;
      if (path.endsWith("/approve")) return json({});
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "csrf" });
      if (path === "/v1/enrollment/invitations" && init?.method === "POST") return json({ invitation_id: invitationId, expires_in_seconds: 300 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    await enrollment.status();
    await enrollment.approve();
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "phone_approved" });
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "phone_approved" });
  });

  it("does not resurrect an invitation created after cancellation", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let releaseCreate!: () => void;
    const createGate = new Promise<void>(resolve => { releaseCreate = resolve; });
    let signalCreate!: () => void;
    const createStarted = new Promise<void>(resolve => { signalCreate = resolve; });
    const fetcher = lifecycleFetcher();
    fetcher.mockImplementation(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "csrf" });
      if (path === "/v1/enrollment/invitations" && init?.method === "POST") {
        signalCreate();
        await createGate;
        return json({ invitation_id: invitationId, expires_in_seconds: 300 });
      }
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    const creating = enrollment.addPhone("transfer");
    await createStarted;
    await enrollment.cancel();
    releaseCreate();
    await creating;

    expect(enrollment.view()).toMatchObject({ stage: "ready" });
    expect(enrollment.view()).not.toHaveProperty("qrPayload");
    expect(core.invoke).not.toHaveBeenCalledWith({ command: "_worker_enrollment_get_phone_qr", args: {} });
    await expect(enrollment.addPhone("transfer")).resolves.toMatchObject({ stage: "waiting_phone", qrPayload: "local-secret-qr" });
  });

  it("rejects a claimed invitation during explicit cancellation", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = lifecycleFetcher([{ state: "claimed", expires_in_seconds: 300 }]);
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    await enrollment.cancel();

    expect(enrollment.view()).toMatchObject({ stage: "ready" });
    expect(fetcher.mock.calls.some(([input, init]) => pathOf(input) === `/v1/enrollment/invitations/${invitationId}` && init?.method === "DELETE")).toBe(true);
  });

  it("returns verification without deleting a claimed invitation during waiting-only cancellation", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = lifecycleFetcher([{ state: "claimed", expires_in_seconds: 300 }]);
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    await expect(enrollment.cancel({ waitingOnly: true })).resolves.toMatchObject({ stage: "verify_phone", verificationCode: "123 456" });
    expect(fetcher.mock.calls.some(([input, init]) => pathOf(input) === `/v1/enrollment/invitations/${invitationId}` && init?.method === "DELETE")).toBe(false);
  });

  it("rejects cancellation when its invitation refresh fails", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = lifecycleFetcher();
    fetcher.mockImplementation(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "csrf" });
      if (path === "/v1/enrollment/invitations" && init?.method === "POST") return json({ invitation_id: invitationId, expires_in_seconds: 300 });
      if (path === `/v1/enrollment/invitations/${invitationId}` && init?.method === "GET") return new Response("temporary", { status: 503 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    await expect(enrollment.cancel()).rejects.toMatchObject({ message: "http-503" });
    expect(fetcher.mock.calls.some(([input, init]) => pathOf(input) === `/v1/enrollment/invitations/${invitationId}` && init?.method === "DELETE")).toBe(false);
    expect(enrollment.view()).toMatchObject({ stage: "waiting_phone", qrPayload: "local-secret-qr" });
  });

  it("reports a confirmed phone as connected", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const enrollment = new BrowserEnrollment(core, session, origin, lifecycleFetcher([{ state: "confirmed", expires_in_seconds: 0 }]));

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "phone_connected" });
  });

  it("does not recreate an invitation while its cancellation is pending", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    let releaseDelete!: () => void;
    const deleteGate = new Promise<void>(resolve => { releaseDelete = resolve; });
    let signalDelete!: () => void;
    const deleteStarted = new Promise<void>(resolve => { signalDelete = resolve; });
    const fetcher = lifecycleFetcher();
    fetcher.mockImplementation(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "csrf" });
      if (path === "/v1/enrollment/invitations" && init?.method === "POST") return json({ invitation_id: invitationId, expires_in_seconds: 300 });
      if (path === `/v1/enrollment/invitations/${invitationId}` && init?.method === "GET") return json({ state: "waiting", expires_in_seconds: 300 });
      if (path === `/v1/enrollment/invitations/${invitationId}` && init?.method === "DELETE") {
        signalDelete();
        await deleteGate;
        return new Response(null, { status: 204 });
      }
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    const cancellation = enrollment.cancel();
    await deleteStarted;
    await expect(enrollment.addPhone("transfer")).resolves.toMatchObject({ stage: "waiting_phone", qrPayload: "local-secret-qr" });
    releaseDelete();
    await cancellation;

    expect(enrollment.view()).toMatchObject({ stage: "ready" });
    expect(fetcher.mock.calls.filter(([input, init]) => pathOf(input) === "/v1/enrollment/invitations" && init?.method === "POST")).toHaveLength(1);
  });

  it("reinitializes an owner invitation client after first-owner activation clears the fresh Rust client", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.finishEnrollment.mockImplementationOnce(async () => { core.clearAfterFinish(); session.phase = "ready"; session.identity = { role: "owner" }; });
    const fetcher = lifecycleFetcher();
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.createOwner({ setupToken: "setup", adminPassword: "password-password", passphrase: "secret" });
    await expect(enrollment.addPhone("transfer")).resolves.toMatchObject({ stage: "waiting_phone", qrPayload: "local-secret-qr" });

    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_new_owner_from_identity", args: { deviceName: "Peppy Browser" } });
    expect(fetcher.mock.calls.filter(([input, init]) => pathOf(input) === "/v1/enrollment/invitations" && init?.method === "POST")).toHaveLength(1);
  });

  it("reinitializes an owner invitation client after manual owner activation", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.finishEnrollment.mockImplementationOnce(async () => { core.clearAfterFinish(); session.phase = "ready"; session.identity = { role: "owner" }; });
    const fetcher = lifecycleFetcher([{ claimed: true }]);
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.connectSharedSecret("secret");
    await expect(enrollment.addPhone("transfer")).resolves.toMatchObject({ stage: "waiting_phone" });

    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_new_owner_from_identity", args: { deviceName: "Peppy Browser" } });
  });

  it.each(["cancelled", "expired"] as const)("creates a fresh owner invitation client after a %s invitation", async terminal => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = lifecycleFetcher(terminal === "expired" ? [{ state: "expired", expires_in_seconds: 0 }] : []);
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await enrollment.addPhone("transfer");
    if (terminal === "cancelled") await enrollment.cancel();
    else await enrollment.status();
    await expect(enrollment.addPhone("transfer")).resolves.toMatchObject({ stage: "waiting_phone" });

    expect(core.invoke.mock.calls.filter(([request]) => request.command === "_worker_enrollment_new_owner_from_identity")).toHaveLength(2);
    expect(fetcher.mock.calls.filter(([input, init]) => pathOf(input) === "/v1/enrollment/invitations" && init?.method === "POST")).toHaveLength(2);
  });

  it("coalesces concurrent Add phone requests and rejects non-owners before Rust or HTTP", async () => {
    const ownerCore = new LifecycleCore();
    const ownerSession = new TestSession();
    ownerSession.phase = "ready";
    ownerSession.identity = { role: "owner" };
    let releaseInvitation!: () => void;
    const invitationGate = new Promise<void>(resolve => { releaseInvitation = resolve; });
    const ownerFetcher = lifecycleFetcher();
    ownerFetcher.mockImplementation(async (input, init) => {
      if (pathOf(input) === "/v1/enrollment/invitations" && init?.method === "POST") {
        await invitationGate;
        return json({ invitation_id: invitationId, expires_in_seconds: 300 });
      }
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      throw new Error(`unexpected ${path}`);
    });
    const owner = new BrowserEnrollment(ownerCore, ownerSession, origin, ownerFetcher);
    await owner.discover();
    const first = owner.addPhone("transfer");
    const second = owner.addPhone("transfer");
    releaseInvitation();
    await Promise.all([first, second]);
    expect(ownerFetcher.mock.calls.filter(([input, init]) => pathOf(input) === "/v1/enrollment/invitations" && init?.method === "POST")).toHaveLength(1);

    const deviceCore = new LifecycleCore();
    const deviceSession = new TestSession();
    deviceSession.phase = "ready";
    deviceSession.identity = { role: "device" };
    const deviceFetcher = lifecycleFetcher();
    const device = new BrowserEnrollment(deviceCore, deviceSession, origin, deviceFetcher);
    await device.discover();
    await expect(device.addPhone("transfer")).resolves.toMatchObject({ stage: "error", errorCode: "enrollment-state" });
    expect(deviceCore.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_create_phone_invitation" }));
    expect(deviceFetcher.mock.calls.some(([input]) => pathOf(input) === "/v1/enrollment/invitations")).toBe(false);
  });

  it("keeps community enrollment HTTP on the app-origin proxy while preserving the configured API identity", async () => {
    const logicalOrigin = "https://api.peppy.test";
    const fetchBase = "https://app.peppy.test";
    const requestedUrls: string[] = [];
    const core = { invoke: vi.fn(async ({ command }: { command: string }) =>
      command === "_worker_enrollment_create_owner" ? { request: JSON.stringify({ operation_id: vaultId }) }
        : command === "_worker_enrollment_pending_vault_request" ? null : {}) };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async input => {
      const url = new URL(String(input));
      requestedUrls.push(url.href);
      if (url.pathname === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (url.pathname === "/v1/instance") return json(instanceInfo(false));
      if (url.pathname === "/v1/instance/claim") return json({ vault_id: vaultId, device_id: deviceId, replayed: false, session: { csrf_token: "csrf", expires_in_seconds: 43_200 } });
      throw new Error(`unexpected ${url.pathname}`);
    });
    const enrollment = new BrowserEnrollment(core, session, logicalOrigin, fetcher, fetchBase);

    await enrollment.discover();
    await enrollment.createOwner({ setupToken: "setup", adminPassword: "password-password", passphrase: "secret" });

    expect(requestedUrls).toEqual([
      `${fetchBase}/hosted/v1/enrollment/config`,
      `${fetchBase}/v1/instance`,
      `${fetchBase}/v1/instance/claim`,
    ]);
    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_new", args: { origin: logicalOrigin, deviceName: "Peppy Browser" } });
  });

  it("initializes a fresh Rust client for a claimed server and derives the completed role from verified session metadata", async () => {
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_manual_challenge") return { request: JSON.stringify({ device: { device_id: deviceId }, vault_id: null, credential_digest: "digest" }) };
      if (command === "_worker_enrollment_complete_manual_challenge") return { request: JSON.stringify({ admission_signature: "proof", device_signature: "proof", credential_digest: "digest" }) };
      if (command === "_worker_enrollment_pending_vault_request") return null;
      return {};
    }) };
    const session = new TestSession();
    session.finishEnrollment.mockImplementationOnce(async () => { session.phase = "ready"; session.identity = { role: "device" }; });
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ code: "invalid_session" }, { status: 401 });
      if (path === "/v1/enrollment/challenges") return json({ enrollment_id: challengeId, origin, vault_id: vaultId, profile: {}, fingerprint: "a".repeat(64), key_epoch: 1, device: {}, requested_role: "device", nonce: "nonce", credential_digest: "digest", expires_in_seconds: 300 });
      return json({ vault_id: vaultId, device_id: deviceId, role: "device", material: { profile: {}, check_header: "header", fingerprint: "a".repeat(64), key_epoch: 1, admission_public_key: "key" } });
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "signin" });
    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_new", args: { origin, deviceName: "Peppy Browser" } });
    await expect(enrollment.connectSharedSecret("secret")).resolves.toEqual(expect.objectContaining({ stage: "ready", owner: false }));
    expect(enrollment.view()).not.toHaveProperty("hasGateway");
  });

  it("prepares a hosted owner without first creating a generic enrollment client", async () => {
    let enrollmentClient: "none" | "generic" | "hosted" = "none";
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") {
        enrollmentClient = "generic";
        return {};
      }
      if (command === "_worker_enrollment_prepare_hosted_owner") {
        if (enrollmentClient !== "none") throw new Error("generic-client-conflict");
        enrollmentClient = "hosted";
        return { request: JSON.stringify({ operation_id: "operation" }) };
      }
      if (command === "_worker_enrollment_accept_hosted_grant") return { request: JSON.stringify({ operation_id: "operation" }) };
      return {};
    }) };
    const session = new TestSession();
    session.finishEnrollment.mockImplementationOnce(async () => { session.phase = "ready"; session.identity = { role: "owner" }; });
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({ mode: "hosted" });
      if (path === "/hosted/v1/web/app-session") return json({ signed_in: true, csrf_token: "csrf" });
      if (path === "/hosted/v1/web/app-account") return json({ account_id: "account", classification: "eligible" });
      if (path === "/hosted/v1/web/provisioning") return json({ grant: "grant" });
      if (path === "/hosted/v1/web/provisioning/complete") return json({ vault_id: vaultId, device_id: deviceId, role: "owner", material: {} });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ mode: "hosted", stage: "setup" });
    await expect(enrollment.createOwner({ passphrase: "vault-secret" })).resolves.toMatchObject({ stage: "ready", owner: true });
    expect(enrollmentClient).toBe("hosted");
    expect(core.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_new" }));
  });

  it("initializes a generic client before manually admitting into an existing hosted vault", async () => {
    let enrollmentClient = false;
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_new") {
        enrollmentClient = true;
        return {};
      }
      if (command === "_worker_enrollment_manual_challenge") {
        if (!enrollmentClient) throw new Error("missing-generic-client");
        return { request: JSON.stringify({ credential_digest: "digest" }) };
      }
      if (command === "_worker_enrollment_complete_manual_challenge") return { request: JSON.stringify({ proof: "proof" }) };
      return {};
    }) };
    const session = new TestSession();
    session.finishEnrollment.mockImplementationOnce(async () => { session.phase = "ready"; session.identity = { role: "device" }; });
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({ mode: "hosted" });
      if (path === "/hosted/v1/web/app-session") return json({ signed_in: true, csrf_token: "csrf" });
      if (path === "/hosted/v1/web/app-account") return json({ vault_id: vaultId });
      if (path === "/v1/enrollment/challenges") return json({ enrollment_id: challengeId });
      if (path.endsWith(`/challenges/${challengeId}/complete`)) return json({ vault_id: vaultId, device_id: deviceId, role: "device", material: {} });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ mode: "hosted", stage: "locked" });
    await expect(enrollment.connectSharedSecret("vault-secret")).resolves.toMatchObject({ stage: "ready", owner: false });
    expect(enrollmentClient).toBe(true);
    expect(core.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_new", args: { origin, deviceName: "Peppy Browser" } });
  });

  it("restores community CSRF for an unenrolled browser on /manage before an invite mutation", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "fresh-restored-csrf" });
      if (path === "/v1/instance/invites" && init?.method === "POST") return json({ invite_id: invitationId, invite_token: "invite", expires_in_seconds: 600 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "signin" });
    await enrollment.createInvite();

    expect(fetcher).toHaveBeenLastCalledWith(expect.any(URL), expect.objectContaining({
      method: "POST",
      headers: expect.objectContaining({ "X-Peppy-CSRF-Token": "fresh-restored-csrf" }),
    }));
  });

  it("clears transient CSRF without a header when a fresh browser has no community session cookie", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async (input, init) => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      if (path === "/v1/instance/session" && init?.method === "GET") return json({ code: "invalid_session" }, { status: 401 });
      if (path === "/v1/instance/invites" && init?.method === "POST") return json({ invite_id: invitationId, invite_token: "invite", expires_in_seconds: 600 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "signin" });
    await enrollment.createInvite();

    const headers = fetcher.mock.calls.at(-1)?.[1]?.headers as Record<string, string>;
    expect(headers).not.toHaveProperty("X-Peppy-CSRF-Token");
  });

  it("reuses an unlocked owner and unlocks a locked local identity without starting new-device admission", async () => {
    const readyCore = { invoke: vi.fn(async () => ({})) };
    const readySession = new TestSession();
    readySession.phase = "ready";
    readySession.identity = { role: "owner" };
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance/session") return json({ code: "invalid_session" }, { status: 401 });
      return json(instanceInfo(true));
    });
    const ready = new BrowserEnrollment(readyCore, readySession, origin, fetcher);

    await expect(ready.discover()).resolves.toEqual(expect.objectContaining({ stage: "ready", owner: true }));
    expect(readyCore.invoke).toHaveBeenCalledWith({ command: "_worker_enrollment_new_owner_from_identity", args: { deviceName: "Peppy Browser" } });
    expect(readyCore.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_new" }));

    const lockedCore = { invoke: vi.fn(async () => ({})) };
    const lockedSession = new TestSession();
    lockedSession.phase = "locked";
    const locked = new BrowserEnrollment(lockedCore, lockedSession, origin, fetcher);
    await expect(locked.discover()).resolves.toMatchObject({ stage: "locked" });
    await expect(locked.connectSharedSecret("secret")).resolves.toMatchObject({ stage: "ready", owner: true });
    expect(lockedSession.unlock).toHaveBeenCalledWith("secret");
    expect(lockedCore.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_manual_challenge" }));
    expect(lockedCore.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_new" }));
  });

  it("does not finish or fabricate ready state when Rust rejects the manual proof", async () => {
    const core = { invoke: vi.fn(async ({ command }: { command: string }) => {
      if (command === "_worker_enrollment_manual_challenge") return { request: "{}" };
      if (command === "_worker_enrollment_complete_manual_challenge") throw new Error("invalid-request");
      return {};
    }) };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
      if (path === "/v1/instance") return json(instanceInfo(true));
      return json({ enrollment_id: challengeId });
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await expect(enrollment.connectSharedSecret("wrong")).resolves.toMatchObject({ stage: "error", errorCode: "invalid-request" });
    expect(session.finishEnrollment).not.toHaveBeenCalled();
  });

  it("uses the anonymous app session before the protected account endpoint for an unenrolled hosted browser", async () => {
    const core = { invoke: vi.fn(async () => ({})) };
    const session = new TestSession();
    const requestedPaths: string[] = [];
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      requestedPaths.push(path);
      if (path === "/hosted/v1/enrollment/config") return json(instanceInfo(true, "hosted"));
      if (path === "/hosted/v1/web/app-session") return json({ signed_in: false });
      if (path === "/hosted/v1/web/app-account") return json({ error: "unauthenticated" }, { status: 401 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ mode: "hosted", stage: "signin" });

    expect(requestedPaths).toEqual(["/hosted/v1/enrollment/config", "/hosted/v1/web/app-session"]);
    expect(core.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_new" }));
  });

  it.each([
    [{ classification: "eligible" }, "setup"],
    [{ classification: "existing", vault_id: vaultId }, "locked"],
  ] as const)("classifies signed-in hosted account %o as %s", async (account, stage) => {
    const core = { invoke: vi.fn(async () => ({})) };
    const session = new TestSession();
    const requestedPaths: string[] = [];
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      requestedPaths.push(path);
      if (path === "/hosted/v1/enrollment/config") return json(instanceInfo(true, "hosted"));
      if (path === "/hosted/v1/web/app-session") return json({ signed_in: true, csrf_token: "restored-csrf" });
      if (path === "/hosted/v1/web/app-account") return json(account);
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ mode: "hosted", stage });
    expect(requestedPaths).toEqual(["/hosted/v1/enrollment/config", "/hosted/v1/web/app-session", "/hosted/v1/web/app-account"]);
  });

  it.each([
    { signed_in: "true", csrf_token: "csrf" },
    { signed_in: true },
    { signed_in: true, csrf_token: "" },
    { signed_in: true, csrf_token: "x".repeat(4097) },
  ])("fails closed for malformed hosted app sessions", async appSession => {
    const core = { invoke: vi.fn(async () => ({})) };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json(instanceInfo(true, "hosted"));
      if (path === "/hosted/v1/web/app-session") return json(appSession);
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ mode: "hosted", stage: "error", errorCode: "enrollment-response" });
    expect(fetcher.mock.calls.some(([input]) => pathOf(input) === "/hosted/v1/web/app-account")).toBe(false);
  });

  it.each(["ready", "locked"] as const)("restores hosted CSRF for an already %s browser without requesting the account", async phase => {
    const core = { invoke: vi.fn(async () => ({})) };
    const session = new TestSession();
    session.phase = phase;
    session.identity = phase === "ready" ? { role: "owner" } : undefined;
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json(instanceInfo(true, "hosted"));
      if (path === "/hosted/v1/web/app-session") return json({ signed_in: true, csrf_token: "restored-csrf" });
      if (path.includes("/revoke")) return new Response(null, { status: 204 });
      if (path === "/v1/instance/management") return json({ vault_id: vaultId, devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher, origin, undefined, "hosted");

    await expect(enrollment.discover()).resolves.toMatchObject({ mode: "hosted", stage: phase });
    await enrollment.revokeDevice(deviceId);

    expect(fetcher.mock.calls.some(([input]) => pathOf(input) === "/hosted/v1/web/app-account")).toBe(false);
    expect(fetcher.mock.calls.find(([input]) => pathOf(input).includes("/revoke"))?.[1]).toMatchObject({ headers: { "X-Peppy-CSRF": "restored-csrf" } });
    expect(session.phase).toBe(phase);
  });

  it("clears restored CSRF when a hosted browser is signed out", async () => {
    const core = { invoke: vi.fn(async () => ({})) };
    const session = new TestSession();
    const appSessions = [{ signed_in: true, csrf_token: "restored-csrf" }, { signed_in: false }];
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json(instanceInfo(true, "hosted"));
      if (path === "/hosted/v1/web/app-session") return json(appSessions.shift());
      if (path === "/hosted/v1/web/app-account") return json({ classification: "existing", vault_id: vaultId });
      if (path.includes("/revoke")) return new Response(null, { status: 204 });
      if (path === "/v1/instance/management") return json({ vault_id: vaultId, devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.discover();
    await expect(enrollment.discover()).resolves.toMatchObject({ stage: "signin" });
    await enrollment.revokeDevice(deviceId);

    expect(fetcher.mock.calls.find(([input]) => pathOf(input).includes("/revoke"))?.[1]?.headers).toEqual({ "Peppy-Attachment-Retention-Protocol": "1" });
  });

  it("returns hosted signin when the account session expires before the protected account request", async () => {
    const core = { invoke: vi.fn(async () => ({})) };
    const session = new TestSession();
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json(instanceInfo(true, "hosted"));
      if (path === "/hosted/v1/web/app-session") return json({ signed_in: true, csrf_token: "restored-csrf" });
      if (path === "/hosted/v1/web/app-account") return json({ error: "unauthenticated" }, { status: 401 });
      if (path.includes("/revoke")) return new Response(null, { status: 204 });
      if (path === "/v1/instance/management") return json({ vault_id: vaultId, devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await expect(enrollment.discover()).resolves.toMatchObject({ mode: "hosted", stage: "signin" });
    await enrollment.revokeDevice(deviceId);

    expect(fetcher.mock.calls.find(([input]) => pathOf(input).includes("/revoke"))?.[1]?.headers).toEqual({ "Peppy-Attachment-Retention-Protocol": "1" });
  });

  // Regression for review exception E3.
  it("refreshes management after a successful 204 revoke", async () => {
    const paths: string[] = [];
    const fetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      paths.push(path);
      if (path.endsWith("/revoke")) return new Response(null, { status: 204 });
      if (path === "/v1/instance/management") return json({ vault_id: vaultId, devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 });
      throw new Error(`unexpected ${path}`);
    });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn(async () => ({})) }, new TestSession(), origin, fetcher);
    await expect(enrollment.revokeDevice(deviceId)).resolves.toMatchObject({ vault_id: vaultId, devices: [] });
    expect(paths).toEqual([`/v1/instance/devices/${deviceId}/revoke`, "/v1/instance/management"]);
  });

  it("runs the commit callback after revoke and before management refresh", async () => {
    const steps: string[] = [];
    const fetcher = vi.fn<typeof fetch>(async input => {
      if (pathOf(input).endsWith("/revoke")) {
        steps.push("revoke");
        return new Response(null, { status: 204 });
      }
      steps.push("management");
      return json({ vault_id: vaultId, devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 });
    });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn(async () => ({})) }, new TestSession(), origin, fetcher);
    await enrollment.revokeDevice(deviceId, async () => { steps.push("committed"); });
    expect(steps).toEqual(["revoke", "committed", "management"]);
  });

  it("does not run the commit callback when revoke is unauthorized", async () => {
    const fetcher = vi.fn<typeof fetch>(async () => new Response(null, { status: 401 }));
    const enrollment = new BrowserEnrollment({ invoke: vi.fn(async () => ({})) }, new TestSession(), origin, fetcher);
    const onCommitted = vi.fn(async () => {});
    await expect(enrollment.revokeDevice(deviceId, onCommitted)).rejects.toEqual({ code: "http-401" });
    expect(onCommitted).not.toHaveBeenCalled();
  });

  // Regression for review exception E3.
  it("reports a refresh failure after a successful revoke", async () => {
    const fetcher = vi.fn<typeof fetch>(async input => pathOf(input).endsWith("/revoke")
      ? new Response(null, { status: 204 })
      : new Response(null, { status: 500 }));
    const enrollment = new BrowserEnrollment({ invoke: vi.fn(async () => ({})) }, new TestSession(), origin, fetcher);
    await expect(enrollment.revokeDevice(deviceId)).rejects.toEqual({ code: "revoke-refresh-failed" });
    expect(fetcher).toHaveBeenCalledTimes(2);
  });

  // Regression for review exception E3.
  it("reports a network failure during the refresh after a successful revoke", async () => {
    const fetcher = vi.fn<typeof fetch>(async input => {
      if (pathOf(input).endsWith("/revoke")) return new Response(null, { status: 204 });
      throw new TypeError("network");
    });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn(async () => ({})) }, new TestSession(), origin, fetcher);
    await expect(enrollment.revokeDevice(deviceId)).rejects.toEqual({ code: "revoke-refresh-failed" });
    expect(fetcher.mock.calls.map(([input]) => pathOf(input))).toEqual([`/v1/instance/devices/${deviceId}/revoke`, "/v1/instance/management"]);
  });

  // Regression for review exception E3.
  it.each([401, 403])("reports a refresh failure when the GET returns %s", async status => {
    const fetcher = vi.fn<typeof fetch>(async input => pathOf(input).endsWith("/revoke")
      ? new Response(null, { status: 204 })
      : new Response(null, { status }));
    const enrollment = new BrowserEnrollment({ invoke: vi.fn(async () => ({})) }, new TestSession(), origin, fetcher);
    await expect(enrollment.revokeDevice(deviceId)).rejects.toEqual({ code: "revoke-refresh-failed" });
    expect(fetcher.mock.calls.map(([input]) => pathOf(input))).toEqual([`/v1/instance/devices/${deviceId}/revoke`, "/v1/instance/management"]);
  });

  // Regression for review exception E3.
  it("propagates a POST network failure without refreshing", async () => {
    const failure = new TypeError("network");
    const fetcher = vi.fn<typeof fetch>(async () => { throw failure; });
    const enrollment = new BrowserEnrollment({ invoke: vi.fn(async () => ({})) }, new TestSession(), origin, fetcher);
    await expect(enrollment.revokeDevice(deviceId)).rejects.toBe(failure);
    expect(fetcher.mock.calls.map(([input]) => pathOf(input))).toEqual([`/v1/instance/devices/${deviceId}/revoke`]);
  });

  // Regression for review exception E3.
  it.each([401, 403])("preserves the POST authorization error for status %s", async status => {
    const fetcher = vi.fn<typeof fetch>(async () => new Response(null, { status }));
    const enrollment = new BrowserEnrollment({ invoke: vi.fn(async () => ({})) }, new TestSession(), origin, fetcher);
    await expect(enrollment.revokeDevice(deviceId)).rejects.toEqual({ code: `http-${status}` });
    expect(fetcher).toHaveBeenCalledOnce();
  });

  // Regression for review exception E3.
  it("propagates other POST failures without refreshing", async () => {
    const fetcher = vi.fn<typeof fetch>(async () => new Response(null, { status: 500 }));
    const enrollment = new BrowserEnrollment({ invoke: vi.fn(async () => ({})) }, new TestSession(), origin, fetcher);
    await expect(enrollment.revokeDevice(deviceId)).rejects.toThrow("http-500");
    expect(fetcher).toHaveBeenCalledOnce();
  });

  it("uses the mode-specific CSRF header and bounds streamed JSON before parsing", async () => {
    const core = { invoke: vi.fn(async () => ({})) };
    const session = new TestSession();
    const oversized = new ReadableStream<Uint8Array>({ start(controller) { controller.enqueue(new Uint8Array(65 * 1024)); controller.close(); } });
    const hostedFetcher = vi.fn<typeof fetch>(async input => {
      const path = pathOf(input);
      if (path === "/hosted/v1/enrollment/config") return json(instanceInfo(true, "hosted"));
      if (path === "/hosted/v1/web/app-session") return json({ signed_in: false });
      if (path.includes("/revoke")) return new Response(null, { status: 204 });
      if (path === "/v1/instance/management") return json({ vault_id: vaultId, devices: [], storage_bytes: 0, quota_bytes: 1, replay_retention_days: 30 });
      throw new Error(`unexpected ${path}`);
    });
    const hosted = new BrowserEnrollment(core, session, origin, hostedFetcher, origin, undefined, "hosted");
    await hosted.discover();
    hosted.setHostedCsrf("hosted-csrf");
    await hosted.revokeDevice(deviceId);
    expect(hostedFetcher.mock.calls.find(([input]) => pathOf(input).includes("/revoke"))?.[1]).toMatchObject({ headers: { "X-Peppy-CSRF": "hosted-csrf" } });

    const boundedFetcher = vi.fn<typeof fetch>(async input => pathOf(input) === "/hosted/v1/enrollment/config" ? new Response(oversized, { headers: { "content-length": String(65 * 1024) } }) : json(instanceInfo(true)));
    const bounded = new BrowserEnrollment(core, session, origin, boundedFetcher);
    await expect(bounded.discover()).resolves.toMatchObject({ stage: "error", errorCode: "enrollment-response" });
  });

  it("keeps the default global fetch bound through a same-origin community claim", async () => {
    const fixtureOrigin = "https://127.0.0.1:17443";
    let claimBoundary: Record<string, unknown> | undefined;
    const defaultFetch = async function (this: unknown, input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
      if (this !== globalThis) throw new TypeError("Failed to execute 'fetch' on 'WorkerGlobalScope': Illegal invocation");
      const request = new Request(input, init);
      if (request.url === `${fixtureOrigin}/hosted/v1/enrollment/config`) return json({ code: "not_found" }, { status: 404 });
      if (request.url === `${fixtureOrigin}/v1/instance`) return json(instanceInfo(false));
      if (request.url === `${fixtureOrigin}/v1/instance/claim`) {
        const headerNames: string[] = [];
        request.headers.forEach((_value, name) => headerNames.push(name));
        claimBoundary = {
          url: request.url,
          method: request.method,
          credentials: request.credentials,
          headerNames,
          bodyKeys: Object.keys(JSON.parse(await request.text()) as Record<string, unknown>).sort(),
        };
        return json({ vault_id: vaultId, device_id: deviceId, replayed: false, session: { csrf_token: "csrf", expires_in_seconds: 43_200 } });
      }
      throw new Error(`unexpected ${request.url}`);
    };
    const ownerRequest = {
      operation_id: vaultId, setup_token: "setup", admin_password: "password-password",
      device: { device_id: deviceId, name: "Peppy Browser", kind: "browser", signing_public_key: "public-key" },
      material: { profile: {}, check_header: "header", fingerprint: "a".repeat(64), key_epoch: 1, admission_public_key: "admission-key" },
      credential_digest: "b".repeat(64),
    };
    const core = { invoke: vi.fn(async ({ command }: { command: string }) =>
      command === "_worker_enrollment_create_owner" ? { request: JSON.stringify(ownerRequest) }
        : command === "_worker_enrollment_pending_vault_request" ? null : {}) };
    vi.stubGlobal("fetch", defaultFetch);
    try {
      const session = new TestSession();
      const enrollment = new BrowserEnrollment(core, session, fixtureOrigin);

      await expect(enrollment.discover()).resolves.toMatchObject({ stage: "setup", origin: fixtureOrigin });
      await expect(enrollment.createOwner({ setupToken: "setup", adminPassword: "password-password", passphrase: "secret" })).resolves.toMatchObject({ stage: "ready" });
      expect(claimBoundary).toEqual({
        url: `${fixtureOrigin}/v1/instance/claim`,
        method: "POST",
        credentials: "include",
        headerNames: ["content-type", "peppy-attachment-retention-protocol"],
        bodyKeys: ["admin_password", "credential_digest", "device", "material", "operation_id", "setup_token"],
      });
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("rejects a claim replacement seen by status polling before any approval and never displays the replacement code", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = lifecycleFetcher([
      { state: "claimed", expires_in_seconds: 300, claim: { device: { device_id: "phone-a" } } },
      { state: "claimed", expires_in_seconds: 299, claim: { device: { device_id: "phone-b" } } },
    ]);
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.addPhone("transfer");
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "verify_phone", verificationCode: "123 456" });
    const replaced = await enrollment.status();

    expect(replaced).toMatchObject({ stage: "expired", errorCode: "phone_claim_changed" });
    expect(replaced.verificationCode).toBeUndefined();
    expect(core.invoke).not.toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_approve_phone_invitation" }));
    expect(fetcher.mock.calls.some(([input, init]) => pathOf(input) === `/v1/enrollment/invitations/${invitationId}/approve` && init?.method === "POST")).toBe(false);
  });

  it("approves the displayed claim when a later status poll shows the same claim", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    session.phase = "ready";
    session.identity = { role: "owner" };
    const fetcher = lifecycleFetcher([
      { state: "claimed", expires_in_seconds: 300, claim: { device: { device_id: "phone-a" } } },
      { state: "claimed", expires_in_seconds: 299, claim: { device: { device_id: "phone-a" } } },
    ]);
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

    await enrollment.addPhone("transfer");
    await expect(enrollment.status()).resolves.toMatchObject({ stage: "verify_phone", verificationCode: "123 456" });
    await expect(enrollment.approve()).resolves.toMatchObject({ stage: "phone_approved" });
    expect(core.invoke).toHaveBeenCalledWith(expect.objectContaining({ command: "_worker_enrollment_approve_phone_invitation" }));
    expect(fetcher.mock.calls.some(([input, init]) => pathOf(input) === `/v1/enrollment/invitations/${invitationId}/approve` && init?.method === "POST")).toBe(true);
  });

  it("does not start a fetch when the enrollment worker is already stopped", async () => {
    const core = new LifecycleCore();
    const session = new TestSession();
    const controller = new AbortController();
    controller.abort();
    const fetcher = vi.fn<typeof fetch>(async () => json(instanceInfo(true)));
    const enrollment = new BrowserEnrollment(core, session, origin, fetcher, origin, controller.signal);

    const view = await enrollment.discover();

    expect(view).toMatchObject({ stage: "error", errorCode: "enrollment-cancelled" });
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("settles a successful response whose body stalls after headers arrive", async () => {
    vi.useFakeTimers();
    try {
      const core = new LifecycleCore();
      const session = new TestSession();
      const fetcher = vi.fn<typeof fetch>(async () => new Response(new ReadableStream<Uint8Array>({ start() { /* never ends */ } }), {
        status: 200,
        headers: { "content-type": "application/json" },
      }));
      const enrollment = new BrowserEnrollment(core, session, origin, fetcher);
      let settled: { stage?: string } | undefined;

      void enrollment.discover().then(view => { settled = view; });
      await vi.advanceTimersByTimeAsync(25_000);

      expect(settled).toMatchObject({ stage: "error" });
    } finally {
      vi.useRealTimers();
    }
  });

  it("settles an error response whose body stalls after headers arrive", async () => {
    vi.useFakeTimers();
    try {
      const core = new LifecycleCore();
      const session = new TestSession();
      const fetcher = vi.fn<typeof fetch>(async () => new Response(new ReadableStream<Uint8Array>({ start() { /* never ends */ } }), {
        status: 500,
      }));
      const enrollment = new BrowserEnrollment(core, session, origin, fetcher);
      let settled: { stage?: string } | undefined;

      void enrollment.discover().then(view => { settled = view; });
      await vi.advanceTimersByTimeAsync(25_000);

      expect(settled).toMatchObject({ stage: "error" });
    } finally {
      vi.useRealTimers();
    }
  });

  it("releases the add-phone singleflight after a never-settling invitation request times out", async () => {
    vi.useFakeTimers();
    try {
      const core = new LifecycleCore();
      const session = new TestSession();
      session.phase = "ready";
      session.identity = { role: "owner" };
      let invitationAttempts = 0;
      let firstAttemptStarted!: () => void;
      const attemptStarted = new Promise<void>(resolve => { firstAttemptStarted = resolve; });
      const fetcher = lifecycleFetcher();
      fetcher.mockImplementation(async (input, init) => {
        const path = pathOf(input);
        if (path === "/hosted/v1/enrollment/config") return json({}, { status: 404 });
        if (path === "/v1/instance") return json(instanceInfo(true));
        if (path === "/v1/instance/session" && init?.method === "GET") return json({ csrf_token: "csrf" });
        if (path === "/v1/enrollment/invitations" && init?.method === "POST") {
          invitationAttempts += 1;
          if (invitationAttempts === 1) {
            firstAttemptStarted();
            return new Promise<Response>(() => undefined);
          }
          return json({ invitation_id: invitationId, expires_in_seconds: 300 });
        }
        throw new Error(`unexpected ${path}`);
      });
      const enrollment = new BrowserEnrollment(core, session, origin, fetcher);

      await enrollment.discover();
      const first = enrollment.addPhone("transfer");
      await attemptStarted;
      await vi.advanceTimersByTimeAsync(25_000);
      const timedOut = await first;
      const retried = await enrollment.addPhone("transfer");

      expect(timedOut).toMatchObject({ stage: "error", errorCode: "enrollment-timeout" });
      expect(retried).toMatchObject({ stage: "waiting_phone", qrPayload: "local-secret-qr" });
      expect(invitationAttempts).toBe(2);
    } finally {
      vi.useRealTimers();
    }
  });
});
