import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { NetworkGlyph } from "./index";

describe("NetworkGlyph", () => {
  it.each(["whatsapp", "unknown"])("uses the generic glyph for %s", network => {
    const { container } = render(<NetworkGlyph network={network} />);
    const svg = container.querySelector(`svg.lucide-message-circle[data-network-glyph="${network}"]`);
    expect(svg).not.toBeNull();
    expect(svg?.getAttribute("aria-hidden")).toBe("true");
    expect(svg?.getAttribute("focusable")).toBe("false");
  });
});
