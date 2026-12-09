import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RecipientPanel } from "./index";

// Each test's render must leave the document: the rail's controls are found by id.
afterEach(cleanup);

/** The closable rail's Escape goes from the grip, the recipient input or the close control, and from nowhere else in the rail. */
function renderClosableRail() {
  const onClose = vi.fn();
  render(<RecipientPanel recipients={[{ id: "+12025550142", label: "Alex" }]} onCommit={() => undefined} position={{ x: 10, y: 10 }} onPositionChange={() => undefined} onClose={onClose} />);
  return onClose;
}

describe("closable rail Escape", () => {
  // The rail renders its controls by id; the same controls are not reachable by role alone.
  const control = (selector: string) => document.querySelector<HTMLElement>(selector)!;

  it("closes from the grip", () => {
    const onClose = renderClosableRail();
    fireEvent.keyDown(control("#recipient-panel-grip"), { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("closes from the recipient input", () => {
    const onClose = renderClosableRail();
    fireEvent.keyDown(control("#draft-recipients input"), { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("closes from the close control", () => {
    const onClose = renderClosableRail();
    fireEvent.keyDown(control("#recipient-panel-close"), { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("does not close from a chip's remove button", () => {
    const onClose = renderClosableRail();
    fireEvent.keyDown(control("[data-recipient-remove]"), { key: "Escape" });
    expect(onClose).not.toHaveBeenCalled();
  });
});
