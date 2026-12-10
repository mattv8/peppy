import type { RefObject } from "react";
import { BusyIndicator } from "@peppy/desktop-ui";
import type { EnrollmentView } from "../bridge/bridge";
import { copy, Heading, methodHints, Stage, type InvitationAttempt, type Method, type QrState } from "./setupHelpers";

const phoneStages = new Set<Stage>(["ready", "waiting_phone", "verify_phone", "phone_approved", "phone_connected", "expired"]);

/** Whether a stage is rendered by the phone pairing flow instead of the enrollment flow. */
export const isPhoneStage = (stage: Stage) => phoneStages.has(stage);

export type ConnectPhoneFlowProps = {
  view: EnrollmentView;
  addingPhone: boolean;
  connectionPending: boolean;
  automaticPhoneInvitationPending: boolean;
  invitationCanStart: boolean;
  invitationAttempt: InvitationAttempt;
  mutationInFlight: boolean;
  busy: boolean;
  method: Method;
  qrState: QrState;
  qr: string;
  sharedSecretError: string | null;
  verified: boolean;
  verifyCheckbox: RefObject<HTMLInputElement | null>;
  deferPhoneAvailable: boolean;
  onAddPhone(next: Method): void;
  onDeferPhone(): void;
  onRetryQr(): void;
  onCancelPairing(): void;
  onUseSharedSecretPhone(): void;
  onSetVerified(value: boolean): void;
  onApprove(): void;
  onExit?(): void;
};

/** Renders the phone pairing stages: connect, QR, verify, approval, and expiry. */
export function ConnectPhoneFlow({ view, addingPhone, connectionPending, automaticPhoneInvitationPending, invitationCanStart, invitationAttempt, mutationInFlight, busy, method, qrState, qr, sharedSecretError, verified, verifyCheckbox, deferPhoneAvailable, onAddPhone, onDeferPhone, onRetryQr, onCancelPairing, onUseSharedSecretPhone, onSetVerified, onApprove, onExit }: ConnectPhoneFlowProps) {
  switch (view.stage) {
    case "ready":
      if (view.hasGateway && !addingPhone) return <Stage stage="ready"><p role="status">Phone connected.</p></Stage>;
      if (!view.owner) {
        return (
          <Stage stage="ready">
            <Heading>Waiting for an owner</Heading>
            <p>An owner of this server can connect a phone. Ask them to add your phone from Peppy.</p>
          </Stage>
        );
      }
      return (
        <Stage stage="ready">
          <Heading>Connect your phone</Heading>
          <p>Connect a phone to start sending messages. Permissions are granted on the phone, not here.</p>
          {invitationCanStart && !automaticPhoneInvitationPending && !busy && <p id="enrollment-idle-status">{copy("production_pairing_idle")}</p>}
          {invitationCanStart && !automaticPhoneInvitationPending && (view.hasGateway !== undefined || addingPhone) && !mutationInFlight && !connectionPending && !busy && <div className="enrollment-actions">
            <button id="enrollment-show-connection-code-button" className="primary-button" disabled={busy} onClick={() => onAddPhone(method)}>Show connection code</button>
            <button id="enrollment-ready-defer-phone-button" className="secondary-button" disabled={busy} onClick={() => void onDeferPhone()}>Set up phone later</button>
          </div>}
          {invitationAttempt === "idle" && !addingPhone && view.hasGateway === undefined && deferPhoneAvailable && !connectionPending && !busy && <div className="enrollment-actions">
            <button id="enrollment-unknown-roster-defer-phone-button" className="secondary-button" disabled={busy} onClick={() => void onDeferPhone()}>Set up phone later</button>
          </div>}
        </Stage>
      );
    case "waiting_phone":
      return (
        <Stage stage="waiting_phone">
          <Heading>Connect your phone</Heading>
          <p>Open Peppy on your phone and scan this code.</p>
          {qrState === "generating" && <BusyIndicator id="enrollment-qr-generating" label={copy("production_pairing_qr_generating")} />}
          {qrState === "error" && <p id="enrollment-qr-error" className="setup-field-error" role="alert">{copy("production_pairing_qr_error")} <button className="secondary-button" disabled={busy} onClick={() => onRetryQr()}>{copy("try_again")}</button></p>}
          {qr && (
            <div id="enrollment-qr-hero">
              <img id="enrollment-qr-image" src={qr} alt="" aria-hidden="true" />
              <span className="visually-hidden" role="img" aria-label={copy("production_pairing_qr_accessibility")} />
              {view.expiresInSeconds !== undefined && <span id="enrollment-countdown" role="timer" aria-live="off" aria-label={`${view.expiresInSeconds} seconds remaining`}>Expires in {view.expiresInSeconds}s</span>}
            </div>
          )}
          <p className="setup-hint">{methodHints[method]}</p>
          {sharedSecretError && <p id="enrollment-shared-secret-error" className="setup-field-error" role="alert">{sharedSecretError}</p>}
          <p className="setup-hint">This QR connects your phone to this server. It does not grant any permissions by itself.</p>
          <div className="enrollment-actions">
            <button id="enrollment-cancel-button" className="secondary-button" disabled={busy} onClick={() => void onCancelPairing()}>Cancel</button>
            <button id="enrollment-shared-secret-phone-button" className="secondary-button" disabled={busy} onClick={() => onUseSharedSecretPhone()}>Enter Vault key phrase on phone</button>
            <button id="enrollment-defer-phone-button" className="secondary-button" disabled={busy} onClick={() => void onDeferPhone()}>Set up phone later</button>
          </div>
        </Stage>
      );
    case "verify_phone":
      return (
        <Stage stage="verify_phone">
          <Heading>Verify the code</Heading>
          <p>Compare this code with the code shown in Peppy on your phone. Approve only if they match.</p>
          <output id="enrollment-verification-code" aria-label={`Verification code: ${view.verificationCode ?? ""}`}>{view.verificationCode}</output>
          <label className="settings-check">
            <input ref={verifyCheckbox} id="enrollment-verify-checkbox" type="checkbox" checked={verified} disabled={busy} onChange={event => onSetVerified(event.target.checked)} /> The codes match on both devices.
          </label>
          <div className="enrollment-actions">
            <button id="enrollment-approve-button" className="primary-button" disabled={!verified || busy} onClick={() => onApprove()}>Confirm and approve</button>
            <button id="enrollment-cancel-button" className="secondary-button" disabled={busy} onClick={() => void onCancelPairing()}>Cancel</button>
          </div>
        </Stage>
      );
    case "phone_approved":
      return <Stage stage="phone_approved"><Heading>Phone approved</Heading><BusyIndicator id="enrollment-phone-approved-status" label={copy("owner_phone_approved_body")} />{onExit && <div className="enrollment-actions"><button id="enrollment-approved-close-button" className="secondary-button" disabled={busy} onClick={onExit}>Close</button></div>}</Stage>;
    case "phone_connected":
      return <Stage stage="phone_connected"><Heading>Phone connected</Heading><p role="status">Finish setup on your phone.</p></Stage>;
    case "expired":
      return (
        <Stage stage="expired">
          <Heading>Code expired</Heading>
          <p role="alert">This code expired. Start again to get a new one.</p>
          <div className="enrollment-actions">
            <button id="enrollment-restart-button" className="primary-button" disabled={busy} onClick={() => onAddPhone(method)}>Start again</button>
            <button id="enrollment-cancel-button" className="secondary-button" disabled={busy} onClick={() => void onCancelPairing()}>Cancel</button>
          </div>
        </Stage>
      );
    default:
      return null;
  }
}
