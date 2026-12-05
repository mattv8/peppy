import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConversationSource } from "@peppy/generated/conversation";
import { NetworkBadge, NetworkRoute } from "./NetworkRoute";
import { NetworkPlaceholder } from "./NetworkPlaceholder";

const whatsapp: ConversationSource = { kind: "network", network: "whatsapp", accountId: "acct-1", label: "WhatsApp" };
const signIn = vi.fn();
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

describe("network identity", () => {
  it("labels the header badge with the network and its sync source", () => {
    const { container } = render(<NetworkBadge source={whatsapp} />);
    const badge = container.querySelector("#conversation-network-badge")!;
    expect(badge).toHaveAttribute("data-network", "whatsapp");
    expect(badge).toHaveTextContent("WhatsApp");
    expect(badge).toHaveAttribute("title", "Synced from WhatsApp");
  });

  it("shows the composer route as a button naming the network", () => {
    const { container } = render(<NetworkRoute source={whatsapp} onSignIn={signIn} />);
    const route = container.querySelector("#network-route")!;
    expect(route).toHaveAttribute("aria-label", "Sends through");
    expect(route.querySelector('[data-route-badge="network"]')).toHaveTextContent("WhatsApp");
    expect(route.querySelector("button")).toBeInTheDocument();
  });

  it("names the account and its state on the route", () => {
    const { container } = render(<NetworkRoute source={{ ...whatsapp, accountState: "logged_out", accountLabel: "Alex Rivera" }} onSignIn={signIn} />);
    const route = container.querySelector("#network-route")!;
    expect(route).toHaveAttribute("data-account-state", "logged_out");
    expect(route.querySelector('[data-route-badge="account"]')).toHaveTextContent("Alex Rivera");
    expect(route.querySelector('[data-route-badge="status"]')).toBeNull();
    expect(route.querySelector("[data-route-status-dot]")).toHaveAttribute("data-account-state", "logged_out");
    expect(screen.getByRole("button", { name: "WhatsApp Alex Rivera, Signed out" })).toHaveAttribute("title", "WhatsApp Alex Rivera, Signed out");
  });

  it("omits the status dot when the connector reports no state", () => {
    const { container } = render(<NetworkRoute source={whatsapp} onSignIn={signIn} />);
    expect(container.querySelector("[data-route-status-dot]")).toBeNull();
  });

  it.each(["connected", "connecting", "paused", "logged_out", "bad_credentials"] as const)("renders the %s dot", (accountState) => {
    const { container } = render(<NetworkRoute source={{ ...whatsapp, accountState }} onSignIn={signIn} />);
    expect(container.querySelector("[data-route-status-dot]")).toHaveAttribute("data-account-state", accountState);
  });

  it("opens details and closes with Escape, restoring focus", () => {
    render(<NetworkRoute source={{ ...whatsapp, accountState: "connected", accountLabel: "Alex Rivera" }} onSignIn={signIn} />);
    const button = screen.getByRole("button");
    fireEvent.click(button);
    expect(button).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(button).toHaveFocus();
  });

  it("closes details on outside click", () => {
    render(<NetworkRoute source={whatsapp} onSignIn={signIn} />);
    fireEvent.click(screen.getByRole("button"));
    fireEvent.pointerDown(document.body);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("runs the sign-in action", () => {
    const onSignIn = vi.fn();
    render(<NetworkRoute source={{ ...whatsapp, accountState: "logged_out" }} onSignIn={onSignIn} />);
    fireEvent.click(screen.getByRole("button"));
    fireEvent.click(screen.getByRole("button", { name: "Sign in again" }));
    expect(onSignIn).toHaveBeenCalledOnce();
  });

  it("focuses the chip on mouse open and closes on Escape", () => {
    render(<NetworkRoute source={{ ...whatsapp, accountState: "logged_out" }} onSignIn={signIn} />);
    const chip = screen.getByRole("button");
    fireEvent.mouseDown(chip, { button: 0 });
    fireEvent.click(chip, { detail: 1 });
    expect(chip).toHaveFocus();
    fireEvent.keyDown(chip, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("closes on a mouse click of the chip after keyboard open", () => {
    render(<NetworkRoute source={{ ...whatsapp, accountState: "logged_out" }} onSignIn={signIn} />);
    const chip = screen.getByRole("button");
    chip.focus();
    fireEvent.click(chip, { detail: 0 });
    expect(screen.getByRole("button", { name: "Sign in again" })).toHaveFocus();
    fireEvent.mouseDown(chip, { button: 0 });
    fireEvent.click(chip, { detail: 1 });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("prevents popover mousedown from moving keyboard focus", () => {
    render(<NetworkRoute source={{ ...whatsapp, accountState: "logged_out" }} onSignIn={signIn} />);
    fireEvent.click(screen.getByRole("button"), { detail: 0 });
    const action = screen.getByRole("button", { name: "Sign in again" });
    expect(fireEvent.mouseDown(screen.getByRole("dialog"))).toBe(false);
    expect(action).toHaveFocus();
    expect(screen.getByRole("dialog")).toBeInTheDocument();
  });

  it("focuses the action on keyboard open and returns to the trigger on Escape", () => {
    render(<NetworkRoute source={{ ...whatsapp, accountLabel: "Rivera Bakery", accountState: "logged_out" }} onSignIn={signIn} />);
    const chip = screen.getByRole("button", { name: "WhatsApp Rivera Bakery, Signed out" });
    expect(chip).not.toHaveAttribute("aria-controls");
    chip.focus();
    fireEvent.click(chip, { detail: 0 });
    expect(chip).toHaveAttribute("aria-controls", "network-route-details");
    expect(screen.getByRole("button", { name: "Sign in again" })).toHaveFocus();
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    expect(chip).toHaveFocus();
    expect(chip).not.toHaveAttribute("aria-controls");
  });

  it("moves Tab to the next toolbar control and Shift+Tab to the trigger", () => {
    render(<div id="composer-toolbar"><NetworkRoute source={{ ...whatsapp, accountState: "logged_out" }} onSignIn={signIn} /><button>Next</button></div>);
    const chip = screen.getByRole("button", { name: /WhatsApp, Signed out/ });
    fireEvent.click(chip, { detail: 0 });
    fireEvent.keyDown(screen.getByRole("button", { name: "Sign in again" }), { key: "Tab" });
    expect(screen.getByRole("button", { name: "Next" })).toHaveFocus();
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.click(chip, { detail: 0 });
    fireEvent.keyDown(screen.getByRole("button", { name: "Sign in again" }), { key: "Tab", shiftKey: true });
    expect(chip).toHaveFocus();
  });

  it("ignores Escape elsewhere and keeps the dialog open on text clicks", () => {
    render(<><NetworkRoute source={{ ...whatsapp, accountState: "connected" }} onSignIn={signIn} /><button>Elsewhere</button></>);
    fireEvent.click(screen.getByRole("button", { name: "WhatsApp, Connected" }), { detail: 1 });
    const dialog = screen.getByRole("dialog");
    fireEvent.pointerDown(screen.getByText("Replies go through this account."));
    expect(dialog).toBeInTheDocument();
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(dialog).toBeInTheDocument();
  });

  it("lets Escape through to the app while the details are closed", () => {
    const appEscape = vi.fn();
    render(<div onKeyDown={(event) => { if (event.key === "Escape") appEscape(); }}><NetworkRoute source={{ ...whatsapp, accountState: "connected" }} onSignIn={signIn} /></div>);
    fireEvent.keyDown(screen.getByRole("button", { name: "WhatsApp, Connected" }), { key: "Escape" });
    expect(appEscape).toHaveBeenCalledOnce();
  });

  it("focuses the dialog on keyboard open without an action and closes on focus leaving", () => {
    render(<><NetworkRoute source={{ ...whatsapp, accountState: "connected" }} onSignIn={signIn} /><button>Elsewhere</button></>);
    const chip = screen.getByRole("button", { name: "WhatsApp, Connected" });
    chip.focus();
    fireEvent.keyDown(chip, { key: "Enter", code: "Enter" });
    fireEvent.click(chip, { detail: 0 });
    const dialog = screen.getByRole("dialog", { name: "WhatsApp" });
    expect(dialog).toHaveFocus();
    fireEvent.blur(dialog, { relatedTarget: screen.getByRole("button", { name: "Elsewhere" }) });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("repositions and clamps on resize", () => {
    render(<NetworkRoute source={whatsapp} onSignIn={signIn} />);
    const chip = screen.getByRole("button");
    vi.spyOn(chip, "getBoundingClientRect").mockReturnValue({ left: 700, top: 400 } as DOMRect);
    fireEvent.click(chip, { detail: 1 });
    const dialog = screen.getByRole("dialog");
    vi.stubGlobal("innerWidth", 500);
    fireEvent.resize(window);
    expect(dialog).toHaveStyle({ left: "192px", bottom: `${window.innerHeight - 400 + 8}px` });
  });

  it.each([
    ["connected", "Replies go through this account.", false],
    ["connecting", "Reconnecting to WhatsApp. You can reply once it's connected.", false],
    ["paused", "Paused while this account is read-only. You can't reply until it's back on.", false],
    ["bad_credentials", "WhatsApp signed this account out. New messages won't sync until you sign in again.", true],
    ["logged_out", "This account is signed out. Its conversations stay in Peppy but don't update until you sign in again.", true],
  ] as const)("shows %s detail and appropriate action", (accountState, detail, hasAction) => {
    render(<NetworkRoute source={{ ...whatsapp, accountState }} onSignIn={signIn} />);
    fireEvent.click(screen.getByRole("button"), { detail: 1 });
    expect(screen.getByRole("dialog")).toHaveAccessibleDescription(detail);
    expect(Boolean(screen.queryByRole("button", { name: "Sign in again" }))).toBe(hasAction);
  });
});

describe("network placeholder", () => {
  it.each([
    ["disappearing", "Disappearing message"],
    ["view_once", "View-once photo"],
    ["unsupported", "Unsupported message"],
  ] as const)("renders the %s placeholder with its copy and no content", (kind, title) => {
    const { container } = render(<article className="message-bubble other" data-network-placeholder={kind}><NetworkPlaceholder kind={kind} networkLabel="WhatsApp" /></article>);
    const root = container.querySelector(`[data-network-placeholder="${kind}"]`)!;
    expect(root.querySelector("p")).toHaveTextContent(title);
    expect(root.querySelector("small")).toHaveTextContent("Open WhatsApp on your phone to see it.");
    expect(root.querySelector("img")).toBeNull();
  });
});
