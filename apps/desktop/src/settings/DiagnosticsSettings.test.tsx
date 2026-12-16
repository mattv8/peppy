import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DiagnosticsExportResult, DiagnosticsState } from "@peppy/desktop-ui/bridge-contracts";
import { peppyCopy } from "../generated/peppyCopy";
import { DiagnosticsSettings, hasDiagnosticsBridge } from "./DiagnosticsSettings";
import type { DiagnosticsBridge } from "./useDiagnostics";

const MIB = 1024 * 1024;
const STORAGE_TEXT = "Diagnostics storage is unavailable. Try again later.";
const REVOCATION_TEXT = "Auto-share turned off for this session, but stored consent could not be cleared from disk and may resume after restart.";
const EXPORT_TEXT = "Could not export the diagnostic log. Try again.";
const CLEAR_TEXT = "Could not clear diagnostic logs. Try again.";
const base: DiagnosticsState = { enabled: false, retainedBytes: 0, limitBytes: 4 * MIB, droppedEvents: 0, storageError: false, canSendReport: false, canAutoShare: false, autoShareEnabled: false };

function bridgeWith(initial: Partial<DiagnosticsState> = {}) {
  let current: DiagnosticsState = { ...base, ...initial };
  return {
    get_diagnostics_state: vi.fn(async () => ({ ...current })),
    set_diagnostics_enabled: vi.fn(async ({ enabled }: { enabled: boolean }) => {
      current = { ...current, enabled };
      return { ...current };
    }),
    export_diagnostics_log: vi.fn(async (): Promise<DiagnosticsExportResult> => ({ outcome: "saved" })),
    clear_diagnostics_log: vi.fn(async () => {
      current = { ...current, retainedBytes: 0 };
      return { ...current };
    }),
    send_diagnostics_report: vi.fn(async () => ({ reportId: "PEPPY-23456789", receivedEvents: 1 })),
    set_diagnostics_auto_share: vi.fn(async ({ enabled }: { enabled: boolean }) => {
      current = { ...current, autoShareEnabled: enabled, enabled };
      return { ...current };
    }),
  };
}

const toggle = () => screen.getByRole<HTMLInputElement>("switch", { name: "Verbose logging" });
const exportButton = () => screen.getByRole("button", { name: "Export log" });
const clearButton = () => screen.getByRole("button", { name: "Clear logs" });
const statusMessage = () => document.getElementById("diagnostics-status-message")!;
const rejectionError = (code: string) => ({ code, message: "native detail" });

