import "@testing-library/jest-dom/vitest";
import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { ConversationSource } from "@peppy/generated/conversation";
import { NetworkBadge, NetworkRoute } from "./NetworkRoute";
import { NetworkPlaceholder } from "./NetworkPlaceholder";

const whatsapp: ConversationSource = { kind: "network", network: "whatsapp", accountId: "acct-1", label: "WhatsApp" };

describe("network identity", () => {
  it("labels the header badge with the network and its sync source", () => {
    const { container } = render(<NetworkBadge source={whatsapp} />);
    const badge = container.querySelector("#conversation-network-badge")!;
    expect(badge).toHaveAttribute("data-network", "whatsapp");
    expect(badge).toHaveTextContent("WhatsApp");
    expect(badge).toHaveAttribute("title", "Synced from WhatsApp");
  });

  it("shows the composer route as static text naming the network", () => {
    const { container } = render(<NetworkRoute source={whatsapp} />);
    const route = container.querySelector("#network-route")!;
    expect(route).toHaveAttribute("aria-label", "Sends through");
    expect(route.querySelector('[data-route-badge="network"]')).toHaveTextContent("WhatsApp");
    expect(route.querySelector("select, button")).toBeNull();
  });

  it("names the account and its state on the route", () => {
    const { container } = render(<NetworkRoute source={{ ...whatsapp, accountState: "logged_out", accountLabel: "Alex Rivera" }} />);
    const route = container.querySelector("#network-route")!;
    expect(route).toHaveAttribute("data-account-state", "logged_out");
    expect(route.querySelector('[data-route-badge="account"]')).toHaveTextContent("Alex Rivera");
    const status = route.querySelector('[data-route-badge="status"]')!;
    expect(status).toHaveAttribute("data-account-state", "logged_out");
    expect(status).toHaveTextContent("Signed out");
  });

  it("omits the status badge when the connector reports no state", () => {
    const { container } = render(<NetworkRoute source={whatsapp} />);
    expect(container.querySelector('[data-route-badge="status"]')).toBeNull();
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
