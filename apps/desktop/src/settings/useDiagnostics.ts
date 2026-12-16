import { useEffect, useRef, useState } from "react";
import type { DiagnosticCategory, DiagnosticsReportResult, DiagnosticsState } from "@peppy/desktop-ui/bridge-contracts";
import { formatCopy, peppyCopy } from "../generated/peppyCopy";
import type { DesktopBridge } from "../bridge/bridge";
import { errorCode, errorMessage } from "../bridge/bridgeErrors";
import { formatDiagnosticsDateTime } from "./diagnosticsDisplay";
import { useTransientMessage } from "./useTransientMessage";

export type DiagnosticsBridge = Required<Pick<DesktopBridge, "get_diagnostics_state" | "export_diagnostics_log" | "clear_diagnostics_log" | "send_diagnostics_report" | "set_diagnostics_auto_share">>;

/** Narrows the host to the diagnostics bridge only when every method exists. */
export function hasDiagnosticsBridge<T extends DesktopBridge>(source: T): source is T & DiagnosticsBridge {
  return Boolean(source.get_diagnostics_state && source.export_diagnostics_log && source.clear_diagnostics_log && source.send_diagnostics_report && source.set_diagnostics_auto_share);
}

export type DiagnosticsErrorKind = "load" | "storage" | "export" | "clear" | "upload" | "autoShare" | "revocationUnpersisted";
export type DiagnosticsBusy = "export" | "clear" | "report" | "autoShare";
/** `skipped` means the action was refused (another action is running) or the section has unmounted. */
export type DiagnosticsActionResult = "done" | "failed" | "skipped";

const DIAGNOSTICS_STORAGE_CODE = "diagnostics-storage";
const DIAGNOSTICS_REVOCATION_UNPERSISTED_CODE = "diagnostics-revocation-unpersisted";
const POLL_INTERVAL_MS = 2_000;
const CLEARED_TEXT = "Logs cleared.";

const isDocumentVisible = () => document.visibilityState !== "hidden";

/** The browser worker's exact guidance for an out-of-date worker; it must match the web bridge's message. Any other message keeps the generic text. */
export const STALE_WORKER_TEXT = "The browser worker is out of date. Close other Peppy tabs and reload.";
const STALE_WORKER_CODE = "unavailable";

/** The stale-worker guidance a failed load carries, or null for every other failure. */
export const staleWorkerGuidance = (error: unknown): string | null =>
  errorCode(error) === STALE_WORKER_CODE && errorMessage(error) === STALE_WORKER_TEXT ? STALE_WORKER_TEXT : null;

/** A rejection with the storage code names the cause for any action; otherwise the failing action decides. */
const failureKind = (error: unknown, fallback: DiagnosticsErrorKind): DiagnosticsErrorKind => {
  const code = errorCode(error);
  if (code === DIAGNOSTICS_REVOCATION_UNPERSISTED_CODE) return "revocationUnpersisted";
  if (code === DIAGNOSTICS_STORAGE_CODE) return "storage";
  if (code === "diagnostics-upload") return "upload";
  if (code === "diagnostics-auto-share") return "autoShare";
  return fallback;
};

/**
 * Lifecycle of the diagnostics section: loading, polling while visible, focus and visibility refresh,
 * and the actions. Only `runAction` checks for a running action, so there is one busy guard.
 */
