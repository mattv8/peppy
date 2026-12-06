import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { createRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import QRCode from "qrcode";
import { bridge } from "../bridge/bridge";
import { ConnectorSignin } from "./ConnectorSignin";
import { linkRiskNotice } from "./connectorDisplay";

// The QR encoder is stubbed: the tests assert the data it is given and the accessible label, never canvas pixels.
vi.mock("qrcode", () => ({ default: { toCanvas: vi.fn(() => Promise.resolve()) } }));

const network = { id: "fake", name: "WhatsApp" };

it("requires acceptance before starting WhatsApp sign-in", async () => {
  const start = vi.spyOn(bridge, "connector_login_start").mockImplementation(() => new Promise(() => {}));
  const { container } = render(<ConnectorSignin network={{ id: "whatsapp", name: "WhatsApp" }} opener={createRef<HTMLElement>()} onSignedIn={vi.fn()} onClose={vi.fn()} />);
  expect(container.querySelector('[data-signin-step="notice"]')).not.toBeNull();
  expect(document.getElementById("connector-signin-notice-text")).toHaveTextContent(linkRiskNotice("whatsapp")!.body);
  expect(start).not.toHaveBeenCalled();
  expect(document.getElementById("connector-signin-title")).toHaveFocus();
  expect(document.getElementById("connector-signin")).toHaveAttribute("aria-describedby", "connector-signin-notice-title connector-signin-notice-text");
  act(() => (document.getElementById("connector-signin-notice-continue") as HTMLButtonElement).click());
  expect(document.getElementById("connector-signin-title")).toHaveFocus();
  expect(start).toHaveBeenCalledTimes(1);
});

it("does not start or cancel when dismissing a reauthentication notice", () => {
  const start = vi.spyOn(bridge, "connector_login_start");
  const cancel = vi.spyOn(bridge, "connector_login_cancel");
  const onClose = vi.fn();
  const account = { accountId: "a", network: "whatsapp", displayName: "Alice", state: "bad_credentials" } as NonNullable<React.ComponentProps<typeof ConnectorSignin>["reauthAccount"]>;
  render(<ConnectorSignin network={{ id: "whatsapp", name: "WhatsApp" }} reauthAccount={account} opener={createRef<HTMLElement>()} onSignedIn={vi.fn()} onClose={onClose} />);
  expect(document.getElementById("connector-signin-body")).toHaveAttribute("data-signin-step", "notice");
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(onClose).toHaveBeenCalledOnce();
  expect(start).not.toHaveBeenCalled();
  expect(cancel).not.toHaveBeenCalled();
});

it("does not repeat the notice when retrying a failed sign-in", async () => {
  const start = vi.spyOn(bridge, "connector_login_start").mockRejectedValue(new Error("failed"));
  render(<ConnectorSignin network={{ id: "whatsapp", name: "WhatsApp" }} opener={createRef<HTMLElement>()} onSignedIn={vi.fn()} onClose={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  await flush();
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  await flush();
  expect(start).toHaveBeenCalledTimes(2);
  expect(document.getElementById("connector-signin-body")).toHaveAttribute("data-signin-step", "failed");
});

/** A relay response the test releases by hand, so the poll loop never races real time. */
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(next => { resolve = next; });
  return { promise, resolve };
}

/** Lets pending microtasks (mock resolutions, effects, state updates) run to completion. */
const flush = () => act(async () => {
  for (let turn = 0; turn < 10; turn += 1) await Promise.resolve();
});

const renderSignin = () => {
  const onSignedIn = vi.fn();
  const onClose = vi.fn();
  const opener = createRef<HTMLElement | null>() as { current: HTMLElement | null };
  const view = render(<ConnectorSignin network={network} opener={opener} onSignedIn={onSignedIn} onClose={onClose} />);
  return { ...view, onSignedIn, onClose };
};

beforeEach(() => {
  vi.useFakeTimers();
  vi.mocked(QRCode.toCanvas).mockClear();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("ConnectorSignin", () => {
  it("does not cancel a late start against a replacement session after unmount", async () => {
    const started = deferred<{ loginId: string }>();
    vi.spyOn(bridge, "connector_login_start").mockImplementation(() => started.promise);
    const cancel = vi.spyOn(bridge, "connector_login_cancel").mockResolvedValue(undefined);
    let current = true;
    const view = render(<ConnectorSignin network={network} opener={createRef<HTMLElement>()} onSignedIn={vi.fn()} onClose={vi.fn()} isCurrent={() => current} />);
    fireEvent.click(view.getByRole("button", { name: "Cancel" }));
    current = false;
    view.unmount();
    started.resolve({ loginId: "login-late" });
    await flush();
    expect(cancel).not.toHaveBeenCalled();
  });
  it("draws the QR step on a canvas and completes when the relay reports the account", async () => {
    const expiresAt = new Date(Date.now() + 60_000).toISOString();
    const completion = deferred<{ steps: { seq: number; step: { type: "complete"; accountId: string; displayName: string } }[] }>();
    vi.spyOn(bridge, "connector_login_start").mockResolvedValue({ loginId: "login-1" });
    const steps = vi.spyOn(bridge, "connector_login_steps")
      .mockResolvedValueOnce({ steps: [{ seq: 1, step: { type: "display_qr", data: "qr-data", expiresAt } }] })
      .mockImplementationOnce(() => completion.promise);
    const { container, onSignedIn, getByText } = renderSignin();
    await flush();

    // The second poll stays pending until the test has checked the QR step, so the relay cannot skip ahead.
    expect(QRCode.toCanvas).toHaveBeenCalledWith(expect.any(HTMLCanvasElement), "qr-data", expect.anything());
    expect(container.querySelector("#connector-signin-qr")).toHaveAttribute("aria-label", "Sign-in code for WhatsApp. Scan it with WhatsApp on your phone.");
    expect(container.querySelector("#connector-signin-qr")).not.toHaveAttribute("src");
    expect(steps).toHaveBeenNthCalledWith(2, { loginId: "login-1", after: 1 });

    completion.resolve({ steps: [{ seq: 2, step: { type: "complete", accountId: "wa-morgan", displayName: "Morgan Lee" } }] });
    await flush();

    expect(getByText("Signed in as Morgan Lee")).toBeInTheDocument();
    expect(onSignedIn).toHaveBeenCalledWith("Morgan Lee");
    expect(container.querySelector("#connector-signin-body")).toHaveAttribute("data-signin-step", "complete");
  });

  it("sends login_cancel with the open login when the person cancels", async () => {
    vi.spyOn(bridge, "connector_login_start").mockResolvedValue({ loginId: "login-2" });
    const steps = vi.spyOn(bridge, "connector_login_steps").mockImplementation(() => deferred<{ steps: [] }>().promise);
    const cancel = vi.spyOn(bridge, "connector_login_cancel").mockResolvedValue(undefined);
    const { getByRole, onClose } = renderSignin();
    await flush();

    expect(steps).toHaveBeenCalledWith({ loginId: "login-2", after: 0 });
    fireEvent.click(getByRole("button", { name: "Cancel" }));
    await flush();

    expect(cancel).toHaveBeenCalledWith({ loginId: "login-2" });
    expect(onClose).toHaveBeenCalled();
  });

  it("offers the network's sign-in flows and starts the one picked", async () => {
    const start = vi.spyOn(bridge, "connector_login_start").mockImplementation(() => deferred<{ loginId: string }>().promise);
    const flows = [
      { id: "qr", kind: "qr" as const, label: "Scan a QR code" },
      { id: "code", kind: "code" as const, label: "Use a pairing code" },
      { id: "input", kind: "input" as const, label: "Phone and password" },
    ];
    const { container, getByRole } = render(
      <ConnectorSignin network={{ id: "whatsapp", name: "WhatsApp", loginFlows: flows }} opener={createRef<HTMLElement | null>() as { current: HTMLElement | null }} onSignedIn={vi.fn()} onClose={vi.fn()} />,
    );
    fireEvent.click(getByRole("button", { name: "Continue" }));
    await flush();

    expect(container.querySelector("#connector-signin-body")).toHaveAttribute("data-signin-step", "choose");
    expect(getByRole("group", { name: "How do you want to sign in?" })).toBeInTheDocument();
    expect(start).not.toHaveBeenCalled();
    fireEvent.click(getByRole("radio", { name: /Use a pairing code/ }));
    fireEvent.click(getByRole("button", { name: "Continue" }));
    await flush();

    expect(start).toHaveBeenCalledWith({ network: "whatsapp", flow: "code" });
    expect(container.querySelector("#connector-signin-body")).toHaveAttribute("data-signin-step", "starting");
  });

  it.each([
    { flows: [], expected: "qr" },
    { flows: [{ id: "code", kind: "code" as const, label: "Phone" }], expected: "code" },
  ])("starts $expected directly when no choice is needed", async ({ flows, expected }) => {
    const start = vi.spyOn(bridge, "connector_login_start").mockImplementation(() => deferred<{ loginId: string }>().promise);
    render(<ConnectorSignin network={{ id: "fake", name: "WhatsApp", loginFlows: flows }} opener={createRef<HTMLElement | null>() as { current: HTMLElement | null }} onSignedIn={vi.fn()} onClose={vi.fn()} />);
    await flush();
    expect(start).toHaveBeenCalledWith({ network: "fake", flow: expected });
    expect(screen.queryByRole("group", { name: "How do you want to sign in?" })).not.toBeInTheDocument();
  });

  it("renders each flow as an option card with its title and description on separate lines", async () => {
    vi.spyOn(bridge, "connector_login_start").mockImplementation(() => deferred<{ loginId: string }>().promise);
    const flows = [
      { id: "qr", kind: "qr" as const, label: "Scan a QR code" },
      { id: "code", kind: "code" as const, label: "Use a pairing code" },
    ];
    const { container } = render(
      <ConnectorSignin network={{ id: "whatsapp", name: "WhatsApp", loginFlows: flows }} opener={createRef<HTMLElement | null>() as { current: HTMLElement | null }} onSignedIn={vi.fn()} onClose={vi.fn()} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    await flush();

    const list = container.querySelector("#connector-signin-flow-options");
    expect(list).toHaveClass("settings-option-card-list");
    const options = list!.querySelectorAll("label[data-option]");
    expect(options).toHaveLength(2);
    for (const option of options) {
      const [title, description] = option.querySelectorAll(":scope > span");
      expect(option.querySelectorAll(":scope > span")).toHaveLength(2);
      expect(title).not.toHaveAttribute("id");
      const radio = option.querySelector("input[type=radio]")!;
      expect(radio).toHaveAttribute("aria-describedby", description!.id);
      expect(description!.id).toMatch(/^connector-signin-flow-.+-desc$/);
    }
    expect(options[1]!.querySelector(":scope > span + span")).toHaveTextContent("Type a code into WhatsApp on your phone instead.");
  });

  it("shows the success check at 28px when the sign-in completes (ux §8)", async () => {
    vi.spyOn(bridge, "connector_login_start").mockResolvedValue({ loginId: "login-ok" });
    vi.spyOn(bridge, "connector_login_steps").mockResolvedValue({ steps: [{ seq: 1, step: { type: "complete", accountId: "wa-morgan", displayName: "Morgan Lee" } }] });
    const { container, getByText } = renderSignin();
    await flush();

    expect(getByText("Signed in as Morgan Lee")).toBeInTheDocument();
    expect(container.querySelector("#connector-signin-success svg")).toHaveAttribute("width", "28");
    // CheckCircle is lucide's CircleCheck (class lucide-circle-check-big).
    expect(container.querySelector("#connector-signin-success svg")).toHaveClass("lucide-circle-check-big");
  });

  it("cancels a login that starts after Cancel was pressed, and never shows its code", async () => {
    const started = deferred<{ loginId: string }>();
    vi.spyOn(bridge, "connector_login_start").mockImplementation(() => started.promise);
    // A long poll that stays open, as the relay does; a resolved empty list would spin the poll loop forever.
    const steps = vi.spyOn(bridge, "connector_login_steps").mockImplementation(() => deferred<{ steps: [] }>().promise);
    const cancel = vi.spyOn(bridge, "connector_login_cancel").mockResolvedValue(undefined);
    const { getByRole, container, onClose } = renderSignin();
    await flush();

    fireEvent.click(getByRole("button", { name: "Cancel" }));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(cancel).not.toHaveBeenCalled(); // no login id exists yet

    started.resolve({ loginId: "login-late" });
    await flush();

    expect(cancel).toHaveBeenCalledWith({ loginId: "login-late" });
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(steps).not.toHaveBeenCalled();
    expect(container.querySelector("#connector-signin-body")).toHaveAttribute("data-signin-step", "starting");
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("shows the host failure copy for a rejected sign-in", async () => {
    vi.spyOn(bridge, "connector_login_start").mockResolvedValue({ loginId: "login-3" });
    vi.spyOn(bridge, "connector_login_steps").mockResolvedValue({ steps: [{ seq: 1, step: { type: "failed", code: "rejected" } }] });
    const { getByRole } = renderSignin();
    await flush();

    const alert = getByRole("alert");
    expect(alert).toHaveTextContent("WhatsApp didn't accept the sign-in");
    expect(alert).toHaveTextContent("Check your phone and try again.");
  });
});
