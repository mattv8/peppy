import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DiagnosticsExportResult, DiagnosticsState } from "@peppy/desktop-ui/bridge-contracts";
import { formatCopy, peppyCopy } from "../generated/peppyCopy";
import { formatDiagnosticsDateTime } from "./diagnosticsDisplay";
import { DiagnosticsSettings, hasDiagnosticsBridge } from "./DiagnosticsSettings";
import type { DiagnosticsBridge } from "./useDiagnostics";

const MIB = 1024 * 1024;
const STORAGE_TEXT = peppyCopy.diagnostics_error_storage;
const REVOCATION_TEXT = "Auto-share turned off for this session, but stored consent could not be cleared from disk and may resume after restart.";
const SAVE_ERROR_TEXT = peppyCopy.diagnostics_error_save;
const CLEAR_TEXT = peppyCopy.diagnostics_error_clear;
const base: DiagnosticsState = { retainedBytes: 0, limitBytes: 4 * MIB, droppedEvents: 0, storageError: false, canSendReport: false, canAutoShare: false, autoShareEnabled: false };

function bridgeWith(initial: Partial<DiagnosticsState> = {}) {
  let current: DiagnosticsState = { ...base, ...initial };
  return {
    get_diagnostics_state: vi.fn(async () => ({ ...current })),
    export_diagnostics_log: vi.fn(async (): Promise<DiagnosticsExportResult> => ({ outcome: "saved" })),
    clear_diagnostics_log: vi.fn(async () => {
      current = { ...current, retainedBytes: 0 };
      return { ...current };
    }),
    send_diagnostics_report: vi.fn(async () => ({ reportId: "PEPPY-23456789", receivedEvents: 1 })),
    set_diagnostics_auto_share: vi.fn(async ({ enabled }: { enabled: boolean }) => {
      current = { ...current, autoShareEnabled: enabled };
      return { ...current };
    }),
  };
}

const autoShare = () => screen.getByRole<HTMLInputElement>("switch", { name: peppyCopy.diagnostics_auto_share });
const exportButton = () => screen.getByRole("button", { name: peppyCopy.diagnostics_save_log });
const clearButton = () => screen.getByRole("button", { name: peppyCopy.diagnostics_clear_logs });
const statusMessage = () => document.getElementById("diagnostics-status-message")!;
const rejectionError = (code: string) => ({ code, message: "native detail" });

