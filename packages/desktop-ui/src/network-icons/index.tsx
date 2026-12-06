import { MessageCircle } from "lucide-react";

/** The generic glyph at the 12px size every conversation row, header and route uses. */
export function NetworkGlyph({ network }: { network: string }) {
  return <MessageCircle size={12} strokeWidth={1.75} aria-hidden focusable={false} data-network-glyph={network} />;
}
