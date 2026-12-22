import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { StrictMode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DevicesSettings } from "./DevicesSettings";
import { bridge, type DeviceRosterView } from "../bridge/bridge";
import { peppyCopy } from "../generated/peppyCopy";

vi.mock("../bridge/bridge", { spy: true });

function deferredRoster() {
  let resolve!: (value: DeviceRosterView) => void;
  const promise = new Promise<DeviceRosterView>(complete => { resolve = complete; });
  return { promise, resolve };
}

describe("DevicesSettings", () => {
  afterEach(cleanup);
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(bridge.list_devices).mockReset().mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
      { id: "phone", name: "Pixel 8", kind: "android", role: "owner", revoked: false },
      { id: "old", name: "Old phone", kind: "ios", role: "owner", revoked: true },
    ] });
    vi.mocked(bridge.revoke_device).mockReset().mockResolvedValue(undefined);
    vi.mocked(bridge.rename_device).mockReset().mockResolvedValue(undefined);
  });

  it("promotes an eligible desktop without sending a phrase", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "device", revoked: false },
    ] });
    bridge.enrollment_promote_owner = vi.fn().mockResolvedValue({ outcome: "promoted" });
    render(<DevicesSettings unlocked ownerPromotionSupported />);
    fireEvent.click(await screen.findByRole("button", { name: peppyCopy.owner_promotion_submit }));
    await waitFor(() => expect(bridge.enrollment_promote_owner).toHaveBeenCalledWith());
    expect(await screen.findByText(peppyCopy.owner_promotion_success)).toHaveAttribute("role", "status");
    expect(bridge.list_devices).toHaveBeenCalledTimes(2);
    expect(document.querySelector("#devices-promote-owner-passphrase")).toBeNull();
  });

  it("leaves desktop promotion clean when the native dialog is cancelled", async () => {
    bridge.enrollment_promote_owner = vi.fn().mockResolvedValue({ outcome: "cancelled" });
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "device", revoked: false },
    ] });
    render(<DevicesSettings unlocked ownerPromotionSupported />);
    fireEvent.click(await screen.findByRole("button", { name: peppyCopy.owner_promotion_submit }));
    await waitFor(() => expect(bridge.enrollment_promote_owner).toHaveBeenCalledOnce());
    expect(document.querySelector("#devices-owner-promotion-error")).toBeNull();
    expect(document.querySelector("#devices-owner-promotion-status")).toBeEmptyDOMElement();
    expect(bridge.list_devices).toHaveBeenCalledTimes(1);
  });

  it("announces an already-owner result and refreshes the roster", async () => {
    const promoted = vi.fn();
    bridge.enrollment_promote_owner = vi.fn().mockResolvedValue({ outcome: "already_owner" });
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
    ] });
    render(<DevicesSettings unlocked ownerPromotionSupported localOwnerMetadataPending onOwnerPromoted={promoted} />);
    fireEvent.click(await screen.findByRole("button", { name: peppyCopy.owner_promotion_submit }));
    expect(await screen.findByText(peppyCopy.owner_promotion_already_owner)).toHaveAttribute("role", "status");
    expect(bridge.list_devices).toHaveBeenCalledTimes(2);
    expect(promoted).toHaveBeenCalledOnce();
  });

  it("hides promotion when the server omits the capability", async () => {
    bridge.enrollment_promote_owner = vi.fn();
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "device", revoked: false },
    ] });
    render(<DevicesSettings unlocked />);
    await screen.findByText("This Mac");
    expect(document.querySelector("#devices-owner-promotion")).toBeNull();
  });

  it("hides promotion when the bridge does not support it", async () => {
    const original = bridge.enrollment_promote_owner;
    bridge.enrollment_promote_owner = undefined;
    try {
      vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
        { id: "self", name: "This Mac", kind: "desktop", role: "device", revoked: false },
      ] });
      render(<DevicesSettings unlocked ownerPromotionSupported />);
      await screen.findByText("This Mac");
      expect(document.querySelector("#devices-owner-promotion")).toBeNull();
    } finally {
      bridge.enrollment_promote_owner = original;
    }
  });

  it.each([
    ["unsupported", false, true, "device", false, false],
    ["locked", true, false, "device", false, false],
    ["owner", true, true, "owner", false, false],
    ["revoked", true, true, "device", true, false],
    ["eligible", true, true, "device", false, true],
    ["owner pending repair", true, true, "owner", false, true],
  ])("promotion visibility: %s", async (name, supported, unlocked, role, revoked, visible) => {
    bridge.enrollment_promote_owner = vi.fn();
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: role as "owner" | "device", revoked },
    ] });
    render(<DevicesSettings ownerPromotionSupported={supported} unlocked={unlocked} localOwnerMetadataPending={name === "owner pending repair"} />);
    await waitFor(() => expect(screen.queryByText("This Mac")).toBeInTheDocument());
    expect(Boolean(document.querySelector("#devices-owner-promotion"))).toBe(visible);
    expect(screen.queryByText(peppyCopy.owner_promotion_gateway_continuity)).not.toBeInTheDocument();
  });

  it.each([
    [{ serverOffline: true }, peppyCopy.owner_promotion_offline],
    [{ accountReadOnly: true }, peppyCopy.owner_promotion_read_only],
  ])("disables promotion when unavailable", async (props, message) => {
    bridge.enrollment_promote_owner = vi.fn();
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "device", revoked: false },
    ] });
    render(<DevicesSettings unlocked ownerPromotionSupported {...props} />);
    const button = await screen.findByRole("button", { name: peppyCopy.owner_promotion_submit });
    expect(button).toBeDisabled();
    expect(button).toHaveAttribute("aria-describedby", "devices-owner-promotion-notice");
    expect(screen.getByText(message)).toHaveAttribute("id", "devices-owner-promotion-notice");
  });

  it.each([
    ["wrong-passphrase", peppyCopy.owner_promotion_wrong_phrase],
    ["promotion_limited", peppyCopy.owner_promotion_limited],
    ["hosted-session-required", peppyCopy.owner_promotion_account_required],
  ])("maps promotion failure %s", async (code, message) => {
    bridge.enrollment_promote_owner = vi.fn().mockRejectedValue({ code });
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "device", revoked: false },
    ] });
    render(<DevicesSettings unlocked ownerPromotionSupported />);
    fireEvent.click(await screen.findByRole("button", { name: peppyCopy.owner_promotion_submit }));
    expect(await screen.findByRole("alert")).toHaveTextContent(message);
  });

  it("uses an ephemeral browser phrase and refreshes the roster", async () => {
    bridge.enrollment_promote_owner = vi.fn().mockResolvedValue({ outcome: "promoted" });
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "Browser", kind: "browser", role: "device", revoked: false },
    ] });
    const promoted = vi.fn();
    render(<DevicesSettings browserHost unlocked ownerPromotionSupported onOwnerPromoted={promoted} />);
    fireEvent.click(await screen.findByRole("button", { name: peppyCopy.owner_promotion_submit }));
    expect(screen.getByLabelText(peppyCopy.passphrase_field)).toHaveFocus();
    expect(document.querySelector("#devices-promote-owner-submit")).toHaveClass("primary-button");
    expect(document.querySelector("#devices-promote-owner-cancel")).toHaveClass("secondary-button");
    fireEvent.change(screen.getByLabelText(peppyCopy.passphrase_field), { target: { value: "secret phrase" } });
    fireEvent.click(document.querySelector("#devices-promote-owner-cancel")!);
    expect(document.querySelector("#devices-promote-owner-button")).toHaveFocus();
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.owner_promotion_submit }));
    expect(screen.getByLabelText(peppyCopy.passphrase_field)).toHaveValue("");
    fireEvent.change(screen.getByLabelText(peppyCopy.passphrase_field), { target: { value: "secret phrase" } });
    fireEvent.submit(document.querySelector("#devices-promote-owner-form")!);
    expect(screen.getByLabelText(peppyCopy.passphrase_field)).toHaveValue("");
    await waitFor(() => expect(promoted).toHaveBeenCalledOnce());
    expect(bridge.enrollment_promote_owner).toHaveBeenCalledWith("secret phrase");
    expect(bridge.list_devices).toHaveBeenCalledTimes(2);
  });

  it("links the browser phrase field to a promotion error", async () => {
    bridge.enrollment_promote_owner = vi.fn().mockRejectedValue({ code: "wrong-passphrase" });
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "Browser", kind: "browser", role: "device", revoked: false },
    ] });
    render(<DevicesSettings browserHost unlocked ownerPromotionSupported />);
    fireEvent.click(await screen.findByRole("button", { name: peppyCopy.owner_promotion_submit }));
    const input = screen.getByLabelText(peppyCopy.passphrase_field);
    expect(input).not.toHaveAttribute("aria-invalid");
    fireEvent.change(input, { target: { value: "incorrect phrase" } });
    fireEvent.submit(document.querySelector("#devices-promote-owner-form")!);
    expect(await screen.findByRole("alert")).toHaveTextContent(peppyCopy.owner_promotion_wrong_phrase);
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(input).toHaveAttribute("aria-describedby", "devices-owner-promotion-error");
  });

  it("disables the browser phrase during promotion and clears it when reopening after a failed roster refresh", async () => {
    let complete!: (result: { outcome: "promoted" }) => void;
    bridge.enrollment_promote_owner = vi.fn().mockReturnValue(new Promise(resolve => { complete = resolve; }));
    vi.mocked(bridge.list_devices).mockResolvedValueOnce({ currentDeviceId: "self", devices: [
      { id: "self", name: "Browser", kind: "browser", role: "device", revoked: false },
    ] }).mockRejectedValueOnce(new Error("roster unavailable"));
    render(<DevicesSettings browserHost unlocked ownerPromotionSupported />);
    fireEvent.click(await screen.findByRole("button", { name: peppyCopy.owner_promotion_submit }));
    const input = screen.getByLabelText(peppyCopy.passphrase_field);
    fireEvent.change(input, { target: { value: "secret phrase" } });
    fireEvent.submit(document.querySelector("#devices-promote-owner-form")!);
    expect(input).toBeDisabled();
    expect(input).toHaveValue("");
    await act(async () => complete({ outcome: "promoted" }));
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.owner_promotion_submit }));
    expect(screen.getByLabelText(peppyCopy.passphrase_field)).toHaveValue("");
  });

  it("keeps the status live region mounted after the current device becomes an owner", async () => {
    bridge.enrollment_promote_owner = vi.fn().mockResolvedValue({ outcome: "promoted" });
    vi.mocked(bridge.list_devices).mockResolvedValueOnce({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "device", revoked: false },
    ] }).mockResolvedValueOnce({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
    ] });
    render(<DevicesSettings unlocked ownerPromotionSupported />);
    const button = await screen.findByRole("button", { name: peppyCopy.owner_promotion_submit });
    const status = document.querySelector("#devices-owner-promotion-status");
    expect(status).toHaveAttribute("role", "status");
    expect(status).toBeEmptyDOMElement();
    fireEvent.click(button);
    await waitFor(() => expect(status).toHaveTextContent(peppyCopy.owner_promotion_success));
    expect(document.querySelector("#devices-owner-promotion")).toBeNull();
    expect(document.querySelector("#devices-owner-promotion-status")).toBe(status);
  });

  it("renames active devices, including this device, and refreshes the roster", async () => {
    render(<DevicesSettings />);
    const opener = await screen.findByRole("button", { name: "Rename This Mac" });
    expect(screen.getByRole("button", { name: "Rename Pixel 8" })).toBeEnabled();
    expect(document.querySelector("#device-rename-old")).toBeNull();
    fireEvent.click(opener);
    const input = screen.getByLabelText("Device name");
    expect(input).toHaveValue("This Mac");
    expect(screen.getByRole("button", { name: "Save name" })).toBeDisabled();
    fireEvent.change(input, { target: { value: "  New Mac  " } });
    fireEvent.click(screen.getByRole("button", { name: "Save name" }));
    await waitFor(() => expect(bridge.rename_device).toHaveBeenCalledWith("self", "New Mac"));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(bridge.list_devices).toHaveBeenCalledTimes(2);
  });

  it.each([
    [" ", "Enter a name."],
    ["😀".repeat(33), "Use 128 bytes or fewer. Emoji and non-Latin characters count for more than one."],
    ["name\u0001", "Names can't contain line breaks or control characters."],
  ])("validates device names", async (value, message) => {
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Rename This Mac" }));
    const input = screen.getByLabelText("Device name");
    fireEvent.change(input, { target: { value } });
    fireEvent.click(screen.getByRole("button", { name: "Save name" }));
    expect(screen.getByRole("alert")).toHaveTextContent(message);
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(bridge.rename_device).not.toHaveBeenCalled();
  });

  it.each([
    ["invalid_device_name", "Enter a valid name."],
    ["invalid_bearer", "This device's sign-in expired. Reconnect it, then try again."],
    ["app-locked", "Unlock Peppy to rename a device."],
    ["app_lock", "Unlock Peppy to rename a device."],
    ["operation_not_permitted", "Renaming isn't available for this account right now."],
    ["unknown", "Couldn't rename the device. Try again."],
    ["offline", "Server offline. Renaming is unavailable."],
  ])("shows rename error %s", async (code, message) => {
    vi.mocked(bridge.rename_device).mockRejectedValue({ code });
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Rename This Mac" }));
    fireEvent.change(screen.getByLabelText("Device name"), { target: { value: "New name" } });
    fireEvent.click(screen.getByRole("button", { name: "Save name" }));
    expect(await screen.findByText(message)).toBeInTheDocument();
    if (code === "offline") expect(screen.getByRole("button", { name: "Save name" })).toBeDisabled();
  });

  it.each([
    ["device_already_revoked", "This device was removed, so it can't be renamed."],
    ["device_not_found", "This device is no longer in the roster."],
  ])("reloads after rename error %s", async (code, message) => {
    vi.mocked(bridge.rename_device).mockRejectedValue({ code });
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Rename This Mac" }));
    fireEvent.change(screen.getByLabelText("Device name"), { target: { value: "New name" } });
    fireEvent.click(screen.getByRole("button", { name: "Save name" }));
    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(bridge.list_devices).toHaveBeenCalledTimes(2);
  });

  it("keeps the rename dialog open when the server goes offline", async () => {
    const { rerender } = render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Rename This Mac" }));
    fireEvent.change(screen.getByLabelText("Device name"), { target: { value: "New name" } });
    rerender(<DevicesSettings serverOffline />);
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save name" })).toBeDisabled();
  });

  it("reports a roster reload failure after a successful rename", async () => {
    vi.mocked(bridge.list_devices).mockReset().mockResolvedValueOnce({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
    ] }).mockRejectedValueOnce(new Error("reload failed"));
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Rename This Mac" }));
    fireEvent.change(screen.getByLabelText("Device name"), { target: { value: "New name" } });
    fireEvent.click(screen.getByRole("button", { name: "Save name" }));
    expect(await screen.findByText("The device was renamed, but the latest roster could not be loaded.")).toBeInTheDocument();
  });

  it("keeps the latest StrictMode load when responses resolve out of order", async () => {
    const firstLoad = deferredRoster();
    const secondLoad = deferredRoster();
    vi.mocked(bridge.list_devices)
      .mockReset()
      .mockReturnValueOnce(firstLoad.promise)
      .mockReturnValueOnce(secondLoad.promise);
    render(<StrictMode><DevicesSettings /></StrictMode>);
    await waitFor(() => expect(bridge.list_devices).toHaveBeenCalledTimes(2));

    await act(async () => secondLoad.resolve({ currentDeviceId: "new", devices: [
      { id: "new", name: "Latest device", kind: "desktop", role: "owner", revoked: false },
    ] }));
    expect(screen.getByText("Latest device")).toBeInTheDocument();

    await act(async () => firstLoad.resolve({ currentDeviceId: "old", devices: [
      { id: "old", name: "Stale device", kind: "desktop", role: "owner", revoked: false },
    ] }));
    expect(screen.getByText("Latest device")).toBeInTheDocument();
    expect(screen.queryByText("Stale device")).not.toBeInTheDocument();
  });

  it("ignores a load response after unmount", async () => {
    const pendingLoad = deferredRoster();
    vi.mocked(bridge.list_devices).mockReset().mockReturnValue(pendingLoad.promise);
    const { unmount } = render(<DevicesSettings />);
    unmount();

    await act(async () => pendingLoad.resolve({ currentDeviceId: "self", devices: [] }));

    expect(screen.queryByText("self")).not.toBeInTheDocument();
    expect(bridge.list_devices).toHaveBeenCalledOnce();
  });

  it("does not move focus when the settings section mounts", async () => {
    render(<><button autoFocus>Settings navigation</button><DevicesSettings /></>);

    expect(await screen.findByText("This Mac")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Settings navigation" })).toHaveFocus();
  });

  it("does not show an add-device action without a callback", () => {
    render(<DevicesSettings />);

    expect(screen.queryByRole("button", { name: "Add new device" })).not.toBeInTheDocument();
  });

  it("calls the add-device callback", () => {
    const onAddDevice = vi.fn();
    render(<DevicesSettings unlocked onAddDevice={onAddDevice} />);

    const addDevice = screen.getByRole("button", { name: "Add new device" });
    expect(addDevice).toBeEnabled();
    fireEvent.click(addDevice);
    expect(onAddDevice).toHaveBeenCalledOnce();
  });

  it.each([
    [{ serverOffline: true, unlocked: true }, "Unavailable while offline."],
    [{ unlocked: false }, "Unlock Peppy to add a device."],
    [{ unlocked: true, accountReadOnly: true }, "Adding devices is paused while the account is read-only."],
    [{ serverOffline: true, unlocked: false, accountReadOnly: true }, "Unavailable while offline."],
    [{ unlocked: false, accountReadOnly: true }, "Unlock Peppy to add a device."],
  ])("disables adding a device when unavailable (%j)", (props, note) => {
    render(<DevicesSettings {...props} onAddDevice={vi.fn()} />);

    const addDevice = screen.getByRole("button", { name: "Add new device" });
    const addDeviceNote = screen.getByText(note);
    expect(addDevice).toBeDisabled();
    expect(addDeviceNote).toHaveAttribute("id", "devices-add-device-note");
    expect(addDevice).toHaveAttribute("aria-describedby", "devices-add-device-note");
  });

  it("keeps current and last owner devices from removal", async () => {
    render(<DevicesSettings />);
    expect(await screen.findByText("This Mac")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Remove This Mac" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Remove Pixel 8" })).toBeEnabled();
  });

  it("cancels a removal dialog and restores focus", async () => {
    render(<DevicesSettings />);
    const remove = await screen.findByRole("button", { name: "Remove Pixel 8" });
    fireEvent.click(remove);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(document.activeElement).toBe(remove);
    expect(bridge.revoke_device).not.toHaveBeenCalled();
  });

  it("focuses the dialog heading, traps Tab, and closes on Escape", async () => {
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
    const heading = screen.getByRole("heading", { name: "Remove Pixel 8?" });
    expect(heading).toHaveFocus();
    fireEvent.keyDown(heading, { key: "Tab", shiftKey: true });
    expect(screen.getByRole("button", { name: "Remove device" })).toHaveFocus();
    fireEvent.keyDown(screen.getByRole("button", { name: "Remove device" }), { key: "Tab" });
    expect(heading).toHaveFocus();
    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("reports an offline revoke response without immediately reconciling", async () => {
    vi.mocked(bridge.revoke_device).mockRejectedValue({ code: "offline", message: "Offline" });
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove device" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The device may not have been removed because the server is offline. The list refreshes when Peppy reconnects, or you can retry now.");
    expect(bridge.list_devices).toHaveBeenCalledTimes(1);
  });

  it("mentions a failed roster reconciliation after an uncertain revoke response", async () => {
    vi.mocked(bridge.revoke_device).mockRejectedValue({ code: "server-response", message: "Lost response" });
    vi.mocked(bridge.list_devices)
      .mockResolvedValueOnce({ currentDeviceId: "self", devices: [
        { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
        { id: "phone", name: "Pixel 8", kind: "android", role: "owner", revoked: false },
      ] })
      .mockRejectedValueOnce(new Error("Offline"));
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove device" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("outcome is unknown. The roster was reloaded to check it. The latest roster could not be loaded.");
  });

  it("keeps a non-owner viewer read-only", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This browser", kind: "browser", role: "device", revoked: false },
      { id: "owner", name: "Owner phone", kind: "android", role: "owner", revoked: false },
    ] });
    render(<DevicesSettings />);
    expect(await screen.findByText("Only an owner can remove another device.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Remove Owner phone" })).not.toBeInTheDocument();
  });

  it("maps a last-owner server rejection after reloading", async () => {
    vi.mocked(bridge.revoke_device).mockRejectedValue({ code: "last_active_owner", message: "ignored" });
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove device" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("At least one active owner must remain.");
  });

  it("moves an accepted removal into history and returns focus to the settings heading", async () => {
    vi.mocked(bridge.list_devices)
      .mockResolvedValueOnce({ currentDeviceId: "self", devices: [
        { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
        { id: "phone", name: "Pixel 8", kind: "android", role: "owner", revoked: false },
      ] })
      .mockResolvedValueOnce({ currentDeviceId: "self", devices: [
        { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
        { id: "phone", name: "Pixel 8", kind: "android", role: "owner", revoked: true },
      ] });
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove device" }));
    await waitFor(() => expect(screen.getByText("Previously removed")).toBeInTheDocument());
    await waitFor(() => expect(screen.getByRole("heading", { name: "Devices" })).toHaveFocus());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("keeps the roster visible when accepted removal cannot reload", async () => {
    vi.mocked(bridge.revoke_device).mockResolvedValue(undefined);
    vi.mocked(bridge.list_devices)
      .mockResolvedValueOnce({ currentDeviceId: "self", devices: [
        { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
        { id: "phone", name: "Pixel 8", kind: "android", role: "owner", revoked: false },
      ] })
      .mockRejectedValueOnce(new Error("Offline"));
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove device" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("accepted, but the latest roster could not be loaded");
    expect(screen.getByRole("button", { name: "Remove Pixel 8" })).toBeEnabled();

    fireEvent.click(screen.getByRole("button", { name: "Retry loading devices" }));

    await waitFor(() => expect(bridge.list_devices).toHaveBeenCalledTimes(3));
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(screen.queryByRole("button", { name: "Retry loading devices" })).not.toBeInTheDocument();
  });

  it("keeps the dialog open and focused while a removal is pending", async () => {
    const showModal = vi.fn(function (this: HTMLDialogElement) { this.open = true; });
    const close = vi.fn(function (this: HTMLDialogElement) { this.open = false; });
    const originalShowModal = HTMLDialogElement.prototype.showModal;
    const originalClose = HTMLDialogElement.prototype.close;
    HTMLDialogElement.prototype.showModal = showModal;
    HTMLDialogElement.prototype.close = close;
    vi.mocked(bridge.revoke_device).mockReturnValue(new Promise<void>(() => undefined));
    const { unmount } = render(<DevicesSettings />);
    try {
      fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
      const heading = screen.getByRole("heading", { name: "Remove Pixel 8?" });
      expect(heading).toHaveFocus();
      fireEvent.click(screen.getByRole("button", { name: "Remove device" }));
      await waitFor(() => expect(bridge.revoke_device).toHaveBeenCalledWith("phone"));
      fireEvent.keyDown(document, { key: "Escape" });
      expect(showModal).toHaveBeenCalledTimes(1);
      expect(close).not.toHaveBeenCalled();
      expect(screen.getByRole("dialog")).toBeInTheDocument();
      expect(heading).toHaveFocus();
      expect(screen.getByRole("button", { name: "Remove device" })).toBeDisabled();
      expect(screen.getByRole("button", { name: "Cancel" })).toBeDisabled();
    } finally {
      unmount();
      HTMLDialogElement.prototype.showModal = originalShowModal;
      HTMLDialogElement.prototype.close = originalClose;
    }
  });

  it("explains a roster that does not list this device without naming a role", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "ghost", devices: [
      { id: "phone", name: "Pixel 8", kind: "android", role: "owner", revoked: false },
    ] });
    render(<DevicesSettings />);
    expect(await screen.findByText("This device is not listed in the roster.")).toBeInTheDocument();
    expect(screen.queryByText("Only an owner can remove another device.")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Remove Pixel 8" })).not.toBeInTheDocument();
  });

  it("binds delayed presence to its device metadata badge", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
      { id: "phone", name: "Pixel 8", kind: "android", role: "owner", revoked: false, presence: { state: "seen", last_seen_age_seconds: 300 }, wakeRoute: true },
    ] });
    render(<DevicesSettings />);
    await screen.findByText("Pixel 8");
    const phone = document.querySelector('[data-device-id="phone"]')!;
    expect(phone.querySelector('[data-device-badge="platform"]')).toHaveTextContent("Android");
    expect(phone.querySelector('[data-device-badge="role"]')).toHaveTextContent("Owner");
    expect(phone.querySelector('[data-device-badge="enrollment"]')).toHaveTextContent("Active");
    expect(phone.querySelector('[data-device-badge="current"]')).not.toBeInTheDocument();
    expect(phone.querySelector('[data-device-badge="presence"]')).toHaveAttribute("data-presence-state", "delayed");
    expect(phone.querySelector('[data-device-badge="presence"]')).toHaveTextContent("Last seen 5m ago");
  });

  it("shows the setting-up badge and note only for a connected, unrevoked phone", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
      { id: "importing", name: "Pixel 8", kind: "android", role: "gateway", revoked: false, presence: { state: "connected", last_seen_age_seconds: 0 }, settingUp: true },
      { id: "stale", name: "Galaxy", kind: "android", role: "gateway", revoked: false, presence: { state: "seen", last_seen_age_seconds: 300 }, settingUp: true },
      { id: "removed", name: "Old phone", kind: "android", role: "gateway", revoked: true, presence: { state: "connected", last_seen_age_seconds: 0 }, settingUp: true },
    ] });
    render(<DevicesSettings />);
    await screen.findByText("Pixel 8");

    const importing = document.querySelector('[data-device-id="importing"]')!;
    const badge = importing.querySelector('[data-device-badge="setup"]');
    expect(badge).toHaveTextContent("Setting up");
    expect(badge).toHaveAttribute("data-setup-state", "importing");
    expect(importing.querySelector('[data-device-badge="presence"]')).toHaveTextContent("Connected");
    expect(importing.querySelector("[data-device-setup-note]")).toHaveTextContent("It can't send texts until this finishes.");

    expect(document.querySelector('[data-device-id="stale"] [data-device-badge="setup"]')).not.toBeInTheDocument();
    expect(document.querySelector('[data-device-id="stale"] [data-device-setup-note]')).not.toBeInTheDocument();
    expect(document.querySelector('[data-device-id="removed"] [data-device-badge="setup"]')).not.toBeInTheDocument();
    expect(document.querySelector('[data-device-id="removed"] [data-device-setup-note]')).not.toBeInTheDocument();
  });

  it("explains texts waiting on a removed gateway only in its remove dialog", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
      { id: "phone", name: "Pixel 8", kind: "android", role: "gateway", revoked: false },
      { id: "tablet", name: "Old tablet", kind: "android", role: "device", revoked: false },
    ] });
    render(<DevicesSettings />);
    await screen.findByText("Pixel 8");

    fireEvent.click(screen.getByRole("button", { name: "Remove Pixel 8" }));
    expect(await screen.findByText(peppyCopy.devices_remove_gateway_note)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByText(peppyCopy.devices_remove_gateway_note)).not.toBeInTheDocument());

    fireEvent.click(screen.getByRole("button", { name: "Remove Old tablet" }));
    expect(await screen.findByRole("dialog", { name: "Remove Old tablet?" })).toBeInTheDocument();
    expect(screen.queryByText(peppyCopy.devices_remove_gateway_note)).not.toBeInTheDocument();
  });

  it("shows current and unknown device details as separate badges", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "Unknown desktop", kind: "unrecognized", role: "unknown", revoked: false },
    ] });
    render(<DevicesSettings />);
    await screen.findByText("Unknown desktop");
    const currentDevice = document.querySelector('[data-device-id="self"]')!;
    expect(currentDevice.querySelector('[data-device-badge="platform"]')).toHaveTextContent("Unknown platform");
    expect(currentDevice.querySelector('[data-device-badge="role"]')).toHaveTextContent("Unknown role");
    expect(currentDevice.querySelector('[data-device-badge="enrollment"]')).toHaveTextContent("Active");
    expect(currentDevice.querySelector('[data-device-badge="current"]')).toHaveTextContent("This device");
    expect(currentDevice.querySelector('[data-device-badge="presence"]')).toHaveAttribute("data-presence-state", "unknown");
  });

  it("binds connected and never presence only to active device badges", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false, presence: { state: "connected", last_seen_age_seconds: 0 } },
      { id: "never", name: "Browser", kind: "browser", role: "device", revoked: false, presence: { state: "never", last_seen_age_seconds: null } },
    ] });
    render(<DevicesSettings />);
    await screen.findByText("This Mac");
    expect(document.querySelector('[data-device-id="self"] [data-device-badge="presence"]')).toHaveAttribute("data-presence-state", "connected");
    expect(document.querySelector('[data-device-id="self"] [data-device-badge="presence"]')).toHaveTextContent("Connected");
    expect(document.querySelector('[data-device-id="never"] [data-device-badge="presence"]')).toHaveAttribute("data-presence-state", "never");
    expect(document.querySelector('[data-device-id="never"] [data-device-badge="presence"]')).toHaveTextContent("Never connected");
  });

  it("omits live presence from removed device details", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
      { id: "old", name: "Old phone", kind: "ios", role: "owner", revoked: true, presence: { state: "connected", last_seen_age_seconds: 0 } },
    ] });
    render(<DevicesSettings />);
    await screen.findByText("This Mac");
    const removedDevice = document.querySelector('[data-device-id="old"]')!;
    expect(removedDevice.querySelector('[data-device-badge="enrollment"]')).toHaveTextContent("Removed");
    expect(removedDevice.querySelector('[data-device-badge="presence"]')).not.toBeInTheDocument();
  });

  it("keeps a loaded roster when a later load reports the server offline", async () => {
    vi.mocked(bridge.list_devices)
      .mockResolvedValueOnce({ currentDeviceId: "self", devices: [
        { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
        { id: "phone", name: "Pixel 8", kind: "android", role: "owner", revoked: false },
      ] })
      .mockRejectedValueOnce({ code: "offline", message: "Could not reach the configured server." });
    const { rerender } = render(<DevicesSettings serverOffline={false} />);
    expect(await screen.findByText("This Mac")).toBeInTheDocument();
    rerender(<DevicesSettings serverOffline />);
    rerender(<DevicesSettings serverOffline={false} />);
    await waitFor(() => expect(document.querySelector("[data-devices-offline-notice]")).toBeInTheDocument());
    expect(document.querySelector("[data-devices-offline-notice]")).toHaveTextContent("Server offline. Showing the last loaded list; removing devices is unavailable.");
    expect(screen.getByText("This Mac")).toBeInTheDocument();
    expect(screen.queryByText("The device roster could not be loaded.")).not.toBeInTheDocument();
  });

  it("shows an offline empty state after the first load fails", async () => {
    vi.mocked(bridge.list_devices).mockRejectedValue({ code: "offline", message: "Could not reach the configured server." });
    render(<DevicesSettings />);
    await waitFor(() => expect(document.querySelector("[data-devices-offline-notice]")).toHaveTextContent("Server offline. The device list will load when the server is back."));
    expect(screen.getByRole("button", { name: "Retry loading devices" })).toHaveAttribute("id", "devices-retry");
    expect(document.querySelector(".settings-error")).not.toBeInTheDocument();
  });

  it("replaces remove buttons while the server is offline", async () => {
    render(<DevicesSettings serverOffline />);
    expect(await screen.findByText("This Mac")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Remove Pixel 8" })).not.toBeInTheDocument();
    expect(document.querySelector('[data-rename-offline="phone"]')).toHaveTextContent("Unavailable while offline");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("retains the roster after an offline revoke without reloading", async () => {
    vi.mocked(bridge.revoke_device).mockRejectedValue({ code: "offline", message: "Could not reach the configured server." });
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove device" }));
    await waitFor(() => expect(document.querySelector("[data-devices-remove-error]")).toHaveTextContent("The device may not have been removed because the server is offline. The list refreshes when Peppy reconnects, or you can retry now."));
    expect(screen.getByText("This Mac")).toBeInTheDocument();
    expect(bridge.list_devices).toHaveBeenCalledTimes(1);
  });

  it("offers a manual retry when an outage is only seen by a failed revoke", async () => {
    vi.mocked(bridge.revoke_device).mockRejectedValue({ code: "offline", message: "Could not reach the configured server." });
    render(<DevicesSettings serverOffline={false} />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove device" }));
    await waitFor(() => expect(document.querySelector('[data-rename-offline="phone"]')).toBeInTheDocument());

    fireEvent.click(screen.getByRole("button", { name: "Retry loading devices" }));

    expect(await screen.findByRole("button", { name: "Remove Pixel 8" })).toBeEnabled();
    expect(document.querySelector("[data-devices-offline-notice]")).not.toBeInTheDocument();
    expect(document.querySelector("[data-devices-remove-error]")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry loading devices" })).not.toBeInTheDocument();
  });

  it("reloads once when the server returns and restores device removal", async () => {
    const { rerender } = render(<DevicesSettings serverOffline={false} />);
    expect(await screen.findByText("This Mac")).toBeInTheDocument();
    expect(bridge.list_devices).toHaveBeenCalledTimes(1);
    rerender(<DevicesSettings serverOffline />);
    await waitFor(() => expect(document.querySelector("[data-devices-offline-notice]")).toBeInTheDocument());
    rerender(<DevicesSettings serverOffline={false} />);
    await waitFor(() => expect(bridge.list_devices).toHaveBeenCalledTimes(2));
    expect(document.querySelector("[data-devices-offline-notice]")).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Remove Pixel 8" })).toBeEnabled();
    await act(async () => {});
    expect(bridge.list_devices).toHaveBeenCalledTimes(2);
  });

  it("shows a non-offline load error message and preserves the roster", async () => {
    vi.mocked(bridge.list_devices)
      .mockResolvedValueOnce({ currentDeviceId: "self", devices: [
        { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
        { id: "phone", name: "Pixel 8", kind: "android", role: "owner", revoked: false },
      ] })
      .mockRejectedValueOnce({ code: "server-response", message: "Server returned an invalid roster." });
    const { rerender } = render(<DevicesSettings serverOffline={false} />);
    expect(await screen.findByText("This Mac")).toBeInTheDocument();
    rerender(<DevicesSettings serverOffline />);
    rerender(<DevicesSettings serverOffline={false} />);
    expect(await screen.findByRole("alert")).toHaveTextContent("Server returned an invalid roster.");
    expect(screen.getByText("This Mac")).toBeInTheDocument();
  });

  it("uses fallback copy for a non-offline load error without a message", async () => {
    vi.mocked(bridge.list_devices).mockRejectedValue({ code: "server-response" });
    render(<DevicesSettings />);
    expect(await screen.findByRole("alert")).toHaveTextContent("The device roster could not be loaded.");
  });

  it("closes the removal dialog when the server becomes offline", async () => {
    const { rerender } = render(<DevicesSettings serverOffline={false} />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Pixel 8" }));
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    rerender(<DevicesSettings serverOffline />);
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("removes the MCP roster device through the existing revoke dialog", async () => {
    vi.mocked(bridge.list_devices).mockResolvedValue({ currentDeviceId: "self", devices: [
      { id: "self", name: "This Mac", kind: "desktop", role: "owner", revoked: false },
      { id: "mcp-id", name: "Server client", kind: "desktop", role: "device", revoked: false },
    ] });
    vi.mocked(bridge.mcp_status).mockResolvedValue({ vaultId: "11111111-1111-4111-8111-111111111111", available: true, serverOrigin: "https://vault.example", hosted: true, device: { deviceId: "mcp-id", name: "Peppy MCP", state: "online", lastSyncedAt: null, cleanupPending: false } });
    render(<DevicesSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove Peppy MCP" }));
    expect(screen.getByRole("dialog")).toHaveTextContent("fences its grants and device access");
    fireEvent.click(screen.getByRole("button", { name: "Remove device" }));
    await waitFor(() => expect(bridge.revoke_device).toHaveBeenCalledWith("mcp-id"));
  });
});