async function renderLoaded(bridge: ReturnType<typeof bridgeWith>) {
  const view = render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
  await waitFor(() => expect(toggle()).toBeEnabled());
  return view;
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("DiagnosticsSettings", () => {
  it("puts remote privacy details in the help dialog and orders the overview", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1 }));
    expect(document.getElementById("diagnostics-privacy-remote")).toBeNull();
    const controls = document.getElementById("diagnostics-controls")!;
    const localLog = document.getElementById("diagnostics-local-log")!;
    const report = document.getElementById("diagnostics-report")!;
    expect(controls.compareDocumentPosition(localLog) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(localLog.compareDocumentPosition(report) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "About diagnostics" }));
    expect(screen.getByRole("dialog").querySelector("#diagnostics-privacy-remote")).toHaveTextContent("logs.example.test");
  });

  it.each([[89, "normal"], [90, "near-full"], [100, "full"]] as const)(
    "shows capacity %i as %s", async (retainedBytes, level) => {
      await renderLoaded(bridgeWith({ retainedBytes, limitBytes: 100 }));
      expect(document.getElementById("diagnostics-size-bar")).toHaveAttribute("data-capacity", level);
    },
  );

  it("requires both remote diagnostics methods before enabling the section", () => {
    const bridge = bridgeWith();
    expect(hasDiagnosticsBridge({ ...bridge, send_diagnostics_report: undefined } as never)).toBe(false);
    expect(hasDiagnosticsBridge({ ...bridge, set_diagnostics_auto_share: undefined } as never)).toBe(false);
    expect(hasDiagnosticsBridge(bridge as never)).toBe(true);
  });

  it("hides remote controls without an advertised host", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true }));
    expect(document.getElementById("diagnostics-report")).toBeNull();
    expect(document.getElementById("diagnostics-auto-share-group")).toBeNull();
  });

  it("hides remote controls for a local-only host", async () => {
    await renderLoaded(bridgeWith({ canSendReport: false, canAutoShare: false, ingestHost: "logs.example.test" }));
    expect(document.getElementById("diagnostics-report")).toBeNull();
    expect(document.getElementById("diagnostics-auto-share-group")).toBeNull();
  });

  it("requires consent and locks verbose recording until auto-share is switched off", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    await renderLoaded(bridge);
    const auto = screen.getByRole("switch", { name: peppyCopy.diagnostics_auto_share });
    fireEvent.click(auto);
    expect(screen.getByRole("dialog")).toHaveTextContent("logs.example.test");
    fireEvent.click(document.getElementById("diagnostics-auto-share-cancel")!);
    expect(bridge.set_diagnostics_auto_share).not.toHaveBeenCalled();
    fireEvent.click(auto);
    fireEvent.click(document.getElementById("diagnostics-auto-share-confirm")!);
    await waitFor(() => expect(toggle()).toHaveAttribute("aria-disabled", "true"));
    expect(document.getElementById("diagnostics-enabled-locked-hint")).toBeVisible();
    fireEvent.click(clearButton());
    expect(screen.getByRole("dialog")).toHaveTextContent(peppyCopy.diagnostics_clear_confirm_body_auto_share);
    fireEvent.click(document.getElementById("diagnostics-clear-cancel")!);
    fireEvent.click(toggle());
    expect(bridge.set_diagnostics_enabled).not.toHaveBeenCalled();
    fireEvent.click(auto);
    await waitFor(() => expect(toggle()).not.toBeChecked());
    expect(statusMessage()).toHaveTextContent(peppyCopy.diagnostics_auto_share_turned_off);
  });

  it("disables reports for an empty log and requires a topic otherwise", async () => {
    const empty = await renderLoaded(bridgeWith({ canSendReport: true, ingestHost: "logs.example.test" }));
    expect(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report })).toBeDisabled();
    expect(document.getElementById("diagnostics-report-empty-hint")).toBeVisible();
    empty.unmount();
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    await renderLoaded(bridge);
    expect(screen.getByRole("option", { name: "Choose a topic" })).toHaveValue("");
    expect(document.getElementById("diagnostics-report-topic")).toHaveValue("");
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    expect(document.getElementById("diagnostics-report-topic")).toHaveFocus();
    expect(document.getElementById("diagnostics-report-topic")).toHaveAttribute("aria-invalid", "true");
    expect(document.getElementById("diagnostics-report-topic-error")).toHaveTextContent(peppyCopy.diagnostics_report_topic_required);
    expect(bridge.send_diagnostics_report).not.toHaveBeenCalled();
  });

  it("shows upload failures without discarding the selected topic", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    bridge.send_diagnostics_report.mockRejectedValueOnce(rejectionError("diagnostics-upload"));
    await renderLoaded(bridge);
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "typing" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    expect(await screen.findByRole("alert")).toHaveAttribute("data-diagnostics-error", "upload");
    expect(document.getElementById("diagnostics-report-topic")).toHaveValue("typing");
  });

  it("copies the report ID and builds a web feedback URL with the reference", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    render(<DiagnosticsSettings bridge={bridge} browserHost />);
    await waitFor(() => expect(toggle()).toBeEnabled());
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "other" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    expect(await screen.findByText("PEPPY-23456789")).toBeVisible();
    expect(document.getElementById("diagnostics-report-result-title")).toHaveFocus();
    fireEvent.click(document.getElementById("diagnostics-report-copy")!);
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("PEPPY-23456789"));
    expect(screen.getByRole("button", { name: peppyCopy.diagnostics_report_copied })).toBeVisible();
    const url = new URL((document.getElementById("diagnostics-report-github") as HTMLAnchorElement).href);
    expect(url.searchParams.get("platform")).toBe("Web app");
    expect(url.searchParams.get("what-happened")).toBe("Diagnostic reference: PEPPY-23456789\n\n");
    expect(url.searchParams.has("app-version")).toBe(false);
  });

  it("opens native feedback with the desktop platform and reference", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    const openExternalUrl = vi.fn().mockResolvedValue(undefined);
    render(<DiagnosticsSettings bridge={bridge} openExternalUrl={openExternalUrl} />);
    await waitFor(() => expect(toggle()).toBeEnabled());
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "sending" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    await screen.findByText("PEPPY-23456789");
    fireEvent.click(document.getElementById("diagnostics-report-github")!);
    const url = new URL(openExternalUrl.mock.calls[0][0]);
    expect(url.searchParams.get("platform")).toBe("Desktop macOS/Windows/Linux");
    expect(url.searchParams.get("what-happened")).toBe("Diagnostic reference: PEPPY-23456789\n\n");
    expect(url.searchParams.has("app-version")).toBe(false);
  });
  it("renders the section, its heading, and the switch with its description", async () => {
    const { container } = await renderLoaded(bridgeWith());

    expect(container.querySelector("section#settings-diagnostics")).toHaveAttribute("data-settings-section", "diagnostics");
    expect(screen.getByRole("region", { name: "Diagnostics" })).toBe(container.querySelector("section#settings-diagnostics"));
    expect(toggle()).toHaveAccessibleDescription("Records typing and connection events on this computer for troubleshooting.");
    expect(toggle()).toHaveAttribute("aria-describedby", "diagnostics-enabled-hint");
    expect(document.getElementById("settings-diagnostics-title")).toHaveAttribute("aria-labelledby", "settings-diagnostics-name");
    expect(document.querySelector("section#settings-diagnostics")).not.toHaveAttribute("aria-busy");
    expect(document.querySelector("#diagnostics-actions #diagnostics-status-message")).toBeInTheDocument();
  });

  it("disables every control until the first state arrives", async () => {
    let resolveLoad!: (state: DiagnosticsState) => void;
    const bridge = bridgeWith();
    bridge.get_diagnostics_state.mockReturnValueOnce(new Promise<DiagnosticsState>(resolve => { resolveLoad = resolve; }));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);

    expect(screen.getByText("Loading diagnostics…")).toBeInTheDocument();
    expect(toggle()).toBeDisabled();
    expect(exportButton()).toBeDisabled();
    expect(clearButton()).toBeDisabled();

    await act(async () => resolveLoad({ ...base }));
    expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument();
    expect(toggle()).toBeEnabled();
  });

  it("shows the storage message when loading fails and reloads from Try again", async () => {
    const bridge = bridgeWith();
    bridge.get_diagnostics_state.mockRejectedValueOnce(rejectionError("other"));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);

    expect(await screen.findByRole("alert")).toHaveTextContent(STORAGE_TEXT);
    expect(toggle()).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));

    await waitFor(() => expect(toggle()).toBeEnabled());
    expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it.each([
    [{ enabled: true, retainedBytes: 0 }, "Active"],
    [{ enabled: false, retainedBytes: 2048 }, "Off. Retained logs are still available."],
    [{ enabled: false, retainedBytes: 0 }, "Off"],
  ])("describes recording for %o as %s", async (initial, text) => {
    await renderLoaded(bridgeWith(initial));

    expect(document.getElementById("diagnostics-recording-value")?.textContent).toBe(text);
  });

  it("shows the retained size against the limit with a decorative bar", async () => {
    await renderLoaded(bridgeWith({ retainedBytes: 1.5 * MIB }));

    expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("1.5 MiB of 4 MiB used");
    const bar = document.getElementById("diagnostics-size-bar");
    expect(bar).toHaveAttribute("aria-hidden", "true");
    expect(bar?.querySelector("span")).toHaveStyle({ width: "37.5%" });
  });

  it("omits the bar when the limit is zero", async () => {
    await renderLoaded(bridgeWith({ limitBytes: 0 }));

    expect(document.getElementById("diagnostics-size-bar")).toBeNull();
  });

  it("shows the dropped event count, zero included", async () => {
    await renderLoaded(bridgeWith({ droppedEvents: 0 }));

    expect(document.getElementById("diagnostics-dropped-value")?.textContent).toBe("0");
  });

  it("saves the switch through the host and renders the returned state", async () => {
    const bridge = bridgeWith();
    await renderLoaded(bridge);

    fireEvent.click(toggle());

    expect(bridge.set_diagnostics_enabled).toHaveBeenCalledWith({ enabled: true });
    await waitFor(() => expect(toggle()).toBeChecked());
    expect(document.getElementById("diagnostics-recording-value")?.textContent).toBe("Active");
  });

  it("keeps the old state and reports the generic setting error when saving is rejected", async () => {
    const bridge = bridgeWith();
    bridge.set_diagnostics_enabled.mockRejectedValueOnce(rejectionError("other"));
    await renderLoaded(bridge);

    fireEvent.click(toggle());

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveAttribute("id", "diagnostics-error");
    expect(alert).toHaveAttribute("data-diagnostics-error", "setting");
    expect(alert).toHaveTextContent(peppyCopy.setting_update_error);
    expect(toggle()).not.toBeChecked();
    expect(toggle()).toHaveAttribute("aria-describedby", "diagnostics-enabled-hint diagnostics-error");
    expect(document.querySelector("#diagnostics-enabled-group #diagnostics-error")).toBe(alert);
    expect(document.querySelectorAll("#diagnostics-error")).toHaveLength(1);
  });

  it("disables Export and Clear when no logs are retained", async () => {
    await renderLoaded(bridgeWith({ retainedBytes: 0 }));

    expect(exportButton()).toBeDisabled();
    expect(clearButton()).toBeDisabled();
  });

  it("keeps Export and Clear available after recording stops while logs remain", async () => {
    const bridge = bridgeWith({ enabled: true, retainedBytes: 4096 });
    await renderLoaded(bridge);

    fireEvent.click(toggle());

    await waitFor(() => expect(toggle()).not.toBeChecked());
    expect(exportButton()).toBeEnabled();
    expect(clearButton()).toBeEnabled();
    expect(document.getElementById("diagnostics-recording-value")?.textContent).toBe("Off. Retained logs are still available.");
  });

  it("reports a saved export and refreshes the state", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    await renderLoaded(bridge);

    fireEvent.click(exportButton());

    expect(await screen.findByText("Log exported.")).toHaveAttribute("id", "diagnostics-status-message");
    await waitFor(() => expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows nothing for a cancelled export and keeps focus on Export throughout", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    let finishExport!: (result: DiagnosticsExportResult) => void;
    bridge.export_diagnostics_log.mockReturnValueOnce(new Promise<DiagnosticsExportResult>(resolve => { finishExport = resolve; }));
    await renderLoaded(bridge);
    exportButton().focus();
    const onBlur = vi.fn();
    exportButton().addEventListener("blur", onBlur);

    fireEvent.click(exportButton());
    expect(exportButton()).toBeEnabled();
    expect(exportButton()).toHaveFocus();

    await act(async () => finishExport({ outcome: "cancelled" }));
    await waitFor(() => expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2));
    expect(onBlur).not.toHaveBeenCalled();
    expect(exportButton()).toHaveFocus();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(statusMessage().textContent).toBe("");
  });

  it("makes no further native call when an export settles after unmount", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    let finishExport!: (result: DiagnosticsExportResult) => void;
    bridge.export_diagnostics_log.mockReturnValueOnce(new Promise<DiagnosticsExportResult>(resolve => { finishExport = resolve; }));
    const view = await renderLoaded(bridge);
    fireEvent.click(exportButton());

    view.unmount();
    await act(async () => finishExport({ outcome: "saved" }));

    expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);
  });

  it("makes no further native call when a clear fails after unmount", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    bridge.clear_diagnostics_log.mockRejectedValueOnce(rejectionError("other"));
    const view = await renderLoaded(bridge);
    fireEvent.click(clearButton());
    fireEvent.click(document.getElementById("diagnostics-clear-confirm")!);

    view.unmount();
    await act(async () => undefined);

    expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);
  });

  it("ignores toggle changes while an export is running", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    bridge.export_diagnostics_log.mockReturnValueOnce(new Promise<DiagnosticsExportResult>(() => undefined));
    await renderLoaded(bridge);
    fireEvent.click(exportButton());

    fireEvent.click(toggle());

    expect(bridge.set_diagnostics_enabled).not.toHaveBeenCalled();
    expect(toggle()).not.toBeChecked();
  });

  it("closes the clear dialog on Escape and returns focus to Clear logs", async () => {
    await renderLoaded(bridgeWith({ retainedBytes: 4096 }));
    fireEvent.click(clearButton());

    fireEvent.keyDown(document, { key: "Escape" });

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await waitFor(() => expect(clearButton()).toHaveFocus());
  });

  it("refreshes the state when the window regains focus", async () => {
    const bridge = bridgeWith();
    await renderLoaded(bridge);
    bridge.get_diagnostics_state.mockResolvedValueOnce({ ...base, retainedBytes: 2048 });

    await act(async () => { window.dispatchEvent(new Event("focus")); });

    await waitFor(() => expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("2 KiB of 4 MiB used"));
  });

  it("clears a load error once a later refresh succeeds", async () => {
    const bridge = bridgeWith();
    bridge.get_diagnostics_state.mockRejectedValueOnce(rejectionError("other"));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
    expect(await screen.findByRole("alert")).toHaveTextContent(STORAGE_TEXT);

    await act(async () => { window.dispatchEvent(new Event("focus")); });

    await waitFor(() => expect(toggle()).toBeEnabled());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Try again" })).not.toBeInTheDocument();
  });

  it("shows the storage message when loading is rejected with the storage code", async () => {
    const bridge = bridgeWith();
    bridge.get_diagnostics_state.mockRejectedValueOnce(rejectionError("diagnostics-storage"));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(STORAGE_TEXT);
    expect(alert).toHaveAttribute("data-diagnostics-error", "load");
  });

  it("re-reads the state after a failed clear", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    bridge.clear_diagnostics_log.mockRejectedValueOnce(rejectionError("other"));
    await renderLoaded(bridge);
    fireEvent.click(clearButton());
    fireEvent.click(document.getElementById("diagnostics-clear-confirm")!);

    await waitFor(() => expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2));
    expect(await screen.findByRole("alert")).toHaveTextContent(CLEAR_TEXT);
  });

  it("shows the export message when the export is rejected", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    bridge.export_diagnostics_log.mockRejectedValueOnce(rejectionError("native-dialog"));
    await renderLoaded(bridge);

    fireEvent.click(exportButton());

    expect(await screen.findByRole("alert")).toHaveTextContent(EXPORT_TEXT);
    expect(screen.getByRole("alert")).toHaveAttribute("data-diagnostics-error", "export");
    expect(document.getElementById("diagnostics-enabled-group")?.querySelector("#diagnostics-error")).toBeNull();
    const errorParagraph = document.getElementById("diagnostics-error");
    expect(errorParagraph?.previousElementSibling?.id).toBe("diagnostics-privacy");
    expect(errorParagraph?.nextElementSibling?.id).toBe("diagnostics-actions");
    await waitFor(() => expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2));
  });

  it("shows the storage message when an export fails with the storage code", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    bridge.export_diagnostics_log.mockRejectedValueOnce(rejectionError("diagnostics-storage"));
    await renderLoaded(bridge);

    fireEvent.click(exportButton());

    expect(await screen.findByRole("alert")).toHaveTextContent(STORAGE_TEXT);
  });

  it("opens the clear dialog with the exact copy and cancels without clearing", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    await renderLoaded(bridge);

    fireEvent.click(clearButton());

    const dialog = screen.getByRole("dialog", { name: "Clear diagnostic logs?" });
    expect(dialog).toHaveAttribute("id", "diagnostics-clear-dialog");
    expect(dialog).toHaveAttribute("aria-describedby", "diagnostics-clear-body");
    expect(document.getElementById("diagnostics-clear-dialog")?.getAttribute("data-auto-share-active")).toBeNull();
    expect(dialog).toHaveTextContent("This removes the logs kept on this computer. It cannot erase copies you already exported.");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(bridge.clear_diagnostics_log).not.toHaveBeenCalled();
    await waitFor(() => expect(clearButton()).toHaveFocus());
  });

  it("clears once on confirm, announces success, and moves focus to the heading", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    await renderLoaded(bridge);

    fireEvent.click(clearButton());
    fireEvent.click(document.getElementById("diagnostics-clear-confirm")!);

    expect(await screen.findByText("Logs cleared.")).toBeInTheDocument();
    expect(bridge.clear_diagnostics_log).toHaveBeenCalledTimes(1);
    expect(document.getElementById("settings-diagnostics-title")).toHaveFocus();
  });

  it("shows the clear message and refocuses Clear logs when clearing is rejected", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    bridge.clear_diagnostics_log.mockRejectedValueOnce(rejectionError("other"));
    await renderLoaded(bridge);

    fireEvent.click(clearButton());
    fireEvent.click(document.getElementById("diagnostics-clear-confirm")!);

    expect(await screen.findByRole("alert")).toHaveTextContent(CLEAR_TEXT);
    expect(screen.getByRole("alert")).toHaveAttribute("data-diagnostics-error", "clear");
    await waitFor(() => expect(clearButton()).toHaveFocus());
  });

  it("keeps the upload error mounted when the topic check follows it, with one live alert", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    bridge.send_diagnostics_report.mockRejectedValueOnce(rejectionError("diagnostics-upload"));
    await renderLoaded(bridge);

    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "typing" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    const upload = await screen.findByRole("alert");
    expect(upload).toHaveAttribute("id", "diagnostics-report-error");
    expect(upload).toHaveAttribute("data-diagnostics-error", "upload");
    expect(upload).toHaveTextContent(peppyCopy.diagnostics_error_upload);

    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));

    const topic = document.getElementById("diagnostics-report-topic-error")!;
    expect(topic).toHaveClass("settings-error");
    expect(topic).toHaveTextContent(peppyCopy.diagnostics_report_topic_required);
    const uploadAgain = document.getElementById("diagnostics-report-error")!;
    expect(uploadAgain).toBe(upload);
    expect(uploadAgain).toHaveClass("settings-error");
    expect(uploadAgain).toHaveTextContent(peppyCopy.diagnostics_error_upload);
    expect(document.querySelectorAll('[role="alert"]')).toHaveLength(1);
    expect(document.querySelectorAll('[role="alert"]')[0]).toBe(topic);
    expect(uploadAgain).not.toHaveAttribute("role");
  });

  it("keeps one live alert when the topic check is followed by the revocation warning", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, enabled: true, autoShareEnabled: true });
    bridge.set_diagnostics_auto_share.mockRejectedValueOnce(rejectionError("diagnostics-revocation-unpersisted"));
    await renderLoaded(bridge);

    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    const topic = document.getElementById("diagnostics-report-topic-error")!;
    expect(topic).toBeVisible();
    expect(topic).toHaveTextContent(peppyCopy.diagnostics_report_topic_required);
    expect(topic).toHaveAttribute("role", "alert");
    expect(document.querySelectorAll('[role="alert"]')).toHaveLength(1);

    fireEvent.click(screen.getByRole("switch", { name: peppyCopy.diagnostics_auto_share }));

    await waitFor(() => expect(document.querySelector('[data-diagnostics-error="revocationUnpersisted"]')).toHaveAttribute("role", "alert"));
    const revocation = document.querySelector<HTMLElement>('[data-diagnostics-error="revocationUnpersisted"]')!;
    expect(revocation).toHaveTextContent(REVOCATION_TEXT);
    expect(document.querySelectorAll('[role="alert"]')).toHaveLength(1);
    expect(document.querySelectorAll('[role="alert"]')[0]).toBe(revocation);
    expect(document.getElementById("diagnostics-report-topic-error")).toBe(topic);
    expect(topic).toBeVisible();
    expect(topic).toHaveTextContent(peppyCopy.diagnostics_report_topic_required);
    expect(topic).not.toHaveAttribute("role");
  });

  it("warns that stored consent may resume when turning Auto-share off cannot persist the revocation", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, enabled: true, autoShareEnabled: true });
    bridge.set_diagnostics_auto_share.mockRejectedValueOnce(rejectionError("diagnostics-revocation-unpersisted"));
    await renderLoaded(bridge);

    fireEvent.click(screen.getByRole("switch", { name: peppyCopy.diagnostics_auto_share }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveAttribute("data-diagnostics-error", "revocationUnpersisted");
    expect(alert).toHaveTextContent(REVOCATION_TEXT);
    expect(alert).not.toHaveTextContent(STORAGE_TEXT);
    expect(document.querySelectorAll("#diagnostics-error")).toHaveLength(1);
    expect(document.querySelector("#diagnostics-auto-share-group #diagnostics-error")).toBe(alert);
    expect(document.getElementById("diagnostics-auto-share")).toHaveAttribute("aria-describedby", "diagnostics-auto-share-hint diagnostics-error");
  });

  it("warns that stored consent may resume when clearing the log cannot persist the revocation", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 4096 });
    bridge.clear_diagnostics_log.mockRejectedValueOnce(rejectionError("diagnostics-revocation-unpersisted"));
    await renderLoaded(bridge);

    fireEvent.click(clearButton());
    fireEvent.click(document.getElementById("diagnostics-clear-confirm")!);

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveAttribute("data-diagnostics-error", "revocationUnpersisted");
    expect(alert).toHaveTextContent(REVOCATION_TEXT);
    expect(alert).not.toHaveTextContent(STORAGE_TEXT);
    expect(document.querySelectorAll("#diagnostics-error")).toHaveLength(1);
  });

  it("ignores export and clear while an export is in flight and marks them busy", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    let finishExport!: (result: { outcome: "saved" }) => void;
    bridge.export_diagnostics_log.mockReturnValueOnce(new Promise(resolve => { finishExport = resolve; }));
    await renderLoaded(bridge);

    fireEvent.click(exportButton());

    expect(statusMessage()).toHaveTextContent("Working…");
    expect(exportButton()).toHaveAttribute("aria-disabled", "true");
    expect(exportButton()).toHaveAttribute("aria-busy", "true");
    expect(clearButton()).toHaveAttribute("aria-disabled", "true");
    expect(document.getElementById("settings-diagnostics")).not.toHaveAttribute("aria-busy");
    fireEvent.click(exportButton());
    fireEvent.click(clearButton());
    expect(bridge.export_diagnostics_log).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    await act(async () => finishExport({ outcome: "saved" }));
    expect(statusMessage()).toHaveTextContent("Log exported.");
    expect(exportButton()).not.toHaveAttribute("aria-busy");
  });

  it("shows the storage message from storageError and lets a local action error take precedence", async () => {
    const bridge = bridgeWith({ storageError: true });
    bridge.set_diagnostics_enabled.mockRejectedValueOnce(rejectionError("other"));
    await renderLoaded(bridge);

    expect(screen.getByRole("alert")).toHaveTextContent(STORAGE_TEXT);

    fireEvent.click(toggle());

    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(peppyCopy.setting_update_error));
  });

  it("opens the help dialog with three paragraphs and returns focus on Close", async () => {
    await renderLoaded(bridgeWith());

    fireEvent.click(screen.getByRole("button", { name: "About diagnostics" }));

    const dialog = screen.getByRole("dialog", { name: "About diagnostics" });
    expect(dialog).toHaveTextContent("Verbose logging adds a little overhead. Turn it off after testing.");
    expect(dialog).toHaveTextContent("When the log is full, the oldest records are removed.");
    expect(dialog).toHaveTextContent("Dropped events counts records Peppy could not save because the log was busy or unavailable.");
    fireEvent.click(screen.getByRole("button", { name: "Close" }));

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "About diagnostics" })).toHaveFocus();
  });

  it("shows the load error and Try again when a refresh fails before anything has loaded", async () => {
    const bridge = bridgeWith();
    let resolveInitial!: (state: DiagnosticsState) => void;
    bridge.get_diagnostics_state.mockReturnValueOnce(new Promise<DiagnosticsState>(resolve => { resolveInitial = resolve; }));
    bridge.get_diagnostics_state.mockRejectedValueOnce(rejectionError("other"));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
    expect(screen.getByText("Loading diagnostics…")).toBeInTheDocument();

    await act(async () => { window.dispatchEvent(new Event("focus")); });

    expect(await screen.findByRole("alert")).toHaveTextContent(STORAGE_TEXT);
    expect(screen.getByRole("button", { name: "Try again" })).toBeInTheDocument();
    expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument();

    await act(async () => resolveInitial({ ...base }));

    await waitFor(() => expect(toggle()).toBeEnabled());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows Send report without the Auto-share toggle when the host allows reports only", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: false, ingestHost: "logs.example.test", retainedBytes: 1 }));

    expect(document.getElementById("diagnostics-report")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report })).toBeInTheDocument();
    expect(document.getElementById("diagnostics-auto-share-group")).toBeNull();
  });

  it("uses the Auto-share warning body in the clear dialog only while Auto-share is active", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, enabled: true, autoShareEnabled: true }));

    fireEvent.click(clearButton());

    const dialog = screen.getByRole("dialog");
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_clear_confirm_body_auto_share);
    expect(document.getElementById("diagnostics-clear-dialog")?.getAttribute("data-auto-share-active")).toBe("true");
    expect(dialog.querySelector("p[data-auto-share-active]")).toHaveAttribute("data-auto-share-active", "true");
  });

  it("describes the locked verbose state in the help dialog without the turn-off instruction", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, enabled: true, autoShareEnabled: true }));

    fireEvent.click(screen.getByRole("button", { name: "About diagnostics" }));

    const dialog = screen.getByRole("dialog", { name: "About diagnostics" });
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_auto_share_consent_cost);
    expect(dialog).not.toHaveTextContent("Turn it off after testing.");
  });

  it("announces through the status region when Auto-share is turned off", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, enabled: true, autoShareEnabled: true });
    await renderLoaded(bridge);

    fireEvent.click(screen.getByRole("switch", { name: peppyCopy.diagnostics_auto_share }));

    await waitFor(() => expect(statusMessage()).toHaveTextContent(peppyCopy.diagnostics_auto_share_turned_off));
    expect(statusMessage()).toHaveAttribute("role", "status");
  });

  it("announces through the status region when Auto-share ends in the background", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, enabled: true, autoShareEnabled: true });
    await renderLoaded(bridge);
    bridge.get_diagnostics_state.mockResolvedValueOnce({ ...base, canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, enabled: true, autoShareEnabled: false });

    await act(async () => { window.dispatchEvent(new Event("focus")); });

    await waitFor(() => expect(statusMessage()).toHaveTextContent(peppyCopy.diagnostics_auto_share_ended));
    expect(statusMessage()).toHaveAttribute("role", "status");
  });

  it("returns focus to Send report when the report result is dismissed", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    await renderLoaded(bridge);
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "other" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    await screen.findByText("PEPPY-23456789");

    fireEvent.click(document.getElementById("diagnostics-report-dismiss")!);

    expect(document.getElementById("diagnostics-report-result")).toBeNull();
    expect(document.getElementById("diagnostics-report-send")).toHaveFocus();
  });

  it("keeps the copy status visually hidden and shows a copy failure as an alert", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: vi.fn().mockRejectedValue(new Error("denied")) } });
    await renderLoaded(bridge);
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "other" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    await screen.findByText("PEPPY-23456789");

    fireEvent.click(document.getElementById("diagnostics-report-copy")!);

    await waitFor(() => expect(document.getElementById("diagnostics-report-copy-error")).toHaveTextContent(peppyCopy.diagnostics_report_copy_failed));
    expect(document.getElementById("diagnostics-report-copy-error")).toHaveAttribute("role", "alert");
    expect(document.getElementById("diagnostics-report-copy-status")).toHaveClass("visually-hidden");
    expect(document.getElementById("diagnostics-report-copy-status")?.textContent).toBe("");
  });

  it("shows the GitHub open failure without the privacy error", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    const openExternalUrl = vi.fn().mockRejectedValue(new Error("no browser"));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} openExternalUrl={openExternalUrl} />);
    await waitFor(() => expect(toggle()).toBeEnabled());
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "sending" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    await screen.findByText("PEPPY-23456789");

    fireEvent.click(document.getElementById("diagnostics-report-github")!);

    await waitFor(() => expect(document.getElementById("diagnostics-report-github-error")).toHaveTextContent(peppyCopy.diagnostics_report_github_open_failed));
    expect(document.getElementById("diagnostics-auto-share-privacy-error")).toBeNull();
  });

  it("shows a Privacy Policy open failure inside the consent dialog and clears it when the dialog closes", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    const openExternalUrl = vi.fn().mockRejectedValue(new Error("no browser"));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} openExternalUrl={openExternalUrl} />);
    await waitFor(() => expect(toggle()).toBeEnabled());
    fireEvent.click(screen.getByRole("switch", { name: peppyCopy.diagnostics_auto_share }));

    fireEvent.click(document.getElementById("diagnostics-auto-share-privacy-link")!);

    await waitFor(() => expect(document.getElementById("diagnostics-auto-share-privacy-error")).toHaveTextContent(peppyCopy.store_privacy_open_failed));
    expect(document.getElementById("diagnostics-auto-share-dialog")).toContainElement(document.getElementById("diagnostics-auto-share-privacy-error"));
    expect(document.getElementById("diagnostics-auto-share-dialog")).toHaveAttribute("aria-describedby", "diagnostics-auto-share-disclosure");
    expect(document.getElementById("diagnostics-auto-share-privacy-error")).toHaveAttribute("role", "alert");
    expect(document.getElementById("diagnostics-report-github-error")).toBeNull();
    expect(openExternalUrl).toHaveBeenCalledWith("https://peppy.pro/privacy");

    fireEvent.click(document.getElementById("diagnostics-auto-share-cancel")!);
    fireEvent.click(screen.getByRole("switch", { name: peppyCopy.diagnostics_auto_share }));
    expect(document.getElementById("diagnostics-auto-share-privacy-error")).toBeNull();
  });

  describe("polling", () => {
    async function flush() {
      await act(async () => {
        for (let turn = 0; turn < 5; turn += 1) await Promise.resolve();
      });
    }

    function setVisibility(value: DocumentVisibilityState) {
      Object.defineProperty(document, "visibilityState", { configurable: true, get: () => value });
    }

    it("refreshes the size every 2 s while recording and visible", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ enabled: true, retainedBytes: 0 });
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);

      bridge.get_diagnostics_state.mockResolvedValueOnce({ ...base, enabled: true, retainedBytes: 5 * 1024 });
      await act(async () => { vi.advanceTimersByTime(2_000); });
      await flush();

      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2);
      expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("5 KiB of 4 MiB used");
    });

    it("does not poll while recording is off", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ enabled: false });
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();

      await act(async () => { vi.advanceTimersByTime(6_000); });
      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);
    });

    it("does not poll while the window is hidden and resumes when it is visible", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ enabled: true });
      setVisibility("hidden");
      try {
        render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
        await flush();
        await act(async () => { vi.advanceTimersByTime(6_000); });
        expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);

        setVisibility("visible");
        await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
        await flush();
        const callsAfterShow = bridge.get_diagnostics_state.mock.calls.length;
        await act(async () => { vi.advanceTimersByTime(2_000); });
        expect(bridge.get_diagnostics_state.mock.calls.length).toBeGreaterThan(callsAfterShow);
      } finally {
        setVisibility("visible");
      }
    });

    it("stops polling when the section unmounts", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ enabled: true });
      const view = render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      view.unmount();

      await act(async () => { vi.advanceTimersByTime(6_000); });
      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);
    });

    it("refreshes after an action even when an earlier poll never settles", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ enabled: true, retainedBytes: 4096 });
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      bridge.get_diagnostics_state.mockReturnValueOnce(new Promise<DiagnosticsState>(() => undefined));
      await act(async () => { vi.advanceTimersByTime(2_000); });
      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2);

      fireEvent.click(document.getElementById("diagnostics-export")!);
      await flush();

      expect(bridge.export_diagnostics_log).toHaveBeenCalledTimes(1);
      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(3);
    });

    it("starts no second silent poll while one is unresolved", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ enabled: true });
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      bridge.get_diagnostics_state.mockReturnValueOnce(new Promise<DiagnosticsState>(() => undefined));

      for (let tick = 0; tick < 3; tick += 1) {
        await act(async () => { vi.advanceTimersByTime(2_000); });
      }

      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2);
    });

    it("keeps the last values and shows nothing when a silent poll fails", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ enabled: true, retainedBytes: 1024 });
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      bridge.get_diagnostics_state.mockRejectedValueOnce(rejectionError("other"));

      await act(async () => { vi.advanceTimersByTime(2_000); });
      await flush();

      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("1 KiB of 4 MiB used");
      expect(toggle()).toBeChecked();
    });

    it("does not poll while an export is running", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ enabled: true, retainedBytes: 4096 });
      bridge.export_diagnostics_log.mockReturnValueOnce(new Promise<DiagnosticsExportResult>(() => undefined));
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      fireEvent.click(document.getElementById("diagnostics-export")!);

      await act(async () => { vi.advanceTimersByTime(6_000); });

      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);
    });

    it("ignores a poll that started before a toggle when it resolves after the toggle", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ enabled: true, retainedBytes: 0 });
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();

      let resolvePoll!: (state: DiagnosticsState) => void;
      bridge.get_diagnostics_state.mockReturnValueOnce(new Promise<DiagnosticsState>(resolve => { resolvePoll = resolve; }));
      await act(async () => { vi.advanceTimersByTime(2_000); });

      bridge.set_diagnostics_enabled.mockResolvedValueOnce({ ...base, enabled: false, retainedBytes: 777 });
      fireEvent.click(toggle());
      await flush();
      expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("777 B of 4 MiB used");

      await act(async () => resolvePoll({ ...base, enabled: true, retainedBytes: 1 }));
      await flush();
      expect(document.getElementById("diagnostics-recording-value")?.textContent).toBe("Off. Retained logs are still available.");
      expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("777 B of 4 MiB used");
    });
  });
});
