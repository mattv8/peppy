import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConnectorsStatusView } from "@peppy/desktop-ui/bridge-contracts";
import { bridge } from "../bridge/bridge";
import { ConnectedAppsSettings } from "./ConnectedAppsSettings";

vi.mock("qrcode", () => ({ default: { toCanvas: vi.fn(() => Promise.resolve()) } }));

const readyStatus: ConnectorsStatusView = {
  available: true, workerReachable: true, enabled: true, deviceId: "11111111-2222-4333-8444-555555555555",
  networks: [{ id: "whatsapp", name: "WhatsApp", sendSupported: false, loginFlows: [] }], status: "ready", waitingDevices: [], registered: true,
};
const ownerRoster = { currentDeviceId: "dev-1", devices: [{ id: "dev-1", name: "Mac", kind: "desktop", role: "owner", revoked: false }] };
const accounts = {
  accounts: [
    { network: "whatsapp", accountId: "wa-alex", displayName: "Alex Rivera", state: "connected" as const },
    { network: "whatsapp", accountId: "wa-rivera-bakery", displayName: "Rivera Bakery", state: "bad_credentials" as const },
  ],
};

const renderCard = (props: Partial<Parameters<typeof ConnectedAppsSettings>[0]> = {}) => render(
  <ConnectedAppsSettings configuredOrigin="https://peppy.rivera.home" locked={false} serverOffline={false} accountReadOnly={false} onOpenDevices={vi.fn()} {...props} />,
);

