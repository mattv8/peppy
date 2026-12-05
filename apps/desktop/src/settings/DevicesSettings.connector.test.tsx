import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { bridge } from "../bridge/bridge";
import { DevicesSettings } from "./DevicesSettings";

const CONNECTOR_DEVICE = "conn-device";

const roster = {
  currentDeviceId: "dev-owner",
  devices: [
    { id: "dev-owner", name: "Mac", kind: "desktop", role: "owner", revoked: false },
    { id: CONNECTOR_DEVICE, name: "Peppy connector", kind: "desktop", role: "device", revoked: false },
    { id: "dev-phone", name: "Pixel 8", kind: "android", role: "device", revoked: false },
  ],
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("DevicesSettings connector row", () => {
  it("routes the connector device's remove action to Connected apps instead of a plain revoke", async () => {
    vi.spyOn(bridge, "list_devices").mockResolvedValue(roster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({
      available: true, workerReachable: true, enabled: true, deviceId: CONNECTOR_DEVICE,
      networks: [], status: "ready", waitingDevices: [], registered: true,
    });
    const revoke = vi.spyOn(bridge, "revoke_device");
    const onOpenConnectedApps = vi.fn();
    const { container } = render(<DevicesSettings unlocked onOpenConnectedApps={onOpenConnectedApps} />);

    await waitFor(() => expect(container.querySelector(`#device-${CONNECTOR_DEVICE}`)).not.toBeNull());
    const turnOff = container.querySelector<HTMLButtonElement>(`#device-connector-turn-off-${CONNECTOR_DEVICE}`);
    expect(turnOff).toHaveTextContent("Turn off in Connected apps");
    expect(container.querySelector(`#device-remove-${CONNECTOR_DEVICE}`)).toBeNull();

    fireEvent.click(turnOff!);

    expect(onOpenConnectedApps).toHaveBeenCalledTimes(1);
    expect(revoke).not.toHaveBeenCalled();
    expect(document.getElementById("device-revoke-dialog")).toBeNull();
  });

  it("explains a connector_managed refusal and links to Connected apps", async () => {
    vi.spyOn(bridge, "list_devices").mockResolvedValue(roster);
    // Status cannot identify the connector, so its row keeps the plain remove action and the native side refuses it.
    vi.spyOn(bridge, "connectors_status").mockRejectedValue(new Error("offline"));
    vi.spyOn(bridge, "revoke_device").mockRejectedValue(Object.assign(new Error("managed"), { code: "connector_managed" }));
    const onOpenConnectedApps = vi.fn();
    const { container } = render(<DevicesSettings unlocked onOpenConnectedApps={onOpenConnectedApps} />);

    await waitFor(() => expect(container.querySelector(`#device-remove-${CONNECTOR_DEVICE}`)).not.toBeNull());
    fireEvent.click(container.querySelector(`#device-remove-${CONNECTOR_DEVICE}`)!);
    const confirm = await waitFor(() => {
      const button = document.querySelector<HTMLButtonElement>("#device-revoke-dialog button.primary-button");
      if (!button) throw new Error("revoke dialog not open yet");
      return button;
    });
    fireEvent.click(confirm);

    const error = await waitFor(() => {
      const element = document.getElementById("devices-error");
      if (!element) throw new Error("refusal not shown yet");
      return element;
    });
    expect(error).toHaveTextContent("This device is the Peppy connector.");
    expect(error).toHaveTextContent("Connected apps");
    const link = container.querySelector<HTMLButtonElement>("#devices-connector-managed-link")!;
    expect(link).toHaveTextContent("Open Connected apps");
    fireEvent.click(link);
    expect(onOpenConnectedApps).toHaveBeenCalledTimes(1);
  });

  it("keeps the plain remove action for every other device", async () => {
    vi.spyOn(bridge, "list_devices").mockResolvedValue(roster);
    vi.spyOn(bridge, "connectors_status").mockResolvedValue({
      available: true, workerReachable: true, enabled: true, deviceId: CONNECTOR_DEVICE,
      networks: [], status: "ready", waitingDevices: [], registered: true,
    });
    const { container } = render(<DevicesSettings unlocked onOpenConnectedApps={vi.fn()} />);

    await waitFor(() => expect(container.querySelector("#device-remove-dev-phone")).not.toBeNull());
    expect(container.querySelector("#device-connector-turn-off-dev-phone")).toBeNull();
  });
});
