import "@testing-library/jest-dom/vitest";
import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { RecipientChipInput } from "./index";

describe("RecipientChipInput input identity", () => {
  it("gives the text input the id it is passed", () => {
    const { container } = render(<RecipientChipInput recipients={[]} onCommit={() => undefined} variant="standalone" inputId="field-input" />);
    expect(container.querySelector("input#field-input")).toBeInTheDocument();
  });

  it("names the text input by the element it is labelled by", () => {
    const { container } = render(
      <>
        <span id="field-label">Add someone</span>
        <RecipientChipInput recipients={[]} onCommit={() => undefined} variant="standalone" inputLabelledBy="field-label" />
      </>,
    );
    const input = container.querySelector("input")!;
    expect(input).toHaveAttribute("aria-labelledby", "field-label");
  });
});
