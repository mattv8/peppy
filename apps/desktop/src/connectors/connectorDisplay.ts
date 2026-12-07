import type { ConnectorAccountState, ConnectorLoginFlow, ConnectorsStatusView } from "@peppy/desktop-ui/bridge-contracts";

export function linkRiskNotice(networkId: string): { title: string; body: string } | undefined {
  if (networkId !== "whatsapp") return undefined;
  return {
    title: "Your WhatsApp account could be banned",
    body: "This connector is an unofficial WhatsApp client that WhatsApp has not approved. WhatsApp says that linking an account to an unofficial app violates its Terms of Service, and that it may restrict the account or ban it temporarily or permanently. Peppy can't restore a restricted or banned account.",
  };
}

/** The Settings → Connected apps card states (ux.md §7.3). */
export type ConnectorCardState = "loading" | "load-error" | "not-configured" | "locked" | "not-owner" | "off" | "waiting" | "starting" | "readonly" | "ready";

export function connectorCardState({ status, loadError, locked, owner, starting }: {
  status: ConnectorsStatusView | undefined;
  loadError: boolean;
  locked: boolean;
  owner: boolean;
  starting: boolean;
}): ConnectorCardState {
  if (locked) return "locked";
  if (!status) return loadError ? "load-error" : "loading";
  if (!status.available) return "not-configured";
  if (!owner) return "not-owner";
  if (starting) return "starting";
  if (!status.enabled) return "off";
  if (!status.registered) return "waiting";
  if (status.status === "waiting_for_devices") return "waiting";
  if (status.status === "paused") return "readonly";
  return "ready";
}

export type Tone = "success" | "warning";

/** The connector badge beside "Connector" (ux.md §7.4). No badge while the connector is still setting up. */
export function connectorBadge(status: ConnectorsStatusView): { label: string; tone: Tone } | undefined {
  if (!status.enabled) return undefined;
  if (status.status === "ready") return { label: "Online", tone: "success" };
  if (status.status === "unavailable") return { label: "Offline", tone: "warning" };
  return undefined;
}

/** Encodes an account ID into a reversible DOM-safe component. */
export const accountKey = (accountId: string): string => accountId.replace(/[^A-Za-z0-9-]/g, char => `_${char.charCodeAt(0).toString(16).padStart(4, "0")}`);

export function accountBadge(state: ConnectorAccountState): { label: string; tone?: Tone } {
  switch (state) {
    case "connected": return { label: "Connected", tone: "success" };
    case "connecting": return { label: "Reconnecting", tone: "warning" };
    case "bad_credentials": return { label: "Needs sign-in", tone: "warning" };
    case "logged_out": return { label: "Signed out" };
    case "paused": return { label: "Paused" };
  }
}

export function accountDetail(state: ConnectorAccountState, networkName: string): string | undefined {
  switch (state) {
    case "connecting": return `Reconnecting to ${networkName}… You don't need to sign in again.`;
    case "bad_credentials": return `${networkName} signed this account out. Sign in again to keep it updating.`;
    case "logged_out": return "Its conversations stay in Peppy but don't update.";
    case "paused": return "Paused while this account is read-only.";
    case "connected": return undefined;
  }
}

export function accountActions(state: ConnectorAccountState): { signInAgain: boolean; signOut: boolean } {
  switch (state) {
    case "connected":
    case "connecting": return { signInAgain: false, signOut: true };
    case "bad_credentials": return { signInAgain: true, signOut: true };
    case "logged_out": return { signInAgain: true, signOut: false };
    case "paused": return { signInAgain: false, signOut: false };
  }
}

/** "WhatsApp", "WhatsApp and Signal", "WhatsApp, Signal, and Matrix". */
export function networkNamesText(names: string[]): string {
  if (names.length <= 1) return names[0] ?? "";
  if (names.length === 2) return `${names[0]} and ${names[1]}`;
  return `${names.slice(0, -1).join(", ")}, and ${names.at(-1)}`;
}

export function initials(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return "?";
  return words.slice(0, 2).map(word => word[0]!.toUpperCase()).join("");
}

/** `m:ss` for a remaining duration in milliseconds, never negative. */
export function formatExpiry(remainingMs: number): string {
  const seconds = Math.max(0, Math.floor(remainingMs / 1000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

/** An 8-character pairing code grouped 4-4 with a hyphen. */
export const groupedCode = (code: string): string => code.match(/.{1,4}/g)?.join("-") ?? code;

/** Title and detail of one option in the choose step (ux.md §8). */
export function flowCopy(flow: ConnectorLoginFlow, networkName: string): { title: string; detail: string } {
  switch (flow.kind) {
    case "qr": return { title: "Scan a QR code", detail: `Use ${networkName} on your phone to scan a code on this screen.` };
    case "code": return { title: "Use a pairing code", detail: `Type a code into ${networkName} on your phone instead.` };
    case "input": return { title: flow.label, detail: "Enter your account details." };
  }
}

export function failureCopy(code: string, networkName: string): { title: string; detail: string } {
  switch (code) {
    case "expired": return { title: "The code expired", detail: "Sign-in didn't finish in time. Try again and scan the new code." };
    case "rejected": return { title: `${networkName} didn't accept the sign-in`, detail: "Check your phone and try again." };
    case "already_signed_in": return { title: "This account is already connected", detail: "You can close this window." };
    case "unavailable": return { title: `${networkName} isn't reachable right now`, detail: "Try again in a few minutes." };
    case "rate_limited": return { title: "Too many tries", detail: "Wait a minute, then try again." };
    case "at_capacity":
    case "connector_at_capacity": return { title: "Connected apps are full right now", detail: "Try again later. Your other accounts keep syncing." };
    default: return { title: "Sign-in didn't finish", detail: "Try again. If it keeps failing, ask the person who runs your server to check the connector." };
  }
}
