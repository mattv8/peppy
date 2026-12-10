import { BusyIndicator } from "@peppy/desktop-ui";
import type { ComputerClaimantView } from "../bridge/bridge";
import type { PeppyCopyKey } from "../generated/peppyCopy";
import { copy, DiscardComputerClaimant, Heading, Stage, type QrState } from "./setupHelpers";

export type ConnectComputerFlowProps = {
  claimant: ComputerClaimantView | null;
  connectHeading: string;
  qrState: QrState;
  qr: string;
  computerPollError: boolean;
  hostKind: "native" | "browser";
  busy: boolean;
  computerClaimantError: string | null;
  computerClaimantErrorCode: string | null;
  computerClaimantCanDiscard: boolean;
  computerDiscardConfirming: boolean;
  pendingOperationLabel?: PeppyCopyKey;
  onRetryQr(): void;
  onRetryStatus(): void;
  onCancel(): void;
  onUsePhrase(): void;
  onFinish(): void;
  onSetDiscardConfirming(value: boolean): void;
  onDiscard(): Promise<void>;
  onRetryConnected(): void;
  onReopen(): void;
  onBegin(): void;
};

/** Renders the computer-connection stages, or the claim error when no claimant exists. */
export function ConnectComputerFlow({ claimant, connectHeading, qrState, qr, computerPollError, hostKind, busy, computerClaimantError, computerClaimantErrorCode, computerClaimantCanDiscard, computerDiscardConfirming, pendingOperationLabel, onRetryQr, onRetryStatus, onCancel, onUsePhrase, onFinish, onSetDiscardConfirming, onDiscard, onRetryConnected, onReopen, onBegin }: ConnectComputerFlowProps) {
  if (!claimant) return <Stage stage="computer_claim_error"><Heading>{copy("computer_error_heading")}</Heading><p id="computer-claimant-error" role="alert">{computerClaimantError}</p><div className="enrollment-actions">{computerClaimantErrorCode !== "identity-preserved" && <button id="computer-retry-button" className="primary-button" disabled={busy} onClick={() => void onBegin()}>{copy("computer_retry_cta")}</button>}{computerClaimantErrorCode !== "enrollment-state" && <button id="computer-use-phrase-button" className={computerClaimantErrorCode === "identity-preserved" ? "primary-button" : "secondary-button"} disabled={busy} onClick={() => void onUsePhrase()}>{copy("computer_use_phrase_cta")}</button>}</div></Stage>;
  if (claimant.stage === "computer_waiting") return <Stage stage={claimant.stage}><Heading>{connectHeading}</Heading><p>{copy("computer_waiting_instructions")}</p>{qrState === "generating" && <BusyIndicator id="computer-qr-generating" label={copy("computer_qr_generating")} />}{qrState === "error" && <p id="computer-qr-error" role="alert">{copy("computer_qr_error")} <button className="secondary-button" onClick={() => onRetryQr()}>{copy("computer_retry_cta")}</button></p>}{computerPollError && <p id="computer-status-error" role="alert">{copy("computer_status_error")} <button className="secondary-button" onClick={() => void onRetryStatus()}>Retry</button></p>}{qr && <div id="computer-qr-hero"><img id="computer-qr-image" src={qr} alt="" aria-hidden="true" /><span className="visually-hidden" role="img" aria-label={copy("computer_qr_accessibility")} />{(claimant.expiresInSeconds ?? 0) > 0 && <span id="computer-countdown" role="timer" aria-live="off">{copy("computer_expires_in")} {claimant.expiresInSeconds}s</span>}</div>}<p className="setup-hint">{copy("computer_qr_hint")}</p>{hostKind === "browser" && <p id="computer-browser-restart-notice" className="setup-notice">{copy("computer_browser_phrase_hint")}</p>}<div className="enrollment-actions"><button id="computer-cancel-button" className="secondary-button" disabled={busy} onClick={() => void onCancel()}>{copy("computer_cancel_cta")}</button><button id="computer-use-phrase-button" className="secondary-button" disabled={busy} onClick={() => void onUsePhrase()}>{copy("computer_use_phrase_cta")}</button></div></Stage>;
  if (claimant.stage === "computer_approved") {
    const retry = claimant.errorCode === "computer_transient" || Boolean(computerClaimantError);
    return <Stage stage={claimant.stage}>
      <Heading>{copy("computer_approved_heading")}</Heading>
      <p>{copy("computer_approved_body")}</p>
      {claimant.verificationCode && <div id="computer-verification" role="group" aria-labelledby="computer-verification-caption">
        <p id="computer-verification-caption" className="setup-hint">Verification code</p>
        <output id="computer-verification-code" aria-label={`Verification code: ${claimant.verificationCode}`}>{claimant.verificationCode}</output>
      </div>}
      {claimant.errorCode === "computer_transient" && <p id="computer-approved-transient" role="alert">{copy("computer_approved_transient_body")}</p>}
      {computerClaimantError && <p id="computer-confirm-error" role="alert">{computerClaimantError}</p>}
      <div className="enrollment-actions">
        <button id="computer-finish-button" className="primary-button" disabled={busy} onClick={() => void onFinish()}>{copy(retry ? "computer_finishing_retry_cta" : "computer_finish_cta")}</button>
        {computerClaimantCanDiscard && <DiscardComputerClaimant confirming={computerDiscardConfirming} busy={busy} onConfirming={onSetDiscardConfirming} onDiscard={onDiscard} />}
      </div>
    </Stage>;
  }
  if (claimant.stage === "computer_finishing") return <Stage stage={claimant.stage}><Heading>{copy("computer_finishing_heading")}</Heading>{busy && <BusyIndicator id="computer-finishing-status" label={copy(pendingOperationLabel ?? "production_pairing_finishing")} />}{!busy && !computerClaimantError && <p>{copy("computer_finishing_retry_body")}</p>}{computerClaimantError && <p id="computer-finishing-error" role="alert">{computerClaimantError}</p>}<div className="enrollment-actions"><button id="computer-finishing-retry-button" className="primary-button" disabled={busy} onClick={() => void onFinish()}>{copy("computer_finishing_retry_cta")}</button>{computerClaimantCanDiscard && <DiscardComputerClaimant confirming={computerDiscardConfirming} busy={busy} onConfirming={onSetDiscardConfirming} onDiscard={onDiscard} />}</div></Stage>;
  if (claimant.stage === "computer_connected") return <Stage stage={claimant.stage}><Heading>{copy("computer_connected_heading")}</Heading><p role="status">{copy("computer_connected_body")}</p>{computerClaimantError && <><p id="computer-connected-error" role="alert">{computerClaimantError}</p><button id="computer-connected-retry-button" className="primary-button" disabled={busy} onClick={onRetryConnected}>{copy("computer_retry_cta")}</button></>}</Stage>;
  if (claimant.stage === "computer_error") {
    const recovery = claimant.errorCode === "computer_reopen_required";
    const errorKey = claimant.errorCode === "foreign_vault" ? "computer_error_foreign_vault"
      : claimant.errorCode === "computer_reopen_required" ? "computer_error_reopen_required"
        : claimant.errorCode === "computer_remote_consumed" ? "computer_error_remote_consumed"
          : "computer_error_verification_failed";
    return <Stage stage={claimant.stage}><Heading>{copy("computer_error_heading")}</Heading><p id="computer-stage-error" role="alert">{copy(errorKey)}</p><div className="enrollment-actions"><button id="computer-error-action" className="primary-button" disabled={busy} onClick={recovery ? onReopen : () => void onBegin()}>{copy(recovery ? "computer_reopen_cta" : "computer_restart_cta")}</button>{!recovery && <button id="computer-use-phrase-button" className="secondary-button" disabled={busy} onClick={() => void onUsePhrase()}>{copy("computer_use_phrase_cta")}</button>}</div></Stage>;
  }
  const denied = claimant.stage === "computer_denied";
  return <Stage stage={claimant.stage}><Heading>{copy(denied ? "computer_denied_heading" : "computer_expired_heading")}</Heading><p role="alert">{copy(denied ? "computer_denied_body" : "computer_expired_body")}</p><div className="enrollment-actions"><button id="computer-restart-button" className="primary-button" disabled={busy} onClick={() => void onBegin()}>{copy("computer_restart_cta")}</button><button id="computer-use-phrase-button" className="secondary-button" disabled={busy} onClick={() => void onUsePhrase()}>{copy("computer_use_phrase_cta")}</button></div></Stage>;
}
