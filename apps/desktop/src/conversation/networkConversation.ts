import type { ConversationSource, NetworkAccountStateView } from "@peppy/generated/conversation";
import type { NetworkPlaceholderView } from "@peppy/generated/message";

/**
 * What a conversation may do (spec §5.2). Pin, folder and tone work on every conversation and are not listed.
 * Reactions are handled by the reaction bar itself (`message.network`), and send-again has no network case.
 * Send on a network conversation still needs a connected account (`networkSendBlock`).
 */
export type ConversationFeatures = {
  /** Floating heads and popout windows. */
  popout: boolean;
  typing: boolean;
  attachments: boolean;
  send: boolean;
};

const CARRIER_FEATURES: ConversationFeatures = { popout: true, typing: true, attachments: true, send: true };

// Text and reply only: photos and files are refused, and no typing or popout is offered.
const NETWORK_FEATURES: ConversationFeatures = { popout: false, typing: false, attachments: false, send: true };

export function conversationFeatures(source: ConversationSource | undefined): ConversationFeatures {
  return source ? NETWORK_FEATURES : CARRIER_FEATURES;
}

const ACCOUNT_STATUS: Record<NetworkAccountStateView, string> = {
  connected: "Connected",
  connecting: "Connecting",
  logged_out: "Signed out",
  bad_credentials: "Needs sign-in",
  paused: "Paused",
};

/** Status text, or undefined when the connector has not reported a state. */
export function networkAccountStatus(state: NetworkAccountStateView | undefined): string | undefined {
  return state ? ACCOUNT_STATUS[state] : undefined;
}

export function networkRouteDetail(state: NetworkAccountStateView | undefined, label: string): string | undefined {
  switch (state) {
    case "connected": return "Replies go through this account.";
    case "connecting": return `Reconnecting to ${label}. You can reply once it's connected.`;
    case "paused": return "Paused while this account is read-only. You can't reply until it's back on.";
    case "bad_credentials": return `${label} signed this account out. New messages won't sync until you sign in again.`;
    case "logged_out": return "This account is signed out. Its conversations stay in Peppy but don't update until you sign in again.";
    default: return undefined;
  }
}

const SEND_BLOCK: Record<Exclude<NetworkAccountStateView, "connected">, (label: string) => string> = {
  connecting: label => `${label} is connecting`,
  logged_out: label => `Signed out of ${label}`,
  bad_credentials: label => `${label} needs sign-in`,
  paused: label => `${label} is paused`,
};

/** Why the composer cannot send, or undefined. An unknown state is left to the core, which refuses a send without an account. */
export function networkSendBlock(source: ConversationSource): string | undefined {
  if (!source.accountState || source.accountState === "connected") return undefined;
  return SEND_BLOCK[source.accountState](source.label);
}

export function networkPlaceholderTitle(kind: NetworkPlaceholderView): string {
  if (kind === "disappearing") return "Disappearing message";
  if (kind === "view_once") return "View-once photo";
  return "Unsupported message";
}

export function networkPlaceholderDetail(networkLabel: string): string {
  return `Open ${networkLabel} on your phone to see it.`;
}

export function networkComposerPlaceholder(name: string, networkLabel: string): string {
  return `Message ${name} on ${networkLabel}`;
}

export function networkAttachTitle(networkLabel: string): string {
  return `Photos and files can't be sent to ${networkLabel} yet`;
}

export function networkAttachmentRefusal(networkLabel: string): string {
  return `Photos can't be sent to ${networkLabel} yet.`;
}
