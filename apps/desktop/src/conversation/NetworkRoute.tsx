import type { ConversationSource } from "@peppy/generated/conversation";
import { NetworkGlyph } from "@peppy/desktop-ui";
import { networkAccountStatus } from "./networkConversation";

/** Header pill that says where a network conversation comes from. */
export function NetworkBadge({ source }: { source: ConversationSource }) {
  const account = source.accountLabel ? ` account ${source.accountLabel}` : "";
  return <span id="conversation-network-badge" data-network={source.network} title={`Synced from ${source.label}${account}`}>
    <NetworkGlyph network={source.network} />
    {source.label}
  </span>;
}

/** Composer route in place of the phone picker: the network and account it sends through, static and not selectable. */
export function NetworkRoute({ source }: { source: ConversationSource }) {
  const status = networkAccountStatus(source.accountState);
  return <section id="network-route" aria-label="Sends through" data-network={source.network} data-account-state={source.accountState} title={`Replies go through your ${source.label}${source.accountLabel ? ` account ${source.accountLabel}` : ""}`}>
    <span data-route-badge="network">
      <NetworkGlyph network={source.network} />
      {source.label}
    </span>
    {source.accountLabel && <span data-route-badge="account">{source.accountLabel}</span>}
    {status && <span data-route-badge="status" data-account-state={source.accountState}>{status}</span>}
  </section>;
}