const mockRoster = (roster: unknown) => vi.spyOn(bridge, "list_devices").mockResolvedValue(roster as never);

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe("ConnectedAppsSettings", () => {
  it.each([false, true])("shows hosted reconnecting without account actions when workerReachable is %s", async workerReachable => {
    mockRoster(ownerRoster);
    const status = vi.spyOn(bridge, "connectors_status").mockResolvedValue({
      ...readyStatus, workerReachable, status: "unavailable", networks: workerReachable ? readyStatus.networks : [], registered: true,
    });
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    renderCard({ hosted: true });
    expect(await screen.findByText(/connected apps are reconnecting/i)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /add account/i })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Turn off connected apps" })).toBeEnabled();
    status.mockResolvedValue(readyStatus);
    fireEvent.click(screen.getByRole("button", { name: "Refresh connected apps" }));
    expect(await screen.findByRole("button", { name: /add account/i })).toBeEnabled();
  });

  it("clears refresh busy after a poll starts during revoke and permits another refresh", async () => {
    mockRoster(ownerRoster);
    const reconnectingStatus = { ...readyStatus, status: "unavailable" as const, workerReachable: false };
    let resolvePoll!: (value: ConnectorsStatusView) => void;
    let resolveDisable!: (value: ConnectorsStatusView) => void;
    const status = vi.spyOn(bridge, "connectors_status").mockResolvedValueOnce(reconnectingStatus)
      .mockImplementationOnce(() => new Promise(resolve => { resolvePoll = resolve; }))
      .mockResolvedValue({ ...readyStatus, enabled: false });
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    vi.spyOn(bridge, "connector_disable").mockImplementation(() => new Promise(resolve => { resolveDisable = resolve; }));
    vi.useFakeTimers();
    try {
      renderCard({ hosted: true });
      await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
      fireEvent.click(screen.getByRole("button", { name: "Turn off connected apps" }));
      fireEvent.click(screen.getByRole("button", { name: "Turn off" }));
      await act(async () => { vi.advanceTimersByTime(5000); });
      expect(status).toHaveBeenCalledTimes(2);
      await act(async () => { resolveDisable({ ...readyStatus, enabled: false }); });
      const refresh = screen.getByRole("button", { name: "Refresh connected apps" });
      expect(refresh).not.toHaveAttribute("aria-disabled", "true");
      fireEvent.click(refresh);
      await act(async () => { await Promise.resolve(); });
      expect(status).toHaveBeenCalledTimes(3);
      await act(async () => { resolvePoll(reconnectingStatus); });
    } finally {
      vi.useRealTimers();
    }
  });
  it("shows reconnecting before setup and recovers without asking for a QR", async () => {
    mockRoster(ownerRoster);
    const status = vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, workerReachable: false, status: "unavailable", networks: [], registered: false });
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue({ accounts: [] });
    const { container } = renderCard({ hosted: true });
    expect(await screen.findByText(/connected apps are reconnecting/i)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Finish setup" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Turn off connected apps" })).toBeEnabled();
    status.mockResolvedValue(readyStatus);
    fireEvent.click(screen.getByRole("button", { name: "Refresh connected apps" }));
    await waitFor(() => expect(container.querySelector("#settings-connected-apps")).toHaveAttribute("data-connector-state", "ready"));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("does not restore a pre-revoke status when its reply arrives late", async () => {
    mockRoster(ownerRoster);
    let resolveOld!: (value: ConnectorsStatusView) => void;
    vi.spyOn(bridge, "connectors_status").mockResolvedValueOnce(readyStatus).mockImplementationOnce(() => new Promise(resolve => { resolveOld = resolve; }));
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    vi.spyOn(bridge, "connector_disable").mockResolvedValue({ ...readyStatus, enabled: false, registered: false });
    renderCard({ hosted: true });
    await screen.findByRole("button", { name: "Turn off connected apps" });
    fireEvent.click(screen.getByRole("button", { name: "Refresh connected apps" }));
    fireEvent.click(screen.getByRole("button", { name: "Turn off connected apps" }));
    expect(screen.getByRole("dialog")).not.toHaveTextContent(/signs out/i);
    fireEvent.click(screen.getByRole("button", { name: "Turn off" }));
    expect(await screen.findByText(/provider cleanup may still be pending/i)).toBeInTheDocument();
    await act(async () => { resolveOld(readyStatus); });
    expect(screen.queryByRole("button", { name: "Turn off connected apps" })).not.toBeInTheDocument();
    expect(screen.getByText(/Linked devices/i)).toBeInTheDocument();
  });
  it("discloses hosted custody and keeps the capacity refusal in the consent dialog", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, enabled: false });
    const enable = vi.spyOn(bridge, "connector_enable").mockRejectedValue(Object.assign(new Error("full"), { code: "connector_at_capacity" }));
    const openPolicy = vi.spyOn(bridge, "open_external_url").mockResolvedValue(undefined);
    renderCard({ hosted: true });
    fireEvent.click(await screen.findByRole("button", { name: "Turn on" }));
    const dialog = screen.getByRole("dialog");
    expect(dialog).toHaveTextContent(/Peppy's connector runs on Peppy's servers/);
    expect(dialog).toHaveTextContent(/whole vault/);
    fireEvent.click(screen.getByRole("button", { name: /privacy policy/i }));
    expect(openPolicy).toHaveBeenCalledWith("https://peppy.pro/privacy");
    const checkbox = screen.getByRole("checkbox", { name: /Peppy's connector can decrypt my whole vault/i });
    expect(screen.getByRole("button", { name: "Turn on connected apps" })).toBeDisabled();
    fireEvent.click(checkbox);
    fireEvent.click(screen.getByRole("button", { name: "Turn on connected apps" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Connected apps are full right now");
    expect(enable).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("dialog")).toBeInTheDocument();
  });

  it("offers revoke and a pending explanation for an unavailable hosted enrollment", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, available: false, workerReachable: false, status: "unavailable" });
    vi.spyOn(bridge, "connector_accounts").mockRejectedValue(new Error("offline"));
    const disable = vi.spyOn(bridge, "connector_disable").mockResolvedValue({ ...readyStatus, available: false, enabled: false });
    renderCard({ hosted: true, accountReadOnly: true });
    fireEvent.click(await screen.findByRole("button", { name: "Turn off connected apps" }));
    expect(screen.getByText(/reconnecting/i)).toBeInTheDocument();
    expect(screen.queryByText(/server isn't set up/i)).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /sign in again/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Turn off" }));
    await waitFor(() => expect(disable).toHaveBeenCalledTimes(1));
  });
  it("names Peppy as the hosted connector operator and discloses vault access in help", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, enabled: false });
    renderCard({ hosted: true });
    expect(await screen.findByText("Connector by Peppy")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "About connected apps" }));
    expect(screen.getByRole("dialog")).toHaveTextContent(/whole vault/i);
  });
  it("treats an unreachable hosted worker as reconnecting without overwriting credential failures", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, workerReachable: false, status: "unavailable" });
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    const { container } = renderCard({ hosted: true });
    await screen.findByText("Alex Rivera");
    expect(container.querySelector("#connected-account-whatsapp-wa-alex")).toHaveAttribute("data-account-state", "connecting");
    expect(container.querySelector("#connected-account-whatsapp-wa-rivera-bakery [data-account-signin-again]")).toBeInTheDocument();
  });
  it("polls reconnecting accounts without offering sign-in again", async () => {
    mockRoster(ownerRoster);
    const status = vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue({ accounts: [
      { network: "whatsapp", accountId: "wa-alex", displayName: "Alex Rivera", state: "connecting" },
    ] });
    const { container } = renderCard();
    await screen.findByRole("button", { name: "Sign out Alex Rivera from WhatsApp" });
    expect(container.querySelector("[data-account-signin-again]")).toBeNull();
    expect(screen.getByText("Reconnecting")).toBeInTheDocument();
    await waitFor(() => expect(status.mock.calls.length).toBeGreaterThan(1), { timeout: 6500 });
  }, 8000);
  it("offers explicit setup for an enabled connector without an applied registration", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, registered: false });
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    const enable = vi.spyOn(bridge, "connector_enable");
    renderCard();
    fireEvent.click(await screen.findByRole("button", { name: "Finish setup" }));
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(enable).not.toHaveBeenCalled();
  });
  it("confirms and reports sign-out only for the selected network and account", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, networks: [
      ...readyStatus.networks, { id: "signal", name: "Signal", sendSupported: false, loginFlows: [] },
    ] });
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue({ accounts: [
      { network: "whatsapp", accountId: "same", displayName: "First", state: "connected" },
      { network: "signal", accountId: "same", displayName: "Second", state: "connected" },
    ] });
    vi.spyOn(bridge, "connector_logout").mockRejectedValue(new Error("offline"));
    const { container } = renderCard();
    fireEvent.click(await screen.findByRole("button", { name: "Sign out First from WhatsApp" }));
    expect(container.querySelectorAll("[data-account-confirm]")).toHaveLength(1);
    expect(container.querySelector("[data-account-signout-cancel]")).toHaveFocus();
    expect(screen.getByRole("button", { name: "Sign out Second from Signal" })).toBeInTheDocument();
    fireEvent.click(container.querySelector("[data-account-signout-confirm]")!);
    await screen.findByRole("alert");
    expect(container.querySelectorAll("[data-account-confirm] [role=alert]")).toHaveLength(1);
  });

  it("keeps confirmation descriptions distinct from opaque account row IDs", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue({ accounts: [
      { network: "whatsapp", accountId: "a", displayName: "First", state: "connected" },
      { network: "whatsapp", accountId: "a-signout-text", displayName: "Second", state: "connected" },
    ] });
    const logout = vi.spyOn(bridge, "connector_logout").mockResolvedValue(undefined);
    const { container } = renderCard();
    fireEvent.click(await screen.findByRole("button", { name: "Sign out First from WhatsApp" }));
    const ids = Array.from(container.querySelectorAll("[id]"), element => element.id);
    expect(new Set(ids).size).toBe(ids.length);
    const confirm = container.querySelector<HTMLButtonElement>("[data-account-signout-confirm]")!;
    expect(document.getElementById(confirm.getAttribute("aria-describedby")!)?.tagName).toBe("P");
    fireEvent.click(confirm);
    await waitFor(() => expect(logout).toHaveBeenCalledWith({ network: "whatsapp", accountId: "a" }));
  });

  it("drops a late account list after the session scope is replaced", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
    let resolveOld!: (value: typeof accounts) => void;
    vi.spyOn(bridge, "connector_accounts")
      .mockImplementationOnce(() => new Promise(resolve => { resolveOld = resolve; }))
      .mockResolvedValue({ accounts: [] });
    const props = { configuredOrigin: "https://peppy.rivera.home", locked: false, serverOffline: false, accountReadOnly: false, onOpenDevices: vi.fn() };
    const { rerender } = render(<ConnectedAppsSettings {...props} sessionScopeId="old" />);
    await waitFor(() => expect(resolveOld).toBeDefined());
    rerender(<ConnectedAppsSettings {...props} sessionScopeId="new" />);
    await waitFor(() => expect(bridge.connector_accounts).toHaveBeenCalledTimes(2));
    await act(async () => { resolveOld(accounts); });
    expect(screen.queryByText("Alex Rivera")).not.toBeInTheDocument();
  });

  it("does not replay an unhandled sign-in request into a replacement scope", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
    let resolveOld!: (value: typeof accounts) => void;
    vi.spyOn(bridge, "connector_accounts")
      .mockImplementationOnce(() => new Promise(resolve => { resolveOld = resolve; }))
      .mockResolvedValue(accounts);
    const props = { configuredOrigin: "https://peppy.rivera.home", locked: false, serverOffline: false, accountReadOnly: false, onOpenDevices: vi.fn(), signinRequest: { network: "whatsapp", accountId: "wa-rivera-bakery", nonce: 1 } };
    const { rerender } = render(<ConnectedAppsSettings {...props} sessionScopeId="old" />);
    await waitFor(() => expect(resolveOld).toBeDefined());
    rerender(<ConnectedAppsSettings {...props} sessionScopeId="new" />);
    await screen.findByText("Rivera Bakery");
    await act(async () => { for (let turn = 0; turn < 5; turn += 1) await Promise.resolve(); });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    resolveOld(accounts);
  });
  it("offers the production WhatsApp login flows before starting sign-in", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({
      ...readyStatus,
      networks: [{ id: "whatsapp", name: "WhatsApp", sendSupported: true, loginFlows: [
        { id: "qr", kind: "qr", label: "Scan QR code" },
        { id: "code", kind: "code", label: "Link with phone number" },
      ] }],
    });
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    const start = vi.spyOn(bridge, "connector_login_start");
    const { container } = renderCard();
    await waitFor(() => expect(container.querySelector("#connected-network-add-whatsapp")).not.toBeNull());
    fireEvent.click(container.querySelector("#connected-network-add-whatsapp")!);
    expect(container.querySelector("#connector-signin-body")).toHaveAttribute("data-signin-step", "notice");
    expect(start).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(screen.getByRole("radio", { name: /Scan a QR code/ })).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: /Use a pairing code/ })).toBeInTheDocument();
    expect(start).not.toHaveBeenCalled();
  });

  it("shows the ready state with a connected and a bad-credentials account", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    const { container } = renderCard();

    await waitFor(() => expect(container.querySelector("#settings-connected-apps")).toHaveAttribute("data-connector-state", "ready"));
    expect(screen.getByText("Online")).toBeInTheDocument();
    expect(container.querySelector("#connected-account-whatsapp-wa-alex")).toHaveAttribute("data-account-state", "connected");
    const stale = container.querySelector("#connected-account-whatsapp-wa-rivera-bakery");
    expect(stale).toHaveAttribute("data-account-state", "bad_credentials");
    expect(stale?.querySelector("[data-account-signin-again]")).toBeInTheDocument();
    expect(container.querySelector("#connected-network-add-whatsapp")).toHaveTextContent("Add account");
  });

  it("draws each network header with the shared network glyph", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    const { container } = renderCard();

    await waitFor(() => expect(container.querySelector("#connected-network-whatsapp")).not.toBeNull());
    expect(container.querySelector("#connected-network-whatsapp .connected-network-header .connected-network-glyph svg")).not.toBeNull();
  });

  it("hides setup and account management from people who are not owners", async () => {
    mockRoster({ ...ownerRoster, devices: [{ ...ownerRoster.devices[0]!, role: "device" }] });
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, enabled: false });
    const { container } = renderCard();

    await waitFor(() => expect(container.querySelector("#settings-connected-apps")).toHaveAttribute("data-connector-state", "not-owner"));
    expect(container.querySelector("#connected-apps-unavailable")).toHaveTextContent("Only an owner can turn on or manage connected apps.");
    expect(container.querySelector("#connected-apps-setup")).toBeNull();
  });

  it("confirms sign-out inline before it calls the bridge", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    const logout = vi.spyOn(bridge, "connector_logout").mockResolvedValue(undefined);
    const { container } = renderCard();
    await waitFor(() => expect(container.querySelector("#connected-account-whatsapp-wa-alex")).not.toBeNull());

    fireEvent.click(screen.getByRole("button", { name: "Sign out Alex Rivera from WhatsApp" }));
    expect(logout).not.toHaveBeenCalled();
    expect(container.querySelector("[data-account-confirm]")).toHaveTextContent("Its conversations stay in Peppy but stop updating.");
    fireEvent.click(container.querySelector("[data-account-signout-confirm]")!);

    await waitFor(() => expect(logout).toHaveBeenCalledWith({ network: "whatsapp", accountId: "wa-alex" }));
  });

  it("gives the load-error retry panel a stable hook", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockRejectedValue(new Error("offline"));
    const { container } = renderCard();

    await waitFor(() => expect(container.querySelector("#settings-connected-apps")).toHaveAttribute("data-connector-state", "load-error"));
    expect(container.querySelector("#connected-apps-retry-panel")).toContainElement(container.querySelector("#connected-apps-retry") as HTMLElement);
  });

  it("turns connected apps off through connector_disable and names the account sign-outs first", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
    vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
    const disable = vi.spyOn(bridge, "connector_disable").mockResolvedValue({ ...readyStatus, enabled: false, registered: false });
    const revoke = vi.spyOn(bridge, "revoke_device");
    const { container } = renderCard();
    await waitFor(() => expect(container.querySelector("#connected-account-whatsapp-wa-alex")).not.toBeNull());

    fireEvent.click(container.querySelector("#connected-apps-disable")!);
    const dialog = document.getElementById("connected-apps-disable-confirm")!;
    expect(dialog).toHaveTextContent("Turn off connected apps?");
    expect(dialog).toHaveTextContent("signs out 2 accounts");
    expect(dialog).toHaveTextContent("Alex Rivera, Rivera Bakery");
    expect(disable).not.toHaveBeenCalled();

    fireEvent.click(document.getElementById("connected-apps-disable-confirm-button")!);

    await waitFor(() => expect(disable).toHaveBeenCalledTimes(1));
    expect(revoke).not.toHaveBeenCalled();
  });

  describe("Turn off in every enabled owner state", () => {
    const confirmTurnOff = async (container: HTMLElement, disable: ReturnType<typeof vi.spyOn>) => {
      await waitFor(() => expect(container.querySelector("#connected-apps-disable")).not.toBeNull());
      fireEvent.click(container.querySelector("#connected-apps-disable")!);
      expect(document.getElementById("connected-apps-disable-confirm")).toHaveTextContent("signs out 2 accounts");
      expect(disable).not.toHaveBeenCalled();
      fireEvent.click(document.getElementById("connected-apps-disable-confirm-button")!);
      await waitFor(() => expect(disable).toHaveBeenCalledTimes(1));
    };

    it.each<[string, Partial<ConnectorsStatusView>]>([
      ["waiting for devices", { status: "waiting_for_devices", waitingDevices: [{ id: "d-pixel", name: "Pixel 8" }] }],
      ["worker unreachable", { status: "unavailable", workerReachable: false }],
      ["read-only account", { status: "paused" }],
      ["normal", {}],
    ])("offers Turn off when %s", async (_name, overrides) => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, ...overrides });
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      const disable = vi.spyOn(bridge, "connector_disable").mockResolvedValue({ ...readyStatus, enabled: false, registered: false });
      const revoke = vi.spyOn(bridge, "revoke_device");
      const { container } = renderCard();

      await confirmTurnOff(container, disable);
      expect(revoke).not.toHaveBeenCalled();
    });

    it("keeps Turn off after a failed status refresh, while the last known status is enabled", async () => {
      mockRoster(ownerRoster);
      const status = vi.spyOn(bridge, "connectors_status").mockResolvedValueOnce(readyStatus).mockRejectedValue(new Error("offline"));
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      const disable = vi.spyOn(bridge, "connector_disable").mockResolvedValue({ ...readyStatus, enabled: false, registered: false });
      const revoke = vi.spyOn(bridge, "revoke_device");
      const { container } = renderCard();
      await waitFor(() => expect(container.querySelector("#connected-apps-disable")).not.toBeNull());

      fireEvent.click(container.querySelector("#connected-apps-refresh")!);
      await waitFor(() => expect(status).toHaveBeenCalledTimes(2));
      await new Promise(resolve => setTimeout(resolve, 0));

      await confirmTurnOff(container, disable);
      expect(revoke).not.toHaveBeenCalled();
    });
  });

  describe("UX critique follow-ups (S5, P4, P6, P8, P9)", () => {
    it("keeps focus where the person put it when the card re-renders during the sign-out confirm", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      const { container, rerender } = renderCard();
      await waitFor(() => expect(container.querySelector("#connected-account-whatsapp-wa-alex")).not.toBeNull());
      fireEvent.click(screen.getByRole("button", { name: "Sign out Alex Rivera from WhatsApp" }));
      expect(container.querySelector("[data-account-signout-cancel]")).toHaveFocus();

      document.getElementById("connected-apps-refresh")!.focus();
      rerender(<ConnectedAppsSettings configuredOrigin="https://peppy.rivera.home" locked={false} serverOffline={false} accountReadOnly={false} onOpenDevices={vi.fn()} />);

      expect(document.getElementById("connected-apps-refresh")).toHaveFocus();
    });

    it("gives the help Close button the secondary style, as Plugins does", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      renderCard();
      await waitFor(() => expect(document.getElementById("connected-apps-help-open")).not.toBeNull());
      fireEvent.click(document.getElementById("connected-apps-help-open")!);

      expect(document.getElementById("connected-apps-help-close")).toHaveClass("secondary-button");
    });

    it("shows each waiting device's platform from the roster, and falls back when it is missing", async () => {
      mockRoster({ ...ownerRoster, devices: [...ownerRoster.devices, { id: "d-pixel", name: "Pixel 8", kind: "android", role: "device", revoked: false }] });
      vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, status: "waiting_for_devices", waitingDevices: [{ id: "d-pixel", name: "Pixel 8" }, { id: "d-gone", name: "Old tablet" }] });
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      const { container } = renderCard();

      await waitFor(() => expect(container.querySelector("[data-waiting-device=d-pixel]")).not.toBeNull());
      expect(container.querySelector("[data-waiting-device=d-pixel]")).toHaveTextContent("Android");
      const fallback = container.querySelector("[data-waiting-device=d-gone]")!;
      expect(fallback).toHaveTextContent("Old tablet");
      expect(fallback).not.toHaveTextContent("Android");
      expect(fallback.querySelector("svg")).not.toBeNull();
    });

    it("draws the locked note's lock at 12px, as in Plugins", async () => {
      const { container } = renderCard({ locked: true });
      await waitFor(() => expect(container.querySelector("#connected-apps-locked")).not.toBeNull());
      expect(container.querySelector("#connected-apps-locked svg")).toHaveAttribute("width", "12");
    });

    it("marks the starting status with a stable id while the connector is being set up", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, enabled: false });
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue({ accounts: [] });
      const enable = vi.spyOn(bridge, "connector_enable").mockImplementation(() => new Promise(() => undefined));
      const { container } = renderCard();
      await waitFor(() => expect(container.querySelector("#connected-apps-setup")).not.toBeNull());

      fireEvent.click(container.querySelector("#connected-apps-setup")!);
      fireEvent.click(document.getElementById("connector-custody-consent-check")!);
      fireEvent.click(document.getElementById("connector-custody-consent-enable")!);

      await waitFor(() => expect(enable).toHaveBeenCalledTimes(1));
      expect(container.querySelector("#connected-apps-starting")).toHaveTextContent("Setting up connected apps");
    });
  });

  describe("states the screenshots cannot reach", () => {
    it("shows the loading note while the status is still being checked", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockImplementation(() => new Promise(() => undefined));
      const { container } = renderCard();

      await waitFor(() => expect(container.querySelector("#connected-apps-loading")).toHaveTextContent("Checking connected apps…"));
      expect(container.querySelector("#settings-connected-apps")).toHaveAttribute("data-connector-state", "loading");
      expect(container.querySelector("#connected-apps-loading")).toHaveAttribute("role", "status");
    });

    it("shows the locked note and asks nothing of the connector while the app is locked", async () => {
      const status = vi.spyOn(bridge, "connectors_status");
      const { container } = renderCard({ locked: true });

      await waitFor(() => expect(container.querySelector("#settings-connected-apps")).toHaveAttribute("data-connector-state", "locked"));
      expect(container.querySelector(".settings-note")).toHaveTextContent("Unlock Peppy to manage connected apps.");
      expect(status).not.toHaveBeenCalled();
    });

    it("shows No accounts yet and Add account for an advertised network with no accounts", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue({ accounts: [] });
      const { container } = renderCard();

      await waitFor(() => expect(container.querySelector("#connected-network-whatsapp")).toHaveTextContent("No accounts yet"));
      expect(container.querySelector("#connected-network-add-whatsapp")).toHaveTextContent("Add account");
      expect(container.querySelector("#connected-network-add-whatsapp")).not.toBeDisabled();
    });

    it("opens no sign-in for a request while the account is read-only, and shows the section", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, status: "paused" });
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      const handled = vi.fn();
      const { container, rerender } = renderCard();
      await waitFor(() => expect(container.querySelector("#settings-connected-apps")).toHaveAttribute("data-connector-state", "readonly"));

      rerender(
        <ConnectedAppsSettings configuredOrigin="https://peppy.rivera.home" locked={false} serverOffline={false} accountReadOnly={false} onOpenDevices={vi.fn()} signinRequest={{ network: "whatsapp", accountId: "wa-rivera-bakery", nonce: 1 }} onSigninRequestHandled={handled} />,
      );

      await waitFor(() => expect(handled).toHaveBeenCalledWith(1));
      expect(document.getElementById("connector-signin")).toBeNull();
    });
  });

  describe("Turn off whatever the server reports for an enabled connector", () => {
    it("offers Turn off when the connector is enabled but the worker is no longer configured", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, available: false, workerReachable: false });
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      const disable = vi.spyOn(bridge, "connector_disable").mockResolvedValue({ ...readyStatus, enabled: false, registered: false });
      const { container } = renderCard();

      await waitFor(() => expect(container.querySelector("#settings-connected-apps")).toHaveAttribute("data-connector-state", "not-configured"));
      fireEvent.click(container.querySelector("#connected-apps-disable")!);
      fireEvent.click(document.getElementById("connected-apps-disable-confirm-button")!);

      await waitFor(() => expect(disable).toHaveBeenCalledTimes(1));
    });

    it("does not offer Turn off when the connector is not enabled", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, enabled: false });
      const { container } = renderCard();

      await waitFor(() => expect(container.querySelector("#settings-connected-apps")).toHaveAttribute("data-connector-state", "off"));
      expect(container.querySelector("#connected-apps-disable")).toBeNull();
    });
  });

  describe("sign-out failure in the account row", () => {
    const openConfirm = async (container: HTMLElement) => {
      await waitFor(() => expect(container.querySelector("#connected-account-whatsapp-wa-alex")).not.toBeNull());
      fireEvent.click(screen.getByRole("button", { name: "Sign out Alex Rivera from WhatsApp" }));
      expect(container.querySelector("#connected-account-whatsapp-wa-alex")).toHaveAttribute("data-account-confirm");
    };

    it("shows the failure inside the confirm row, which stays open", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      vi.spyOn(bridge, "connector_logout").mockRejectedValue(new Error("offline"));
      const { container } = renderCard();
      await openConfirm(container);

      fireEvent.click(container.querySelector("[data-account-signout-confirm]")!);

      const row = await waitFor(() => {
        const element = container.querySelector("#connected-account-whatsapp-wa-alex");
        if (!element?.querySelector("[role=alert]")) throw new Error("failure not shown yet");
        return element;
      });
      expect(row).toHaveAttribute("data-account-confirm");
      expect(row.querySelector("[role=alert]")).toHaveTextContent("Couldn't sign out. Try again.");
    });

    it("clears the failure when the person retries and the sign-out succeeds", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      const logout = vi.spyOn(bridge, "connector_logout").mockRejectedValueOnce(new Error("offline")).mockResolvedValue(undefined);
      const { container } = renderCard();
      await openConfirm(container);
      fireEvent.click(container.querySelector("[data-account-signout-confirm]")!);
      await waitFor(() => expect(container.querySelector("#connected-account-whatsapp-wa-alex [role=alert]")).not.toBeNull());

      fireEvent.click(container.querySelector("[data-account-signout-confirm]")!);

      await waitFor(() => expect(logout).toHaveBeenCalledTimes(2));
      await waitFor(() => expect(container.querySelector("[role=alert]")).toBeNull());
    });

    it("clears the failure when the person cancels", async () => {
      mockRoster(ownerRoster);
      vi.spyOn(bridge, "connectors_status").mockResolvedValue(readyStatus);
      vi.spyOn(bridge, "connector_accounts").mockResolvedValue(accounts);
      vi.spyOn(bridge, "connector_logout").mockRejectedValue(new Error("offline"));
      const { container } = renderCard();
      await openConfirm(container);
      fireEvent.click(container.querySelector("[data-account-signout-confirm]")!);
      await waitFor(() => expect(container.querySelector("#connected-account-whatsapp-wa-alex [role=alert]")).not.toBeNull());

      fireEvent.click(container.querySelector("[data-account-signout-cancel]")!);

      expect(container.querySelector("[role=alert]")).toBeNull();
      expect(container.querySelector("#connected-account-whatsapp-wa-alex")).toHaveAttribute("data-account-state", "connected");
    });
  });

  it("turns connected apps on after custody consent and shows the in-use copy when another vault holds the connector", async () => {
    mockRoster(ownerRoster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({ ...readyStatus, enabled: false });
    const enable = vi.spyOn(bridge, "connector_enable").mockRejectedValue(Object.assign(new Error("in use"), { code: "connector_in_use" }));
    const { container } = renderCard();
    await waitFor(() => expect(container.querySelector("#connected-apps-setup")).not.toBeNull());

    fireEvent.click(container.querySelector("#connected-apps-setup")!);
    expect(screen.getByRole("dialog")).toHaveTextContent("This server at https://peppy.rivera.home will be able to decrypt this vault");
    const enableButton = document.getElementById("connector-custody-consent-enable") as HTMLButtonElement;
    expect(enableButton.disabled).toBe(true);
    fireEvent.click(document.getElementById("connector-custody-consent-check")!);
    fireEvent.click(enableButton);

    await waitFor(() => expect(enable).toHaveBeenCalledTimes(1));
    expect(await screen.findByText(/already used by another vault/)).toBeInTheDocument();
  });
});
