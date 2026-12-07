import "@testing-library/jest-dom/vitest";
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { MessageView } from "@peppy/desktop-ui/bridge-contracts";
import "../app.css";
import { MessageMeta } from "../App";
import { MediaGrid } from "./MediaGrid";

afterEach(() => cleanup());

const selfMessage = (id: string, overrides: Partial<MessageView> = {}): MessageView => ({
  id,
  revision: "1",
  sender: "self",
  body: "",
  timestamp: "1788434580000",
  status: "queued-local",
  statusAt: "1788434580000",
  attachments: [],
  transport: "rcs",
  ...overrides,
} as MessageView);

describe("send status layout", () => {
  it("gives a queued image's status the same width cap as a text row's status", () => {
    const image = selfMessage("1", {
      attachments: [{ id: "1-image", name: "1", mediaType: "image/png", byteSize: 1, state: "ready", mediaMeta: { thumbnail: { id: "1-thumbnail", name: "1-thumbnail", mediaType: "image/png", byteSize: 1, state: "ready", previewUrl: "thumb" } } }],
    } as Partial<MessageView>);
    const text = render(<div className="message-row self"><MessageMeta message={selfMessage("2")} /></div>);
    const textMeta = text.container.querySelector<HTMLElement>(".message-meta")!;
    const media = render(<MediaGrid messages={[image]} onOpen={vi.fn()} renderMessageMeta={(value) => <MessageMeta message={value as MessageView} />} />);
    const wrapper = media.container.querySelector<HTMLElement>('[data-message-row="1"]')!;
    const innerMeta = wrapper.querySelector<HTMLElement>("[data-message-meta] > .message-meta")!;

    expect(getComputedStyle(textMeta).maxWidth).toContain("%");
    expect(getComputedStyle(wrapper).maxWidth).toBe(getComputedStyle(textMeta).maxWidth);
    expect(getComputedStyle(innerMeta).maxWidth).toBe("none");
  });
});
