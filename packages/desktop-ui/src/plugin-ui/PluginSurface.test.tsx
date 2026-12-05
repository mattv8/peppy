import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { PluginActionResult, PluginRenderResult, UiTree } from "@peppy/generated/plugins";
import { LOADING_DELAY_MS, PluginSurface, type PluginSurfaceProps } from "./PluginSurface";

const PLUGIN = { id: "com.example.notes", name: "Conversation notes", author: "Example" };
const tree: UiTree = { version: 1, root: { type: "text", text: "Hello from the plugin" } };

type Props = Partial<PluginSurfaceProps> & { request: PluginSurfaceProps["request"]; act: PluginSurfaceProps["act"] };

function mount(overrides: Props) {
  const props: PluginSurfaceProps = {
    plugin: PLUGIN,
    surface: "view",
    surfaceId: "inbox",
    title: "Inbox",
    onOpenSettings: vi.fn(),
    onRemove: vi.fn(),
    reload: vi.fn(async () => undefined),
    ...overrides,
  };
  return { props, ...render(<PluginSurface {...props} />) };
}

const ok = (value: UiTree): PluginRenderResult => ({ status: "ok", tree: value });

describe("PluginSurface", () => {
  beforeEach(() => {
    vi.useFakeTimers({ shouldAdvanceTime: false });
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("draws the tree inside the frame with the plugin name and the Plugin badge", async () => {
    const request = vi.fn(async () => ok(tree));
    const { container } = mount({ request, act: vi.fn() });
    await act(async () => {
      await Promise.resolve();
    });
    const frame = container.querySelector("[data-plugin-frame]");
    expect(frame).toHaveAttribute("data-plugin-frame", PLUGIN.id);
    expect(frame).toHaveAttribute("id", "plugin-frame-com_example_notes__inbox-view");
    expect(frame).toHaveAttribute("data-plugin-state", "ready");
    expect(screen.getByRole("heading", { level: 1, name: "Inbox" })).toBeInTheDocument();
    expect(screen.getByText("Conversation notes")).toBeInTheDocument();
    expect(screen.getByText("Plugin")).toHaveAttribute("title", "Made by Example, not by Peppy");
    expect(screen.getByText("Hello from the plugin")).toBeInTheDocument();
    expect(request).toHaveBeenCalledWith({ pluginId: PLUGIN.id, surface: { kind: "view", id: "inbox" }, conversationId: undefined, messageId: undefined });
  });

  it("shows the loading indicator only after the delay", async () => {
    let resolve: (value: PluginRenderResult) => void = () => undefined;
    const request = vi.fn(() => new Promise<PluginRenderResult>(done => (resolve = done)));
    mount({ request, act: vi.fn() });
    expect(screen.queryByText("Loading…")).toBeNull();
    act(() => {
      vi.advanceTimersByTime(LOADING_DELAY_MS);
    });
    expect(screen.getByText("Loading…")).toBeInTheDocument();
    await act(async () => resolve(ok(tree)));
    expect(screen.queryByText("Loading…")).toBeNull();
  });

  it("retries a stale result once, then shows the stale error", async () => {
    const request = vi.fn(async (): Promise<PluginRenderResult | { status: "stale" }> => ({ status: "stale" }));
    mount({ request, act: vi.fn() });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(request).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("alert")).toHaveTextContent("Peppy was locked or changed accounts while it was working.");
    expect(screen.getByText("Error code: stale")).toBeInTheDocument();
  });

  it("shows the stopped state with the reason and a Reload button that renders again", async () => {
    const request = vi.fn<() => Promise<PluginRenderResult>>().mockResolvedValueOnce({ status: "stopped", reason: "timeout" }).mockResolvedValueOnce(ok(tree));
    const { container } = mount({ request, act: vi.fn() });
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.getByRole("alert")).toHaveTextContent("Conversation notes stopped");
    expect(screen.getByText("It took too long to respond.")).toBeInTheDocument();
    expect(container.querySelector("[data-plugin-frame]")).toHaveAttribute("data-plugin-state", "stopped");
    fireEvent.click(container.querySelector("[data-plugin-frame-reload]") as HTMLElement);
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.getByText("Hello from the plugin")).toBeInTheDocument();
  });

  it("shows the error state and never shows the plugin's own message", async () => {
    const request = vi.fn(async (): Promise<PluginRenderResult> => ({ status: "error", code: "permission_denied", message: "secret detail" }));
    mount({ request, act: vi.fn() });
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.getByText("Conversation notes couldn't show this")).toBeInTheDocument();
    expect(screen.getByText("It asked for something you didn't allow.")).toBeInTheDocument();
    expect(screen.queryByText("secret detail")).toBeNull();
  });

  it("treats a tree that fails validation as an invalid output error", async () => {
    const request = vi.fn(async (): Promise<PluginRenderResult> => ({ status: "ok", tree: { version: 1, root: { type: "link", url: "http://example.com", label: "x" } } as unknown as UiTree }));
    mount({ request, act: vi.fn() });
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.getByText("Error code: invalid_output")).toBeInTheDocument();
  });

  it("sends events through act and draws a returned render tree", async () => {
    const request = vi.fn(async () => ok({ version: 1, root: { type: "button", id: "save", label: "Save" } }));
    const next: UiTree = { version: 1, root: { type: "text", text: "Saved" } };
    const act_ = vi.fn(async (): Promise<PluginActionResult> => ({ status: "ok", result: { kind: "render", tree: next } }));
    mount({ request, act: act_ });
    await act(async () => {
      await Promise.resolve();
    });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(act_).toHaveBeenCalledWith(expect.objectContaining({ event: { type: "click", id: "save" }, surface: { kind: "view", id: "inbox" } }));
    expect(screen.getByText("Saved")).toBeInTheDocument();
  });

  it("routes non-render action results to onActionResult", async () => {
    const onActionResult = vi.fn();
    const request = vi.fn(async (): Promise<PluginRenderResult> => ok({ version: 1, root: { type: "button", id: "go", label: "Go" } }));
    const act_ = vi.fn(async (): Promise<PluginActionResult> => ({ status: "ok", result: { kind: "notice", tone: "info", text: "Done" } }));
    mount({ request, act: act_, onActionResult });
    await act(async () => {
      await Promise.resolve();
    });
    fireEvent.click(screen.getByRole("button", { name: "Go" }));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(act_).toHaveBeenCalledWith(expect.objectContaining({ pluginId: PLUGIN.id, event: { type: "click", id: "go" } }));
    expect(onActionResult).toHaveBeenCalledWith({ kind: "notice", tone: "info", text: "Done" });
  });

  it("opens the menu with the arrow keys and runs Remove plugin", async () => {
    const onRemove = vi.fn();
    const request = vi.fn(async () => ok(tree));
    mount({ request, act: vi.fn(), onRemove });
    await act(async () => {
      await Promise.resolve();
    });
    fireEvent.click(screen.getByRole("button", { name: "Conversation notes options" }));
    const items = screen.getAllByRole("menuitem");
    expect(items.map(item => item.textContent)).toEqual(["Reload", "Plugin settings", "Remove plugin…"]);
    fireEvent.keyDown(screen.getByRole("menu"), { key: "End" });
    expect(document.activeElement).toBe(items[2]);
    fireEvent.keyDown(screen.getByRole("menu"), { key: "ArrowDown" });
    expect(document.activeElement).toBe(items[0]);
    fireEvent.click(items[2]);
    expect(onRemove).toHaveBeenCalledTimes(1);
  });

  it("closes the menu on Escape and returns focus to the menu button", async () => {
    const request = vi.fn(async () => ok(tree));
    mount({ request, act: vi.fn() });
    await act(async () => {
      await Promise.resolve();
    });
    const button = screen.getByRole("button", { name: "Conversation notes options" });
    fireEvent.click(button);
    fireEvent.keyDown(screen.getByRole("menu"), { key: "Escape" });
    expect(screen.queryByRole("menu")).toBeNull();
    expect(document.activeElement).toBe(button);
  });
});