export function useDiagnostics(bridge: DiagnosticsBridge) {
  const [state, setState] = useState<DiagnosticsState | null>(null);
  const [busy, setBusy] = useState<DiagnosticsBusy | null>(null);
  const [error, setError] = useState<DiagnosticsErrorKind | null>(null);
  // Set only with a failed load: the exact guidance the worker gave for a stale browser worker.
  const [loadGuidance, setLoadGuidance] = useState<string | null>(null);
  const [report, setReport] = useState<(DiagnosticsReportResult & { category: DiagnosticCategory }) | null>(null);
  const [visible, setVisible] = useState(isDocumentVisible);
  const status = useTransientMessage();
  // Only an action invalidates loads sent before it. Among loads, a response applies only if it is newer than the last one applied.
  const actionEpoch = useRef(0);
  const loadSeq = useRef(0);
  const appliedLoad = useRef(0);
  const busyRef = useRef<DiagnosticsBusy | null>(null);
  const mountedRef = useRef(false);
  // The request number of the silent load in flight, if any. An action clears it, so a poll that never settles cannot block later refreshes.
  const silentRequest = useRef<number | null>(null);
  // Mirrors `state` for callbacks that must know whether anything has loaded yet.
  const stateRef = useRef<DiagnosticsState | null>(null);

  const applyState = (next: DiagnosticsState) => {
    stateRef.current = next;
    setState(next);
  };

  const loadState = async ({ silent }: { silent: boolean }) => {
    if (!mountedRef.current || (silent && (busyRef.current || silentRequest.current !== null))) return;
    const request = ++loadSeq.current;
    const epoch = actionEpoch.current;
    const isLive = () => mountedRef.current && epoch === actionEpoch.current;
    if (silent) silentRequest.current = request;
    try {
      const next = await bridge.get_diagnostics_state();
      if (isLive() && request > appliedLoad.current) {
        appliedLoad.current = request;
        if (stateRef.current?.autoShareEnabled && !next.autoShareEnabled) status.show(peppyCopy.diagnostics_auto_share_ended);
        applyState(next);
        // A later successful read proves storage answers again, so a stale load failure goes.
        setError(previous => previous === "load" ? null : previous);
        setLoadGuidance(null);
      }
    } catch (caught) {
      // A failed refresh only matters when nothing has loaded yet; otherwise keep the last values silently.
      if (isLive() && request > appliedLoad.current && (!silent || stateRef.current === null)) {
        setError("load");
        setLoadGuidance(staleWorkerGuidance(caught));
      }
    } finally {
      if (silentRequest.current === request) silentRequest.current = null;
    }
  };

  const runAction = async <T,>(kind: DiagnosticsBusy, failure: DiagnosticsErrorKind, action: () => Promise<T>, apply: (value: T) => void): Promise<DiagnosticsActionResult> => {
    if (busyRef.current || !mountedRef.current) return "skipped";
    busyRef.current = kind;
    actionEpoch.current += 1;
    silentRequest.current = null;
    setBusy(kind);
    setError(null);
    setLoadGuidance(null);
    status.clear();
    try {
      const value = await action();
      if (!mountedRef.current) return "skipped";
      apply(value);
      return "done";
    } catch (caught) {
      if (mountedRef.current) setError(failureKind(caught, failure));
      return "failed";
    } finally {
      busyRef.current = null;
      if (mountedRef.current) setBusy(null);
    }
  };

  const setAutoShare = (enabled: boolean) => runAction("autoShare", "autoShare", () => bridge.set_diagnostics_auto_share({ enabled }), next => {
    applyState(next);
    const date = next.autoShareExpiresAtMs && formatDiagnosticsDateTime(next.autoShareExpiresAtMs);
    status.show(enabled ? (date ? formatCopy(peppyCopy.diagnostics_auto_share_turned_on, date) : peppyCopy.diagnostics_auto_share_on) : peppyCopy.diagnostics_auto_share_turned_off);
  });
  const sendReport = (category: DiagnosticCategory) => runAction("report", "upload", () => {
    setReport(null);
    return bridge.send_diagnostics_report({ category });
  }, result => setReport({ ...result, category }));

  const exportLog = async () => {
    const result = await runAction("export", "export", () => bridge.export_diagnostics_log(), outcome => {
      // A cancelled save panel is not an error and announces nothing.
      if (outcome.outcome === "saved") status.show(peppyCopy.diagnostics_log_saved);
    });
    // Size may have grown; re-read whatever the outcome.
    void loadState({ silent: true });
    return result;
  };

  const clearLogs = async () => {
    const result = await runAction("clear", "clear", () => bridge.clear_diagnostics_log(), next => {
      applyState(next);
      status.show(CLEARED_TEXT);
    });
    // A partial delete may have changed the size.
    if (result === "failed") void loadState({ silent: true });
    return result;
  };

  const retryLoad = () => {
    setError(null);
    void loadState({ silent: false });
  };

  useEffect(() => {
    mountedRef.current = true;
    void loadState({ silent: false });
    const onFocus = () => { if (isDocumentVisible()) void loadState({ silent: true }); };
    const onVisibilityChange = () => {
      const nowVisible = isDocumentVisible();
      setVisible(nowVisible);
      if (nowVisible) void loadState({ silent: true });
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      mountedRef.current = false;
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [bridge]);

  // Recording is always on, so the retained size is refreshed whenever the loaded section is visible and idle.
  const loaded = state !== null;
  useEffect(() => {
    if (!loaded || !visible || busy !== null) return;
    const timer = window.setInterval(() => void loadState({ silent: true }), POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [loaded, visible, busy, bridge]);

  return {
    state,
    busy,
    errorKind: error ?? (state?.storageError ? "storage" : null),
    loadGuidance,
    statusText: busy === "export" || busy === "clear" || busy === "autoShare" ? peppyCopy.diagnostics_working : status.text,
    setAutoShare,
    sendReport,
    report,
    dismissReport: () => setReport(null),
    exportLog,
    clearLogs,
    retryLoad,
  };
}
