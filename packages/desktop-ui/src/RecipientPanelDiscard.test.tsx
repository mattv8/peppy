import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RecipientPanel } from "./index";

afterEach(cleanup);

const NUMBER = "+12025550166";
const ANOTHER = "+12025550177";

function renderRail(props: { discardSignal?: number; onClose?: () => void; onCommit?: (ids: string[]) => void } = {}) {
  const onCommit = props.onCommit ?? vi.fn();
  const onClose = props.onClose ?? vi.fn();
  const view = render(<RecipientPanel recipients={[]} onCommit={onCommit} position={{ x: 10, y: 10 }} onPositionChange={() => undefined} onClose={onClose} discardSignal={props.discardSignal} />);
  return { ...view, onCommit, onClose };
}

const input = () => document.querySelector<HTMLInputElement>("#draft-recipients input")!;
/** A focus move elsewhere, the way a browser makes it: the field blurs. */
const moveFocusAway = () => {
  const elsewhere = document.createElement("button");
  document.body.append(elsewhere);
  elsewhere.focus();
  elsewhere.remove();
};

describe("rail discard, then a paste", () => {
  function Harness({ signal }: { signal: number }) {
    const [ids, setIds] = useState<string[]>([]);
    return <RecipientPanel recipients={ids.map((id) => ({ id, label: id }))} onCommit={setIds} discardSignal={signal} position={{ x: 10, y: 10 }} onPositionChange={() => undefined} />;
  }

  it("commits both numbers of a delimited paste after a discard, when the field keeps focus", () => {
    const view = render(<Harness signal={0} />);
    input().focus();
    fireEvent.change(input(), { target: { value: NUMBER } });
    // A refused close: the field is discarded and keeps focus.
    view.rerender(<Harness signal={1} />);
    expect(input()).toHaveValue("");
    fireEvent.paste(input(), { clipboardData: { getData: () => `${NUMBER}, ${ANOTHER}` } });
    // The blur's commit is a state update: it is flushed inside act, as the user's focus move is.
    act(() => moveFocusAway());
    expect(document.querySelectorAll("[data-recipient-id]")).toHaveLength(2);
  });
});

describe("rail discard of the uncommitted number", () => {
  it("empties the field when the discard signal changes, and a focus move after that does not commit the number", () => {
    const { rerender, onCommit } = renderRail({ discardSignal: 0 });
    input().focus();
    fireEvent.change(input(), { target: { value: NUMBER } });
    rerender(<RecipientPanel recipients={[]} onCommit={onCommit} position={{ x: 10, y: 10 }} onPositionChange={() => undefined} onClose={() => undefined} discardSignal={1} />);
    expect(input()).toHaveValue("");
    moveFocusAway();
    expect(onCommit).not.toHaveBeenCalled();
  });

  it("commits a newly typed number on the next blur after the discard", () => {
    const { rerender, onCommit } = renderRail({ discardSignal: 0 });
    input().focus();
    fireEvent.change(input(), { target: { value: NUMBER } });
    rerender(<RecipientPanel recipients={[]} onCommit={onCommit} position={{ x: 10, y: 10 }} onPositionChange={() => undefined} onClose={() => undefined} discardSignal={1} />);
    input().focus();
    fireEvent.change(input(), { target: { value: ANOTHER } });
    moveFocusAway();
    expect(onCommit).toHaveBeenCalledWith(["+12025550177"]);
  });

  it("the package's own close button discards the field before it closes, and a real focus move after the press does not commit", () => {
    const { onCommit, onClose } = renderRail();
    input().focus();
    fireEvent.change(input(), { target: { value: NUMBER } });
    const close = document.querySelector<HTMLButtonElement>("#recipient-panel-close")!;
    // A real press: its default action moves focus to the button unless the press is cancelled.
    if (fireEvent.mouseDown(close)) close.focus();
    fireEvent.click(close);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(input()).toHaveValue("");
    moveFocusAway();
    expect(onCommit).not.toHaveBeenCalled();
  });

  it("the package's own Escape discards the field before it closes, and a later focus move does not commit", () => {
    const { onCommit, onClose } = renderRail();
    input().focus();
    fireEvent.change(input(), { target: { value: NUMBER } });
    fireEvent.keyDown(input(), { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
    moveFocusAway();
    expect(onCommit).not.toHaveBeenCalled();
  });

  it("a blur with no discard still commits, as before", () => {
    const { onCommit } = renderRail();
    input().focus();
    fireEvent.change(input(), { target: { value: NUMBER } });
    act(() => moveFocusAway());
    expect(onCommit).toHaveBeenCalledTimes(1);
  });
});
