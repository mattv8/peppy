import type { ReactNode, RefObject } from "react";
import type { EnrollmentView } from "../bridge/bridge";
import { copy, diagnosticErrorCode, enrollmentErrorMessage, Heading, nativeSetupPromptHint, Stage, type SelfHostedUrlError } from "./setupHelpers";

export type CommunitySetupShellProps = {
  headline: string;
  body: string;
  fixedOrigin?: string;
  hostedBrowser: boolean;
  accountUrl?: string;
  enrolledWithoutPhone: boolean;
  enrollmentEstablished: boolean;
  showUrlForm: boolean;
  showEnrollmentPanel: boolean;
  selfHostedUrl: string;
  selfHostedUrlError: SelfHostedUrlError | null;
  validOrigin: string | null;
  busy: boolean;
  onSelfHostedUrlChange(value: string): void;
  onSelfHostedUrlBlur(): void;
  onConnect(): void;
  enrollmentContent: ReactNode;
};

/** The self-hosted panel: server address form, enrollment content, and the hosted billing hint. */
export function CommunitySetupShell({ headline, body, fixedOrigin, hostedBrowser, accountUrl, enrolledWithoutPhone, enrollmentEstablished, showUrlForm, showEnrollmentPanel, selfHostedUrl, selfHostedUrlError, validOrigin, busy, onSelfHostedUrlChange, onSelfHostedUrlBlur, onConnect, enrollmentContent }: CommunitySetupShellProps) {
  return (
    <section id="self-hosted-panel" aria-label={headline}>
      {!enrolledWithoutPhone && !enrollmentEstablished && <><h2 tabIndex={-1}>{headline}</h2><p>{body}</p></>}
      {fixedOrigin && <p id="fixed-self-hosted-origin">{hostedBrowser && <span className="setup-hint">Server: </span>}{fixedOrigin}</p>}
      {showUrlForm && (
        <>
          <div id="self-hosted-url-field" className="setup-url-field">
            <label>Server URL<input id="self-hosted-url-input" type="url" value={selfHostedUrl} placeholder="https://server.example" aria-invalid={selfHostedUrlError ? "true" : undefined} aria-describedby={selfHostedUrlError ? "self-hosted-url-error self-hosted-url-hint" : "self-hosted-url-hint"} onChange={event => onSelfHostedUrlChange(event.target.value)} onBlur={() => onSelfHostedUrlBlur()} /></label>
            {selfHostedUrlError && <span id="self-hosted-url-error" className="setup-field-error" aria-live="polite">{copy(selfHostedUrlError)}</span>}
            <span id="self-hosted-url-hint" className="setup-hint">{copy("setup_self_hosted_url_hint")}</span>
          </div>
          <button id="self-hosted-connect-button" className="primary-button" disabled={!validOrigin || busy} onClick={() => onConnect()}>Connect</button>
        </>
      )}
      {showEnrollmentPanel && <div id="enrollment-panel">{enrollmentContent}</div>}
      {hostedBrowser && <p id="setup-account-billing-hint" className="setup-hint"><a id="setup-account-billing-link" href={accountUrl} target="_blank" rel="noopener noreferrer">Manage account &amp; billing<span className="visually-hidden"> (opens in a new tab)</span></a></p>}
    </section>
  );
}

function InviteRequestFields({ inviteLinkInput, inviteLink, setInviteLink, displayName, setDisplayName, inviteError }: { inviteLinkInput: RefObject<HTMLInputElement | null>; inviteLink: string; setInviteLink(value: string): void; displayName: string; setDisplayName(value: string): void; inviteError: string | null }) {
  const inviteLinkDescription = inviteError ? "enrollment-invite-link-error enrollment-invite-link-hint" : "enrollment-invite-link-hint";
  return <>
    <div id="enrollment-invite-link-field" className="setup-url-field">
      <label>{copy("enrollment_invite_link_label")}<input ref={inviteLinkInput} id="enrollment-invite-link" type="url" autoComplete="off" value={inviteLink} onChange={event => setInviteLink(event.target.value)} aria-invalid={inviteError ? "true" : undefined} aria-describedby={inviteLinkDescription} /></label>
      {inviteError && <span id="enrollment-invite-link-error" className="setup-field-error" aria-live="polite">{inviteError}</span>}
      <span id="enrollment-invite-link-hint" className="setup-hint">{copy("enrollment_invite_link_hint")}</span>
    </div>
    <div id="enrollment-display-name-field" className="setup-url-field">
      <label>{copy("enrollment_display_name_label")}<input id="enrollment-display-name" type="text" maxLength={64} autoComplete="name" value={displayName} onChange={event => setDisplayName(event.target.value)} aria-describedby="enrollment-display-name-hint" /></label>
      <span id="enrollment-display-name-hint" className="setup-hint">{copy("enrollment_display_name_hint")}</span>
    </div>
  </>;
}

