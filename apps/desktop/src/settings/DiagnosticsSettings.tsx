import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ExternalLink, Info, Modal } from "@peppy/desktop-ui";
import type { DiagnosticCategory } from "@peppy/desktop-ui/bridge-contracts";
import { formatCopy, peppyCopy } from "../generated/peppyCopy";
import { diagnosticsCapacityLevel, diagnosticsUsagePercent, formatDiagnosticsDateTime, formatDiagnosticsRange, formatDiagnosticsSize } from "./diagnosticsDisplay";
import { useDiagnostics, type DiagnosticsBridge, type DiagnosticsErrorKind } from "./useDiagnostics";

export { hasDiagnosticsBridge, type DiagnosticsBridge } from "./useDiagnostics";

const ERROR_TEXT: Record<DiagnosticsErrorKind, string> = {
  load: peppyCopy.diagnostics_error_storage,
  storage: peppyCopy.diagnostics_error_storage,
  revocationUnpersisted: "Auto-share turned off for this session, but stored consent could not be cleared from disk and may resume after restart.",
  export: peppyCopy.diagnostics_error_save,
  clear: peppyCopy.diagnostics_error_clear,
  upload: peppyCopy.diagnostics_error_upload,
  autoShare: peppyCopy.diagnostics_error_auto_share,
};

const CATEGORIES: [DiagnosticCategory, string][] = [
  ["sending", peppyCopy.diagnostics_category_sending], ["receiving", peppyCopy.diagnostics_category_receiving],
  ["rcs_link", peppyCopy.diagnostics_category_rcs_link], ["typing", peppyCopy.diagnostics_category_typing],
  ["contacts", peppyCopy.diagnostics_category_contacts], ["notifications", peppyCopy.diagnostics_category_notifications],
  ["sync_performance", peppyCopy.diagnostics_category_sync_performance], ["other", peppyCopy.diagnostics_category_other],
];
const FEEDBACK_URL = "https://peppy.pro/feedback";
const REPORT_REFERENCE_PATTERN = /^PEPPY-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{8}$/;
const PRIVACY_POLICY_URL = "https://peppy.pro/privacy";

