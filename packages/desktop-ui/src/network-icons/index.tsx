import { MessageCircle, type LucideIcon } from "lucide-react";

// Network glyphs are generic Lucide icons: no network's trademark logo is drawn (ux.md §13, W0-UX decision).
// Unknown networks fall back to the same glyph; the text label always names the network.
const NETWORK_ICONS: Partial<Record<string, LucideIcon>> = {
  whatsapp: MessageCircle,
};

/** The network's glyph at the 12px size every conversation row, header and route uses. */
export function NetworkGlyph({ network }: { network: string }) {
  const Icon = NETWORK_ICONS[network] ?? MessageCircle;
  return <Icon size={12} strokeWidth={1.75} aria-hidden focusable={false} />;
}
