import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CancelSendControl, SendCancellationNotice, SendCancellationPending } from "./CancelSendControl";

afterEach(() => {
  cleanup();
});

describe("CancelSendControl", () => {
  it("names the destructive action and binds its hook to the message identity", () => {
    const { rerender } = render(<CancelSendControl messageId="message-a" onCancel={() => {}} />);
    const button = screen.getByRole("button", { name: "Cancel send and remove message" });
    expect(button).toHaveAttribute("data-message-cancel", "message-a");
    expect(button).toHaveAttribute("type", "button");
    expect(button.querySelector("svg")).toHaveAttribute("aria-hidden", "true");

    rerender(<CancelSendControl messageId="message-b" onCancel={() => {}} />);
    expect(button).toHaveAttribute("data-message-cancel", "message-b");
  });

  it("requests cancellation on click without submitting a containing form", () => {
    const onCancel = vi.fn();
    const onSubmit = vi.fn((event: React.FormEvent) => event.preventDefault());
    render(<form data-test-cancel-form onSubmit={onSubmit}>
      <CancelSendControl messageId="message-a" onCancel={onCancel} />
    </form>);

    fireEvent.click(screen.getByRole("button"));
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onSubmit).not.toHaveBeenCalled();
  });

});

describe("SendCancellationPending", () => {
  it("provides an identity-bound focusable live status for focus handoff", () => {
    render(<SendCancellationPending messageId="message-a" />);
    const status = screen.getByRole("status");
    expect(status).toHaveAttribute("data-message-cancellation", "message-a");
    expect(status).toHaveAttribute("aria-atomic", "true");
    expect(status).toHaveAttribute("tabindex", "-1");
    status.focus();
    expect(status).toHaveFocus();
    expect(status).toHaveTextContent("Cancelling…");
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

});

describe("SendCancellationNotice", () => {
  it.each([
    ["too-late", "Cancellation was too late.", "error"],
    ["failed", "Could not request cancellation.", "error"],
    ["unknown", "Cancellation status is unknown.", "warning"],
  ] as const)("renders the %s outcome", (outcome, text, tone) => {
    render(<SendCancellationNotice id="notice-a" messageId="message-a" outcome={outcome} />);
    const status = screen.getByRole("status");
    expect(status).toHaveTextContent(text);
    expect(status).toHaveAttribute("id", "notice-a");
    expect(status).toHaveAttribute("data-message-cancellation-notice", "message-a");
    expect(status).toHaveAttribute("data-cancellation-tone", tone);
  });
});
