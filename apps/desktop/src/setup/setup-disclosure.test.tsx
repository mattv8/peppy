import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { App } from "../App";

afterEach(cleanup);

/* Node's experimental global localStorage is an unusable stub under jsdom; App reads it while rendering. */
beforeEach(() => {
  const values = new Map<string, string>();
  Object.defineProperty(window, "localStorage", {
    configurable: true,
    value: {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => values.set(key, value),
      removeItem: (key: string) => values.delete(key),
      clear: () => values.clear(),
    },
  });
});

describe("enrollment settings", () => {
  it("does not expose QR or credential-file actions in settings", async () => {
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    const settings = await screen.findByRole("region", { name: "Settings" });
    expect(within(settings).queryByRole("img", { name: /qr/i })).not.toBeInTheDocument();
    expect(within(settings).queryByRole("button", { name: /qr|export.*credential|credential.*export/i })).not.toBeInTheDocument();
    expect(within(settings).queryByRole("link", { name: /qr|export.*credential|credential.*export/i })).not.toBeInTheDocument();
  });
});
