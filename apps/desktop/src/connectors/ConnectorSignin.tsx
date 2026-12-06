import { useEffect, useRef, useState, type FormEvent, type RefObject } from "react";
import QRCode from "qrcode";
import { BusyIndicator, CheckCircle, CircleAlert, Modal, TriangleAlert, errorCode } from "@peppy/desktop-ui";
import type { ConnectorAccount, ConnectorLoginFlow, LoginField, LoginStep } from "@peppy/desktop-ui/bridge-contracts";
import { bridge } from "../bridge/bridge";
import { errorText } from "../bridge/bridgeErrors";
import { failureCopy, flowCopy, formatExpiry, groupedCode, linkRiskNotice } from "./connectorDisplay";

export type SigninNetwork = { id: string; name: string; loginFlows?: ConnectorLoginFlow[] };

export type ConnectorSigninProps = {
  network: SigninNetwork;
  /** Set when signing an existing account in again (ux.md §7.4). */
  reauthAccount?: ConnectorAccount;
  opener: RefObject<HTMLElement | null>;
  onSignedIn(displayName: string): void;
  onClose(): void;
  isCurrent?(): boolean;
};

/** What the modal shows. Codes and QR data live only here and are dropped when the modal closes. */
type SigninView =
  | { step: "notice" }
  | { step: "choose" }
  | { step: "starting" }
  | { step: "display_qr"; data: string; expiresAt: string }
  | { step: "display_code"; code: string; expiresAt?: string }
  | { step: "user_input"; fields: LoginField[] }
  | { step: "wait" }
  | { step: "complete"; displayName: string }
  | { step: "failed"; code: string };

const POLL_ERROR_CODE = "";

/** Maps one relayed step to the view; `null` ends the loop for `cancelled`. */
function viewFor(step: LoginStep): SigninView | null {
  switch (step.type) {
    case "display_qr": return { step: "display_qr", data: step.data, expiresAt: step.expiresAt };
    case "display_code": return { step: "display_code", code: step.code, expiresAt: step.expiresAt };
    case "user_input": return { step: "user_input", fields: step.fields };
    case "wait": return { step: "wait" };
    case "complete": return { step: "complete", displayName: step.displayName };
    case "failed": return { step: "failed", code: step.code };
    case "cancelled": return null;
  }
}

const announcementFor = (view: SigninView, networkName: string): string => {
  switch (view.step) {
    case "display_qr": return `Code ready. Scan it with ${networkName} on your phone.`;
    case "display_code": return "Pairing code ready.";
    case "wait": return `Waiting for ${networkName}…`;
    case "complete": return `Signed in as ${view.displayName}.`;
    default: return "";
  }
};

function fieldPrompt(fields: LoginField[], networkName: string): string {
  switch (fields[0]?.kind) {
    case "phone": return `Enter the phone number of the ${networkName} account you want to add.`;
    case "code": return `Enter the code ${networkName} sent you.`;
    default: return `Enter your ${networkName} account details.`;
  }
}