export type EnrollmentStageFlowProps = {
  view: EnrollmentView;
  busy: boolean;
  username: string;
  setUsername(value: string): void;
  startOverConfirming: boolean;
  setStartOverConfirming(value: boolean): void;
  startOverAttempted: boolean;
  startOverButton: RefObject<HTMLButtonElement | null>;
  startOverConfirmButton: RefObject<HTMLButtonElement | null>;
  createOwnerButton: RefObject<HTMLButtonElement | null>;
  onStartOver(): void;
  onCancelStartOver(): void;
  onCreateOwner(): void;
  onChangeServer(): void;
  onDiscoverHosted(): void;
  signinPath: "chooser" | "password" | "invite";
  setSigninPath(value: "chooser" | "password" | "invite"): void;
  onSignInEnrollment(): void;
  onConnectSharedSecret(): void;
  onBeginVaultRequest(): void;
  inviteLinkInput: RefObject<HTMLInputElement | null>;
  inviteLink: string;
  setInviteLink(value: string): void;
  displayName: string;
  setDisplayName(value: string): void;
  inviteError: string | null;
  onCancelPairing(): void;
  onCreateVault(): void;
  vaultUsername: string;
  setVaultUsername(value: string): void;
  vaultOwner: string;
  setVaultOwner(value: string): void;
  newIdentity: boolean;
  hostKind: "native" | "browser";
  narrowBrowser: boolean;
  continueInBrowser: boolean;
  onContinueInBrowser(): void;
  accountUrl?: string;
  connectHeading: string;
  onBeginComputer(): void;
  onRetry(): void;
};

