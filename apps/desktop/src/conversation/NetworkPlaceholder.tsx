import type { NetworkPlaceholderView } from "@peppy/generated/message";
import { CircleAlert, Eye, Timer } from "@peppy/desktop-ui";
import { networkPlaceholderDetail, networkPlaceholderTitle } from "./networkConversation";

const PLACEHOLDER_ICON = {
  disappearing: Timer,
  view_once: Eye,
  unsupported: CircleAlert,
} satisfies Record<NetworkPlaceholderView, typeof Timer>;

/** Body of a network placeholder bubble (ux.md §9). The bubble carries `data-network-placeholder`. It never shows content. */
export function NetworkPlaceholder({ kind, networkLabel }: { kind: NetworkPlaceholderView; networkLabel: string }) {
  const Icon = PLACEHOLDER_ICON[kind];
  return <>
    <Icon size={16} strokeWidth={1.75} aria-hidden focusable={false} />
    <p>{networkPlaceholderTitle(kind)}</p>
    <small>{networkPlaceholderDetail(networkLabel)}</small>
  </>;
}