/** Sign-in for one account: QR, code, input and wait steps polled from the login relay (ux.md §8). */
export function ConnectorSignin({ network, reauthAccount, opener, onSignedIn, onClose, isCurrent }: ConnectorSigninProps) {
  const [attempt, setAttempt] = useState(0);
  const notice = linkRiskNotice(network.id);
  const flows: ConnectorLoginFlow[] = network.loginFlows?.length ? network.loginFlows : [{ id: "qr", kind: "qr", label: "Scan a QR code" }];
  const [flow, setFlow] = useState<string | null>(notice || flows.length > 1 ? null : flows[0]!.id);
  const [choice, setChoice] = useState(flows[0]!.id);
  const [view, setView] = useState<SigninView>(notice ? { step: "notice" } : flows.length > 1 ? { step: "choose" } : { step: "starting" });
  const [loginId, setLoginId] = useState<string | null>(null);
  const [fieldValues, setFieldValues] = useState<Record<string, string>>({});
  const [submitting, setSubmitting] = useState(false);
  const [inputError, setInputError] = useState("");
  const [now, setNow] = useState(() => Date.now());
  const [announcement, setAnnouncement] = useState("");
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const loginRef = useRef<string | null>(null);
  const startedAttempt = useRef(-1);
  const doneRef = useRef(false);
  /** Set when the modal closes, so a login that starts afterwards is cancelled rather than shown. */
  const closedRef = useRef(false);
  const onSignedInRef = useRef(onSignedIn);
  onSignedInRef.current = onSignedIn;
  const networkName = network.name;
  const title = reauthAccount ? `Sign in to ${reauthAccount.displayName} again` : `Add a ${networkName} account`;

  /** Starts one login per attempt. The guard keeps a StrictMode re-run from opening a second login. */
  useEffect(() => {
    if (!flow || startedAttempt.current === attempt) return;
    startedAttempt.current = attempt;
    doneRef.current = false;
    loginRef.current = null;
    setLoginId(null);
    setView({ step: "starting" });
    bridge.connector_login_start!({ network: network.id, flow })
      .then(({ loginId: started }) => {
        if (isCurrent && !isCurrent()) return;
        // Cancel was pressed before the start returned: cancel the late login and never show it.
        if (closedRef.current) {
          void bridge.connector_login_cancel?.({ loginId: started }).catch(() => undefined);
          return;
        }
        loginRef.current = started;
        setLoginId(started);
      })
      .catch((reason: unknown) => setView({ step: "failed", code: errorCode(reason) ?? POLL_ERROR_CODE }));
  }, [attempt, flow, network.id]);

  /** Long-polls the relay with `after` set to the last seq seen, until a terminal step or cancellation. */
  useEffect(() => {
    if (!loginId) return;
    let active = true;
    let after = 0;
    const apply = (step: LoginStep): boolean => {
      const next = viewFor(step);
      if (!next) return false;
      setView(next);
      setAnnouncement(announcementFor(next, networkName));
      if (next.step === "complete") {
        doneRef.current = true;
        onSignedInRef.current(next.displayName);
      }
      return next.step !== "complete" && next.step !== "failed";
    };
    const poll = async () => {
      while (active) {
        try {
          const { steps } = await bridge.connector_login_steps!({ loginId, after });
          if (!active || (isCurrent && !isCurrent())) return;
          for (const entry of steps) {
            after = Math.max(after, entry.seq);
            if (!apply(entry.step)) return;
          }
        } catch (reason) {
          if (active) setView({ step: "failed", code: errorCode(reason) ?? POLL_ERROR_CODE });
          return;
        }
      }
    };
    void poll();
    return () => { active = false; };
  }, [loginId, networkName]);

  useEffect(() => {
    if (view.step !== "display_qr" || !canvasRef.current) return;
    void QRCode.toCanvas(canvasRef.current, view.data, { width: 200, margin: 1 })
      .catch(() => setView({ step: "failed", code: POLL_ERROR_CODE }));
  }, [view]);

  const expiresAt = view.step === "display_qr" || view.step === "display_code" ? view.expiresAt : undefined;
  useEffect(() => {
    if (!expiresAt) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [expiresAt]);
  const remainingMs = expiresAt ? Date.parse(expiresAt) - now : 0;

  /** Cancel, Escape and closing send `login_cancel`, except after a completed sign-in. */
  const close = () => {
    closedRef.current = true;
    const id = loginRef.current;
    loginRef.current = null;
    if (id && !doneRef.current) void bridge.connector_login_cancel?.({ loginId: id }).catch(() => undefined);
    onClose();
  };

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!loginId || view.step !== "user_input" || submitting) return;
    setSubmitting(true);
    setInputError("");
    try {
      await bridge.connector_login_input!({ loginId, fields: fieldValues });
      setFieldValues({});
      setView({ step: "wait" });
    } catch (reason) {
      setInputError(errorText(reason));
    } finally {
      setSubmitting(false);
    }
  };

  const expired = expiresAt !== undefined && remainingMs <= 0;
  const failure = view.step === "failed" ? failureCopy(view.code, networkName) : null;

  return (
    <Modal
      id="connector-signin"
      title={title}
      opener={opener}
      focusFallback={opener}
      describedBy={view.step === "notice" ? "connector-signin-notice-title connector-signin-notice-text" : undefined}
      dismissible={!submitting}
      onDismiss={close}
      actions={<>
        {view.step === "complete"
          ? <button id="connector-signin-done" type="button" className="primary-button" onClick={onClose}>Done</button>
          : <button id="connector-signin-cancel" type="button" className="secondary-button" onClick={close}>Cancel</button>}
        {view.step === "notice" && <button id="connector-signin-notice-continue" type="button" className="primary-button" onClick={() => {
          document.getElementById("connector-signin-title")?.focus();
          if (flows.length > 1) setView({ step: "choose" });
          else { setFlow(flows[0]!.id); setView({ step: "starting" }); }
        }}>Continue</button>}
        {view.step === "choose" && <button id="connector-signin-continue" type="button" className="primary-button" onClick={() => { setFlow(choice); setView({ step: "starting" }); }}>Continue</button>}
        {view.step === "failed" && <button id="connector-signin-retry" type="button" className="primary-button" onClick={() => setAttempt(current => current + 1)}>Try again</button>}
        {view.step === "user_input" && <button id="connector-signin-continue" type="submit" form="connector-signin-fields" className="primary-button" disabled={submitting || view.fields.some(field => !fieldValues[field.id]?.trim())}>Continue</button>}
      </>}
    >
      <div id="connector-signin-body" data-signin-step={view.step}>
        {view.step === "notice" && notice && <div id="connector-signin-notice" className="connected-apps-callout" data-tone="warning">
          <TriangleAlert size={16} aria-hidden />
          <div>
            <strong id="connector-signin-notice-title">{notice.title}</strong>
            <p id="connector-signin-notice-text">{notice.body}</p>
          </div>
        </div>}
        {view.step === "choose" && <fieldset id="connector-signin-flows" className="settings-option-cards">
          <legend>How do you want to sign in?</legend>
          <div id="connector-signin-flow-options" className="settings-option-card-list">
            {flows.map(option => {
              const copy = flowCopy(option, networkName);
              const detailId = `connector-signin-flow-${option.id}-desc`;
              return <label key={option.id} data-option={option.id}>
                <input type="radio" name="connector-signin-flow" value={option.id} checked={choice === option.id} aria-describedby={detailId} onChange={() => setChoice(option.id)} />
                <span>{copy.title}</span>
                <span id={detailId}>{copy.detail}</span>
              </label>;
            })}
          </div>
        </fieldset>}
        {view.step === "starting" && <div id="connector-signin-waiting" role="status"><BusyIndicator id="connector-signin-busy-starting" label="Starting sign-in…" /></div>}
        {view.step === "display_qr" && <>
          <ol id="connector-signin-steps">
            <li>Open {networkName} on your phone.</li>
            <li>Go to linked devices and choose to link a device.</li>
            <li>Point your phone at this code.</li>
          </ol>
          <div id="connector-signin-qr-frame" onContextMenu={event => event.preventDefault()}>
            <canvas id="connector-signin-qr" ref={canvasRef} width={200} height={200} role="img" aria-label={`Sign-in code for ${networkName}. Scan it with ${networkName} on your phone.`} />
          </div>
          <p id="connector-signin-expiry">{expired ? "Getting a new code…" : `A new code appears in ${formatExpiry(remainingMs)}.`}</p>
          <p className="connector-signin-note">Keep this window open until your phone says it's linked.</p>
        </>}
        {view.step === "display_code" && <>
          <ol id="connector-signin-steps">
            <li>Open {networkName} on your phone.</li>
            <li>Go to linked devices, choose to link a device, then choose to link with a phone number.</li>
            <li>Enter this code:</li>
          </ol>
          <p id="connector-signin-code" aria-label={view.code.split("").join(" ")}>{groupedCode(view.code)}</p>
          {view.expiresAt && <p id="connector-signin-expiry">{expired ? "Getting a new code…" : `A new code appears in ${formatExpiry(remainingMs)}.`}</p>}
          <p className="connector-signin-note">Keep this window open until your phone says it's linked.</p>
        </>}
        {view.step === "user_input" && <>
          <p>{fieldPrompt(view.fields, networkName)}</p>
          <form id="connector-signin-fields" data-signin-fields onSubmit={submit} className="settings-option-cards">
            {view.fields.map(field => (
              <label key={field.id} className="settings-field">
                <span>{field.label}</span>
                <input
                  className="connector-signin-input"
                  name={field.id}
                  type={field.secret ? "password" : "text"}
                  inputMode={field.kind === "phone" ? "tel" : field.kind === "code" ? "numeric" : undefined}
                  autoComplete="off"
                  maxLength={field.maxLength}
                  value={fieldValues[field.id] ?? ""}
                  onChange={event => setFieldValues(current => ({ ...current, [field.id]: event.target.value }))}
                />
              </label>
            ))}
            {inputError && <p className="settings-error" role="alert">{inputError}</p>}
          </form>
        </>}
        {view.step === "wait" && <div id="connector-signin-waiting" role="status">
          <BusyIndicator id="connector-signin-busy-wait" label={`Waiting for ${networkName}…`} />
          <p className="connector-signin-note">This usually takes a few seconds. Keep this window open.</p>
        </div>}
        {view.step === "complete" && <div id="connector-signin-success">
          <CheckCircle size={28} aria-hidden />
          <strong>Signed in as {view.displayName}</strong>
          <p>Your {networkName} conversations will show up in Peppy as they sync. This can take a few minutes.</p>
        </div>}
        {failure && <div id="connector-signin-failure" role="alert">
          <CircleAlert size={28} aria-hidden />
          <strong>{failure.title}</strong>
          <p>{failure.detail}</p>
        </div>}
      </div>
      <p id="connector-signin-live" className="visually-hidden" aria-live="polite">{announcement}</p>
    </Modal>
  );
}