export function DiagnosticsSettings({ bridge, browserHost = false, openExternalUrl }: { bridge: DiagnosticsBridge; browserHost?: boolean; openExternalUrl?: (url: string) => Promise<void> }) {
  const { state, busy, errorKind, loadGuidance, statusText, setAutoShare, sendReport, report, dismissReport, exportLog, clearLogs, retryLoad } = useDiagnostics(bridge);
  const [clearOpen, setClearOpen] = useState(false);
  const [helpOpen, setHelpOpen] = useState(false);
  const [consentOpen, setConsentOpen] = useState(false);
  const [category, setCategory] = useState<DiagnosticCategory | "">("");
  const [topicError, setTopicError] = useState(false);
  const [copied, setCopied] = useState(false);
  const [copyError, setCopyError] = useState(false);
  const [feedbackError, setFeedbackError] = useState(false);
  const [privacyError, setPrivacyError] = useState(false);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const helpButtonRef = useRef<HTMLButtonElement>(null);
  const clearButtonRef = useRef<HTMLButtonElement>(null);
  const autoShareRef = useRef<HTMLInputElement>(null);
  const topicRef = useRef<HTMLSelectElement>(null);
  const sendRef = useRef<HTMLButtonElement>(null);
  const resultRef = useRef<HTMLHeadingElement>(null);
  const restoreSendFocusRef = useRef(false);
  useLayoutEffect(() => {
    if (report) {
      restoreSendFocusRef.current = false;
      resultRef.current?.focus();
    } else if (restoreSendFocusRef.current) {
      restoreSendFocusRef.current = false;
      const send = sendRef.current;
      if (send && !send.disabled) send.focus();
      else titleRef.current?.focus();
    }
  }, [report]);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 2_000);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const loaded = state !== null;
  const actionsBusy = busy !== null;
  const hasRetained = (state?.retainedBytes ?? 0) > 0;
  const host = state?.ingestHost?.trim();
  const remote = Boolean(state?.canSendReport && host);
  const autoShare = remote && state?.canAutoShare;
  const locked = state?.autoShareEnabled === true;
  const expiry = state?.autoShareExpiresAtMs;
  // An expiry that is not a valid time is treated as absent, so the status never shows an invalid date.
  const expiryText = formatDiagnosticsDateTime(expiry);
  const autoShareStatus = locked ? (expiryText ? formatCopy(peppyCopy.diagnostics_auto_share_active_until, expiryText) : peppyCopy.diagnostics_auto_share_on) : peppyCopy.diagnostics_auto_share_off;
  // Coverage is shown only when both ends are valid and ordered; the range is never a fixed claim.
  const range = formatDiagnosticsRange(state?.oldestEventAtMs, state?.newestEventAtMs);
  const coverage = range ? formatCopy(peppyCopy.diagnostics_log_coverage, range.oldest, range.newest) : undefined;
  const feedbackUrl = report && REPORT_REFERENCE_PATTERN.test(report.reportId)
    ? `${FEEDBACK_URL}#report=${report.reportId}`
    : FEEDBACK_URL;
  const openLink = async (url: string) => {
    if (!openExternalUrl) throw new Error("unavailable");
    await openExternalUrl(url);
  };
  const openFeedback = async (url: string) => {
    try { await openLink(url); }
    catch { setFeedbackError(true); }
  };
  const openPrivacy = async () => {
    try { await openLink(PRIVACY_POLICY_URL); }
    catch { setPrivacyError(true); }
  };
  const openConsent = () => {
    setPrivacyError(false);
    setConsentOpen(true);
  };
  const closeConsent = () => {
    setPrivacyError(false);
    setConsentOpen(false);
  };
  const copyReportId = async () => {
    if (!report) return;
    try {
      await navigator.clipboard.writeText(report.reportId);
      setCopyError(false);
      setCopied(true);
    } catch { setCopyError(true); }
  };
  const submitReport = async () => {
    if (actionsBusy || !hasRetained) return;
    if (!category) { setTopicError(true); topicRef.current?.focus(); return; }
    setCopied(false);
    setCopyError(false);
    setFeedbackError(false);
    const result = await sendReport(category);
    if (result === "done") setCategory("");
  };

  const confirmClear = async () => {
    setClearOpen(false);
    const result = await clearLogs();
    if (result === "done") titleRef.current?.focus();
    if (result === "failed") clearButtonRef.current?.focus();
  };

  // The shared error mounts once, in the group it belongs to, so aria-describedby resolves. The revocation warning joins the Auto-share group whenever that group is shown.
  const errorInAutoShare = Boolean(autoShare) && (errorKind === "autoShare" || errorKind === "revocationUnpersisted");
  const errorInGeneral = errorKind !== null && errorKind !== "upload" && !errorInAutoShare;
  const errorMounted = errorInAutoShare || errorInGeneral;
  // Only one inline notice is a live alert. Priority: consent privacy error > shared error > topic > upload > copy > feedback. Lower notices keep their text without role="alert".
  const privacyMounted = consentOpen && privacyError;
  const uploadMounted = errorKind === "upload";
  const liveAlert = privacyMounted ? "privacy"
    : errorMounted ? "error"
    : topicError ? "topic"
    : uploadMounted ? "upload"
    : report && copyError ? "copy"
    : feedbackError ? "feedback"
    : null;
  const alertRole = (owner: string) => (liveAlert === owner ? "alert" : undefined);
  // Only the stale-worker guidance replaces the generic load text; every other failure keeps its generic copy.
  const errorText = errorKind === "load" && loadGuidance ? loadGuidance : errorKind ? ERROR_TEXT[errorKind] : "";
  const errorNode = errorKind ? <p id="diagnostics-error" className="settings-error" role={alertRole("error")} data-diagnostics-error={errorKind}>{errorText}</p> : null;

  // Feedback without logs never depends on ingest, retained records or a successful report.
  const feedbackLink = (id: string, url: string, label: string, describedBy?: string) => browserHost
    ? <a id={id} className="link-button" href={url} target="_blank" rel="noopener noreferrer" aria-describedby={describedBy}><ExternalLink size={13} aria-hidden />{label}<span className="visually-hidden"> (opens in a new tab)</span></a>
    : <button id={id} type="button" className="link-button" aria-describedby={describedBy} aria-disabled={actionsBusy || undefined} onClick={() => { if (!actionsBusy) void openFeedback(url); }}><ExternalLink size={13} aria-hidden />{label}<span className="visually-hidden"> (opens in your browser)</span></button>;

  return <section id="settings-diagnostics" className="settings-card" data-settings-section="diagnostics" data-auto-share={autoShare ? (locked ? "on" : "off") : undefined} aria-labelledby="settings-diagnostics-name">
    <h2 id="settings-diagnostics-title" ref={titleRef} tabIndex={-1} aria-labelledby="settings-diagnostics-name">
      <span id="settings-diagnostics-name">{peppyCopy.diagnostics_title}</span>
      <button id="settings-diagnostics-help" ref={helpButtonRef} type="button" className="info-button" aria-label={peppyCopy.diagnostics_about} title={peppyCopy.diagnostics_about} aria-haspopup="dialog" onClick={() => setHelpOpen(true)}><Info size={16} aria-hidden /></button>
    </h2>
    {helpOpen && <Modal id="settings-diagnostics-help-dialog" title={peppyCopy.diagnostics_about} opener={helpButtonRef} onDismiss={() => setHelpOpen(false)} actions={<button type="button" className="secondary-button" onClick={() => setHelpOpen(false)}>Close</button>}>
      <p id="diagnostics-help-privacy">{peppyCopy.diagnostics_privacy}</p>
      {remote && <p id="diagnostics-privacy-remote">{formatCopy(peppyCopy.diagnostics_privacy_remote, host!)}</p>}
      {remote ? <p id="diagnostics-help-auto-share">{!locked ? peppyCopy.diagnostics_sharing_off : expiryText ? formatCopy(peppyCopy.diagnostics_sharing_until, expiryText) : peppyCopy.diagnostics_sharing_on}</p> : <p>{peppyCopy.diagnostics_no_upload}</p>}
      {autoShare && locked && <p id="diagnostics-help-cost">{peppyCopy.diagnostics_auto_share_consent_cost}</p>}
      <p id="diagnostics-help-report">{peppyCopy.diagnostics_about_report}</p>
      <p id="diagnostics-help-log">{peppyCopy.diagnostics_about_log}</p>
    </Modal>}
    {!loaded && errorKind === null && <p id="diagnostics-loading" className="settings-note" role="status">Loading diagnostics…</p>}
    <div id="diagnostics-report" data-settings-subsection="diagnostics-report">
      <h3 id="diagnostics-report-title">{peppyCopy.diagnostics_report_problem}</h3>
      {remote && <>
        <form id="diagnostics-report-form" data-diagnostics-form="report" noValidate aria-labelledby="diagnostics-report-title" aria-describedby="diagnostics-report-disclosure" onSubmit={event => { event.preventDefault(); void submitReport(); }}>
          <div id="diagnostics-report-topic-field" className="settings-field"><label htmlFor="diagnostics-report-topic">{peppyCopy.diagnostics_report_topic}</label>
            <select id="diagnostics-report-topic" name="category" ref={topicRef} value={category} data-diagnostics-category={category} disabled={actionsBusy} aria-invalid={topicError || undefined} aria-describedby={topicError ? "diagnostics-report-topic-error" : undefined} onChange={event => { setCategory(event.target.value as DiagnosticCategory | ""); setTopicError(false); }}>
              <option value="">{peppyCopy.diagnostics_report_topic_placeholder}</option>{CATEGORIES.map(([value, label]) => <option value={value} key={value}>{label}</option>)}
            </select>
          </div>
          {topicError && <p id="diagnostics-report-topic-error" className="settings-error" role={alertRole("topic")}>{peppyCopy.diagnostics_report_topic_required}</p>}
          <button id="diagnostics-report-send" ref={sendRef} className="primary-button" type="submit" disabled={!hasRetained} aria-disabled={actionsBusy || undefined} aria-busy={busy === "report" || undefined} aria-describedby={!hasRetained ? "diagnostics-report-empty-hint" : undefined}>{busy === "report" ? peppyCopy.diagnostics_report_sending : peppyCopy.diagnostics_send_report}</button>
          <p id="diagnostics-report-disclosure" className="settings-field-hint">{formatCopy(peppyCopy.diagnostics_send_report_disclosure, host!)}</p>
        </form>
        {!hasRetained && <p id="diagnostics-report-empty-hint" className="settings-field-hint">{peppyCopy.diagnostics_send_report_empty}</p>}
        {uploadMounted && <p id="diagnostics-report-error" className="settings-error" role={alertRole("upload")} data-diagnostics-error="upload">{peppyCopy.diagnostics_error_upload}</p>}
      </>}
      {!report && <div id="diagnostics-feedback-actions">
        {feedbackLink("diagnostics-feedback-link", FEEDBACK_URL, peppyCopy.diagnostics_feedback_without_logs, "diagnostics-feedback-eligibility")}
        <p id="diagnostics-feedback-eligibility" className="settings-field-hint">{peppyCopy.diagnostics_feedback_eligibility}</p>
      </div>}
      {feedbackError && <p id="diagnostics-feedback-error" className="settings-error" role={alertRole("feedback")}>{peppyCopy.diagnostics_report_feedback_open_failed}</p>}
      {report && <div id="diagnostics-report-result" data-diagnostics-report-id={report.reportId} data-diagnostics-category={report.category} role="region" aria-labelledby="diagnostics-report-result-title">
        <h4 id="diagnostics-report-result-title" ref={resultRef} tabIndex={-1}>{peppyCopy.diagnostics_report_sent_title}</h4>
        <p>{peppyCopy.diagnostics_report_sent_body}</p>
        <dl id="diagnostics-report-reference-list"><dt>{peppyCopy.diagnostics_report_reference}</dt><dd id="diagnostics-report-reference">{report.reportId}</dd></dl>
        <div id="diagnostics-report-result-actions">
          <button id="diagnostics-report-copy" type="button" className="secondary-button" data-copied={copied} aria-disabled={actionsBusy || undefined} onClick={() => { if (!actionsBusy) void copyReportId(); }}>{copied ? peppyCopy.diagnostics_report_copied : peppyCopy.diagnostics_report_copy_id}</button>
          {feedbackLink("diagnostics-report-feedback", feedbackUrl, peppyCopy.diagnostics_report_feedback, "diagnostics-report-feedback-note")}
          <button id="diagnostics-report-dismiss" type="button" className="secondary-button" aria-disabled={actionsBusy || undefined} onClick={() => { if (!actionsBusy) { restoreSendFocusRef.current = true; dismissReport(); } }}>{peppyCopy.diagnostics_report_done}</button>
        </div>
        <p id="diagnostics-report-copy-status" className="visually-hidden" role="status">{copied ? peppyCopy.diagnostics_report_copied : ""}</p>
        {copyError && <p id="diagnostics-report-copy-error" className="settings-error" role={alertRole("copy")}>{peppyCopy.diagnostics_report_copy_failed}</p>}
        <p id="diagnostics-report-feedback-note" className="settings-note">{peppyCopy.diagnostics_report_feedback_note}</p>
      </div>}
    </div>
    <div id="diagnostics-overview">
    {autoShare && <div id="diagnostics-controls"><div id="diagnostics-auto-share-group" className="settings-setting-group" data-setting="diagnostics-auto-share">
      <div id="diagnostics-auto-share-row" className="settings-control-row">
        <label htmlFor="diagnostics-auto-share">{peppyCopy.diagnostics_auto_share}</label>
        <span className="settings-switch"><input id="diagnostics-auto-share" ref={autoShareRef} type="checkbox" role="switch"
          checked={locked} aria-checked={locked} aria-haspopup={!locked ? "dialog" : undefined} aria-busy={busy === "autoShare" || undefined}
          aria-disabled={actionsBusy || undefined} aria-describedby={`diagnostics-auto-share-hint${errorInAutoShare ? " diagnostics-error" : ""}`}
          onChange={() => { if (!actionsBusy) { if (locked) void setAutoShare(false); else openConsent(); } }} /><span aria-hidden /></span>
      </div>
      <p id="diagnostics-auto-share-hint" className="settings-field-hint" data-auto-share-expires-at={expiry}>{locked ? autoShareStatus : formatCopy(peppyCopy.diagnostics_auto_share_hint_off, host!)}</p>
      {errorInAutoShare && errorNode}
    </div></div>}
    <div id="diagnostics-local-log" data-settings-subsection="diagnostics-local-log">
      <h3 id="diagnostics-local-log-title">{peppyCopy.diagnostics_local_log}</h3>
      {state && <>
        {coverage && <p id="diagnostics-coverage" className="settings-field-hint">{coverage}</p>}
        <dl id="diagnostics-status" data-diagnostics-status>
          <div id="diagnostics-size-row">
            <dt>{peppyCopy.diagnostics_retained_size}</dt>
            <dd id="diagnostics-size-value">
              {formatCopy(peppyCopy.attachment_storage_used_of_limit, formatDiagnosticsSize(state.retainedBytes), formatDiagnosticsSize(state.limitBytes))}
              {state.limitBytes > 0 && <div id="diagnostics-size-bar" aria-hidden="true" data-capacity={diagnosticsCapacityLevel(state.retainedBytes, state.limitBytes)}><span style={{ width: `${diagnosticsUsagePercent(state.retainedBytes, state.limitBytes)}%` }} /></div>}
            </dd>
          </div>
          <div id="diagnostics-dropped-row">
            <dt>{peppyCopy.diagnostics_dropped_events}</dt>
            <dd id="diagnostics-dropped-value">{state.droppedEvents}</dd>
          </div>
        </dl>
      </>}
      {errorInGeneral && errorNode}
      <div id="diagnostics-actions">
        <button id="diagnostics-export" type="button" className="secondary-button" disabled={!loaded || !hasRetained} aria-disabled={actionsBusy || undefined} aria-busy={busy === "export" || undefined} onClick={() => void exportLog()}>{peppyCopy.diagnostics_save_log}</button>
        <button id="diagnostics-clear" ref={clearButtonRef} type="button" className="secondary-button" aria-haspopup="dialog" disabled={!loaded || !hasRetained} aria-disabled={actionsBusy || undefined} aria-busy={busy === "clear" || undefined} onClick={() => { if (!actionsBusy) setClearOpen(true); }}>{peppyCopy.diagnostics_clear_logs}</button>
        {errorKind === "load" && <button id="diagnostics-retry" type="button" className="secondary-button" onClick={retryLoad}>Try again</button>}
        <p id="diagnostics-status-message" role="status">{statusText}</p>
      </div>
    </div>
    </div>
    {consentOpen && <Modal id="diagnostics-auto-share-dialog" describedBy="diagnostics-auto-share-disclosure" title={peppyCopy.diagnostics_auto_share_consent_title} opener={autoShareRef} onDismiss={closeConsent} actions={<>
      <button id="diagnostics-auto-share-cancel" className="secondary-button" type="button" onClick={closeConsent}>{peppyCopy.cancel}</button>
      <button id="diagnostics-auto-share-confirm" className="primary-button" type="button" onClick={() => { closeConsent(); void setAutoShare(true); }}>{peppyCopy.diagnostics_auto_share_enable}</button>
    </>}>
      <div id="diagnostics-auto-share-disclosure">
        <p id="diagnostics-auto-share-consent-body">{formatCopy(peppyCopy.diagnostics_auto_share_consent_body, host!)}</p>
        <p id="diagnostics-auto-share-consent-cost">{peppyCopy.diagnostics_auto_share_consent_cost}</p>
        <p id="diagnostics-auto-share-consent-stop">{peppyCopy.diagnostics_auto_share_consent_stop}</p>
        {browserHost ? <a id="diagnostics-auto-share-privacy-link" className="link-button" href={PRIVACY_POLICY_URL} target="_blank" rel="noopener noreferrer"><ExternalLink size={13} aria-hidden />{peppyCopy.privacy_policy}<span className="visually-hidden"> (opens in a new tab)</span></a> : <button id="diagnostics-auto-share-privacy-link" className="link-button" type="button" onClick={() => void openPrivacy()}><ExternalLink size={13} aria-hidden />{peppyCopy.privacy_policy}<span className="visually-hidden"> (opens in your browser)</span></button>}
        {privacyError && <p id="diagnostics-auto-share-privacy-error" className="settings-error" role={alertRole("privacy")}>{peppyCopy.store_privacy_open_failed}</p>}
        <p id="diagnostics-auto-share-privacy-scope" className="settings-note">{peppyCopy.privacy_policy_scope}</p>
      </div>
    </Modal>}
    {clearOpen && <Modal id="diagnostics-clear-dialog" describedBy="diagnostics-clear-body" dataAutoShareActive={locked} title={peppyCopy.diagnostics_clear_confirm_title} opener={clearButtonRef} onDismiss={() => setClearOpen(false)} actions={<>
      <button id="diagnostics-clear-cancel" type="button" className="secondary-button" onClick={() => setClearOpen(false)}>Cancel</button>
      <button id="diagnostics-clear-confirm" type="button" className="destructive-button" onClick={() => void confirmClear()}>{peppyCopy.diagnostics_clear_confirm}</button>
    </>}>
      <p id="diagnostics-clear-body" data-auto-share-active={locked || undefined}>{locked ? peppyCopy.diagnostics_clear_confirm_body_auto_share : peppyCopy.diagnostics_clear_confirm_body}</p>
    </Modal>}
  </section>;
}