describe("PluginSurface reload and stale actions", () => {
  beforeEach(() => {
    vi.useFakeTimers({ shouldAdvanceTime: false });
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it("awaits the native reload before requesting the surface again", async () => {
    const order: string[] = [];
    let finishReload: () => void = () => undefined;
    const reload = vi.fn(() => {
      order.push("reload:start");
      return new Promise<void>(done => (finishReload = () => {
        order.push("reload:done");
        done();
      }));
    });
    const request = vi.fn(async (): Promise<PluginRenderResult> => {
      order.push("request");
      return ok(tree);
    });
    mount({ request, act: vi.fn(), reload });
    await act(async () => {
      await Promise.resolve();
    });
    order.length = 0;
    fireEvent.click(screen.getByRole("button", { name: "Conversation notes options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Reload" }));
    await act(async () => {
      await Promise.resolve();
    });
    expect(reload).toHaveBeenCalledWith(PLUGIN.id);
    expect(request).toHaveBeenCalledTimes(1);
    await act(async () => finishReload());
    await act(async () => {
      await Promise.resolve();
    });
    expect(order).toEqual(["reload:start", "reload:done", "request"]);
    expect(screen.getByText("Hello from the plugin")).toBeInTheDocument();
  });

  it("shows the stopped state, then reloads natively and renders again", async () => {
    const reload = vi.fn(async () => undefined);
    const request = vi.fn<() => Promise<PluginRenderResult>>().mockResolvedValueOnce({ status: "stopped", reason: "trap" }).mockResolvedValueOnce(ok(tree));
    const { container } = mount({ request, act: vi.fn(), reload });
    await act(async () => {
      await Promise.resolve();
    });
    fireEvent.click(container.querySelector("[data-plugin-frame-reload]") as HTMLElement);
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(reload).toHaveBeenCalledTimes(1);
    expect(screen.getByText("Hello from the plugin")).toBeInTheDocument();
  });

  it("shows the error state when the native reload fails, without its message", async () => {
    const reload = vi.fn(async () => {
      throw Object.assign(new Error("raw detail"), { code: "plugin-not-found" });
    });
    const request = vi.fn(async (): Promise<PluginRenderResult> => ok(tree));
    mount({ request, act: vi.fn(), reload });
    await act(async () => {
      await Promise.resolve();
    });
    fireEvent.click(screen.getByRole("button", { name: "Conversation notes options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Reload" }));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(request).toHaveBeenCalledTimes(1);
    expect(screen.getByText("Error code: unavailable")).toBeInTheDocument();
    expect(screen.queryByText("raw detail")).toBeNull();
  });

  it("refreshes once after a stale action and never sends the action again", async () => {
    const request = vi.fn(async () => ok({ version: 1, root: { type: "button", id: "save", label: "Save" } }));
    const act_ = vi.fn(async (): Promise<PluginActionResult | { status: "stale" }> => ({ status: "stale" }));
    mount({ request, act: act_ });
    await act(async () => {
      await Promise.resolve();
    });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(act_).toHaveBeenCalledTimes(1);
    expect(request).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument();
  });

  it("shows the stale error when the refresh after a stale action is stale too", async () => {
    const request = vi
      .fn<() => Promise<PluginRenderResult | { status: "stale" }>>()
      .mockResolvedValueOnce(ok({ version: 1, root: { type: "button", id: "save", label: "Save" } }))
      .mockResolvedValue({ status: "stale" });
    const act_ = vi.fn(async (): Promise<{ status: "stale" }> => ({ status: "stale" }));
    mount({ request, act: act_ });
    await act(async () => {
      await Promise.resolve();
    });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(act_).toHaveBeenCalledTimes(1);
    expect(screen.getByText("Error code: stale")).toBeInTheDocument();
  });
});

describe("PluginSurface focus on open", () => {
  afterEach(cleanup);

  it("moves focus to the view title when the surface opens", async () => {
    render(
      <PluginSurface
        plugin={PLUGIN}
        surface="view"
        surfaceId="inbox"
        title="Inbox"
        request={async () => ok(tree)}
        act={vi.fn()}
        reload={vi.fn(async () => undefined)}
        onOpenSettings={vi.fn()}
        onRemove={vi.fn()}
      />,
    );
    await act(async () => {
      await Promise.resolve();
    });
    expect(document.activeElement).toBe(screen.getByRole("heading", { level: 1, name: "Inbox" }));
  });
});

describe("PluginFrame states", () => {
  afterEach(cleanup);

  it("uses the frame state marker for the idle status", () => {
    const { container } = render(
      <PluginSurface
        plugin={PLUGIN}
        surface="conversationTab"
        surfaceId="notes"
        title="Notes"
        request={() => new Promise<PluginRenderResult>(() => undefined)}
        act={vi.fn()}
        reload={vi.fn(async () => undefined)}
        onOpenSettings={vi.fn()}
        onRemove={vi.fn()}
        onClose={vi.fn()}
      />,
    );
    expect(container.querySelector("[data-plugin-frame]")).toHaveAttribute("data-plugin-surface", "conversationTab");
    expect(screen.getByRole("heading", { level: 2, name: "Notes" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Close" })).toBeInTheDocument();
  });

  it("delivers a slow action result to the callback current when it arrives, not the one at the click", async () => {
    const request = vi.fn(async () => ok({ version: 1, root: { type: "button", id: "go", label: "Go" } }));
    let finish: (value: PluginActionResult) => void = () => undefined;
    const actCall = vi.fn(() => new Promise<PluginActionResult>(resolve => { finish = resolve; }));
    const first = vi.fn();
    const second = vi.fn();
    const { rerender, props } = mount({ request, act: actCall, surface: "composerAction", surfaceId: "tpl", title: "Template", onActionResult: first });
    await act(async () => {
      await Promise.resolve();
    });
    fireEvent.click(screen.getByRole("button", { name: "Go" }));
    rerender(<PluginSurface {...props} surface="composerAction" surfaceId="tpl" title="Template" onActionResult={second} />);
    await act(async () => finish({ status: "ok", result: { kind: "insert", text: "x" } }));
    expect(second).toHaveBeenCalledWith({ kind: "insert", text: "x" });
    expect(first).not.toHaveBeenCalled();
  });

  it("passes the settings variant through to the frame, so the card owns the section hooks", async () => {
    const request = vi.fn(async () => ok(tree));
    const { container } = mount({ request, act: vi.fn(), surface: "settings", surfaceId: "settings", title: "Notes settings", variant: "settings" });
    await act(async () => {
      await Promise.resolve();
    });
    expect(document.getElementById("settings-plugin-com_example_notes-title")?.tagName).toBe("H2");
    expect(container.querySelector("[data-plugin-frame]")).toBeNull();
    expect(screen.getByText("Hello from the plugin")).toBeInTheDocument();
  });
});