async function renderLoaded(bridge: ReturnType<typeof bridgeWith>) {
  const view = render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
  await waitFor(() => expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument());
  return view;
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("DiagnosticsSettings", () => {
  it("requires the remote and local diagnostics methods before enabling the section", () => {
    const bridge = bridgeWith();
    expect(hasDiagnosticsBridge({ ...bridge, send_diagnostics_report: undefined } as never)).toBe(false);
    expect(hasDiagnosticsBridge({ ...bridge, set_diagnostics_auto_share: undefined } as never)).toBe(false);
    expect(hasDiagnosticsBridge({ ...bridge, export_diagnostics_log: undefined } as never)).toBe(false);
    expect(hasDiagnosticsBridge(bridge as never)).toBe(true);
  });

  it("hides remote controls without an advertised host but keeps feedback without logs", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true }));
    expect(document.getElementById("diagnostics-report-form")).toBeNull();
    expect(document.getElementById("diagnostics-auto-share-group")).toBeNull();
    expect(document.getElementById("diagnostics-feedback-link")).toBeInTheDocument();
  });

  it("hides remote controls for a local-only host", async () => {
    await renderLoaded(bridgeWith({ canSendReport: false, canAutoShare: false, ingestHost: "logs.example.test" }));
    expect(document.getElementById("diagnostics-report-form")).toBeNull();
    expect(document.getElementById("diagnostics-auto-share-group")).toBeNull();
    expect(document.getElementById("diagnostics-controls")).toBeNull();
    expect(document.getElementById("diagnostics-overview")?.children).toHaveLength(1);
    expect(document.getElementById("diagnostics-feedback-link")).toBeInTheDocument();
  });

  it("requires consent to turn Auto-share on and stops it from the same switch", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    await renderLoaded(bridge);
    fireEvent.click(autoShare());
    expect(screen.getByRole("dialog")).toHaveTextContent("logs.example.test");
    fireEvent.click(document.getElementById("diagnostics-auto-share-cancel")!);
    expect(bridge.set_diagnostics_auto_share).not.toHaveBeenCalled();

    fireEvent.click(autoShare());
    fireEvent.click(document.getElementById("diagnostics-auto-share-confirm")!);
    await waitFor(() => expect(autoShare()).toBeChecked());
    expect(bridge.set_diagnostics_auto_share).toHaveBeenCalledWith({ enabled: true });

    fireEvent.click(clearButton());
    expect(screen.getByRole("dialog")).toHaveTextContent(peppyCopy.diagnostics_clear_confirm_body_auto_share);
    fireEvent.click(document.getElementById("diagnostics-clear-cancel")!);

    fireEvent.click(autoShare());
    await waitFor(() => expect(autoShare()).not.toBeChecked());
    expect(statusMessage()).toHaveTextContent(peppyCopy.diagnostics_auto_share_turned_off);
  });

  it("disables reports for an empty log and requires a topic otherwise", async () => {
    const empty = await renderLoaded(bridgeWith({ canSendReport: true, ingestHost: "logs.example.test" }));
    expect(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report })).toBeDisabled();
    expect(document.getElementById("diagnostics-report-empty-hint")).toBeVisible();
    empty.unmount();
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    await renderLoaded(bridge);
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    expect(document.getElementById("diagnostics-report-topic")).toHaveFocus();
    expect(document.getElementById("diagnostics-report-topic")).toHaveAttribute("aria-invalid", "true");
    expect(bridge.send_diagnostics_report).not.toHaveBeenCalled();
  });

  it("shows the send disclosure with the destination inside the report form", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 }));

    const disclosure = document.getElementById("diagnostics-report-disclosure")!;
    expect(disclosure).toHaveTextContent(formatCopy(peppyCopy.diagnostics_send_report_disclosure, "logs.example.test"));
    expect(document.getElementById("diagnostics-report-form")).toContainElement(disclosure);
  });

  it("shows the topic placeholder until a topic is selected", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 }));
    const select = screen.getByRole<HTMLSelectElement>("combobox", { name: peppyCopy.diagnostics_report_topic });
    expect(select).toHaveValue("");
    expect(select.selectedOptions[0]).toHaveTextContent(peppyCopy.diagnostics_report_topic_placeholder);
    fireEvent.change(select, { target: { value: "typing" } });
    expect(select).toHaveValue("typing");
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

  it("copies the reference and links the browser feedback with only the report reference", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    render(<DiagnosticsSettings bridge={bridge} browserHost />);
    await waitFor(() => expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument());
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "other" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    expect(await screen.findByText("PEPPY-23456789")).toBeVisible();
    expect(document.getElementById("diagnostics-report-result-title")).toHaveFocus();
    fireEvent.click(document.getElementById("diagnostics-report-copy")!);
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("PEPPY-23456789"));
    expect(screen.getByRole("button", { name: peppyCopy.diagnostics_report_copied })).toBeVisible();
    const url = new URL((document.getElementById("diagnostics-report-feedback") as HTMLAnchorElement).href);
    expect(url.href).toBe("https://peppy.pro/feedback#report=PEPPY-23456789");
    expect(document.getElementById("diagnostics-report-feedback")).toHaveTextContent(peppyCopy.diagnostics_report_feedback);
  });

  it("opens native feedback with only the report reference and keeps Done", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    const openExternalUrl = vi.fn().mockResolvedValue(undefined);
    render(<DiagnosticsSettings bridge={bridge} openExternalUrl={openExternalUrl} />);
    await waitFor(() => expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument());
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "sending" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    await screen.findByText("PEPPY-23456789");
    fireEvent.click(document.getElementById("diagnostics-report-feedback")!);
    const url = new URL(openExternalUrl.mock.calls[0][0]);
    expect(url.href).toBe("https://peppy.pro/feedback#report=PEPPY-23456789");
    expect(document.getElementById("diagnostics-report-dismiss")).toHaveTextContent(peppyCopy.diagnostics_report_done);
  });

  it("sends feedback without logs to the bare URL even when nothing is retained", async () => {
    const openExternalUrl = vi.fn().mockResolvedValue(undefined);
    render(<DiagnosticsSettings bridge={bridgeWith()} openExternalUrl={openExternalUrl} />);
    await waitFor(() => expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument());

    fireEvent.click(document.getElementById("diagnostics-feedback-link")!);

    expect(openExternalUrl).toHaveBeenCalledWith("https://peppy.pro/feedback");
  });

  it("gives the browser host a bare feedback link without logs", async () => {
    render(<DiagnosticsSettings bridge={bridgeWith()} browserHost />);
    await waitFor(() => expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument());

    expect(document.getElementById("diagnostics-feedback-link")).toHaveAttribute("href", "https://peppy.pro/feedback");
  });

  it("lays out the report first, then Auto-share, then the local log, with no intro paragraph or verbose switch", async () => {
    const { container } = await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1 }));

    expect(container.querySelector("section#settings-diagnostics")).toHaveAttribute("data-settings-section", "diagnostics");
    expect(screen.getByRole("region", { name: "Diagnostics" })).toBe(container.querySelector("section#settings-diagnostics"));
    const report = document.getElementById("diagnostics-report")!;
    const auto = document.getElementById("diagnostics-auto-share-group")!;
    const local = document.getElementById("diagnostics-local-log")!;
    const overview = document.getElementById("diagnostics-overview")!;
    const controls = document.getElementById("diagnostics-controls")!;
    expect(overview.children[0]).toBe(controls);
    expect(overview.children[1]).toBe(local);
    expect(controls).toContainElement(auto);
    expect(report.compareDocumentPosition(overview) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(report.compareDocumentPosition(auto) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(auto.compareDocumentPosition(local) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(document.getElementById("diagnostics-privacy")).toBeNull();
    expect(screen.queryByRole("switch", { name: "Verbose logging" })).toBeNull();
    expect(document.getElementById("diagnostics-enabled-group")).toBeNull();
    expect(document.getElementById("diagnostics-recording-row")).toBeNull();
    expect(document.getElementById("settings-diagnostics-title")).toHaveAttribute("aria-labelledby", "settings-diagnostics-name");
    expect(document.querySelector("section#settings-diagnostics")).not.toHaveAttribute("aria-busy");
    expect(document.querySelector("#diagnostics-actions #diagnostics-status-message")).toBeInTheDocument();
  });

  it("explains local recording and sharing in the (i) dialog with the remote destination and Auto-share status", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1 }));

    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_about }));

    const dialog = screen.getByRole("dialog", { name: peppyCopy.diagnostics_about });
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_privacy);
    expect(dialog.querySelector("#diagnostics-privacy-remote")).toHaveTextContent("logs.example.test");
    expect(dialog).toHaveTextContent(formatCopy(peppyCopy.diagnostics_privacy_remote, "logs.example.test"));
    expect(document.getElementById("diagnostics-help-auto-share")).toHaveTextContent(peppyCopy.diagnostics_sharing_off);
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_about_report);
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_about_log);
  });

  it("disables every control until the first state arrives", async () => {
    let resolveLoad!: (state: DiagnosticsState) => void;
    const bridge = bridgeWith();
    bridge.get_diagnostics_state.mockReturnValueOnce(new Promise<DiagnosticsState>(resolve => { resolveLoad = resolve; }));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);

    expect(screen.getByText("Loading diagnostics…")).toBeInTheDocument();
    expect(exportButton()).toBeDisabled();
    expect(clearButton()).toBeDisabled();

    await act(async () => resolveLoad({ ...base, retainedBytes: 1 }));
    expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument();
    expect(exportButton()).toBeEnabled();
  });

  it("shows the storage message when loading fails and reloads from Try again", async () => {
    const bridge = bridgeWith();
    bridge.get_diagnostics_state.mockRejectedValueOnce(rejectionError("other"));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);

    expect(await screen.findByRole("alert")).toHaveTextContent(STORAGE_TEXT);
    expect(exportButton()).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));

    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2);
  });

  it("shows the retained coverage only when both ends are known", async () => {
    const oldestEventAtMs = Date.UTC(2026, 11, 14, 9, 0);
    const newestEventAtMs = Date.UTC(2026, 11, 16, 8, 30);
    await renderLoaded(bridgeWith({ oldestEventAtMs, newestEventAtMs }));

    expect(document.getElementById("diagnostics-coverage")).toHaveTextContent(
      formatCopy(peppyCopy.diagnostics_log_coverage, formatDiagnosticsDateTime(oldestEventAtMs)!, formatDiagnosticsDateTime(newestEventAtMs)!),
    );
  });

  it("omits the coverage line when either end is unknown", async () => {
    await renderLoaded(bridgeWith({ oldestEventAtMs: Date.UTC(2026, 11, 14, 9, 0) }));

    expect(document.getElementById("diagnostics-coverage")).toBeNull();
  });

  it.each([
    ["a reversed range", Date.UTC(2026, 11, 16, 8, 30), Date.UTC(2026, 11, 14, 9, 0)],
    ["an end beyond the Date range", Date.UTC(2026, 11, 14, 9, 0), 9e15],
    ["a start before the Date range", -9e15, Date.UTC(2026, 11, 14, 9, 0)],
    ["a NaN end", Date.UTC(2026, 11, 14, 9, 0), Number.NaN],
    ["an infinite start", Number.POSITIVE_INFINITY, Date.UTC(2026, 11, 14, 9, 0)],
  ])("suppresses coverage for %s without failing to render", async (_label, oldestEventAtMs, newestEventAtMs) => {
    await renderLoaded(bridgeWith({ oldestEventAtMs, newestEventAtMs, retainedBytes: 1024 }));

    expect(document.getElementById("diagnostics-coverage")).toBeNull();
    expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("1 KiB of 4 MiB used");
  });

  it("shows coverage for a range that starts and ends at the same instant", async () => {
    const instant = Date.UTC(2026, 11, 14, 9, 0);
    await renderLoaded(bridgeWith({ oldestEventAtMs: instant, newestEventAtMs: instant }));

    expect(document.getElementById("diagnostics-coverage")).toBeInTheDocument();
  });

  it("does not show an Auto-share expiry that is not a valid time", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, autoShareEnabled: true, autoShareExpiresAtMs: 9e15 }));

    expect(document.getElementById("diagnostics-auto-share-hint")).toHaveTextContent(peppyCopy.diagnostics_auto_share_on);
    expect(document.getElementById("diagnostics-auto-share-hint")?.textContent).not.toContain("Invalid");
  });

  describe("stale browser worker guidance", () => {
    const STALE_TEXT = "The browser worker is out of date. Close other Peppy tabs and reload.";
    const workerError = (code: string, message: string) => Object.assign(new Error(message), { code });

    it("shows the specific stale-worker guidance from a failed load and clears it after Try again succeeds", async () => {
      const bridge = bridgeWith();
      bridge.get_diagnostics_state.mockRejectedValueOnce(workerError("unavailable", STALE_TEXT));
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);

      const alert = await screen.findByRole("alert");
      expect(alert.textContent).toBe(STALE_TEXT);
      expect(alert).toHaveAttribute("data-diagnostics-error", "load");
      expect(alert).not.toHaveTextContent(STORAGE_TEXT);

      fireEvent.click(screen.getByRole("button", { name: "Try again" }));
      await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    });

    it.each([
      ["an unavailable error with another message", workerError("unavailable", "Something else went wrong.")],
      ["the stale message under another code", workerError("other", STALE_TEXT)],
      ["the stale message with no code", new Error(STALE_TEXT)],
    ])("keeps the generic storage text for %s", async (_label, error) => {
      const bridge = bridgeWith();
      bridge.get_diagnostics_state.mockRejectedValueOnce(error);
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);

      expect((await screen.findByRole("alert")).textContent).toBe(STORAGE_TEXT);
    });
  });

  it("shows the retained size against the limit with a decorative bar", async () => {
    await renderLoaded(bridgeWith({ retainedBytes: 1.5 * MIB }));

    expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("1.5 MiB of 4 MiB used");
    const bar = document.getElementById("diagnostics-size-bar");
    expect(bar).toHaveAttribute("aria-hidden", "true");
    expect(bar?.querySelector("span")).toHaveStyle({ width: "37.5%" });
  });

  it.each([[89, "normal"], [90, "near-full"], [100, "full"]] as const)(
    "shows capacity %i as %s", async (retainedBytes, level) => {
      await renderLoaded(bridgeWith({ retainedBytes, limitBytes: 100 }));
      expect(document.getElementById("diagnostics-size-bar")).toHaveAttribute("data-capacity", level);
    },
  );

  it("omits the bar when the limit is zero", async () => {
    await renderLoaded(bridgeWith({ limitBytes: 0 }));

    expect(document.getElementById("diagnostics-size-bar")).toBeNull();
  });

  it("shows the dropped event count, zero included", async () => {
    await renderLoaded(bridgeWith({ droppedEvents: 0 }));

    expect(document.getElementById("diagnostics-dropped-value")?.textContent).toBe("0");
  });

  it("disables Save log and Clear logs when no logs are retained", async () => {
    await renderLoaded(bridgeWith({ retainedBytes: 0 }));

    expect(exportButton()).toBeDisabled();
    expect(clearButton()).toBeDisabled();
  });

  it("reports a saved export and refreshes the state", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    await renderLoaded(bridge);

    fireEvent.click(exportButton());

    expect(await screen.findByText(peppyCopy.diagnostics_log_saved)).toHaveAttribute("id", "diagnostics-status-message");
    await waitFor(() => expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows nothing for a cancelled export and keeps focus on Save log throughout", async () => {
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

    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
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

  it("shows the save message when the export is rejected, placed between the log status and its actions", async () => {
    const bridge = bridgeWith({ retainedBytes: 4096 });
    bridge.export_diagnostics_log.mockRejectedValueOnce(rejectionError("native-dialog"));
    await renderLoaded(bridge);

    fireEvent.click(exportButton());

    expect(await screen.findByRole("alert")).toHaveTextContent(SAVE_ERROR_TEXT);
    expect(screen.getByRole("alert")).toHaveAttribute("data-diagnostics-error", "export");
    expect(document.querySelector("#diagnostics-auto-share-group #diagnostics-error")).toBeNull();
    const errorParagraph = document.getElementById("diagnostics-error");
    expect(errorParagraph?.previousElementSibling?.id).toBe("diagnostics-status");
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

    const dialog = screen.getByRole("dialog", { name: peppyCopy.diagnostics_clear_confirm_title });
    expect(dialog).toHaveAttribute("id", "diagnostics-clear-dialog");
    expect(dialog).toHaveAttribute("aria-describedby", "diagnostics-clear-body");
    expect(document.getElementById("diagnostics-clear-dialog")?.getAttribute("data-auto-share-active")).toBeNull();
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_clear_confirm_body);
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
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, autoShareEnabled: true });
    bridge.set_diagnostics_auto_share.mockRejectedValueOnce(rejectionError("diagnostics-revocation-unpersisted"));
    await renderLoaded(bridge);

    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    const topic = document.getElementById("diagnostics-report-topic-error")!;
    expect(topic).toBeVisible();
    expect(topic).toHaveTextContent(peppyCopy.diagnostics_report_topic_required);
    expect(topic).toHaveAttribute("role", "alert");
    expect(document.querySelectorAll('[role="alert"]')).toHaveLength(1);

    fireEvent.click(autoShare());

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
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, autoShareEnabled: true });
    bridge.set_diagnostics_auto_share.mockRejectedValueOnce(rejectionError("diagnostics-revocation-unpersisted"));
    await renderLoaded(bridge);

    fireEvent.click(autoShare());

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

    expect(statusMessage()).toHaveTextContent(peppyCopy.diagnostics_working);
    expect(exportButton()).toHaveAttribute("aria-disabled", "true");
    expect(exportButton()).toHaveAttribute("aria-busy", "true");
    expect(clearButton()).toHaveAttribute("aria-disabled", "true");
    expect(document.getElementById("settings-diagnostics")).not.toHaveAttribute("aria-busy");
    fireEvent.click(exportButton());
    fireEvent.click(clearButton());
    expect(bridge.export_diagnostics_log).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    await act(async () => finishExport({ outcome: "saved" }));
    expect(statusMessage()).toHaveTextContent(peppyCopy.diagnostics_log_saved);
    expect(exportButton()).not.toHaveAttribute("aria-busy");
  });

  it("shows the storage message from storageError and lets a local action error take precedence", async () => {
    const bridge = bridgeWith({ storageError: true, retainedBytes: 4096 });
    bridge.export_diagnostics_log.mockRejectedValueOnce(rejectionError("native-dialog"));
    await renderLoaded(bridge);

    expect(screen.getByRole("alert")).toHaveTextContent(STORAGE_TEXT);

    fireEvent.click(exportButton());

    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(SAVE_ERROR_TEXT));
  });

  it("opens the help dialog with the explanation and returns focus on Close", async () => {
    await renderLoaded(bridgeWith());

    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_about }));

    const dialog = screen.getByRole("dialog", { name: peppyCopy.diagnostics_about });
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_privacy);
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_about_report);
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_about_log);
    fireEvent.click(screen.getByRole("button", { name: "Close" }));

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: peppyCopy.diagnostics_about })).toHaveFocus();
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

    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
  });

  it("shows Send report and no Auto-share switch when the host allows reports only", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: false, ingestHost: "logs.example.test", retainedBytes: 1 }));

    expect(document.getElementById("diagnostics-report-form")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report })).toBeInTheDocument();
    expect(document.getElementById("diagnostics-auto-share-group")).toBeNull();
  });

  it("uses the Auto-share warning body in the clear dialog only while Auto-share is active", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, autoShareEnabled: true }));

    fireEvent.click(clearButton());

    const dialog = screen.getByRole("dialog");
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_clear_confirm_body_auto_share);
    expect(document.getElementById("diagnostics-clear-dialog")?.getAttribute("data-auto-share-active")).toBe("true");
    expect(dialog.querySelector("p[data-auto-share-active]")).toHaveAttribute("data-auto-share-active", "true");
  });

  it("describes the active Auto-share state and its cost in the help dialog", async () => {
    await renderLoaded(bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, autoShareEnabled: true }));

    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_about }));

    const dialog = screen.getByRole("dialog", { name: peppyCopy.diagnostics_about });
    expect(dialog).toHaveTextContent(peppyCopy.diagnostics_auto_share_consent_cost);
    expect(document.getElementById("diagnostics-help-auto-share")).toHaveTextContent("Auto-share is on");
  });

  it("announces through the status region when Auto-share is turned off", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, autoShareEnabled: true });
    await renderLoaded(bridge);

    fireEvent.click(autoShare());

    await waitFor(() => expect(statusMessage()).toHaveTextContent(peppyCopy.diagnostics_auto_share_turned_off));
    expect(statusMessage()).toHaveAttribute("role", "status");
  });

  it("announces through the status region when Auto-share ends in the background", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, autoShareEnabled: true });
    await renderLoaded(bridge);
    bridge.get_diagnostics_state.mockResolvedValueOnce({ ...base, canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1, autoShareEnabled: false });

    await act(async () => { window.dispatchEvent(new Event("focus")); });

    await waitFor(() => expect(statusMessage()).toHaveTextContent(peppyCopy.diagnostics_auto_share_ended));
    expect(statusMessage()).toHaveAttribute("role", "status");
  });

  it("returns focus to Send report when the report result is done", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    await renderLoaded(bridge);
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "other" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    await screen.findByText("PEPPY-23456789");

    fireEvent.click(document.getElementById("diagnostics-report-dismiss")!);

    expect(document.getElementById("diagnostics-report-result")).toBeNull();
    expect(document.getElementById("diagnostics-report-send")).toHaveFocus();
  });

  it("falls back to the Diagnostics heading when Done dismisses a result after logs are cleared", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    bridge.clear_diagnostics_log.mockResolvedValueOnce({ ...base, canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 0 });
    await renderLoaded(bridge);
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "other" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    await screen.findByText("PEPPY-23456789");

    fireEvent.click(clearButton());
    fireEvent.click(document.getElementById("diagnostics-clear-confirm")!);
    await waitFor(() => expect(document.getElementById("diagnostics-report-send")).toBeDisabled());

    const dismiss = document.getElementById("diagnostics-report-dismiss")!;
    dismiss.focus();
    expect(dismiss).toHaveFocus();
    fireEvent.click(dismiss);

    expect(document.getElementById("diagnostics-report-result")).toBeNull();
    expect(document.getElementById("settings-diagnostics-title")).toHaveFocus();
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

  it("shows the feedback open failure without the privacy error", async () => {
    const bridge = bridgeWith({ canSendReport: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    const openExternalUrl = vi.fn().mockRejectedValue(new Error("no browser"));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} openExternalUrl={openExternalUrl} />);
    await waitFor(() => expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument());
    fireEvent.change(document.getElementById("diagnostics-report-topic")!, { target: { value: "sending" } });
    fireEvent.click(screen.getByRole("button", { name: peppyCopy.diagnostics_send_report }));
    await screen.findByText("PEPPY-23456789");

    fireEvent.click(document.getElementById("diagnostics-report-feedback")!);

    await waitFor(() => expect(document.getElementById("diagnostics-feedback-error")).toHaveTextContent(peppyCopy.diagnostics_report_feedback_open_failed));
    expect(document.getElementById("diagnostics-feedback-error")).toHaveAttribute("role", "alert");
    expect(document.getElementById("diagnostics-auto-share-privacy-error")).toBeNull();
  });

  it("shows a Privacy Policy open failure inside the consent dialog and clears it when the dialog closes", async () => {
    const bridge = bridgeWith({ canSendReport: true, canAutoShare: true, ingestHost: "logs.example.test", retainedBytes: 1 });
    const openExternalUrl = vi.fn().mockRejectedValue(new Error("no browser"));
    render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} openExternalUrl={openExternalUrl} />);
    await waitFor(() => expect(screen.queryByText("Loading diagnostics…")).not.toBeInTheDocument());
    fireEvent.click(autoShare());

    fireEvent.click(document.getElementById("diagnostics-auto-share-privacy-link")!);

    await waitFor(() => expect(document.getElementById("diagnostics-auto-share-privacy-error")).toHaveTextContent(peppyCopy.store_privacy_open_failed));
    expect(document.getElementById("diagnostics-auto-share-dialog")).toContainElement(document.getElementById("diagnostics-auto-share-privacy-error"));
    expect(document.getElementById("diagnostics-auto-share-dialog")).toHaveAttribute("aria-describedby", "diagnostics-auto-share-disclosure");
    expect(document.getElementById("diagnostics-auto-share-privacy-error")).toHaveAttribute("role", "alert");
    expect(document.getElementById("diagnostics-feedback-error")).toBeNull();
    expect(openExternalUrl).toHaveBeenCalledWith("https://peppy.pro/privacy");

    fireEvent.click(document.getElementById("diagnostics-auto-share-cancel")!);
    fireEvent.click(autoShare());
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

    it("refreshes the size every 2 s while the loaded section is visible", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ retainedBytes: 0 });
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);

      bridge.get_diagnostics_state.mockResolvedValueOnce({ ...base, retainedBytes: 5 * 1024 });
      await act(async () => { vi.advanceTimersByTime(2_000); });
      await flush();

      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(2);
      expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("5 KiB of 4 MiB used");
    });

    it("does not poll when the first load fails and no state has arrived", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith();
      bridge.get_diagnostics_state.mockRejectedValueOnce(rejectionError("other"));
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();

      await act(async () => { vi.advanceTimersByTime(6_000); });
      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);
    });

    it("does not poll while the window is hidden and resumes when it is visible", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith();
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
      const bridge = bridgeWith();
      const view = render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      view.unmount();

      await act(async () => { vi.advanceTimersByTime(6_000); });
      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);
    });

    it("refreshes after an action even when an earlier poll never settles", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ retainedBytes: 4096 });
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
      const bridge = bridgeWith();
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
      const bridge = bridgeWith({ retainedBytes: 1024 });
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      bridge.get_diagnostics_state.mockRejectedValueOnce(rejectionError("other"));

      await act(async () => { vi.advanceTimersByTime(2_000); });
      await flush();

      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("1 KiB of 4 MiB used");
    });

    it("does not poll while an export is running", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ retainedBytes: 4096 });
      bridge.export_diagnostics_log.mockReturnValueOnce(new Promise<DiagnosticsExportResult>(() => undefined));
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();
      fireEvent.click(document.getElementById("diagnostics-export")!);

      await act(async () => { vi.advanceTimersByTime(6_000); });

      expect(bridge.get_diagnostics_state).toHaveBeenCalledTimes(1);
    });

    it("ignores a poll that started before a clear when it resolves after the clear", async () => {
      vi.useFakeTimers();
      const bridge = bridgeWith({ retainedBytes: 4096 });
      render(<DiagnosticsSettings bridge={bridge as DiagnosticsBridge} />);
      await flush();

      let resolvePoll!: (state: DiagnosticsState) => void;
      bridge.get_diagnostics_state.mockReturnValueOnce(new Promise<DiagnosticsState>(resolve => { resolvePoll = resolve; }));
      await act(async () => { vi.advanceTimersByTime(2_000); });

      bridge.clear_diagnostics_log.mockResolvedValueOnce({ ...base, retainedBytes: 777 });
      fireEvent.click(document.getElementById("diagnostics-clear")!);
      fireEvent.click(document.getElementById("diagnostics-clear-confirm")!);
      await flush();
      expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("777 B of 4 MiB used");

      await act(async () => resolvePoll({ ...base, retainedBytes: 1 }));
      await flush();
      expect(document.getElementById("diagnostics-size-value")?.textContent).toContain("777 B of 4 MiB used");
    });
  });
});