/** Renders the non-phone enrollment stages: server, setup, sign-in, locked, invite, and error. */
export function EnrollmentStageFlow({ view, busy, username, setUsername, startOverConfirming, setStartOverConfirming, startOverAttempted, startOverButton, startOverConfirmButton, createOwnerButton, onStartOver, onCancelStartOver, onCreateOwner, onChangeServer, onDiscoverHosted, signinPath, setSigninPath, onSignInEnrollment, onConnectSharedSecret, onBeginVaultRequest, inviteLinkInput, inviteLink, setInviteLink, displayName, setDisplayName, inviteError, onCancelPairing, onCreateVault, vaultUsername, setVaultUsername, vaultOwner, setVaultOwner, newIdentity, hostKind, narrowBrowser, continueInBrowser, onContinueInBrowser, accountUrl, connectHeading, onBeginComputer, onRetry }: EnrollmentStageFlowProps) {
  const hosted = view.mode === "hosted";
  const inviteFields = <InviteRequestFields inviteLinkInput={inviteLinkInput} inviteLink={inviteLink} setInviteLink={setInviteLink} displayName={displayName} setDisplayName={setDisplayName} inviteError={inviteError} />;
  switch (view.stage) {
    case "server":
      return hosted ? (
        <Stage stage="server">
          <Heading>Connecting to Peppy Hosted</Heading>
          <div className="enrollment-actions"><button className="secondary-button" disabled={busy} onClick={() => void onDiscoverHosted()}>{copy("try_again")}</button></div>
        </Stage>
      ) : null;
    case "setup":
      return hosted ? (
        <Stage stage="setup">
          <Heading>Create your vault</Heading>
          <p>Peppy will create your vault and a vault key phrase. Follow the prompts to confirm them.</p>
          <div className="enrollment-actions">
            <button id="enrollment-create-owner-button" className="primary-button" disabled={busy} onClick={() => void onCreateOwner()}>Create vault</button>
            <button id="enrollment-cancel-setup-button" className="secondary-button" disabled={busy} onClick={() => onChangeServer()}>Cancel</button>
          </div>
        </Stage>
      ) : (
        <Stage stage="setup" setupMode={view.setupCodeRequired === false ? "open" : "protected"}>
          <Heading>Set up your server</Heading>
          {view.setupCodeRequired === false ? (
            <>
              <p className="setup-hint">{nativeSetupPromptHint("open")}</p>
            </>
          ) : (
            <>
              <p>{copy("enrollment_setup_protected")}</p>
              <p className="setup-hint">{nativeSetupPromptHint("protected")}</p>
            </>
          )}
          {view.ownerResumePending && <>
            <p id="enrollment-resume-notice" className="setup-hint">{copy("setup_owner_resume_body")}</p>
            {startOverConfirming ? (
              <div id="enrollment-start-over-confirm" role="group" aria-label={copy("setup_owner_resume_confirm_label")}>
                <p id="enrollment-start-over-confirm-body" className="setup-hint">{copy("setup_owner_resume_confirm_body")}</p>
                <div className="enrollment-actions">
                  <button ref={startOverConfirmButton} id="enrollment-start-over-confirm-button" className="primary-button" disabled={busy} aria-describedby="enrollment-start-over-confirm-body" onClick={() => void onStartOver()}>{copy("setup_owner_resume_confirm_yes")}</button>
                  <button id="enrollment-start-over-cancel-button" className="secondary-button" disabled={busy} onClick={() => onCancelStartOver()}>{copy("setup_owner_resume_confirm_no")}</button>
                </div>
              </div>
            ) : <button ref={startOverButton} id="enrollment-start-over-button" className="secondary-button" disabled={busy} onClick={() => setStartOverConfirming(true)}>{copy("setup_owner_resume_start_over")}</button>}
          </>}
          <div id="enrollment-setup-username-field" className="setup-url-field"><label>{copy("enrollment_username_label")}<input id="enrollment-setup-username" type="text" autoComplete="username" value={username} onChange={event => setUsername(event.target.value)} aria-describedby="enrollment-setup-username-hint" /></label><span id="enrollment-setup-username-hint" className="setup-hint">{copy("enrollment_setup_username_hint")}</span></div>
          <div className="enrollment-actions">
            <button ref={createOwnerButton} id="enrollment-create-owner-button" className="primary-button" disabled={busy} onClick={() => void onCreateOwner()}>Create server</button>
            <button id="enrollment-cancel-setup-button" className="secondary-button" disabled={busy} onClick={() => onChangeServer()}>Cancel</button>
          </div>
        </Stage>
      );
    case "signin":
      if (!hosted && signinPath === "password") return <Stage stage="signin"><Heading>Sign in to your server</Heading><div id="enrollment-signin-username-field" className="setup-url-field"><label>{copy("enrollment_username_label")}<input id="enrollment-signin-username" type="text" autoComplete="username" value={username} onChange={event => setUsername(event.target.value)} aria-describedby="enrollment-signin-username-hint" /></label><span id="enrollment-signin-username-hint" className="setup-hint">{copy("enrollment_signin_username_hint")}</span></div><div className="enrollment-actions"><button id="enrollment-signin-button" className="primary-button" disabled={busy} onClick={() => void onSignInEnrollment()}>{copy("enrollment_signin_cta")}</button><button id="enrollment-signin-back-button" className="secondary-button" onClick={() => setSigninPath("chooser")}>{copy("back")}</button></div></Stage>;
      if (!hosted && signinPath === "invite") return <Stage stage="invite_request"><Heading>{copy("enrollment_invite_request_headline")}</Heading><p>{copy("enrollment_invite_request_body")}</p>{inviteFields}<div className="enrollment-actions"><button id="enrollment-invite-submit-button" className="primary-button" disabled={busy || !inviteLink || !displayName} onClick={() => void onBeginVaultRequest()}>{copy("enrollment_invite_request_cta")}</button><button id="enrollment-invite-cancel-button" className="secondary-button" onClick={() => setSigninPath("chooser")}>{copy("enrollment_invite_cancel_cta")}</button></div></Stage>;
      return (
        <Stage stage="signin">
          <Heading>{hosted ? "Sign in to your Peppy account" : "Sign in to your server"}</Heading>
          <p>{hosted ? "Sign in to your Peppy account to continue. Signing in does not unlock your vault." : copy("enrollment_signin_body")}</p>
          <div className={hosted ? "enrollment-actions" : "chooser-buttons"}>
            {!hosted && view.ownerResumePending && <button id="enrollment-signin-resume-button" className="chooser-button" disabled={busy} onClick={() => void onCreateOwner()}><span className="chooser-button-label">{copy("setup_owner_resume_signin_label")}</span><span className="chooser-button-hint">{copy("setup_owner_resume_signin_hint")}</span></button>}
            <button id="enrollment-signin-password-button" className={hosted ? "primary-button" : "chooser-button"} disabled={busy} onClick={() => hosted ? void onSignInEnrollment() : setSigninPath("password")}>{hosted ? "Sign in" : <><span className="chooser-button-label">{copy("enrollment_signin_password_label")}</span><span className="chooser-button-hint">{copy("enrollment_signin_password_hint")}</span></>}</button>
            {!hosted && <button id="enrollment-signin-connect-button" className="chooser-button" disabled={busy} onClick={() => void onConnectSharedSecret()}><span className="chooser-button-label">{copy("enrollment_signin_connect_label")}</span><span className="chooser-button-hint">{copy("enrollment_signin_connect_hint")}</span></button>}
            {!hosted && <button id="enrollment-signin-invite-button" className="chooser-button" disabled={busy} onClick={() => setSigninPath("invite")}><span className="chooser-button-label">{copy("enrollment_signin_invite_label")}</span><span className="chooser-button-hint">{copy("enrollment_signin_invite_hint")}</span></button>}
          </div>
        </Stage>
      );
    case "locked":
      if (newIdentity && hostKind === "browser" && narrowBrowser && !continueInBrowser) return (
        <Stage stage="locked">
          <Heading>Use Peppy in this browser</Heading>
          <p>To continue here, use an unlocked owner device to approve this browser. This browser cannot scan its own connection code.</p>
          <div className="enrollment-actions">
            <button id="browser-continue-button" className="primary-button" onClick={() => onContinueInBrowser()}>Continue in this browser</button>
            {accountUrl && <a id="browser-downloads-link" className="secondary-button" href={accountUrl} target="_blank" rel="noopener noreferrer">Peppy downloads (computers)<span className="visually-hidden"> (opens in a new tab)</span></a>}
          </div>
        </Stage>
      );
      return (
        <Stage stage="locked">
          <Heading>{(newIdentity || view.canConnectComputer) ? connectHeading : copy("computer_unlock_heading")}</Heading>
          <p>{(newIdentity || view.canConnectComputer) ? "An unlocked owner device must approve this connection. A connected phone may not be an owner." : "Enter the Vault key phrase you saved when the vault was created. It is not your account or admin password."}</p>
          {view.vaultOwnerRequired && <div id="enrollment-vault-owner-field" className="setup-url-field"><label>{copy("enrollment_vault_owner_label")}<input id="enrollment-vault-owner" type="text" autoComplete="username" value={vaultOwner} onChange={event => setVaultOwner(event.target.value)} /></label><span className="setup-hint">{copy("enrollment_vault_owner_hint")}</span></div>}
          <div className="enrollment-actions">
            {(newIdentity || view.canConnectComputer) && <button id="computer-connect-button" className="primary-button" disabled={busy} onClick={() => void onBeginComputer()}>{connectHeading}</button>}
            <button id="enrollment-shared-secret-button" className={(newIdentity || view.canConnectComputer) ? "secondary-button" : "primary-button"} disabled={busy} onClick={() => void onConnectSharedSecret()}>Enter Vault key phrase</button>
          </div>
          {(newIdentity || view.canConnectComputer) && <p id="enrollment-shared-secret-hint" className="setup-hint">Use the Vault key phrase you saved when you set up Peppy. It is usually six words, and a custom phrase also works. It is not your account or admin password.</p>}
        </Stage>
      );
    case "invite_request":
      return <Stage stage="invite_request"><Heading>{copy("enrollment_invite_request_headline")}</Heading><p>{copy("enrollment_invite_request_body")}</p>{inviteFields}<div className="enrollment-actions"><button id="enrollment-invite-submit-button" className="primary-button" disabled={busy || !inviteLink || !displayName} onClick={() => void onBeginVaultRequest()}>{copy("enrollment_invite_request_cta")}</button><button id="enrollment-invite-cancel-button" className="secondary-button" onClick={() => void onCancelPairing()}>{copy("enrollment_invite_cancel_cta")}</button></div></Stage>;
    case "invite_waiting":
      return <Stage stage="invite_waiting"><Heading>{copy("enrollment_invite_waiting_headline")}</Heading><p>{copy("enrollment_invite_waiting_body")}</p><p className="setup-hint">{copy("enrollment_invite_waiting_hint")}</p><div id="enrollment-invite-waiting-status" className="visually-hidden" aria-live="polite" aria-atomic="true">{copy("enrollment_invite_poll_status")}</div><div className="enrollment-actions"><button id="enrollment-invite-cancel-button" className="secondary-button" disabled={busy} onClick={() => void onCancelPairing()}>{copy("enrollment_invite_cancel_cta")}</button></div></Stage>;
    case "invite_approved":
      return <Stage stage="invite_approved"><Heading>{copy("enrollment_invite_approved_headline")}</Heading><p>{copy("enrollment_invite_approved_body")}</p>{view.errorCode && <p id="enrollment-vault-error" role="alert">{enrollmentErrorMessage(view.errorCode)}</p>}<div id="enrollment-vault-username-field" className="setup-url-field"><label>{copy("enrollment_username_label")}<input id="enrollment-vault-username" type="text" autoComplete="username" value={vaultUsername} onChange={event => setVaultUsername(event.target.value)} aria-describedby="enrollment-vault-username-hint" /></label><span id="enrollment-vault-username-hint" className="setup-hint">{copy("enrollment_vault_username_hint")}</span></div><p className="setup-hint">{copy("enrollment_invite_approved_secure_hint")}</p><div className="enrollment-actions"><button id="enrollment-create-vault-button" className="primary-button" disabled={busy || !vaultUsername} onClick={() => void onCreateVault()}>{copy("enrollment_create_vault_cta")}</button><button id="enrollment-invite-cancel-button" className="secondary-button" disabled={busy} onClick={() => void onCancelPairing()}>{copy("enrollment_invite_cancel_cta")}</button></div></Stage>;
    case "invite_denied":
    case "invite_expired": {
      const denied = view.stage === "invite_denied";
      return <Stage stage={view.stage}><Heading>{copy(denied ? "enrollment_invite_denied_headline" : "enrollment_invite_expired_headline")}</Heading><p role="alert">{copy(denied ? "enrollment_invite_denied_body" : "enrollment_invite_expired_body")}</p><div className="enrollment-actions"><button id="enrollment-invite-restart-button" className="secondary-button" onClick={() => void onCancelPairing()}>{copy("enrollment_invite_restart_cta")}</button></div></Stage>;
    }
    case "error":
      if (view.errorCode === "vault_request_completed" || view.errorCode === "request_completed_without_material") {
        return <Stage stage="error"><Heading>Vault request completed</Heading><p id="enrollment-error" role="alert">{enrollmentErrorMessage(view.errorCode)}</p><div className="enrollment-actions"><button id="enrollment-invite-restart-button" className="secondary-button" disabled={busy} onClick={() => void onCancelPairing()}>{copy("enrollment_invite_restart_cta")}</button></div></Stage>;
      }
      return (
        <Stage stage="error">
          <Heading>Something went wrong</Heading>
          <p id="enrollment-error" role="alert">{startOverAttempted && view.errorCode === "instance_already_claimed" ? copy("setup_owner_resume_claimed") : startOverAttempted && view.errorCode === "operation_conflict" ? copy("setup_owner_resume_conflict") : enrollmentErrorMessage(view.errorCode)}</p>
          <p id="enrollment-error-code" className="setup-hint" data-error-code={diagnosticErrorCode(view.errorCode)}>Error code: {diagnosticErrorCode(view.errorCode)}</p>
          <div className="enrollment-actions">
            <button id="enrollment-retry-button" className="primary-button" disabled={busy} onClick={() => onRetry()}>Retry</button>
          </div>
        </Stage>
      );
    default:
      return null;
  }
}
