import { describe, expect, it } from "vitest";
import { accountActions, accountBadge, accountDetail, accountKey, connectorBadge, connectorCardState, failureCopy, flowCopy, formatExpiry, groupedCode, initials, linkRiskNotice, networkNamesText } from "./connectorDisplay";

it("only supplies the approved risk warning for WhatsApp", () => {
  expect(linkRiskNotice("unknown")).toBeUndefined();
  expect(linkRiskNotice("whatsapp")).toEqual({
    title: "Your WhatsApp account could be banned",
    body: "This connector is an unofficial WhatsApp client that WhatsApp has not approved. WhatsApp says that linking an account to an unofficial app violates its Terms of Service, and that it may restrict the account or ban it temporarily or permanently. Peppy can't restore a restricted or banned account.",
  });
});

const status = (overrides: Partial<Parameters<typeof connectorCardState>[0]["status"] & object> = {}) => ({
  available: true, workerReachable: true, enabled: true, networks: [{ id: "whatsapp", name: "WhatsApp", sendSupported: false, loginFlows: [] }],
  status: "ready" as const, waitingDevices: [], registered: true, ...overrides,
});

describe("connectorCardState", () => {
  it("prefers the locked state and reports loading and load errors before any status", () => {
    expect(connectorCardState({ status: undefined, loadError: false, locked: true, owner: true, starting: false })).toBe("locked");
    expect(connectorCardState({ status: undefined, loadError: false, locked: false, owner: true, starting: false })).toBe("loading");
    expect(connectorCardState({ status: undefined, loadError: true, locked: false, owner: true, starting: false })).toBe("load-error");
  });

  it("maps server state to the card states in ux.md §7.3", () => {
    const base = { loadError: false, locked: false, owner: true, starting: false };
    expect(connectorCardState({ ...base, status: status({ available: false }) })).toBe("not-configured");
    expect(connectorCardState({ ...base, status: status(), owner: false })).toBe("not-owner");
    expect(connectorCardState({ ...base, status: status({ enabled: false }) })).toBe("off");
    expect(connectorCardState({ ...base, status: status({ enabled: false }), starting: true })).toBe("starting");
    expect(connectorCardState({ ...base, status: status({ status: "waiting_for_devices", waitingDevices: [{ id: "d1", name: "Pixel 8" }] }) })).toBe("waiting");
    expect(connectorCardState({ ...base, status: status({ status: "paused" }) })).toBe("readonly");
    expect(connectorCardState({ ...base, status: status() })).toBe("ready");
  });
});

describe("connectorBadge", () => {
  it("labels the connector Online or Offline and shows nothing while setting up", () => {
    expect(connectorBadge(status())).toEqual({ label: "Online", tone: "success" });
    expect(connectorBadge(status({ status: "unavailable" }))).toEqual({ label: "Offline", tone: "warning" });
    expect(connectorBadge(status({ status: "paused" }))).toBeUndefined();
  });
});

describe("account presentation", () => {
  it("builds a DOM-safe key from the account id", () => {
    expect(accountKey("wa-alex.1 x")).toBe("wa-alex_002e1_0020x");
    expect(accountKey("a.b")).not.toBe(accountKey("a_b"));
  });

  it("gives each account state a badge, detail and actions", () => {
    expect(accountBadge("bad_credentials")).toEqual({ label: "Needs sign-in", tone: "warning" });
    expect(accountDetail("bad_credentials", "WhatsApp")).toBe("WhatsApp signed this account out. Sign in again to keep it updating.");
    expect(accountDetail("logged_out", "WhatsApp")).toBe("Its conversations stay in Peppy but don't update.");
    expect(accountDetail("connected", "WhatsApp")).toBeUndefined();
    expect(accountActions("bad_credentials")).toEqual({ signInAgain: true, signOut: true });
    expect(accountActions("logged_out")).toEqual({ signInAgain: true, signOut: false });
    expect(accountActions("paused")).toEqual({ signInAgain: false, signOut: false });
  });
});

describe("text helpers", () => {
  it("joins network names with commas and and", () => {
    expect(networkNamesText([])).toBe("");
    expect(networkNamesText(["WhatsApp"])).toBe("WhatsApp");
    expect(networkNamesText(["WhatsApp", "Signal"])).toBe("WhatsApp and Signal");
    expect(networkNamesText(["WhatsApp", "Signal", "Matrix"])).toBe("WhatsApp, Signal, and Matrix");
  });

  it("makes initials and formats the code expiry and grouped pairing code", () => {
    expect(initials("Alex Rivera")).toBe("AR");
    expect(initials("Rivera")).toBe("R");
    expect(initials("  ")).toBe("?");
    expect(formatExpiry(65_000)).toBe("1:05");
    expect(formatExpiry(-5)).toBe("0:00");
    expect(groupedCode("ABCD1234")).toBe("ABCD-1234");
  });

  it("gives host copy for each sign-in failure code and a generic fallback", () => {
    expect(failureCopy("at_capacity", "WhatsApp").title).toBe("Connected apps are full right now");
    expect(failureCopy("expired", "WhatsApp")).toEqual({ title: "The code expired", detail: "Sign-in didn't finish in time. Try again and scan the new code." });
    expect(failureCopy("weird", "WhatsApp").title).toBe("Sign-in didn't finish");
  });
});

describe("flowCopy", () => {
  it("gives the choose-step title and detail for each flow kind (ux.md §8)", () => {
    expect(flowCopy({ id: "qr", kind: "qr", label: "QR" }, "WhatsApp")).toEqual({ title: "Scan a QR code", detail: "Use WhatsApp on your phone to scan a code on this screen." });
    expect(flowCopy({ id: "code", kind: "code", label: "Code" }, "WhatsApp")).toEqual({ title: "Use a pairing code", detail: "Type a code into WhatsApp on your phone instead." });
    expect(flowCopy({ id: "input", kind: "input", label: "Phone and password" }, "WhatsApp")).toEqual({ title: "Phone and password", detail: "Enter your account details." });
  });
});
